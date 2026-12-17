//! Text with GDI, as WinForms' TextRenderer drew it: fonts created in pixels from the type tokens,
//! single lines positioned by their vertical centre, measured with DrawTextEx.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::gdip::{Color, Graphics};
use dm_core::win::to_wide;

const FLAGS: u32 = DT_NOPREFIX | DT_SINGLELINE | DT_END_ELLIPSIS;

/// A GDI font with the metrics the C# app measured once per font.
pub struct Font {
    pub hfont: HFONT,
    /// The em size in pixels (System.Drawing's Font.Size for a pixel font).
    pub pixels: f32,
    /// Line spacing rounded up (Font.Height).
    pub height: i32,
    /// Pixels from the top of a text rectangle to the baseline GDI draws.
    pub baseline: i32,
    /// The baseline of a line whose centre is y lies at y + central.
    pub central: f32,
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.hfont) };
    }
}

fn gp_round(value: f32) -> i32 {
    (value + 0.5).floor() as i32
}

impl Font {
    /// A regular-style font of `family` at `pixels` (the weight comes from the family name, as
    /// "Segoe UI Semibold").
    pub fn new(family: &str, pixels: f32) -> Font {
        let mut face = [0u16; 32];
        for (slot, unit) in face.iter_mut().zip(family.encode_utf16().take(31)) {
            *slot = unit;
        }
        let logfont = LOGFONTW {
            lfHeight: -gp_round(pixels),
            lfWidth: 0,
            lfEscapement: 0,
            lfOrientation: 0,
            lfWeight: FW_NORMAL as i32,
            lfItalic: 0,
            lfUnderline: 0,
            lfStrikeOut: 0,
            lfCharSet: DEFAULT_CHARSET as u8,
            lfOutPrecision: OUT_DEFAULT_PRECIS as u8,
            lfClipPrecision: CLIP_DEFAULT_PRECIS as u8,
            lfQuality: DEFAULT_QUALITY as u8,
            lfPitchAndFamily: 0,
            lfFaceName: face,
        };
        let hfont = unsafe { CreateFontIndirectW(&logfont) };
        let metrics = super::gdip::family_metrics(family);
        let (height, central) = match &metrics {
            Some(m) if m.em > 0.0 => {
                let round_away = |v: f32| v.signum() * (v.abs() + 0.5).floor();
                let ascent = round_away(m.ascent * pixels / m.em);
                let descent = round_away(m.descent * pixels / m.em);
                ((m.line_spacing * pixels / m.em).ceil() as i32, (ascent - descent) / 2.0)
            }
            _ => ((pixels * 1.33).ceil() as i32, pixels * 0.35),
        };
        let mut font = Font { hfont, pixels, height, baseline: 0, central };
        font.baseline = measure_baseline(&font);
        font
    }
}

/// Renders "H" white on black and finds the lowest lit row: where GDI puts the baseline.
fn measure_baseline(font: &Font) -> i32 {
    let width = (font.height * 2).max(16);
    let height = font.height * 2 + 8;
    let found = with_dib(width, height, |dc, pixels| unsafe {
        let old = SelectObject(dc, font.hfont);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = RECT { left: 2, top: 0, right: width, bottom: height };
        let text = to_wide("H");
        let mut params = DRAWTEXTPARAMS { cbSize: size_of::<DRAWTEXTPARAMS>() as u32, iTabLength: 0, iLeftMargin: 0, iRightMargin: 0, uiLengthDrawn: 0 };
        DrawTextExW(dc, text.as_ptr() as *mut u16, 1, &mut rect, DT_NOPREFIX | DT_SINGLELINE, &mut params);
        SelectObject(dc, old);
        GdiFlush();
        for y in (0..height).rev() {
            for x in 0..width {
                let red = pixels[(y * width + x) as usize * 4 + 2];
                if red > 128 {
                    return Some(y + 1);
                }
            }
        }
        None
    });
    found.unwrap_or(gp_round(font.pixels))
}

/// A top-down 32-bit DIB on a memory DC, cleared to black, for measuring.
pub fn with_dib<T>(width: i32, height: i32, action: impl FnOnce(HDC, &[u8]) -> T) -> T {
    unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        ReleaseDC(null_mut(), screen);
        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(dc, bitmap);
        let pixels = std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize);
        let result = action(dc, pixels);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        result
    }
}

thread_local! {
    static MEASURE_DC: HDC = unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        ReleaseDC(null_mut(), screen);
        dc
    };
}

/// Width and height of one line of text (TextRenderer.MeasureText without padding); zero for "".
pub fn measure(text: &str, font: &Font) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    MEASURE_DC.with(|&dc| unsafe {
        let old = SelectObject(dc, font.hfont);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT { left: 0, top: 0, right: i32::MAX, bottom: i32::MAX };
        let mut params = DRAWTEXTPARAMS { cbSize: size_of::<DRAWTEXTPARAMS>() as u32, iTabLength: 0, iLeftMargin: 0, iRightMargin: 0, uiLengthDrawn: 0 };
        DrawTextExW(dc, wide.as_ptr() as *mut u16, wide.len() as i32, &mut rect, DT_CALCRECT | DT_NOPREFIX | DT_SINGLELINE, &mut params);
        SelectObject(dc, old);
        (rect.right - rect.left, rect.bottom - rect.top)
    })
}

pub fn width(text: &str, font: &Font) -> i32 {
    measure(text, font).0
}

/// Draws one line in `bounds` (device pixels in the graphics' coordinates), cut with an ellipsis.
pub fn draw_in(g: &Graphics, text: &str, font: &Font, bounds: RECT, color: Color) {
    if text.is_empty() {
        return;
    }
    let (dx, dy) = (g.offset.0.round_ties_even() as i32, g.offset.1.round_ties_even() as i32);
    let clip = g.clip();
    let dc = g.hdc();
    unsafe {
        let saved = SaveDC(dc);
        if let Some(clip) = clip {
            let left = (clip.x + g.offset.0).floor() as i32;
            let top = (clip.y + g.offset.1).floor() as i32;
            let right = (clip.right() + g.offset.0).ceil() as i32;
            let bottom = (clip.bottom() + g.offset.1).ceil() as i32;
            IntersectClipRect(dc, left, top, right, bottom);
        }
        SelectObject(dc, font.hfont);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color.colorref());
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT { left: bounds.left + dx, top: bounds.top + dy, right: bounds.right + dx, bottom: bounds.bottom + dy };
        let mut params = DRAWTEXTPARAMS { cbSize: size_of::<DRAWTEXTPARAMS>() as u32, iTabLength: 0, iLeftMargin: 0, iRightMargin: 0, uiLengthDrawn: 0 };
        DrawTextExW(dc, wide.as_ptr() as *mut u16, wide.len() as i32, &mut rect, FLAGS, &mut params);
        RestoreDC(dc, saved);
    }
    g.release_hdc(dc);
}

/// One line of text whose vertical centre is `center_y`, starting at `x` (Draw.Text).
pub fn draw(g: &Graphics, text: &str, font: &Font, x: f32, center_y: f32, color: Color, max_width: Option<i32>) {
    if text.is_empty() {
        return;
    }
    let top = (center_y + font.central + 0.5).floor() as i32 - font.baseline;
    let left = x.round_ties_even() as i32;
    let width = max_width.map_or(100_000, |w| w.max(1));
    draw_in(g, text, font, RECT { left, top, right: left + width, bottom: top + font.height + 2 }, color);
}

/// Text centred horizontally on `center_x`.
pub fn draw_centered(g: &Graphics, text: &str, font: &Font, center_x: f32, center_y: f32, color: Color) {
    let w = width(text, font);
    draw(g, text, font, center_x - w as f32 / 2.0, center_y, color, None);
}

/// Text ending at `right_x`.
pub fn draw_right(g: &Graphics, text: &str, font: &Font, right_x: f32, center_y: f32, color: Color) {
    let w = width(text, font);
    draw(g, text, font, right_x - w as f32, center_y, color, None);
}

/// Breaks text into lines that fit `width`, at spaces (Draw.Wrap).
pub fn wrap(text: &str, font: &Font, width_limit: i32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.replace("\r\n", "\n").split('\n') {
        let mut current = String::new();
        for word in paragraph.split(' ') {
            let candidate = if current.is_empty() { word.to_string() } else { format!("{current} {word}") };
            if !current.is_empty() && width(&candidate, font) > width_limit {
                lines.push(std::mem::replace(&mut current, word.to_string()));
            } else {
                current = candidate;
            }
        }
        lines.push(current);
    }
    lines
}

/// Wrapped text in a box; returns the height used (Draw.TextWrapped).
pub fn draw_wrapped(g: &Graphics, text: &str, font: &Font, x: f32, y: f32, width_limit: i32, color: Color, line_height: i32) -> i32 {
    let lines = wrap(text, font, width_limit);
    let mut top = y;
    for line in &lines {
        draw(g, line, font, x, top + line_height as f32 / 2.0, color, Some(width_limit));
        top += line_height as f32;
    }
    lines.len() as i32 * line_height
}
