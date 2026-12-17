//! Rasterises Disk Monitor's app icon from the geometry in design/icons.md (the C# IconArt): the
//! standard version at 32 px and up, the small version at 24 px and below; the tray icon with its
//! status badge; the toast PNG and the multi-image .ico.

use std::io::Write;

use windows_sys::Win32::UI::WindowsAndMessaging::HICON;

use super::gdip::{Bitmap, Color, CustomPen, Graphics, PIXEL_FORMAT_32BPP_ARGB, Path, pt};
use super::icons::add_rounded_rect;
use super::theme::Tokens;

/// The state the tray icon shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayBadge {
    Ok,
    Low,
    Medium,
    High,
    Critical,
    Snoozed,
}

const GRADIENT_TOP: Color = Color::argb(255, 0x6E, 0xD3, 0xFF);
const GRADIENT_BOTTOM: Color = Color::argb(255, 0x1F, 0x6F, 0xE0);
const SMALL_BODY: Color = Color::argb(255, 0x2B, 0x8C, 0xEB);
pub const ICO_SIZES: [i32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

/// Renders the icon at `size` pixels on a transparent background.
pub fn render(size: i32) -> Bitmap {
    let bitmap = Bitmap::new(size, size, PIXEL_FORMAT_32BPP_ARGB);
    {
        let g = bitmap.graphics();
        g.clear(Color::TRANSPARENT.with_alpha(0));
        paint(&g, 0.0, 0.0, size as f32);
    }
    bitmap
}

/// Paints the icon into a square of `size` pixels at (x, y).
pub fn paint(g: &Graphics, x: f32, y: f32, size: f32) {
    g.prepare_shapes();
    let k = size / 256.0;
    let small = size <= 24.0;
    let p = |px: f32, py: f32| pt(x + px * k, y + py * k);
    {
        let body = Path::new();
        add_rounded_rect(&body, x + 24.0 * k, y + 24.0 * k, 208.0 * k, 208.0 * k, 40.0 * k);
        if small {
            g.fill_path(&body, SMALL_BODY);
        } else {
            g.fill_path_gradient(&body, pt(0.0, y + 24.0 * k), pt(0.0, y + 232.0 * k), GRADIENT_TOP, GRADIENT_BOTTOM);
        }
    }
    let stroke = (if small { 22.0 } else { 14.0 }) * k;
    let pen = CustomPen::new(Color::WHITE, stroke).round_caps().round_join();
    let drive = Path::new();
    if small {
        add_rounded_rect(&drive, x + 50.0 * k, y + 66.0 * k, 156.0 * k, 124.0 * k, 20.0 * k);
    } else {
        add_rounded_rect(&drive, x + 48.0 * k, y + 68.0 * k, 160.0 * k, 120.0 * k, 20.0 * k);
    }
    g.draw_path_with(&drive, &pen);
    if small {
        let (a, b) = (p(50.0, 150.0), p(206.0, 150.0));
        g.draw_line_with(&pen, a.x, a.y, b.x, b.y);
        g.fill_ellipse(Color::WHITE, x + (174.0 - 12.0) * k, y + (170.0 - 12.0) * k, 24.0 * k, 24.0 * k);
    } else {
        let (a, b) = (p(48.0, 148.0), p(208.0, 148.0));
        g.draw_line_with(&pen, a.x, a.y, b.x, b.y);
        g.fill_ellipse(Color::WHITE, x + (176.0 - 9.0) * k, y + (168.0 - 9.0) * k, 18.0 * k, 18.0 * k);
        g.draw_lines_with(&pen, &[p(68.0, 108.0), p(98.0, 108.0), p(114.0, 82.0), p(136.0, 130.0), p(152.0, 108.0), p(188.0, 108.0)]);
    }
}

/// The tray icon: the small version with the status badge in the bottom-right corner, in the dark
/// theme's colours with a 1.5 px outline in the dark Bg. The caller owns the icon.
pub fn tray_icon(size: i32, badge: TrayBadge) -> HICON {
    let bitmap = render(size);
    {
        let g = bitmap.graphics();
        paint_badge(&g, size, badge);
    }
    bitmap.hicon()
}

pub fn paint_badge(g: &Graphics, size: i32, badge: TrayBadge) {
    g.prepare_shapes();
    let dark = Tokens::dark();
    let size_f = size as f32;
    let diameter = 9.0 * size_f / 16.0;
    let (x, y) = (size_f - diameter, size_f - diameter);
    let scale = diameter / 16.0;
    let outline = 1.5 * size_f / 16.0;
    let fill = match badge {
        TrayBadge::Critical => dark.crit_fill,
        TrayBadge::High => dark.high_fill,
        TrayBadge::Medium => dark.med_fill,
        TrayBadge::Low => dark.low_fill,
        TrayBadge::Snoozed => dark.text_disabled,
        TrayBadge::Ok => dark.ok_fill,
    };
    let p = |px: f32, py: f32| pt(x + px * scale, y + py * scale);
    let shape = Path::new();
    match badge {
        TrayBadge::Critical => shape.add_polygon(&[p(5.0, 1.5), p(11.0, 1.5), p(14.5, 5.0), p(14.5, 11.0), p(11.0, 14.5), p(5.0, 14.5), p(1.5, 11.0), p(1.5, 5.0)]),
        TrayBadge::High => shape.add_polygon(&[p(8.0, 1.5), p(15.0, 14.5), p(1.0, 14.5)]),
        TrayBadge::Medium => shape.add_polygon(&[p(8.0, 1.0), p(15.0, 8.0), p(8.0, 15.0), p(1.0, 8.0)]),
        _ => shape.add_ellipse(x + scale, y + scale, 14.0 * scale, 14.0 * scale),
    }
    let ring = CustomPen::new(dark.bg, outline).round_join();
    g.draw_path_with(&shape, &ring);
    g.fill_path(&shape, fill);
    if badge == TrayBadge::Snoozed {
        let bar = CustomPen::new(dark.bg, (1.5 * size_f / 16.0).max(1.0)).round_caps();
        let (a, b) = (p(4.5, 8.0), p(11.5, 8.0));
        g.draw_line_with(&bar, a.x, a.y, b.x, b.y);
    }
}

/// Writes the toast icon (a PNG).
pub fn save_png(path: &std::path::Path, size: i32) -> bool {
    render(size).save_png(path)
}

/// Writes a standard multi-image icon: ICONDIR, one ICONDIRENTRY per image, then the images. The
/// 256 px image is a PNG; smaller ones are 32-bit bitmaps with an AND mask.
pub fn save_ico(path: &std::path::Path) -> std::io::Result<()> {
    let images: Vec<Vec<u8>> = ICO_SIZES.iter().map(|&size| if size >= 256 { render(size).png_bytes() } else { dib(&render(size)) }).collect();
    let mut file = std::fs::File::create(path)?;
    file.write_all(&0u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&(ICO_SIZES.len() as u16).to_le_bytes())?;
    let mut offset = 6 + 16 * ICO_SIZES.len() as u32;
    for (index, &size) in ICO_SIZES.iter().enumerate() {
        let dimension = if size >= 256 { 0u8 } else { size as u8 };
        file.write_all(&[dimension, dimension, 0, 0])?;
        file.write_all(&1u16.to_le_bytes())?;
        file.write_all(&32u16.to_le_bytes())?;
        file.write_all(&(images[index].len() as u32).to_le_bytes())?;
        file.write_all(&offset.to_le_bytes())?;
        offset += images[index].len() as u32;
    }
    for image in &images {
        file.write_all(image)?;
    }
    Ok(())
}

fn dib(bitmap: &Bitmap) -> Vec<u8> {
    let size = bitmap.width;
    let mask_stride = ((size + 31) / 32 * 4) as usize;
    let mut out = Vec::new();
    for value in [40i32, size, size * 2] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    for value in [0i32, size * size * 4 + mask_stride as i32 * size, 0, 0, 0, 0] {
        out.extend_from_slice(&value.to_le_bytes());
    }
    let mut mask = vec![0u8; mask_stride * size as usize];
    bitmap.with_pixels(PIXEL_FORMAT_32BPP_ARGB, false, |pixels, stride| {
        for y in (0..size as usize).rev() {
            for x in 0..size as usize {
                let at = y * stride + x * 4;
                out.extend_from_slice(&pixels[at..at + 4]); // B, G, R, A
                if pixels[at + 3] == 0 {
                    let row = size as usize - 1 - y;
                    mask[row * mask_stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
    });
    out.extend_from_slice(&mask);
    out
}
