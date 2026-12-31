use crate::engine::CaretRect;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
};

const PASSIVE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Qt, Chromium, Electron, and WebView2 processes where probing UIA/MSAA wakes
/// heavy accessibility trees and causes UI jank. ModeTap never invokes UIA,
/// MSAA, or shellcode injection; this list guarantees fast fallback to
/// `BottomCenter` whenever native Win32 `GetGUIThreadInfo` reports no caret.
const AX_HAZARDOUS_PROCESSES: &[&str] = &[
    "weixin.exe",
    "wechat.exe",
    "code.exe",
    "msedge.exe",
    "chrome.exe",
    "brave.exe",
    "firefox.exe",
    "discord.exe",
    "notion.exe",
    "obsidian.exe",
    "electron.exe",
    "telegram.exe",
    "qq.exe",
];

#[derive(Debug, Clone, Copy)]
struct CachedCaret {
    hwnd: isize,
    rect: CaretRect,
    updated_at: Instant,
}

/// Thread-safe cache populated passively by `EVENT_OBJECT_LOCATIONCHANGE(OBJID_CARET)`.
pub struct CaretTracker {
    passive: Mutex<Option<CachedCaret>>,
}

impl CaretTracker {
    pub fn new() -> Self {
        Self {
            passive: Mutex::new(None),
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.passive.lock() {
            *guard = None;
        }
    }

    /// Called from `win_events.rs` when `EVENT_OBJECT_LOCATIONCHANGE` fires with
    /// `idObject == OBJID_CARET`. Uses pure Win32 `GetGUIThreadInfo` (<20us, zero AX).
    pub fn record_caret_event(&self, hwnd: HWND) {
        if hwnd.0.is_null() {
            return;
        }
        if let Some(rect) = query_gui_thread_caret(hwnd) {
            if let Ok(mut guard) = self.passive.lock() {
                *guard = Some(CachedCaret {
                    hwnd: hwnd.0 as isize,
                    rect,
                    updated_at: Instant::now(),
                });
            }
        }
    }

    /// Safe, zero-injection, zero-AX caret resolution.
    /// Returns `None` cleanly when no trustworthy Win32 caret rect is available so
    /// the HUD gracefully falls back to `BottomCenter`.
    pub fn resolve_caret(&self, target_hwnd: HWND, process_name: &str) -> Option<CaretRect> {
        if target_hwnd.0.is_null() {
            return None;
        }

        // Tier 1: Zero-AX Win32 kernel read (<20us). Safe even for Qt/Electron (returns empty if unused).
        if let Some(rect) = query_gui_thread_caret(target_hwnd) {
            return Some(rect);
        }

        // Never attempt accessibility fallbacks on Qt/Chromium/Electron apps.
        if is_ax_hazardous_process(process_name) {
            return None;
        }

        // Tier 2: Passive cache populated by `EVENT_OBJECT_LOCATIONCHANGE(OBJID_CARET)`.
        if let Ok(guard) = self.passive.lock() {
            if let Some(cached) = *guard {
                if cached.updated_at.elapsed() <= PASSIVE_CACHE_TTL
                    && cached.hwnd == target_hwnd.0 as isize
                {
                    return Some(cached.rect);
                }
            }
        }

        None
    }
}

impl Default for CaretTracker {
    fn default() -> Self {
        Self::new()
    }
}

pub fn is_ax_hazardous_process(process_name: &str) -> bool {
    let lower = process_name.trim().to_ascii_lowercase();
    AX_HAZARDOUS_PROCESSES.iter().any(|&p| p == lower)
}

fn query_gui_thread_caret(hwnd: HWND) -> Option<CaretRect> {
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid == 0 {
            return None;
        }
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gti).is_err() {
            return None;
        }
        let caret_hwnd = gti.hwndCaret;
        if caret_hwnd.0.is_null() {
            return None;
        }
        let rc = gti.rcCaret;
        let width = rc.right - rc.left;
        let height = rc.bottom - rc.top;
        if (rc.left == 0 && rc.top == 0 && rc.right == 0 && rc.bottom == 0)
            || !(4..=240).contains(&height)
            || !(0..=120).contains(&width)
        {
            return None;
        }

        let mut pt = POINT {
            x: rc.left,
            y: rc.top,
        };
        if !ClientToScreen(caret_hwnd, &mut pt).as_bool() {
            return None;
        }

        Some(CaretRect {
            x: pt.x,
            y: pt.y,
            width: width.max(1),
            height,
        })
    }
}
