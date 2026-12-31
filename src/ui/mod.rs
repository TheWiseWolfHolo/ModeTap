pub mod fonts;
pub mod hud;
pub mod settings_window;
pub mod theme;
pub mod tray;

use crate::config::{AppConfig, DataPaths, InputMode, ThemePreference};
use crate::engine::CaretRect;
use crate::ui::hud::HudWindow;
use crate::ui::theme::{resolve_theme, ResolvedTheme};
use crate::ui::tray::{TrayIcon, WM_TRAY_CALLBACK};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, IsWindow, IsZoomed, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, TranslateMessage, HMENU, MSG, WM_APP, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_OVERLAPPED,
};

const DAEMON_UI_CLASS: PCWSTR = w!("ModeTapDaemonUiHost");
const WM_DAEMON_MSG: u32 = WM_APP + 10;
const WM_APP_TRAY_EVENT: u32 = WM_APP + 11;
const WM_APP_THEME_CHANGED: u32 = WM_APP + 12;
const WM_APP_TASKBAR_CREATED: u32 = WM_APP + 13;
const DWMWA_COLOR_DEFAULT: u32 = 0xFFFF_FFFF;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenSettings,
    TogglePause,
    Restart,
    Exit,
}

#[derive(Debug, Clone)]
pub enum UiDaemonMsg {
    UpdateState {
        mode: InputMode,
        paused: bool,
        show_hud: bool,
        caret_rect: Option<CaretRect>,
    },
    PreviewHud {
        mode: InputMode,
        theme_override: Option<ThemePreference>,
    },
    ConfigUpdated(AppConfig),
    Quit,
}

#[derive(Clone)]
pub struct DaemonUiHandle {
    hwnd_raw: Arc<AtomicIsize>,
    queue: Arc<Mutex<VecDeque<UiDaemonMsg>>>,
}

impl DaemonUiHandle {
    pub fn send(&self, msg: UiDaemonMsg) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(msg);
        }
        let raw = self.hwnd_raw.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_DAEMON_MSG, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Enables Win11 native dark context menu styling via uxtheme undocumented ordinals 135/133/136.
/// Guarded gracefully so missing ordinals or older Windows builds simply fall back without error.
fn enable_dark_menu_support(hwnd: HWND) {
    unsafe {
        let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
            return;
        };
        if let Some(proc) = GetProcAddress(uxtheme, PCSTR(135usize as *const u8)) {
            // SetPreferredAppMode(AllowDark = 1)
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
            let _ = set_mode(1);
        }
        if !hwnd.is_invalid() {
            if let Some(proc) = GetProcAddress(uxtheme, PCSTR(133usize as *const u8)) {
                // AllowDarkModeForWindow(hwnd, true)
                let allow_win: unsafe extern "system" fn(HWND, i32) -> i32 =
                    std::mem::transmute(proc);
                let _ = allow_win(hwnd, 1);
            }
        }
        if let Some(proc) = GetProcAddress(uxtheme, PCSTR(136usize as *const u8)) {
            // FlushMenuThemes()
            let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
            flush();
        }
    }
}

struct WindowBorderTint {
    last_hwnd: Option<HWND>,
}

impl WindowBorderTint {
    fn new() -> Self {
        Self { last_hwnd: None }
    }

    fn apply(&mut self, enabled: bool, paused: bool, mode: InputMode, theme: ResolvedTheme) {
        if !enabled || paused {
            self.clear();
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_invalid() || unsafe { IsZoomed(fg).as_bool() } {
            self.clear();
            return;
        }
        if let Some(prev) = self.last_hwnd {
            if prev != fg {
                restore_border_color(prev);
            }
        }
        let colorref = border_colorref(mode, theme);
        unsafe {
            let _ = DwmSetWindowAttribute(
                fg,
                DWMWA_BORDER_COLOR,
                (&colorref as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
        self.last_hwnd = Some(fg);
    }

    fn clear(&mut self) {
        if let Some(prev) = self.last_hwnd.take() {
            restore_border_color(prev);
        }
    }
}

impl Drop for WindowBorderTint {
    fn drop(&mut self) {
        self.clear();
    }
}

fn restore_border_color(hwnd: HWND) {
    unsafe {
        if !hwnd.is_invalid() && IsWindow(Some(hwnd)).as_bool() {
            let def = DWMWA_COLOR_DEFAULT;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&def as *const u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

fn border_colorref(mode: InputMode, theme: ResolvedTheme) -> u32 {
    let (r, g, b): (u8, u8, u8) = match (mode, theme) {
        (InputMode::Cn, ResolvedTheme::Light) => (0xB3, 0x64, 0x50),
        (InputMode::Cn, ResolvedTheme::Dark) => (0xC9, 0x7E, 0x6B),
        (InputMode::En, ResolvedTheme::Light) => (0x58, 0x70, 0x91),
        (InputMode::En, ResolvedTheme::Dark) => (0x7A, 0x95, 0xB8),
        (InputMode::Caps, ResolvedTheme::Light) => (0x9E, 0x7E, 0x44),
        (InputMode::Caps, ResolvedTheme::Dark) => (0xC2, 0xA3, 0x68),
    };
    ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
}

pub fn run_daemon_ui(
    initial_config: AppConfig,
    initial_mode: InputMode,
    on_ready: Box<dyn FnOnce(DaemonUiHandle) + Send>,
    on_tray_cmd: Arc<dyn Fn(TrayCommand) + Send + Sync>,
) -> Result<(), String> {
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(taskbar_created_msg, Ordering::Release);

    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(daemon_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: DAEMON_UI_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        CreateWindowExW(
            Default::default(),
            DAEMON_UI_CLASS,
            w!("ModeTap Daemon"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            Some(HMENU::default()),
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW daemon ui host failed: {e}"))?
    };

    enable_dark_menu_support(hwnd);

    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let hwnd_raw = Arc::new(AtomicIsize::new(hwnd.0 as isize));
    let handle = DaemonUiHandle {
        hwnd_raw: Arc::clone(&hwnd_raw),
        queue: Arc::clone(&queue),
    };

    let mut config = initial_config;
    let mut mode = initial_mode;
    let mut paused = false;
    let mut last_left_click = Instant::now() - Duration::from_secs(10);

    let mut tray_icon = TrayIcon::new(hwnd)?;
    tray_icon.add_or_update(
        mode,
        paused,
        config.feedback.tray_badge,
        config.general.language,
    );

    let mut hud_window = HudWindow::new()?;
    let mut border_tint = WindowBorderTint::new();

    on_ready(handle);

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd == hud_window.hwnd() {
                hud_window.on_timer(msg.wParam.0);
                continue;
            }

            if msg.hwnd == hwnd {
                match msg.message {
                    WM_DAEMON_MSG => {
                        let drained: Vec<UiDaemonMsg> = queue
                            .lock()
                            .map(|mut q| q.drain(..).collect())
                            .unwrap_or_default();

                        let mut should_quit = false;
                        for item in drained {
                            match item {
                                UiDaemonMsg::UpdateState {
                                    mode: new_mode,
                                    paused: new_paused,
                                    show_hud,
                                    caret_rect,
                                } => {
                                    let changed = new_mode != mode || new_paused != paused;
                                    mode = new_mode;
                                    paused = new_paused;
                                    if changed {
                                        tray_icon.add_or_update(
                                            mode,
                                            paused,
                                            config.feedback.tray_badge,
                                            config.general.language,
                                        );
                                    }
                                    let resolved = resolve_theme(config.feedback.theme, None);
                                    border_tint.apply(
                                        config.feedback.window_border,
                                        paused,
                                        mode,
                                        resolved,
                                    );
                                    if paused {
                                        hud_window.hide();
                                    } else if show_hud && config.feedback.hud.enabled {
                                        hud_window.show(
                                            &config.feedback.hud,
                                            mode,
                                            resolved,
                                            caret_rect,
                                            false,
                                        );
                                    }
                                }
                                UiDaemonMsg::PreviewHud {
                                    mode: preview_mode,
                                    theme_override,
                                } => {
                                    let resolved =
                                        resolve_theme(config.feedback.theme, theme_override);
                                    hud_window.show(
                                        &config.feedback.hud,
                                        preview_mode,
                                        resolved,
                                        None,
                                        false,
                                    );
                                }
                                UiDaemonMsg::ConfigUpdated(new_cfg) => {
                                    config = new_cfg;
                                    tray_icon.add_or_update(
                                        mode,
                                        paused,
                                        config.feedback.tray_badge,
                                        config.general.language,
                                    );
                                    let resolved = resolve_theme(config.feedback.theme, None);
                                    border_tint.apply(
                                        config.feedback.window_border,
                                        paused,
                                        mode,
                                        resolved,
                                    );
                                    if !config.feedback.hud.enabled {
                                        hud_window.hide();
                                    }
                                }
                                UiDaemonMsg::Quit => {
                                    should_quit = true;
                                }
                            }
                        }
                        if should_quit {
                            hud_window.hide();
                            border_tint.clear();
                            PostQuitMessage(0);
                            break;
                        }
                        continue;
                    }
                    WM_APP_TRAY_EVENT => {
                        let event = msg.wParam.0 as u32;
                        if event == WM_LBUTTONUP {
                            if last_left_click.elapsed() >= Duration::from_millis(280) {
                                last_left_click = Instant::now();
                                on_tray_cmd(TrayCommand::OpenSettings);
                            }
                        } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                            if let Some(cmd) =
                                tray_icon.show_context_menu(paused, config.general.language)
                            {
                                on_tray_cmd(cmd);
                            }
                        }
                        continue;
                    }
                    WM_APP_THEME_CHANGED => {
                        enable_dark_menu_support(hwnd);
                        tray_icon.add_or_update(
                            mode,
                            paused,
                            config.feedback.tray_badge,
                            config.general.language,
                        );
                        continue;
                    }
                    WM_APP_TASKBAR_CREATED => {
                        tray_icon.re_register(
                            mode,
                            paused,
                            config.feedback.tray_badge,
                            config.general.language,
                        );
                        continue;
                    }
                    _ => {}
                }
            }

            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        hwnd_raw.store(0, Ordering::Release);
        hud_window.hide();
        border_tint.clear();
        drop(tray_icon);
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

pub fn run_settings_window(
    pipe_name: String,
    data_paths: DataPaths,
    theme_override: Option<ThemePreference>,
) -> Result<(), String> {
    settings_window::run_settings_window(pipe_name, data_paths, theme_override)
}

pub fn run_preview_hud(
    config: &AppConfig,
    mode: InputMode,
    theme_override: Option<ThemePreference>,
    hold_ms: u32,
) -> Result<(), String> {
    hud::run_preview_hud(config, mode, theme_override, hold_ms)
}

/// Receives `SendMessage`-delivered tray callbacks, theme changes, and Explorer `TaskbarCreated`
/// broadcasts and forwards them onto the daemon's queued message loop so `GetMessageW` handles
/// them cleanly without blocking Explorer or causing WndProc re-entrancy.
unsafe extern "system" fn daemon_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TRAY_CALLBACK {
        let event = (lparam.0 as u32) & 0xFFFF;
        if event == WM_LBUTTONUP || event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
            let _ = PostMessageW(
                Some(hwnd),
                WM_APP_TRAY_EVENT,
                WPARAM(event as usize),
                LPARAM(0),
            );
        }
        return LRESULT(0);
    }

    if msg == WM_SETTINGCHANGE {
        let _ = PostMessageW(Some(hwnd), WM_APP_THEME_CHANGED, WPARAM(0), LPARAM(0));
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
    if tb_msg != 0 && msg == tb_msg {
        let _ = PostMessageW(Some(hwnd), WM_APP_TASKBAR_CREATED, WPARAM(0), LPARAM(0));
        return LRESULT(0);
    }

    match msg {
        WM_CLOSE => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
