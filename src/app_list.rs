use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::mem::size_of;
use std::path::Path;
use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningAppInfo {
    pub pid: u32,
    pub process: String,
    pub title: String,
    pub class_name: String,
    pub exe_path: String,
}

struct EnumCtx {
    self_pid: u32,
    seen: HashSet<(String, String)>,
    items: Vec<RunningAppInfo>,
}

pub fn list_running_apps() -> Vec<RunningAppInfo> {
    let mut ctx = EnumCtx {
        self_pid: unsafe { GetCurrentProcessId() },
        seen: HashSet::new(),
        items: Vec::new(),
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_window_proc),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }

    ctx.items.sort_by(|a, b| {
        a.process
            .to_ascii_lowercase()
            .cmp(&b.process.to_ascii_lowercase())
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
    });
    ctx.items
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return BOOL(1);
    }

    if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
        if !owner.is_invalid() && !owner.0.is_null() {
            return BOOL(1);
        }
    }

    let mut cloaked: u32 = 0;
    let _ = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut core::ffi::c_void,
        size_of::<u32>() as u32,
    );
    if cloaked != 0 {
        return BOOL(1);
    }

    let title_len = GetWindowTextLengthW(hwnd);
    if title_len <= 0 {
        return BOOL(1);
    }
    let mut title_buf = vec![0u16; (title_len + 1) as usize];
    let actual_len = GetWindowTextW(hwnd, &mut title_buf);
    if actual_len <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&title_buf[..actual_len as usize])
        .trim()
        .to_string();
    if title.is_empty() {
        return BOOL(1);
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.self_pid {
        return BOOL(1);
    }

    let mut class_buf = [0u16; 256];
    let class_len = GetClassNameW(hwnd, &mut class_buf);
    let class_name = if class_len > 0 {
        String::from_utf16_lossy(&class_buf[..class_len as usize])
    } else {
        String::new()
    };

    if matches!(
        class_name.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return BOOL(1);
    }

    let Some(exe_path) = query_process_exe_path(pid) else {
        return BOOL(1);
    };
    let process = Path::new(&exe_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if process.is_empty() || process.eq_ignore_ascii_case("TextInputHost.exe") {
        return BOOL(1);
    }

    let dedup_key = (process.to_ascii_lowercase(), title.to_ascii_lowercase());
    if ctx.seen.insert(dedup_key) {
        ctx.items.push(RunningAppInfo {
            pid,
            process,
            title,
            class_name,
            exe_path,
        });
    }

    BOOL(1)
}

pub fn query_process_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}
