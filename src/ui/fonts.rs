use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{
    EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW,
};

const CJK_SERIF_CHAIN: &[&str] = &[
    "Noto Serif SC SemiBold",
    "Noto Serif SC",
    "Source Han Serif SC",
    "STZhongsong",
    "Microsoft YaHei UI",
];

const LATIN_SERIF_CHAIN: &[&str] = &[
    "Noto Serif SC SemiBold",
    "Noto Serif SC",
    "Source Han Serif SC",
    "Georgia",
    "Segoe UI",
];

const LATIN_UI_CHAIN: &[&str] = &["Segoe UI Variable Text", "Segoe UI", "Georgia"];

static CJK_SERIF_FACE: OnceLock<Vec<u16>> = OnceLock::new();
static LATIN_SERIF_FACE: OnceLock<Vec<u16>> = OnceLock::new();
static LATIN_UI_FACE: OnceLock<Vec<u16>> = OnceLock::new();

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn enum_font_exists_proc(
    _lf: *const LOGFONTW,
    _tm: *const TEXTMETRICW,
    _font_type: u32,
    lparam: LPARAM,
) -> i32 {
    let found = lparam.0 as *mut bool;
    if !found.is_null() {
        *found = true;
    }
    0 // Stop enumeration on first match
}

pub(crate) fn font_exists(face: &str) -> bool {
    let mut lf = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let mut i = 0usize;
    for ch in face.encode_utf16() {
        if i + 1 >= lf.lfFaceName.len() {
            break;
        }
        lf.lfFaceName[i] = ch;
        i += 1;
    }
    lf.lfFaceName[i] = 0;

    let mut found = false;
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return false;
        }
        let _ = EnumFontFamiliesExW(
            hdc,
            &lf,
            Some(enum_font_exists_proc),
            LPARAM(&mut found as *mut bool as isize),
            0,
        );
        let _ = ReleaseDC(None, hdc);
    }
    found
}

fn resolve_first_installed(chain: &[&str]) -> Vec<u16> {
    for &candidate in chain {
        if font_exists(candidate) {
            return to_wide_nul(candidate);
        }
    }
    to_wide_nul(chain.last().copied().unwrap_or("Segoe UI"))
}

/// Cached editorial CJK serif face for tray `中` and Micro-HUD `中`.
pub fn cjk_serif_face() -> PCWSTR {
    let wide = CJK_SERIF_FACE.get_or_init(|| resolve_first_installed(CJK_SERIF_CHAIN));
    PCWSTR(wide.as_ptr())
}

/// Cached editorial Latin serif face for tray `A` and brand `M` seals.
pub fn latin_serif_face() -> PCWSTR {
    let wide = LATIN_SERIF_FACE.get_or_init(|| resolve_first_installed(LATIN_SERIF_CHAIN));
    PCWSTR(wide.as_ptr())
}

/// Cached Latin UI face for Micro-HUD `EN` and `CAPS` pills.
pub fn latin_ui_face() -> PCWSTR {
    let wide = LATIN_UI_FACE.get_or_init(|| resolve_first_installed(LATIN_UI_CHAIN));
    PCWSTR(wide.as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_probe_detects_standard_and_missing_faces() {
        assert!(font_exists("Segoe UI"));
        assert!(!font_exists("ModeTap_NonExistent_Font_XYZ"));
    }

    #[test]
    fn cached_resolvers_return_valid_faces() {
        for ptr in [cjk_serif_face(), latin_serif_face(), latin_ui_face()] {
            assert!(!ptr.is_null());
            let s = unsafe { ptr.to_string().expect("valid UTF-16 face name") };
            assert!(!s.is_empty());
        }
    }
}
