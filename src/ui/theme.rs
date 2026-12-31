use crate::config::ThemePreference;
use std::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTheme {
    Light,
    Dark,
}

impl ResolvedTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            ResolvedTheme::Light => "light",
            ResolvedTheme::Dark => "dark",
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, ResolvedTheme::Dark)
    }

    /// Background RGB color matching `ui/settings.html` canvas (`#F5F3EF` / `#18181B`).
    pub fn canvas_rgb(self) -> (u8, u8, u8) {
        match self {
            ResolvedTheme::Light => (0xF5, 0xF3, 0xEF),
            ResolvedTheme::Dark => (0x18, 0x18, 0x1B),
        }
    }

    /// Win32 COLORREF (0x00BBGGRR) matching the Settings canvas.
    pub fn canvas_colorref(self) -> u32 {
        let (r, g, b) = self.canvas_rgb();
        ((b as u32) << 16) | ((g as u32) << 8) | (r as u32)
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_personalize_dword(value_name: &str) -> Option<u32> {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = to_wide(value_name);
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status.is_ok() {
        Some(data)
    } else {
        None
    }
}

pub fn system_apps_theme() -> ResolvedTheme {
    match read_personalize_dword("AppsUseLightTheme") {
        Some(0) => ResolvedTheme::Dark,
        _ => ResolvedTheme::Light,
    }
}

pub fn system_taskbar_theme() -> ResolvedTheme {
    match read_personalize_dword("SystemUsesLightTheme") {
        Some(0) => ResolvedTheme::Dark,
        _ => ResolvedTheme::Light,
    }
}

pub fn resolve_theme(
    pref: ThemePreference,
    override_theme: Option<ThemePreference>,
) -> ResolvedTheme {
    let effective = override_theme.unwrap_or(pref);
    match effective {
        ThemePreference::Light => ResolvedTheme::Light,
        ThemePreference::Dark => ResolvedTheme::Dark,
        ThemePreference::Auto => system_apps_theme(),
    }
}

pub fn apply_window_theme(hwnd: HWND, theme: ResolvedTheme) {
    unsafe {
        let dark_flag: i32 = if theme.is_dark() { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_flag as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast::<c_void>(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let caption_color: u32 = theme.canvas_colorref();
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_color as *const u32).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}
