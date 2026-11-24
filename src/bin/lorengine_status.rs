//! Observational status line: metadata only, no daemon or activation path.
//!
//! One line: model · session name · start time · context gauge · Lorengine's mark. Every field
//! but the model and the mark is left out when the harness has not supplied it yet.
use lorengine::{light_store::LightStore, Error, Result};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use time::{OffsetDateTime, UtcOffset};

const LIMIT: u64 = 65_536;
/// The start time is the first timestamp in the session record; only its head is read.
const TRANSCRIPT_HEAD_BYTES: u64 = 262_144;
const TRANSCRIPT_HEAD_LINES: usize = 200;
const GAUGE_CELLS: usize = 10;

fn label(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect()
}

fn observe(store: &Path, lock: &Path, deadline: Instant) -> Result<String> {
    if lock.try_exists().map_err(|source| Error::Io {
        path: lock.to_owned(),
        source,
    })? {
        return Ok("\x1b[33m◇ Lorengine off\x1b[0m".into());
    }
    match std::fs::symlink_metadata(store) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok("\x1b[33m◇ Lorengine no index\x1b[0m".into());
        }
        Err(source) => {
            return Err(Error::Io {
                path: store.to_owned(),
                source,
            })
        }
        Ok(_) => {}
    }
    let database = LightStore::open_read_only(store, deadline)?;
    let Some(manifest) = database.manifest()? else {
        return Ok("\x1b[31m◇ Lorengine down\x1b[0m".into());
    };
    if manifest.format_version != 1
        || manifest.generation_id.is_empty()
        || manifest.created_at_unix_ms <= 0
        || manifest.chunk_count == 0
        || manifest.embedding_count != manifest.chunk_count
    {
        return Ok("\x1b[31m◇ Lorengine down\x1b[0m".into());
    }
    Ok(String::new())
}

/// The mark says what the hook did for this session's last prompt, read from its own record;
/// a healthy-looking index alone is never shown as working.
fn hook_mark(record: Option<&Value>, now_ms: u64) -> String {
    let Some(record) = record else {
        return "\x1b[33m◇ Lorengine no prompt yet\x1b[0m".into();
    };
    let state = record.get("state").and_then(Value::as_str).unwrap_or("");
    let Some(at) = record
        .get("at_ms")
        .and_then(Value::as_u64)
        .filter(|at| *at > 0 && *at <= now_ms.saturating_add(1_000))
    else {
        return "\x1b[31m✕ Lorengine unreadable record\x1b[0m".into();
    };
    let count = record.get("count").and_then(Value::as_u64).unwrap_or(0);
    let reason = record
        .get("reason")
        .and_then(Value::as_str)
        .map(|reason| {
            reason
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
        })
        .filter(|reason| !reason.trim().is_empty())
        .unwrap_or_else(|| {
            record
                .get("sides")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|side| side.get("state").and_then(Value::as_str) == Some("failed"))
                .filter_map(|side| {
                    let name = side.get("side")?.as_str()?;
                    if !matches!(name, "working" | "agent" | "private") {
                        return None;
                    }
                    let reason: String = side
                        .get("reason")?
                        .as_str()?
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect();
                    (!reason.trim().is_empty()).then(|| format!("{name} {reason}"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        });
    let partial_reason = record
        .get("sides")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|side| side.get("state").and_then(Value::as_str) == Some("failed"))
        .filter_map(|side| {
            let name = side.get("side")?.as_str()?;
            if !matches!(name, "working" | "agent" | "private") {
                return None;
            }
            let detail: String = side
                .get("reason")?
                .as_str()?
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            (!detail.trim().is_empty()).then(|| format!("{name} side failed: {detail}"))
        })
        .collect::<Vec<_>>()
        .join(" · ");
    match state {
        "failed" if count > 0 && !reason.trim().is_empty() => {
            let detail = if partial_reason.is_empty() {
                reason.as_str()
            } else {
                partial_reason.as_str()
            };
            format!("\x1b[31m✕ Lorengine partial: {count} attached · {detail}\x1b[0m")
        }
        "not asked" => "◇ Lorengine not asked for this prompt".into(),
        "attached" if count > 0 => format!("\x1b[32m◆ Lorengine {count} attached\x1b[0m"),
        "nothing matched" => "◇ Lorengine nothing matched".into(),
        "no words" => "◇ Lorengine no words to search".into(),
        "failed" if !reason.trim().is_empty() => {
            format!("\x1b[31m✕ Lorengine not answering: {reason}\x1b[0m")
        }
        // The harness gives the hook 30 s; still answering past that means it was cut off.
        "answering" if now_ms.saturating_sub(at) > 32_000 => {
            "\x1b[31m✕ Lorengine cut off\x1b[0m".into()
        }
        "answering" => "\x1b[33m◆ Lorengine answering\x1b[0m".into(),
        _ => "\x1b[31m✕ Lorengine unreadable record\x1b[0m".into(),
    }
}

/// Missing means no prompt; every other read or format failure stays visible.
fn session_record(session: &str, adapter: Option<&str>) -> Result<Option<Value>> {
    let folder = std::env::var_os("LORENGINE_HOOK_STATE")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("lorengine/hooks"))
        })
        .ok_or_else(|| Error::InvalidInput("hook runtime unavailable".into()))?;
    // Match the writer's filename without treating an empty/unknown identity as this session.
    let name: String = session
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(80)
        .collect();
    if name.is_empty() {
        return Err(Error::InvalidInput("session identity unavailable".into()));
    }
    let path = folder.join(format!("{name}.json"));
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.len() > LIMIT => {
            return Err(Error::InvalidInput("invalid hook record file".into()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(Error::Io { path, source }),
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(Error::Io { path, source }),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| Error::Io { path, source })?;
    if bytes.len() > LIMIT as usize {
        return Err(Error::InvalidInput("oversized hook record".into()));
    }
    let record: Value = serde_json::from_slice(&bytes)?;
    if adapter.is_some_and(|a| record.get("adapter").and_then(Value::as_str) != Some(a)) {
        return Err(Error::InvalidInput("hook adapter mismatch".into()));
    }
    Ok(Some(record))
}

/// Seconds since the epoch of an RFC 3339 UTC timestamp as harness records write it
/// (`2026-10-19T18:56:49.928Z`); anything else is not a start time.
fn parse_utc(stamp: &str) -> Option<i64> {
    let b = stamp.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    if !stamp.ends_with('Z') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| stamp.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

fn session_start(transcript: &Path) -> Option<OffsetDateTime> {
    let file = std::fs::File::open(transcript).ok()?;
    let reader = BufReader::new(file.take(TRANSCRIPT_HEAD_BYTES));
    reader
        .lines()
        .take(TRANSCRIPT_HEAD_LINES)
        .map_while(std::result::Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .find_map(|v| v.get("timestamp")?.as_str().and_then(parse_utc))
        .and_then(|secs| OffsetDateTime::from_unix_timestamp(secs).ok())
}

fn started(start: OffsetDateTime, now: OffsetDateTime) -> String {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let (start, now) = (start.to_offset(offset), now.to_offset(offset));
    let clock = format!("{:02}:{:02}", start.hour(), start.minute());
    if start.date() == now.date() {
        format!("started {clock}")
    } else {
        let month = start.month().to_string();
        format!(
            "started {} {} {clock}",
            start.day(),
            month.get(..3).unwrap_or(&month)
        )
    }
}

fn gauge(used: f64) -> String {
    let used = used.clamp(0.0, 100.0);
    let filled = ((used / 100.0) * GAUGE_CELLS as f64).round() as usize;
    let colour = if used >= 85.0 {
        31
    } else if used >= 60.0 {
        33
    } else {
        32
    };
    format!(
        "context \x1b[{colour}m{}\x1b[0m{} {}%",
        "▓".repeat(filled),
        "░".repeat(GAUGE_CELLS - filled),
        used.round() as u64
    )
}

fn text<'a>(input: Option<&'a Value>, pointer: &str) -> Option<&'a str> {
    input?
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !label(s).trim().is_empty())
}

/// Fit the variable session title to the terminal without dropping any supplied field.
/// The hook outcome (including a failure's side and reason) is never shortened.
fn fit_title(parts: &mut [String], title_index: Option<usize>, width: usize) {
    let Some(index) = title_index else { return };
    let visible = |s: &str| {
        let mut escape = false;
        let plain: String = s
            .chars()
            .filter(|c| {
                if *c == '\x1b' {
                    escape = true;
                    return false;
                }
                if escape {
                    if *c == 'm' {
                        escape = false;
                    }
                    return false;
                }
                true
            })
            .collect();
        ratatui::text::Line::from(plain).width()
    };
    let total = parts.iter().map(|s| visible(s)).sum::<usize>() + parts.len().saturating_sub(1) * 3;
    let title_width = visible(&parts[index]);
    let keep = title_width
        .saturating_sub(total.saturating_sub(width))
        .max(1);
    if keep < title_width {
        let mut title = String::new();
        for c in parts[index].chars() {
            let mut next = title.clone();
            next.push(c);
            if visible(&next) >= keep {
                break;
            }
            title = next;
        }
        title.push('…');
        parts[index] = title;
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{} {}", env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(10);
    let mut bytes = Vec::new();
    let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes);
    let input = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|_| read.is_ok() && bytes.len() <= LIMIT as usize);
    let input = input.as_ref();
    let model = text(input, "/model/display_name")
        .or_else(|| text(input, "/model/id"))
        .map(label)
        .unwrap_or_else(|| "Unknown".into());
    let mut parts = vec![model];
    let title_index = text(input, "/session_name").map(|_| parts.len());
    if let Some(name) = text(input, "/session_name") {
        parts.push(label(name));
    }
    if let Some(start) = text(input, "/transcript_path").and_then(|p| session_start(Path::new(p))) {
        parts.push(started(start, OffsetDateTime::now_utc()));
    }
    if let Some(used) = input
        .and_then(|v| v.pointer("/context_window/used_percentage"))
        .and_then(Value::as_f64)
    {
        parts.push(gauge(used));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let store = std::env::var_os("LORENGINE_WORKING_STORE")
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".lorengine/index/light.sqlite")));
    let lock = std::env::var_os("LORENGINE_OFF_LOCK")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/lorengine-off.lock"));
    let index = input.and(store).map(|s| {
        observe(&s, &lock, deadline)
            .unwrap_or_else(|_| "\x1b[31m✕ Lorengine index unreadable\x1b[0m".into())
    });
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    let record =
        text(input, "/session_id").map(|session| session_record(session, text(input, "/adapter")));
    let mark = match record {
        Some(Ok(record)) => hook_mark(record.as_ref(), now_ms),
        Some(Err(_)) => "\x1b[31m✕ Lorengine unreadable record\x1b[0m".into(),
        None => hook_mark(None, now_ms),
    };
    let status = match index {
        _ if mark == "◇ Lorengine not asked for this prompt" => mark,
        None => "\x1b[33m◇ Lorengine ?\x1b[0m".into(),
        // A failed outcome keeps its side's reason even if the index is also unreadable.
        Some(_) if mark.contains("\x1b[31m") => mark,
        Some(problem) if !problem.is_empty() => problem,
        Some(_) => mark,
    };
    parts.push(status);
    let width = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(160);
    fit_title(&mut parts, title_index, width);
    // Broken pipes and all observation/input failures must leave the prompt usable.
    let _ = writeln!(std::io::stdout().lock(), "{}", parts.join(" · "));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_harness_timestamps() {
        assert_eq!(parse_utc("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_utc("2026-10-19T18:56:49.928Z"), Some(1_792_436_209));
        assert_eq!(parse_utc("2026-10-19T18:56:49+02:00"), None);
        assert_eq!(parse_utc("not a time"), None);
    }

    #[test]
    fn the_mark_tells_what_the_hook_did() {
        let now = 1_000_000;
        assert!(hook_mark(None, now).contains("no prompt yet"));
        let r = |v: serde_json::Value| hook_mark(Some(&v), now);
        assert!(
            r(serde_json::json!({"state":"attached","count":4,"at_ms":now}))
                .contains("\x1b[32m◆ Lorengine 4 attached")
        );
        assert!(
            r(serde_json::json!({"state":"nothing matched","at_ms":now}))
                .contains("nothing matched")
        );
        let failed =
            r(serde_json::json!({"state":"failed","reason":"store unreadable","at_ms":now}));
        assert!(
            failed.contains("\x1b[31m✕")
                && failed.contains("store unreadable")
                && !failed.contains("\x1b[32m")
        );
        assert!(
            r(serde_json::json!({"state":"answering","at_ms":now - 1_000})).contains("answering")
        );
        assert!(
            r(serde_json::json!({"state":"answering","at_ms":now - 40_000})).contains("cut off")
        );
        assert!(r(serde_json::json!({"state":"garbled"})).contains("unreadable"));
    }

    #[test]
    fn gauge_fills_by_tenths_and_colours_by_load() {
        assert!(gauge(38.0).contains("\x1b[32m▓▓▓▓\x1b[0m░░░░░░ 38%"));
        assert!(gauge(70.0).starts_with("context \x1b[33m"));
        assert!(gauge(92.0).starts_with("context \x1b[31m"));
        assert!(gauge(140.0).ends_with("100%"));
    }
}
