//! Value formatting: every engine value reaches the screen through these functions.
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

/// Thin space used for digit grouping.
pub const THIN: char = '\u{2009}';

/// Source text and filenames are untrusted terminal content; control characters become spaces.
pub fn safe(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

/// Path relative to the project root when inside it; the path itself otherwise.
pub fn rel_path(path: &Path, root: &Path) -> String {
    safe(&match path.strip_prefix(root) {
        Ok(rest) if rest.as_os_str().is_empty() => ".".to_string(),
        Ok(rest) => rest.display().to_string(),
        Err(_) => path.display().to_string(),
    })
}

/// Absolute path with `$HOME` shown as `~`.
pub fn home_path(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => safe(&format!("~/{}", rest.display())),
        None => safe(&path.display().to_string()),
    }
}

/// Same as `rel_path` for a path held as text; relative text is returned unchanged.
pub fn rel_str(path: &str, root: &Path) -> String {
    rel_path(Path::new(path), root)
}

/// Middle-truncate to `width` cells with `…`, keeping the file name end when possible.
pub fn truncate_middle(text: &str, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    if width == 1 {
        return "…".into();
    }
    let tail = (width - 1) / 2 + (width - 1) % 2;
    let head = width - 1 - tail;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// Truncate at the end with `…`.
pub fn truncate_end(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width - 1).collect();
    out.push('…');
    out
}

/// `1 412` with thin-space grouping.
pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(THIN);
        }
        out.push(c);
    }
    out
}

/// `0 B`, `41.2 KiB`, `1.3 MiB`, `2.0 GiB`.
pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    if value < 1024 {
        return format!("{value} B");
    }
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// `h:mm:ss`.
pub fn duration(seconds: u64) -> String {
    format!(
        "{}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// `m:ss` for the admission spinner.
pub fn minutes(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// First eight characters of an identifier.
pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// Five-cell bar, filled = round(score × 5), score clamped to 0..=1.
pub fn bar(score: f32) -> String {
    let filled = (score.clamp(0.0, 1.0) * 5.0).round() as usize;
    format!("{}{}", "▰".repeat(filled), "▱".repeat(5 - filled))
}

/// Two-decimal score.
pub fn score(value: f32) -> String {
    format!("{value:.2}")
}

/// `:12-48`, or `:12` for a single line.
pub fn lines(start: u32, end: u32) -> String {
    if start == end {
        format!(":{start}")
    } else {
        format!(":{start}-{end}")
    }
}

/// `YYYY-MM-DD HH:MM` in UTC from epoch milliseconds (civil-from-days).
pub fn utc_stamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        rem / 60 % 60
    )
}

thread_local! {
    static LOCAL: RefCell<HashMap<i64, String>> = RefCell::new(HashMap::new());
}

/// Local `YYYY-MM-DD HH:MM`, `—` when the value is 0. The local zone comes from `date`,
/// asked once per distinct value; UTC is used if `date` is unavailable.
pub fn local_stamp(ms: i64) -> String {
    if ms <= 0 {
        return "—".into();
    }
    LOCAL.with(|cache| {
        cache
            .borrow_mut()
            .entry(ms)
            .or_insert_with(|| {
                Command::new("date")
                    .args([
                        "-d",
                        &format!("@{}", ms.div_euclid(1000)),
                        "+%Y-%m-%d %H:%M",
                    ])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .filter(|s| s.len() == 16)
                    .unwrap_or_else(|| utc_stamp(ms))
            })
            .clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_replaces_controls_but_keeps_newlines() {
        assert_eq!(safe("a\x1b[31mb\tc\nd"), "a [31mb c\nd");
    }

    #[test]
    fn paths_are_relative_and_middle_truncated() {
        let root = Path::new("/home/x/proj");
        assert_eq!(
            rel_path(Path::new("/home/x/proj/src/a.rs"), root),
            "src/a.rs"
        );
        assert_eq!(
            rel_path(Path::new("/elsewhere/a.rs"), root),
            "/elsewhere/a.rs"
        );
        let cut = truncate_middle("src/very/long/directory/name/transport.rs", 20);
        assert_eq!(cut.chars().count(), 20);
        assert!(cut.contains('…') && cut.ends_with("transport.rs".get(4..).unwrap()));
        assert_eq!(truncate_middle("short.rs", 20), "short.rs");
    }

    #[test]
    fn counts_bytes_and_durations() {
        assert_eq!(count(1412), "1\u{2009}412");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_000_000), "1\u{2009}000\u{2009}000");
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(42_189), "41.2 KiB");
        assert_eq!(bytes(1_363_149), "1.3 MiB");
        assert_eq!(duration(724), "0:12:04");
        assert_eq!(duration(3_661), "1:01:01");
        assert_eq!(minutes(75), "1:15");
    }

    #[test]
    fn ids_bars_scores_and_lines() {
        assert_eq!(short_id("9f3c21ab7e0d4c5a"), "9f3c21ab");
        assert_eq!(short_id("abc"), "abc");
        assert_eq!(bar(0.0), "▱▱▱▱▱");
        assert_eq!(bar(0.78), "▰▰▰▰▱");
        assert_eq!(bar(1.0), "▰▰▰▰▰");
        assert_eq!(bar(7.0).chars().count(), 5);
        assert_eq!(score(0.9), "0.90");
        assert_eq!(lines(46, 52), ":46-52");
        assert_eq!(lines(8, 8), ":8");
    }

    #[test]
    fn timestamps() {
        assert_eq!(utc_stamp(1_790_890_421_000), "2026-10-01 21:33");
        assert_eq!(local_stamp(0), "—");
        assert_eq!(local_stamp(1_790_890_421_000).len(), 16);
    }
}
