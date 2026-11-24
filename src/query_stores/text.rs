//! Plain-text helpers shared by the query stores: dates, project names, passages and terms.
//! Every limit here is today's setting, named as a constant so a better technique can replace it.
use std::path::Path;
use time::{Date, Month, OffsetDateTime, UtcOffset};

/// Characters a spoken passage aims for before it is cut at a sentence end (today's setting).
pub const PASSAGE_TARGET: usize = 480;
/// Hard cap of one passage; an unpunctuated run is cut at a word and overlaps the next (today's setting).
pub const PASSAGE_MAX: usize = 640;
/// Characters repeated at the start of the next piece after a hard cut, so a phrase is never lost.
pub const PASSAGE_OVERLAP: usize = 120;
/// Characters of one rule-file block before it is split by lines (today's setting).
pub const BLOCK_MAX: usize = 1200;

/// `YYYY-MM-DD` of a calendar date.
pub fn iso(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// Parses `YYYY-MM-DD`.
pub fn parse_iso(text: &str) -> Option<Date> {
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i32 = text.get(0..4)?.parse().ok()?;
    let month: u8 = text.get(5..7)?.parse().ok()?;
    let day: u8 = text.get(8..10)?.parse().ok()?;
    Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()
}

fn local_offset() -> UtcOffset {
    UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)
}

/// Today in local time.
pub fn today() -> Date {
    OffsetDateTime::now_utc().to_offset(local_offset()).date()
}

/// Local date and `HH:MM` of a file time.
pub fn file_date(time: std::time::SystemTime) -> (Date, String) {
    let at = OffsetDateTime::from(time).to_offset(local_offset());
    (at.date(), format!("{:02}:{:02}", at.hour(), at.minute()))
}

/// Local date and `HH:MM` of a recorded timestamp (`YYYY-MM-DDTHH:MM[:SS[.f]]` with `Z` or an
/// offset; no zone is read as UTC), so every collection dates by his own day.
pub fn local_day(stamp: &str) -> Option<(Date, String)> {
    let date = parse_iso(stamp.get(..10)?)?;
    let number = |range: std::ops::Range<usize>| -> Option<u8> { stamp.get(range)?.parse().ok() };
    let (hour, minute) = (number(11..13)?, number(14..16)?);
    let second = number(17..19).unwrap_or(0);
    let clock = time::Time::from_hms(hour, minute, second).ok()?;
    let zone = stamp
        .get(19..)
        .map(|rest| rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit()))
        .and_then(|zone| {
            let sign = match zone.chars().next()? {
                '+' => 1i8,
                '-' => -1,
                _ => return None,
            };
            let hours: i8 = zone.get(1..3)?.parse().ok()?;
            let minutes: i8 = zone.get(4..6).or(zone.get(3..5))?.parse().ok()?;
            UtcOffset::from_hms(sign * hours, sign * minutes, 0).ok()
        })
        .unwrap_or(UtcOffset::UTC);
    let at = time::PrimitiveDateTime::new(date, clock).assume_offset(zone);
    let local = UtcOffset::local_offset_at(at).unwrap_or_else(|_| local_offset());
    let at = at.to_offset(local);
    Some((at.date(), format!("{:02}:{:02}", at.hour(), at.minute())))
}

/// What stands inside curly double quotes travels as a mark, never as words, since it may be his.
pub fn without_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('\u{201c}') {
        out.push_str(&rest[..open]);
        let after = &rest[open + '\u{201c}'.len_utf8()..];
        match after.find('\u{201d}') {
            Some(close) => {
                out.push_str("\u{201c}[quote withheld]\u{201d}");
                rest = &after[close + '\u{201d}'.len_utf8()..];
            }
            None => {
                out.push_str("\u{201c}[quote withheld]");
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Local date and time now, for store receipts.
pub fn now_stamp() -> String {
    let at = OffsetDateTime::now_utc().to_offset(local_offset());
    format!(
        "{} {:02}:{:02}:{:02}",
        iso(at.date()),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// A month word in English, full or abbreviated.
pub fn month_word(word: &str) -> Option<Month> {
    let w = word.to_ascii_lowercase();
    let w = w.trim_end_matches('.');
    let names = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    names.iter().enumerate().find_map(|(i, name)| {
        let hit = w == *name || (w.len() == 3 && name.starts_with(w)) || (w == "sept" && i == 8);
        hit.then(|| Month::try_from(i as u8 + 1).ok()).flatten()
    })
}

/// The first date written in a text: `2026-10-21`, `21 Oct 2026`, `16 October` (year from `year`).
pub fn first_date(text: &str, year: i32) -> Option<Date> {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | ';' | ':' | '`' | '*'))
        .filter(|w| !w.is_empty())
        .collect();
    for (i, word) in words.iter().enumerate() {
        if let Some(date) = word.get(0..10).and_then(parse_iso) {
            return Some(date);
        }
        let Ok(day) = word.trim_end_matches('.').parse::<u8>() else {
            continue;
        };
        if !(1..=31).contains(&day) {
            continue;
        }
        let Some(month) = words.get(i + 1).and_then(|w| strict_month(w)) else {
            continue;
        };
        let year = words
            .get(i + 2)
            .and_then(|w| w.trim_end_matches(['.', ',']).parse::<i32>().ok())
            .filter(|y| (2000..2100).contains(y))
            .unwrap_or(year);
        if let Ok(date) = Date::from_calendar_date(year, month, day) {
            return Some(date);
        }
    }
    None
}

/// Month word used after a day number; `may` and `march` only as whole words.
fn strict_month(word: &str) -> Option<Month> {
    let w = word.trim_end_matches(['.', ',']).to_ascii_lowercase();
    if w.len() < 3 {
        return None;
    }
    month_word(&w)
}

/// A clock time `HH:MM` (or `HH:Mx`) written in a text.
pub fn first_clock(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len().saturating_sub(4) {
        let window = &bytes[i..i + 5];
        let digits = |b: u8| b.is_ascii_digit();
        if digits(window[0])
            && digits(window[1])
            && window[2] == b':'
            && digits(window[3])
            && (digits(window[4]) || window[4] == b'x')
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
        {
            return text.get(i..i + 5).map(str::to_owned);
        }
    }
    None
}

/// Project names: canonical names from the names list, matched as whole words.
#[derive(Debug, Clone, Default)]
pub struct Names {
    needles: Vec<(String, String)>,
}

/// Lowercase letters and digits only: the key every project filter compares.
pub fn project_key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Names {
    /// Reads `names.json` (a list of entries with `canonical`); a missing list names nothing.
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Self::default();
        };
        let names = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("canonical").and_then(serde_json::Value::as_str))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        Self::from_names(&names)
    }
    pub fn from_names(names: &[String]) -> Self {
        let mut needles: Vec<(String, String)> = names
            .iter()
            .filter(|n| !n.trim().is_empty())
            .map(|n| (n.to_lowercase(), project_key(n)))
            .collect();
        needles.sort_by_key(|(needle, _)| std::cmp::Reverse(needle.len()));
        Self { needles }
    }
    /// Keys of the names a text mentions, each once, in list order.
    pub fn detect(&self, text: &str) -> Vec<String> {
        let lower = text.to_lowercase();
        let squashed = lower.replace('-', "");
        let mut out: Vec<String> = Vec::new();
        for (needle, key) in &self.needles {
            if out.contains(key) {
                continue;
            }
            if whole_word(&lower, needle) || whole_word(&squashed, &needle.replace('-', "")) {
                out.push(key.clone());
            }
        }
        out
    }
    /// The key of a word if it is a known name.
    pub fn key_of(&self, word: &str) -> Option<String> {
        let key = project_key(word);
        self.needles
            .iter()
            .find(|(_, k)| *k == key && !key.is_empty())
            .map(|(_, k)| k.clone())
    }
}

fn whole_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    haystack.match_indices(needle).any(|(at, _)| {
        boundary(haystack[..at].chars().next_back())
            && boundary(haystack[at + needle.len()..].chars().next())
    })
}

/// One spoken passage of a segment: its character offset in the segment and its text.
pub fn spoken_passages(segment: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut start = 0usize; // byte offset of the current passage
    let mut end = 0usize;
    let sentences = sentence_ends(segment);
    let push = |from: usize, to: usize, out: &mut Vec<(usize, String)>| {
        let text = segment[from..to].trim();
        if !text.is_empty() {
            let lead = segment[from..to].len() - segment[from..to].trim_start().len();
            out.push((segment[..from + lead].chars().count(), text.to_owned()));
        }
    };
    for stop in sentences {
        if stop - start > PASSAGE_TARGET && end > start {
            push(start, end, &mut out);
            start = end;
        }
        while stop - start > PASSAGE_MAX {
            let cut = word_cut(segment, start, start + PASSAGE_TARGET);
            push(start, cut, &mut out);
            let next = word_cut(
                segment,
                start,
                cut.saturating_sub(PASSAGE_OVERLAP).max(start + 1),
            );
            start = if next > start { next } else { cut };
        }
        end = stop;
    }
    if end > start {
        push(start, end, &mut out);
    }
    out
}

/// Byte offsets just after each sentence end, and the text's end.
fn sentence_ends(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if matches!(c, '.' | '?' | '!') && chars.peek().is_some_and(|(_, n)| n.is_whitespace()) {
            out.push(at + c.len_utf8());
        }
    }
    if out.last() != Some(&text.len()) {
        out.push(text.len());
    }
    out
}

/// The last word boundary at or before `limit` (bytes), never before `floor`.
fn word_cut(text: &str, floor: usize, limit: usize) -> usize {
    let mut limit = limit.min(text.len());
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    text[floor..limit]
        .rfind(char::is_whitespace)
        .map(|at| floor + at + 1)
        .filter(|at| *at > floor)
        .unwrap_or(limit)
}

/// One block of a rule file: its first line (1-based), the heading it sits under, and its text.
#[derive(Debug, Clone)]
pub struct Block {
    pub line: usize,
    pub heading: String,
    pub text: String,
}

/// Splits markdown into paragraphs and list items; code fences stay whole; front matter is one block.
pub fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut heading = String::new();
    let mut current: Option<Block> = None;
    let mut fence = false;
    let flush = |current: &mut Option<Block>, out: &mut Vec<Block>| {
        if let Some(block) = current.take() {
            if !block.text.trim().is_empty() {
                split_long(block, out);
            }
        }
    };
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if !fence {
                flush(&mut current, &mut out);
                current = Some(Block {
                    line: number,
                    heading: heading.clone(),
                    text: String::new(),
                });
            }
            fence = !fence;
            if let Some(block) = current.as_mut() {
                block.text.push_str(line);
                block.text.push('\n');
            }
            if !fence {
                flush(&mut current, &mut out);
            }
            continue;
        }
        if fence {
            if let Some(block) = current.as_mut() {
                block.text.push_str(line);
                block.text.push('\n');
            }
            continue;
        }
        if trimmed.starts_with('#') {
            flush(&mut current, &mut out);
            heading = trimmed.trim_start_matches('#').trim().to_owned();
            out.push(Block {
                line: number,
                heading: heading.clone(),
                text: trimmed.to_owned(),
            });
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut current, &mut out);
            continue;
        }
        let item = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed.starts_with("| ")
            || trimmed.split_once(". ").is_some_and(|(n, _)| {
                !n.is_empty() && n.len() < 4 && n.chars().all(|c| c.is_ascii_digit())
            });
        if item && line.len() - trimmed.len() < 2 {
            flush(&mut current, &mut out);
        }
        let block = current.get_or_insert_with(|| Block {
            line: number,
            heading: heading.clone(),
            text: String::new(),
        });
        block.text.push_str(line.trim_end());
        block.text.push('\n');
    }
    flush(&mut current, &mut out);
    out
}

fn split_long(block: Block, out: &mut Vec<Block>) {
    if block.text.len() <= BLOCK_MAX {
        out.push(Block {
            text: block.text.trim_end().to_owned(),
            ..block
        });
        return;
    }
    let mut piece = Block {
        line: block.line,
        heading: block.heading.clone(),
        text: String::new(),
    };
    for (offset, line) in block.text.lines().enumerate() {
        if !piece.text.is_empty() && piece.text.len() + line.len() > BLOCK_MAX {
            let next = block.line + offset;
            out.push(std::mem::replace(
                &mut piece,
                Block {
                    line: next,
                    heading: block.heading.clone(),
                    text: String::new(),
                },
            ));
        }
        piece.text.push_str(line);
        piece.text.push('\n');
    }
    if !piece.text.trim().is_empty() {
        piece.text = piece.text.trim_end().to_owned();
        out.push(piece);
    }
}

/// A short single-line view of a text, cut at a word.
pub fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max).collect();
    if let Some(at) = cut.rfind(' ') {
        cut.truncate(at);
    }
    cut.push('…');
    cut
}

/// The words of a question or passage: lowercase letters and digits.
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Function words never used as search terms or subjects.
pub const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "above",
    "after",
    "again",
    "all",
    "also",
    "am",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "done",
    "for",
    "from",
    "get",
    "got",
    "had",
    "has",
    "have",
    "he",
    "her",
    "here",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "kind",
    "know",
    "like",
    "me",
    "mean",
    "more",
    "most",
    "much",
    "my",
    "no",
    "not",
    "now",
    "of",
    "off",
    "oh",
    "ok",
    "okay",
    "on",
    "or",
    "other",
    "our",
    "out",
    "over",
    "really",
    "right",
    "so",
    "some",
    "than",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "things",
    "think",
    "this",
    "those",
    "through",
    "to",
    "too",
    "uh",
    "um",
    "up",
    "us",
    "very",
    "was",
    "way",
    "we",
    "well",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "why",
    "will",
    "with",
    "would",
    "yeah",
    "you",
    "your",
    "s",
    "t",
    "d",
    "ll",
    "re",
    "ve",
    "m",
    "said",
    "say",
    "says",
    "saying",
    "told",
    "tell",
    "what's",
    "actually",
    "basically",
    "going",
    "gonna",
    "want",
    "wanna",
    "something",
    "anything",
    "everything",
    "even",
    "still",
    "only",
    "should",
];

pub fn is_stopword(word: &str) -> bool {
    STOPWORDS.contains(&word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_in_text() {
        assert_eq!(
            first_date("On 21 Oct 2026 he said", 2025)
                .map(iso)
                .as_deref(),
            Some("2026-10-21")
        );
        assert_eq!(
            first_date("since 16 October", 2026).map(iso).as_deref(),
            Some("2026-10-16")
        );
        assert_eq!(
            first_date("x 2026-10-03 y", 2026).map(iso).as_deref(),
            Some("2026-10-03")
        );
        assert_eq!(first_date("may 3 things", 2026), None);
        assert_eq!(first_clock("about 21:50 EDT").as_deref(), Some("21:50"));
        assert_eq!(first_clock("17:0x").as_deref(), Some("17:0x"));
    }

    #[test]
    fn names_are_whole_words() {
        let names = Names::from_names(&["QROC".into(), "Zavent Sheets".into(), "Zeno".into()]);
        assert_eq!(
            names.detect("the Q-ROC pipeline and Zavent Sheets"),
            vec!["zaventsheets", "qroc"]
        );
        assert!(names.detect("Zenobia").is_empty());
        assert_eq!(names.key_of("qroc").as_deref(), Some("qroc"));
    }

    #[test]
    fn unpunctuated_speech_is_cut_with_overlap() {
        let text = "word ".repeat(400);
        let parts = spoken_passages(&text);
        assert!(parts.len() > 2);
        assert!(parts.iter().all(|(_, p)| p.len() <= PASSAGE_MAX));
        assert!(parts[1].0 < parts[0].0 + parts[0].1.chars().count());
    }

    #[test]
    fn markdown_blocks_keep_lines() {
        let text = "# Title\n\nPara one\ncontinues.\n\n- item a\n  more a\n- item b\n";
        let b = blocks(text);
        assert_eq!(
            b.iter().map(|b| b.line).collect::<Vec<_>>(),
            vec![1, 3, 6, 8]
        );
        assert_eq!(b[2].heading, "Title");
    }
}
