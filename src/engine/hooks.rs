use crate::config::{CapsAction, KeyAction};
use crate::engine::fsm::{
    InputEvent, ModifierState, MonotonicClock, MouseButton, SoloTapFsm, TrackedKey, VK_CAPITAL,
    VK_LSHIFT, VK_RSHIFT,
};
use crate::engine::ime_worker::{
    decode_caps_action, decode_key_action, SharedEngineState, WorkerCmd,
};
use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, PM_NOREMOVE,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER, WM_XBUTTONDOWN,
    WM_XBUTTONUP,
};

pub const WM_APP_HOOK_FOREGROUND_CHANGED: u32 = WM_APP + 10;
pub const WM_APP_HOOK_RESET: u32 = WM_APP + 11;

/// Magic `dwExtraInfo` tag ("MTP2") on all synthetic `SendInput` events emitted by ModeTap.
/// `low_level_keyboard_proc` short-circuits immediately on this tag to guarantee zero re-entrancy.
pub const MODETAP_EXTRA_INFO: usize = 0x4D54_5032;

/// Unassigned Win32 virtual key (same mask key used by AutoHotkey `#MenuMaskKey`) that cancels
/// native IME solo-Shift toggle detection (WeType / MS Pinyin) without producing text or side effects.
const VK_MASK_UNASSIGNED: u16 = 0xE8;

#[derive(Debug, Clone, Copy)]
struct ShiftReleaseSpec {
    vk: u16,
    scan_code: u16,
    is_extended: bool,
}

struct EmitJob {
    release: ShiftReleaseSpec,
    followup_cmd: Option<WorkerCmd>,
}

struct HookThreadContext {
    shared: Arc<SharedEngineState>,
    worker_tx: mpsc::SyncSender<WorkerCmd>,
    emit_tx: mpsc::Sender<EmitJob>,
    fsm: SoloTapFsm,
    clock: MonotonicClock,
}

thread_local! {
    static HOOK_CTX: RefCell<Option<HookThreadContext>> = const { RefCell::new(None) };
}

pub struct HookThreadHandle {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl HookThreadHandle {
    pub fn start(
        shared: Arc<SharedEngineState>,
        worker_tx: mpsc::SyncSender<WorkerCmd>,
    ) -> Result<Self, String> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, String>>(1);

        let join = thread::Builder::new()
            .name("modetap-input-hooks".to_string())
            .spawn(move || hook_thread_main(shared, worker_tx, ready_tx))
            .map_err(|e| format!("spawn input hook thread failed: {e}"))?;

        let thread_id = ready_rx
            .recv()
            .map_err(|_| "hook thread exited before ready".to_string())??;

        Ok(Self {
            thread_id,
            join: Some(join),
        })
    }

    pub fn thread_id(&self) -> u32 {
        self.thread_id
    }

    pub fn notify_reset(&self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_APP_HOOK_RESET, WPARAM(0), LPARAM(0));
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

fn hook_thread_main(
    shared: Arc<SharedEngineState>,
    worker_tx: mpsc::SyncSender<WorkerCmd>,
    ready_tx: mpsc::SyncSender<Result<u32, String>>,
) {
    let tid = unsafe { GetCurrentThreadId() };
    let initial_timeout = shared.tap_timeout_ms.load(Ordering::Relaxed) as u64;

    // Dedicated ultra-low-latency emitter thread with an UNBOUNDED channel so swallowed
    // Shift Up events are ALWAYS re-emitted in <0.5ms and NEVER blocked by IME IPC.
    let (emit_tx, emit_rx) = mpsc::channel::<EmitJob>();
    let emitter_worker_tx = worker_tx.clone();
    let emitter_join = match thread::Builder::new()
        .name("modetap-key-emitter".to_string())
        .spawn(move || key_emitter_loop(emit_rx, emitter_worker_tx))
    {
        Ok(h) => h,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("spawn key emitter thread failed: {e}")));
            return;
        }
    };

    HOOK_CTX.with(|slot| {
        *slot.borrow_mut() = Some(HookThreadContext {
            shared,
            worker_tx,
            emit_tx,
            fsm: SoloTapFsm::new(initial_timeout),
            clock: MonotonicClock::new(),
        });
    });

    let hmod = unsafe { GetModuleHandleW(None).ok() };

    let kb_hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(low_level_keyboard_proc),
            hmod.map(Into::into),
            0,
        )
    };
    let kb_hook = match kb_hook {
        Ok(h) => h,
        Err(e) => {
            HOOK_CTX.with(|slot| *slot.borrow_mut() = None);
            let _ = emitter_join.join();
            let _ = ready_tx.send(Err(format!(
                "SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"
            )));
            return;
        }
    };

    let mouse_hook = unsafe {
        SetWindowsHookExW(
            WH_MOUSE_LL,
            Some(low_level_mouse_proc),
            hmod.map(Into::into),
            0,
        )
    };
    let mouse_hook = match mouse_hook {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                let _ = UnhookWindowsHookEx(kb_hook);
            }
            HOOK_CTX.with(|slot| *slot.borrow_mut() = None);
            let _ = emitter_join.join();
            let _ = ready_tx.send(Err(format!("SetWindowsHookExW(WH_MOUSE_LL) failed: {e}")));
            return;
        }
    };

    // Force Win32 message queue creation before signaling ready so PostThreadMessageW never races.
    unsafe {
        let mut init_msg = MSG::default();
        let _ = PeekMessageW(&mut init_msg, None, WM_USER, WM_USER, PM_NOREMOVE);
    }

    let _ = ready_tx.send(Ok(tid));

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            match msg.message {
                WM_APP_HOOK_FOREGROUND_CHANGED => {
                    HOOK_CTX.with(|slot| {
                        if let Some(ctx) = slot.borrow_mut().as_mut() {
                            ctx.fsm.handle(InputEvent::ForegroundChanged);
                        }
                    });
                }
                WM_APP_HOOK_RESET => {
                    HOOK_CTX.with(|slot| {
                        if let Some(ctx) = slot.borrow_mut().as_mut() {
                            let t = ctx.shared.tap_timeout_ms.load(Ordering::Relaxed) as u64;
                            ctx.fsm.set_tap_timeout_ms(t);
                            ctx.fsm.handle(InputEvent::Reset);
                        }
                    });
                }
                _ => {}
            }
        }

        let _ = UnhookWindowsHookEx(mouse_hook);
        let _ = UnhookWindowsHookEx(kb_hook);
    }

    // Dropping HOOK_CTX closes emit_tx so key_emitter_loop drains any pending Shift Up and exits cleanly.
    HOOK_CTX.with(|slot| {
        *slot.borrow_mut() = None;
    });
    let _ = emitter_join.join();
}

fn key_emitter_loop(emit_rx: mpsc::Receiver<EmitJob>, worker_tx: mpsc::SyncSender<WorkerCmd>) {
    while let Ok(job) = emit_rx.recv() {
        emit_masked_shift_up(job.release);
        if let Some(cmd) = job.followup_cmd {
            let _ = worker_tx.try_send(cmd);
        }
    }
}

fn resolve_shift_scan_code(spec: ShiftReleaseSpec) -> u16 {
    if spec.scan_code != 0 {
        return spec.scan_code;
    }
    let mapped = unsafe { MapVirtualKeyW(spec.vk as u32, MAPVK_VK_TO_VSC) as u16 };
    if mapped != 0 {
        return mapped;
    }
    match spec.vk {
        VK_LSHIFT => 0x2A,
        VK_RSHIFT => 0x36,
        _ => 0,
    }
}

/// Atomically emits `[vkE8 down, vkE8 up, Shift Up]` off-hook tagged with `MODETAP_EXTRA_INFO`.
/// Because `vkE8` occurs while Shift is still logically held, WeType and MS Pinyin cancel their
/// native solo-Shift toggle before seeing `Shift Up`, and Shift releases immediately without sticking.
fn emit_masked_shift_up(spec: ShiftReleaseSpec) {
    let shift_scan = resolve_shift_scan_code(spec);
    let mut shift_up_flags = KEYEVENTF_KEYUP;
    if spec.is_extended {
        shift_up_flags |= KEYEVENTF_EXTENDEDKEY;
    }

    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_MASK_UNASSIGNED),
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: MODETAP_EXTRA_INFO,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_MASK_UNASSIGNED),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: MODETAP_EXTRA_INFO,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(spec.vk),
                    wScan: shift_scan,
                    dwFlags: shift_up_flags,
                    time: 0,
                    dwExtraInfo: MODETAP_EXTRA_INFO,
                },
            },
        },
    ];

    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Pure lock-free, allocation-free WH_KEYBOARD_LL callback (<100us).
/// Never runs SendMessageTimeoutW, disk I/O, or UI work on this thread.
unsafe extern "system" fn low_level_keyboard_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code < 0 {
        return CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param);
    }

    let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);

    // Zero re-entrancy / zero FSM pollution for ModeTap's own synthetic inputs.
    if kb.dwExtraInfo == MODETAP_EXTRA_INFO {
        return CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param);
    }

    let msg = w_param.0 as u32;
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

    if !is_down && !is_up {
        return CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param);
    }

    let vk = kb.vkCode as u16;
    let injected = (kb.flags.0 & LLKHF_INJECTED.0) != 0;
    let is_extended = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
    let scan_code = kb.scanCode as u16;
    let mut swallow = false;

    HOOK_CTX.with(|slot| {
        let mut borrow = slot.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return;
        };

        // Sync tap timeout cheaply from atomic (no locks).
        let timeout = ctx.shared.tap_timeout_ms.load(Ordering::Relaxed) as u64;
        if ctx.fsm.tap_timeout_ms() != timeout {
            ctx.fsm.set_tap_timeout_ms(timeout);
        }

        let paused = ctx.shared.paused.load(Ordering::Relaxed);
        let bypassed = ctx.shared.bypassed.load(Ordering::Relaxed);
        let ignore_switch = ctx.shared.ignore_switch.load(Ordering::Relaxed);
        let active = !paused && !bypassed && !ignore_switch;

        let caps_action = decode_caps_action(ctx.shared.caps_lock_action.load(Ordering::Relaxed));

        // If user remapped CapsLock away from Native, swallow physical VK_CAPITAL so OS doesn't toggle CapsLock.
        if active && !injected && vk == VK_CAPITAL && caps_action != CapsAction::Native {
            swallow = true;
        }

        let now_ms = ctx.clock.now_ms();
        let event = if is_down {
            InputEvent::KeyDown {
                vk,
                injected,
                now_ms,
            }
        } else {
            InputEvent::KeyUp {
                vk,
                injected,
                now_ms,
            }
        };

        // Self-heal any missed KeyUp/MouseButtonUp ghost bits before processing a tracked key.
        // Fast path (`has_any_other_down == false` and tracked key Idle) performs zero syscalls.
        if !injected {
            if let Some(tracked) = TrackedKey::from_vk(vk) {
                let needs_prune = ctx.fsm.has_any_other_down(vk)
                    || (is_down && ctx.fsm.state_of(tracked) != ModifierState::Idle);
                if needs_prune {
                    let keep_vk = if is_up { Some(vk) } else { None };
                    ctx.fsm.prune_stale_keys(|k| {
                        if keep_vk == Some(k) {
                            return true;
                        }
                        unsafe { (GetAsyncKeyState(k as i32) as u16 & 0x8000) != 0 }
                    });
                }
            }
        }

        let decision = ctx.fsm.handle(event);

        // Passively keep tray/HUD synced when user toggles native CapsLock.
        if !injected && is_up && vk == VK_CAPITAL && caps_action == CapsAction::Native && !paused {
            let _ = ctx.worker_tx.try_send(WorkerCmd::RefreshCapsState);
        }

        if !active {
            return;
        }

        let left_action = decode_key_action(ctx.shared.left_shift_action.load(Ordering::Relaxed));
        let right_action = decode_key_action(ctx.shared.right_shift_action.load(Ordering::Relaxed));

        // Resolve optional ModeTap trigger command from FSM decision.
        let trigger_cmd = match decision.trigger {
            Some(TrackedKey::LeftShift) if left_action != KeyAction::None => {
                Some(WorkerCmd::KeyTrigger {
                    action: left_action,
                    masked_shift_vk: None,
                })
            }
            Some(TrackedKey::RightShift) if right_action != KeyAction::None => {
                Some(WorkerCmd::KeyTrigger {
                    action: right_action,
                    masked_shift_vk: None,
                })
            }
            Some(TrackedKey::CapsLock) if caps_action != CapsAction::Native => {
                Some(WorkerCmd::CapsTrigger {
                    action: caps_action,
                })
            }
            _ => None,
        };

        // Safe swallow-and-reemit `vkE8` Shift Conflict Shield:
        // Only engage for a Shift key that is actively bound (and never when paused/RDP/game-bypassed).
        if let Some(mask_vk) = decision.mask_shift_up {
            let is_bound_shift = (mask_vk == VK_LSHIFT && left_action != KeyAction::None)
                || (mask_vk == VK_RSHIFT && right_action != KeyAction::None);
            if is_bound_shift {
                let followup_cmd = match trigger_cmd {
                    Some(WorkerCmd::KeyTrigger { action, .. }) => Some(WorkerCmd::KeyTrigger {
                        action,
                        masked_shift_vk: Some(mask_vk),
                    }),
                    Some(other) => Some(other),
                    None => Some(WorkerCmd::GuardUnintendedShiftFlip),
                };
                let job = EmitJob {
                    release: ShiftReleaseSpec {
                        vk: mask_vk,
                        scan_code,
                        is_extended,
                    },
                    followup_cmd,
                };
                // Only swallow raw Shift Up if the emitter accepted the job -> Shift can NEVER stick.
                if ctx.emit_tx.send(job).is_ok() {
                    swallow = true;
                }
                return;
            }
        }

        if let Some(cmd) = trigger_cmd {
            let _ = ctx.worker_tx.try_send(cmd);
        }
    });

    if swallow {
        LRESULT(1)
    } else {
        CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param)
    }
}

/// Pure lock-free WH_MOUSE_LL callback. Fast-paths WM_MOUSEMOVE immediately without
/// touching the FSM; only taints on mouse buttons and wheel scroll.
unsafe extern "system" fn low_level_mouse_proc(
    n_code: i32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if n_code < 0 {
        return CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param);
    }

    let msg = w_param.0 as u32;
    if msg == WM_MOUSEMOVE {
        return CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param);
    }

    let event = match msg {
        WM_LBUTTONDOWN => Some(InputEvent::MouseButtonDown(MouseButton::Left)),
        WM_LBUTTONUP => Some(InputEvent::MouseButtonUp(MouseButton::Left)),
        WM_RBUTTONDOWN => Some(InputEvent::MouseButtonDown(MouseButton::Right)),
        WM_RBUTTONUP => Some(InputEvent::MouseButtonUp(MouseButton::Right)),
        WM_MBUTTONDOWN => Some(InputEvent::MouseButtonDown(MouseButton::Middle)),
        WM_MBUTTONUP => Some(InputEvent::MouseButtonUp(MouseButton::Middle)),
        WM_XBUTTONDOWN => Some(InputEvent::MouseButtonDown(MouseButton::X1)),
        WM_XBUTTONUP => Some(InputEvent::MouseButtonUp(MouseButton::X1)),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Some(InputEvent::MouseWheel),
        _ => None,
    };

    if let Some(ev) = event {
        HOOK_CTX.with(|slot| {
            if let Some(ctx) = slot.borrow_mut().as_mut() {
                ctx.fsm.handle(ev);
            }
        });
    }

    CallNextHookEx(Some(HHOOK::default()), n_code, w_param, l_param)
}
