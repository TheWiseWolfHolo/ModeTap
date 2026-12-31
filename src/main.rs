#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod app_list;
pub mod autostart;
pub mod config;
pub mod diagnostics;
pub mod engine;
pub mod ipc;
pub mod ui;

use crate::config::{AppConfig, DataPaths, InputMode, ThemePreference, APP_NAME, APP_VERSION};
use crate::engine::{EngineEvent, EngineHandle};
use crate::ipc::{DaemonStateSnapshot, IpcRequest, IpcResponse};
use crate::ui::{DaemonUiHandle, TrayCommand, UiDaemonMsg};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

static LOG_FILE: OnceLock<Mutex<PathBuf>> = OnceLock::new();

pub fn init_logging(paths: &DataPaths) {
    let _ = paths.ensure_dirs();
    let log_path = paths.logs_dir.join("modetap.log");
    let _ = LOG_FILE.set(Mutex::new(log_path));
}

pub fn log_line(level: &str, msg: &str) {
    let Some(lock) = LOG_FILE.get() else {
        return;
    };
    let Ok(path) = lock.lock() else {
        return;
    };
    if let Ok(meta) = fs::metadata(&*path) {
        if meta.len() > 2 * 1024 * 1024 {
            let old = path.with_extension("log.old");
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&*path, &old);
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&*path) {
        let _ = writeln!(f, "[{secs}] [{level}] {msg}");
    }
}

struct DaemonShared {
    config: AppConfig,
    paused: bool,
    current_mode: InputMode,
    last_switch_latency_ms: Option<f64>,
    last_switch_error: Option<String>,
    last_uipi_denied_process: Option<String>,
    ui_handle: Option<DaemonUiHandle>,
    engine: Option<Arc<EngineHandle>>,
}

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance(mutex_name: &str) -> Result<Option<SingleInstanceGuard>, String> {
    let wide: Vec<u16> = mutex_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(wide.as_ptr()))
            .map_err(|e| format!("CreateMutexW failed: {e}"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return Ok(None);
        }
        Ok(Some(SingleInstanceGuard(handle)))
    }
}

fn wait_for_pid_exit(pid: u32, timeout_ms: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(handle, timeout_ms);
            let _ = CloseHandle(handle);
        }
    }
}

fn acquire_single_instance_with_retry(
    mutex_name: &str,
    retry: bool,
) -> Result<Option<SingleInstanceGuard>, String> {
    let attempts = if retry { 40 } else { 1 };
    for attempt in 0..attempts {
        if let Some(guard) = acquire_single_instance(mutex_name)? {
            return Ok(Some(guard));
        }
        if attempt + 1 < attempts {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(None)
}

fn stale_old_binary_path() -> Option<PathBuf> {
    let current_exe = std::env::current_exe().ok()?;
    let file_name = current_exe.file_name()?.to_str()?;
    if file_name.len() > 4 && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".old") {
        return None;
    }
    Some(current_exe.with_file_name(format!("{file_name}.old")))
}

fn resolve_restart_exe(current_exe: &Path) -> PathBuf {
    if let Some(file_name) = current_exe.file_name().and_then(|s| s.to_str()) {
        if file_name.len() > 4 && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".old") {
            let stripped = &file_name[..file_name.len() - 4];
            let candidate = current_exe.with_file_name(stripped);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    current_exe.to_path_buf()
}

fn cleanup_stale_old_binary() {
    let Some(old_path) = stale_old_binary_path() else {
        return;
    };
    if !old_path.exists() {
        return;
    }
    for attempt in 0..10 {
        match fs::remove_file(&old_path) {
            Ok(()) => {
                log_line("INFO", &format!("cleaned stale binary {:?}", old_path));
                return;
            }
            Err(_) if attempt + 1 < 10 => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                log_line(
                    "WARN",
                    &format!("could not remove stale binary {:?}: {e}", old_path),
                );
                return;
            }
        }
    }
}

fn parse_theme_arg(raw: &str) -> Option<ThemePreference> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => Some(ThemePreference::Light),
        "dark" => Some(ThemePreference::Dark),
        "auto" => Some(ThemePreference::Auto),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CliMode {
    Daemon {
        open_settings_on_start: bool,
        wait_pid: Option<u32>,
    },
    Settings {
        theme_override: Option<ThemePreference>,
    },
    PreviewHud {
        mode: InputMode,
        theme_override: Option<ThemePreference>,
        hold_ms: u32,
    },
    SmokeTest,
    Version,
}

fn parse_cli() -> CliMode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_cli_from(&args)
}

fn parse_cli_from(args: &[String]) -> CliMode {
    let mut i = 0;
    let mut settings = false;
    let mut theme_override = None;
    let mut preview_mode: Option<InputMode> = None;
    let mut hold_ms: u32 = 1800;
    let mut smoke_test = false;
    let mut open_settings_on_start = false;
    let mut wait_pid: Option<u32> = None;

    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(raw_pid) = arg.strip_prefix("--wait-pid=") {
            wait_pid = raw_pid.trim().parse::<u32>().ok().filter(|&p| p > 0);
            i += 1;
            continue;
        }
        match arg {
            "--version" | "-V" => return CliMode::Version,
            "--settings" => settings = true,
            "--open-settings" => open_settings_on_start = true,
            "--wait-pid" => {
                if i + 1 < args.len() {
                    i += 1;
                    wait_pid = args[i].trim().parse::<u32>().ok().filter(|&p| p > 0);
                }
            }
            "--settings-theme" | "--theme" => {
                if i + 1 < args.len() {
                    i += 1;
                    theme_override = parse_theme_arg(&args[i]);
                }
            }
            "--preview-hud" => {
                if i + 1 < args.len() {
                    i += 1;
                    preview_mode = InputMode::parse_loose(&args[i]).or(Some(InputMode::Cn));
                } else {
                    preview_mode = Some(InputMode::Cn);
                }
            }
            "--hold-ms" => {
                if i + 1 < args.len() {
                    i += 1;
                    if let Ok(v) = args[i].parse::<u32>() {
                        hold_ms = v.clamp(200, 15_000);
                    }
                }
            }
            "--smoke-test" => smoke_test = true,
            _ => {}
        }
        i += 1;
    }

    if smoke_test {
        CliMode::SmokeTest
    } else if let Some(mode) = preview_mode {
        CliMode::PreviewHud {
            mode,
            theme_override,
            hold_ms,
        }
    } else if settings {
        CliMode::Settings { theme_override }
    } else {
        CliMode::Daemon {
            open_settings_on_start,
            wait_pid,
        }
    }
}

fn attach_parent_console_if_available() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn spawn_self(args: &[&str]) {
    if let Ok(exe) = std::env::current_exe() {
        let target = resolve_restart_exe(&exe);
        let _ = Command::new(target).args(args).spawn();
    }
}

fn spawn_hot_restart() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let target = resolve_restart_exe(&exe);
    let pid_arg = std::process::id().to_string();
    Command::new(&target)
        .args(["--wait-pid", &pid_arg])
        .spawn()
        .map_err(|e| format!("spawn {:?} failed: {e}", target))?;
    Ok(target)
}

fn open_folder_in_explorer(path: &std::path::Path) {
    let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let target: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cli = parse_cli();
    let paths = config::resolve_data_paths();

    match cli {
        CliMode::Version => {
            attach_parent_console_if_available();
            println!("{APP_NAME} {APP_VERSION}");
        }
        CliMode::SmokeTest => {
            attach_parent_console_if_available();
            if let Err(e) = run_smoke_test(&paths) {
                eprintln!("smoke-test failed: {e}");
                std::process::exit(1);
            }
        }
        CliMode::PreviewHud {
            mode,
            theme_override,
            hold_ms,
        } => {
            init_logging(&paths);
            let cfg = config::load_or_init_config(&paths).unwrap_or_default();
            if let Err(e) = ui::run_preview_hud(&cfg, mode, theme_override, hold_ms) {
                log_line("ERROR", &format!("preview-hud failed: {e}"));
                std::process::exit(1);
            }
        }
        CliMode::Settings { theme_override } => {
            init_logging(&paths);
            let pipe_name = ipc::pipe_name_for_data_dir(&paths.root);
            if let Err(e) = ui::run_settings_window(pipe_name, paths, theme_override) {
                log_line("ERROR", &format!("settings window failed: {e}"));
                std::process::exit(1);
            }
        }
        CliMode::Daemon {
            open_settings_on_start,
            wait_pid,
        } => {
            init_logging(&paths);
            if let Err(e) = run_daemon(paths, open_settings_on_start, wait_pid) {
                log_line("ERROR", &format!("daemon fatal: {e}"));
                std::process::exit(1);
            }
        }
    }
}

fn run_smoke_test(paths: &DataPaths) -> Result<(), String> {
    paths.ensure_dirs()?;
    let cfg = config::load_or_init_config(paths)?;

    let reloaded = config::load_config_file(&paths.config_file)?;
    if reloaded != cfg {
        return Err("config.toml round-trip mismatch".to_string());
    }

    let diag = diagnostics::run_diagnostics(None, reloaded.general.language);
    let apps = app_list::list_running_apps();
    let payload = serde_json::json!({
        "ok": true,
        "version": APP_VERSION,
        "data_dir": paths.root.to_string_lossy(),
        "config_file": paths.config_file.to_string_lossy(),
        "is_portable": paths.is_portable,
        "config": reloaded,
        "diagnostics": diag,
        "running_apps_count": apps.len(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
    );
    Ok(())
}

fn run_daemon(
    paths: DataPaths,
    open_settings_on_start: bool,
    wait_pid: Option<u32>,
) -> Result<(), String> {
    if let Some(pid) = wait_pid {
        log_line(
            "INFO",
            &format!("waiting for previous ModeTap PID {pid} to exit"),
        );
        wait_for_pid_exit(pid, 5000);
    }

    let mutex_name = ipc::mutex_name_for_data_dir(&paths.root);
    let bootstrap_hot_swap = stale_old_binary_path().is_some_and(|p| p.exists());
    let _instance_guard = match acquire_single_instance_with_retry(
        &mutex_name,
        wait_pid.is_some() || bootstrap_hot_swap,
    )? {
        Some(g) => g,
        None => {
            log_line(
                "INFO",
                "another ModeTap instance is already running; opening settings",
            );
            spawn_self(&["--settings"]);
            return Ok(());
        }
    };

    cleanup_stale_old_binary();

    let initial_config = config::load_or_init_config(&paths)?;
    if let Err(e) = autostart::sync_autostart(&initial_config.general) {
        log_line("WARN", &format!("startup autostart sync warning: {e}"));
    }
    log_line(
        "INFO",
        &format!(
            "ModeTap {APP_VERSION} starting (data_dir={:?}, portable={})",
            paths.root, paths.is_portable
        ),
    );

    let shared = Arc::new(Mutex::new(DaemonShared {
        config: initial_config.clone(),
        paused: false,
        current_mode: InputMode::En,
        last_switch_latency_ms: None,
        last_switch_error: None,
        last_uipi_denied_process: None,
        ui_handle: None,
        engine: None,
    }));

    // Start core engine
    let shared_for_engine = Arc::clone(&shared);
    let engine = Arc::new(EngineHandle::start(
        initial_config.clone(),
        Arc::new(move |ev: EngineEvent| match ev {
            EngineEvent::ModeChanged {
                mode,
                latency_ms,
                show_hud,
                caret_rect,
            } => {
                let (paused, ui_handle) = {
                    let mut st = shared_for_engine.lock().unwrap();
                    st.current_mode = mode;
                    if latency_ms.is_some() {
                        st.last_switch_latency_ms = latency_ms;
                        st.last_switch_error = None;
                    }
                    (st.paused, st.ui_handle.clone())
                };
                if let Some(ui) = ui_handle {
                    ui.send(UiDaemonMsg::UpdateState {
                        mode,
                        paused,
                        show_hud,
                        caret_rect,
                    });
                }
            }
            EngineEvent::ImeError {
                process,
                reason,
                is_uipi,
            } => {
                log_line(
                    "WARN",
                    &format!("IME error in {process} (uipi={is_uipi}): {reason}"),
                );
                let mut st = shared_for_engine.lock().unwrap();
                st.last_switch_error = Some(format!("{process}: {reason}"));
                if is_uipi {
                    st.last_uipi_denied_process = Some(process);
                }
            }
            EngineEvent::ActiveWindowChanged { process, bypassed } => {
                if bypassed {
                    log_line("DEBUG", &format!("active window bypassed: {process}"));
                }
            }
        }),
    )?);

    let initial_mode = engine.current_mode();
    {
        let mut st = shared.lock().unwrap();
        st.current_mode = initial_mode;
        st.engine = Some(Arc::clone(&engine));
    }

    // Start Named Pipe IPC server
    let pipe_name = ipc::pipe_name_for_data_dir(&paths.root);
    let shared_for_ipc = Arc::clone(&shared);
    let paths_for_ipc = paths.clone();
    let _ipc_thread = ipc::start_server(
        pipe_name,
        Arc::new(move |req| handle_ipc_request(&shared_for_ipc, &paths_for_ipc, req)),
    );

    let shared_for_ready = Arc::clone(&shared);
    let shared_for_tray = Arc::clone(&shared);
    let on_ready = Box::new(move |ui_handle: DaemonUiHandle| {
        {
            let mut st = shared_for_ready.lock().unwrap();
            st.ui_handle = Some(ui_handle.clone());
        }
        if open_settings_on_start {
            spawn_self(&["--settings"]);
        }
    });

    let on_tray_cmd = Arc::new(move |cmd: TrayCommand| match cmd {
        TrayCommand::OpenSettings => {
            spawn_self(&["--settings"]);
        }
        TrayCommand::TogglePause => {
            let mut st = shared_for_tray.lock().unwrap();
            st.paused = !st.paused;
            let paused = st.paused;
            let mode = st.current_mode;
            if let Some(ref eng) = st.engine {
                eng.set_paused(paused);
            }
            if let Some(ref ui) = st.ui_handle {
                ui.send(UiDaemonMsg::UpdateState {
                    mode,
                    paused,
                    show_hud: false,
                    caret_rect: None,
                });
            }
        }
        TrayCommand::Restart => {
            let ui_handle = {
                let st = shared_for_tray.lock().unwrap();
                if let Some(ref eng) = st.engine {
                    eng.shutdown();
                }
                st.ui_handle.clone()
            };
            if let Err(e) = spawn_hot_restart() {
                log_line("ERROR", &format!("tray hot-restart spawn failed: {e}"));
            }
            if let Some(ui) = ui_handle {
                ui.send(UiDaemonMsg::Quit);
            }
        }
        TrayCommand::Exit => {
            let ui_handle = {
                let st = shared_for_tray.lock().unwrap();
                if let Some(ref eng) = st.engine {
                    eng.shutdown();
                }
                st.ui_handle.clone()
            };
            if let Some(ui) = ui_handle {
                ui.send(UiDaemonMsg::Quit);
            }
        }
    });

    let ui_res = ui::run_daemon_ui(initial_config, initial_mode, on_ready, on_tray_cmd);
    engine.shutdown();
    log_line("INFO", "ModeTap daemon exited cleanly");
    ui_res
}

fn build_snapshot(st: &DaemonShared, paths: &DataPaths) -> DaemonStateSnapshot {
    let uipi_proc = st.last_uipi_denied_process.clone().or_else(|| {
        st.engine
            .as_ref()
            .and_then(|e| e.last_uipi_denied_process())
    });
    let diag = diagnostics::run_diagnostics(uipi_proc, st.config.general.language);
    DaemonStateSnapshot {
        pid: std::process::id(),
        version: APP_VERSION.to_string(),
        paused: st.paused,
        current_mode: st.current_mode,
        last_switch_latency_ms: st.last_switch_latency_ms,
        last_switch_error: st.last_switch_error.clone(),
        is_elevated: diag.is_elevated,
        data_dir: paths.root.to_string_lossy().to_string(),
        config_path: paths.config_file.to_string_lossy().to_string(),
        config: st.config.clone(),
        diagnostics: diag,
    }
}

fn handle_ipc_request(
    shared: &Arc<Mutex<DaemonShared>>,
    paths: &DataPaths,
    req: IpcRequest,
) -> IpcResponse {
    match req {
        IpcRequest::GetState => {
            let st = shared.lock().unwrap();
            IpcResponse::ok(&build_snapshot(&st, paths))
        }
        IpcRequest::SaveConfig { mut config } => {
            config.normalize();
            if let Err(e) = config::save_config(paths, &config) {
                return IpcResponse::err(e);
            }
            if let Err(e) = autostart::sync_autostart(&config.general) {
                log_line("WARN", &format!("autostart sync warning: {e}"));
                // Keep config saved but report warning to UI
                let mut st = shared.lock().unwrap();
                st.config = config.clone();
                if let Some(ref eng) = st.engine {
                    eng.update_config(config.clone());
                }
                if let Some(ref ui) = st.ui_handle {
                    ui.send(UiDaemonMsg::ConfigUpdated(config));
                }
                return IpcResponse::err(e);
            }
            let mut st = shared.lock().unwrap();
            st.config = config.clone();
            if let Some(ref eng) = st.engine {
                eng.update_config(config.clone());
            }
            if let Some(ref ui) = st.ui_handle {
                ui.send(UiDaemonMsg::ConfigUpdated(config));
            }
            IpcResponse::ok(&build_snapshot(&st, paths))
        }
        IpcRequest::ReloadConfig => match config::load_config_file(&paths.config_file) {
            Ok(cfg) => {
                let mut st = shared.lock().unwrap();
                st.config = cfg.clone();
                if let Some(ref eng) = st.engine {
                    eng.update_config(cfg.clone());
                }
                if let Some(ref ui) = st.ui_handle {
                    ui.send(UiDaemonMsg::ConfigUpdated(cfg));
                }
                IpcResponse::ok(&build_snapshot(&st, paths))
            }
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::SetPaused { paused } => {
            let mut st = shared.lock().unwrap();
            st.paused = paused;
            let mode = st.current_mode;
            if let Some(ref eng) = st.engine {
                eng.set_paused(paused);
            }
            if let Some(ref ui) = st.ui_handle {
                ui.send(UiDaemonMsg::UpdateState {
                    mode,
                    paused,
                    show_hud: false,
                    caret_rect: None,
                });
            }
            IpcResponse::ok(&build_snapshot(&st, paths))
        }
        IpcRequest::PreviewHud {
            mode,
            theme_override,
        } => {
            let ui_handle = shared.lock().unwrap().ui_handle.clone();
            if let Some(ui) = ui_handle {
                ui.send(UiDaemonMsg::PreviewHud {
                    mode,
                    theme_override,
                });
                IpcResponse::ok(&serde_json::json!({ "shown": true }))
            } else {
                IpcResponse::err("daemon UI not ready")
            }
        }
        IpcRequest::TriggerTest { mode } => {
            let engine = shared.lock().unwrap().engine.clone();
            let Some(eng) = engine else {
                return IpcResponse::err("engine not started");
            };
            match eng.trigger_mode(mode) {
                Ok((new_mode, latency_ms)) => {
                    let ui_handle = {
                        let mut st = shared.lock().unwrap();
                        st.current_mode = new_mode;
                        st.last_switch_latency_ms = Some(latency_ms);
                        st.last_switch_error = None;
                        (st.paused, st.ui_handle.clone())
                    };
                    if let Some(ui) = ui_handle.1 {
                        ui.send(UiDaemonMsg::UpdateState {
                            mode: new_mode,
                            paused: ui_handle.0,
                            show_hud: true,
                            caret_rect: None,
                        });
                    }
                    IpcResponse::ok(&serde_json::json!({
                        "mode": new_mode,
                        "latency_ms": latency_ms
                    }))
                }
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcRequest::ListRunningApps => IpcResponse::ok(&app_list::list_running_apps()),
        IpcRequest::RunDiagnostics => {
            let st = shared.lock().unwrap();
            let uipi_proc = st.last_uipi_denied_process.clone().or_else(|| {
                st.engine
                    .as_ref()
                    .and_then(|e| e.last_uipi_denied_process())
            });
            IpcResponse::ok(&diagnostics::run_diagnostics(
                uipi_proc,
                st.config.general.language,
            ))
        }
        IpcRequest::OpenDataDir => {
            let _ = paths.ensure_dirs();
            open_folder_in_explorer(&paths.root);
            IpcResponse::ok(&serde_json::json!({ "opened": paths.root.to_string_lossy() }))
        }
        IpcRequest::CreateShortcuts {
            start_menu,
            desktop,
        } => match autostart::create_shortcuts(start_menu, desktop) {
            Ok(created) => IpcResponse::ok(&serde_json::json!({ "created": created })),
            Err(e) => IpcResponse::err(e),
        },
        IpcRequest::ExportConfig => {
            let cfg = shared.lock().unwrap().config.clone();
            match config::serialize_config(&cfg) {
                Ok(toml_text) => IpcResponse::ok(&serde_json::json!({ "toml": toml_text })),
                Err(e) => IpcResponse::err(e),
            }
        }
        IpcRequest::ImportConfig { toml_text } => match toml::from_str::<AppConfig>(&toml_text) {
            Ok(mut cfg) => {
                cfg.normalize();
                if let Err(e) = config::save_config(paths, &cfg) {
                    return IpcResponse::err(e);
                }
                let _ = autostart::sync_autostart(&cfg.general);
                let mut st = shared.lock().unwrap();
                st.config = cfg.clone();
                if let Some(ref eng) = st.engine {
                    eng.update_config(cfg.clone());
                }
                if let Some(ref ui) = st.ui_handle {
                    ui.send(UiDaemonMsg::ConfigUpdated(cfg));
                }
                IpcResponse::ok(&build_snapshot(&st, paths))
            }
            Err(e) => {
                let zh = shared.lock().unwrap().config.general.language.is_chinese();
                let msg = if zh {
                    format!("配置格式错误: {e}")
                } else {
                    format!("Invalid config format: {e}")
                };
                IpcResponse::err(msg)
            }
        },
        IpcRequest::RestartDaemon => {
            let ui_handle = {
                let st = shared.lock().unwrap();
                if let Some(ref eng) = st.engine {
                    eng.shutdown();
                }
                st.ui_handle.clone()
            };
            let target = match spawn_hot_restart() {
                Ok(p) => p,
                Err(e) => {
                    log_line("ERROR", &format!("ipc hot-restart spawn failed: {e}"));
                    return IpcResponse::err(e);
                }
            };
            if let Some(ui) = ui_handle {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(30));
                    ui.send(UiDaemonMsg::Quit);
                });
            }
            IpcResponse::ok(&serde_json::json!({
                "restarting": true,
                "old_pid": std::process::id(),
                "target": target.to_string_lossy()
            }))
        }
        IpcRequest::ShutdownDaemon => {
            let ui_handle = {
                let st = shared.lock().unwrap();
                if let Some(ref eng) = st.engine {
                    eng.shutdown();
                }
                st.ui_handle.clone()
            };
            if let Some(ui) = ui_handle {
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(30));
                    ui.send(UiDaemonMsg::Quit);
                });
            }
            IpcResponse::ok(&serde_json::json!({ "shutting_down": true }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_restart_exe_strips_old_suffix_when_sibling_exists() {
        let dir = std::env::temp_dir().join(format!("modetap-restart-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let fresh = dir.join("ModeTap.exe");
        let old = dir.join("ModeTap.exe.old");
        let old_upper = dir.join("ModeTap.exe.OLD");

        // When sibling fresh exe does not exist yet, fall back to current_exe.
        fs::write(&old, b"old").unwrap();
        assert_eq!(resolve_restart_exe(&old), old);

        // Once sibling fresh exe exists, resolve to the fresh exe (case-insensitive .old).
        fs::write(&fresh, b"new").unwrap();
        assert_eq!(resolve_restart_exe(&old), fresh);
        assert_eq!(resolve_restart_exe(&old_upper), fresh);

        // Non-.old path stays unchanged.
        assert_eq!(resolve_restart_exe(&fresh), fresh);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_cli_supports_wait_pid_forms() {
        let a = vec!["--wait-pid".to_string(), "4242".to_string()];
        assert_eq!(
            parse_cli_from(&a),
            CliMode::Daemon {
                open_settings_on_start: false,
                wait_pid: Some(4242)
            }
        );

        let b = vec!["--open-settings".to_string(), "--wait-pid=9876".to_string()];
        assert_eq!(
            parse_cli_from(&b),
            CliMode::Daemon {
                open_settings_on_start: true,
                wait_pid: Some(9876)
            }
        );

        let c = vec!["--wait-pid".to_string(), "0".to_string()];
        assert_eq!(
            parse_cli_from(&c),
            CliMode::Daemon {
                open_settings_on_start: false,
                wait_pid: None
            }
        );
    }
}
