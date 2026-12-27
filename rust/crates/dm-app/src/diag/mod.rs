//! `--render-screens <dir>`: renders every screen with invented data to PNG, in dark, light and high
//! contrast at 100 % and 150 %, and writes index.html. Nothing reaches the user's screen and nothing
//! is written outside the output folder (C# ScreenRenderer.cs). The images match the C# build's
//! pixel for pixel where the port is faithful, so the two sets can be compared file by file.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use dm_core::chkdsk::ChkdskOutcome;
use dm_core::services::AppServices;
use dm_core::time::{self, LocalTime, UtcTime};
use dm_core::{cli, demo, strings};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::kit::menu::{KitMenu, MenuEntry};
use crate::kit::popups;
use crate::shell::MainWindow;
use crate::ui::gdip::{Bitmap, Color, Graphics, PIXEL_FORMAT_32BPP_ARGB};
use crate::ui::icons::IconName;
use crate::ui::theme::{self, Tokens};
use crate::ui::{text, win};

pub const SWITCH: &str = "--render-screens";

/// The fixed "now" of demo mode and the harness: Monday 16 November 2026, 14:20 local time.
pub fn demo_now() -> UtcTime {
    LocalTime::from_parts(2026, 11, 16, 14, 20, 0).to_utc()
}

type Setup = fn(&Rc<MainWindow>);
type Prepare = fn(&Arc<AppServices>);

struct PageScreen {
    name: &'static str,
    page: &'static str,
    size: (i32, i32),
    setup: Option<Setup>,
    prepare: Option<Prepare>,
}

const fn screen(name: &'static str, page: &'static str, width: i32, setup: Option<Setup>, prepare: Option<Prepare>) -> PageScreen {
    PageScreen { name, page, size: (width, 800), setup, prepare }
}

fn page_screens() -> Vec<PageScreen> {
    vec![
        screen("overview", "Overview", 1280, None, None),
        screen("events", "Events", 1280, None, None),
        screen("events-drawer", "Events", 1280, Some(|_| crate::pages::events::with_page(|p| p.preview_drawer())), None),
        screen("events-selection", "Events", 1280, Some(|_| crate::pages::events::with_page(|p| p.preview_selection(3))), None),
        screen("events-empty-filters", "Events", 1280, Some(|_| crate::pages::events::with_page(|p| p.preview_no_match())), None),
        screen("events-50k", "Events", 1280, None, Some(|s| demo::many_events(s, 50_000, 50_000))),
        screen("drives", "Drives", 1280, None, None),
        screen("checkdisk", "CheckDisk", 1280, None, None),
        screen("checkdisk-running", "CheckDisk", 1280, None, Some(|s| demo::scan_running(s))),
        screen("checkdisk-clean", "CheckDisk", 1280, None, Some(|s| demo::scan_finished(s, ChkdskOutcome::Clean))),
        screen(
            "checkdisk-problems",
            "CheckDisk",
            1280,
            None,
            Some(|s| {
                demo::add_refs_volume(s);
                demo::scan_finished(s, ChkdskOutcome::Problems);
            }),
        ),
        screen("checkdisk-error", "CheckDisk", 1280, None, Some(|s| demo::scan_finished(s, ChkdskOutcome::Failed))),
        screen("checkdisk-offer", "CheckDisk", 1280, Some(|w| w.show_check_disk(Some("D:"), Some(crate::pages::ScanOfferReason { reported_utc: Some(time::now().add_hours(-2.0)) }))), None),
        screen("checkdisk-narrow", "CheckDisk", 1000, None, Some(|s| demo::scan_running(s))),
        screen("settings", "Settings", 1280, None, None),
        screen("settings-alerts", "Settings", 1280, Some(|_| section("alerts", None, None)), None),
        screen("settings-notifications", "Settings", 1280, Some(|_| section("notifications", None, None)), None),
        screen("settings-monitoring", "Settings", 1280, Some(|_| section("monitoring", None, None)), None),
        screen("settings-rules", "Settings", 1280, Some(|_| section("rules", Some("disk:153"), None)), Some(low_override)),
        screen("settings-search", "Settings", 1280, Some(|_| section("rules", Some("disk:153"), Some("disk"))), Some(low_override)),
        screen("settings-updates", "Settings", 1280, Some(|_| section("updates", None, None)), None),
        screen("settings-updates-available", "Settings", 1280, Some(|_| section("updates", None, None)), Some(|s| demo::update_available(s))),
        screen("settings-advanced", "Settings", 1280, Some(|_| section("advanced", None, None)), None),
        screen("settings-about", "Settings", 1280, Some(|_| section("about", None, None)), None),
    ]
}

fn section(key: &str, rule: Option<&str>, filter: Option<&str>) {
    let info = rule.map(|_| strings::rule_changed_tier(12));
    crate::pages::settings::with_page(|p| p.preview_section(key, rule, info.as_deref(), filter));
}

fn low_override(services: &Arc<AppServices>) {
    services.settings_mut().rule_overrides.insert("disk:153", "Low".to_string());
}

struct Screen {
    name: String,
    /// Renders the screen at a DPI, and hands over the image of each theme.
    render: Box<dyn Fn(u32, &mut Keep)>,
}

type Keep<'a> = dyn FnMut(&'static str, Bitmap) + 'a;

const THEMES: [(&str, fn() -> Tokens); 3] = [("dark", Tokens::dark), ("light", Tokens::light), ("contrast", high_contrast_sample)];

fn screens() -> Vec<Screen> {
    let mut list = vec![Screen { name: "popup-menu".into(), render: Box::new(popup_menu) }];
    for page in page_screens() {
        let PageScreen { name, page, size, setup, prepare } = page;
        list.push(Screen { name: name.into(), render: Box::new(move |dpi, keep| render_window(page, size, dpi, setup, false, prepare, keep)) });
        if matches!(name, "overview" | "drives" | "settings") {
            list.push(Screen { name: format!("{name}-full"), render: Box::new(move |dpi, keep| render_window(page, size, dpi, setup, true, prepare, keep)) });
        }
    }
    for page in crate::shell::PAGE_ORDER.iter().chain(["Settings"].iter()) {
        let page: &'static str = page;
        list.push(Screen { name: format!("minimum-{}", page.to_ascii_lowercase()), render: Box::new(move |dpi, keep| render_window(page, (960, 600), dpi, None, false, None, keep)) });
    }
    list
}

pub fn run(args: &[String]) -> i32 {
    // First, before anything touches the data folder: point it at a fresh temporary one.
    let data_dir = std::env::temp_dir().join(format!("DiskMonitor-render-{}-{}", std::process::id(), UtcTime::now().ticks()));
    // SAFETY: still single-threaded; nothing else reads the environment yet.
    unsafe { std::env::set_var(dm_core::paths::DATA_DIR_VARIABLE, &data_dir) };
    let output = std::path::absolute(cli::value(args, SWITCH).unwrap_or("screens")).unwrap_or_else(|_| PathBuf::from("screens"));
    let only = cli::value(args, "--only").map(str::to_ascii_lowercase);
    let shard = match cli::value(args, "--shard").map(parse_shard) {
        Some(None) => return 1,
        Some(Some(shard)) => Some(shard),
        None => None,
    };
    if std::fs::create_dir_all(&output).is_err() {
        return 1;
    }
    dm_core::priority::window_open(true);
    crate::app::init_ui();
    theme::set_force_no_animation(true);
    time::pin(Some(demo_now()));
    let started = std::time::Instant::now();
    let mut renders: Vec<(String, &str, u32, String)> = Vec::new();
    let mut position = 0;
    let screens = screens();
    for screen in screens.iter().filter(|screen| only.as_ref().is_none_or(|only| screen.name.starts_with(only.as_str()))) {
        for scale in [100u32, 150] {
            position += 1;
            if shard.is_some_and(|(part, of)| (position - 1) % of != part - 1) {
                continue;
            }
            let dpi = 96 * scale / 100;
            theme::set_dpi_override(Some(dpi));
            (screen.render)(dpi, &mut |theme_name, bitmap| {
                let file = format!("{}-{theme_name}-{scale}.png", screen.name);
                bitmap.save_png(&output.join(&file));
                renders.push((screen.name.clone(), theme_name, scale, file));
            });
        }
    }
    if shard.is_none() {
        write_index(&output, &renders);
    }
    println!("Rendered {} images to {} in {:.1} s", renders.len(), output.display(), started.elapsed().as_secs_f64());
    theme::set_dpi_override(None);
    time::pin(None);
    let _ = std::fs::remove_dir_all(&data_dir);
    0
}

/// "2/8": the second of eight parts of the list, each with every eighth screen, for as many processes.
fn parse_shard(text: &str) -> Option<(usize, usize)> {
    let (part, of) = text.split_once('/')?;
    let (part, of) = (part.parse().ok()?, of.parse().ok()?);
    (1..=of).contains(&part).then_some((part, of))
}

/// A fixed contrast theme (Windows "Night sky" colours) so renders do not depend on the machine.
fn high_contrast_sample() -> Tokens {
    let black = Color::BLACK;
    let white = Color::WHITE;
    let purple = Color::hex(0xD6B4FD);
    Tokens {
        bg: black,
        surface: black,
        raised: black,
        hover: black,
        pressed: black,
        neutral_pill: black,
        crit_pill: black,
        high_pill: black,
        med_pill: black,
        low_pill: black,
        ok_pill: black,
        text: white,
        text2: white,
        text3: white,
        stroke: white,
        stroke_strong: white,
        crit_text: white,
        crit_fill: white,
        high_text: white,
        high_fill: white,
        med_text: white,
        med_fill: white,
        low_text: white,
        low_fill: white,
        ok_text: white,
        ok_fill: white,
        text_disabled: Color::hex(0xA6A6A6),
        accent: purple,
        accent_hover: purple,
        accent_pressed: purple,
        selected: purple,
        on_accent: black,
        on_selected: black,
        danger_fill: purple,
        danger_hover: purple,
        danger_pressed: purple,
        on_danger: black,
        is_dark: true,
        ..Tokens::high_contrast()
    }
}

/// The Events context menu exactly as its layered window shows it (the composed per-pixel-alpha
/// image), over the page background.
fn popup_menu(dpi: u32, keep: &mut Keep) {
    for (name, tokens) in THEMES {
        theme::set(tokens());
        keep(name, popup_menu_image(dpi));
    }
}

fn popup_menu_image(dpi: u32) -> Bitmap {
    let size = theme::s(dpi, 420);
    let canvas = Bitmap::new(size, size, PIXEL_FORMAT_32BPP_ARGB);
    {
        let g = canvas.graphics();
        g.clear(theme::tokens().bg);
        let entries = vec![
            MenuEntry::item(strings::ROW_DETAILS, || {}).icon(IconName::Info).shortcut(strings::SHORTCUT_ENTER),
            MenuEntry::item(strings::REC_OPEN_DRIVE, || {}).icon(IconName::Drive).shortcut(strings::SHORTCUT_CTRL_ENTER),
            MenuEntry::separator(),
            MenuEntry::item(strings::MARK_AS_READ, || {}).icon(IconName::Check),
            MenuEntry::item(strings::IGNORE_THIS_KIND, || {}).icon(IconName::Ignore).shortcut(strings::SHORTCUT_CTRL_I),
            MenuEntry::item(strings::CHANGE_TIER, || {}).submenu(Vec::new()),
            MenuEntry::separator(),
            MenuEntry::item(strings::COPY_DETAILS, || {}).icon(IconName::Copy).shortcut(strings::SHORTCUT_CTRL_C),
            MenuEntry::item(strings::OPEN_IN_EVENT_VIEWER, || {}).icon(IconName::Open),
        ];
        let menu = KitMenu::preview(entries, dpi);
        if let Some(composed) = popups::compose(menu.as_ref()) {
            g.draw_image(&composed, 0, 0);
        }
    }
    canvas
}

/// Runs pending messages (Application.DoEvents).
fn pump() {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Renders the main window off-screen with demo data, on a page, at a logical size. It is created once and
/// goes through the themes as it does when the user changes them: creating it takes the most time.
fn render_window(page: &str, logical: (i32, i32), dpi: u32, setup: Option<Setup>, full_height: bool, prepare: Option<Prepare>, keep: &mut Keep) {
    theme::set(THEMES[0].1());
    let services = AppServices::new(Arc::new(|job| job()), true);
    demo::populate(&services, 20_261_116);
    if let Some(prepare) = prepare {
        prepare(&services);
    }
    let scale = |v: i32| (v as f64 * dpi as f64 / 96.0).round_ties_even() as i32;
    let (width, height) = (scale(logical.0), scale(logical.1));
    let window = MainWindow::create_offscreen(&services, page, width, height);
    pump();
    if let Some(setup) = setup {
        setup(&window);
    }
    pump();
    if full_height && let Some(current) = window.current_page() {
        let viewport = height - scale(72) - scale(24);
        let content = current.arrange(current.base().kit.width(), viewport);
        let extra = (content - viewport).clamp(0, 6000);
        window.set_client_size(width, height + extra);
        pump();
    }
    let root = window.root();
    for (index, (name, tokens)) in THEMES.into_iter().enumerate() {
        if index > 0 {
            theme::set(tokens());
            window.on_theme_changed();
            pump();
        }
        crate::kit::control::KitControl::on_layout(root.as_ref());
        keep(name, capture_tree(root.hwnd()));
    }
    win::destroy(window.hwnd());
    pump();
    services.shutdown();
}

/// Captures a window and its children in z-order: each window paints its own client area, then
/// its children from the bottom up, each at its offset (unclipped, as the C# harness does).
pub fn capture_tree(root: HWND) -> Bitmap {
    let (width, height) = win::client_size(root);
    let (width, height) = (width.max(1), height.max(1));
    let mut canvas = vec![0u32; (width * height) as usize];
    render(root, (0, 0), &mut canvas, width, height);
    let bitmap = Bitmap::new(width, height, PIXEL_FORMAT_32BPP_ARGB);
    bitmap.with_pixels(PIXEL_FORMAT_32BPP_ARGB, true, |data, stride| {
        for y in 0..height as usize {
            for x in 0..width as usize {
                let value = canvas[y * width as usize + x];
                data[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
    });
    bitmap
}

fn render(hwnd: HWND, offset: (i32, i32), canvas: &mut [u32], canvas_width: i32, canvas_height: i32) {
    // The whole window: a native child's scroll bar lies outside its client area.
    let b = win::bounds(hwnd);
    let (w, h) = (b.right - b.left, b.bottom - b.top);
    if w <= 0 || h <= 0 {
        return;
    }
    text::with_dib(w, h, |sheet| {
        match win::handler(hwnd) {
            Some(handler) => {
                let mut g = Graphics::on_canvas(sheet);
                handler.render(&mut g, w, h);
            }
            None => unsafe {
                // A native window (a text box's edit control) prints itself.
                SendMessageW(hwnd, WM_PRINT, sheet.dc as usize, (PRF_CLIENT | PRF_ERASEBKGND | PRF_NONCLIENT) as isize);
            },
        }
        let bits = sheet.pixels();
        for y in 0..h {
            let cy = offset.1 + y;
            if cy < 0 || cy >= canvas_height {
                continue;
            }
            for x in 0..w {
                let cx = offset.0 + x;
                if cx < 0 || cx >= canvas_width {
                    continue;
                }
                let i = ((y * w + x) * 4) as usize;
                let pixel = u32::from_le_bytes([bits[i], bits[i + 1], bits[i + 2], 255]);
                canvas[(cy * canvas_width + cx) as usize] = pixel;
            }
        }
    });
    let mut children = win::children(hwnd);
    children.reverse();
    for child in children {
        if win::is_visible_self(child) {
            let b = win::bounds(child);
            render(child, (offset.0 + b.left, offset.1 + b.top), canvas, canvas_width, canvas_height);
        }
    }
}

fn write_index(output: &Path, renders: &[(String, &str, u32, String)]) {
    let mut html = String::from("<!doctype html><meta charset=\"utf-8\"><title>Disk Monitor renders</title>");
    html.push_str("<style>body{background:#1f1f1f;color:#f5f5f5;font-family:Segoe UI,sans-serif;margin:24px}");
    html.push_str("h2{font-size:16px;margin:32px 0 8px}figure{display:inline-block;margin:0 16px 16px 0;vertical-align:top}");
    html.push_str("figcaption{font-size:12px;color:#cecece;margin-bottom:4px}img{border:1px solid #454545;max-width:100%}</style>");
    html.push_str("<h1>Disk Monitor renders</h1>");
    let mut last = "";
    for (screen, theme_name, scale, file) in renders {
        if screen != last {
            html.push_str(&format!("<h2>{screen}</h2>"));
            last = screen;
        }
        html.push_str(&format!("<figure><figcaption>{theme_name} · {scale} %</figcaption><img src=\"{file}\"></figure>"));
    }
    let _ = std::fs::write(output.join("index.html"), html);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shards_are_parts_of_a_whole() {
        assert_eq!((parse_shard("1/1"), parse_shard("8/8")), (Some((1, 1)), Some((8, 8))));
        for bad in ["", "3", "0/4", "5/4", "1/0", "a/4", "1/4/2", "-1/4"] {
            assert_eq!(parse_shard(bad), None, "{bad}");
        }
    }
}
