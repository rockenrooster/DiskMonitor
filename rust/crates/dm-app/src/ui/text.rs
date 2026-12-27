//! Text with GDI, as WinForms' TextRenderer drew it: fonts created in pixels from the type tokens,
//! single lines positioned by their vertical centre, measured with DrawTextEx.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::gdip::{Canvas, Color, Graphics, RectF};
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
        // Another font may get the same handle.
        let _ = MEASURED.try_with(|known| known.borrow_mut().remove(&(self.hfont as usize)));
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
    let found = with_dib(width, height, |canvas| unsafe {
        let dc = canvas.dc;
        let old = SelectObject(dc, font.hfont);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = RECT { left: 2, top: 0, right: width, bottom: height };
        let text = to_wide("H");
        let mut params = DRAWTEXTPARAMS { cbSize: size_of::<DRAWTEXTPARAMS>() as u32, iTabLength: 0, iLeftMargin: 0, iRightMargin: 0, uiLengthDrawn: 0 };
        DrawTextExW(dc, text.as_ptr() as *mut u16, 1, &mut rect, DT_NOPREFIX | DT_SINGLELINE, &mut params);
        SelectObject(dc, old);
        let pixels = canvas.pixels();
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
pub fn with_dib<T>(width: i32, height: i32, action: impl FnOnce(Canvas) -> T) -> T {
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
        let result = action(Canvas { dc, bits: bits.cast(), width, height });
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

thread_local! {
    /// The sizes of texts by font. Every layout measures the same words again, and there are several
    /// for each thing that changes on a page.
    static MEASURED: RefCell<HashMap<usize, HashMap<String, (i32, i32)>>> = RefCell::new(HashMap::new());
}

/// Known sizes per font at most, and the longest text (in bytes) that is worth keeping.
const MAX_MEASURED: usize = 4096;
const MAX_MEASURED_LENGTH: usize = 200;

/// Width and height of one line of text (TextRenderer.MeasureText without padding); zero for "".
pub fn measure(text: &str, font: &Font) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    if text.len() > MAX_MEASURED_LENGTH {
        return measure_now(text, font);
    }
    MEASURED.with(|known| {
        let mut known = known.borrow_mut();
        let sizes = known.entry(font.hfont as usize).or_default();
        if let Some(&size) = sizes.get(text) {
            return size;
        }
        if sizes.len() >= MAX_MEASURED {
            sizes.clear();
        }
        let size = measure_now(text, font);
        sizes.insert(text.to_string(), size);
        size
    })
}

fn measure_now(text: &str, font: &Font) -> (i32, i32) {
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
    // DrawText keeps the text inside these bounds.
    if !g.shows(RectF::new(bounds.left as f32, bounds.top as f32, (bounds.right - bounds.left) as f32, (bounds.bottom - bounds.top) as f32)) {
        return;
    }
    let clip = g.clip();
    let (dx, dy) = (g.offset.0.round_ties_even() as i32, g.offset.1.round_ties_even() as i32);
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

/// Breaks text into lines that fit `width`, at spaces (Draw.Wrap). A word that is wider than a line, such
/// as a path or a GUID, goes on in the next one.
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
            while width(&current, font) > width_limit
                && let Some(at) = last_fitting(&current, font, width_limit)
            {
                let rest = current.split_off(at);
                lines.push(std::mem::replace(&mut current, rest));
            }
        }
        lines.push(current);
    }
    lines
}

/// The end of the longest start of `text` that fits, at least one character. `None` when the text has
/// only one.
fn last_fitting(text: &str, font: &Font, width_limit: i32) -> Option<usize> {
    // A line holds no more characters than pixels; what lies behind need not be measured.
    let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).skip(1).take(width_limit.max(1) as usize).collect();
    let fitting = ends.partition_point(|&end| width(&text[..end], font) <= width_limit);
    ends.get(fitting.saturating_sub(1)).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Breaking at spaces only, as it was.
    fn wrap_at_spaces(text: &str, font: &Font, width_limit: i32) -> Vec<String> {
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

    #[test]
    fn a_known_size_is_the_size() {
        crate::ui::gdip::startup();
        let known = |font: &Font| MEASURED.with(|known| known.borrow().get(&(font.hfont as usize)).map_or(0, HashMap::len));
        let (small, large) = (Font::new("Segoe UI", 12.0), Font::new("Segoe UI", 24.0));
        for text in ["Disk 0", "不良ブロック", "Disk 0"] {
            assert_eq!((measure(text, &small), measure(text, &large)), (measure_now(text, &small), measure_now(text, &large)));
        }
        assert!(width("Disk 0", &small) < width("Disk 0", &large));
        assert_eq!((known(&small), known(&large)), (2, 2));
        measure(&"x".repeat(MAX_MEASURED_LENGTH + 1), &small);
        assert_eq!(known(&small), 2, "a long text is not kept");
        for i in 0..MAX_MEASURED {
            measure(&i.to_string(), &small);
        }
        assert!(known(&small) <= MAX_MEASURED);
        let handle = small.hfont as usize;
        drop(small);
        assert!(MEASURED.with(|known| !known.borrow().contains_key(&handle)), "the next font with this handle starts afresh");
    }

    #[test]
    fn lines_break_at_spaces_and_only_long_words_elsewhere() {
        crate::ui::gdip::startup();
        let font = Font::new("Segoe UI", 14.0);
        let prose = "The driver detected a controller error.\r\n\r\n  Indented, with  two spaces.\nSecond paragraph that is long enough to need more than one line of text.";
        for limit in [120, 260, 900] {
            assert_eq!(wrap(prose, &font, limit), wrap_at_spaces(prose, &font, limit));
        }
        let path = r"\\?\Volume{5e1f7a20-0b6c-4d6d-9c1e-3a5f0c2d7b11}\Users\山田太郎\Документы\report.docx";
        let lines = wrap(&format!("The file {path} is damaged."), &font, 150);
        assert!(lines.len() > 4 && lines.iter().all(|line| !line.is_empty() && width(line, &font) <= 150), "{lines:?}");
        assert_eq!(lines[0], "The file");
        assert_eq!(lines.concat(), format!("The file{path}is damaged."), "nothing is lost, and the text goes on behind the path");
        assert_eq!(wrap("山田", &font, 1), ["山", "田"], "a line has at least one character");
    }
}
