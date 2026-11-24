//! Native extraction audit. Preserve the shared reader's turn/segment interpretation.
use super::*;
use std::io::{BufRead, BufReader};
const NATIVE_LINE_LIMIT: usize = 2 * 1024 * 1024;

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}
/// The shared reader marks a whole source truncated for any >2 MiB JSONL line.
/// Confirm which skipped lines cannot be operator turns before accepting that flag.
fn audit(path: &Path, kind: Kind) -> Result<usize> {
    let f = fs::File::open(path).at(path)?;
    let mut reader = BufReader::new(f);
    let mut ignored_large = 0;
    let mut operator_records = 0;
    let mut event_users = 0;
    let mut total = 0u64;
    loop {
        let mut bytes = Vec::new();
        let n = std::io::Read::by_ref(&mut reader)
            .take(SOURCE_LIMIT + 1)
            .read_until(b'\n', &mut bytes)
            .at(path)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > SOURCE_LIMIT {
            return Err(failed("source_byte_limit"));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| failed("native_json_invalid"))?;
        let operator = if kind == Kind::Claude {
            let role = field(&v["message"], "role");
            if field(&v, "type") == "user" && role.is_empty() {
                return Err(failed("native_layout_unsupported"));
            }
            role == "user"
        } else {
            let payload = &v["payload"];
            if field(&v, "type") == "event_msg" && field(payload, "type") == "user_message" {
                event_users += 1;
            }
            field(&v, "type") == "response_item"
                && field(payload, "type") == "message"
                && field(payload, "role") == "user"
        };
        if operator {
            operator_records += 1;
        }
        if n > NATIVE_LINE_LIMIT {
            if operator {
                return Err(failed("native_operator_line_budget"));
            }
            // The existing reader ignores this record regardless of its body size.
            ignored_large += 1;
        }
    }
    if operator_records == 0 && event_users > 0 {
        return Err(failed("native_layout_unsupported"));
    }
    Ok(ignored_large)
}

pub(super) fn read(
    path: &Path,
    source_id: &str,
    start: u32,
    end: u32,
) -> Result<Vec<RenderedSpan>> {
    if start > end {
        return Err(failed("native_turn_range_unavailable"));
    }
    let kind = if source_id.starts_with("claude:") {
        Kind::Claude
    } else if source_id.starts_with("codex:") {
        Kind::Codex
    } else {
        return Err(failed("native_layout_unsupported"));
    };
    let ignored_large = audit(path, kind)?;
    let mut spans = Vec::new();
    let mut used = 0;
    let mut observed = BTreeSet::new();
    let census = source_readers::read_sources_selected(
        &[SourceRoot {
            kind,
            path: path.parent().ok_or_else(invalid)?.into(),
        }],
        |_, p| p == path,
        |chunk| {
            if chunk.session_id != source_id {
                return;
            }
            observed.insert(chunk.turn);
            if chunk.turn < start || chunk.turn > end || used >= TEXT_LIMIT - 512 {
                return;
            }
            let loc = format!("{}#reader-segment={}", chunk.locator, chunk.segment_id);
            add_spans(&mut spans, &mut used, &loc, Some(chunk.turn), &chunk.text);
        },
    );
    let c = census
        .roots
        .first()
        .ok_or_else(|| failed("native_source_selection_failed"))?;
    if c.read_files != 1 {
        return Err(failed("native_source_selection_failed"));
    }
    if c.omissions.get("malformed_record").copied().unwrap_or(0) > 0 {
        return Err(failed("native_json_invalid"));
    }
    if c.omissions.get("read_error").copied().unwrap_or(0) > 0
        || c.omissions.get("file_unreadable").copied().unwrap_or(0) > 0
    {
        return Err(failed("native_source_read_failed"));
    }
    let skipped = c.omissions.get("line_budget").copied().unwrap_or(0) as usize;
    if c.truncated
        && (skipped != ignored_large
            || skipped == 0
            || c.omissions.get("record_byte_budget").copied().unwrap_or(0) > 0)
    {
        return Err(failed("native_operator_line_budget"));
    }
    if observed.range(start..=end).count() as u64 != u64::from(end) - u64::from(start) + 1 {
        return Err(failed("native_turn_range_unavailable"));
    }
    Ok(spans)
}
