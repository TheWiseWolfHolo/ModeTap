use crate::config::{AppBehavior, AppFocusAction, HudAnchor, InputMode};
use crate::engine::bypass::should_bypass;
use crate::engine::hooks::WM_APP_HOOK_FOREGROUND_CHANGED;
use crate::engine::ime_worker::{
    encode_caps_action, encode_key_action, resolve_window_info, SharedEngineState, WorkerCmd,
};
use crate::engine::rules::WindowContext;
use crate::engine::EngineEvent;
use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetMessageW, PeekMessageW, PostThreadMessageW,
    TranslateMessage, EVENT_OBJECT_FOCUS, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE,
    EVENT_SYSTEM_FOREGROUND, MSG, OBJID_CARET, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_QUIT, WM_USER,
};

const WM_APP_WINEVENT_RECONFIGURE: u32 = WM_APP + 20;
const FOCUS_COALESCE_WINDOW: Duration = Duration::from_millis(15);

struct WinEventCtx {
    shared: Arc<SharedEngineState>,
    worker_tx: mpsc::SyncSender<WorkerCmd>,
    hook_tid: u32,
    last_fg_hwnd: isize,
    last_focus_sync: Instant,
    title_hook: Option<HWINEVENTHOOK>,
    caret_hook: Option<HWINEVENTHOOK>,
}

thread_local! {
    static WINEVENT_CTX: RefCell<Option<WinEventCtx>> = const { RefCell::new(None) };
}

pub struct WinEventThreadHandle {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl WinEventThreadHandle {
    pub fn start(
        shared: Arc<SharedEngineState>,
        worker_tx: mpsc::SyncSender<WorkerCmd>,
        hook_tid: u32,
    ) -> Result<Self, String> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let join = thread::Builder::new()
            .name("modetap-win-events".to_string())
            .spawn(move || win_event_thread_main(shared, worker_tx, hook_tid, ready_tx))
            .map_err(|e| format!("spawn win_events thread failed: {e}"))?;

        let thread_id = ready_rx
            .recv()
            .map_err(|_| "win_events thread exited before ready".to_string())??;

        Ok(Self {
            thread_id,
            join: Some(join),
        })
    }

    pub fn reconfigure(&self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(
                    self.thread_id,
                    WM_APP_WINEVENT_RECONFIGURE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            self.thread_id = 0;
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn win_event_thread_main(
    shared: Arc<SharedEngineState>,
    worker_tx: mpsc::SyncSender<WorkerCmd>,
    hook_tid: u32,
    ready_tx: mpsc::SyncSender<Result<u32, String>>,
) {
    let tid = unsafe { GetCurrentThreadId() };
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;

    WINEVENT_CTX.with(|slot| {
        *slot.borrow_mut() = Some(WinEventCtx {
            shared,
            worker_tx,
            hook_tid,
            last_fg_hwnd: 0,
            last_focus_sync: Instant::now() - Duration::from_secs(1),
            title_hook: None,
            caret_hook: None,
        });
    });

    let fg_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    };
    let focus_hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_FOCUS,
            EVENT_OBJECT_FOCUS,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        )
    };

    if fg_hook.is_invalid() {
        if !focus_hook.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(focus_hook);
            }
        }
        WINEVENT_CTX.with(|slot| *slot.borrow_mut() = None);
        let _ = ready_tx.send(Err("SetWinEventHook(EVENT_SYSTEM_FOREGROUND) failed".into()));
        return;
    }

    WINEVENT_CTX.with(|slot| {
        if let Some(ctx) = slot.borrow_mut().as_mut() {
            sync_optional_hooks(ctx);
            let fg = unsafe { GetForegroundWindow() };
            if !fg.0.is_null() {
                evaluate_foreground(ctx, fg, false);
            }
        }
    });

    // Force Win32 message queue creation before signaling ready so PostThreadMessageW never races.
    unsafe {
        let mut init_msg = MSG::default();
        let _ = PeekMessageW(&mut init_msg, None, WM_USER, WM_USER, PM_NOREMOVE);
    }

    let _ = ready_tx.send(Ok(tid));

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_APP_WINEVENT_RECONFIGURE {
                WINEVENT_CTX.with(|slot| {
                    if let Some(ctx) = slot.borrow_mut().as_mut() {
                        sync_optional_hooks(ctx);
                        let fg = GetForegroundWindow();
                        if !fg.0.is_null() {
                            evaluate_foreground(ctx, fg, false);
                        }
                    }
                });
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        WINEVENT_CTX.with(|slot| {
            if let Some(mut ctx) = slot.borrow_mut().take() {
                if let Some(h) = ctx.title_hook.take() {
                    let _ = UnhookWinEvent(h);
                }
                if let Some(h) = ctx.caret_hook.take() {
                    let _ = UnhookWinEvent(h);
                }
            }
        });
        if !focus_hook.is_invalid() {
            let _ = UnhookWinEvent(focus_hook);
        }
        let _ = UnhookWinEvent(fg_hook);
    }
}

fn sync_optional_hooks(ctx: &mut WinEventCtx) {
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    let needs_title = ctx
        .shared
        .rules
        .read()
        .map(|r| r.needs_title_events())
        .unwrap_or(false);
    let needs_caret = ctx
        .shared
        .config
        .read()
        .map(|c| c.feedback.hud.enabled && c.feedback.hud.anchor == HudAnchor::CaretOrBottom)
        .unwrap_or(false);

    if needs_title && ctx.title_hook.is_none() {
        let h = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_NAMECHANGE,
                EVENT_OBJECT_NAMECHANGE,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            )
        };
        if !h.is_invalid() {
            ctx.title_hook = Some(h);
        }
    } else if !needs_title {
        if let Some(h) = ctx.title_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }

    if needs_caret && ctx.caret_hook.is_none() {
        let h = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            )
        };
        if !h.is_invalid() {
            ctx.caret_hook = Some(h);
        }
    } else if !needs_caret {
        if let Some(h) = ctx.caret_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        ctx.shared.caret_tracker.clear();
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    WINEVENT_CTX.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return;
        };

        match event {
            EVENT_SYSTEM_FOREGROUND => {
                // Immediately taint any held modifier in the Hook Thread.
                if ctx.hook_tid != 0 {
                    let _ = PostThreadMessageW(
                        ctx.hook_tid,
                        WM_APP_HOOK_FOREGROUND_CHANGED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                let fg = if !hwnd.0.is_null() {
                    hwnd
                } else {
                    GetForegroundWindow()
                };
                if !fg.0.is_null() {
                    evaluate_foreground(ctx, fg, true);
                }
            }

            EVENT_OBJECT_FOCUS => {
                // Coalesce rapid focus moves within 15ms to avoid needless IPC bursts.
                if ctx.last_focus_sync.elapsed() < FOCUS_COALESCE_WINDOW {
                    return;
                }
                ctx.last_focus_sync = Instant::now();
                let fg = GetForegroundWindow();
                if fg.0.is_null() {
                    return;
                }
                if fg.0 as isize != ctx.last_fg_hwnd {
                    evaluate_foreground(ctx, fg, true);
                } else if should_sync_tray(&ctx.shared) {
                    let _ = ctx.worker_tx.try_send(WorkerCmd::SyncForegroundMode);
                }
            }

            EVENT_OBJECT_NAMECHANGE => {
                // Only subscribed when a rule uses `title_contains`; filter strictly to top-level FG window.
                if id_object != 0 || hwnd.0.is_null() || hwnd.0 as isize != ctx.last_fg_hwnd {
                    return;
                }
                evaluate_foreground(ctx, hwnd, true);
            }

            EVENT_OBJECT_LOCATIONCHANGE => {
                // Only subscribed when `caret_or_bottom` anchor is active; filter strictly to OBJID_CARET.
                if id_object == OBJID_CARET.0 && !hwnd.0.is_null() {
                    ctx.shared.caret_tracker.record_caret_event(hwnd);
                }
            }

            _ => {}
        }
    });
}

fn should_sync_tray(shared: &SharedEngineState) -> bool {
    shared
        .config
        .read()
        .map(|c| c.feedback.tray_badge)
        .unwrap_or(false)
}

fn evaluate_foreground(ctx: &mut WinEventCtx, fg_hwnd: HWND, run_auto_switch: bool) {
    ctx.last_fg_hwnd = fg_hwnd.0 as isize;
    ctx.shared.caret_tracker.clear();

    let Some(info) = resolve_window_info(fg_hwnd) else {
        return;
    };

    let (policy, fullscreen_game_bypass, tray_badge) = {
        let win_ctx = WindowContext {
            process: info.process.clone(),
            class_name: info.class_name.clone(),
            title: info.title.clone(),
        };
        let policy = ctx
            .shared
            .rules
            .read()
            .map(|r| r.evaluate(&win_ctx))
            .unwrap_or_else(|_| {
                let cfg = ctx
                    .shared
                    .config
                    .read()
                    .map(|c| c.clone())
                    .unwrap_or_default();
                crate::engine::rules::RuleEngine::from_config(&cfg).evaluate(&win_ctx)
            });
        let (fs_bypass, tray) = ctx
            .shared
            .config
            .read()
            .map(|c| (c.keys.fullscreen_game_bypass, c.feedback.tray_badge))
            .unwrap_or((true, true));
        (policy, fs_bypass, tray)
    };

    let bypassed = should_bypass(&info.process, policy.behavior, fullscreen_game_bypass);
    let ignore_switch = policy.behavior == AppBehavior::IgnoreSwitch;

    // Publish lock-free policy updates to the Hook Thread atomics.
    ctx.shared.bypassed.store(bypassed, Ordering::Relaxed);
    ctx.shared
        .ignore_switch
        .store(ignore_switch, Ordering::Relaxed);
    ctx.shared
        .left_shift_action
        .store(encode_key_action(policy.left_shift), Ordering::Relaxed);
    ctx.shared
        .right_shift_action
        .store(encode_key_action(policy.right_shift), Ordering::Relaxed);
    ctx.shared
        .caps_lock_action
        .store(encode_caps_action(policy.caps_lock), Ordering::Relaxed);

    (ctx.shared.event_cb)(EngineEvent::ActiveWindowChanged {
        process: info.process,
        bypassed: bypassed || ignore_switch,
    });

    if ctx.shared.paused.load(Ordering::Relaxed) || bypassed || ignore_switch {
        return;
    }

    if run_auto_switch {
        match policy.on_focus {
            AppFocusAction::En => {
                let _ = ctx.worker_tx.try_send(WorkerCmd::FocusAutoSwitch {
                    target_mode: InputMode::En,
                    expected_fg: fg_hwnd.0 as isize,
                });
                return;
            }
            AppFocusAction::Cn => {
                let _ = ctx.worker_tx.try_send(WorkerCmd::FocusAutoSwitch {
                    target_mode: InputMode::Cn,
                    expected_fg: fg_hwnd.0 as isize,
                });
                return;
            }
            AppFocusAction::Keep => {}
        }
    }

    if tray_badge {
        let _ = ctx.worker_tx.try_send(WorkerCmd::SyncForegroundMode);
    }
}
