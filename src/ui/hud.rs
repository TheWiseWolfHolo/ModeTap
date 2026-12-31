use crate::config::{AppConfig, HudAnchor, HudConfig, HudSize, InputMode, ThemePreference};
use crate::engine::CaretRect;
use crate::ui::fonts::{cjk_serif_face, latin_ui_face};
use crate::ui::theme::{resolve_theme, ResolvedTheme};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GetDC,
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_SEMIBOLD,
    HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    OUT_TT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, GetWindowRect, KillTimer, RegisterClassExW, SetTimer, ShowWindow,
    TranslateMessage, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, HMENU, MSG, SW_HIDE,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WM_DESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const HUD_CLASS_NAME: PCWSTR = w!("ModeTapMicroHud");
const TIMER_ANIM: usize = 1;
const TIMER_HOLD: usize = 2;
const FADE_IN_MS: f32 = 130.0;
const FADE_OUT_MS: f32 = 180.0;
const FRAME_MS: u32 = 16;

#[derive(Debug, Clone, Copy)]
enum AnimPhase {
    Hidden,
    FadeIn { start: Instant },
    Hold,
    FadeOut { start: Instant },
}

pub(crate) struct DibSurface {
    pub dc: HDC,
    pub bmp: HBITMAP,
    pub old_obj: HGDIOBJ,
    pub bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

impl DibSurface {
    pub(crate) fn new(width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let _ = ReleaseDC(None, screen_dc);
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = std::ptr::null_mut();
            let bmp = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(bmp) => bmp,
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    return Err(format!("CreateDIBSection failed: {e}"));
                }
            };
            if bmp.is_invalid() || bits.is_null() {
                let _ = DeleteDC(mem_dc);
                return Err("CreateDIBSection returned null".into());
            }

            let old_obj = SelectObject(mem_dc, HGDIOBJ(bmp.0));
            let len = (width as usize) * (height as usize) * 4;
            std::ptr::write_bytes(bits as *mut u8, 0, len);

            Ok(Self {
                dc: mem_dc,
                bmp,
                old_obj,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    pub(crate) fn pixels_mut(&mut self) -> &mut [u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts_mut(self.bits, len) }
    }

    pub(crate) fn pixels(&self) -> &[u8] {
        let len = (self.width as usize) * (self.height as usize) * 4;
        unsafe { std::slice::from_raw_parts(self.bits, len) }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() {
                let _ = SelectObject(self.dc, self.old_obj);
                if !self.bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                }
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

/// Premultiplied Porter-Duff SrcOver onto a BGRA8 pixel buffer.
#[inline]
pub(crate) fn blend_over(dst: &mut [u8], idx: usize, r: f32, g: f32, b: f32, a: f32) {
    if a <= 0.0005 {
        return;
    }
    let a = a.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let db = dst[idx] as f32 / 255.0;
    let dg = dst[idx + 1] as f32 / 255.0;
    let dr = dst[idx + 2] as f32 / 255.0;
    let da = dst[idx + 3] as f32 / 255.0;

    let out_b = (b * a + db * inv).clamp(0.0, 1.0);
    let out_g = (g * a + dg * inv).clamp(0.0, 1.0);
    let out_r = (r * a + dr * inv).clamp(0.0, 1.0);
    let out_a = (a + da * inv).clamp(0.0, 1.0);

    dst[idx] = (out_b * 255.0 + 0.5) as u8;
    dst[idx + 1] = (out_g * 255.0 + 0.5) as u8;
    dst[idx + 2] = (out_r * 255.0 + 0.5) as u8;
    dst[idx + 3] = (out_a * 255.0 + 0.5) as u8;
}

/// Analytical signed distance to an axis-aligned rounded box centered at `(cx, cy)`.
#[inline]
pub(crate) fn sd_rounded_box(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
    r: f32,
) -> f32 {
    let qx = (px - cx).abs() - (half_w - r);
    let qy = (py - cy).abs() - (half_h - r);
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[allow(clippy::too_many_arguments)]
fn rasterize_text_with_face(
    target: &mut DibSurface,
    text: &str,
    face: PCWSTR,
    font_px: i32,
    weight: i32,
    tracking_px: i32,
    box_x: i32,
    box_y: i32,
    box_w: i32,
    box_h: i32,
    rgb: (u8, u8, u8),
    alpha: f32,
) {
    if box_w <= 0 || box_h <= 0 || text.is_empty() {
        return;
    }
    let Ok(mask) = DibSurface::new(box_w, box_h) else {
        return;
    };

    unsafe {
        let hfont = CreateFontW(
            -font_px,
            0,
            0,
            0,
            weight,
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
        let old_font = SelectObject(mask.dc, HGDIOBJ(hfont.0));
        let _ = SetBkMode(mask.dc, TRANSPARENT);
        let _ = SetTextColor(mask.dc, COLORREF(0x00FF_FFFF));

        if tracking_px > 0 && text.chars().count() > 1 {
            let chars: Vec<char> = text.chars().collect();
            let mut widths = Vec::with_capacity(chars.len());
            let mut total_w = 0i32;
            for &ch in &chars {
                let mut u16buf = [0u16; 2];
                let slice = ch.encode_utf16(&mut u16buf);
                let mut mrc = RECT::default();
                let _ = DrawTextW(
                    mask.dc,
                    slice,
                    &mut mrc,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                );
                let cw = (mrc.right - mrc.left).max(1);
                widths.push(cw);
                total_w += cw;
            }
            total_w += tracking_px * ((chars.len() as i32) - 1);
            let mut cur_x = (box_w - total_w) / 2;
            for (i, &ch) in chars.iter().enumerate() {
                let mut u16buf = [0u16; 2];
                let slice = ch.encode_utf16(&mut u16buf);
                let cw = widths[i];
                let mut rc = RECT {
                    left: cur_x,
                    top: 0,
                    right: cur_x + cw,
                    bottom: box_h,
                };
                let _ = DrawTextW(
                    mask.dc,
                    slice,
                    &mut rc,
                    DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
                );
                cur_x += cw + tracking_px;
            }
        } else {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: box_w,
                bottom: box_h,
            };
            let _ = DrawTextW(
                mask.dc,
                &mut wide,
                &mut rc,
                DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
            );
        }

        let _ = SelectObject(mask.dc, old_font);
        let _ = DeleteObject(HGDIOBJ(hfont.0));
    }

    let tw = target.width;
    let th = target.height;
    let r = rgb.0 as f32 / 255.0;
    let g = rgb.1 as f32 / 255.0;
    let b = rgb.2 as f32 / 255.0;
    let mask_px = mask.pixels();
    let dst_px = target.pixels_mut();

    for my in 0..box_h {
        let dy = box_y + my;
        if dy < 0 || dy >= th {
            continue;
        }
        for mx in 0..box_w {
            let dx = box_x + mx;
            if dx < 0 || dx >= tw {
                continue;
            }
            let midx = ((my * box_w + mx) as usize) * 4;
            let raw = mask_px[midx + 1];
            if raw == 0 {
                continue;
            }
            let cov = (raw as f32 / 255.0).powf(0.86) * alpha;
            let didx = ((dy * tw + dx) as usize) * 4;
            blend_over(dst_px, didx, r, g, b, cov);
        }
    }
}

fn measure_text_width_with_face(
    text: &str,
    face: PCWSTR,
    font_px: i32,
    weight: i32,
    tracking_px: i32,
) -> i32 {
    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let _ = ReleaseDC(None, screen_dc);
        if mem_dc.is_invalid() {
            return (text.chars().count() as i32) * font_px;
        }
        let hfont = CreateFontW(
            -font_px,
            0,
            0,
            0,
            weight,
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
        let old_font = SelectObject(mem_dc, HGDIOBJ(hfont.0));

        let width = if tracking_px > 0 && text.chars().count() > 1 {
            let chars: Vec<char> = text.chars().collect();
            let mut sum = 0i32;
            for &ch in &chars {
                let mut u16buf = [0u16; 2];
                let slice = ch.encode_utf16(&mut u16buf);
                let mut rc = RECT::default();
                let _ = DrawTextW(
                    mem_dc,
                    slice,
                    &mut rc,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                );
                sum += (rc.right - rc.left).max(1);
            }
            sum + tracking_px * ((chars.len() as i32) - 1)
        } else {
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT::default();
            let _ = DrawTextW(
                mem_dc,
                &mut wide,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            (rc.right - rc.left).max(font_px)
        };

        let _ = SelectObject(mem_dc, old_font);
        let _ = DeleteObject(HGDIOBJ(hfont.0));
        let _ = DeleteDC(mem_dc);
        width.max(font_px)
    }
}

pub fn mode_accent_rgb(mode: InputMode, theme: ResolvedTheme) -> (u8, u8, u8) {
    match (mode, theme) {
        (InputMode::Cn, ResolvedTheme::Light) => (0xB3, 0x64, 0x50),
        (InputMode::Cn, ResolvedTheme::Dark) => (0xC9, 0x7E, 0x6B),
        (InputMode::En, ResolvedTheme::Light) => (0x58, 0x70, 0x91),
        (InputMode::En, ResolvedTheme::Dark) => (0x7A, 0x95, 0xB8),
        (InputMode::Caps, ResolvedTheme::Light) => (0x9E, 0x7E, 0x44),
        (InputMode::Caps, ResolvedTheme::Dark) => (0xC2, 0xA3, 0x68),
    }
}

pub struct HudWindow {
    hwnd: HWND,
    surface: Option<DibSurface>,
    phase: AnimPhase,
    target_x: i32,
    target_y: i32,
    lift_px: i32,
    hold_duration_ms: u32,
    static_hold: bool,
}

impl HudWindow {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let hinst = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(hud_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: HUD_CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                HUD_CLASS_NAME,
                w!("ModeTap HUD"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                Some(HMENU::default()),
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW HUD failed: {e}"))?;

            Ok(Self {
                hwnd,
                surface: None,
                phase: AnimPhase::Hidden,
                target_x: 0,
                target_y: 0,
                lift_px: 6,
                hold_duration_ms: 750,
                static_hold: false,
            })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn hide(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
            let _ = KillTimer(Some(self.hwnd), TIMER_HOLD);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.phase = AnimPhase::Hidden;
        self.surface = None;
    }

    pub fn show(
        &mut self,
        hud_cfg: &HudConfig,
        mode: InputMode,
        theme: ResolvedTheme,
        caret_rect: Option<CaretRect>,
        static_hold: bool,
    ) {
        let (work_rect, dpi) = target_monitor_info(caret_rect);
        let scale = (dpi as f32 / 96.0).max(1.0);

        let Ok((surface, pad_x, pad_top, pill_w_px, pill_h_px)) =
            render_pill(mode, hud_cfg.size, theme, scale)
        else {
            return;
        };

        let (pill_x, pill_y) = compute_pill_origin(
            hud_cfg.anchor,
            work_rect,
            caret_rect,
            pill_w_px,
            pill_h_px,
            scale,
        );

        self.target_x = pill_x - pad_x;
        self.target_y = pill_y - pad_top;
        self.lift_px = (6.0 * scale).round() as i32;
        self.hold_duration_ms = hud_cfg.duration_ms.clamp(400, 1500);
        self.static_hold = static_hold;

        let already_visible = !matches!(self.phase, AnimPhase::Hidden);
        self.surface = Some(surface);

        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
            let _ = KillTimer(Some(self.hwnd), TIMER_HOLD);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }

        if static_hold {
            self.phase = AnimPhase::Hold;
            self.commit_layered(self.target_x, self.target_y, 255);
            return;
        }

        if already_visible {
            self.phase = AnimPhase::Hold;
            self.commit_layered(self.target_x, self.target_y, 255);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_HOLD, self.hold_duration_ms, None);
            }
        } else {
            self.phase = AnimPhase::FadeIn {
                start: Instant::now(),
            };
            self.commit_layered(self.target_x, self.target_y + self.lift_px, 12);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ANIM, FRAME_MS, None);
            }
        }
    }

    pub fn on_timer(&mut self, timer_id: usize) {
        if self.static_hold {
            return;
        }
        match timer_id {
            TIMER_ANIM => match self.phase {
                AnimPhase::FadeIn { start } => {
                    let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                    let t = (elapsed / FADE_IN_MS).clamp(0.0, 1.0);
                    // Smooth quartic ease-out for silky Apple/Raycast lift
                    let eased = 1.0 - (1.0 - t).powi(4);
                    let alpha = (eased * 255.0).round().clamp(0.0, 255.0) as u8;
                    let dy = ((1.0 - eased) * self.lift_px as f32).round() as i32;
                    self.commit_layered(self.target_x, self.target_y + dy, alpha);

                    if t >= 1.0 {
                        self.phase = AnimPhase::Hold;
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
                            let _ =
                                SetTimer(Some(self.hwnd), TIMER_HOLD, self.hold_duration_ms, None);
                        }
                    }
                }
                AnimPhase::FadeOut { start } => {
                    let elapsed = start.elapsed().as_secs_f32() * 1000.0;
                    let t = (elapsed / FADE_OUT_MS).clamp(0.0, 1.0);
                    let eased = 1.0 - t * t;
                    let alpha = (eased * 255.0).round().clamp(0.0, 255.0) as u8;
                    if t >= 1.0 || alpha == 0 {
                        self.hide();
                    } else {
                        self.commit_layered(self.target_x, self.target_y, alpha);
                    }
                }
                _ => unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
                },
            },
            TIMER_HOLD => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_HOLD);
                }
                self.phase = AnimPhase::FadeOut {
                    start: Instant::now(),
                };
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_ANIM, FRAME_MS, None);
                }
            }
            _ => {}
        }
    }

    fn commit_layered(&self, x: i32, y: i32, alpha: u8) {
        let Some(surf) = self.surface.as_ref() else {
            return;
        };
        let dst = POINT { x, y };
        let src = POINT { x: 0, y: 0 };
        let size = SIZE {
            cx: surf.width,
            cy: surf.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(surf.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for HudWindow {
    fn drop(&mut self) {
        self.hide();
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

fn render_pill(
    mode: InputMode,
    size_kind: HudSize,
    theme: ResolvedTheme,
    scale: f32,
) -> Result<(DibSurface, i32, i32, i32, i32), String> {
    let (pill_h_dp, pad_x_dp, dot_dp, gap_dp) = match size_kind {
        HudSize::Compact => (30.0f32, 15.0f32, 5.8f32, 8.5f32),
        HudSize::Standard => (36.0f32, 18.0f32, 6.8f32, 10.0f32),
    };

    let label = mode.label();
    let is_cjk = matches!(mode, InputMode::Cn);
    let (face, font_dp, font_weight, tracking_dp, optical_dy_dp) = if is_cjk {
        let fdp = match size_kind {
            HudSize::Compact => 15.0f32,
            HudSize::Standard => 17.0f32,
        };
        (cjk_serif_face(), fdp, FW_SEMIBOLD.0 as i32, 0.0f32, -0.5f32)
    } else {
        let fdp = match size_kind {
            HudSize::Compact => 13.5f32,
            HudSize::Standard => 15.5f32,
        };
        (latin_ui_face(), fdp, FW_SEMIBOLD.0 as i32, 0.75f32, 0.5f32)
    };

    let font_px = (font_dp * scale).round() as i32;
    let tracking_px = (tracking_dp * scale).round() as i32;
    let text_w =
        measure_text_width_with_face(label, face, font_px, font_weight, tracking_px) as f32;

    let pill_h = (pill_h_dp * scale).round();
    let pad_x = (pad_x_dp * scale).round();
    let dot_d = (dot_dp * scale).round();
    let gap = (gap_dp * scale).round();

    let content_w = dot_d + gap + text_w;
    let pill_w = (pad_x * 2.0 + content_w).max(pill_h * 2.35).ceil();

    // Generous transparent shadow padding so dual-layer shadow feathers to alpha=0 with zero edge clip
    let margin_x = (22.0 * scale).round();
    let margin_top = (16.0 * scale).round();
    let margin_bottom = (28.0 * scale).round();

    let total_w = (pill_w + margin_x * 2.0).ceil() as i32;
    let total_h = (pill_h + margin_top + margin_bottom).ceil() as i32;

    let mut surface = DibSurface::new(total_w, total_h)?;

    let cx = margin_x + pill_w * 0.5;
    let cy = margin_top + pill_h * 0.5;
    let half_w = pill_w * 0.5;
    let half_h = pill_h * 0.5;
    let radius = half_h;
    let stroke_w = (1.0 * scale).max(1.0);

    // Dual-layer shadow parameters
    let contact_dy = 1.5 * scale;
    let contact_blur = 2.6 * scale;
    let contact_max_a = if theme.is_dark() { 0.34f32 } else { 0.10f32 };

    let ambient_dy = 4.5 * scale;
    let ambient_blur = 7.8 * scale;
    let ambient_max_a = if theme.is_dark() { 0.34f32 } else { 0.11f32 };
    let edge_fade_px = (4.0 * scale).max(3.0);

    // Surface vertical gradient endpoints
    let (top_r, top_g, top_b, bot_r, bot_g, bot_b, bg_a) = if theme.is_dark() {
        (
            0x29 as f32 / 255.0,
            0x29 as f32 / 255.0,
            0x2E as f32 / 255.0,
            0x1B as f32 / 255.0,
            0x1B as f32 / 255.0,
            0x1F as f32 / 255.0,
            0.94f32,
        )
    } else {
        (
            0xFD as f32 / 255.0,
            0xFC as f32 / 255.0,
            0xFA as f32 / 255.0,
            0xF2 as f32 / 255.0,
            0xEF as f32 / 255.0,
            0xE9 as f32 / 255.0,
            0.95f32,
        )
    };

    // Outer 1px rim
    let (out_r, out_g, out_b, out_a) = if theme.is_dark() {
        (0.0f32, 0.0f32, 0.0f32, 0.48f32)
    } else {
        (28.0 / 255.0, 25.0 / 255.0, 23.0 / 255.0, 0.10f32)
    };
    let (spec_top_a, spec_bot_a) = if theme.is_dark() {
        (0.16f32, 0.04f32)
    } else {
        (0.90f32, 0.25f32)
    };

    // Gemstone indicator dot + ambient radial glow
    let (dr, dg, db) = mode_accent_rgb(mode, theme);
    let dot_r = dr as f32 / 255.0;
    let dot_g = dg as f32 / 255.0;
    let dot_b = db as f32 / 255.0;
    let content_left = margin_x + (pill_w - content_w) * 0.5;
    let dot_cx = content_left + dot_d * 0.5;
    let dot_cy = cy;
    let dot_rad = dot_d * 0.5;
    let halo_rad = 10.5 * scale;
    let halo_max_a = if theme.is_dark() { 0.18f32 } else { 0.15f32 };

    let glint_cx = dot_cx - dot_rad * 0.28;
    let glint_cy = dot_cy - dot_rad * 0.30;
    let glint_rad = (dot_rad * 0.46).max(0.9);
    let glint_max_a = if theme.is_dark() { 0.44f32 } else { 0.50f32 };

    {
        let px_buf = surface.pixels_mut();
        for y in 0..total_h {
            let py = y as f32 + 0.5;
            let edge_y = (py).min(total_h as f32 - py);
            for x in 0..total_w {
                let px = x as f32 + 0.5;
                let idx = ((y * total_w + x) as usize) * 4;

                // Boundary window smoothly pins outer pixels to exact alpha = 0 (zero edge clipping)
                let edge_dist = edge_y.min(px).min(total_w as f32 - px);
                let edge_win = ((edge_dist - 1.0) / edge_fade_px).clamp(0.0, 1.0);

                // 1. Wide ambient drop shadow (y + 4.5dp)
                if edge_win > 0.0 {
                    let d_amb = sd_rounded_box(
                        px,
                        py - ambient_dy,
                        cx,
                        cy,
                        half_w - 0.8 * scale,
                        half_h - 0.8 * scale,
                        (radius - 0.8 * scale).max(1.0),
                    );
                    if d_amb < ambient_blur * 2.6 {
                        let t = ((d_amb + ambient_blur * 0.22) / ambient_blur).max(0.0);
                        let amb_a = ambient_max_a * (-t * t * 1.18).exp() * edge_win;
                        if amb_a > 0.0015 {
                            blend_over(px_buf, idx, 0.03, 0.03, 0.05, amb_a);
                        }
                    }

                    // 2. Tight contact shadow (y + 1.5dp)
                    let d_con = sd_rounded_box(
                        px,
                        py - contact_dy,
                        cx,
                        cy,
                        half_w - 0.4 * scale,
                        half_h - 0.4 * scale,
                        (radius - 0.4 * scale).max(1.0),
                    );
                    if d_con < contact_blur * 2.4 {
                        let t = ((d_con + contact_blur * 0.30) / contact_blur).max(0.0);
                        let con_a = contact_max_a * (-t * t * 1.45).exp() * edge_win;
                        if con_a > 0.0015 {
                            blend_over(px_buf, idx, 0.02, 0.02, 0.04, con_a);
                        }
                    }
                }

                // 3. Pill frosted glass surface (vertical gradient)
                let d = sd_rounded_box(px, py, cx, cy, half_w, half_h, radius);
                let fill_cov = (0.5 - d).clamp(0.0, 1.0);
                if fill_cov > 0.0 {
                    let v = ((py - margin_top) / pill_h).clamp(0.0, 1.0);
                    let gr = lerp(top_r, bot_r, v);
                    let gg = lerp(top_g, bot_g, v);
                    let gb = lerp(top_b, bot_b, v);
                    blend_over(px_buf, idx, gr, gg, gb, bg_a * fill_cov);

                    // 4. Restrained ambient radial glow around status dot (strictly clipped inside pill)
                    let dx = px - dot_cx;
                    let dy = py - dot_cy;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist < halo_rad {
                        let ht = (1.0 - dist / halo_rad).clamp(0.0, 1.0);
                        let ha = halo_max_a * ht * ht * fill_cov;
                        if ha > 0.0015 {
                            blend_over(px_buf, idx, dot_r, dot_g, dot_b, ha);
                        }
                    }

                    // 5. Inner top-weighted specular glass rim (1px inside outer border)
                    let inner_outer = (0.5 - (d + stroke_w)).clamp(0.0, 1.0);
                    let inner_inner = (0.5 - (d + stroke_w * 2.1)).clamp(0.0, 1.0);
                    let spec_cov = (inner_outer - inner_inner).clamp(0.0, 1.0);
                    if spec_cov > 0.0 {
                        // Stronger along top edge, gently fading toward bottom
                        let top_weight = (1.0 - v).powf(1.35);
                        let sa = lerp(spec_bot_a, spec_top_a, top_weight);
                        blend_over(px_buf, idx, 1.0, 1.0, 1.0, sa * spec_cov);
                    }

                    // 6. Outer 1px crisp hairline rim
                    let out_cov = (fill_cov - inner_outer).clamp(0.0, 1.0);
                    if out_cov > 0.0 {
                        blend_over(px_buf, idx, out_r, out_g, out_b, out_a * out_cov);
                    }

                    // 7. Gemstone dot with subtle vertical depth + top-left specular glint
                    let dot_cov = (dot_rad + 0.5 - dist).clamp(0.0, 1.0);
                    if dot_cov > 0.0 {
                        let dv = ((dy / dot_rad) * 0.5 + 0.5).clamp(0.0, 1.0);
                        let shade = lerp(1.08, 0.88, dv);
                        blend_over(
                            px_buf,
                            idx,
                            (dot_r * shade).min(1.0),
                            (dot_g * shade).min(1.0),
                            (dot_b * shade).min(1.0),
                            dot_cov,
                        );

                        let gdx = px - glint_cx;
                        let gdy = py - glint_cy;
                        let gdist = (gdx * gdx + gdy * gdy).sqrt();
                        if gdist < glint_rad {
                            let gt = (1.0 - gdist / glint_rad).clamp(0.0, 1.0);
                            blend_over(px_buf, idx, 1.0, 1.0, 1.0, glint_max_a * gt * gt * dot_cov);
                        }
                    }
                }
            }
        }
    }

    // 8. Crisp per-script typography optically centered with gemstone dot
    let text_rgb = if theme.is_dark() {
        (0xF4, 0xF4, 0xF6)
    } else {
        (0x1C, 0x19, 0x17)
    };
    let text_x = (content_left + dot_d + gap - 1.0 * scale).floor() as i32;
    let text_y = (margin_top + optical_dy_dp * scale).round() as i32;
    let text_box_w = (text_w + 2.0 * scale).ceil() as i32;
    let text_box_h = pill_h.ceil() as i32;
    rasterize_text_with_face(
        &mut surface,
        label,
        face,
        font_px,
        font_weight,
        tracking_px,
        text_x,
        text_y,
        text_box_w,
        text_box_h,
        text_rgb,
        0.96,
    );

    Ok((
        surface,
        margin_x as i32,
        margin_top as i32,
        pill_w.ceil() as i32,
        pill_h.ceil() as i32,
    ))
}

fn target_monitor_info(caret_rect: Option<CaretRect>) -> (RECT, u32) {
    unsafe {
        let hmon = if let Some(c) = caret_rect {
            MonitorFromPoint(POINT { x: c.x, y: c.y }, MONITOR_DEFAULTTONEAREST)
        } else {
            let fg = GetForegroundWindow();
            if !fg.is_invalid() {
                MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
            } else {
                MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
            }
        };

        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        };

        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err() || dpi_x == 0
        {
            dpi_x = 96;
        }
        (work, dpi_x)
    }
}

fn compute_pill_origin(
    anchor: HudAnchor,
    work: RECT,
    caret_rect: Option<CaretRect>,
    pill_w: i32,
    pill_h: i32,
    scale: f32,
) -> (i32, i32) {
    let margin = (14.0 * scale).round() as i32;
    let bottom_offset = (44.0 * scale).round() as i32;

    let bottom_center = || {
        let x = work.left + (work.right - work.left - pill_w) / 2;
        let y = work.bottom - pill_h - bottom_offset;
        (x, y)
    };

    let (raw_x, raw_y) = match anchor {
        HudAnchor::BottomCenter => bottom_center(),
        HudAnchor::WindowTop => {
            let fg = unsafe { GetForegroundWindow() };
            if let Some(wr) = foreground_window_rect(fg) {
                let x = wr.left + (wr.right - wr.left - pill_w) / 2;
                let y = wr.top + (18.0 * scale).round() as i32;
                (x, y)
            } else {
                bottom_center()
            }
        }
        HudAnchor::CaretOrBottom => {
            if let Some(c) = caret_rect {
                let in_bounds = c.x >= work.left - 32
                    && c.x <= work.right + 32
                    && c.y >= work.top - 32
                    && c.y <= work.bottom + 32;
                if in_bounds {
                    let gap = (8.0 * scale).round() as i32;
                    let below_y = c.y + c.height.max(16) + gap;
                    let y = if below_y + pill_h + margin <= work.bottom {
                        below_y
                    } else {
                        c.y - pill_h - gap
                    };
                    (c.x, y)
                } else {
                    bottom_center()
                }
            } else {
                bottom_center()
            }
        }
    };

    let min_x = work.left + margin;
    let max_x = (work.right - pill_w - margin).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - pill_h - margin).max(min_y);

    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
}

fn foreground_window_rect(hwnd: HWND) -> Option<RECT> {
    if hwnd.is_invalid() {
        return None;
    }
    unsafe {
        let mut rc = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rc as *mut RECT).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            return Some(rc);
        }
        if GetWindowRect(hwnd, &mut rc).is_ok() && rc.right > rc.left && rc.bottom > rc.top {
            return Some(rc);
        }
    }
    None
}

unsafe extern "system" fn hud_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TIMER || msg == WM_DESTROY {
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Standalone preview mode (`ModeTap.exe --preview-hud cn|en|caps`), holding crisp pill on screen.
pub fn run_preview_hud(
    config: &AppConfig,
    mode: InputMode,
    theme_override: Option<ThemePreference>,
    hold_ms: u32,
) -> Result<(), String> {
    let mut hud = HudWindow::new()?;
    let theme = resolve_theme(config.feedback.theme, theme_override);
    let preview_cfg = HudConfig {
        enabled: true,
        anchor: HudAnchor::BottomCenter,
        size: config.feedback.hud.size,
        duration_ms: config.feedback.hud.duration_ms,
    };
    hud.show(&preview_cfg, mode, theme, None, true);

    let duration = Duration::from_millis(if hold_ms == 0 { 2200 } else { hold_ms as u64 });
    let start = Instant::now();
    unsafe {
        let _ = SetTimer(Some(hud.hwnd()), 99, 50, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if start.elapsed() >= duration {
                break;
            }
        }
        let _ = KillTimer(Some(hud.hwnd()), 99);
    }
    hud.hide();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_modes_and_themes_cleanly() {
        for mode in [InputMode::Cn, InputMode::En, InputMode::Caps] {
            for theme in [ResolvedTheme::Light, ResolvedTheme::Dark] {
                for scale in [1.0f32, 1.5f32] {
                    let (surf, pad_x, pad_top, w, h) =
                        render_pill(mode, HudSize::Compact, theme, scale).expect("render_pill");
                    assert!(w >= 60 && h >= 28);
                    assert!(pad_x >= 20 && pad_top >= 14);
                    let px = surf.pixels();
                    let opaque_count = px.as_chunks::<4>().0.iter().filter(|p| p[3] > 200).count();
                    assert!(opaque_count > 200, "pill surface should have opaque body");

                    // Verify outer 1px border of DIB is completely transparent (zero shadow clip)
                    let tw = surf.width as usize;
                    let th = surf.height as usize;
                    for x in 0..tw {
                        assert_eq!(px[x * 4 + 3], 0, "top edge must have zero shadow clip");
                        assert_eq!(
                            px[((th - 1) * tw + x) * 4 + 3],
                            0,
                            "bottom edge must have zero shadow clip"
                        );
                    }
                    for y in 0..th {
                        assert_eq!(
                            px[(y * tw) * 4 + 3],
                            0,
                            "left edge must have zero shadow clip"
                        );
                        assert_eq!(
                            px[(y * tw + tw - 1) * 4 + 3],
                            0,
                            "right edge must have zero shadow clip"
                        );
                    }
                }
            }
        }
    }
}
