//! Builds and parses the diskmonitor: links that toast buttons carry. A link selects a view and
//! never acts: any program can open such a link, so it must not start a scan, change a setting,
//! snooze, or name a file.

use crate::chkdsk::runner::normalize_volume;
use crate::paths::PROTOCOL_SCHEME;
use crate::win::shell::escape_data_string;

const MAX_LINK_LENGTH: usize = 2048;
const MAX_EVENT_KEY_LENGTH: usize = 256;

pub const VERB_SHOW: &str = "show";
pub const VERB_OPEN: &str = "open";
pub const VERB_EVENT: &str = "event";
pub const VERB_SCAN: &str = "scan";
pub const VERB_EXIT: &str = "exit";

/// Page keys a link may name. They are identifiers, not display text.
pub const PAGE_KEYS: [&str; 5] = ["Overview", "Events", "Drives", "CheckDisk", "Settings"];

/// A request delivered to the running app: a toast click, a second launch, or a command-line switch.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AppCommand {
    pub verb: String,
    /// Arguments with case-insensitive names, in order.
    pub arguments: Vec<(String, String)>,
}

impl AppCommand {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.arguments.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// What a link asks the app to show. Every kind is a view; none of them acts.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LinkTarget {
    /// Bring the window forward on the page it was on.
    Show,
    /// A page, by key.
    Page(&'static str),
    /// The Events page with one event's details open.
    Event(String),
    /// The Check Disk page with a volume selected and an offer to scan it. Nothing starts.
    ScanOffer(String),
}

fn prefix() -> String {
    format!("{PROTOCOL_SCHEME}:")
}

pub fn for_event(key: &str) -> String {
    format!("{}{VERB_EVENT}?key={}", prefix(), escape_data_string(key))
}

pub fn for_page(page: &str) -> String {
    format!("{}{VERB_OPEN}?page={}", prefix(), escape_data_string(page))
}

pub fn for_scan(volume: &str) -> String {
    format!("{}{VERB_SCAN}?volume={}", prefix(), escape_data_string(volume.trim_end_matches(':')))
}

/// Percent-decoding as .NET's Uri.UnescapeDataString: valid UTF-8 escapes decode, anything else
/// stays as written.
pub fn unescape_data_string(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = ((bytes[index + 1] as char).to_digit(16), (bytes[index + 2] as char).to_digit(16))
        {
            out.push((high * 16 + low) as u8);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Parses a link. Links can arrive from anywhere (any program may open a diskmonitor: URL), so
/// the result is untrusted input: callers must validate every argument.
pub fn try_parse(text: Option<&str>) -> Option<AppCommand> {
    let text = text?;
    let prefix = prefix();
    if text.trim().is_empty() || text.len() > MAX_LINK_LENGTH || !text.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(&prefix)) {
        return None;
    }
    let body = text[prefix.len()..].trim_start_matches('/');
    let (verb_part, query) = match body.find('?') {
        Some(at) => (&body[..at], Some(&body[at + 1..])),
        None => (body, None),
    };
    let mut verb = verb_part.trim_matches('/').to_lowercase();
    let mut arguments: Vec<(String, String)> = Vec::new();
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let Some(equals) = pair.find('=').filter(|&e| e > 0) else {
            continue;
        };
        let key = unescape_data_string(&pair[..equals]);
        let value = unescape_data_string(&pair[equals + 1..]);
        match arguments.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(&key)) {
            Some(existing) => existing.1 = value,
            None => arguments.push((key, value)),
        }
    }
    if verb.is_empty() {
        verb = VERB_SHOW.into();
    }
    Some(AppCommand { verb, arguments })
}

/// Turns any link text into the view it selects. Never fails. Unknown verbs, unknown pages,
/// malformed or oversized links all end in `LinkTarget::Show`. A link can never exit the app: that
/// needs the plain `exit` command of a second launch with `--exit`.
pub fn resolve(text: Option<&str>) -> LinkTarget {
    let Some(command) = try_parse(text) else {
        return LinkTarget::Show;
    };
    match command.verb.as_str() {
        VERB_OPEN => match PAGE_KEYS.iter().find(|key| command.get("page").is_some_and(|page| key.eq_ignore_ascii_case(page))) {
            Some(page) => LinkTarget::Page(page),
            None => LinkTarget::Show,
        },
        VERB_EVENT => match command.get("key") {
            Some(key) if !key.trim().is_empty() && key.encode_utf16().count() <= MAX_EVENT_KEY_LENGTH => LinkTarget::Event(key.to_string()),
            _ => LinkTarget::Page("Events"),
        },
        VERB_SCAN => match normalize_volume(command.get("volume")) {
            Some(volume) => LinkTarget::ScanOffer(volume),
            None => LinkTarget::Page("CheckDisk"),
        },
        _ => LinkTarget::Show,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_resolves_links() {
        assert_eq!(for_event("System|12|3"), "diskmonitor:event?key=System%7C12%7C3");
        assert_eq!(resolve(Some(&for_event("System|12|3"))), LinkTarget::Event("System|12|3".into()));
        assert_eq!(resolve(Some(&for_page("CheckDisk"))), LinkTarget::Page("CheckDisk"));
        assert_eq!(resolve(Some("DISKMONITOR://open?PAGE=settings")), LinkTarget::Page("Settings"));
        assert_eq!(resolve(Some(&for_scan("D:"))), LinkTarget::ScanOffer("D:".into()));
        assert_eq!(resolve(Some("diskmonitor:scan?volume=../x")), LinkTarget::Page("CheckDisk"));
        assert_eq!(resolve(Some("diskmonitor:event")), LinkTarget::Page("Events"));
        assert_eq!(resolve(Some("diskmonitor:exit")), LinkTarget::Show);
        assert_eq!(resolve(Some("diskmonitor:open?page=Format")), LinkTarget::Show);
        assert_eq!(resolve(Some("https://example.com")), LinkTarget::Show);
        assert_eq!(resolve(None), LinkTarget::Show);
        assert_eq!(resolve(Some(&format!("diskmonitor:event?key={}", "a".repeat(3000)))), LinkTarget::Show);
        assert_eq!(unescape_data_string("a%20b%zz%C3%A9"), "a b%zzé");
    }
}
