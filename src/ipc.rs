use crate::config::{AppConfig, InputMode, ThemePreference};
use crate::diagnostics::DiagnosticsReport;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    GetState,
    SaveConfig {
        config: AppConfig,
    },
    ReloadConfig,
    SetPaused {
        paused: bool,
    },
    PreviewHud {
        mode: InputMode,
        #[serde(default)]
        theme_override: Option<ThemePreference>,
    },
    TriggerTest {
        mode: InputMode,
    },
    ListRunningApps,
    RunDiagnostics,
    OpenDataDir,
    CreateShortcuts {
        start_menu: bool,
        desktop: bool,
    },
    ExportConfig,
    ImportConfig {
        toml_text: String,
    },
    RestartDaemon,
    ShutdownDaemon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStateSnapshot {
    pub pid: u32,
    pub version: String,
    pub paused: bool,
    pub current_mode: InputMode,
    pub last_switch_latency_ms: Option<f64>,
    pub last_switch_error: Option<String>,
    pub is_elevated: bool,
    pub data_dir: String,
    pub config_path: String,
    pub config: AppConfig,
    pub diagnostics: DiagnosticsReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { data: serde_json::Value },
    Error { message: String },
}

impl IpcResponse {
    pub fn ok<T: Serialize>(value: &T) -> Self {
        match serde_json::to_value(value) {
            Ok(data) => Self::Ok { data },
            Err(e) => Self::Error {
                message: format!("serialize ipc payload failed: {e}"),
            },
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self::Error {
            message: msg.into(),
        }
    }
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn dir_tag(data_dir: &Path) -> String {
    let norm = data_dir.to_string_lossy().to_ascii_lowercase();
    format!("{:016x}", fnv1a_hash(norm.as_bytes()))
}

pub fn pipe_name_for_data_dir(data_dir: &Path) -> String {
    format!(r"\\.\pipe\ModeTap-v2-{}", dir_tag(data_dir))
}

pub fn mutex_name_for_data_dir(data_dir: &Path) -> String {
    format!(r"Local\ModeTap-v2-{}", dir_tag(data_dir))
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn send_request(pipe_name: &str, req: &IpcRequest) -> Result<IpcResponse, String> {
    let wide = to_wide(pipe_name);
    unsafe {
        let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 800);
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .map_err(|e| format!("connect pipe {pipe_name} failed: {e}"))?;

        if handle == INVALID_HANDLE_VALUE {
            return Err(format!("invalid pipe handle for {pipe_name}"));
        }

        let result = (|| -> Result<IpcResponse, String> {
            let mut payload =
                serde_json::to_string(req).map_err(|e| format!("encode ipc request: {e}"))?;
            payload.push('\n');
            write_all_handle(handle, payload.as_bytes())?;
            let _ = FlushFileBuffers(handle);
            let line = read_line_handle(handle)?;
            serde_json::from_str::<IpcResponse>(&line)
                .map_err(|e| format!("decode ipc response: {e}"))
        })();

        let _ = CloseHandle(handle);
        result
    }
}

pub fn start_server(
    pipe_name: String,
    handler: Arc<dyn Fn(IpcRequest) -> IpcResponse + Send + Sync>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("modetap-ipc".to_string())
        .spawn(move || {
            let wide = to_wide(&pipe_name);
            loop {
                let pipe = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(wide.as_ptr()),
                        PIPE_ACCESS_DUPLEX,
                        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                        PIPE_UNLIMITED_INSTANCES,
                        65536,
                        65536,
                        1000,
                        None,
                    )
                };
                if pipe == INVALID_HANDLE_VALUE || pipe.is_invalid() {
                    thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }

                let connected = unsafe { ConnectNamedPipe(pipe, None) };
                // ERROR_PIPE_CONNECTED (535) means client connected before ConnectNamedPipe.
                let ok = match connected {
                    Ok(()) => true,
                    Err(e) => e.code().0 as u32 == 0x80070217,
                };

                if ok {
                    let h = Arc::clone(&handler);
                    let raw = pipe.0 as usize;
                    thread::spawn(move || {
                        let handle = HANDLE(raw as *mut core::ffi::c_void);
                        let resp = match read_line_handle(handle) {
                            Ok(line) => match serde_json::from_str::<IpcRequest>(&line) {
                                Ok(req) => h(req),
                                Err(e) => IpcResponse::err(format!("invalid ipc json: {e}")),
                            },
                            Err(e) => IpcResponse::err(e),
                        };
                        if let Ok(mut out) = serde_json::to_string(&resp) {
                            out.push('\n');
                            let _ = write_all_handle(handle, out.as_bytes());
                            unsafe {
                                let _ = FlushFileBuffers(handle);
                            }
                        }
                        unsafe {
                            let _ = DisconnectNamedPipe(handle);
                            let _ = CloseHandle(handle);
                        }
                    });
                } else {
                    unsafe {
                        let _ = CloseHandle(pipe);
                    }
                }
            }
        })
        .expect("spawn ipc thread")
}

fn write_all_handle(handle: HANDLE, mut data: &[u8]) -> Result<(), String> {
    while !data.is_empty() {
        let mut written = 0u32;
        unsafe {
            WriteFile(handle, Some(data), Some(&mut written), None)
                .map_err(|e| format!("pipe write failed: {e}"))?;
        }
        if written == 0 {
            return Err("pipe write returned 0 bytes".to_string());
        }
        data = &data[written as usize..];
    }
    Ok(())
}

fn read_line_handle(handle: HANDLE) -> Result<String, String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let mut read = 0u32;
        let res = unsafe { ReadFile(handle, Some(&mut chunk), Some(&mut read), None) };
        if read > 0 {
            let slice = &chunk[..read as usize];
            if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                buf.extend_from_slice(&slice[..pos]);
                break;
            }
            buf.extend_from_slice(slice);
            if buf.len() > 2 * 1024 * 1024 {
                return Err("ipc message exceeded 2 MiB limit".to_string());
            }
        }
        if res.is_err() || read == 0 {
            break;
        }
    }
    String::from_utf8(buf).map_err(|e| format!("ipc utf8 error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_pipe_roundtrip() {
        let pipe = format!(
            r"\\.\pipe\ModeTap-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let _server = start_server(
            pipe.clone(),
            Arc::new(|req| match req {
                IpcRequest::ExportConfig => IpcResponse::ok(&serde_json::json!({ "ok": 42 })),
                _ => IpcResponse::err("unexpected"),
            }),
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        let resp = send_request(&pipe, &IpcRequest::ExportConfig).expect("ipc call");
        match resp {
            IpcResponse::Ok { data } => assert_eq!(data["ok"], 42),
            IpcResponse::Error { message } => panic!("unexpected ipc error: {message}"),
        }
    }
}
