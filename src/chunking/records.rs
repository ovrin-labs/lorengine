//! Bounded structured exports and native Codex JSONL records.
use crate::types::{
    AuthorityStanding, SourceKind, SourceLocator, SourceReference, SourceStanding,
    STANDALONE_SCHEMA_VERSION,
};
use crate::{Error, Result};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) struct Record {
    pub text: String,
    pub reference: SourceReference,
    pub pointer: String,
}

pub(super) fn parse(content: &str, path: &str, hash: &str) -> Result<Vec<Record>> {
    let value: Value = serde_json::from_str(content)
        .map_err(|e| Error::InvalidInput(format!("malformed conversation JSON {path}: {e}")))?;
    let voice = value.get("segments").is_some();
    let records = if voice {
        value.get("segments").and_then(Value::as_array)
    } else {
        value.as_array()
    }
    .ok_or_else(|| {
        Error::InvalidInput(format!("unsupported conversation JSON schema in {path}"))
    })?;
    if records.is_empty() {
        return Err(Error::InvalidInput(format!(
            "empty conversation records in {path}"
        )));
    }
    if voice
        && value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|s| s != "completed")
    {
        return Err(Error::InvalidInput(format!(
            "incomplete VoxType transcript {path}"
        )));
    }
    let mut output = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let bad = || Error::InvalidInput(format!("malformed record {index} in {path}"));
        let text = record
            .get("text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(bad)?
            .to_owned();
        let mut locator = SourceLocator::default();
        let original_path;
        let source_id;
        let mut annotations = BTreeMap::new();
        if voice {
            let segment = record
                .get("chunk_id")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(bad)?;
            locator.segment_id = Some(segment);
            locator.start_ms = Some(
                record
                    .get("start_ms")
                    .and_then(Value::as_u64)
                    .ok_or_else(bad)?,
            );
            locator.end_ms = Some(
                record
                    .get("end_ms")
                    .and_then(Value::as_u64)
                    .ok_or_else(bad)?,
            );
            locator.session_id = value
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            original_path = value
                .get("original_path")
                .and_then(Value::as_str)
                .map(str::to_owned);
            source_id = match &locator.session_id {
                Some(session) => format!("voxtype:{session}:chunk:{segment}"),
                None => {
                    annotations.insert("identity_limit".into(), "No native recording/session identity; raw admission hash identifies this export revision only".into());
                    format!("voxtype-export:{hash}:chunk:{segment}")
                }
            };
        } else {
            let source = record
                .get("source")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(bad)?;
            let line = record
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(bad)?;
            original_path = Some(source.to_owned());
            locator.line_start = Some(line);
            locator.line_end = Some(line);
            // A path/line export does not supply native session or turn identity.
            source_id = format!("chat-export:{source}:line:{line}");
            annotations.insert(
                "identity_limit".into(),
                "Derived source/line export; native session and turn IDs unverified".into(),
            );
        }
        annotations.insert(
            "admitted_json_pointer".into(),
            if voice {
                format!("/segments/{index}")
            } else {
                format!("/{index}")
            },
        );
        // Annotations are suggestions only; neither source spelling nor content is rewritten.
        for (raw, canonical) in [
            ("QROC", "Q-ROC"),
            ("Lorengen", "Lorengine"),
            ("Q-Rock", "Q-ROC"),
            ("herder", "herdr"),
            ("cream", "QREAM"),
        ] {
            if text.contains(raw) {
                annotations.insert(
                    format!("name_candidate:{raw}"),
                    format!("{canonical}; contextual candidate, ambiguity retained"),
                );
            }
        }
        let reference = SourceReference {
            schema_version: STANDALONE_SCHEMA_VERSION,
            source_id,
            source_kind: if voice {
                SourceKind::Voxtype
            } else {
                SourceKind::NativeChat
            },
            admitted_path: path.to_owned(),
            admitted_blake3: hash.to_owned(),
            original_path,
            original_blake3: None,
            locator,
            standing: SourceStanding::Derived,
            authority: AuthorityStanding::Unknown,
            supersedes: Vec::new(),
            annotations,
        };
        reference.validate()?;
        let pointer = reference.annotations["admitted_json_pointer"].clone();
        output.push(Record {
            text,
            reference,
            pointer,
        });
    }
    // Exact duplicate native locators remain separate admitted occurrences.
    // Conflicting duplicate segment content is never silently collapsed.
    if voice {
        if let Some(total) = value.get("total_chunks").and_then(Value::as_u64) {
            let ids = output
                .iter()
                .filter_map(|r| r.reference.locator.segment_id)
                .collect::<std::collections::BTreeSet<_>>();
            if total == 0
                || total > 1_000_000
                || (0..total).step_by(2).any(|id| !ids.contains(&(id as u32)))
            {
                return Err(Error::InvalidInput(format!(
                    "missing microphone segments in {path}"
                )));
            }
        }
    }
    Ok(output)
}

pub(super) fn parse_native(content: &str, path: &str, hash: &str) -> Result<Vec<Record>> {
    let mut session: Option<String> = None;
    let mut turn: Option<String> = None;
    let mut offset = 0usize;
    let mut output = Vec::new();
    let mut omitted = Vec::new();
    for (index, raw) in content.split_inclusive('\n').enumerate() {
        let line = u32::try_from(index + 1)
            .map_err(|_| Error::InvalidInput("native line overflow".into()))?;
        let value: Value = serde_json::from_str(raw).map_err(|e| {
            Error::InvalidInput(format!("malformed native JSONL {path}:{line}: {e}"))
        })?;
        let kind = value.get("type").and_then(Value::as_str).ok_or_else(|| {
            Error::InvalidInput(format!("missing native record type {path}:{line}"))
        })?;
        let payload = value
            .get("payload")
            .filter(|p| p.is_object())
            .ok_or_else(|| Error::InvalidInput(format!("missing native payload {path}:{line}")))?;
        let end = offset + raw.len();
        if kind == "session_meta" {
            let id = payload
                .get("session_id")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    Error::InvalidInput(format!("missing native session identity {path}:{line}"))
                })?;
            if session.as_deref().is_some_and(|s| s != id) {
                return Err(Error::InvalidInput(format!(
                    "conflicting native sessions {path}:{line}"
                )));
            }
            session = Some(id.to_owned());
        } else if kind == "turn_context" {
            turn = payload
                .get("turn_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if kind != "response_item" || payload.get("type").and_then(Value::as_str) != Some("message")
        {
            omitted.push(format!("{line}:{kind}"));
            offset = end;
            continue;
        }
        let content_items = payload
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error::InvalidInput(format!("missing native message content {path}:{line}"))
            })?;
        let mut texts = Vec::new();
        for item in content_items {
            match item.get("type").and_then(Value::as_str) {
                Some("input_text" | "output_text") => {
                    texts.push(item.get("text").and_then(Value::as_str).ok_or_else(|| {
                        Error::InvalidInput(format!("malformed native text {path}:{line}"))
                    })?);
                }
                other => {
                    return Err(Error::InvalidInput(format!(
                        "unsupported native content {other:?} {path}:{line}"
                    )))
                }
            }
        }
        let text = texts.join("\n");
        if text.trim().is_empty() {
            return Err(Error::InvalidInput(format!(
                "empty native message {path}:{line}"
            )));
        }
        let message_id = payload
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let source_id = match (&session, message_id) {
            (Some(s), Some(m)) => format!("native-chat:{s}:message:{m}"),
            _ => format!("native-chat-export:{hash}:line:{line}"),
        };
        let mut annotations = BTreeMap::new();
        annotations.insert(
            "admitted_byte_range_half_open".into(),
            format!("{offset}..{end}"),
        );
        annotations.insert(
            "admitted_json_pointer".into(),
            format!("line:{line}/payload/content"),
        );
        if let Some(id) = message_id {
            annotations.insert("native_message_id".into(), id.to_owned());
        }
        if let Some(role) = payload.get("role").and_then(Value::as_str) {
            annotations.insert("native_role".into(), role.to_owned());
        }
        if let Some(ts) = value.get("timestamp").and_then(Value::as_str) {
            annotations.insert("native_timestamp".into(), ts.to_owned());
        }
        if turn.is_none() {
            annotations.insert(
                "identity_limit".into(),
                "No preceding turn_context; native turn remains unknown".into(),
            );
        }
        if let Some(id) = payload
            .pointer("/internal_chat_message_metadata_passthrough/turn_id")
            .and_then(Value::as_str)
        {
            annotations.insert("payload_turn_id".into(), id.to_owned());
        }
        let reference = SourceReference {
            schema_version: STANDALONE_SCHEMA_VERSION,
            source_id,
            source_kind: SourceKind::NativeChat,
            admitted_path: path.to_owned(),
            admitted_blake3: hash.to_owned(),
            original_path: None,
            original_blake3: None,
            locator: SourceLocator {
                line_start: Some(line),
                line_end: Some(line),
                session_id: session.clone(),
                turn_id: turn.clone(),
                ..Default::default()
            },
            standing: SourceStanding::Derived,
            authority: AuthorityStanding::Unknown,
            supersedes: Vec::new(),
            annotations,
        };
        reference.validate()?;
        output.push(Record {
            text,
            reference,
            pointer: format!("line:{line}/payload/content"),
        });
        offset = end;
    }
    if output.is_empty() {
        return Err(Error::InvalidInput(format!(
            "no searchable native messages in {path}"
        )));
    }
    for record in &mut output {
        record
            .reference
            .annotations
            .insert("omitted_non_message_records".into(), omitted.join(","));
    }
    Ok(output)
}

/// Optional bounded owner-supplied excerpt custody. Locators are assertions from
/// the admitted manifest; no original source is opened and no full hash invented.
pub(super) fn apply_custody(
    records: &mut [Record],
    manifest: &Value,
    filename: &str,
    bytes: usize,
    lines: usize,
) -> Result<()> {
    if manifest.get("copied_path").and_then(Value::as_str) != Some(filename) {
        return Ok(());
    }
    let bad = || Error::InvalidInput("invalid native excerpt custody manifest".into());
    if manifest.get("version").and_then(Value::as_u64) != Some(1)
        || manifest.get("copied_bytes").and_then(Value::as_u64) != Some(bytes as u64)
    {
        return Err(bad());
    }
    let rows = manifest
        .get("records")
        .and_then(Value::as_array)
        .filter(|r| r.len() == lines)
        .ok_or_else(bad)?;
    let original = manifest
        .get("original_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(bad)?;
    let origin_byte = manifest
        .pointer("/original_byte_range_half_open/0")
        .and_then(Value::as_u64)
        .ok_or_else(bad)?;
    for record in records {
        let r = &mut record.reference;
        let excerpt_line = r.locator.line_start.ok_or_else(bad)?;
        let row = rows.get(excerpt_line as usize - 1).ok_or_else(bad)?;
        if row.get("excerpt_line").and_then(Value::as_u64) != Some(excerpt_line as u64)
            || row.get("id").and_then(Value::as_str)
                != r.annotations.get("native_message_id").map(String::as_str)
            || manifest.get("native_session_id").and_then(Value::as_str)
                != r.locator.session_id.as_deref()
        {
            return Err(bad());
        }
        let begin = row
            .pointer("/byte_range_half_open/0")
            .and_then(Value::as_u64)
            .ok_or_else(bad)?;
        let end = row
            .pointer("/byte_range_half_open/1")
            .and_then(Value::as_u64)
            .ok_or_else(bad)?;
        if r.annotations["admitted_byte_range_half_open"] != format!("{begin}..{end}") {
            return Err(bad());
        }
        let original_line = row
            .get("original_line")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(bad)?;
        r.locator.line_start = Some(original_line);
        r.locator.line_end = Some(original_line);
        r.original_path = Some(original.to_owned());
        r.annotations
            .insert("admitted_line".into(), excerpt_line.to_string());
        r.annotations.insert(
            "original_byte_range_half_open".into(),
            format!(
                "{}..{}",
                origin_byte.checked_add(begin).ok_or_else(bad)?,
                origin_byte.checked_add(end).ok_or_else(bad)?
            ),
        );
        r.annotations.insert("custody_limit".into(), "Owner manifest supplies original locator; runtime did not read full original or verify original BLAKE3".into());
        r.validate()?;
    }
    Ok(())
}
