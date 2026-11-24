//! Guarded source projection. Locators and source comparison belong to the core, never a front.
use super::{Passage, SpokenSide, StoreKind};
use crate::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, io::Read, path::Path};

const MAX_SOURCE_BYTES: u64 = 2 << 20;
const MAX_PASSAGE_CHARS: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceLocation {
    /// One-based inclusive range.
    Lines {
        start: u32,
        end: u32,
    },
    /// A recorded segment label (for example L12 or a native chunk_id).
    Segment {
        id: String,
    },
    /// One-based JSONL record, optionally projected further with an RFC 6901 pointer.
    JsonLine {
        line: u32,
        pointer: Option<String>,
    },
    JsonPointer {
        pointer: String,
    },
    /// A ledger record with a unique id in its entries array.
    JsonRecord {
        id: String,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceComparison {
    Same,
    Changed,
    Unknown,
}
#[derive(Debug, Clone, Serialize)]
pub struct SourceProjection {
    /// Human display passage, never a serialized JSON object. None means the locator no longer
    /// resolves or has no display text; never substitute the whole file.
    pub text: Option<String>,
    pub location: SourceLocation,
    pub comparison: SourceComparison,
    pub indexed_blake3: Option<String>,
    pub current_blake3: String,
    pub truncated: bool,
}

/// Bound the read itself, not only a preceding stat; compare the same opened inode afterwards.
pub(super) fn bounded_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::open(path).ok()?;
    let before = file.metadata().ok()?;
    if !before.is_file() || before.len() > MAX_SOURCE_BYTES {
        return None;
    }
    let mut data = Vec::new();
    (&file)
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    let after = file.metadata().ok()?;
    if data.len() as u64 > MAX_SOURCE_BYTES
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return None;
    }
    Some(data)
}
pub(super) fn fingerprints(passages: &[Passage]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for path in passages
        .iter()
        .map(|p| &p.path)
        .collect::<std::collections::BTreeSet<_>>()
    {
        if let Some(bytes) = bounded_bytes(Path::new(path)) {
            out.insert(path.clone(), blake3::hash(&bytes).to_hex().to_string());
        }
    }
    out
}
fn valid_digest(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}
fn json_text(value: &Value) -> Option<String> {
    fn label(key: &str) -> String {
        let text = key.replace('_', " ");
        let mut chars = text.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).take(128).collect())
            .unwrap_or_default()
    }
    fn chat_content(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Array(blocks) => {
                let texts: Vec<_> = blocks
                    .iter()
                    .filter_map(|block| {
                        if block.is_string() {
                            return block.as_str();
                        }
                        matches!(
                            block.get("type").and_then(Value::as_str),
                            Some("text" | "input_text" | "output_text")
                        )
                        .then(|| block.get("text").and_then(Value::as_str))
                        .flatten()
                    })
                    .collect();
                (!texts.is_empty()).then(|| texts.join("\n"))
            }
            _ => None,
        }
    }
    fn human(value: &Value, prefix: &str, depth: usize, out: &mut String, left: &mut usize) {
        if depth > 8 || *left == 0 {
            return;
        }
        // Native wrappers carry transport metadata and tool blocks alongside the human message.
        let message = value
            .get("message")
            .or_else(|| value.get("payload"))
            .unwrap_or(value);
        let chat = matches!(
            value.get("type").and_then(Value::as_str),
            Some("user" | "assistant")
        ) || message.get("content").is_some()
            || message.get("role").is_some()
            || matches!(
                message.get("type").and_then(Value::as_str),
                Some("user_message" | "agent_message")
            );
        let body = if chat {
            message
                .get("content")
                .or_else(|| message.get("text"))
                .or_else(|| message.get("message"))
                .and_then(chat_content)
                .or_else(|| chat_content(message))
        } else if value.is_array() {
            chat_content(value)
        } else if matches!(
            value.get("type").and_then(Value::as_str),
            Some("text" | "input_text" | "output_text")
        ) {
            value.get("text").and_then(chat_content)
        } else {
            None
        };
        if chat && body.is_none() {
            return;
        }
        let scalar = body.or_else(|| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            Value::Bool(boolean) => Some(boolean.to_string()),
            _ => None,
        });
        if let Some(text) = scalar {
            let line = if prefix.is_empty() {
                text
            } else {
                format!("{prefix}: {text}")
            };
            for ch in line.chars().chain(std::iter::once('\n')).take(*left) {
                out.push(ch);
                *left -= 1;
            }
            return;
        }
        match value {
            Value::Object(fields) => {
                for (key, child) in fields {
                    let name = if prefix.is_empty() {
                        label(key)
                    } else {
                        format!("{prefix} · {}", label(key))
                    };
                    human(child, &name, depth + 1, out, left);
                    if *left == 0 {
                        break;
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    human(item, prefix, depth + 1, out, left);
                    if *left == 0 {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    human(value, "", 0, &mut out, &mut (MAX_PASSAGE_CHARS + 1));
    if out.ends_with('\n') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

// Inspect source authorship before extracting text or returning a byte comparison. A leaf pointer
// retains its ancestors' authorship; selecting a sibling cannot launder an operator message.
fn guard_json(
    text: &str,
    location: &SourceLocation,
    identity: crate::source_readers::CallerIdentity,
) -> Result<()> {
    fn allowed(value: &Value, identity: crate::source_readers::CallerIdentity) -> bool {
        let allowed_one = |node: &Value| {
            let role = node.get("role").and_then(Value::as_str);
            let event_role = match node.get("type").and_then(Value::as_str) {
                Some("user_message" | "user") => Some("user"),
                Some("agent_message" | "assistant") => Some("assistant"),
                _ => None,
            };
            let author = node.get("author").and_then(Value::as_str);
            let native = role.is_some()
                || event_role.is_some()
                || node.get("type").and_then(Value::as_str) == Some("message");
            crate::source_readers::authored_passage_allowed(
                identity,
                author.or(role).or(event_role),
                native,
            ) && [author, role, event_role].into_iter().flatten().all(|tag| {
                crate::source_readers::authored_passage_allowed(identity, Some(tag), false)
            })
        };
        allowed_one(value)
            && ["message", "payload"]
                .iter()
                .all(|key| value.get(key).is_none_or(allowed_one))
    }
    fn tree_allowed(value: &Value, identity: crate::source_readers::CallerIdentity) -> bool {
        allowed(value, identity)
            && match value {
                Value::Array(items) => items.iter().all(|v| tree_allowed(v, identity)),
                Value::Object(fields) => fields.values().all(|v| tree_allowed(v, identity)),
                _ => true,
            }
    }
    let (body, pointer, record) = match location {
        SourceLocation::JsonLine { line, pointer } => (
            text.lines()
                .nth(line.saturating_sub(1) as usize)
                .unwrap_or(""),
            pointer.as_deref(),
            None,
        ),
        SourceLocation::JsonPointer { pointer } => (text, Some(pointer.as_str()), None),
        SourceLocation::JsonRecord { id } => (text, None, Some(id.as_str())),
        _ => return Ok(()),
    };
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Ok(());
    };
    let denied = || crate::Error::InvalidInput("source unavailable for this caller".into());
    if !allowed(&value, identity) {
        return Err(denied());
    }
    let mut selected = &value;
    if let Some(pointer) = pointer {
        // Walk RFC6901 prefixes (including escaped names) without examining unselected siblings.
        if !pointer.is_empty() && !pointer.starts_with('/') {
            return Ok(());
        }
        for (end, _) in pointer
            .char_indices()
            .filter(|(_, ch)| *ch == '/')
            .skip(1)
            .chain(std::iter::once((pointer.len(), '/')))
        {
            let Some(parent) = value.pointer(&pointer[..end]) else {
                return Ok(());
            };
            if !allowed(parent, identity) {
                return Err(denied());
            }
            selected = parent;
        }
    }
    if let Some(id) = record {
        let Some(entries) = value
            .get("entries")
            .and_then(Value::as_array)
            .or_else(|| value.as_array())
        else {
            return Ok(());
        };
        let mut matching = entries
            .iter()
            .filter(|row| row.get("id").and_then(Value::as_str) == Some(id));
        let Some(row) = matching.next() else {
            return Ok(());
        };
        if matching.next().is_some() {
            return Ok(());
        }
        selected = row;
    }
    if !tree_allowed(selected, identity) {
        return Err(denied());
    }
    Ok(())
}
fn project(text: &str, location: &SourceLocation) -> Option<String> {
    match location {
        SourceLocation::Lines { start, end } => {
            if *start == 0 || end < start {
                return None;
            }
            let lines: Vec<_> = text.lines().collect();
            lines
                .get((*start as usize - 1)..*end as usize)
                .map(|lines| lines.join("\n"))
        }
        SourceLocation::JsonLine { line, pointer } => {
            let record = text.lines().nth(line.checked_sub(1)? as usize)?;
            let value: Value = serde_json::from_str(record).ok()?;
            json_text(match pointer {
                Some(pointer) => value.pointer(pointer)?,
                None => &value,
            })
        }
        SourceLocation::JsonPointer { pointer } => {
            if !pointer.starts_with('/') {
                return None;
            }
            let value: Value = serde_json::from_str(text).ok()?;
            json_text(value.pointer(pointer)?)
        }
        SourceLocation::JsonRecord { id } => {
            let value: Value = serde_json::from_str(text).ok()?;
            let records = value
                .get("entries")
                .and_then(Value::as_array)
                .or_else(|| value.as_array())?;
            let mut matches = records
                .iter()
                .filter(|record| record.get("id").and_then(Value::as_str) == Some(id));
            let record = matches.next()?;
            if matches.next().is_some() {
                None
            } else {
                json_text(record)
            }
        }
        SourceLocation::Segment { id } => {
            if let Ok(value) = serde_json::from_str::<Value>(text) {
                let segments = value.get("segments")?.as_array()?;
                let mut matching = segments.iter().filter(|s| {
                    s.get("chunk_id").or_else(|| s.get("id")).is_some_and(|v| {
                        v.as_str() == Some(id) || v.as_u64().is_some_and(|n| n.to_string() == *id)
                    })
                });
                let selected = matching.next()?;
                if matching.next().is_some() {
                    return None;
                }
                return selected.get("text").and_then(json_text);
            }
            let prefix = format!("[{id}] ");
            let mut matching = text.lines().filter_map(|line| line.strip_prefix(&prefix));
            let selected = matching.next()?.to_owned();
            if matching.next().is_some() {
                None
            } else {
                Some(selected)
            }
        }
    }
}
fn from_bytes(
    bytes: &[u8],
    location: SourceLocation,
    indexed: Option<&str>,
    identity: crate::source_readers::CallerIdentity,
) -> Result<SourceProjection> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        guard_json(text, &location, identity)?;
    }
    let current = blake3::hash(bytes).to_hex().to_string();
    let indexed = indexed
        .filter(|s| valid_digest(s))
        .map(str::to_ascii_lowercase);
    let comparison = match indexed.as_deref() {
        Some(digest) if digest == current => SourceComparison::Same,
        Some(_) => SourceComparison::Changed,
        None => SourceComparison::Unknown,
    };
    let text = std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| project(text, &location));
    let truncated = text
        .as_ref()
        .is_some_and(|s| s.chars().count() > MAX_PASSAGE_CHARS);
    Ok(SourceProjection {
        text: text.map(|s| s.chars().take(MAX_PASSAGE_CHARS).collect()),
        location,
        comparison,
        indexed_blake3: indexed,
        current_blake3: current,
        truncated,
    })
}
/// For callers holding a native indexed locator/fingerprint, such as SourceReference.
/// The fingerprint must come from the index, never be synthesized by the front from today's file.
pub fn project_source(
    kind: StoreKind,
    passage: &Passage,
    location: &SourceLocation,
    indexed_blake3: Option<&str>,
    side: &SpokenSide,
) -> Result<SourceProjection> {
    let bytes = super::source_bytes(kind, passage, side)?;
    from_bytes(&bytes, location.clone(), indexed_blake3, side.identity)
}
/// Interpret the query-store locator without making the front parse source formats.
pub fn passage_location(passage: &Passage) -> SourceLocation {
    let locator = passage.locator.trim();
    if let Some(id) = locator
        .strip_prefix("segment ")
        .and_then(|s| s.split([',', ' ']).next())
    {
        return SourceLocation::Segment { id: id.into() };
    }
    if locator.starts_with('/') || locator.starts_with("#/") {
        return SourceLocation::JsonPointer {
            pointer: locator.trim_start_matches('#').into(),
        };
    }
    if passage.kind == "decision"
        && passage.path.ends_with(".json")
        && !passage.reference.is_empty()
    {
        return SourceLocation::JsonRecord {
            id: passage.reference.clone(),
        };
    }
    if passage.path.ends_with(".jsonl") {
        return SourceLocation::JsonLine {
            line: passage.line,
            pointer: None,
        };
    }
    SourceLocation::Lines {
        start: passage.line,
        end: passage
            .line
            .saturating_add(passage.text.lines().count().max(1) as u32 - 1),
    }
}
/// Project an indexed query-store passage, preserving Unknown for older or ambiguous snapshots.
pub fn open_source_projection(
    stores: &Path,
    kind: StoreKind,
    passage: &Passage,
    side: &SpokenSide,
) -> Result<SourceProjection> {
    if kind == StoreKind::Sessions {
        super::validate_source_access(kind, passage, side)?;
        return super::collections::open_session(
            &super::collections::Indexes::for_side(stores, side),
            passage,
            side,
        );
    }
    let bytes = super::source_bytes(kind, passage, side)?;
    from_bytes(
        &bytes,
        passage_location(passage),
        passage.indexed_blake3.as_deref(),
        side.identity,
    )
}

pub(super) fn indexed_fingerprint(db: &super::db::Db, path: &str) -> Option<String> {
    let mut query = db
        .connection
        .prepare("SELECT DISTINCT blake3 FROM source_bytes WHERE path=?1 LIMIT 2")
        .ok()?;
    let rows = query.query_map([path], |r| r.get::<_, String>(0)).ok()?;
    let values: Vec<_> = rows.collect::<std::result::Result<_, _>>().ok()?;
    (values.len() == 1).then(|| values[0].clone())
}

/// Native indexed records already carry an exact locator and a full-file BLAKE3 digest.
/// The front passes that record unchanged; locator interpretation stays here.
pub fn project_reference(
    reference: &crate::types::SourceReference,
    side: &SpokenSide,
) -> Result<SourceProjection> {
    use crate::types::SourceKind;
    let kind = if reference.source_kind == SourceKind::Voxtype {
        StoreKind::Voice
    } else {
        StoreKind::Decisions
    };
    let passage = Passage {
        author: reference.annotations.get("author").cloned(),
        path: reference.admitted_path.clone(),
        kind: if reference.source_kind == SourceKind::NativeChat {
            "memory".into()
        } else {
            String::new()
        },
        ..Default::default()
    };
    super::validate_source_access(kind, &passage, side)?;
    let pointer = reference.annotations.get("admitted_json_pointer").cloned();
    let location = if reference.admitted_path.ends_with(".jsonl") {
        SourceLocation::JsonLine {
            line: reference.locator.line_start.unwrap_or(0),
            pointer,
        }
    } else if let Some(pointer) = pointer {
        SourceLocation::JsonPointer { pointer }
    } else if reference.source_kind == SourceKind::Voxtype {
        reference
            .locator
            .segment_id
            .map(|index| SourceLocation::JsonPointer {
                pointer: format!("/segments/{index}"),
            })
            .unwrap_or(SourceLocation::Lines {
                start: reference.locator.line_start.unwrap_or(0),
                end: reference
                    .locator
                    .line_end
                    .or(reference.locator.line_start)
                    .unwrap_or(0),
            })
    } else {
        SourceLocation::Lines {
            start: reference.locator.line_start.unwrap_or(0),
            end: reference
                .locator
                .line_end
                .or(reference.locator.line_start)
                .unwrap_or(0),
        }
    };
    project_source(
        kind,
        &passage,
        &location,
        Some(&reference.admitted_blake3),
        side,
    )
}
