//! GDI+ through its flat API: the rasterizer System.Drawing wraps, so shapes, anti-aliasing and
//! the half-pixel offset come out pixel for pixel as in the C# app. Text is GDI (see text.rs), as
//! WinForms' TextRenderer drew it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Graphics::Gdi::HDC;
use windows_sys::Win32::Graphics::GdiPlus::*;
use windows_sys::Win32::UI::WindowsAndMessaging::HICON;

/// An ARGB colour, as System.Drawing.Color.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Color {
    pub a: u8,
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color { a: 0, r: 255, g: 255, b: 255 };
    pub const WHITE: Color = Color { a: 255, r: 255, g: 255, b: 255 };
    pub const BLACK: Color = Color { a: 255, r: 0, g: 0, b: 0 };

    pub const fn hex(rgb: u32) -> Color {
        Color { a: 255, r: (rgb >> 16) as u8, g: (rgb >> 8) as u8, b: rgb as u8 }
    }

    pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> Color {
        Color { a, r, g, b }
    }

    /// The same colour with another alpha (Color.FromArgb(alpha, color)).
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    pub fn to_argb(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    /// GDI's COLORREF (0x00BBGGRR).
    pub fn colorref(self) -> u32 {
        (self.b as u32) << 16 | (self.g as u32) << 8 | self.r as u32
    }

    /// HSL brightness as Color.GetBrightness.
    pub fn brightness(self) -> f32 {
        let (r, g, b) = (self.r as f32 / 255.0, self.g as f32 / 255.0, self.b as f32 / 255.0);
        (r.max(g).max(b) + r.min(g).min(b)) / 2.0
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// RectangleF.Inflate: grows by `dx` on the left and right and `dy` on the top and bottom.
    pub fn inflate(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(self.x - dx, self.y - dy, self.w + 2.0 * dx, self.h + 2.0 * dy)
    }

    pub fn offset(&self, dx: f32, dy: f32) -> RectF {
        RectF::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

pub const fn pt(x: f32, y: f32) -> PointF {
    PointF { x, y }
}

static STARTED: std::sync::Once = std::sync::Once::new();

/// Starts GDI+ once for the process.
pub fn startup() {
    STARTED.call_once(|| {
        let input = GdiplusStartupInput { GdiplusVersion: 1, DebugEventCallback: 0, SuppressBackgroundThread: 0, SuppressExternalCodecs: 0 };
        let mut token = 0usize;
        unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
    });
}

// --- cached pens and brushes (the C# ThemeResources caches), per thread -----------------------------

struct Pen(*mut GpPen);
struct Brush(*mut GpSolidFill);

impl Drop for Pen {
    fn drop(&mut self) {
        unsafe { GdipDeletePen(self.0) };
    }
}

impl Drop for Brush {
    fn drop(&mut self) {
        unsafe { GdipDeleteBrush(self.0 as *mut GpBrush) };
    }
}

thread_local! {
    static PENS: RefCell<HashMap<(u32, u32, bool), Pen>> = RefCell::new(HashMap::new());
    static BRUSHES: RefCell<HashMap<u32, Brush>> = RefCell::new(HashMap::new());
}

/// Drops every cached pen and brush (on a theme change, as the C# resources were disposed).
pub fn clear_cache() {
    PENS.with(|p| p.borrow_mut().clear());
    BRUSHES.with(|b| b.borrow_mut().clear());
}

fn with_brush<T>(color: Color, action: impl FnOnce(*mut GpBrush) -> T) -> T {
    BRUSHES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let brush = cache.entry(color.to_argb()).or_insert_with(|| {
            let mut brush = null_mut();
            unsafe { GdipCreateSolidFill(color.to_argb(), &mut brush) };
            Brush(brush)
        });
        action(brush.0 as *mut GpBrush)
    })
}

fn with_pen<T>(color: Color, width: f32, round: bool, action: impl FnOnce(*mut GpPen) -> T) -> T {
    PENS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let pen = cache.entry((color.to_argb(), width.to_bits(), round)).or_insert_with(|| {
            let mut pen = null_mut();
            unsafe {
                GdipCreatePen1(color.to_argb(), width, UnitWorld, &mut pen);
                if round {
                    GdipSetPenStartCap(pen, LineCapRound);
                    GdipSetPenEndCap(pen, LineCapRound);
                    GdipSetPenLineJoin(pen, LineJoinRound);
                }
            }
            Pen(pen)
        });
        action(pen.0)
    })
}

/// A pen built for one drawing (dashes, other joins), deleted after use.
pub struct CustomPen(*mut GpPen);

impl CustomPen {
    pub fn new(color: Color, width: f32) -> CustomPen {
        let mut pen = null_mut();
        unsafe { GdipCreatePen1(color.to_argb(), width, UnitWorld, &mut pen) };
        CustomPen(pen)
    }

    pub fn round_caps(self) -> Self {
        unsafe {
            GdipSetPenStartCap(self.0, LineCapRound);
            GdipSetPenEndCap(self.0, LineCapRound);
        }
        self
    }

    pub fn round_join(self) -> Self {
        unsafe { GdipSetPenLineJoin(self.0, LineJoinRound) };
        self
    }

    /// Dash lengths in multiples of the pen width, with round dash caps.
    pub fn dashes(self, pattern: &[f32]) -> Self {
        unsafe {
            GdipSetPenDashCap197819(self.0, DashCapRound);
            GdipSetPenDashArray(self.0, pattern.as_ptr(), pattern.len() as i32);
        }
        self
    }
}

impl Drop for CustomPen {
    fn drop(&mut self) {
        unsafe { GdipDeletePen(self.0) };
    }
}

// --- paths ---------------------------------------------------------------------------------------

pub struct Path(*mut GpPath);

impl Default for Path {
    fn default() -> Self {
        Self::new()
    }
}

impl Path {
    pub fn new() -> Path {
        let mut path = null_mut();
        unsafe { GdipCreatePath(FillModeAlternate, &mut path) };
        Path(path)
    }

    pub fn raw(&self) -> *mut GpPath {
        self.0
    }

    pub fn start_figure(&self) {
        unsafe { GdipStartPathFigure(self.0) };
    }

    pub fn close_figure(&self) {
        unsafe { GdipClosePathFigure(self.0) };
    }

    pub fn add_arc(&self, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) {
        unsafe { GdipAddPathArc(self.0, x, y, w, h, start, sweep) };
    }

    pub fn add_line(&self, x1: f32, y1: f32, x2: f32, y2: f32) {
        unsafe { GdipAddPathLine(self.0, x1, y1, x2, y2) };
    }

    pub fn add_lines(&self, points: &[PointF]) {
        unsafe { GdipAddPathLine2(self.0, points.as_ptr().cast(), points.len() as i32) };
    }

    pub fn add_bezier(&self, p1: PointF, p2: PointF, p3: PointF, p4: PointF) {
        unsafe { GdipAddPathBezier(self.0, p1.x, p1.y, p2.x, p2.y, p3.x, p3.y, p4.x, p4.y) };
    }

    pub fn add_ellipse(&self, x: f32, y: f32, w: f32, h: f32) {
        unsafe { GdipAddPathEllipse(self.0, x, y, w, h) };
    }

    pub fn add_polygon(&self, points: &[PointF]) {
        unsafe { GdipAddPathPolygon(self.0, points.as_ptr().cast(), points.len() as i32) };
    }

    pub fn add_rectangle(&self, x: f32, y: f32, w: f32, h: f32) {
        unsafe { GdipAddPathRectangle(self.0, x, y, w, h) };
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        unsafe { GdipDeletePath(self.0) };
    }
}

// --- bitmaps -------------------------------------------------------------------------------------

pub const PIXEL_FORMAT_32BPP_RGB: i32 = 0x0002_2009;
pub const PIXEL_FORMAT_32BPP_ARGB: i32 = 0x0026_200A;
pub const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;

pub struct Bitmap {
    raw: *mut GpBitmap,
    pub width: i32,
    pub height: i32,
}

impl Bitmap {
    pub fn new(width: i32, height: i32, format: i32) -> Bitmap {
        let mut raw = null_mut();
        unsafe { GdipCreateBitmapFromScan0(width, height, 0, format, null_mut(), &mut raw) };
        Bitmap { raw, width, height }
    }

    pub fn image(&self) -> *mut GpImage {
        self.raw as *mut GpImage
    }

    pub fn graphics(&self) -> Graphics {
        let mut g = null_mut();
        unsafe { GdipGetImageGraphicsContext(self.image(), &mut g) };
        Graphics { raw: g, offset: (0.0, 0.0), clip: None }
    }

    /// Reads or writes every pixel as 32-bit BGRA rows in `format`.
    pub fn with_pixels<T>(&self, format: i32, write: bool, action: impl FnOnce(&mut [u8], usize) -> T) -> T {
        let rect = Rect { X: 0, Y: 0, Width: self.width, Height: self.height };
        let mut data: BitmapData = unsafe { std::mem::zeroed() };
        let mode = if write { ImageLockModeRead | ImageLockModeWrite } else { ImageLockModeRead };
        unsafe { GdipBitmapLockBits(self.raw, &rect, mode as u32, format, &mut data) };
        let stride = data.Stride as usize;
        let slice = unsafe { std::slice::from_raw_parts_mut(data.Scan0 as *mut u8, stride * self.height as usize) };
        let result = action(slice, stride);
        unsafe { GdipBitmapUnlockBits(self.raw, &mut data) };
        result
    }

    pub fn save_png(&self, path: &std::path::Path) -> bool {
        // The PNG encoder's class id, fixed by GDI+.
        let png = windows_sys::core::GUID::from_u128(0x557CF406_1A04_11D3_9A73_0000F81EF32E);
        let wide = dm_core::win::to_wide(&path.to_string_lossy());
        unsafe { GdipSaveImageToFile(self.image(), wide.as_ptr(), &png, null()) == 0 }
    }

    pub fn png_bytes(&self) -> Vec<u8> {
        let path = std::env::temp_dir().join(format!("diskmonitor-{}-{}.png", std::process::id(), self.width));
        let bytes = if self.save_png(&path) { std::fs::read(&path).unwrap_or_default() } else { Vec::new() };
        let _ = std::fs::remove_file(&path);
        bytes
    }

    pub fn hicon(&self) -> HICON {
        let mut icon = null_mut();
        unsafe { GdipCreateHICONFromBitmap(self.raw, &mut icon) };
        icon as HICON
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { GdipDisposeImage(self.image()) };
    }
}

// --- graphics ------------------------------------------------------------------------------------

/// A drawing surface. Tracks the translation and the clip rectangle it was given, so GDI text drawn
/// on its device context lands where TextRenderer put it.
pub struct Graphics {
    raw: *mut GpGraphics,
    pub offset: (f32, f32),
    clip: Option<RectF>,
}

impl Graphics {
    pub fn from_hdc(hdc: HDC) -> Graphics {
        let mut g = null_mut();
        unsafe { GdipCreateFromHDC(hdc, &mut g) };
        Graphics { raw: g, offset: (0.0, 0.0), clip: None }
    }

    pub fn raw(&self) -> *mut GpGraphics {
        self.raw
    }

    /// Anti-aliasing with a half-pixel offset, so a 1 px line at x + 0.5 covers one pixel column.
    pub fn prepare_shapes(&self) {
        unsafe {
            GdipSetSmoothingMode(self.raw, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(self.raw, PixelOffsetModeHalf);
        }
    }

    pub fn set_smoothing(&self, anti_alias: bool) {
        unsafe { GdipSetSmoothingMode(self.raw, if anti_alias { SmoothingModeAntiAlias } else { SmoothingModeNone }) };
    }

    pub fn set_pixel_offset_half(&self, half: bool) {
        unsafe { GdipSetPixelOffsetMode(self.raw, if half { PixelOffsetModeHalf } else { PixelOffsetModeNone }) };
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        unsafe { GdipTranslateWorldTransform(self.raw, dx, dy, MatrixOrderPrepend) };
        self.offset.0 += dx;
        self.offset.1 += dy;
    }

    pub fn clear(&self, color: Color) {
        unsafe { GdipGraphicsClear(self.raw, color.to_argb()) };
    }

    /// Clips to `rect` (in the current coordinates).
    pub fn set_clip(&mut self, rect: RectF) {
        unsafe { GdipSetClipRect(self.raw, rect.x, rect.y, rect.w, rect.h, CombineModeReplace) };
        self.clip = Some(rect.offset(self.offset.0, self.offset.1));
    }

    pub fn reset_clip(&mut self) {
        unsafe { GdipResetClip(self.raw) };
        self.clip = None;
    }

    pub fn clip(&self) -> Option<RectF> {
        self.clip.map(|c| c.offset(-self.offset.0, -self.offset.1))
    }

    pub fn fill_rect(&self, rect: RectF, color: Color) {
        with_brush(color, |b| unsafe { GdipFillRectangle(self.raw, b, rect.x, rect.y, rect.w, rect.h) });
    }

    pub fn fill_path(&self, path: &Path, color: Color) {
        with_brush(color, |b| unsafe { GdipFillPath(self.raw, b, path.0) });
    }

    pub fn draw_path(&self, path: &Path, color: Color, width: f32, round: bool) {
        with_pen(color, width, round, |p| unsafe { GdipDrawPath(self.raw, p, path.0) });
    }

    pub fn draw_path_with(&self, path: &Path, pen: &CustomPen) {
        unsafe { GdipDrawPath(self.raw, pen.0, path.0) };
    }

    pub fn draw_line(&self, color: Color, width: f32, round: bool, x1: f32, y1: f32, x2: f32, y2: f32) {
        with_pen(color, width, round, |p| unsafe { GdipDrawLine(self.raw, p, x1, y1, x2, y2) });
    }

    pub fn draw_line_with(&self, pen: &CustomPen, x1: f32, y1: f32, x2: f32, y2: f32) {
        unsafe { GdipDrawLine(self.raw, pen.0, x1, y1, x2, y2) };
    }

    pub fn draw_lines_with(&self, pen: &CustomPen, points: &[PointF]) {
        unsafe { GdipDrawLines(self.raw, pen.0, points.as_ptr().cast(), points.len() as i32) };
    }

    pub fn draw_lines(&self, color: Color, width: f32, round: bool, points: &[PointF]) {
        with_pen(color, width, round, |p| unsafe { GdipDrawLines(self.raw, p, points.as_ptr().cast(), points.len() as i32) });
    }

    pub fn fill_ellipse(&self, color: Color, x: f32, y: f32, w: f32, h: f32) {
        with_brush(color, |b| unsafe { GdipFillEllipse(self.raw, b, x, y, w, h) });
    }

    pub fn draw_ellipse(&self, color: Color, width: f32, x: f32, y: f32, w: f32, h: f32) {
        with_pen(color, width, false, |p| unsafe { GdipDrawEllipse(self.raw, p, x, y, w, h) });
    }

    pub fn draw_ellipse_with(&self, pen: &CustomPen, x: f32, y: f32, w: f32, h: f32) {
        unsafe { GdipDrawEllipse(self.raw, pen.0, x, y, w, h) };
    }

    pub fn draw_arc(&self, color: Color, width: f32, round: bool, rect: RectF, start: f32, sweep: f32) {
        with_pen(color, width, round, |p| unsafe { GdipDrawArc(self.raw, p, rect.x, rect.y, rect.w, rect.h, start, sweep) });
    }

    pub fn fill_pie(&self, color: Color, rect: RectF, start: f32, sweep: f32) {
        with_brush(color, |b| unsafe { GdipFillPie(self.raw, b, rect.x, rect.y, rect.w, rect.h, start, sweep) });
    }

    /// A vertical linear gradient fill (LinearGradientBrush from two points).
    pub fn fill_path_gradient(&self, path: &Path, from: PointF, to: PointF, top: Color, bottom: Color) {
        let mut brush = null_mut();
        unsafe {
            GdipCreateLineBrush((&from as *const PointF).cast(), (&to as *const PointF).cast(), top.to_argb(), bottom.to_argb(), WrapModeTile, &mut brush);
            GdipFillPath(self.raw, brush as *mut GpBrush, path.0);
            GdipDeleteBrush(brush as *mut GpBrush);
        }
    }

    /// Fills a path with a bitmap whose origin is at (dx, dy) (a clamped TextureBrush).
    pub fn fill_path_texture(&self, path: &Path, bitmap: &Bitmap, dx: f32, dy: f32) {
        let mut brush = null_mut();
        unsafe {
            GdipCreateTexture(bitmap.image(), WrapModeClamp, &mut brush);
            GdipTranslateTextureTransform(brush, dx, dy, MatrixOrderPrepend);
            GdipFillPath(self.raw, brush as *mut GpBrush, path.0);
            GdipDeleteBrush(brush as *mut GpBrush);
        }
    }

    /// Draws a bitmap at its own size with nearest-neighbour sampling (DrawImageUnscaled).
    pub fn draw_image(&self, bitmap: &Bitmap, x: i32, y: i32) {
        unsafe {
            let mut previous_offset = 0;
            let mut previous_interpolation = 0;
            GdipGetPixelOffsetMode(self.raw, &mut previous_offset);
            GdipGetInterpolationMode(self.raw, &mut previous_interpolation);
            GdipSetPixelOffsetMode(self.raw, PixelOffsetModeHalf);
            GdipSetInterpolationMode(self.raw, InterpolationModeNearestNeighbor);
            GdipDrawImageRectI(self.raw, bitmap.image(), x, y, bitmap.width, bitmap.height);
            GdipSetPixelOffsetMode(self.raw, previous_offset);
            GdipSetInterpolationMode(self.raw, previous_interpolation);
        }
    }

    /// The device context, for GDI text. Release it before drawing with GDI+ again.
    pub fn hdc(&self) -> HDC {
        let mut hdc = null_mut();
        unsafe { GdipGetDC(self.raw, &mut hdc) };
        hdc
    }

    pub fn release_hdc(&self, hdc: HDC) {
        unsafe { GdipReleaseDC(self.raw, hdc) };
    }

    pub fn flush(&self) {
        unsafe { GdipFlush(self.raw, FlushIntentionSync) };
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        unsafe { GdipDeleteGraphics(self.raw) };
    }
}

/// Font family metrics in design units, for the text baseline maths of ThemeResources.TextMetrics.
pub struct FamilyMetrics {
    pub em: f32,
    pub ascent: f32,
    pub descent: f32,
    pub line_spacing: f32,
}

pub fn family_metrics(family: &str) -> Option<FamilyMetrics> {
    let wide = dm_core::win::to_wide(family);
    let mut handle: *mut GpFontFamily = null_mut();
    if unsafe { GdipCreateFontFamilyFromName(wide.as_ptr(), null_mut(), &mut handle) } != 0 {
        return None;
    }
    let (mut em, mut ascent, mut descent, mut spacing) = (0u16, 0u16, 0u16, 0u16);
    unsafe {
        GdipGetEmHeight(handle, 0, &mut em);
        GdipGetCellAscent(handle, 0, &mut ascent);
        GdipGetCellDescent(handle, 0, &mut descent);
        GdipGetLineSpacing(handle, 0, &mut spacing);
        GdipDeleteFontFamily(handle);
    }
    Some(FamilyMetrics { em: em as f32, ascent: ascent as f32, descent: descent as f32, line_spacing: spacing as f32 })
}
