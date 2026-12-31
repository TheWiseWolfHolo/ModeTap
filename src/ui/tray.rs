use crate::config::{InputMode, Language};
use crate::ui::fonts::{cjk_serif_face, latin_serif_face};
use crate::ui::hud::{sd_rounded_box, DibSurface};
use crate::ui::theme::{system_taskbar_theme, ResolvedTheme};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateFontW, DeleteObject, DrawTextW, SelectObject, SetBkMode, SetTextColor,
    ANTIALIASED_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_SEMIBOLD, HGDIOBJ, OUT_TT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    LoadImageW, PostMessageW, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx, HICON,
    ICONINFO, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, MF_SEPARATOR, MF_STRING, SM_CXSMICON,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_NULL,
};

pub const WM_TRAY_CALLBACK: u32 = 0x8000 + 41;
const TRAY_UID: u32 = 1;

const MENU_SETTINGS: u32 = 1001;
const MENU_PAUSE: u32 = 1002;
const MENU_RESTART: u32 = 1003;
const MENU_EXIT: u32 = 1004;

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
    dynamic_icon: Option<HICON>,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Result<Self, String> {
        Ok(Self {
            hwnd,
            added: false,
            dynamic_icon: None,
        })
    }

    pub fn add_or_update(
        &mut self,
        mode: InputMode,
        paused: bool,
        use_badge: bool,
        lang: Language,
    ) {
        let new_icon = if use_badge {
            render_badge_icon(mode, paused).ok()
        } else {
            None
        };

        let hicon = if let Some(icon) = new_icon {
            icon
        } else {
            load_embedded_icon(paused)
        };

        let tip = if paused {
            if lang.is_chinese() {
                "ModeTap · 已暂停".to_string()
            } else {
                "ModeTap · Paused".to_string()
            }
        } else {
            format!("ModeTap · {}", mode.label())
        };

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        write_wide_buf(&mut nid.szTip, &tip);

        let action = if self.added { NIM_MODIFY } else { NIM_ADD };
        let ok = unsafe { Shell_NotifyIconW(action, &nid).as_bool() };
        if ok {
            self.added = true;
        } else if self.added {
            self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        }

        if let Some(old) = self.dynamic_icon.replace(new_icon.unwrap_or_default()) {
            if !old.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
        }
        if new_icon.is_none() {
            self.dynamic_icon = None;
        }
    }

    pub fn re_register(&mut self, mode: InputMode, paused: bool, use_badge: bool, lang: Language) {
        self.added = false;
        self.add_or_update(mode, paused, use_badge, lang);
    }

    pub fn show_context_menu(
        &self,
        paused: bool,
        lang: Language,
    ) -> Option<crate::ui::TrayCommand> {
        let english = !lang.is_chinese();
        let lbl_settings = if english {
            w!("Open Settings")
        } else {
            w!("打开设置")
        };
        let lbl_pause = if paused {
            if english {
                w!("Resume")
            } else {
                w!("恢复")
            }
        } else if english {
            w!("Pause")
        } else {
            w!("暂停")
        };
        let lbl_restart = if english { w!("Restart") } else { w!("重启") };
        let lbl_exit = if english { w!("Exit") } else { w!("退出") };

        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return None;
            };
            let _ = AppendMenuW(hmenu, MF_STRING, MENU_SETTINGS as usize, lbl_settings);
            let _ = AppendMenuW(hmenu, MF_STRING, MENU_PAUSE as usize, lbl_pause);
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(hmenu, MF_STRING, MENU_RESTART as usize, lbl_restart);
            let _ = AppendMenuW(hmenu, MF_STRING, MENU_EXIT as usize, lbl_exit);
            let _ = SetMenuDefaultItem(hmenu, MENU_SETTINGS, 0);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);

            let cmd = TrackPopupMenuEx(
                hmenu,
                (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD).0,
                pt.x,
                pt.y,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(
                Some(self.hwnd),
                WM_NULL,
                Default::default(),
                Default::default(),
            );
            let _ = DestroyMenu(hmenu);

            match cmd.0 as u32 {
                MENU_SETTINGS => Some(crate::ui::TrayCommand::OpenSettings),
                MENU_PAUSE => Some(crate::ui::TrayCommand::TogglePause),
                MENU_RESTART => Some(crate::ui::TrayCommand::Restart),
                MENU_EXIT => Some(crate::ui::TrayCommand::Exit),
                _ => None,
            }
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if let Some(icon) = self.dynamic_icon.take() {
            if !icon.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum SealKind {
    Cn,
    En,
    Caps,
    Paused,
    AppBrand,
    AppBrandPaused,
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn over_pm(dst: [f32; 4], r: f32, g: f32, b: f32, a: f32) -> [f32; 4] {
    if a <= 0.0005 {
        return dst;
    }
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    [
        r * a + dst[0] * inv,
        g * a + dst[1] * inv,
        b * a + dst[2] * inv,
        a + dst[3] * inv,
    ]
}

#[inline]
fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-6 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Delicate editorial vector SDF for `⇪` (CAPS) and `‖` (PAUSED) matching Noto Serif stroke weight.
#[inline]
fn sd_delicate_symbol(gx: f32, gy: f32, kind: SealKind) -> f32 {
    match kind {
        SealKind::Caps => {
            // Refined open editorial Caps Lock symbol: delicate outline upward arrow + slim base bar
            let r = 0.056f32;
            let s1 = sd_segment(gx, gy, 0.0, -0.45, -0.37, -0.02) - r;
            let s2 = sd_segment(gx, gy, 0.0, -0.45, 0.37, -0.02) - r;
            let s3 = sd_segment(gx, gy, -0.37, -0.02, -0.15, -0.02) - r;
            let s4 = sd_segment(gx, gy, 0.15, -0.02, 0.37, -0.02) - r;
            let s5 = sd_segment(gx, gy, -0.15, -0.02, -0.15, 0.22) - r;
            let s6 = sd_segment(gx, gy, 0.15, -0.02, 0.15, 0.22) - r;
            let s7 = sd_segment(gx, gy, -0.15, 0.22, 0.15, 0.22) - r;
            let arrow = s1.min(s2).min(s3).min(s4).min(s5).min(s6).min(s7);
            let base = sd_segment(gx, gy, -0.25, 0.42, 0.25, 0.42) - 0.056;
            arrow.min(base)
        }
        SealKind::Paused => {
            let d_left = sd_rounded_box(gx, gy, -0.18, 0.0, 0.062, 0.34, 0.032);
            let d_right = sd_rounded_box(gx, gy, 0.18, 0.0, 0.062, 0.34, 0.032);
            d_left.min(d_right)
        }
        _ => 10.0,
    }
}

struct EditorialPalette {
    top_rgb: (u8, u8, u8),
    bot_rgb: (u8, u8, u8),
    ink_rgb: (u8, u8, u8),
    ink_alpha: f32,
    accent_rgb: (u8, u8, u8),
    accent_alpha: f32,
    rim_rgb: (u8, u8, u8),
    rim_top_a: f32,
    rim_bot_a: f32,
    is_light_paper: bool,
}

fn editorial_palette(kind: SealKind, theme: ResolvedTheme) -> EditorialPalette {
    let dark = theme.is_dark();
    match (kind, dark) {
        // CN: Muted Terracotta / Clay
        (SealKind::Cn, true) => EditorialPalette {
            top_rgb: (0x31, 0x29, 0x26),
            bot_rgb: (0x24, 0x1E, 0x1B),
            ink_rgb: (0xF3, 0xEF, 0xE6),
            ink_alpha: 0.96,
            accent_rgb: (0xC9, 0x7E, 0x6B),
            accent_alpha: 0.95,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.18,
            rim_bot_a: 0.09,
            is_light_paper: false,
        },
        (SealKind::Cn, false) => EditorialPalette {
            top_rgb: (0xFA, 0xF7, 0xF2),
            bot_rgb: (0xF0, 0xEA, 0xE1),
            ink_rgb: (0x2A, 0x22, 0x1E),
            ink_alpha: 0.95,
            accent_rgb: (0xB3, 0x64, 0x50),
            accent_alpha: 0.95,
            rim_rgb: (0x2A, 0x22, 0x1E),
            rim_top_a: 0.14,
            rim_bot_a: 0.18,
            is_light_paper: true,
        },
        // EN: Muted Slate Blue
        (SealKind::En, true) => EditorialPalette {
            top_rgb: (0x26, 0x2B, 0x32),
            bot_rgb: (0x1D, 0x21, 0x27),
            ink_rgb: (0xF3, 0xEF, 0xE6),
            ink_alpha: 0.96,
            accent_rgb: (0x7A, 0x95, 0xB8),
            accent_alpha: 0.95,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.18,
            rim_bot_a: 0.09,
            is_light_paper: false,
        },
        (SealKind::En, false) => EditorialPalette {
            top_rgb: (0xF6, 0xF8, 0xFA),
            bot_rgb: (0xEA, 0xEE, 0xF3),
            ink_rgb: (0x22, 0x29, 0x33),
            ink_alpha: 0.95,
            accent_rgb: (0x58, 0x70, 0x91),
            accent_alpha: 0.95,
            rim_rgb: (0x22, 0x29, 0x33),
            rim_top_a: 0.14,
            rim_bot_a: 0.18,
            is_light_paper: true,
        },
        // CAPS: Muted Antique Brass
        (SealKind::Caps, true) => EditorialPalette {
            top_rgb: (0x30, 0x2B, 0x23),
            bot_rgb: (0x23, 0x1F, 0x19),
            ink_rgb: (0xF3, 0xEF, 0xE6),
            ink_alpha: 0.96,
            accent_rgb: (0xC2, 0xA3, 0x68),
            accent_alpha: 0.95,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.18,
            rim_bot_a: 0.09,
            is_light_paper: false,
        },
        (SealKind::Caps, false) => EditorialPalette {
            top_rgb: (0xFA, 0xF7, 0xF0),
            bot_rgb: (0xEF, 0xE9, 0xDC),
            ink_rgb: (0x33, 0x2B, 0x1D),
            ink_alpha: 0.95,
            accent_rgb: (0x9E, 0x7E, 0x44),
            accent_alpha: 0.95,
            rim_rgb: (0x33, 0x2B, 0x1D),
            rim_top_a: 0.14,
            rim_bot_a: 0.18,
            is_light_paper: true,
        },
        // PAUSED: Quiet Neutral Matte Stone
        (SealKind::Paused, true) => EditorialPalette {
            top_rgb: (0x28, 0x28, 0x2B),
            bot_rgb: (0x1E, 0x1E, 0x21),
            ink_rgb: (0xF3, 0xEF, 0xE6),
            ink_alpha: 0.52,
            accent_rgb: (0xF3, 0xEF, 0xE6),
            accent_alpha: 0.22,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.14,
            rim_bot_a: 0.07,
            is_light_paper: false,
        },
        (SealKind::Paused, false) => EditorialPalette {
            top_rgb: (0xF2, 0xEF, 0xE9),
            bot_rgb: (0xE6, 0xE2, 0xD9),
            ink_rgb: (0x2A, 0x26, 0x23),
            ink_alpha: 0.48,
            accent_rgb: (0x2A, 0x26, 0x23),
            accent_alpha: 0.20,
            rim_rgb: (0x2A, 0x26, 0x23),
            rim_top_a: 0.13,
            rim_bot_a: 0.16,
            is_light_paper: true,
        },
        // App Brand Icon (`M` dark-stone editorial seal for window/shortcuts/.ico)
        (SealKind::AppBrand, _) => EditorialPalette {
            top_rgb: (0x2E, 0x28, 0x25),
            bot_rgb: (0x1F, 0x1B, 0x19),
            ink_rgb: (0xF5, 0xF1, 0xE8),
            ink_alpha: 0.98,
            accent_rgb: (0xC9, 0x7E, 0x6B),
            accent_alpha: 0.95,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.20,
            rim_bot_a: 0.09,
            is_light_paper: false,
        },
        (SealKind::AppBrandPaused, _) => EditorialPalette {
            top_rgb: (0x29, 0x29, 0x2C),
            bot_rgb: (0x1E, 0x1E, 0x21),
            ink_rgb: (0xF3, 0xEF, 0xE6),
            ink_alpha: 0.56,
            accent_rgb: (0x9C, 0x96, 0x8E),
            accent_alpha: 0.45,
            rim_rgb: (0xF5, 0xF0, 0xE8),
            rim_top_a: 0.15,
            rim_bot_a: 0.07,
            is_light_paper: false,
        },
    }
}

/// Evaluates one subpixel sample `(u, v) in [-1, 1]^2` of the Editorial Stone/Paper Seal backdrop
/// (plus delicate vector symbols for `Caps` / `Paused`).
fn sample_editorial_seal(
    u: f32,
    v: f32,
    kind: SealKind,
    pal: &EditorialPalette,
    px_norm: f32,
) -> [f32; 4] {
    let mut col = [0.0f32; 4];

    let cap_half = 0.91f32;
    let cap_r = 0.36f32;

    // 1. Subtle grounding shadow
    let d_sh = sd_rounded_box(
        u,
        v - 0.05,
        0.0,
        0.0,
        cap_half - 0.02,
        cap_half - 0.02,
        cap_r,
    );
    if d_sh < 0.14 {
        let t = ((d_sh + 0.03) / 0.13).max(0.0);
        let sh_a = (if pal.is_light_paper { 0.14 } else { 0.30 }) * (-t * t * 2.3).exp();
        col = over_pm(col, 0.0, 0.0, 0.0, sh_a);
    }

    // 2. Editorial stone / alabaster paper squircle fill
    let d_cap = sd_rounded_box(u, v, 0.0, 0.0, cap_half, cap_half, cap_r);
    let cap_cov = (0.5 - d_cap / px_norm).clamp(0.0, 1.0);
    if cap_cov > 0.0 {
        let vt = ((v + cap_half) / (cap_half * 2.0)).clamp(0.0, 1.0);
        let r = lerp(pal.top_rgb.0 as f32, pal.bot_rgb.0 as f32, vt) / 255.0;
        let g = lerp(pal.top_rgb.1 as f32, pal.bot_rgb.1 as f32, vt) / 255.0;
        let b = lerp(pal.top_rgb.2 as f32, pal.bot_rgb.2 as f32, vt) / 255.0;
        col = over_pm(col, r, g, b, cap_cov);

        // Subtle matte vertical stone sheen near top edge
        if !pal.is_light_paper {
            let sheen = (1.0 - vt).powf(2.2) * 0.055 * cap_cov;
            col = over_pm(col, 1.0, 0.98, 0.95, sheen);
        }

        // 3. Crisp 1px hairline rim
        let inner_edge = (0.5 - (d_cap + px_norm) / px_norm).clamp(0.0, 1.0);
        let rim_ring = (cap_cov - inner_edge).clamp(0.0, 1.0);
        if rim_ring > 0.0 {
            let rim_a = lerp(pal.rim_top_a, pal.rim_bot_a, vt);
            col = over_pm(
                col,
                pal.rim_rgb.0 as f32 / 255.0,
                pal.rim_rgb.1 as f32 / 255.0,
                pal.rim_rgb.2 as f32 / 255.0,
                rim_a * rim_ring,
            );
        }

        // Paper top inner catch-light on light taskbar
        if pal.is_light_paper {
            let inner2 = (0.5 - (d_cap + px_norm * 2.0) / px_norm).clamp(0.0, 1.0);
            let spec_ring = (inner_edge - inner2).clamp(0.0, 1.0);
            if spec_ring > 0.0 {
                let top_w = (1.0 - vt).powf(1.6);
                col = over_pm(col, 1.0, 1.0, 1.0, 0.65 * top_w * spec_ring);
            }
        }

        // 4. Whisper-thin muted mineral accent hairline bar tucked along bottom inside edge
        let bar_half_h = (px_norm * 0.80).clamp(0.055, 0.088);
        let bar_y = 0.69f32;
        let d_bar = sd_rounded_box(u, v, 0.0, bar_y, 0.42, bar_half_h, bar_half_h);
        let bar_cov = (0.5 - d_bar / (px_norm * 0.90)).clamp(0.0, 1.0);
        if bar_cov > 0.0 {
            col = over_pm(
                col,
                pal.accent_rgb.0 as f32 / 255.0,
                pal.accent_rgb.1 as f32 / 255.0,
                pal.accent_rgb.2 as f32 / 255.0,
                pal.accent_alpha * bar_cov * cap_cov,
            );
        }

        // 5. Delicate vector glyph for CAPS (`⇪`) and PAUSED (`‖`)
        if matches!(kind, SealKind::Caps | SealKind::Paused) {
            let gx = u;
            let gy = v + 0.09; // optically sit calmly above the bottom hairline bar
            let d_g = sd_delicate_symbol(gx, gy, kind);
            let g_cov = (0.5 - d_g / (px_norm * 0.90)).clamp(0.0, 1.0);
            if g_cov > 0.0 {
                col = over_pm(
                    col,
                    pal.ink_rgb.0 as f32 / 255.0,
                    pal.ink_rgb.1 as f32 / 255.0,
                    pal.ink_rgb.2 as f32 / 255.0,
                    pal.ink_alpha * g_cov * cap_cov,
                );
            }
        }
    }

    col
}

/// Rasterizes a real `Noto Serif SC` glyph onto a 4x oversampled GDI DIB, locates the exact
/// tight bounding box of painted pixels for true optical centering, and composites it with
/// 4x4 box-filter supersampling onto the target premultiplied BGRA8 buffer.
#[allow(clippy::too_many_arguments)]
fn composite_serif_glyph_4x(
    dst_bgra: &mut [u8],
    size: i32,
    glyph: &str,
    face: PCWSTR,
    height_ratio: f32,
    center_y_ratio: f32,
    ink_rgb: (u8, u8, u8),
    ink_alpha: f32,
) {
    let ss: i32 = 4;
    let hi = (size * ss).max(16);
    // Render into a slightly wider scratch DIB so generous serifs never clip at edges
    let canvas_w = (hi * 3) / 2;
    let canvas_h = (hi * 3) / 2;
    let Ok(mask) = DibSurface::new(canvas_w, canvas_h) else {
        return;
    };

    let font_px = ((hi as f32) * height_ratio).round().max(12.0) as i32;
    let mut wide: Vec<u16> = glyph.encode_utf16().collect();

    unsafe {
        let hfont = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            face,
        );
        if hfont.is_invalid() {
            return;
        }
        let old = SelectObject(mask.dc, HGDIOBJ(hfont.0));
        let _ = SetBkMode(mask.dc, TRANSPARENT);
        let _ = SetTextColor(mask.dc, COLORREF(0x00FF_FFFF));
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: canvas_w,
            bottom: canvas_h,
        };
        let _ = DrawTextW(
            mask.dc,
            &mut wide,
            &mut rc,
            DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
        );
        let _ = SelectObject(mask.dc, old);
        let _ = DeleteObject(HGDIOBJ(hfont.0));
    }

    // Measure exact painted-pixel bounding box in 4x mask for dead-center optical alignment
    let mpx = mask.pixels();
    let mut min_x = canvas_w;
    let mut max_x = -1i32;
    let mut min_y = canvas_h;
    let mut max_y = -1i32;

    for y in 0..canvas_h {
        for x in 0..canvas_w {
            let cov = mpx[((y * canvas_w + x) as usize) * 4 + 1];
            if cov > 12 {
                if x < min_x {
                    min_x = x;
                }
                if x > max_x {
                    max_x = x;
                }
                if y < min_y {
                    min_y = y;
                }
                if y > max_y {
                    max_y = y;
                }
            }
        }
    }
    if max_x < min_x || max_y < min_y {
        return;
    }

    let glyph_cx = (min_x + max_x) as f32 * 0.5;
    let glyph_cy = (min_y + max_y) as f32 * 0.5;
    let target_cx = (hi as f32) * 0.5;
    let target_cy = (hi as f32) * center_y_ratio;

    let ir = ink_rgb.0 as f32 / 255.0;
    let ig = ink_rgb.1 as f32 / 255.0;
    let ib = ink_rgb.2 as f32 / 255.0;
    let w = size as usize;

    // 4x4 box-filter downsample from the tight-centered high-res glyph mask onto target size x size
    for py in 0..size {
        for px in 0..size {
            let mut sum = 0.0f32;
            for sy in 0..ss {
                let hy = (py * ss + sy) as f32 + 0.5;
                let src_y = (hy - target_cy + glyph_cy).round() as i32;
                if src_y < 0 || src_y >= canvas_h {
                    continue;
                }
                for sx in 0..ss {
                    let hx = (px * ss + sx) as f32 + 0.5;
                    let src_x = (hx - target_cx + glyph_cx).round() as i32;
                    if src_x < 0 || src_x >= canvas_w {
                        continue;
                    }
                    let c = mpx[((src_y * canvas_w + src_x) as usize) * 4 + 1] as f32 / 255.0;
                    sum += c;
                }
            }
            let avg = sum / ((ss * ss) as f32);
            if avg <= 0.002 {
                continue;
            }
            // Slight contrast curve keeps delicate Noto Serif horizontal strokes crisp at 20px
            let cov = avg.powf(0.84) * ink_alpha;
            let idx = ((py as usize) * w + (px as usize)) * 4;
            let dst = [
                dst_bgra[idx + 2] as f32 / 255.0,
                dst_bgra[idx + 1] as f32 / 255.0,
                dst_bgra[idx] as f32 / 255.0,
                dst_bgra[idx + 3] as f32 / 255.0,
            ];
            // Clip softly to seal alpha so glyph never bleeds outside rounded seal
            let blended = over_pm(dst, ir, ig, ib, cov * dst[3]);
            dst_bgra[idx] = (blended[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst_bgra[idx + 1] = (blended[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst_bgra[idx + 2] = (blended[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            dst_bgra[idx + 3] = (blended[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
}

/// Renders an Editorial Serif Seal icon (4x4 SSAA seal + 4x oversampled Noto Serif SC glyph)
/// into a premultiplied BGRA8 buffer (`size x size`).
pub(crate) fn render_editorial_seal_bgra(
    size: i32,
    kind: SealKind,
    theme: ResolvedTheme,
) -> Vec<u8> {
    let w = size.max(1) as usize;
    let mut out = vec![0u8; w * w * 4];
    let fsize = size as f32;
    let px_norm = 2.0 / fsize;
    let pal = editorial_palette(kind, theme);

    for y in 0..w {
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            for sy in 0..4 {
                let fy = y as f32 + (sy as f32 + 0.5) * 0.25;
                let v = (fy / fsize) * 2.0 - 1.0;
                for sx in 0..4 {
                    let fx = x as f32 + (sx as f32 + 0.5) * 0.25;
                    let u = (fx / fsize) * 2.0 - 1.0;
                    let s = sample_editorial_seal(u, v, kind, &pal, px_norm);
                    acc[0] += s[0];
                    acc[1] += s[1];
                    acc[2] += s[2];
                    acc[3] += s[3];
                }
            }
            let r = (acc[0] * (255.0 / 16.0)).clamp(0.0, 255.0);
            let g = (acc[1] * (255.0 / 16.0)).clamp(0.0, 255.0);
            let b = (acc[2] * (255.0 / 16.0)).clamp(0.0, 255.0);
            let a = (acc[3] * (255.0 / 16.0)).clamp(0.0, 255.0);
            let idx = (y * w + x) * 4;
            out[idx] = (b + 0.5) as u8;
            out[idx + 1] = (g + 0.5) as u8;
            out[idx + 2] = (r + 0.5) as u8;
            out[idx + 3] = (a + 0.5) as u8;
        }
    }

    // Composite 4x oversampled editorial serif typography with cached runtime fallback
    match kind {
        SealKind::Cn => {
            composite_serif_glyph_4x(
                &mut out,
                size,
                "中",
                cjk_serif_face(),
                0.62,
                0.43,
                pal.ink_rgb,
                pal.ink_alpha,
            );
        }
        SealKind::En => {
            composite_serif_glyph_4x(
                &mut out,
                size,
                "A",
                latin_serif_face(),
                0.66,
                0.435,
                pal.ink_rgb,
                pal.ink_alpha,
            );
        }
        SealKind::AppBrand | SealKind::AppBrandPaused => {
            composite_serif_glyph_4x(
                &mut out,
                size,
                "M",
                latin_serif_face(),
                0.62,
                0.435,
                pal.ink_rgb,
                pal.ink_alpha,
            );
        }
        SealKind::Caps | SealKind::Paused => {}
    }

    out
}

pub(crate) fn render_keycap_bgra(
    size: i32,
    mode: InputMode,
    paused: bool,
    taskbar_theme: ResolvedTheme,
) -> Vec<u8> {
    let kind = if paused {
        SealKind::Paused
    } else {
        match mode {
            InputMode::Cn => SealKind::Cn,
            InputMode::En => SealKind::En,
            InputMode::Caps => SealKind::Caps,
        }
    };
    render_editorial_seal_bgra(size, kind, taskbar_theme)
}

/// Renders a high-DPI editorial serif tray icon using 100% pure CPU rendering.
/// Zero Direct2D / D3D11 / DXGI / WARP DLLs loaded in the resident daemon.
fn render_badge_icon(mode: InputMode, paused: bool) -> Result<HICON, String> {
    let dpi = unsafe { GetDpiForSystem().max(96) };
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi).clamp(16, 48) };
    let taskbar_theme = system_taskbar_theme();

    let bgra = render_keycap_bgra(size, mode, paused, taskbar_theme);
    let mut surf = DibSurface::new(size, size)?;
    surf.pixels_mut().copy_from_slice(&bgra);

    unsafe {
        let mask_bmp = CreateBitmap(size, size, 1, 1, None);
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: surf.bmp,
        };
        let hicon = CreateIconIndirect(&icon_info);
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        }
        hicon.map_err(|e| format!("CreateIconIndirect: {e}"))
    }
}

pub fn load_embedded_icon(paused: bool) -> HICON {
    let res_id: u16 = if paused { 2 } else { 1 };
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return HICON::default();
        };
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(res_id as usize as *const u16),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

pub fn load_embedded_icon_sized(paused: bool, cx: i32, cy: i32) -> HICON {
    let res_id: u16 = if paused { 2 } else { 1 };
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return HICON::default();
        };
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(res_id as usize as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_else(|_| load_embedded_icon(paused))
    }
}

fn write_wide_buf(buf: &mut [u16], text: &str) {
    let mut i = 0usize;
    for ch in text.encode_utf16() {
        if i + 1 >= buf.len() {
            break;
        }
        buf[i] = ch;
        i += 1;
    }
    if i < buf.len() {
        buf[i] = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pm_bgra_to_straight_rgba(src: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; src.len()];
        for (chunk_in, chunk_out) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<4>().0.iter_mut())
        {
            let a = chunk_in[3];
            if a == 0 {
                chunk_out.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                chunk_out[0] = chunk_in[2];
                chunk_out[1] = chunk_in[1];
                chunk_out[2] = chunk_in[0];
                chunk_out[3] = 255;
            } else {
                let af = a as f32 / 255.0;
                chunk_out[0] = ((chunk_in[2] as f32 / af).clamp(0.0, 255.0) + 0.5) as u8;
                chunk_out[1] = ((chunk_in[1] as f32 / af).clamp(0.0, 255.0) + 0.5) as u8;
                chunk_out[2] = ((chunk_in[0] as f32 / af).clamp(0.0, 255.0) + 0.5) as u8;
                chunk_out[3] = a;
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_pm_bgra(
        canvas: &mut [u8],
        cw: usize,
        ch: usize,
        src: &[u8],
        sw: usize,
        sh: usize,
        dx: usize,
        dy: usize,
        scale: usize,
    ) {
        for sy in 0..sh {
            for sx in 0..sw {
                let sidx = (sy * sw + sx) * 4;
                let sb = src[sidx] as f32 / 255.0;
                let sg = src[sidx + 1] as f32 / 255.0;
                let sr = src[sidx + 2] as f32 / 255.0;
                let sa = src[sidx + 3] as f32 / 255.0;
                let inv = 1.0 - sa;
                for oy in 0..scale {
                    let cy = dy + sy * scale + oy;
                    if cy >= ch {
                        continue;
                    }
                    for ox in 0..scale {
                        let cx = dx + sx * scale + ox;
                        if cx >= cw {
                            continue;
                        }
                        let cidx = (cy * cw + cx) * 4;
                        let dr = canvas[cidx] as f32 / 255.0;
                        let dg = canvas[cidx + 1] as f32 / 255.0;
                        let db = canvas[cidx + 2] as f32 / 255.0;
                        canvas[cidx] = ((sr + dr * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        canvas[cidx + 1] = ((sg + dg * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        canvas[cidx + 2] = ((sb + db * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        canvas[cidx + 3] = 255;
                    }
                }
            }
        }
    }

    fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if (c & 1) != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn adler32(data: &[u8]) -> u32 {
            let (mut a, mut b) = (1u32, 0u32);
            for &byte in data {
                a = (a + byte as u32) % 65521;
                b = (b + a) % 65521;
            }
            (b << 16) | a
        }
        fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let crc = crc32(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }

        let row_bytes = (width as usize) * 4;
        let mut raw = Vec::with_capacity((row_bytes + 1) * (height as usize));
        for y in 0..height as usize {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
        }

        let mut zlib = Vec::with_capacity(raw.len() + 64);
        zlib.push(0x78);
        zlib.push(0x01);
        let mut offset = 0usize;
        while offset < raw.len() {
            let rem = raw.len() - offset;
            let len = rem.min(65535);
            let is_last = offset + len == raw.len();
            zlib.push(if is_last { 0x01 } else { 0x00 });
            zlib.extend_from_slice(&(len as u16).to_le_bytes());
            zlib.extend_from_slice(&(!(len as u16)).to_le_bytes());
            zlib.extend_from_slice(&raw[offset..offset + len]);
            offset += len;
        }
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

        let mut png = Vec::with_capacity(zlib.len() + 128);
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push_chunk(&mut png, b"IHDR", &ihdr);
        push_chunk(&mut png, b"IDAT", &zlib);
        push_chunk(&mut png, b"IEND", &[]);
        png
    }

    fn write_multi_res_ico(path: &std::path::Path, kind: SealKind) {
        let sizes = [16u32, 20, 24, 32, 48, 64, 256];
        let mut png_frames = Vec::with_capacity(sizes.len());
        for &sz in &sizes {
            let bgra = render_editorial_seal_bgra(sz as i32, kind, ResolvedTheme::Dark);
            let rgba = pm_bgra_to_straight_rgba(&bgra);
            png_frames.push((sz, encode_rgba_png(sz, sz, &rgba)));
        }

        let count = png_frames.len() as u16;
        let mut ico = Vec::new();
        // ICONDIR header
        ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
        ico.extend_from_slice(&count.to_le_bytes());

        let mut data_offset = 6u32 + (count as u32) * 16;
        for (sz, png) in &png_frames {
            let dim_byte = if *sz >= 256 { 0u8 } else { *sz as u8 };
            ico.push(dim_byte);
            ico.push(dim_byte);
            ico.push(0); // color count
            ico.push(0); // reserved
            ico.extend_from_slice(&1u16.to_le_bytes()); // planes
            ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
            ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
            ico.extend_from_slice(&data_offset.to_le_bytes());
            data_offset += png.len() as u32;
        }
        for (_, png) in &png_frames {
            ico.extend_from_slice(png);
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, ico).expect("write multi-res ico");
    }

    #[test]
    fn renders_editorial_serif_icons_and_optional_exports() {
        let states = [
            (InputMode::Cn, false),
            (InputMode::En, false),
            (InputMode::Caps, false),
            (InputMode::En, true),
        ];

        for &(mode, paused) in &states {
            for theme in [ResolvedTheme::Dark, ResolvedTheme::Light] {
                for size in [16, 20, 24] {
                    let buf = render_keycap_bgra(size, mode, paused, theme);
                    let opaque = buf.as_chunks::<4>().0.iter().filter(|p| p[3] > 230).count();
                    assert!(opaque > (size * size / 2) as usize);
                }
            }
        }

        // Optional: regenerate multi-resolution brand .ico/.png assets when requested
        if let Ok(icon_dir) = std::env::var("MODETAP_EXPORT_APP_ICONS_DIR") {
            if !icon_dir.trim().is_empty() {
                let dir = std::path::Path::new(&icon_dir);
                write_multi_res_ico(&dir.join("default-app.ico"), SealKind::AppBrand);
                write_multi_res_ico(
                    &dir.join("default-app-paused.ico"),
                    SealKind::AppBrandPaused,
                );

                let brand256 = pm_bgra_to_straight_rgba(&render_editorial_seal_bgra(
                    256,
                    SealKind::AppBrand,
                    ResolvedTheme::Dark,
                ));
                std::fs::write(
                    dir.join("default-app.png"),
                    encode_rgba_png(256, 256, &brand256),
                )
                .expect("write default-app.png");

                let paused256 = pm_bgra_to_straight_rgba(&render_editorial_seal_bgra(
                    256,
                    SealKind::AppBrandPaused,
                    ResolvedTheme::Dark,
                ));
                std::fs::write(
                    dir.join("default-app-paused.png"),
                    encode_rgba_png(256, 256, &paused256),
                )
                .expect("write default-app-paused.png");
            }
        }

        // Optional: export visual verification preview sheet (CN, EN, CAPS, PAUSED + M brand)
        if let Ok(out_path) = std::env::var("MODETAP_EXPORT_TRAY_SHEET") {
            if !out_path.trim().is_empty() {
                let all_kinds = [
                    SealKind::Cn,
                    SealKind::En,
                    SealKind::Caps,
                    SealKind::Paused,
                    SealKind::AppBrand,
                ];
                let cw = 760usize;
                let ch = 280usize;
                let mut canvas = vec![0u8; cw * ch * 4];
                for y in 0..ch {
                    let bg = if y < 140 {
                        [0x1F, 0x1F, 0x23, 0xFF]
                    } else {
                        [0xEE, 0xF1, 0xF5, 0xFF]
                    };
                    for x in 0..cw {
                        let i = (y * cw + x) * 4;
                        canvas[i..i + 4].copy_from_slice(&bg);
                    }
                }

                for (row_idx, theme) in [ResolvedTheme::Dark, ResolvedTheme::Light]
                    .iter()
                    .enumerate()
                {
                    let base_y = row_idx * 140;
                    for (i, &kind) in all_kinds.iter().enumerate() {
                        let icon20 = render_editorial_seal_bgra(20, kind, *theme);
                        blit_pm_bgra(
                            &mut canvas,
                            cw,
                            ch,
                            &icon20,
                            20,
                            20,
                            20 + i * 32,
                            base_y + 34,
                            1,
                        );
                        let icon24 = render_editorial_seal_bgra(24, kind, *theme);
                        blit_pm_bgra(
                            &mut canvas,
                            cw,
                            ch,
                            &icon24,
                            24,
                            24,
                            20 + i * 34,
                            base_y + 82,
                            1,
                        );
                        // 4x nearest-neighbor zoom of real 20px icon
                        blit_pm_bgra(
                            &mut canvas,
                            cw,
                            ch,
                            &icon20,
                            20,
                            20,
                            226 + i * 102,
                            base_y + 30,
                            4,
                        );
                    }
                }

                let png = encode_rgba_png(cw as u32, ch as u32, &canvas);
                let p = std::path::Path::new(&out_path);
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(p, png).expect("write tray preview png");
            }
        }
    }
}
