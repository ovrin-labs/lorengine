//! The decisions store: the operator decision ledger, the agent memory files, the workspace rules
//! file by section, and every skill's rule file, each passage dated and cited by line.
use super::{
    stamp,
    text::{self, Names},
    Passage, Scanner, Sources, Unit,
};
use crate::{error::IoContext, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) struct DecisionScanner {
    sources: Sources,
    names: Names,
}

impl DecisionScanner {
    pub fn new(sources: &Sources, names: Names) -> Self {
        Self {
            sources: sources.clone(),
            names,
        }
    }
    fn memory_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&self.sources.memory)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file())
            .collect();
        files.sort();
        files
    }
    fn skill_files(&self) -> Vec<(String, PathBuf)> {
        let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(&self.sources.skills)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    e.path().join("SKILL.md"),
                )
            })
            .filter(|(_, p)| p.is_file())
            .collect();
        files.sort();
        files
    }
}

impl Scanner for DecisionScanner {
    fn units(&self) -> Result<Vec<Unit>> {
        let mut units = Vec::new();
        for (key, path) in [
            ("ledger", &self.sources.ledger),
            ("agents", &self.sources.agents),
        ] {
            if path.is_file() {
                units.push(Unit {
                    key: key.into(),
                    fingerprint: stamp(path),
                });
            }
        }
        for path in self.memory_files() {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            units.push(Unit {
                key: format!("memory:{name}"),
                fingerprint: stamp(&path),
            });
        }
        for (name, path) in self.skill_files() {
            units.push(Unit {
                key: format!("skill:{name}"),
                fingerprint: stamp(&path),
            });
        }
        Ok(units)
    }

    fn parse(&self, unit: &str) -> Result<Vec<Passage>> {
        match unit {
            "ledger" => self.ledger(&self.sources.ledger),
            "agents" => rule_file(
                &self.names,
                &self.sources.agents,
                "agents",
                "AGENTS.md",
                "rule",
            ),
            other => {
                if let Some(name) = other.strip_prefix("memory:") {
                    return memory_file(&self.names, &self.sources.memory.join(name));
                }
                if let Some(name) = other.strip_prefix("skill:") {
                    let path = self.sources.skills.join(name).join("SKILL.md");
                    return rule_file(&self.names, &path, "skill", name, "rule");
                }
                Ok(Vec::new())
            }
        }
    }
}

/// Flattens a JSON value into `key: value` phrases.
fn flatten(prefix: &str, value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) if !s.trim().is_empty() => out.push(format!("{prefix}: {s}")),
        Value::Array(items) => {
            let strings: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            if strings.len() == items.len() {
                if !strings.is_empty() {
                    out.push(format!("{prefix}: {}", strings.join("; ")));
                }
            } else {
                for item in items {
                    flatten(prefix, item, out);
                }
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                let name = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&name, item, out);
            }
        }
        Value::Bool(b) => out.push(format!("{prefix}: {b}")),
        Value::Number(n) => out.push(format!("{prefix}: {n}")),
        _ => {}
    }
}

fn mtime_date(path: &Path) -> Option<time::Date> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(text::file_date(modified).0)
}

impl DecisionScanner {
    fn ledger(&self, path: &Path) -> Result<Vec<Passage>> {
        let body = std::fs::read_to_string(path).at(path)?;
        let value: Value = serde_json::from_str(&body)?;
        let entries = value
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .or_else(|| value.as_array().cloned())
            .unwrap_or_default();
        let field = |e: &Value, k: &str| e.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let year = mtime_date(path).map_or(2026, |d| d.year());
        let mut search_from = 0usize;
        let mut out = Vec::new();
        for entry in entries {
            let id = field(&entry, "id");
            let when = field(&entry, "time");
            let date = when
                .get(0..10)
                .and_then(text::parse_iso)
                .or_else(|| text::first_date(&when, year))
                .or_else(|| {
                    id.strip_prefix("OD-")
                        .and_then(|r| r.get(0..10))
                        .and_then(text::parse_iso)
                })
                .map(text::iso);
            let standing = entry
                .get("standing")
                .or_else(|| entry.pointer("/detail/standing"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let mut parts = vec![format!("scope: {}", field(&entry, "scope"))];
            if let Some(detail) = entry.get("detail") {
                let mut flat = Vec::new();
                flatten("", detail, &mut flat);
                parts.extend(flat.into_iter().filter(|p| !p.starts_with("standing:")));
            }
            for key in ["conditions", "touches", "orchestrator_action"] {
                if let Some(v) = entry.get(key) {
                    flatten(key, v, &mut parts);
                }
            }
            let said = parts.join(". ");
            let needle = format!("\"{id}\"");
            let line = match body[search_from..].find(&needle) {
                Some(at) if !id.is_empty() => {
                    search_from += at + needle.len();
                    body[..search_from].lines().count() as u32
                }
                _ => 0,
            };
            out.push(Passage {
                indexed_blake3: None,
                author: entry
                    .get("author")
                    .and_then(|value| {
                        value
                            .as_str()
                            .or_else(|| value.get("role").and_then(Value::as_str))
                    })
                    .map(str::to_owned),
                kind: "decision".into(),
                projects: self.names.detect(&said),
                date,
                date_end: None,
                time: text::first_clock(&when),
                reference: id,
                category: field(&entry, "decision"),
                standing,
                text: said,
                path: path.display().to_string(),
                line,
                locator: field(&entry, "source"),
            });
        }
        Ok(out)
    }
}

/// A markdown rule file by blocks; each block takes the first date it states, else its section's,
/// else the file's modification date.
pub fn rule_file(
    names: &Names,
    path: &Path,
    kind: &str,
    reference: &str,
    standing: &str,
) -> Result<Vec<Passage>> {
    let body = std::fs::read_to_string(path).at(path)?;
    let file_date = mtime_date(path);
    let year = file_date.map_or(2026, |d| d.year());
    let mut out = Vec::new();
    let mut section_date = None;
    let mut section = String::new();
    for block in text::blocks(&body) {
        if block.heading != section {
            section = block.heading.clone();
            section_date = text::first_date(&section, year);
        }
        if block.text.trim_start().starts_with('#') {
            continue;
        }
        let date = text::first_date(&block.text, year)
            .or(section_date)
            .or(file_date)
            .map(text::iso);
        let reference = if section.is_empty() {
            reference.to_owned()
        } else {
            format!("{reference} § {}", text::clip(&section, 80))
        };
        out.push(Passage {
            indexed_blake3: None,
            author: None,
            kind: kind.into(),
            projects: names.detect(&block.text),
            date,
            date_end: None,
            time: None,
            reference,
            category: String::new(),
            standing: standing.into(),
            text: block.text,
            path: path.display().to_string(),
            line: block.line as u32,
            locator: String::new(),
        });
    }
    Ok(out)
}

/// A memory file: its description and its body blocks, dated by the first date it states.
fn memory_file(names: &Names, path: &Path) -> Result<Vec<Passage>> {
    let body = std::fs::read_to_string(path).at(path)?;
    let stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let file_date = mtime_date(path);
    let year = file_date.map_or(2026, |d| d.year());
    let (front, rest, offset) = match body
        .strip_prefix("---\n")
        .and_then(|b| b.split_once("\n---"))
    {
        Some((front, rest)) => (front, rest, front.lines().count() + 2),
        None => ("", body.as_str(), 0),
    };
    let field = |key: &str| {
        front
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("{key}:")))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .unwrap_or_default()
    };
    let description = field("description");
    let kind_of = field("type");
    let unit_date = text::first_date(&description, year)
        .or_else(|| text::first_date(rest, year))
        .or(file_date);
    let mut out = Vec::new();
    if !description.is_empty() {
        out.push(Passage {
            indexed_blake3: None,
            author: None,
            kind: "memory".into(),
            projects: names.detect(&description),
            date: unit_date.map(text::iso),
            date_end: None,
            time: None,
            reference: stem.clone(),
            category: String::new(),
            standing: kind_of.clone(),
            text: description.clone(),
            path: path.display().to_string(),
            line: front
                .lines()
                .position(|l| l.trim_start().starts_with("description:"))
                .map_or(1, |i| i as u32 + 2),
            locator: "description".into(),
        });
    }
    for block in text::blocks(rest) {
        if block.text.trim_start().starts_with('#') {
            continue;
        }
        out.push(Passage {
            indexed_blake3: None,
            author: None,
            kind: "memory".into(),
            projects: names.detect(&block.text),
            date: text::first_date(&block.text, year)
                .or(unit_date)
                .map(text::iso),
            date_end: None,
            time: None,
            reference: stem.clone(),
            category: String::new(),
            standing: kind_of.clone(),
            text: block.text,
            path: path.display().to_string(),
            line: (block.line + offset.saturating_sub(1)) as u32,
            locator: String::new(),
        });
    }
    Ok(out)
}
