//! Icon geometry as data, on the 16 x 16 grid of design/icons.md (the C# IconGeometry). One
//! primitive per entry, separated by '|': `R x y w h r` rounded rectangle; `G points` polygon;
//! `P points` polyline; `L x1 y1 x2 y2` line; `C cx cy r` stroked circle; `F cx cy r` filled circle
//! (also stroked, as the SVG group's stroke applies to it); `S d` SVG path data (M, L, H, V, C, Z).

use super::gdip::{Path, PointF, pt};

/// Every icon of design/icons.md (the C# IconName), with its kebab-case key. The whole design set
/// is kept, including icons no screen uses yet.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IconName {
    Dashboard,
    Issues,
    Library,
    Scans,
    Schedule,
    Tools,
    Settings,
    Search,
    Bell,
    Filter,
    Refresh,
    Play,
    Pause,
    Stop,
    Close,
    Add,
    Check,
    ChevronRight,
    ChevronDown,
    ChevronLeft,
    ChevronUp,
    More,
    Folder,
    FolderAdd,
    Photo,
    Video,
    Music,
    Clock,
    Shield,
    ShieldCheck,
    Undo,
    Quarantine,
    Trash,
    Open,
    Copy,
    Download,
    Report,
    Info,
    Ignore,
    Drive,
    Update,
    Menu,
    Database,
    Engine,
    SortDown,
    SortUp,
    BellOff,
}

#[allow(dead_code)]
impl IconName {
    pub const ALL: [IconName; 47] = [IconName::Dashboard, IconName::Issues, IconName::Library, IconName::Scans, IconName::Schedule, IconName::Tools, IconName::Settings, IconName::Search, IconName::Bell, IconName::Filter, IconName::Refresh, IconName::Play, IconName::Pause, IconName::Stop, IconName::Close, IconName::Add, IconName::Check, IconName::ChevronRight, IconName::ChevronDown, IconName::ChevronLeft, IconName::ChevronUp, IconName::More, IconName::Folder, IconName::FolderAdd, IconName::Photo, IconName::Video, IconName::Music, IconName::Clock, IconName::Shield, IconName::ShieldCheck, IconName::Undo, IconName::Quarantine, IconName::Trash, IconName::Open, IconName::Copy, IconName::Download, IconName::Report, IconName::Info, IconName::Ignore, IconName::Drive, IconName::Update, IconName::Menu, IconName::Database, IconName::Engine, IconName::SortDown, IconName::SortUp, IconName::BellOff];

    /// The key the design files use, for example "chevron-down".
    pub fn key(self) -> &'static str {
        match self {
            IconName::Dashboard => "dashboard",
            IconName::Issues => "issues",
            IconName::Library => "library",
            IconName::Scans => "scans",
            IconName::Schedule => "schedule",
            IconName::Tools => "tools",
            IconName::Settings => "settings",
            IconName::Search => "search",
            IconName::Bell => "bell",
            IconName::Filter => "filter",
            IconName::Refresh => "refresh",
            IconName::Play => "play",
            IconName::Pause => "pause",
            IconName::Stop => "stop",
            IconName::Close => "close",
            IconName::Add => "add",
            IconName::Check => "check",
            IconName::ChevronRight => "chevron-right",
            IconName::ChevronDown => "chevron-down",
            IconName::ChevronLeft => "chevron-left",
            IconName::ChevronUp => "chevron-up",
            IconName::More => "more",
            IconName::Folder => "folder",
            IconName::FolderAdd => "folder-add",
            IconName::Photo => "photo",
            IconName::Video => "video",
            IconName::Music => "music",
            IconName::Clock => "clock",
            IconName::Shield => "shield",
            IconName::ShieldCheck => "shield-check",
            IconName::Undo => "undo",
            IconName::Quarantine => "quarantine",
            IconName::Trash => "trash",
            IconName::Open => "open",
            IconName::Copy => "copy",
            IconName::Download => "download",
            IconName::Report => "report",
            IconName::Info => "info",
            IconName::Ignore => "ignore",
            IconName::Drive => "drive",
            IconName::Update => "update",
            IconName::Menu => "menu",
            IconName::Database => "database",
            IconName::Engine => "engine",
            IconName::SortDown => "sort-down",
            IconName::SortUp => "sort-up",
            IconName::BellOff => "bell-off",
        }
    }

    /// Geometry on the 16 px grid: R rounded rect, G polygon, P polyline, L line, C circle, F dot, S path data.
    pub fn source(self) -> &'static str {
        match self {
            IconName::Dashboard => "R 2.5 2.5 4.5 5 1|R 9 2.5 4.5 3 1|R 9 7.5 4.5 6 1|R 2.5 9.5 4.5 4 1",
            IconName::Issues => "G 8,2.5 14,13 2,13|L 8 6.5 8 9.5|F 8 11.25 0.5",
            IconName::Library => "L 3.5 2.5 3.5 13.5|L 7 2.5 7 13.5|L 10 3.5 13 13.5",
            IconName::Scans => "P 1.5,8 4.5,8 6.5,3.5 9.5,12.5 11.5,8 14.5,8",
            IconName::Schedule => "R 2.5 3.5 11 10 1.5|L 2.5 6.5 13.5 6.5|L 5.5 2 5.5 4.5|L 10.5 2 10.5 4.5|F 5.5 9.75 0.5|F 8 9.75 0.5|F 10.5 9.75 0.5",
            IconName::Tools => "R 2.5 5 11 8.5 1.5|P 6,5 6,3 10,3 10,5|L 8 7.5 8 11|L 6.25 9.25 9.75 9.25",
            IconName::Settings => "L 2.5 4.5 8 4.5|L 12 4.5 13.5 4.5|C 10 4.5 1.75|L 2.5 11.5 4 11.5|L 8 11.5 13.5 11.5|C 6 11.5 1.75",
            IconName::Search => "C 7 7 4.5|L 10.4 10.4 14 14",
            IconName::Bell => "S M4 11.5 V7.5 C4 5 5.8 3 8 3 C10.2 3 12 5 12 7.5 V11.5|L 2.75 11.5 13.25 11.5|L 6.75 13.75 9.25 13.75",
            IconName::Filter => "G 2.5,3.5 13.5,3.5 9.5,8.5 9.5,12.5 6.5,13.5 6.5,8.5",
            IconName::Refresh => "S M13 8 C13 10.76 10.76 13 8 13 C5.24 13 3 10.76 3 8 C3 5.24 5.24 3 8 3 C9.6 3 11 3.75 11.9 4.9|P 12.25,2.25 12.25,5.25 9.25,5.25",
            IconName::Play => "G 5,3.5 12.5,8 5,12.5",
            IconName::Pause => "L 5.5 3.5 5.5 12.5|L 10.5 3.5 10.5 12.5",
            IconName::Stop => "R 4 4 8 8 1",
            IconName::Close => "L 4 4 12 12|L 12 4 4 12",
            IconName::Add => "L 8 3 8 13|L 3 8 13 8",
            IconName::Check => "P 3,8.5 6.5,12 13,4.5",
            IconName::ChevronRight => "P 6,3.5 10.5,8 6,12.5",
            IconName::ChevronDown => "P 3.5,6 8,10.5 12.5,6",
            IconName::ChevronLeft => "P 10,3.5 5.5,8 10,12.5",
            IconName::ChevronUp => "P 3.5,10 8,5.5 12.5,10",
            IconName::More => "F 3.5 8 0.6|F 8 8 0.6|F 12.5 8 0.6",
            IconName::Folder => "S M2 4.5 H6 L7.5 6 H14 V12.5 H2 Z",
            IconName::FolderAdd => "S M2 4.5 H6 L7.5 6 H14 V12.5 H2 Z|L 8 7.75 8 10.75|L 6.5 9.25 9.5 9.25",
            IconName::Photo => "R 2.5 3.5 11 9 1.5|C 5.75 6.75 1|P 2.5,11 6,8 8.5,10.25 10.5,8.5 13.5,11",
            IconName::Video => "R 2 4 8.5 8 1.5|P 10.5,6.9 14,4.9 14,11.1 10.5,9.1",
            IconName::Music => "P 6,11.5 6,4 12.5,3 12.5,10.5|C 4.5 11.5 1.5|C 11 10.5 1.5",
            IconName::Clock => "C 8 8 5.5|P 8,4.75 8,8 10.25,9.5",
            IconName::Shield => "S M8 2 L13 4 V8 C13 10.9 10.9 13.2 8 14 C5.1 13.2 3 10.9 3 8 V4 Z",
            IconName::ShieldCheck => "S M8 2 L13 4 V8 C13 10.9 10.9 13.2 8 14 C5.1 13.2 3 10.9 3 8 V4 Z|P 5.75,8 7.4,9.6 10.25,6.5",
            IconName::Undo => "S M3.5 6.5 H10 C12 6.5 13.5 8 13.5 10 C13.5 12 12 13.5 10 13.5 H6.5|P 6,4 3.5,6.5 6,9",
            IconName::Quarantine => "R 2.5 3 11 3 0.75|P 3.5,6 3.5,12.5 12.5,12.5 12.5,6|L 6.5 8.75 9.5 8.75",
            IconName::Trash => "L 3 4.5 13 4.5|P 6,4.5 6,3 10,3 10,4.5|P 4.25,4.5 5,13.5 11,13.5 11.75,4.5|L 6.75 7 6.75 11|L 9.25 7 9.25 11",
            IconName::Open => "P 7,3.5 3.5,3.5 3.5,12.5 12.5,12.5 12.5,9|P 9.5,3.5 12.5,3.5 12.5,6.5|L 12.5 3.5 7.5 8.5",
            IconName::Copy => "R 5.5 5.5 8 8 1.5|P 10.5,3.5 10.5,2.5 2.5,2.5 2.5,10.5 3.5,10.5",
            IconName::Download => "L 8 2.5 8 10.5|P 4.5,7.5 8,11 11.5,7.5|L 3 13.5 13 13.5",
            IconName::Report => "S M4 2.5 H9.5 L12 5 V13.5 H4 Z|P 9.5,2.5 9.5,5 12,5|L 6 8 10 8|L 6 10.5 10 10.5",
            IconName::Info => "C 8 8 5.5|L 8 7.25 8 11|F 8 5.1 0.5",
            IconName::Ignore => "C 8 8 5.5|L 4.1 4.1 11.9 11.9",
            IconName::Drive => "R 2.5 4 11 8 1.5|L 2.5 9 13.5 9|F 11 10.5 0.4",
            IconName::Update => "C 8 8 5.5|P 5.5,8 8,5.5 10.5,8|L 8 5.5 8 11",
            IconName::Menu => "L 2.5 4.5 13.5 4.5|L 2.5 8 13.5 8|L 2.5 11.5 13.5 11.5",
            IconName::Database => "S M3 4.5 C3 3.4 5.2 2.5 8 2.5 C10.8 2.5 13 3.4 13 4.5 V11.5 C13 12.6 10.8 13.5 8 13.5 C5.2 13.5 3 12.6 3 11.5 Z|S M3 4.5 C3 5.6 5.2 6.5 8 6.5 C10.8 6.5 13 5.6 13 4.5|S M3 8 C3 9.1 5.2 10 8 10 C10.8 10 13 9.1 13 8",
            IconName::Engine => "R 4.5 4.5 7 7 1|L 6.5 2 6.5 4.5|L 9.5 2 9.5 4.5|L 6.5 11.5 6.5 14|L 9.5 11.5 9.5 14|L 2 6.5 4.5 6.5|L 2 9.5 4.5 9.5|L 11.5 6.5 14 6.5|L 11.5 9.5 14 9.5",
            IconName::SortDown => "P 4.5,6.5 8,10 11.5,6.5",
            IconName::SortUp => "P 4.5,9.5 8,6 11.5,9.5",
            IconName::BellOff => "S M4 11.5 V7.5 C4 5 5.8 3 8 3 C10.2 3 12 5 12 7.5 V11.5|L 2.75 11.5 13.25 11.5|L 6.75 13.75 9.25 13.75|L 2.5 2.5 13.5 13.5",
        }
    }
}

/// Builds the stroked outline and the filled dots of an icon, scaled from the 16 px grid.
pub fn build(icon: IconName, scale: f32) -> (Path, Option<Path>) {
    build_source(icon.source(), scale)
}

fn numbers(text: &str) -> Vec<f32> {
    text.split([' ', ',']).filter(|s| !s.is_empty()).map(|s| s.parse().unwrap_or(0.0)).collect()
}

fn points(text: &str, scale: f32) -> Vec<PointF> {
    text.split(' ')
        .filter(|s| !s.is_empty())
        .map(|pair| {
            let mut xy = pair.split(',').map(|v| v.parse::<f32>().unwrap_or(0.0));
            pt(xy.next().unwrap_or(0.0) * scale, xy.next().unwrap_or(0.0) * scale)
        })
        .collect()
}

pub fn build_source(source: &str, scale: f32) -> (Path, Option<Path>) {
    let stroke = Path::new();
    let mut fill: Option<Path> = None;
    for part in source.split('|') {
        let primitive = part.trim();
        let kind = primitive.chars().next().unwrap_or(' ');
        let body = primitive[kind.len_utf8()..].trim();
        match kind {
            'R' => {
                let v = numbers(body);
                stroke.start_figure();
                add_rounded_rect(&stroke, v[0] * scale, v[1] * scale, v[2] * scale, v[3] * scale, v[4] * scale);
            }
            'G' | 'P' => {
                let points = points(body, scale);
                stroke.start_figure();
                stroke.add_lines(&points);
                if kind == 'G' {
                    stroke.close_figure();
                }
            }
            'L' => {
                let v = numbers(body);
                stroke.start_figure();
                stroke.add_line(v[0] * scale, v[1] * scale, v[2] * scale, v[3] * scale);
            }
            'C' | 'F' => {
                let v = numbers(body);
                let r = v[2] * scale;
                stroke.start_figure();
                stroke.add_ellipse(v[0] * scale - r, v[1] * scale - r, 2.0 * r, 2.0 * r);
                if kind == 'F' {
                    fill.get_or_insert_with(Path::new).add_ellipse(v[0] * scale - r, v[1] * scale - r, 2.0 * r, 2.0 * r);
                }
            }
            'S' => add_svg_path(&stroke, body, scale, 0.0, 0.0),
            _ => {}
        }
    }
    (stroke, fill)
}

fn tokenize(data: &str) -> Vec<String> {
    let chars: Vec<char> = data.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() || c == ',' {
            i += 1;
            continue;
        }
        if c.is_alphabetic() {
            tokens.push(c.to_string());
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
            i += 1;
        }
        tokens.push(chars[start..i].iter().collect());
    }
    tokens
}

/// Appends SVG path data (absolute M, L, H, V, C and Z only) to a path.
pub fn add_svg_path(path: &Path, data: &str, scale: f32, offset_x: f32, offset_y: f32) {
    let tokens = tokenize(data);
    let number = |i: usize| tokens.get(i).and_then(|t| t.parse::<f32>().ok()).unwrap_or(0.0);
    let mut i = 0;
    let mut current = pt(0.0, 0.0);
    let mut start = pt(0.0, 0.0);
    let mut command = 'M';
    path.start_figure();
    while i < tokens.len() {
        let first = tokens[i].chars().next().unwrap_or(' ');
        if first.is_alphabetic() {
            command = first;
            i += 1;
            if command == 'Z' {
                path.close_figure();
                current = start;
                continue;
            }
        }
        match command {
            'M' => {
                current = pt(number(i) * scale + offset_x, number(i + 1) * scale + offset_y);
                start = current;
                path.start_figure();
                i += 2;
                command = 'L'; // further pairs are implicit line-tos
            }
            'L' => {
                let next = pt(number(i) * scale + offset_x, number(i + 1) * scale + offset_y);
                path.add_line(current.x, current.y, next.x, next.y);
                current = next;
                i += 2;
            }
            'H' => {
                let next = pt(number(i) * scale + offset_x, current.y);
                path.add_line(current.x, current.y, next.x, next.y);
                current = next;
                i += 1;
            }
            'V' => {
                let next = pt(current.x, number(i) * scale + offset_y);
                path.add_line(current.x, current.y, next.x, next.y);
                current = next;
                i += 1;
            }
            'C' => {
                let c1 = pt(number(i) * scale + offset_x, number(i + 1) * scale + offset_y);
                let c2 = pt(number(i + 2) * scale + offset_x, number(i + 3) * scale + offset_y);
                let end = pt(number(i + 4) * scale + offset_x, number(i + 5) * scale + offset_y);
                path.add_bezier(current, c1, c2, end);
                current = end;
                i += 6;
            }
            _ => return,
        }
    }
}

/// A rounded rectangle whose corners are quarter circles of radius `r`.
pub fn add_rounded_rect(path: &Path, x: f32, y: f32, w: f32, h: f32, r: f32) {
    let r = r.min(w.min(h) / 2.0);
    if r <= 0.01 {
        path.add_rectangle(x, y, w, h);
        return;
    }
    let d = 2.0 * r;
    path.add_arc(x, y, d, d, 180.0, 90.0);
    path.add_arc(x + w - d, y, d, d, 270.0, 90.0);
    path.add_arc(x + w - d, y + h - d, d, d, 0.0, 90.0);
    path.add_arc(x, y + h - d, d, d, 90.0, 90.0);
    path.close_figure();
}
