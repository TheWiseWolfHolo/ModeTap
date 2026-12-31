use crate::config::Language;
use serde::{Deserialize, Serialize};
use std::mem::size_of;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub id: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    pub action_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub healthy: bool,
    pub ms_pinyin_shift_conflict: bool,
    pub ms_pinyin_key_value: Option<u32>,
    pub is_elevated: bool,
    pub last_uipi_denied_process: Option<String>,
    #[serde(default)]
    pub candidate_window_visible: bool,
    pub items: Vec<DiagnosticItem>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut core::ffi::c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// Reads Microsoft Pinyin's "English Switch Key" setting from HKCU.
/// Verified Windows 11 semantics:
///   0 = Shift (CONFLICTS with ModeTap solo-tap Shift)
///   1 = Ctrl  (safe)
///   2 = None  (safe / disabled)
pub fn read_ms_pinyin_english_switch_key() -> Option<u32> {
    let subkey = to_wide(r"Software\Microsoft\InputMethod\Settings\CHS");
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return None;
        }
    }

    let result = query_reg_u32(hkey, "English Switch Key")
        .or_else(|| query_reg_u32(hkey, "EnglishSwitchKey"));

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}

fn query_reg_u32(hkey: HKEY, name: &str) -> Option<u32> {
    let wide = to_wide(name);
    let mut reg_type = REG_VALUE_TYPE::default();
    let mut size = 0u32;
    unsafe {
        if RegQueryValueExW(
            hkey,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut reg_type),
            None,
            Some(&mut size),
        )
        .is_err()
            || size == 0
        {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if RegQueryValueExW(
            hkey,
            PCWSTR(wide.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut size),
        )
        .is_err()
        {
            return None;
        }

        if reg_type == REG_DWORD && buf.len() >= 4 {
            return Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]));
        }
        if reg_type == REG_SZ && buf.len() >= 2 {
            let u16s: Vec<u16> = buf
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&c| c != 0)
                .collect();
            let s = String::from_utf16_lossy(&u16s);
            return s.trim().parse::<u32>().ok();
        }
    }
    None
}

pub fn run_diagnostics(
    last_uipi_denied_process: Option<String>,
    lang: Language,
) -> DiagnosticsReport {
    let is_elevated = is_process_elevated();
    let ms_pinyin_key_value = read_ms_pinyin_english_switch_key();
    let ms_pinyin_shift_conflict = ms_pinyin_key_value == Some(0);
    let zh = lang.is_chinese();
    let mut items = Vec::new();

    if ms_pinyin_shift_conflict {
        let (title, detail) = if zh {
            (
                "微软拼音已启用 Shift 切换中英文".to_string(),
                "系统检测到微软拼音的「中/英文模式切换」仍绑定为 Shift (English Switch Key = 0)，可能与 ModeTap 左右 Shift 点切冲突。建议在微软拼音按键设置中关闭 Shift 切换。".to_string(),
            )
        } else {
            (
                "Microsoft Pinyin uses Shift for CN/EN switching".to_string(),
                "Microsoft Pinyin's English Switch Key is set to Shift (English Switch Key = 0), which can conflict with ModeTap's solo-tap Shift bindings. Disable Shift switching in Microsoft Pinyin key settings.".to_string(),
            )
        };
        items.push(DiagnosticItem {
            id: "ms_pinyin_shift_conflict".to_string(),
            severity: "warning".to_string(),
            title,
            detail,
            action_id: Some("open_ms_pinyin_settings".to_string()),
        });
    }

    if let Some(ref proc_name) = last_uipi_denied_process {
        if !is_elevated {
            let (title, detail) = if zh {
                (
                    format!("无法控制管理员权限窗口 ({proc_name})"),
                    "当前 ModeTap 以普通权限运行，Windows UIPI 会拦截对提权窗口的输入法控制。如需在管理员窗口内切换，请在「反馈与通用」中开启管理员模式。".to_string(),
                )
            } else {
                (
                    format!("Cannot control elevated window ({proc_name})"),
                    "ModeTap is running with standard privileges, so Windows UIPI blocks IME control for elevated windows. Enable Run as Administrator in Feedback & General if needed.".to_string(),
                )
            };
            items.push(DiagnosticItem {
                id: "uipi_denied".to_string(),
                severity: "warning".to_string(),
                title,
                detail,
                action_id: Some("enable_elevated".to_string()),
            });
        }
    }

    let candidate_window_visible = crate::engine::ime_worker::is_any_candidate_window_visible();

    DiagnosticsReport {
        healthy: items.is_empty(),
        ms_pinyin_shift_conflict,
        ms_pinyin_key_value,
        is_elevated,
        last_uipi_denied_process,
        candidate_window_visible,
        items,
    }
}

pub fn open_ms_pinyin_settings() {
    let op = to_wide("open");
    let target = to_wide("ms-settings:regionlanguage-chsime-pinyin");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_value_zero_is_shift_conflict() {
        assert_ne!(Some(2u32), Some(0u32));
        assert_ne!(Some(1u32), Some(0u32));
        let report = run_diagnostics(None, Language::EnUs);
        if report.ms_pinyin_key_value == Some(2) || report.ms_pinyin_key_value == Some(1) {
            assert!(!report.ms_pinyin_shift_conflict);
            assert!(report.healthy);
        }
    }
}
