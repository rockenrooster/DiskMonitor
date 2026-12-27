//! How far a CHKDSK run has got, worked out from its output. CHKDSK's own "Total" figure restarts
//! after stage 1 of an online scan (35 % at the end of stage 1, then 0 to 2 % until the end) and its
//! ETA then climbs to hours, so neither is used. The percentage comes from the stage CHKDSK announces
//! ("Stage 2: ...") and the progress within it ("Stage: 41%"), each stage an equal share, and it never
//! goes back. FAT and exFAT report "N percent complete" instead, which is used as it is. The time
//! left is estimated from the time taken so far.

use super::ChkdskMode;
use crate::time::UtcTime;
use crate::win::trailing_digits;

const MINIMUM_FOR_ESTIMATE: f64 = 0.05;
const MINIMUM_ELAPSED_SECONDS: f64 = 10.0;

pub struct ChkdskProgress {
    /// An online scan and a repair have three stages; a repair that also looks for bad sectors has five.
    stages: i32,
    stage: i32,
    stage_total: i64,
    fraction: f64,
    first: Option<UtcTime>,
    /// The overall percentage, or `None` until CHKDSK reports a stage or a percentage.
    pub percent: Option<i32>,
}

impl ChkdskProgress {
    pub fn new(mode: ChkdskMode) -> Self {
        ChkdskProgress { stages: if mode == ChkdskMode::FixAndRecover { 5 } else { 3 }, stage: 0, stage_total: 0, fraction: 0.0, first: None, percent: None }
    }

    /// A permanent output line; "Stage N:" starts stage N.
    pub fn on_line(&mut self, line: &str, now: UtcTime) {
        self.first.get_or_insert(now);
        if let Some(stage) = stage_header(line)
            && stage > self.stage
        {
            self.stage = stage;
            self.stage_total = 0;
            self.advance(self.stage_start(self.stage));
        }
    }

    /// The self-overwriting progress line.
    pub fn on_progress(&mut self, text: &str, now: UtcTime) {
        self.first.get_or_insert(now);
        if self.stage > 0
            && let Some(within_stage) = stage_percent(text)
        {
            // A stage also reports shorter side passes ("Progress: 188874 of 188874", the reparse
            // points during index verification) that reach 100 % long before the stage ends, and
            // placeholders ("0 of 0"). Only the stage's largest count is followed.
            let counts = counts_total(text);
            let total = counts.unwrap_or(self.stage_total);
            if (counts.is_some() && total == 0) || total < self.stage_total {
                return;
            }
            self.stage_total = total;
            let share = within_stage as f64 / 100.0 / self.stages.max(self.stage) as f64;
            self.advance(self.stage_start(self.stage) + share);
        } else if let Some(overall) = percent_complete(text) {
            self.advance(overall as f64 / 100.0);
        }
    }

    /// Seconds left at the pace so far; `None` until 5 % and 10 seconds are behind.
    pub fn time_left_seconds(&self, now: UtcTime) -> Option<f64> {
        let first = self.first?;
        let elapsed = now.seconds_since(first);
        if self.fraction < MINIMUM_FOR_ESTIMATE || elapsed < MINIMUM_ELAPSED_SECONDS {
            return None;
        }
        Some((elapsed * (1.0 - self.fraction) / self.fraction).round_ties_even())
    }

    fn stage_start(&self, stage: i32) -> f64 {
        (stage - 1) as f64 / self.stages.max(stage) as f64
    }

    fn advance(&mut self, fraction: f64) {
        self.fraction = self.fraction.max(fraction.clamp(0.0, 1.0));
        self.percent = Some((self.fraction * 100.0).floor() as i32);
    }
}

/// Leading ASCII digits of `text` as a number clamped to 0..=100 (the C# `Number` helper).
fn number(digits: &str) -> Option<i32> {
    if digits.is_empty() {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    Some(value.clamp(0, 100) as i32)
}

fn digits_from(text: &str, start: usize) -> &str {
    let rest = &text[start..];
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    &rest[..end]
}

fn skip_spaces(text: &str, start: usize) -> usize {
    let rest = &text[start..];
    start + (rest.len() - rest.trim_start().len())
}

/// `^\s*Stage (\d+):`, ignoring case.
fn stage_header(line: &str) -> Option<i32> {
    let start = skip_spaces(line, 0);
    let rest = &line[start..];
    if !rest.get(..6).is_some_and(|word| word.eq_ignore_ascii_case("Stage ")) {
        return None;
    }
    let digits = digits_from(line, start + 6);
    if line[start + 6 + digits.len()..].starts_with(':') { number(digits) } else { None }
}

/// `Stage:\s*(\d+)\s*%`, ignoring case, anywhere in the text.
fn stage_percent(text: &str) -> Option<i32> {
    let folded = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = folded[from..].find("stage:") {
        let at = from + found + 6;
        let digits_start = skip_spaces(text, at);
        let digits = digits_from(text, digits_start);
        let after = skip_spaces(text, digits_start + digits.len());
        if !digits.is_empty() && text[after..].starts_with('%') {
            return number(digits);
        }
        from = at;
    }
    None
}

/// `Progress:\s*\d+\s+of\s+(\d+)\s+done`, ignoring case: the total.
fn counts_total(text: &str) -> Option<i64> {
    let folded = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = folded[from..].find("progress:") {
        let at = from + found + 9;
        from = at;
        let first_start = skip_spaces(text, at);
        let first = digits_from(text, first_start);
        if first.is_empty() {
            continue;
        }
        let of_start = skip_spaces(text, first_start + first.len());
        if of_start == first_start + first.len() || !folded[of_start..].starts_with("of") {
            continue;
        }
        let total_start = skip_spaces(text, of_start + 2);
        if total_start == of_start + 2 {
            continue;
        }
        let total = digits_from(text, total_start);
        let done_start = skip_spaces(text, total_start + total.len());
        if !total.is_empty() && done_start > total_start + total.len() && folded[done_start..].starts_with("done") {
            return total.parse().ok();
        }
    }
    None
}

/// `(\d+) percent complete`, ignoring case.
fn percent_complete(text: &str) -> Option<i32> {
    let folded = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = folded[from..].find(" percent complete") {
        let at = from + found;
        let digits = trailing_digits(&text[..at]);
        if !digits.is_empty() {
            return number(digits);
        }
        from = at + 1;
    }
    None
}

/// True for FAT and exFAT's "N percent complete." progress text.
pub fn is_percent_complete(text: &str) -> bool {
    percent_complete(text).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> UtcTime {
        UtcTime::from_parts(2026, 1, 1, 0, 0, 0).add_seconds(seconds)
    }

    #[test]
    fn follows_stages_and_never_goes_back() {
        let mut p = ChkdskProgress::new(ChkdskMode::Scan);
        p.on_progress("Progress: 10 of 100 done; Stage: 10%; Total: 3%; ETA: 0:10:00", at(0.0));
        assert_eq!(p.percent, None, "no stage announced yet");
        p.on_line("Stage 1: Examining basic file system structure ...", at(1.0));
        assert_eq!(p.percent, Some(0));
        p.on_progress("Progress: 50 of 100 done; Stage: 50%; Total: 17%; ETA: 0:10:00", at(5.0));
        assert_eq!(p.percent, Some(16));
        // A short side pass with a smaller total is ignored, as are placeholders.
        p.on_progress("Progress: 10 of 10 done; Stage: 100%; Total: 35%", at(6.0));
        p.on_progress("Progress: 0 of 0 done; Stage: 99%; Total: 35%", at(6.5));
        assert_eq!(p.percent, Some(16));
        p.on_line("  Stage 2: Examining file name linkage ...", at(7.0));
        assert_eq!(p.percent, Some(33));
        p.on_line("Stage 1: again", at(8.0));
        assert_eq!(p.percent, Some(33));
        assert_eq!(p.time_left_seconds(at(9.0)), None, "under 10 seconds");
        assert_eq!(p.time_left_seconds(at(21.0)), Some(42.0));
    }

    #[test]
    fn fat_percent_complete() {
        let mut p = ChkdskProgress::new(ChkdskMode::Fix);
        p.on_progress("45 percent complete.", at(0.0));
        assert_eq!(p.percent, Some(45));
        assert!(is_percent_complete("100 percent complete."));
        assert!(!is_percent_complete("percent complete"));
        assert_eq!(percent_complete("約45 percent complete."), Some(45));
        assert_eq!(counts_total("Progress: 5 of 188874 done; Stage:  3%"), Some(188874));
        assert_eq!(stage_percent("Stage:  3 %"), Some(3));
    }
}
