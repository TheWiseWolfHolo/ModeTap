use crate::config::{
    load_or_init_config, save_config, serialize_config, AppConfig, DataPaths, InputMode, Language,
    ThemePreference, APP_VERSION,
};
use crate::ipc::{self, DaemonStateSnapshot, IpcRequest, IpcResponse};
use crate::ui::hud;
use crate::ui::theme::{apply_window_theme, resolve_theme, system_apps_theme, ResolvedTheme};
use crate::ui::tray::load_embedded_icon_sized;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::sync::mpsc;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Controller2, ICoreWebView2Environment, COREWEBVIEW2_COLOR,
};
use webview2_com::{
    take_pwstr, wait_with_pump, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, GetSystemMetrics, IsIconic, MessageBoxW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, ShowWindow, TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW,
    HMENU, ICON_BIG, ICON_SMALL, MB_ICONERROR, MB_OK, MINMAXINFO, MSG, SM_CXICON, SM_CXSCREEN,
    SM_CXSMICON, SM_CYSCREEN, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_GETMINMAXINFO, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WNDCLASSEXW, WS_EX_APPWINDOW,
    WS_OVERLAPPEDWINDOW,
};

const SETTINGS_HTML: &str = include_str!("../../ui/settings.html");
const SETTINGS_CLASS_NAME: PCWSTR = w!("ModeTapSettingsHost");
const BASE_WIDTH_DP: i32 = 760;
const BASE_HEIGHT_DP: i32 = 540;
const MIN_WIDTH_DP: i32 = 640;
const MIN_HEIGHT_DP: i32 = 460;

struct SettingsHostState {
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    theme_override: Option<ThemePreference>,
    config_theme: ThemePreference,
}

thread_local! {
    static HOST_STATE: RefCell<Option<SettingsHostState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn run_settings_window(
    pipe_name: String,
    data_paths: DataPaths,
    theme_override: Option<ThemePreference>,
) -> Result<(), String> {
    // Enforce single-instance Settings window.
    unsafe {
        if let Ok(existing) = FindWindowW(SETTINGS_CLASS_NAME, PCWSTR::null()) {
            if !existing.is_invalid() {
                if IsIconic(existing).as_bool() {
                    let _ = ShowWindow(existing, SW_RESTORE);
                } else {
                    let _ = ShowWindow(existing, SW_SHOW);
                }
                let _ = SetForegroundWindow(existing);
                return Ok(());
            }
        }
    }

    let initial_cfg = load_or_init_config(&data_paths).unwrap_or_default();
    let initial_cfg_theme = initial_cfg.feedback.theme;
    let initial_lang = initial_cfg.general.language;
    let initial_resolved = resolve_theme(initial_cfg_theme, theme_override);

    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_inited = com_hr.is_ok();

    let result = run_settings_inner(
        pipe_name,
        data_paths,
        theme_override,
        initial_cfg_theme,
        initial_lang,
        initial_resolved,
    );

    HOST_STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    if com_inited {
        unsafe {
            CoUninitialize();
        }
    }
    result
}

fn run_settings_inner(
    pipe_name: String,
    data_paths: DataPaths,
    theme_override: Option<ThemePreference>,
    initial_cfg_theme: ThemePreference,
    initial_lang: Language,
    initial_resolved: ResolvedTheme,
) -> Result<(), String> {
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(initial_resolved.canvas_colorref())) };

    let (hinst, class_registered, hwnd) = unsafe {
        let hinst = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => {
                if !bg_brush.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(bg_brush.0));
                }
                return Err(format!("GetModuleHandleW: {e}"));
            }
        };
        let sys_dpi = GetDpiForSystem().max(96);
        let big_sz = GetSystemMetricsForDpi(SM_CXICON, sys_dpi).max(32);
        let sm_sz = GetSystemMetricsForDpi(SM_CXSMICON, sys_dpi).max(16);
        let icon_big = load_embedded_icon_sized(false, big_sz, big_sz);
        let icon_sm = load_embedded_icon_sized(false, sm_sz, sm_sz);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(settings_wnd_proc),
            hInstance: hinst.into(),
            hIcon: icon_big,
            hIconSm: icon_sm,
            hbrBackground: bg_brush,
            lpszClassName: SETTINGS_CLASS_NAME,
            ..Default::default()
        };
        let class_registered = RegisterClassExW(&wc) != 0;
        // When RegisterClassExW succeeds, Windows owns hbrBackground and deletes it automatically on UnregisterClassW.
        // Only delete bg_brush manually if class registration did not take ownership.
        if !class_registered && !bg_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        }

        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1024);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(768);
        let w = BASE_WIDTH_DP;
        let h = BASE_HEIGHT_DP;
        let x = ((screen_w - w) / 2).max(40);
        let y = ((screen_h - h) / 2).max(40);

        let hwnd = match CreateWindowExW(
            WS_EX_APPWINDOW,
            SETTINGS_CLASS_NAME,
            w!("ModeTap"),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            Some(HMENU::default()),
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                if class_registered {
                    let _ = UnregisterClassW(SETTINGS_CLASS_NAME, Some(hinst.into()));
                }
                return Err(format!("CreateWindowExW settings failed: {e}"));
            }
        };

        // Scale initial window to monitor DPI cleanly.
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        if dpi != 96 {
            let scaled_w = (BASE_WIDTH_DP * dpi) / 96;
            let scaled_h = (BASE_HEIGHT_DP * dpi) / 96;
            let sx = ((screen_w - scaled_w) / 2).max(24);
            let sy = ((screen_h - scaled_h) / 2).max(24);
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                None,
                sx,
                sy,
                scaled_w,
                scaled_h,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
        }

        let win_big_sz = GetSystemMetricsForDpi(SM_CXICON, dpi as u32).max(32);
        let win_sm_sz = GetSystemMetricsForDpi(SM_CXSMICON, dpi as u32).max(16);
        let win_big = load_embedded_icon_sized(false, win_big_sz, win_big_sz);
        let win_sm = load_embedded_icon_sized(false, win_sm_sz, win_sm_sz);
        if !win_big.is_invalid() {
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(win_big.0 as isize)),
            );
        }
        if !win_sm.is_invalid() {
            let _ = windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(win_sm.0 as isize)),
            );
        }

        apply_window_theme(hwnd, initial_resolved);
        (hinst, class_registered, hwnd)
    };

    HOST_STATE.with(|cell| {
        *cell.borrow_mut() = Some(SettingsHostState {
            controller: None,
            webview: None,
            theme_override,
            config_theme: initial_cfg_theme,
        });
    });

    // Keep WebView2 user data strictly inside data_paths.root\webview2
    let _ = data_paths.ensure_dirs();
    let wv_data_dir = data_paths.root.join("webview2");
    let _ = std::fs::create_dir_all(&wv_data_dir);

    let (controller, webview) = match init_webview2(hwnd, &wv_data_dir) {
        Ok(pair) => pair,
        Err(e) => {
            show_webview2_error_dialog(&data_paths, initial_lang, &e);
            unsafe {
                let _ = DestroyWindow(hwnd);
                if class_registered {
                    let _ = UnregisterClassW(SETTINGS_CLASS_NAME, Some(hinst.into()));
                }
            }
            return Err(e);
        }
    };

    // Apply zero-flash background color & tighten browser chrome
    set_controller_bg(&controller, initial_resolved);
    unsafe {
        if let Ok(settings) = webview.Settings() {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetAreDevToolsEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
            let _ = settings.SetIsZoomControlEnabled(false);
        }
        let mut rect = RECT::default();
        let _ = GetClientRect(hwnd, &mut rect);
        let _ = controller.SetBounds(rect);
        let _ = controller.SetIsVisible(true);
    }

    // Inject initial theme and version before document scripts execute -> zero white flash
    let forced_json = match theme_override {
        Some(ThemePreference::Light) => "\"light\"",
        Some(ThemePreference::Dark) => "\"dark\"",
        _ => "null",
    };
    let system_lang = if Language::Auto.is_chinese() {
        "zh-CN"
    } else {
        "en-US"
    };
    let init_script = format!(
        "window.__MODETAP_INIT__ = {{ forced_theme: {forced_json}, system_theme: \"{}\", system_lang: \"{system_lang}\", version: \"{APP_VERSION}\" }};",
        system_apps_theme().as_str()
    );
    let init_script_w = to_wide(&init_script);
    unsafe {
        let _ = webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(init_script_w.as_ptr()), None);
    }

    // Wire JS <-> Rust RPC Bridge
    let pipe_for_cb = pipe_name.clone();
    let paths_for_cb = data_paths.clone();
    let hwnd_for_cb = hwnd;
    let ctrl_for_cb = controller.clone();
    let msg_handler = WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
        let (Some(wv), Some(args)) = (sender, args) else {
            return Ok(());
        };
        let mut raw_pwstr = PWSTR::null();
        let ok = unsafe { args.TryGetWebMessageAsString(&mut raw_pwstr).is_ok() };
        if !ok || raw_pwstr.is_null() {
            return Ok(());
        }
        let raw = take_pwstr(raw_pwstr);
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            let id = val.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let cmd = val.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
            let payload = val.get("payload").cloned().unwrap_or(Value::Null);

            let resp = handle_js_rpc(
                cmd,
                payload,
                &pipe_for_cb,
                &paths_for_cb,
                hwnd_for_cb,
                &ctrl_for_cb,
                theme_override,
            );
            let reply = match resp {
                Ok(data) => json!({ "id": id, "ok": true, "data": data }),
                Err(err) => json!({ "id": id, "ok": false, "error": err }),
            };
            let reply_w = to_wide(&reply.to_string());
            unsafe {
                let _ = wv.PostWebMessageAsJson(PCWSTR(reply_w.as_ptr()));
            }
        }
        Ok(())
    }));

    let mut msg_token = 0i64;
    unsafe {
        let _ = webview.add_WebMessageReceived(&msg_handler, &mut msg_token);
    }

    // Show window cleanly as soon as navigation completes (zero blank paint)
    let hwnd_nav = hwnd;
    let nav_handler = NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
        unsafe {
            let _ = ShowWindow(hwnd_nav, SW_SHOW);
            let _ = SetForegroundWindow(hwnd_nav);
        }
        Ok(())
    }));
    let mut nav_token = 0i64;
    unsafe {
        let _ = webview.add_NavigationCompleted(&nav_handler, &mut nav_token);
    }

    HOST_STATE.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.controller = Some(controller.clone());
            st.webview = Some(webview.clone());
        }
    });

    let html_w = to_wide(SETTINGS_HTML);
    let nav_res = unsafe { webview.NavigateToString(PCWSTR(html_w.as_ptr())) };
    if let Err(e) = nav_res {
        unsafe {
            let _ = DestroyWindow(hwnd);
            if class_registered {
                let _ = UnregisterClassW(SETTINGS_CLASS_NAME, Some(hinst.into()));
            }
        }
        return Err(format!("NavigateToString failed: {e}"));
    }
    unsafe {
        // Also ensure window becomes visible even if navigation event fires late.
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    // Pump message loop until window closes; exiting frees 100% of WebView2 RAM.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if class_registered {
            let _ = UnregisterClassW(SETTINGS_CLASS_NAME, Some(hinst.into()));
        }
    }

    Ok(())
}

fn init_webview2(
    hwnd: HWND,
    wv_data_dir: &std::path::Path,
) -> Result<(ICoreWebView2Controller, ICoreWebView2), String> {
    let wv_data_wide = to_wide(&wv_data_dir.to_string_lossy());

    // Step 1: Create WebView2 Environment
    let (env_tx, env_rx) = mpsc::channel::<Result<ICoreWebView2Environment, String>>();
    let env_handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |res, env| {
            let out = match res {
                Ok(()) => env.ok_or_else(|| "WebView2 environment was null".to_string()),
                Err(e) => Err(format!("WebView2 environment error: {e}")),
            };
            let _ = env_tx.send(out);
            Ok(())
        }));

    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR(wv_data_wide.as_ptr()),
            None,
            &env_handler,
        )
        .map_err(|e| format!("CreateCoreWebView2EnvironmentWithOptions failed: {e}"))?;
    }

    let env = wait_with_pump(env_rx).map_err(|e| format!("WebView2 env wait failed: {e}"))??;

    // Step 2: Create Controller
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<Result<ICoreWebView2Controller, String>>();
    let ctrl_handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |res, ctrl| {
            let out = match res {
                Ok(()) => ctrl.ok_or_else(|| "WebView2 controller was null".to_string()),
                Err(e) => Err(format!("WebView2 controller error: {e}")),
            };
            let _ = ctrl_tx.send(out);
            Ok(())
        }));

    unsafe {
        env.CreateCoreWebView2Controller(hwnd, &ctrl_handler)
            .map_err(|e| format!("CreateCoreWebView2Controller failed: {e}"))?;
    }

    let controller =
        wait_with_pump(ctrl_rx).map_err(|e| format!("WebView2 controller wait failed: {e}"))??;

    let webview = unsafe {
        controller
            .CoreWebView2()
            .map_err(|e| format!("CoreWebView2 failed: {e}"))?
    };

    Ok((controller, webview))
}

fn show_webview2_error_dialog(data_paths: &DataPaths, lang: Language, err: &str) {
    let (title, body) = if lang.is_chinese() {
        (
            "ModeTap 设置",
            format!(
                "无法打开 ModeTap 设置窗口：系统缺少 Microsoft Edge WebView2 Runtime 或初始化失败。\n\n\
                 请先安装 Microsoft Edge WebView2 Runtime：\n\
                 https://developer.microsoft.com/microsoft-edge/webview2/\n\n\
                 也可以直接编辑配置文件：\n\
                 {}\n\n\
                 错误详情：{err}",
                data_paths.config_file.display()
            ),
        )
    } else {
        (
            "ModeTap Settings",
            format!(
                "ModeTap could not open the Settings window because Microsoft Edge WebView2 Runtime is missing or failed to initialize.\n\n\
                 Install the Evergreen WebView2 Runtime from:\n\
                 https://developer.microsoft.com/microsoft-edge/webview2/\n\n\
                 You can also edit your configuration directly at:\n\
                 {}\n\n\
                 Details: {err}",
                data_paths.config_file.display()
            ),
        )
    };
    let title_w = to_wide(title);
    let body_w = to_wide(&body);
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(body_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn set_controller_bg(controller: &ICoreWebView2Controller, theme: ResolvedTheme) {
    if let Ok(ctrl2) = controller.cast::<ICoreWebView2Controller2>() {
        let (r, g, b) = theme.canvas_rgb();
        let color = COREWEBVIEW2_COLOR {
            A: 255,
            R: r,
            G: g,
            B: b,
        };
        unsafe {
            let _ = ctrl2.SetDefaultBackgroundColor(color);
        }
    }
}

fn handle_js_rpc(
    cmd: &str,
    payload: Value,
    pipe_name: &str,
    data_paths: &DataPaths,
    hwnd: HWND,
    controller: &ICoreWebView2Controller,
    cli_theme_override: Option<ThemePreference>,
) -> Result<Value, String> {
    match cmd {
        "get_state" => {
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::GetState)
            {
                return Ok(enrich_snapshot_with_theme(data, cli_theme_override));
            }
            // Standalone fallback when daemon is not running (e.g., visual verification runs)
            let cfg = load_or_init_config(data_paths)?;
            let diag = crate::diagnostics::run_diagnostics(None, cfg.general.language);
            let snap = DaemonStateSnapshot {
                pid: std::process::id(),
                version: APP_VERSION.to_string(),
                paused: false,
                current_mode: InputMode::En,
                last_switch_latency_ms: None,
                last_switch_error: None,
                is_elevated: crate::diagnostics::is_process_elevated(),
                data_dir: data_paths.root.to_string_lossy().to_string(),
                config_path: data_paths.config_file.to_string_lossy().to_string(),
                config: cfg,
                diagnostics: diag,
            };
            let val = serde_json::to_value(snap).map_err(|e| e.to_string())?;
            Ok(enrich_snapshot_with_theme(val, cli_theme_override))
        }
        "save_config" => {
            let cfg_val = payload.get("config").cloned().unwrap_or(payload);
            let mut cfg: AppConfig =
                serde_json::from_value(cfg_val).map_err(|e| format!("invalid config: {e}"))?;
            cfg.normalize();

            HOST_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.config_theme = cfg.feedback.theme;
                    let resolved = resolve_theme(st.config_theme, st.theme_override);
                    apply_window_theme(hwnd, resolved);
                    set_controller_bg(controller, resolved);
                }
            });

            match ipc::send_request(
                pipe_name,
                &IpcRequest::SaveConfig {
                    config: cfg.clone(),
                },
            ) {
                Ok(IpcResponse::Ok { data }) => return Ok(data),
                Ok(IpcResponse::Error { message }) => return Err(message),
                Err(_) => {}
            }
            save_config(data_paths, &cfg)?;
            let diag = crate::diagnostics::run_diagnostics(None, cfg.general.language);
            Ok(json!({ "saved": true, "diagnostics": diag }))
        }
        "set_paused" => {
            let paused = payload
                .get("paused")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::SetPaused { paused })
            {
                return Ok(data);
            }
            Ok(json!({ "paused": paused }))
        }
        "preview_hud" => {
            let mode_str = payload.get("mode").and_then(|v| v.as_str()).unwrap_or("cn");
            let mode = InputMode::parse_loose(mode_str).unwrap_or(InputMode::Cn);
            let theme_ov = payload
                .get("theme")
                .or_else(|| payload.get("theme_override"))
                .and_then(|v| v.as_str())
                .and_then(|s| match s {
                    "light" => Some(ThemePreference::Light),
                    "dark" => Some(ThemePreference::Dark),
                    "auto" => Some(ThemePreference::Auto),
                    _ => None,
                })
                .or(cli_theme_override);

            if let Ok(IpcResponse::Ok { data }) = ipc::send_request(
                pipe_name,
                &IpcRequest::PreviewHud {
                    mode,
                    theme_override: theme_ov,
                },
            ) {
                return Ok(data);
            }
            // Standalone preview fallback on background thread
            if let Ok(cfg) = load_or_init_config(data_paths) {
                std::thread::spawn(move || {
                    let _ = hud::run_preview_hud(&cfg, mode, theme_ov, 1100);
                });
            }
            Ok(json!({ "previewed": true }))
        }
        "list_running_apps" => {
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::ListRunningApps)
            {
                return Ok(data);
            }
            let apps = crate::app_list::list_running_apps();
            serde_json::to_value(apps).map_err(|e| e.to_string())
        }
        "run_diagnostics" => {
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::RunDiagnostics)
            {
                return Ok(data);
            }
            let lang = load_or_init_config(data_paths)
                .map(|c| c.general.language)
                .unwrap_or_default();
            let diag = crate::diagnostics::run_diagnostics(None, lang);
            serde_json::to_value(diag).map_err(|e| e.to_string())
        }
        "open_data_dir" => {
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::OpenDataDir)
            {
                return Ok(data);
            }
            shell_open(&data_paths.root.to_string_lossy());
            Ok(json!({ "opened": true }))
        }
        "open_ms_settings" => {
            let uri = payload
                .get("uri")
                .and_then(|v| v.as_str())
                .unwrap_or("ms-settings:regionlanguage");
            shell_open(uri);
            Ok(json!({ "opened": true }))
        }
        "create_shortcuts" => {
            let start_menu = payload
                .get("start_menu")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let desktop = payload
                .get("desktop")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Ok(IpcResponse::Ok { data }) = ipc::send_request(
                pipe_name,
                &IpcRequest::CreateShortcuts {
                    start_menu,
                    desktop,
                },
            ) {
                return Ok(data);
            }
            Ok(json!({ "created": false }))
        }
        "export_config" => {
            if let Ok(IpcResponse::Ok { data }) =
                ipc::send_request(pipe_name, &IpcRequest::ExportConfig)
            {
                return Ok(data);
            }
            let cfg = load_or_init_config(data_paths)?;
            let toml_text = serialize_config(&cfg)?;
            let backup_dir = data_paths.root.join("backups");
            let _ = std::fs::create_dir_all(&backup_dir);
            let out = backup_dir.join("config-export.toml");
            let _ = std::fs::write(&out, &toml_text);
            Ok(json!({ "path": out.to_string_lossy(), "toml": toml_text }))
        }
        "import_config" => {
            let toml_text = payload
                .get("toml_text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if toml_text.trim().is_empty() {
                return Err("empty config text".to_string());
            }
            match ipc::send_request(
                pipe_name,
                &IpcRequest::ImportConfig {
                    toml_text: toml_text.clone(),
                },
            ) {
                Ok(IpcResponse::Ok { data }) => {
                    if let Some(theme_val) = data
                        .pointer("/config/feedback/theme")
                        .and_then(|v| serde_json::from_value::<ThemePreference>(v.clone()).ok())
                    {
                        HOST_STATE.with(|cell| {
                            if let Some(st) = cell.borrow_mut().as_mut() {
                                st.config_theme = theme_val;
                                let resolved = resolve_theme(st.config_theme, st.theme_override);
                                apply_window_theme(hwnd, resolved);
                                set_controller_bg(controller, resolved);
                            }
                        });
                    }
                    return Ok(data);
                }
                Ok(IpcResponse::Error { message }) => return Err(message),
                Err(_) => {}
            }
            let mut cfg: AppConfig =
                toml::from_str(&toml_text).map_err(|e| format!("parse toml failed: {e}"))?;
            cfg.normalize();
            HOST_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.config_theme = cfg.feedback.theme;
                    let resolved = resolve_theme(st.config_theme, st.theme_override);
                    apply_window_theme(hwnd, resolved);
                    set_controller_bg(controller, resolved);
                }
            });
            save_config(data_paths, &cfg)?;
            let diag = crate::diagnostics::run_diagnostics(None, cfg.general.language);
            Ok(json!({ "config": cfg, "diagnostics": diag }))
        }
        "restart_daemon" => {
            let _ = ipc::send_request(pipe_name, &IpcRequest::RestartDaemon);
            Ok(json!({ "restarting": true }))
        }
        "set_theme_override" => {
            let pref = match payload.get("theme").and_then(|v| v.as_str()) {
                Some("light") => ThemePreference::Light,
                Some("dark") => ThemePreference::Dark,
                _ => ThemePreference::Auto,
            };
            HOST_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.config_theme = pref;
                    st.theme_override = None;
                    let resolved = resolve_theme(st.config_theme, st.theme_override);
                    apply_window_theme(hwnd, resolved);
                    set_controller_bg(controller, resolved);
                }
            });
            Ok(json!({ "theme": pref }))
        }
        _ => Err(format!("unknown command: {cmd}")),
    }
}

fn enrich_snapshot_with_theme(
    mut val: Value,
    cli_theme_override: Option<ThemePreference>,
) -> Value {
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "system_theme".to_string(),
            Value::String(system_apps_theme().as_str().to_string()),
        );
        if let Some(ov) = cli_theme_override {
            let s = match ov {
                ThemePreference::Light => Some("light"),
                ThemePreference::Dark => Some("dark"),
                ThemePreference::Auto => None,
            };
            if let Some(s) = s {
                obj.insert("forced_theme".to_string(), Value::String(s.to_string()));
            }
        }
    }
    val
}

fn shell_open(target: &str) {
    let op = w!("open");
    let file = to_wide(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            op,
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOW,
        );
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            HOST_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    if let Some(ctrl) = st.controller.as_ref() {
                        let mut rc = RECT::default();
                        let _ = GetClientRect(hwnd, &mut rc);
                        let _ = ctrl.SetBounds(rc);
                    }
                }
            });
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            info.ptMinTrackSize.x = (MIN_WIDTH_DP * dpi) / 96;
            info.ptMinTrackSize.y = (MIN_HEIGHT_DP * dpi) / 96;
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = *(lparam.0 as *const RECT);
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
            );
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            HOST_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    let resolved = resolve_theme(st.config_theme, st.theme_override);
                    apply_window_theme(hwnd, resolved);
                    if let Some(ctrl) = st.controller.as_ref() {
                        set_controller_bg(ctrl, resolved);
                    }
                    if let Some(wv) = st.webview.as_ref() {
                        let ev = json!({
                            "event": "theme_changed",
                            "payload": { "system_theme": system_apps_theme().as_str() }
                        });
                        let w = to_wide(&ev.to_string());
                        let _ = wv.PostWebMessageAsJson(PCWSTR(w.as_ptr()));
                    }
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            HOST_STATE.with(|cell| {
                if let Some(mut st) = cell.borrow_mut().take() {
                    if let Some(ctrl) = st.controller.take() {
                        let _ = ctrl.Close();
                    }
                }
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
