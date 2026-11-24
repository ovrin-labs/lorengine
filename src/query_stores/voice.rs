//! The voice store: every filed note's newest corrected transcript, cut into cited passages, and
//! every ledger entry with its category and stance.
use super::{
    stamp,
    text::{self, Names},
    Passage, Scanner, Sources, Unit,
};
use crate::{error::IoContext, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) struct VoiceScanner {
    root: PathBuf,
    names: Names,
}

impl VoiceScanner {
    pub fn new(sources: &Sources, names: Names) -> Self {
        Self {
            root: sources.voice.clone(),
            names,
        }
    }
}

/// The newest corrected transcript of a filed note: the `current` generation, else the newest
/// generation, else the note's own copy.
pub fn newest_transcript(note: &Path) -> Option<PathBuf> {
    let current = note.join("current/corrected_transcript.md");
    if current.is_file() {
        return current.canonicalize().ok().or(Some(current));
    }
    let newest = std::fs::read_dir(note.join("generations"))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("corrected_transcript.md"))
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max_by_key(|(time, _)| *time)
        .map(|(_, p)| p);
    newest.or_else(|| {
        let own = note.join("corrected_transcript.md");
        own.is_file().then_some(own)
    })
}

/// Date and clock time from a note label such as `2026-10-21-2026-10-21-18_56`.
pub fn label_moment(label: &str) -> (Option<String>, Option<String>) {
    let label = label.strip_prefix("voxtype:").unwrap_or(label);
    let label = label.split(':').next().unwrap_or(label);
    let bytes = label.as_bytes();
    // The recording's own stamp comes last: <day>-<day>-HH_MM.
    if bytes.len() >= 27 && bytes[24] == b'_' {
        if let (Some(day), Some(clock)) = (label.get(11..21), label.get(22..27)) {
            if text::parse_iso(day).is_some() {
                return (Some(day.to_owned()), Some(clock.replace('_', ":")));
            }
        }
    }
    let date = (0..label.len().saturating_sub(9))
        .find_map(|i| label.get(i..i + 10).and_then(text::parse_iso))
        .map(text::iso);
    (date, None)
}

impl Scanner for VoiceScanner {
    fn units(&self) -> Result<Vec<Unit>> {
        let mut units = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Ok(units);
        };
        let mut notes: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .collect();
        notes.sort();
        for note in notes {
            let name = note
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if let Some(transcript) = newest_transcript(&note) {
                units.push(Unit {
                    key: format!("note:{name}"),
                    fingerprint: format!("{}|{}", transcript.display(), stamp(&transcript)),
                });
            }
            let ledger = note.join("ledger.json");
            if ledger.is_file() {
                units.push(Unit {
                    key: format!("ledger:{name}"),
                    fingerprint: stamp(&ledger),
                });
            }
        }
        Ok(units)
    }

    fn parse(&self, unit: &str) -> Result<Vec<Passage>> {
        if let Some(name) = unit.strip_prefix("note:") {
            let note = self.root.join(name);
            let Some(transcript) = newest_transcript(&note) else {
                return Ok(Vec::new());
            };
            return self.transcript(name, &transcript);
        }
        if let Some(name) = unit.strip_prefix("ledger:") {
            return self.ledger(name, &self.root.join(name).join("ledger.json"));
        }
        Ok(Vec::new())
    }
}

impl VoiceScanner {
    fn transcript(&self, name: &str, path: &Path) -> Result<Vec<Passage>> {
        let body = std::fs::read_to_string(path).at(path)?;
        let (mut date, mut time) = label_moment(name);
        if date.is_none() {
            if let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) {
                let (day, clock) = text::file_date(modified);
                date = Some(text::iso(day));
                time = Some(clock);
            }
        }
        let mut out = Vec::new();
        for (index, line) in body.lines().enumerate() {
            let Some(rest) = line.strip_prefix('[') else {
                continue;
            };
            let Some((segment, said)) = rest.split_once("] ") else {
                continue;
            };
            let numbered = segment.trim_start_matches('L');
            if numbered.is_empty() || !numbered.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            for (offset, passage) in text::spoken_passages(said) {
                out.push(Passage {
                    indexed_blake3: None,
                    author: Some("operator".into()),
                    kind: "passage".into(),
                    projects: self.names.detect(&passage),
                    date: date.clone(),
                    date_end: None,
                    time: time.clone(),
                    reference: name.to_owned(),
                    category: String::new(),
                    standing: String::new(),
                    text: passage,
                    path: path.display().to_string(),
                    line: index as u32 + 1,
                    locator: format!("segment {segment}, char {offset}"),
                });
            }
        }
        Ok(out)
    }

    fn ledger(&self, name: &str, path: &Path) -> Result<Vec<Passage>> {
        let body = std::fs::read_to_string(path).at(path)?;
        let Ok(value) = serde_json::from_str::<Value>(&body) else {
            return Ok(Vec::new());
        };
        let entries = match &value {
            Value::Array(items) => items.clone(),
            Value::Object(map) => map
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let field = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let mut search_from = 0usize;
        let mut out = Vec::new();
        for entry in entries {
            let id = field(&entry, "id");
            let sources: Vec<String> = entry
                .get("sources")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let (mut date, mut time) = sources
                .iter()
                .find(|s| s.starts_with("voxtype:"))
                .map(|s| label_moment(s))
                .unwrap_or((None, None));
            if date.is_none() {
                (date, time) = label_moment(name);
            }
            let needle = format!("\"{id}\"");
            let line = match body[search_from..].find(&needle) {
                Some(at) if !id.is_empty() => {
                    search_from += at + needle.len();
                    body[..search_from].lines().count() as u32
                }
                _ => 0,
            };
            let capture = field(&entry, "capture");
            let area = field(&entry, "area");
            let timing = field(&entry, "timing");
            let mut said = capture.clone();
            if !area.is_empty() {
                said.push_str(&format!(" (area: {area}"));
                if !timing.is_empty() {
                    said.push_str(&format!("; timing: {timing}"));
                }
                said.push(')');
            }
            out.push(Passage {
                indexed_blake3: None,
                author: Some("operator".into()),
                kind: "ledger".into(),
                projects: self.names.detect(&format!("{capture} {area}")),
                date,
                date_end: None,
                time,
                reference: format!("{name} {id}"),
                category: field(&entry, "category"),
                standing: field(&entry, "stance"),
                text: said,
                path: path.display().to_string(),
                line,
                locator: sources.join(" "),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_carry_date_and_clock() {
        assert_eq!(
            label_moment("2026-10-21-2026-10-21-18_56"),
            (Some("2026-10-21".into()), Some("18:56".into()))
        );
        assert_eq!(
            label_moment("voxtype:2026-10-21-2026-10-21-18_56:0@476"),
            (Some("2026-10-21".into()), Some("18:56".into()))
        );
        assert_eq!(
            label_moment("2026-10-21_records-060-061").0.as_deref(),
            Some("2026-10-21")
        );
        assert_eq!(label_moment("intake-abc"), (None, None));
    }
}
