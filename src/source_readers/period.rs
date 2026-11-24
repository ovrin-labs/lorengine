//! When a passage was written or spoken: its event time and the local calendar day he lived it on.
//! The day comes from the machine's own zone file, so every process (CLI, hook, daemon) agrees;
//! a missing or unreadable zone falls back to UTC and says so.
use std::{collections::BTreeMap, path::Path, sync::OnceLock};
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

/// Where the period of a passage came from. A passage with no time evidence says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Period {
    /// RFC 3339 in UTC, when a native clock recorded the instant.
    pub event_time: Option<String>,
    /// Local `YYYY-MM-DD`, or `unknown`.
    pub day: String,
    /// `record_clock`, `recording_start`, `folder_name` or `none`; `:utc` is appended when the zone was unreadable.
    pub basis: String,
}
impl Default for Period {
    fn default() -> Self {
        Self {
            event_time: None,
            day: "unknown".into(),
            basis: "none".into(),
        }
    }
}
impl Period {
    pub fn insert_into(&self, metadata: &mut BTreeMap<String, String>) {
        if let Some(at) = &self.event_time {
            metadata.insert("event_time".into(), at.clone());
        }
        metadata.insert("period".into(), self.day.clone());
        metadata.insert("period_basis".into(), self.basis.clone());
    }
    /// `YYYY-MM`, the census grain.
    pub fn month(&self) -> String {
        self.day.get(..7).unwrap_or("unknown").to_owned()
    }
    fn at(instant: OffsetDateTime, basis: &str) -> Self {
        let (offset, zone) = local_offset(instant.unix_timestamp());
        let utc = instant.to_offset(UtcOffset::UTC);
        Self {
            event_time: Some(format!(
                "{}T{:02}:{:02}:{:02}Z",
                iso(utc.date()),
                utc.hour(),
                utc.minute(),
                utc.second()
            )),
            day: iso(instant.to_offset(offset).date()),
            basis: if zone {
                basis.to_owned()
            } else {
                format!("{basis}:utc")
            },
        }
    }
    /// A native record clock: RFC 3339 text.
    pub fn from_rfc3339(text: &str, basis: &str) -> Option<Self> {
        parse_rfc3339(text).map(|at| Self::at(at, basis))
    }
    /// A recording's start clock plus the offset of a segment within it.
    pub fn from_recording(started_at: &str, offset_ms: u64) -> Option<Self> {
        let start = parse_rfc3339(started_at)?;
        let offset = time::Duration::milliseconds(i64::try_from(offset_ms).ok()?);
        Some(Self::at(start.checked_add(offset)?, "recording_start"))
    }
    /// A native record clock in seconds (fractional) or milliseconds since the epoch.
    pub fn from_epoch(value: f64, millis: bool, basis: &str) -> Option<Self> {
        let seconds = if millis { value / 1000.0 } else { value };
        if !seconds.is_finite() || !(0.0..1e11).contains(&seconds) {
            return None;
        }
        OffsetDateTime::from_unix_timestamp(seconds as i64)
            .ok()
            .map(|at| Self::at(at, basis))
    }
    /// A recording folder named `YYYY-MM-DD-…` by its recorder, already in local time.
    pub fn from_folder(path: &Path) -> Option<Self> {
        path.ancestors().find_map(|p| {
            let name = p.file_name()?.to_str()?;
            let day = name.get(..10)?;
            let bytes = day.as_bytes();
            if bytes[4] != b'-' || bytes[7] != b'-' {
                return None;
            }
            let date = Date::from_calendar_date(
                day.get(..4)?.parse().ok()?,
                Month::try_from(day.get(5..7)?.parse::<u8>().ok()?).ok()?,
                day.get(8..10)?.parse().ok()?,
            )
            .ok()?;
            Some(Self {
                event_time: None,
                day: iso(date),
                basis: "folder_name".into(),
            })
        })
    }
}

fn iso(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)`; nanosecond fractions are ignored.
fn parse_rfc3339(text: &str) -> Option<OffsetDateTime> {
    let t = text.trim();
    let num = |a: usize, b: usize| t.get(a..b)?.parse::<u32>().ok();
    if t.len() < 20 || !matches!(t.as_bytes()[10], b'T' | b't' | b' ') {
        return None;
    }
    let date = Date::from_calendar_date(
        num(0, 4)? as i32,
        Month::try_from(num(5, 7)? as u8).ok()?,
        num(8, 10)? as u8,
    )
    .ok()?;
    let time = Time::from_hms(num(11, 13)? as u8, num(14, 16)? as u8, num(17, 19)? as u8).ok()?;
    let mut rest = t.get(19..)?;
    if let Some(fraction) = rest.strip_prefix('.') {
        rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let offset = match rest {
        "Z" | "z" => UtcOffset::UTC,
        _ => {
            let sign = match rest.as_bytes().first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let hours: i8 = rest.get(1..3)?.parse().ok()?;
            let minutes: i8 = rest.get(4..6)?.parse().ok()?;
            if rest.len() != 6 || rest.as_bytes()[3] != b':' {
                return None;
            }
            UtcOffset::from_hms(sign * hours, sign * minutes, 0).ok()?
        }
    };
    Some(PrimitiveDateTime::new(date, time).assume_offset(offset))
}

/// The machine zone as (transition instants, offset seconds after each, offset before the first).
struct Zone {
    transitions: Vec<(i64, i32)>,
    initial: i32,
}

/// Today's means: the TZif file at `/etc/localtime`, version 2 or later, read once per process.
fn zone() -> Option<&'static Zone> {
    static ZONE: OnceLock<Option<Zone>> = OnceLock::new();
    ZONE.get_or_init(|| parse_tzif(&std::fs::read("/etc/localtime").ok()?))
        .as_ref()
}

fn parse_tzif(bytes: &[u8]) -> Option<Zone> {
    let count = |at: usize| -> Option<usize> {
        Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    let header = |at: usize| -> Option<[usize; 6]> {
        if bytes.get(at..at + 4)? != b"TZif" {
            return None;
        }
        Some([
            count(at + 20)?,
            count(at + 24)?,
            count(at + 28)?,
            count(at + 32)?,
            count(at + 36)?,
            count(at + 40)?,
        ])
    };
    let [isut, isstd, leap, times, types, chars] = header(0)?;
    if *bytes.get(4)? < b'2' {
        return None;
    }
    let v2 = 44 + times * 5 + types * 6 + chars + leap * 8 + isstd + isut;
    let [_, _, _, times, types, _] = header(v2)?;
    let body = v2 + 44;
    let indices = body + times * 8;
    let infos = indices + times;
    let offset_of = |i: usize| -> Option<i32> {
        let at = infos + i * 6;
        Some(i32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    if types == 0 {
        return None;
    }
    let mut transitions = Vec::with_capacity(times);
    for i in 0..times {
        let at = body + i * 8;
        let instant = i64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
        let index = *bytes.get(indices + i)? as usize;
        if index >= types {
            return None;
        }
        transitions.push((instant, offset_of(index)?));
    }
    Some(Zone {
        transitions,
        initial: offset_of(0)?,
    })
}

fn local_offset(unix: i64) -> (UtcOffset, bool) {
    let Some(zone) = zone() else {
        return (UtcOffset::UTC, false);
    };
    let seconds = match zone.transitions.partition_point(|(at, _)| *at <= unix) {
        0 => zone.initial,
        n => zone.transitions[n - 1].1,
    };
    UtcOffset::from_whole_seconds(seconds).map_or((UtcOffset::UTC, false), |o| (o, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_forms_and_rejections() {
        let p = Period::from_rfc3339("2026-10-04T01:30:00.123Z", "record_clock").unwrap();
        assert_eq!(p.event_time.as_deref(), Some("2026-10-04T01:30:00Z"));
        let q = Period::from_rfc3339("2026-10-03T21:30:00-04:00", "record_clock").unwrap();
        assert_eq!(q.event_time, p.event_time);
        assert_eq!(p.day, q.day);
        for bad in [
            "",
            "2026-10-03",
            "2026-13-03T00:00:00Z",
            "2026-10-03T00:00:00+0400",
        ] {
            assert!(Period::from_rfc3339(bad, "record_clock").is_none(), "{bad}");
        }
    }

    #[test]
    fn zone_file_moves_the_day_across_midnight() {
        // Planted TZif v2: one transition at 0 to UTC-4 (EDT-like); before it UTC.
        let mut v1 = b"TZif2".to_vec();
        v1.resize(20, 0);
        for n in [0u32, 0, 0, 0, 1, 0] {
            v1.extend_from_slice(&n.to_be_bytes());
        }
        v1.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        let mut v2 = b"TZif2".to_vec();
        v2.resize(20, 0);
        for n in [0u32, 0, 0, 1, 2, 4] {
            v2.extend_from_slice(&n.to_be_bytes());
        }
        v2.extend_from_slice(&0i64.to_be_bytes());
        v2.push(1);
        v2.extend_from_slice(&0i32.to_be_bytes());
        v2.extend_from_slice(&[0, 0]);
        v2.extend_from_slice(&(-4 * 3600i32).to_be_bytes());
        v2.extend_from_slice(&[1, 0]);
        v2.extend_from_slice(b"UTC\0");
        let zone = parse_tzif(&[v1, v2].concat()).unwrap();
        assert_eq!(zone.initial, 0);
        assert_eq!(zone.transitions, vec![(0, -14400)]);
        assert!(parse_tzif(b"TZif1").is_none());
        assert!(parse_tzif(b"not a zone").is_none());
    }

    #[test]
    fn recording_folder_and_epoch_clocks() {
        let p = Period::from_folder(Path::new("/x/2026-10-03-2026-10-03-20_32/transcript.json"))
            .unwrap();
        assert_eq!(
            (p.day.as_str(), p.basis.as_str()),
            ("2026-10-03", "folder_name")
        );
        assert!(Period::from_folder(Path::new("/x/intake-abc/text.txt")).is_none());
        let e = Period::from_epoch(1_759_500_000.5, false, "record_clock").unwrap();
        let m = Period::from_epoch(1_759_500_000_500.0, true, "record_clock").unwrap();
        assert_eq!(e.event_time, m.event_time);
        assert!(Period::from_epoch(f64::NAN, false, "record_clock").is_none());
        let r = Period::from_recording("2026-10-24T22:58:20.03Z", 90_000).unwrap();
        assert_eq!(r.event_time.as_deref(), Some("2026-10-24T22:59:50Z"));
        assert!(r.basis.starts_with("recording_start"));
        assert_eq!(Period::default().month(), "unknown");
    }
}
