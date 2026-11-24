//! Read-only, bounded private-source readers. Callbacks receive masked text only.
//! No engine, index, settings, models, or write handles are used here.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

mod authorship;
mod period;
use period::Period;

const JSON_BYTES: u64 = 16 * 1024 * 1024;
const LINE_BYTES: u64 = 2 * 1024 * 1024;
const CHARS: usize = 4096;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    Operator,
    Assistant,
    Tool,
    Editor,
    Unknown,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    Original,
    Corrected,
    Derived,
    Typed,
    Spoken,
    Ledger,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Claude,
    Codex,
    Chatgpt,
    Voxtype,
    CorrectedVoice,
    Opencode,
    VoiceLedger,
}
#[derive(Clone, Debug)]
pub struct SourceRoot {
    pub kind: Kind,
    pub path: PathBuf,
}
/// Text is intentionally NOT serializable. Census cannot accidentally serialize it.
#[derive(Debug)]
pub struct Chunk {
    pub id: String,
    pub source_id: String,
    pub session_id: String,
    pub message_id: String,
    pub segment_id: String,
    pub locator: String,
    pub author: Author,
    pub layer: Layer,
    pub text: String,
    pub kind: Kind,
    pub reopen: String,
    pub turn: u32,
    pub metadata: BTreeMap<String, String>,
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Counts {
    pub root_id: String,
    pub kind: String,
    pub present: bool,
    pub discovered_files: usize,
    pub read_files: usize,
    pub bytes_read: u64,
    pub chunks: u64,
    pub by_author: BTreeMap<Author, u64>,
    pub by_layer: BTreeMap<Layer, u64>,
    pub source_ids: BTreeSet<String>,
    pub omissions: BTreeMap<String, u64>,
    /// Each corrected transcript whose correction was not accepted (its raw transcript stays in),
    /// by the note's own name, with the reason code.
    #[serde(default)]
    pub rejected_corrections: BTreeMap<String, String>,
    pub truncated: bool,
    pub his_turns: u64,
    /// Emitted passages by local month (`YYYY-MM`, or `unknown`).
    #[serde(default)]
    pub by_period: BTreeMap<String, u64>,
    pub elapsed_ms: u128,
    /// The period of the record being read; each reader sets it before emitting.
    #[serde(skip)]
    when: Period,
    #[serde(skip)]
    turns: BTreeMap<String, u32>,
    #[serde(skip)]
    session_turns: BTreeMap<String, u32>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Census {
    pub schema: String,
    pub roots: Vec<Counts>,
    pub bounds: BTreeMap<String, u64>,
    pub opencode: String,
}
/// The version of what the native readers emit. A checkpoint re-reads every source whose stamp
/// carries another version, so a change to what the readers keep reaches every transcript, not only
/// the ones that changed since. Raise it with every such change (5: 28 Oct, authorship of seats opened
/// under the old runs name or by a hand-over; directive prompts. 6: 29 Oct, a text correction of his
/// own meeting is his).
pub const READER_VERSION: u32 = 6;

fn hash(s: &str) -> String {
    blake3::hash(s.as_bytes()).to_hex().to_string()
}
fn string<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}
fn omit(c: &mut Counts, reason: &str) {
    *c.omissions.entry(reason.to_owned()).or_default() += 1;
}
fn role(s: &str) -> Author {
    match s {
        "user" | "human" => Author::Operator,
        "assistant" => Author::Assistant,
        "tool" => Author::Tool,
        "editor" => Author::Editor,
        _ => Author::Unknown,
    }
}
/// Conservative masking: secret-bearing lines are masked in full, before chunking.
/// This also catches assignments split by spaces and secret substrings at chunk boundaries.
pub fn mask(text: &str) -> String {
    let mut private_key = false;
    text.split_inclusive('\n')
        .map(|line| {
            let lower = line.to_ascii_lowercase();
            let begin = lower.contains("-----begin") && lower.contains("private key-----");
            let end = lower.contains("-----end") && lower.contains("private key-----");
            let in_key = private_key || begin;
            if begin {
                private_key = true;
            }
            if end {
                private_key = false;
            }
            let assignment = lower.contains('=') || lower.contains(':');
            let sensitive_name = [
                "key",
                "token",
                "secret",
                "password",
                "passwd",
                "credential",
                "authorization",
            ]
            .iter()
            .any(|s| lower.contains(s));
            let credential = [
                "bearer ",
                "sk-",
                "sk_",
                "ghp_",
                "gho_",
                "github_pat_",
                "xoxb-",
                "xoxp-",
                "akia",
                "eyj",
            ]
            .iter()
            .any(|s| lower.contains(s));
            let url_password = lower.contains("://") && lower.contains('@');
            if in_key || (assignment && sensitive_name) || credential || url_password {
                if line.ends_with('\n') {
                    "[MASKED]\n".to_owned()
                } else {
                    "[MASKED]".to_owned()
                }
            } else {
                line.to_owned()
            }
        })
        .collect()
}

fn emit(
    c: &mut Counts,
    session: &str,
    message: &str,
    locator: &str,
    classification: (Author, Layer),
    text: &str,
    out: &mut impl FnMut(Chunk),
) {
    let (author, layer) = classification;
    if text.len() as u64 > LINE_BYTES {
        c.truncated = true;
        omit(c, "record_byte_budget");
        return;
    }
    // A ledger capture is kept as what it is: an editor's derived record of his words.
    // Every other editor or agent text stays out.
    if !(author == Author::Operator || (author == Author::Editor && layer == Layer::Ledger)) {
        omit(
            c,
            match author {
                Author::Assistant => "assistant_turn",
                Author::Tool => "tool_output",
                Author::Editor => "editor_text",
                _ => "unattributed_text",
            },
        );
        return;
    }
    if text.trim().is_empty() {
        omit(c, "empty_text");
        return;
    }
    let kind = match c.kind.as_str() {
        "Claude" => Kind::Claude,
        "Codex" => Kind::Codex,
        "Chatgpt" => Kind::Chatgpt,
        "Opencode" => Kind::Opencode,
        "VoiceLedger" => Kind::VoiceLedger,
        "CorrectedVoice" => Kind::CorrectedVoice,
        _ => Kind::Voxtype,
    };
    // Derived text (a ledger capture, an editor's appendix) is never his spoken or typed word.
    let semantic_layer = match (kind, layer) {
        (_, Layer::Derived | Layer::Ledger) | (Kind::VoiceLedger, _) => "ledger",
        (Kind::Voxtype | Kind::CorrectedVoice, _) => "spoken",
        _ => "typed",
    };
    let turn_key = format!(
        "{session}:{}",
        message.split(":part:").next().unwrap_or(message)
    );
    let turn = *c.turns.entry(turn_key).or_insert_with(|| {
        if author == Author::Operator {
            c.his_turns += 1;
        }
        let next = c.session_turns.entry(session.to_owned()).or_default();
        *next = next.saturating_add(1);
        *next
    });
    let reopen = serde_json::json!({"kind": kind, "session_id": session.split_once(':').map_or(session, |(_, id)| id),
        "source": locator, "turn": message,
        "command": match kind {
            Kind::Claude => vec!["claude", "--resume", session.strip_prefix("claude:").unwrap_or(session)],
            Kind::Codex => vec!["codex", "resume", session.strip_prefix("codex:").unwrap_or(session)],
            Kind::Opencode => vec!["opencode", "--session", session.strip_prefix("opencode:").unwrap_or(session)],
            _ => Vec::new(),
        },
        "project_folder": if kind == Kind::Claude { Path::new(locator.split(":line:").next().unwrap_or(locator)).parent().map(|p|p.to_string_lossy().into_owned()) } else { None }
    }).to_string();
    let mut metadata = BTreeMap::from([
        (
            "author".into(),
            match author {
                Author::Editor => "editor",
                _ => "operator",
            }
            .into(),
        ),
        ("layer".into(), semantic_layer.into()),
        (
            "kind".into(),
            serde_json::to_value(kind)
                .expect("enum serializes")
                .as_str()
                .expect("enum string")
                .into(),
        ),
        ("reopen".into(), reopen.clone()),
        ("side".into(), "private".into()),
    ]);
    c.when.insert_into(&mut metadata);
    let month = c.when.month();
    let text = mask(text);
    let source_id = hash(session);
    c.source_ids.insert(source_id.clone());
    let mut start = 0;
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    while start + 1 < boundaries.len() {
        let end = (start + CHARS).min(boundaries.len() - 1);
        let segment_id = format!("{message}:{start}");
        let id = hash(&format!(
            "reader-v1:{session}:{message}:{start}:{author:?}:{layer:?}"
        ));
        c.chunks += 1;
        *c.by_author.entry(author).or_default() += 1;
        *c.by_layer.entry(layer).or_default() += 1;
        *c.by_period.entry(month.clone()).or_default() += 1;
        out(Chunk {
            id,
            source_id: source_id.clone(),
            session_id: session.to_owned(),
            message_id: hash(message),
            segment_id,
            locator: locator.to_owned(),
            author,
            layer,
            kind,
            reopen: reopen.clone(),
            turn,
            metadata: metadata.clone(),
            text: text[boundaries[start]..boundaries[end]].to_owned(),
        });
        start = end;
    }
}
fn walk(root: &Path, files: &mut Vec<PathBuf>, c: &mut Counts) {
    let Ok(entries) = fs::read_dir(root) else {
        omit(c, "directory_unreadable");
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Ok(t) = e.file_type() else {
            omit(c, "metadata_unreadable");
            continue;
        };
        if t.is_symlink() {
            omit(c, "symlink_skipped");
            continue;
        }
        if t.is_dir() {
            walk(&e.path(), files, c);
        } else if t.is_file() {
            let p = e.path();
            let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
            let relevant = match c.kind.as_str() {
                "Claude" | "Codex" => p.extension().is_some_and(|x| x == "jsonl"),
                "Chatgpt" => {
                    p.extension().is_some_and(|x| x == "json")
                        && p.components().any(|x| x.as_os_str() == "raw")
                }
                "Voxtype" => name == "transcript.json",
                "VoiceLedger" => name == "ledger.json",
                "CorrectedVoice" => {
                    name == "corrected_transcript.md" || name == "normalized_transcript.md"
                }
                _ => false,
            };
            if relevant {
                files.push(p);
            }
        }
    }
}
fn json(path: &Path, c: &mut Counts) -> Option<Value> {
    let Ok(meta) = path.symlink_metadata() else {
        omit(c, "metadata_unreadable");
        return None;
    };
    if !meta.is_file() {
        omit(c, "non_regular_file");
        return None;
    }
    if meta.len() > JSON_BYTES {
        c.truncated = true;
        omit(c, "byte_budget");
        return None;
    }
    let Ok(file) = File::open(path) else {
        omit(c, "file_unreadable");
        return None;
    };
    let mut bytes = Vec::new();
    if file.take(JSON_BYTES + 1).read_to_end(&mut bytes).is_err() {
        omit(c, "read_error");
        return None;
    }
    c.bytes_read += bytes.len() as u64;
    if bytes.len() as u64 > JSON_BYTES {
        c.truncated = true;
        omit(c, "byte_budget");
        return None;
    }
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(_) => {
            omit(c, "malformed_json");
            None
        }
    }
}
/// A native text part. A person's part keeps only his own words; relayed blocks are counted.
fn typed(
    c: &mut Counts,
    session: &str,
    id: &str,
    loc: &str,
    a: Author,
    text: &str,
    out: &mut impl FnMut(Chunk),
) {
    if a != Author::Operator {
        return emit(c, session, id, loc, (a, Layer::Original), text, out);
    }
    match authorship::his_text(text) {
        Ok((own, stripped)) => {
            if stripped {
                omit(c, "relayed_block");
            }
            emit(c, session, id, loc, (a, Layer::Original), &own, out);
        }
        Err(reason) => {
            omit(c, reason);
            if detail() {
                if let Some(kind) = authorship::envelope_kind(text) {
                    omit(c, &format!("detail:envelope {kind}"));
                }
            }
        }
    }
}
/// Diagnostic counts of which rule dropped a turn (`LORENGINE_READER_DETAIL=1`); names only.
fn detail() -> bool {
    std::env::var("LORENGINE_READER_DETAIL").as_deref() == Ok("1")
}
fn content(
    c: &mut Counts,
    session: &str,
    id: &str,
    loc: &str,
    a: Author,
    value: &Value,
    out: &mut impl FnMut(Chunk),
) {
    if let Some(text) = value.as_str() {
        typed(c, session, id, loc, a, text, out);
    } else if let Some(parts) = value.as_array() {
        for (i, part) in parts.iter().enumerate() {
            let typ = string(part, "type");
            let msg = format!("{id}:part:{i}");
            if typ == "tool_result" {
                content(c, session, &msg, loc, Author::Tool, &part["content"], out);
            } else if matches!(typ, "text" | "input_text" | "output_text") || part.is_string() {
                let text = part.as_str().unwrap_or_else(|| string(part, "text"));
                typed(c, session, &msg, loc, a, text, out);
            } else {
                omit(c, "unsupported_content");
            }
        }
    } else {
        omit(c, "unsupported_content");
    }
}
/// The first text of a person's record that survives as his words, if any.
fn first_words(value: &Value) -> Option<String> {
    let parts: Vec<&Value> = match value {
        Value::String(_) => vec![value],
        Value::Array(parts) => parts.iter().collect(),
        _ => Vec::new(),
    };
    parts.into_iter().find_map(|part| {
        let text = part.as_str().or_else(|| {
            matches!(string(part, "type"), "text" | "input_text").then(|| string(part, "text"))
        })?;
        authorship::his_text(text)
            .ok()
            .map(|(own, _)| own)
            .filter(|own| !own.trim().is_empty())
    })
}
/// Decide once, at the first person turn, whether the session was opened as a worker.
fn settle(
    relayed: &mut Option<Option<&'static str>>,
    launch: Option<&str>,
    value: &Value,
    roots: &[PathBuf],
) -> Option<&'static str> {
    *relayed.get_or_insert_with(|| {
        let first = first_words(value).unwrap_or_default();
        if detail() {
            if let Some(why) = authorship::worker_reason(launch, &first, roots) {
                eprintln!("detail:worker {why}");
            }
        }
        authorship::opened_as_worker(launch, &first, roots).then_some("worker_session_turn")
    })
}
fn native(path: &Path, kind: Kind, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    let Ok(file) = File::open(path) else {
        omit(c, "file_unreadable");
        return;
    };
    let mut reader = BufReader::new(file);
    let filename = path.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    let fallback = if kind == Kind::Claude {
        format!("claude:{filename}")
    } else {
        format!(
            "codex:{}",
            filename
                .get(filename.len().saturating_sub(36)..)
                .unwrap_or(filename)
        )
    };
    let mut session = fallback.clone();
    let mut line_no = 0;
    let roots = authorship::campaign_roots();
    let mut launch: Option<String> = None;
    // Settled at the session's first person turn, or by its thread metadata: the reason none of
    // its person turns are his, if any.
    let mut relayed: Option<Option<&'static str>> = None;
    loop {
        let mut bytes = Vec::new();
        let n = match std::io::Read::by_ref(&mut reader)
            .take(LINE_BYTES + 1)
            .read_until(b'\n', &mut bytes)
        {
            Ok(n) => n,
            Err(_) => {
                omit(c, "read_error");
                break;
            }
        };
        if n == 0 {
            break;
        }
        c.bytes_read += n as u64;
        line_no += 1;
        if n as u64 > LINE_BYTES {
            c.truncated = true;
            omit(c, "line_budget");
            if bytes.last() != Some(&b'\n') {
                match reader.skip_until(b'\n') {
                    Ok(n) => c.bytes_read += n as u64,
                    Err(_) => {
                        omit(c, "read_error");
                        break;
                    }
                }
            }
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            omit(c, "malformed_record");
            continue;
        };
        let loc = format!("{}:line:{line_no}", path.display());
        c.when = Period::from_rfc3339(string(&v, "timestamp"), "record_clock").unwrap_or_default();
        if kind == Kind::Claude {
            if !string(&v, "sessionId").is_empty() {
                session = format!("claude:{}", string(&v, "sessionId"));
            }
            if launch.is_none() && !string(&v, "cwd").is_empty() {
                launch = Some(string(&v, "cwd").to_owned());
            }
            // Only turn records; the harness also stores copies of request history (`api-request-blob`).
            if !matches!(string(&v, "type"), "" | "user" | "assistant") {
                omit(c, "native_metadata");
                continue;
            }
            let m = &v["message"];
            let r = string(m, "role");
            if r.is_empty() {
                omit(c, "native_metadata");
                continue;
            }
            if matches!(r, "system" | "developer") {
                omit(c, "instruction_record");
                continue;
            }
            let id = if string(&v, "uuid").is_empty() {
                format!("line:{line_no}")
            } else {
                string(&v, "uuid").to_owned()
            };
            let a = role(r);
            if a == Author::Unknown {
                omit(c, "unknown_role");
            }
            if a == Author::Operator && first_words(&m["content"]).is_some() {
                if let Some(reason) = authorship::claude_relay(&v) {
                    omit(c, reason);
                    continue;
                }
                let settling = relayed.is_none();
                if let Some(reason) = settle(&mut relayed, launch.as_deref(), &m["content"], &roots)
                {
                    // The turn that opened a worker's session is its launch; a later turn the
                    // harness marks as typed at the terminal by a person is his.
                    if settling || !authorship::typed_by_person(&v) {
                        omit(c, reason);
                        continue;
                    }
                }
                if first_words(&m["content"]).is_some_and(|t| authorship::directive_prompt(&t)) {
                    omit(c, "directive_prompt");
                    continue;
                }
            }
            content(c, &session, &id, &loc, a, &m["content"], out);
        } else {
            let p = &v["payload"];
            if string(&v, "type") == "session_meta" {
                let id = if string(p, "id").is_empty() {
                    string(p, "session_id")
                } else {
                    string(p, "id")
                };
                if !id.is_empty() {
                    session = format!("codex:{id}");
                }
                if !string(p, "cwd").is_empty() {
                    launch = Some(string(p, "cwd").to_owned());
                }
                if let Some(reason) = authorship::codex_thread_relay(p) {
                    relayed = Some(Some(reason));
                }
                continue;
            }
            if string(&v, "type") != "response_item" {
                omit(c, "native_metadata_or_duplicate_event");
                continue;
            }
            let id = if string(p, "id").is_empty() {
                format!("line:{line_no}")
            } else {
                string(p, "id").to_owned()
            };
            if string(p, "type") == "message" {
                let r = string(p, "role");
                if matches!(r, "system" | "developer") {
                    omit(c, "instruction_record");
                    continue;
                }
                let a = role(r);
                if a == Author::Unknown {
                    omit(c, "unknown_role");
                }
                if a == Author::Operator && first_words(&p["content"]).is_some() {
                    if let Some(reason) =
                        settle(&mut relayed, launch.as_deref(), &p["content"], &roots)
                    {
                        omit(c, reason);
                        continue;
                    }
                    if first_words(&p["content"]).is_some_and(|t| authorship::directive_prompt(&t))
                    {
                        omit(c, "directive_prompt");
                        continue;
                    }
                }
                content(c, &session, &id, &loc, a, &p["content"], out);
            } else if matches!(
                string(p, "type"),
                "function_call_output" | "custom_tool_call_output"
            ) {
                content(c, &session, &id, &loc, Author::Tool, &p["output"], out);
            } else {
                omit(c, "unsupported_response_item");
            }
        }
    }
}
#[path = "source_json.rs"]
mod source_json;
fn chatgpt(path: &Path, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    let Ok(id) = source_json::session(path) else {
        omit(c, "malformed_json");
        return;
    };
    if id.is_empty() {
        omit(c, "missing_session_id");
        return;
    }
    let session = format!("chatgpt:{id}");
    if let Ok(m) = fs::metadata(path) {
        c.bytes_read += m.len().saturating_mul(2);
    }
    let result = source_json::records(path, |key, node| {
        if serde_json::to_vec(&node).map_or(true, |b| b.len() as u64 > JSON_BYTES) {
            c.truncated = true;
            omit(c, "record_byte_budget");
            return;
        }
        let m = &node["message"];
        if m.is_null() {
            return;
        }
        let r = string(&m["author"], "role");
        if matches!(r, "system" | "developer") {
            omit(c, "instruction_record");
            return;
        }
        let a = role(r);
        c.when = m["create_time"]
            .as_f64()
            .and_then(|t| Period::from_epoch(t, false, "record_clock"))
            .unwrap_or_default();
        if a == Author::Operator
            && m["metadata"]["is_visually_hidden_from_conversation"].as_bool() == Some(true)
        {
            omit(c, "harness_turn");
            return;
        }
        // He spoke it into the web app's dictation; the text is the app's transcription.
        let dictated = m["metadata"]["dictation"].as_bool() == Some(true);
        let loc = format!("{}#/mapping/{key}/message", path.display());
        let id = if string(m, "id").is_empty() {
            &key
        } else {
            string(m, "id")
        };
        if let Some(parts) = m["content"]["parts"].as_array() {
            for (i, part) in parts.iter().enumerate() {
                if let Some(text) = part.as_str() {
                    emit(
                        c,
                        &session,
                        &format!("{id}:part:{i}"),
                        &loc,
                        (a, Layer::Original),
                        text,
                        &mut |mut chunk: Chunk| {
                            if dictated {
                                chunk.metadata.insert("entry".into(), "dictated".into());
                            }
                            out(chunk)
                        },
                    );
                } else {
                    omit(c, "unsupported_content");
                }
            }
        } else {
            omit(c, "unsupported_content");
        }
    });
    if result.is_err() {
        omit(c, "malformed_json");
    }
}

fn voice_session(path: &Path) -> String {
    format!("voxtype:{}", path.parent().unwrap_or(path).display())
}
struct CorrectedUnit {
    index: Option<u64>,
    line: usize,
    text: String,
    derived: bool,
}
/// Where a corrected transcript stands among its note's generations.
enum VoiceGeneration {
    /// A note without generations: the file is the note's own.
    Flat,
    /// The generation the note's `current` link names; the note's own name for the file.
    Current(PathBuf),
    /// An earlier generation: never read (its successor is the source).
    Superseded,
}

fn voice_generation(path: &Path) -> VoiceGeneration {
    let Some(generation) = path.parent() else {
        return VoiceGeneration::Flat;
    };
    let Some(generations) = generation.parent() else {
        return VoiceGeneration::Flat;
    };
    if generations.file_name().is_none_or(|n| n != "generations") {
        return VoiceGeneration::Flat;
    }
    let Some(note) = generations.parent() else {
        return VoiceGeneration::Flat;
    };
    let current = fs::canonicalize(note.join("current")).ok();
    if current.is_some() && current == fs::canonicalize(generation).ok() {
        VoiceGeneration::Current(note.join(path.file_name().unwrap_or_default()))
    } else {
        VoiceGeneration::Superseded
    }
}

struct Correction {
    path: PathBuf,
    session: String,
    units: Vec<CorrectedUnit>,
    authors: BTreeMap<u64, Author>,
    started_at: String,
    starts: BTreeMap<u64, u64>,
}
/// The recorder's own start clock, beside its transcript.
fn recording_started_at(transcript: &Path) -> String {
    side_json(&transcript.with_file_name("metadata.json"))
        .map(|m| string(&m, "started_at").to_owned())
        .unwrap_or_default()
}
/// A small companion file read only for its clock; absence is ordinary and not an omission.
fn side_json(path: &Path) -> Option<Value> {
    const SIDE_BYTES: u64 = 1024 * 1024;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > SIDE_BYTES {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
/// A segment's period: recorder clock plus offset, else the recording folder's date.
fn voice_period(started_at: &str, offset_ms: Option<u64>, path: &Path) -> Period {
    Period::from_recording(started_at, offset_ms.unwrap_or(0))
        .or_else(|| Period::from_folder(path))
        .unwrap_or_default()
}
fn editorial_heading(text: &str) -> bool {
    text.starts_with('#')
        && ["ledger", "editorial", "actionable", "appendix"]
            .iter()
            .any(|s| text.to_ascii_lowercase().contains(s))
}
/// Keep each indexed unit's entire paragraph body. Only explicit editorial
/// headings end transcript provenance; physical line numbers never decide it.
fn corrected_units(text: &str, c: &mut Counts) -> Option<Vec<CorrectedUnit>> {
    let mut units = Vec::new();
    let mut current: Option<CorrectedUnit> = None;
    let mut seen = BTreeSet::new();
    let mut derived = false;
    for (i, line) in text.lines().enumerate() {
        let indexed = line
            .strip_prefix('[')
            .and_then(|s| s.split_once(']'))
            .and_then(|(n, t)| n.parse::<u64>().ok().map(|n| (n, t.trim_start())));
        if let Some((n, body)) = indexed {
            if !seen.insert(n) {
                omit(c, "duplicate_corrected_unit");
                return None;
            }
            if let Some(unit) = current.take() {
                units.push(unit);
            }
            derived |= editorial_heading(body);
            current = Some(CorrectedUnit {
                index: Some(n),
                line: i + 1,
                text: body.to_owned(),
                derived,
            });
        } else if editorial_heading(line) {
            if let Some(unit) = current.take() {
                units.push(unit);
            }
            derived = true;
            units.push(CorrectedUnit {
                index: None,
                line: i + 1,
                text: line.to_owned(),
                derived: true,
            });
        } else if let Some(unit) = current.as_mut() {
            // Blank lines are paragraph boundaries within the same native unit.
            unit.text.push('\n');
            unit.text.push_str(line);
        } else if derived && !line.trim().is_empty() {
            units.push(CorrectedUnit {
                index: None,
                line: i + 1,
                text: line.to_owned(),
                derived: true,
            });
        } else if !line.trim().is_empty() {
            omit(c, "correction_preamble");
        }
    }
    if let Some(unit) = current {
        units.push(unit);
    }
    Some(units)
}
/// `originals`: the voice-note folders this read admits; a correction's original is opened only
/// there or beside the correction itself, never anywhere else on the machine.
fn correction(path: &Path, originals: &[PathBuf], c: &mut Counts) -> Option<Correction> {
    let meta = json(&path.with_file_name("corrections.json"), c)?;
    let source = &meta["source"];
    let source_path = PathBuf::from(string(source, "path"));
    if !source_path.is_absolute() || string(source, "ref").is_empty() {
        omit(c, "missing_correction_provenance");
        return None;
    }
    let kind = string(source, "kind");
    let mut session = if kind == "voxtype" {
        voice_session(&source_path)
    } else {
        format!("voice-text:{}", source_path.display())
    };
    let file = File::open(path).ok()?;
    let mut text = String::new();
    file.take(JSON_BYTES + 1).read_to_string(&mut text).ok()?;
    c.bytes_read += text.len() as u64;
    if text.len() as u64 > JSON_BYTES {
        c.truncated = true;
        omit(c, "byte_budget");
        return None;
    }
    let expected = meta["outputs"]["corrected_transcript.md"]
        .as_str()
        .unwrap_or("");
    if expected.len() != 64 || !expected.chars().all(|x| x.is_ascii_hexdigit()) {
        omit(c, "missing_correction_receipt");
        return None;
    }
    if format!("{:x}", Sha256::digest(text.as_bytes())) != expected {
        omit(c, "correction_hash_mismatch");
        return None;
    }
    let units = corrected_units(&text, c)?;
    if units
        .iter()
        .any(|u| u.index.is_some() && u.text.trim().is_empty())
    {
        omit(c, "empty_corrected_unit");
        return None;
    }
    let indices: BTreeSet<u64> = units.iter().filter_map(|u| u.index).collect();
    let Some(expected_units) = source["units"].as_u64() else {
        omit(c, "missing_correction_units");
        return None;
    };
    let first = source["first_index"].as_u64().unwrap_or(0);
    let sequential = indices
        .iter()
        .enumerate()
        .all(|(i, n)| first.checked_add(i as u64) == Some(*n));
    // Never suppress raw text on a valid hash alone. Empty, missing, duplicate,
    // or mismatched native unit coverage leaves the original reader active.
    if indices.len() as u64 != expected_units || !sequential || indices.is_empty() {
        omit(c, "correction_unit_count_mismatch");
        return None;
    }
    let mut authors = BTreeMap::new();
    let mut starts = BTreeMap::new();
    if kind == "voxtype" {
        let allowed = originals.iter().any(|root| source_path.starts_with(root))
            || source_path.starts_with(path.parent().unwrap());
        if allowed {
            if let Some(v) = json(&source_path, c) {
                if let Some(segments) = v["segments"].as_array() {
                    if first != 0 || segments.len() as u64 != expected_units {
                        omit(c, "correction_native_unit_count_mismatch");
                        return None;
                    }
                    for (i, segment) in segments.iter().enumerate() {
                        let author = if string(segment, "source") == "microphone"
                            && string(segment, "speaker_id") == "You"
                        {
                            Author::Operator
                        } else {
                            Author::Unknown
                        };
                        authors.insert(i as u64, author);
                        if let Some(ms) = segment["start_ms"].as_u64() {
                            starts.insert(i as u64, ms);
                        }
                    }
                } else {
                    omit(c, "missing_native_segments_for_correction");
                    return None;
                }
            }
        }
    }
    if kind == "text" {
        if let Some(native) = meeting_transcript(&source_path) {
            if operator_meeting(&source_path, source, &native, c) {
                // His meeting, edited into a document: its numbered lines are his words,
                // the editorial sections stay the editor's (the heading rule), and the
                // meeting's raw session gives way to it as for a voxtype correction.
                for n in &indices {
                    authors.insert(*n, Author::Operator);
                }
                session = voice_session(&native);
            }
        }
    }
    Some(Correction {
        path: path.to_owned(),
        session,
        units,
        authors,
        started_at: string(&source["metadata"], "started_at").to_owned(),
        starts,
    })
}
/// The native transcript of the VoxType meeting folder a provenance file sits in (a folder
/// of the recorder's `meetings` store holding its `transcript.json`).
fn meeting_transcript(provenance: &Path) -> Option<PathBuf> {
    let meeting = provenance.parent()?;
    let store = meeting.parent()?;
    let native = meeting.join("transcript.json");
    (store.file_name().is_some_and(|n| n == "meetings") && native.is_file()).then_some(native)
}
/// A text correction is his only when its provenance is the file its receipt hashed and every
/// native segment of the meeting is his microphone; a meeting with another voice stays
/// unattributed (its lines cannot be told apart).
fn operator_meeting(provenance: &Path, source: &Value, native: &Path, c: &mut Counts) -> bool {
    let declared = string(source, "sha256");
    if !declared.is_empty() {
        let Ok(bytes) = fs::read(provenance) else {
            omit(c, "correction_provenance_unreadable");
            return false;
        };
        if format!("{:x}", Sha256::digest(&bytes)) != declared {
            omit(c, "correction_provenance_changed");
            return false;
        }
    }
    let Some(v) = json(native, c) else {
        return false;
    };
    let Some(segments) = v["segments"].as_array().filter(|s| !s.is_empty()) else {
        omit(c, "missing_native_segments_for_correction");
        return false;
    };
    let his = segments.iter().all(|segment| {
        string(segment, "source") == "microphone" && string(segment, "speaker_id") == "You"
    });
    if !his {
        omit(c, "meeting_not_his_alone");
    }
    his
}
fn corrected(item: &Correction, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    // Emit the exact already-validated snapshot. A changed second read or later
    // byte-budget decision cannot suppress raw and then silently drop corrected.
    for unit in &item.units {
        let (author, layer) = if unit.derived {
            (Author::Editor, Layer::Derived)
        } else {
            (
                unit.index
                    .and_then(|n| item.authors.get(&n).copied())
                    .unwrap_or(Author::Unknown),
                Layer::Corrected,
            )
        };
        if author == Author::Unknown {
            omit(c, "unknown_voice_author");
        }
        let id = unit
            .index
            .map(|n| format!("segment:{n}"))
            .unwrap_or_else(|| format!("editor-line:{}", unit.line));
        c.when = voice_period(
            &item.started_at,
            unit.index.and_then(|n| item.starts.get(&n).copied()),
            &item.path,
        );
        emit(
            c,
            &item.session,
            &id,
            &format!("{}:line:{}", item.path.display(), unit.line),
            (author, layer),
            &unit.text,
            out,
        );
    }
}

fn voxtype(path: &Path, c: &mut Counts, preferred: &BTreeSet<String>, out: &mut impl FnMut(Chunk)) {
    let session = voice_session(path);
    if preferred.contains(&session) {
        omit(c, "superseded_by_corrected");
        return;
    }
    let Some(v) = json(path, c) else {
        return;
    };
    let Some(segments) = v["segments"].as_array() else {
        omit(c, "missing_segments");
        return;
    };
    if segments.is_empty() {
        omit(c, "empty_segments");
    }
    let mut seen = BTreeSet::new();
    let started_at = recording_started_at(path);
    for (i, s) in segments.iter().enumerate() {
        let id = format!("segment:{i}");
        c.when = voice_period(&started_at, s["start_ms"].as_u64(), path);
        let native_id = s["chunk_id"]
            .as_u64()
            .map(|n| format!("chunk:{n}"))
            .unwrap_or_else(|| id.clone());
        if !seen.insert(native_id) {
            omit(c, "duplicate_segment_id");
            continue;
        }
        let a = if string(s, "source") == "microphone" && string(s, "speaker_id") == "You" {
            Author::Operator
        } else {
            Author::Unknown
        };
        if a == Author::Unknown {
            omit(c, "unknown_voice_author");
        }
        emit(
            c,
            &session,
            &id,
            &format!("{}#/segments/{i}", path.display()),
            (a, Layer::Original),
            string(s, "text"),
            out,
        );
    }
}
/// Metadata-only source inventory using the same symlink and reader bounds as ingestion.
pub fn source_files(
    roots: &[SourceRoot],
    selected: impl Fn(&SourceRoot, &Path) -> bool,
) -> Vec<SourceRoot> {
    let mut result = Vec::new();
    for root in roots {
        let mut files = Vec::new();
        let mut c = Counts {
            kind: format!("{:?}", root.kind),
            ..Default::default()
        };
        if root
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            continue;
        }
        if root.kind == Kind::Opencode {
            if root.path.is_file() {
                files.push(root.path.clone());
            }
        } else {
            walk(&root.path, &mut files, &mut c);
        }
        for path in files {
            if selected(root, &path) {
                result.push(SourceRoot {
                    kind: root.kind,
                    path,
                });
            }
        }
    }
    result.sort_by(|a, b| a.path.cmp(&b.path));
    result.dedup_by(|a, b| a.path == b.path && a.kind == b.kind);
    result
}
/// All roots are explicit. Enumeration ignores symlinks. Chunks are callback-local.
pub fn read_sources(roots: &[SourceRoot], out: impl FnMut(Chunk)) -> Census {
    read_sources_selected(roots, |_, _| true, out)
}
/// Restrict native paths before opening any source body. The policy owns selection.
pub fn read_sources_selected(
    roots: &[SourceRoot],
    selected: impl Fn(&SourceRoot, &Path) -> bool,
    mut out: impl FnMut(Chunk),
) -> Census {
    let mut counts = Vec::new();
    let mut file_lists = Vec::new();
    for root in roots {
        let started = std::time::Instant::now();
        let mut c = Counts {
            root_id: hash(&root.path.to_string_lossy()),
            kind: format!("{:?}", root.kind),
            present: if root.kind == Kind::Opencode {
                root.path.is_file()
            } else {
                root.path.is_dir()
            },
            ..Counts::default()
        };
        let mut files = Vec::new();
        if root
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            c.present = false;
            omit(&mut c, "symlink_skipped");
        }
        if c.present {
            if root.kind == Kind::Opencode {
                files.push(root.path.clone());
            } else {
                walk(&root.path, &mut files, &mut c);
            }
        } else {
            omit(&mut c, "missing_root");
        }
        c.elapsed_ms = started.elapsed().as_millis();
        files.retain(|path| selected(root, path));
        files.sort_by_cached_key(|path| {
            (
                std::cmp::Reverse(fs::metadata(path).and_then(|m| m.modified()).ok()),
                path.clone(),
            )
        });
        c.discovered_files = files.len();
        file_lists.push(files);
        counts.push(c);
    }
    let originals: Vec<PathBuf> = roots
        .iter()
        .filter(|root| root.kind == Kind::Voxtype)
        .map(|root| root.path.clone())
        .collect();
    let mut corrections = BTreeMap::new();
    for (i, root) in roots.iter().enumerate() {
        if root.kind == Kind::CorrectedVoice {
            let started = std::time::Instant::now();
            for path in &file_lists[i] {
                let own = match voice_generation(path) {
                    VoiceGeneration::Superseded => {
                        omit(&mut counts[i], "superseded_generation");
                        continue;
                    }
                    VoiceGeneration::Current(own) => own,
                    VoiceGeneration::Flat => path.clone(),
                };
                counts[i].read_files += 1;
                let before = counts[i].omissions.clone();
                match correction(path, &originals, &mut counts[i]) {
                    Some(mut item) => {
                        // Read from the generation, named by the note's own transcript name.
                        item.path = own;
                        if corrections.contains_key(&item.session) {
                            omit(&mut counts[i], "duplicate_corrected_source");
                        } else {
                            corrections.insert(item.session.clone(), (i, item));
                        }
                    }
                    None => {
                        let code = counts[i]
                            .omissions
                            .iter()
                            // A preamble line is counted and passed over; the code that
                            // stopped the correction is the one named.
                            .find(|(k, v)| {
                                k.as_str() != "correction_preamble" && before.get(*k) != Some(*v)
                            })
                            .map_or("correction_unreadable", |(k, _)| k.as_str())
                            .to_owned();
                        counts[i]
                            .rejected_corrections
                            .insert(own.display().to_string(), code);
                    }
                }
            }
            counts[i].elapsed_ms += started.elapsed().as_millis();
        }
    }
    let preferred = corrections.keys().cloned().collect();
    for (i, root) in roots.iter().enumerate() {
        let started = std::time::Instant::now();
        for path in &file_lists[i] {
            if root.kind == Kind::CorrectedVoice {
                continue;
            }
            counts[i].read_files += 1;
            match root.kind {
                Kind::Claude | Kind::Codex => native(path, root.kind, &mut counts[i], &mut out),
                Kind::Chatgpt => chatgpt(path, &mut counts[i], &mut out),
                Kind::Voxtype => voxtype(path, &mut counts[i], &preferred, &mut out),
                Kind::Opencode => opencode(path, &mut counts[i], &mut out),
                Kind::VoiceLedger => voice_ledger(path, &mut counts[i], &mut out),
                _ => (),
            }
        }
        counts[i].elapsed_ms += started.elapsed().as_millis();
    }
    for (_, (i, item)) in corrections {
        let started = std::time::Instant::now();
        corrected(&item, &mut counts[i], &mut out);
        counts[i].elapsed_ms += started.elapsed().as_millis();
    }
    Census {
        schema: "lorengine.source_census/v1".into(),
        roots: counts,
        bounds: BTreeMap::from([
            ("json_bytes".into(), JSON_BYTES),
            ("line_bytes".into(), LINE_BYTES),
            ("chunk_chars".into(), CHARS as u64),
        ]),
        opencode: "read_only_immutable".into(),
    }
}

/// Convert once into the shared conversation index contract. Content is already masked.
pub fn to_index_chunk(chunk: &Chunk) -> crate::types::Chunk {
    use crate::types::{ChunkType, CorpusKind};
    let locator = format!("{}#reader-segment={}", chunk.locator, chunk.segment_id);
    let mut metadata = chunk.metadata.clone();
    metadata.insert("reader_id".into(), chunk.id.clone());
    metadata.insert("source_locator".into(), chunk.locator.clone());
    crate::types::Chunk {
        id: hash(&format!(
            "{}\0{}\0{}\0{}",
            locator,
            chunk.turn,
            chunk.turn,
            hash(&chunk.text)
        )),
        content_hash: hash(&chunk.text),
        file_path: locator,
        corpus: CorpusKind::Conversation,
        chunk_type: if matches!(chunk.kind, Kind::Voxtype | Kind::CorrectedVoice) {
            ChunkType::Voice
        } else {
            ChunkType::Conversation
        },
        language: None,
        symbol: None,
        section_headers: Vec::new(),
        content: chunk.text.clone(),
        line_start: chunk.turn,
        line_end: chunk.turn,
        modified_at_unix_ms: 0,
        indexed_at_unix_ms: 0,
        session_id: Some(chunk.session_id.clone()),
        turn_start: Some(chunk.turn),
        turn_end: Some(chunk.turn),
        metadata,
        source_reference: None,
    }
}

/// Evidence-backed caller identity for display; permission is decided by the same core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CallerIdentity {
    Own,
    Worker,
    Unknown,
}
impl CallerIdentity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Own => "Own",
            Self::Worker => "Worker",
            Self::Unknown => "Unknown",
        }
    }
}

/// Shared authorship boundary. Closed callers may read only positively attributed agent
/// excerpts from native sessions. Ordinary documents remain available unless operator-authored.
pub fn authored_passage_allowed(
    identity: CallerIdentity,
    author: Option<&str>,
    native: bool,
) -> bool {
    if identity == CallerIdentity::Own {
        return true;
    }
    let author = author.unwrap_or_default().trim().to_ascii_lowercase();
    if matches!(author.as_str(), "operator" | "user" | "human" | "you") {
        return false;
    }
    !native || matches!(author.as_str(), "assistant" | "agent")
}
pub fn chunk_allowed(identity: CallerIdentity, chunk: &crate::types::Chunk) -> bool {
    authored_passage_allowed(
        identity,
        chunk.metadata.get("author").map(String::as_str),
        chunk.corpus == crate::types::CorpusKind::Conversation
            || chunk.session_id.is_some()
            || chunk
                .source_reference
                .as_ref()
                .is_some_and(|r| r.source_kind == crate::types::SourceKind::NativeChat),
    )
}
/// SQL equivalent used before lexical/dense candidate limits. Expressions come only from core code.
pub(crate) fn authored_sql(identity: CallerIdentity, author: &str, native: &str) -> String {
    if identity == CallerIdentity::Own {
        return "1".into();
    }
    // SQLite's one-argument trim removes only ASCII spaces; match str::trim exactly.
    const WHITE_SPACE: &str = "\u{0009}\u{000a}\u{000b}\u{000c}\u{000d}\u{0020}\u{0085}\u{00a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
    let author = format!("lower(trim(coalesce({author},''),'{WHITE_SPACE}'))");
    format!("({author} NOT IN ('operator','user','human','you') AND (NOT ({native}) OR {author} IN ('assistant','agent')))")
}
pub(crate) fn chunk_sql(identity: CallerIdentity, alias: &str) -> String {
    authored_sql(identity,&format!("json_extract({alias}.metadata,'$.metadata.author')"),
        &format!("coalesce(json_extract({alias}.metadata,'$.corpus'),'')='conversation' OR coalesce(json_type({alias}.metadata,'$.session_id'),'') IN ('text','integer') OR coalesce(json_extract({alias}.metadata,'$.source_reference.source_kind'),'')='native_chat'"))
}

/// Caller identity is supplied by the harness; neither the reader nor this rule starts a session.
#[derive(Debug)]
pub struct Caller {
    pub working_folder: PathBuf,
    pub campaign_roots: Vec<PathBuf>,
    pub agent_marker: bool,
    /// True only after native session evidence or a verified direct terminal ancestry.
    pub session_verified: bool,
    // Only the fixed machine registry can create this proof; never caller supplied.
    machine_seat: bool,
    /// The native session (harness, id) the registry was read for when `machine_seat` was settled,
    /// so an event of the same session is not looked up a second time.
    seat_claim: Option<(String, String)>,
}
impl Caller {
    /// Trusted harness environment, sampled without changing it. Marker presence is enough.
    pub fn from_environment(working_folder: PathBuf, campaign_roots: Vec<PathBuf>) -> Self {
        let mut caller = Self::from_markers(
            working_folder,
            campaign_roots,
            std::env::vars_os().map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            }),
        );
        caller.machine_seat = caller::environment_machine_seat();
        let claim = caller::environment_claim();
        caller.seat_claim = claim.as_ref().map(|(h, id)| ((*h).to_owned(), id.clone()));
        // The registry was read just above: its answer stands for this resolution.
        let mut identity = caller::environment_identity_seated(&caller);
        if identity == CallerIdentity::Own
            && !caller::process_allows_own(
                &caller::current_process_seat(),
                claim.as_ref().map(|(h, id)| (*h, id.as_str())),
            )
        {
            caller.machine_seat = false;
            caller.seat_claim = None;
            identity = CallerIdentity::Worker;
        }
        caller.session_verified = identity == CallerIdentity::Own;
        // Preserve native opening evidence after the resolver returns, even if cwd moved.
        caller.agent_marker |= identity == CallerIdentity::Worker;
        caller
    }
    pub fn from_markers(
        working_folder: PathBuf,
        campaign_roots: Vec<PathBuf>,
        environment: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let agent_marker = environment.into_iter().any(|(key, value)| {
            matches!(
                key.as_str(),
                "CLAUDE_AGENT_ID"
                    | "CLAUDE_AGENT_TYPE"
                    | "CLAUDE_CODE_AGENT_ID"
                    | "CLAUDE_CODE_AGENT_TYPE"
                    | "CODEX_AGENT_ID"
                    | "CODEX_AGENT_TYPE"
                    | "CODEX_PARENT_THREAD_ID"
                    | "CODEX_WORKER_ID"
                    | "HERDR_WORKER_ID"
                    | "OPENCODE_AGENT_ID"
                    | "LORENGINE_AGENT"
                    | "AGENT_ID"
                    | "CAMPAIGN_ROOT"
            ) || (key.starts_with("QREAM_") && (key != "QREAM_ROLE" || value != "operator-session"))
        });
        Self {
            working_folder,
            campaign_roots,
            agent_marker,
            session_verified: false,
            machine_seat: false,
            seat_claim: None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sides {
    pub typed: bool,
    pub spoken: bool,
    pub ledger: bool,
}
impl Sides {
    pub fn allows(&self, chunk: &Chunk) -> bool {
        if !authored_passage_allowed(
            if self.spoken {
                CallerIdentity::Own
            } else {
                CallerIdentity::Unknown
            },
            chunk.metadata.get("author").map(String::as_str),
            true,
        ) {
            return false;
        }
        match chunk.metadata.get("layer").map(String::as_str) {
            Some("typed") => self.typed,
            Some("spoken") => self.spoken,
            Some("ledger") => self.ledger,
            _ => false,
        }
    }
}
fn resolved(path: &Path) -> PathBuf {
    // Resolve existing symlinks as well as lexical dot/parent components of planted paths.
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => (),
            std::path::Component::ParentDir => {
                out.pop();
            }
            _ => {
                out.push(part.as_os_str());
                if let Ok(real) = out.canonicalize() {
                    out = real;
                }
            }
        }
    }
    out
}
pub fn identity_for(caller: &Caller) -> CallerIdentity {
    if caller.machine_seat {
        return CallerIdentity::Own;
    }
    let folder = resolved(&caller.working_folder);
    if caller.agent_marker
        || (folder.is_absolute()
            && caller
                .campaign_roots
                .iter()
                .any(|root| root.is_absolute() && folder.starts_with(resolved(root))))
    {
        return CallerIdentity::Worker;
    }
    if !caller.session_verified
        || caller.campaign_roots.is_empty()
        || !folder.is_absolute()
        || caller.campaign_roots.iter().any(|root| !root.is_absolute())
    {
        CallerIdentity::Unknown
    } else {
        CallerIdentity::Own
    }
}
pub fn sides_for(caller: &Caller) -> Sides {
    Sides {
        typed: true,
        spoken: identity_for(caller) == CallerIdentity::Own,
        ledger: true,
    }
}
/// Apply the caller rule before a chunk reaches an index builder.
pub fn read_sources_for(
    roots: &[SourceRoot],
    caller: &Caller,
    mut out: impl FnMut(Chunk),
) -> Census {
    let sides = sides_for(caller);
    let eligible: Vec<_> = roots
        .iter()
        .filter(|root| sides.spoken || !matches!(root.kind, Kind::Voxtype | Kind::CorrectedVoice))
        .cloned()
        .collect();
    read_sources(&eligible, |chunk| {
        if sides.allows(&chunk) {
            out(chunk);
        }
    })
}

fn voice_ledger(path: &Path, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    let Some(value) = json(path, c) else {
        return;
    };
    let Some(items) = value.as_array() else {
        omit(c, "ledger_shape_changed");
        return;
    };
    let started_at = side_json(&path.with_file_name("corrections.json"))
        .map(|m| string(&m["source"]["metadata"], "started_at").to_owned())
        .unwrap_or_default();
    for (offset, item) in items.iter().enumerate() {
        let Some(sources) = item["sources"].as_array() else {
            omit(c, "missing_ledger_sources");
            continue;
        };
        if sources.is_empty() || sources.iter().any(|s| s.as_str().is_none_or(str::is_empty)) {
            omit(c, "missing_ledger_sources");
            continue;
        }
        let id = string(item, "id");
        if id.is_empty() {
            omit(c, "missing_ledger_id");
            continue;
        }
        let session = format!("ledger:{}", path.display());
        let locator = format!("{}#/{offset}/capture", path.display());
        c.when = voice_period(&started_at, None, path);
        // A capture is an agent's restatement of what he said, held with its sources: derived, never his words.
        emit(
            c,
            &session,
            id,
            &locator,
            (Author::Editor, Layer::Ledger),
            string(item, "capture"),
            &mut |mut chunk| {
                chunk.metadata.insert(
                    "sources".into(),
                    sources
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(";"),
                );
                chunk
                    .metadata
                    .insert("ledger_item_offset".into(), offset.to_string());
                let source = sources[0].as_str().expect("validated source");
                chunk.metadata.insert(
                    "source_offset".into(),
                    source
                        .rsplit_once('@')
                        .map_or(source, |(_, offset)| offset)
                        .into(),
                );
                chunk
                    .metadata
                    .insert("standing".into(), "derived_capture".into());
                out(chunk);
            },
        );
    }
}

fn opencode(path: &Path, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    let stamp = || {
        fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok().map(|time| (m.len(), time)))
    };
    let before = stamp();
    let mut snapshot_counts = c.clone();
    let mut chunks = Vec::new();
    opencode_snapshot(path, &mut snapshot_counts, &mut |chunk| chunks.push(chunk));
    if before.is_none() || before != stamp() {
        c.bytes_read = snapshot_counts.bytes_read;
        omit(c, "opencode_changed_during_read");
        return;
    }
    *c = snapshot_counts;
    for chunk in chunks {
        out(chunk);
    }
}

fn opencode_snapshot(path: &Path, c: &mut Counts, out: &mut impl FnMut(Chunk)) {
    use rusqlite::{Connection, OpenFlags};
    // Encode URI metacharacters so a path cannot change read-only/immutable parameters.
    let encoded: String = path
        .to_string_lossy()
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    let uri = format!("file:{encoded}?mode=ro&immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(db) = Connection::open_with_flags(uri, flags) else {
        omit(c, "opencode_unreadable");
        return;
    };
    let _ = db.busy_timeout(std::time::Duration::ZERO);
    // Bound both query result count and individual JSON reads before materializing them.
    let order = if db
        .prepare("SELECT time_updated FROM session LIMIT 0")
        .is_ok()
    {
        "s.time_updated DESC"
    } else if db
        .prepare("SELECT time_created FROM session LIMIT 0")
        .is_ok()
    {
        "s.time_created DESC"
    } else {
        "s.id DESC"
    };
    let sql = format!("SELECT s.id, m.id, CASE WHEN length(CAST(m.data AS BLOB)) <= 2097152 THEN m.data ELSE NULL END, p.id, CASE WHEN length(CAST(p.data AS BLOB)) <= 2097152 THEN p.data ELSE NULL END FROM session s JOIN message m ON m.session_id=s.id JOIN part p ON p.message_id=m.id AND p.session_id=s.id ORDER BY {order},m.id,p.id");
    let Ok(mut statement) = db.prepare(&sql) else {
        omit(c, "opencode_schema_changed");
        return;
    };
    let Ok(mut rows) = statement.query([]) else {
        omit(c, "opencode_query_failed");
        return;
    };
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(_) => {
                omit(c, "opencode_changed_or_locked");
                break;
            }
        };

        let read = |i| row.get::<_, String>(i);
        let (Ok(session), Ok(message), Ok(data), Ok(part), Ok(body)) =
            (read(0), read(1), read(2), read(3), read(4))
        else {
            omit(c, "opencode_record_changed");
            continue;
        };
        let bytes = (data.len() + body.len()) as u64;
        if bytes > LINE_BYTES {
            c.truncated = true;
            omit(c, "byte_budget");
            continue;
        }
        c.bytes_read += bytes;
        let (Ok(data), Ok(body)) = (
            serde_json::from_str::<Value>(&data),
            serde_json::from_str::<Value>(&body),
        ) else {
            omit(c, "malformed_record");
            continue;
        };
        let author = role(string(&data, "role"));
        c.when = data["time"]["created"]
            .as_f64()
            .and_then(|t| Period::from_epoch(t, true, "record_clock"))
            .unwrap_or_default();
        if string(&body, "type") != "text" {
            omit(c, "unsupported_content");
            continue;
        }
        if body["synthetic"].as_bool() == Some(true) {
            omit(c, "synthetic_part");
            continue;
        }
        emit(
            c,
            &format!("opencode:{session}"),
            &format!("{message}:part:{part}"),
            &format!(
                "{}#/session/{session}/message/{message}/part/{part}",
                path.display()
            ),
            (author, Layer::Typed),
            string(&body, "text"),
            out,
        );
    }
}

/// Shared native caller classification for every observational front.
pub mod caller {
    use super::CallerIdentity;
    use serde_json::Value;
    /// A session's side belongs to the session, not to whatever folder its shell stands in at the moment.
    /// Harness facts settle it: a worker marker; a launch folder under a campaign root; or a first
    /// instruction that hands over a file under a campaign root (how every worker is started). Once the
    /// session's own transcript is readable, its later folders do not move it. A prompt can only narrow a
    /// session to the worker side. A machine-listed native seat is the operator's explicit exception;
    /// absent that authority, only the harness's ordinary own-session evidence grants access.
    pub fn event_is_own(adapter: &str, event: &Value, caller: &super::Caller) -> bool {
        event_identity(adapter, event, caller) == CallerIdentity::Own
    }

    pub fn event_identity(adapter: &str, event: &Value, caller: &super::Caller) -> CallerIdentity {
        // The registry was already read for this very session when the caller was resolved: its
        // answer is reused, and a listed seat still has to name its own native transcript.
        let settled = caller
            .seat_claim
            .as_ref()
            .zip(event_claim(adapter, event))
            .is_some_and(|((h, id), (eh, eid))| h == eh && id == eid);
        let seated = if settled {
            caller.machine_seat
                && machine_home().is_some_and(|home| event_names_native(&home, adapter, event))
        } else {
            event_has_machine_seat(adapter, event)
        };
        if seated {
            return CallerIdentity::Own;
        }
        unlisted_event_identity(adapter, event, caller)
    }

    fn unlisted_event_identity(
        adapter: &str,
        event: &Value,
        caller: &super::Caller,
    ) -> CallerIdentity {
        if caller.agent_marker
            || [
                "agent_id",
                "agent_type",
                "agent",
                "worker_id",
                "parent_agent_id",
                "parent_thread_id",
                "qream_task",
                "qream_task_id",
                "qream_campaign",
            ]
            .iter()
            .any(|key| event.get(*key).is_some_and(|v| !v.is_null()))
        {
            return CallerIdentity::Worker;
        }
        if !matches!(adapter, "claude" | "codex")
            || caller.campaign_roots.is_empty()
            || caller.campaign_roots.iter().any(|root| !root.is_absolute())
        {
            return CallerIdentity::Unknown;
        }
        let at = |folder: &std::path::Path| {
            super::identity_for(&super::Caller {
                working_folder: folder.to_path_buf(),
                campaign_roots: caller.campaign_roots.clone(),
                agent_marker: false,
                session_verified: true,
                machine_seat: false,
                seat_claim: None,
            })
        };
        let opening = event
            .get("transcript_path")
            .and_then(Value::as_str)
            .map(|t| session_opening(adapter, std::path::Path::new(t)))
            .unwrap_or_default();
        let first = opening
            .first_prompt
            .as_deref()
            .or_else(|| event.get("prompt").and_then(Value::as_str));
        if first.is_some_and(|text| {
            hands_over_file_under(text, &|path| at(path) == CallerIdentity::Worker)
        }) || opening
            .launch
            .as_deref()
            .is_some_and(|path| at(path) == CallerIdentity::Worker)
        {
            return CallerIdentity::Worker;
        }
        if opening.first_prompt.is_none() {
            return CallerIdentity::Unknown;
        }
        if let Some(launch) = opening.launch.as_deref() {
            return at(launch);
        }
        event
            .get("cwd")
            .and_then(Value::as_str)
            .map(|cwd| at(std::path::Path::new(cwd)))
            .unwrap_or(CallerIdentity::Unknown)
    }

    #[derive(Default)]
    struct Opening {
        launch: Option<std::path::PathBuf>,
        first_prompt: Option<String>,
    }

    /// Bytes of a transcript read to find how its session began (today's setting).
    const OPENING_BYTES: u64 = 2 << 20;

    /// The launch folder and the first typed prompt, read from the start of the harness's own transcript.
    fn session_opening(adapter: &str, transcript: &std::path::Path) -> Opening {
        use std::io::{BufRead, Read};
        let mut out = Opening::default();
        let Ok(file) = std::fs::File::open(transcript) else {
            return out;
        };
        for line in std::io::BufReader::new(file.take(OPENING_BYTES)).lines() {
            let Ok(line) = line else { break };
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if adapter == "claude" {
                if out.launch.is_none() {
                    out.launch = record.get("cwd").and_then(Value::as_str).map(Into::into);
                }
                if out.first_prompt.is_none()
                    && record.get("type").and_then(Value::as_str) == Some("user")
                {
                    out.first_prompt = record
                        .pointer("/message/content")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
            } else {
                if out.launch.is_none()
                    && record.get("type").and_then(Value::as_str) == Some("session_meta")
                {
                    out.launch = record
                        .pointer("/payload/cwd")
                        .and_then(Value::as_str)
                        .map(Into::into);
                }
                if out.first_prompt.is_some() {
                    continue;
                }
                // Codex records the typed prompt as a user message beside the harness's own injected
                // context (the instructions file and the environment block), which is never the prompt.
                let payload = record.get("payload");
                let kind = payload.and_then(|p| p.get("type")).and_then(Value::as_str);
                out.first_prompt = match kind {
                    Some("user_message") => payload
                        .and_then(|p| p.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    Some("message")
                        if payload.and_then(|p| p.get("role")).and_then(Value::as_str)
                            == Some("user") =>
                    {
                        payload
                            .and_then(|p| p.get("content"))
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|c| c.get("text").and_then(Value::as_str))
                            .find(|text| {
                                !text.starts_with('<')
                                    && !text.starts_with("# AGENTS.md instructions")
                            })
                            .map(str::to_owned)
                    }
                    _ => None,
                };
            }
            if out.first_prompt.is_some() && out.launch.is_some() {
                break;
            }
        }
        out
    }

    /// A campaign path in the opening is a worker boundary even if the directive was moved.
    fn hands_over_file_under(text: &str, under: &dyn Fn(&std::path::Path) -> bool) -> bool {
        text.split_whitespace().any(|word| {
            let word = word.trim_matches(|c: char| {
                matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';' | ':')
            });
            let word = word.trim_end_matches('.');
            word.starts_with('/') && under(std::path::Path::new(word))
        })
    }

    // The authority location is fixed from the account database, never HOME/XDG or an override.
    // Every failure is silent and leaves ordinary classification unchanged.
    fn machine_home() -> Option<std::path::PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        let accounts = std::fs::read_to_string("/etc/passwd").ok()?;
        accounts.lines().find_map(|line| {
            let fields: Vec<_> = line.split(':').collect();
            (fields.len() >= 7 && fields[2].parse::<u32>().ok() == Some(uid))
                .then(|| std::path::PathBuf::from(fields[5]))
                .filter(|home| home.is_absolute())
        })
    }

    fn environment_session() -> Option<(&'static str, String)> {
        native_session_from(|name| std::env::var_os(name))
    }

    fn native_session_from(
        get: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Option<(&'static str, String)> {
        if let Some(id) = get("CODEX_THREAD_ID") {
            return id.into_string().ok().map(|id| ("codex", id));
        }
        get("CLAUDE_CODE_SESSION_ID")
            .or_else(|| get("CLAUDE_SESSION_ID"))
            .and_then(|id| id.into_string().ok())
            .map(|id| ("claude", id))
    }

    fn valid_session_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 256
            && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }

    /// Claude Code's project folder for a launch folder: every character but letters and digits
    /// becomes a dash.
    fn claude_project_folder(folder: &std::path::Path) -> String {
        folder
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }

    /// Project folders read when no launch folder near the caller names the session (today's
    /// bound; the machine held about 1,700 on 29 Oct 2026).
    const PROJECT_SCAN_LIMIT: usize = 16_384;

    /// The session's own transcript. The launch folder is the caller's folder or one of its
    /// ancestors in nearly every session, so those are looked up directly; the scan of every
    /// project folder is the fallback.
    fn native_transcript(
        home: &std::path::Path,
        harness: &str,
        id: &str,
        near: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        if !valid_session_id(id) {
            return None;
        }
        // One lookup per process: a hook decides its side more than once per prompt.
        type Key = (
            std::path::PathBuf,
            String,
            String,
            Option<std::path::PathBuf>,
        );
        static FOUND: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<Key, Option<std::path::PathBuf>>>,
        > = std::sync::OnceLock::new();
        let key = (
            home.to_path_buf(),
            harness.to_owned(),
            id.to_owned(),
            near.map(std::path::Path::to_path_buf),
        );
        let found = FOUND.get_or_init(Default::default);
        if let Some(path) = found.lock().ok().and_then(|f| f.get(&key).cloned()) {
            return path.filter(|p| p.is_file());
        }
        let path = lookup_transcript(home, harness, id, near);
        if let Ok(mut f) = found.lock() {
            f.insert(key, path.clone());
        }
        path
    }

    fn lookup_transcript(
        home: &std::path::Path,
        harness: &str,
        id: &str,
        near: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        let projects = home.join(".claude/projects");
        let file = format!("{id}.jsonl");
        let path = match harness {
            "claude" => near
                .filter(|folder| folder.is_absolute())
                .into_iter()
                .flat_map(std::path::Path::ancestors)
                .map(|folder| projects.join(claude_project_folder(folder)).join(&file))
                .find(|path| path.is_file())
                .or_else(|| {
                    std::fs::read_dir(&projects)
                        .ok()?
                        .take(PROJECT_SCAN_LIMIT)
                        .flatten()
                        .map(|project| project.path().join(&file))
                        .find(|path| path.is_file())
                })?,
            "codex" => {
                let db = rusqlite::Connection::open_with_flags(
                    home.join(".codex/state_5.sqlite"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .ok()?;
                let path: String = db
                    .query_row("SELECT rollout_path FROM threads WHERE id=?1", [id], |r| {
                        r.get(0)
                    })
                    .ok()?;
                std::path::PathBuf::from(path)
            }
            _ => return None,
        };
        (path.is_absolute() && path.is_file()).then_some(path)
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Seat {
        harness: String,
        session_id: String,
    }

    fn listed_transcript(
        home: &std::path::Path,
        harness: &str,
        id: &str,
        near: Option<&std::path::Path>,
    ) -> Option<std::path::PathBuf> {
        use std::io::Read;
        let file =
            std::fs::File::open(home.join(".local/share/ovrin-private/lorengine/seats.json"))
                .ok()?;
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes).ok()?;
        if bytes.len() > 65536 {
            return None;
        }
        let seats: Vec<Seat> = serde_json::from_slice(&bytes).ok()?;
        if seats.iter().any(|seat| {
            !matches!(seat.harness.as_str(), "claude" | "codex")
                || !valid_session_id(&seat.session_id)
        }) {
            return None;
        }
        seats
            .iter()
            .any(|seat| seat.harness == harness && seat.session_id == id)
            .then(|| native_transcript(home, harness, id, near))
            .flatten()
    }

    pub(super) fn environment_machine_seat() -> bool {
        let Some(home) = machine_home() else {
            return false;
        };
        let Some((harness, id)) = environment_session() else {
            return false;
        };
        let near = std::env::current_dir().ok();
        listed_transcript(&home, harness, &id, near.as_deref()).is_some()
    }

    fn listed_event(home: &std::path::Path, harness: &str, event: &Value) -> bool {
        let Some(id) = event
            .get("session_id")
            .or_else(|| event.get("thread_id"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        let near = event
            .get("cwd")
            .and_then(Value::as_str)
            .map(std::path::Path::new);
        let Some(path) = listed_transcript(home, harness, id, near) else {
            return false;
        };
        bound_to(&path, event)
    }

    /// The event of a session already found listed names that session's own native transcript.
    fn event_names_native(home: &std::path::Path, harness: &str, event: &Value) -> bool {
        let Some(id) = event
            .get("session_id")
            .or_else(|| event.get("thread_id"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        let near = event
            .get("cwd")
            .and_then(Value::as_str)
            .map(std::path::Path::new);
        native_transcript(home, harness, id, near).is_some_and(|path| bound_to(&path, event))
    }

    /// A hook event must refer to the native transcript bound to the listed id.
    fn bound_to(path: &std::path::Path, event: &Value) -> bool {
        let Some(supplied) = event.get("transcript_path").and_then(Value::as_str) else {
            return false;
        };
        std::fs::canonicalize(path)
            .ok()
            .zip(std::fs::canonicalize(supplied).ok())
            .is_some_and(|(native, supplied)| native == supplied)
    }

    /// Where the calling process stands, read from the process tree (never from ids a caller supplies).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ProcessSeat {
        /// No agent harness among the ancestors: a command run by hand.
        Hand,
        /// A harness started under another agent (a worker's child): never his seat.
        Nested,
        /// The nearest harness, with its own session id when the harness records one.
        Harness {
            harness: &'static str,
            session: Option<String>,
        },
    }

    fn harness_kind(name: &str) -> Option<&'static str> {
        match name {
            "claude" | "claude-code" => Some("claude"),
            n if n == "codex" || n.starts_with("codex-") => Some("codex"),
            "opencode" => Some("opencode"),
            "qream" | "herdr" | "agent-runner" => Some("agent"),
            _ => None,
        }
    }

    fn proc_fields(root: &std::path::Path, pid: u32) -> Option<(u32, u64, String)> {
        let dir = root.join(pid.to_string());
        let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
        let (_, tail) = stat.rsplit_once(')')?;
        let fields: Vec<_> = tail.split_whitespace().collect();
        let parent = fields.get(1)?.parse().ok()?;
        let started = fields.get(19)?.parse().ok()?;
        let exe = std::fs::read_link(dir.join("exe")).ok()?;
        Some((parent, started, exe.file_name()?.to_str()?.to_owned()))
    }

    /// Claude Code records each running session as `~/.claude/sessions/<pid>.json` with the
    /// process start time; the id is believed only when that time is the process's own.
    fn claude_session(home: &std::path::Path, pid: u32, started: u64) -> Option<String> {
        #[derive(serde::Deserialize)]
        struct Record {
            pid: u32,
            #[serde(rename = "sessionId")]
            session_id: String,
            #[serde(rename = "procStart")]
            proc_start: String,
        }
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(home.join(format!(".claude/sessions/{pid}.json")))
            .ok()?
            .take(65_536)
            .read_to_end(&mut bytes)
            .ok()?;
        let record: Record = serde_json::from_slice(&bytes).ok()?;
        (record.pid == pid
            && record.proc_start.parse::<u64>().ok() == Some(started)
            && valid_session_id(&record.session_id))
        .then_some(record.session_id)
    }

    pub fn process_seat(
        proc_root: &std::path::Path,
        home: &std::path::Path,
        pid: u32,
    ) -> ProcessSeat {
        let mut chain = Vec::new();
        let mut at = pid;
        let mut seen = std::collections::BTreeSet::new();
        while at > 1 && seen.insert(at) && chain.len() < 512 {
            let Some((parent, started, name)) = proc_fields(proc_root, at) else {
                break;
            };
            chain.push((at, started, name));
            at = parent;
        }
        let Some(first) = chain.iter().position(|(_, _, n)| harness_kind(n).is_some()) else {
            return ProcessSeat::Hand;
        };
        let kind = harness_kind(&chain[first].2).expect("found above");
        // One harness may run as several processes of its own kind (Codex's server and its
        // children); any other harness above them makes this a worker's child.
        let rest = chain[first..]
            .iter()
            .skip_while(|(_, _, n)| harness_kind(n) == Some(kind));
        if rest.clone().any(|(_, _, n)| harness_kind(n).is_some()) {
            return ProcessSeat::Nested;
        }
        let (hpid, started, _) = &chain[first];
        ProcessSeat::Harness {
            harness: kind,
            session: (kind == "claude")
                .then(|| claude_session(home, *hpid, *started))
                .flatten(),
        }
    }

    /// Whether the process tree lets a caller that claims `claimed` (harness, session id) be his
    /// seat at all. A worker's child never is; a Claude session must be the calling process's own;
    /// a session claimed by a command run by hand is refused.
    pub fn process_allows_own(seat: &ProcessSeat, claimed: Option<(&str, &str)>) -> bool {
        match (seat, claimed) {
            (ProcessSeat::Nested, _) => false,
            (ProcessSeat::Hand, claimed) => claimed.is_none(),
            (ProcessSeat::Harness { harness, session }, Some((h, id))) => {
                *harness == h
                    && match (harness, session) {
                        (&"claude", Some(own)) => own == id,
                        (&"claude", None) => false,
                        // Codex serves many sessions from one process: no per-session anchor.
                        _ => true,
                    }
            }
            (ProcessSeat::Harness { .. }, None) => false,
        }
    }

    #[cfg(test)]
    thread_local!(pub static TEST_SEAT: std::cell::RefCell<Option<ProcessSeat>> = const { std::cell::RefCell::new(None) });

    /// The calling process's own seat on this machine.
    pub fn current_process_seat() -> ProcessSeat {
        #[cfg(test)]
        if let Some(seat) = TEST_SEAT.with(|s| s.borrow().clone()) {
            return seat;
        }
        // Debug builds only (the test suite): a planted seat. A release build never reads it.
        #[cfg(debug_assertions)]
        if let Ok(planted) = std::env::var("LORENGINE_TEST_PROCESS_SEAT") {
            return match planted.split_once(':') {
                Some(("claude", id)) => ProcessSeat::Harness {
                    harness: "claude",
                    session: Some(id.to_owned()),
                },
                Some(("codex", _)) => ProcessSeat::Harness {
                    harness: "codex",
                    session: None,
                },
                _ if planted == "hand" => ProcessSeat::Hand,
                _ => ProcessSeat::Nested,
            };
        }
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            return ProcessSeat::Nested;
        };
        process_seat(std::path::Path::new("/proc"), &home, std::process::id())
    }

    /// The (harness, session id) an event claims.
    pub fn event_claim<'a>(adapter: &'a str, event: &'a Value) -> Option<(&'a str, &'a str)> {
        event
            .get("session_id")
            .or_else(|| event.get("thread_id"))
            .and_then(Value::as_str)
            .map(|id| (adapter, id))
    }

    /// The (harness, session id) this process's environment claims.
    pub fn environment_claim() -> Option<(&'static str, String)> {
        environment_session()
    }

    /// Opaque authority check shared by hooks. No location or registry contents escape the core.
    pub(crate) fn event_has_machine_seat(harness: &str, event: &Value) -> bool {
        let Some(home) = machine_home() else {
            return false;
        };
        if let Some((native_harness, native_id)) = environment_session() {
            let event_id = event
                .get("session_id")
                .or_else(|| event.get("thread_id"))
                .and_then(Value::as_str);
            if native_harness != harness || event_id != Some(native_id.as_str()) {
                return false;
            }
        }
        listed_event(&home, harness, event)
    }

    /// Resolve only the named native session. No role, directive or Lorengine override grants access.
    /// Failure, absent identity and unknown harnesses leave the caller closed.
    pub fn environment_is_own(caller: &super::Caller) -> bool {
        environment_identity(caller) == CallerIdentity::Own
    }
    pub fn environment_identity(caller: &super::Caller) -> CallerIdentity {
        if !caller.machine_seat && environment_machine_seat() {
            return CallerIdentity::Own;
        }
        environment_identity_seated(caller)
    }

    /// As `environment_identity`, for a caller whose registry answer is already in `machine_seat`.
    pub(super) fn environment_identity_seated(caller: &super::Caller) -> CallerIdentity {
        if caller.machine_seat {
            return CallerIdentity::Own;
        }
        if caller.agent_marker {
            return CallerIdentity::Worker;
        }
        if caller.campaign_roots.is_empty() {
            return CallerIdentity::Unknown;
        }
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            return CallerIdentity::Unknown;
        };
        if let Some((harness, id)) = environment_session() {
            return native_transcript(&home, harness, &id, Some(&caller.working_folder)).map_or(
                CallerIdentity::Unknown,
                |path| {
                    unlisted_event_identity(
                        harness,
                        &serde_json::json!({"transcript_path":path, "cwd":caller.working_folder}),
                        caller,
                    )
                },
            );
        }
        // A declared but unresolved native session never falls through to terminal authority.
        if std::env::var_os("CLAUDE_CODE_SESSION_ID").is_some()
            || std::env::var_os("CLAUDE_SESSION_ID").is_some()
            || std::env::var_os("CODEX_THREAD_ID").is_some()
        {
            return CallerIdentity::Unknown;
        }
        use std::io::IsTerminal;
        direct_terminal_identity(
            caller,
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            std::path::Path::new("/proc"),
            std::process::id(),
        )
    }

    /// Prove a direct terminal seat from a complete, stable process chain. The proc root and
    /// stream facts are injectable for planted tests; production always uses /proc and IsTerminal.
    pub fn direct_terminal_is_own(
        caller: &super::Caller,
        stdin_tty: bool,
        stdout_tty: bool,
        proc_root: &std::path::Path,
        pid: u32,
    ) -> bool {
        direct_terminal_identity(caller, stdin_tty, stdout_tty, proc_root, pid)
            == CallerIdentity::Own
    }
    pub fn direct_terminal_identity(
        caller: &super::Caller,
        stdin_tty: bool,
        stdout_tty: bool,
        proc_root: &std::path::Path,
        pid: u32,
    ) -> CallerIdentity {
        if caller.agent_marker {
            return CallerIdentity::Worker;
        }
        if !stdin_tty || !stdout_tty || caller.campaign_roots.is_empty() {
            return CallerIdentity::Unknown;
        }
        if super::identity_for(caller) == CallerIdentity::Worker {
            return CallerIdentity::Worker;
        }
        let boundary = super::Caller {
            working_folder: caller.working_folder.clone(),
            campaign_roots: caller.campaign_roots.clone(),
            agent_marker: false,
            session_verified: true,
            machine_seat: false,
            seat_claim: None,
        };
        if !super::sides_for(&boundary).spoken {
            return CallerIdentity::Unknown;
        }
        terminal_chain(proc_root, pid).unwrap_or(CallerIdentity::Unknown)
    }

    fn terminal_chain(root: &std::path::Path, mut pid: u32) -> Option<CallerIdentity> {
        use std::io::Read;
        let mut seen = std::collections::BTreeSet::new();
        // Explicitly understood ancestors only. Multiplexers can detach from their creator:
        // without durable creator evidence even an apparently reparented tmux remains closed.
        const KNOWN: &[&str] = &[
            "lorengine",
            "lorengine-tui",
            "bash",
            "zsh",
            "fish",
            "sh",
            "dash",
            "nu",
            "xonsh",
            "alacritty",
            "kitty",
            "ghostty",
            "foot",
            "footclient",
            "konsole",
            "qterminal",
            "xterm",
            "st",
            "wezterm",
            "wezterm-gui",
            "gnome-terminal-server",
            "login",
            "sshd",
            "sshd-session",
            "systemd",
            "init",
            "Hyprland",
            "sway",
        ];
        for depth in 0..512 {
            if pid == 0 || !seen.insert(pid) {
                return None;
            }
            let dir = root.join(pid.to_string());
            let before = std::fs::read_to_string(dir.join("stat")).ok()?;
            let (identity, rest) = before.split_once('(')?;
            if identity.trim().parse::<u32>().ok()? != pid {
                return None;
            }
            let (_, rest) = rest.rsplit_once(')')?;
            let fields: Vec<_> = rest.split_whitespace().collect();
            let parent = fields.get(1)?.parse::<u32>().ok()?;
            let started = fields.get(19)?.parse::<u64>().ok()?;
            let exe = std::fs::read_link(dir.join("exe")).ok()?;
            let name = exe.file_name()?.to_str()?;
            if exe.is_absolute()
                && matches!(
                    name,
                    "codex"
                        | "claude"
                        | "claude-code"
                        | "opencode"
                        | "qream"
                        | "herdr"
                        | "agent-runner"
                )
            {
                return Some(CallerIdentity::Worker);
            }
            if !exe.is_absolute() || !KNOWN.contains(&name) {
                return None;
            }
            let mut command = Vec::new();
            std::fs::File::open(dir.join("cmdline"))
                .ok()?
                .take(65_537)
                .read_to_end(&mut command)
                .ok()?;
            if command.is_empty() || command.len() > 65_536 || command.last() != Some(&0) {
                return None;
            }
            let command = std::str::from_utf8(&command).ok()?.to_ascii_lowercase();
            if depth > 0
                && command
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .any(|word| {
                        matches!(
                            word,
                            "codex"
                                | "claude"
                                | "claude-code"
                                | "opencode"
                                | "qream"
                                | "herdr"
                                | "tmux"
                                | "screen"
                                | "agent"
                                | "agent-runner"
                        )
                    })
            {
                return Some(CallerIdentity::Worker);
            }
            let after = std::fs::read_to_string(dir.join("stat")).ok()?;
            let (_, tail) = after.rsplit_once(')')?;
            let after_fields: Vec<_> = tail.split_whitespace().collect();
            if after_fields.get(1)?.parse::<u32>().ok()? != parent
                || after_fields.get(19)?.parse::<u64>().ok()? != started
                || std::fs::read_link(dir.join("exe")).ok()? != exe
            {
                return None;
            }
            if pid == 1 {
                return (parent == 0 && matches!(name, "systemd" | "init"))
                    .then_some(CallerIdentity::Own);
            }
            pid = parent;
        }
        None
    }

    /// Private roots remain private through aliases. Used before source content is opened.
    pub fn private_path(path: &std::path::Path) -> bool {
        let text = path.to_string_lossy();
        [
            "/.local/share/ovrin-private",
            "/.local/share/voxtype/",
            "/runs/voice/",
            "/.claude/projects/",
            "/.codex/sessions/",
        ]
        .iter()
        .any(|part| text.contains(part))
    }
    #[cfg(test)]
    mod process_seat_tests {
        use super::*;
        use std::path::Path;

        fn plant(root: &Path, pid: u32, parent: u32, started: u64, exe: &str) {
            let dir = root.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let mut fields = vec!["S".to_owned(), parent.to_string()];
            fields.extend((0..17).map(|_| "0".to_owned()));
            fields.push(started.to_string());
            std::fs::write(dir.join("stat"), format!("{pid} (x) {}", fields.join(" "))).unwrap();
            std::os::unix::fs::symlink(format!("/usr/bin/{exe}"), dir.join("exe")).unwrap();
        }

        #[test]
        fn worker_children_and_borrowed_ids_are_never_his_seat() {
            let tmp = tempfile::tempdir().unwrap();
            let (proc_root, home) = (tmp.path().join("proc"), tmp.path().join("home"));
            std::fs::create_dir_all(home.join(".claude/sessions")).unwrap();
            // His session: terminal -> claude(10) -> bash(11) -> hook(12).
            plant(&proc_root, 9, 1, 5, "foot");
            plant(&proc_root, 10, 9, 77, "claude");
            plant(&proc_root, 11, 10, 80, "bash");
            plant(&proc_root, 12, 11, 81, "lorengine-instant-hook");
            std::fs::write(
                home.join(".claude/sessions/10.json"),
                r#"{"pid":10,"sessionId":"seat-1","procStart":"77"}"#,
            )
            .unwrap();
            let seat = process_seat(&proc_root, &home, 12);
            assert_eq!(
                seat,
                ProcessSeat::Harness {
                    harness: "claude",
                    session: Some("seat-1".into())
                }
            );
            assert!(process_allows_own(&seat, Some(("claude", "seat-1"))));
            // Another session's id named by this process: refused.
            assert!(!process_allows_own(&seat, Some(("claude", "seat-2"))));
            assert!(!process_allows_own(&seat, Some(("codex", "seat-1"))));
            // A headless claude started under that session: a worker's child.
            plant(&proc_root, 20, 11, 90, "claude");
            plant(&proc_root, 21, 20, 91, "lorengine-instant-hook");
            assert_eq!(process_seat(&proc_root, &home, 21), ProcessSeat::Nested);
            assert!(!process_allows_own(
                &ProcessSeat::Nested,
                Some(("claude", "seat-1"))
            ));
            // A stale record (process start differs) is not believed.
            std::fs::write(
                home.join(".claude/sessions/10.json"),
                r#"{"pid":10,"sessionId":"seat-1","procStart":"76"}"#,
            )
            .unwrap();
            let seat = process_seat(&proc_root, &home, 12);
            assert!(!process_allows_own(&seat, Some(("claude", "seat-1"))));
            // By hand: no claimed session may be his seat.
            plant(&proc_root, 30, 9, 99, "bash");
            plant(&proc_root, 31, 30, 100, "lorengine");
            let hand = process_seat(&proc_root, &home, 31);
            assert_eq!(hand, ProcessSeat::Hand);
            assert!(!process_allows_own(&hand, Some(("claude", "seat-1"))));
            assert!(process_allows_own(&hand, None));
            // Codex's server and its own children are one harness.
            plant(&proc_root, 40, 1, 1, "codex");
            plant(&proc_root, 41, 40, 2, "codex");
            plant(&proc_root, 42, 41, 3, "sh");
            plant(&proc_root, 43, 42, 4, "lorengine-instant-hook");
            let codex = process_seat(&proc_root, &home, 43);
            assert_eq!(
                codex,
                ProcessSeat::Harness {
                    harness: "codex",
                    session: None
                }
            );
            assert!(process_allows_own(&codex, Some(("codex", "t-1"))));
        }
    }

    #[cfg(test)]
    mod machine_seat_tests {
        use super::*;
        use serde_json::json;
        use std::{
            fs,
            path::{Path, PathBuf},
        };

        fn registry(home: &Path) -> PathBuf {
            home.join(".local/share/ovrin-private/lorengine/seats.json")
        }
        fn write_registry(home: &Path, bytes: &[u8]) {
            let path = registry(home);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fn plant(home: &Path, harness: &str, id: &str) -> PathBuf {
            let path = match harness {
                "claude" => home
                    .join(".claude/projects/chair")
                    .join(format!("{id}.jsonl")),
                _ => home.join(".codex/sessions").join(format!("{id}.jsonl")),
            };
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, if harness == "claude" {
                json!({"type":"user","cwd":home,"message":{"role":"user","content":format!("Read {}/campaign/directive.md",home.display())}})
            } else {
                json!({"type":"session_meta","payload":{"cwd":home.join("campaign")}})
            }.to_string()).unwrap();
            if harness == "codex" {
                let db = rusqlite::Connection::open(home.join(".codex/state_5.sqlite")).unwrap();
                db.execute(
                    "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT)",
                    [],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO threads VALUES(?1,?2)",
                    rusqlite::params![id, path.to_str().unwrap()],
                )
                .unwrap();
            }
            path
        }

        #[test]
        fn listed_native_chair_is_own_but_bad_or_absent_registry_preserves_worker() {
            for harness in ["claude", "codex"] {
                let tmp = tempfile::tempdir().unwrap();
                let home = tmp.path();
                let path = plant(home, harness, "chair-42");
                let event = json!({"session_id":"chair-42","transcript_path":path,"agent_id":"campaign-worker"});
                let mut caller = super::super::Caller::from_markers(
                    home.into(),
                    vec![home.join("campaign")],
                    [],
                );
                caller.agent_marker = true;
                let baseline = || unlisted_event_identity(harness, &event, &caller);
                assert_eq!(baseline(), CallerIdentity::Worker);
                assert!(!listed_event(home, harness, &event));
                for bytes in [
                    b"not json".as_slice(),
                    b"{}",
                    b"null",
                    b"[]",
                    b"[{\"harness\":\"claude\",\"session_id\":\"other\"}]",
                    b"[{\"harness\":\"bogus\",\"session_id\":\"chair-42\"}]",
                ] {
                    write_registry(home, bytes);
                    assert!(!listed_event(home, harness, &event));
                    assert_eq!(baseline(), CallerIdentity::Worker);
                }
                let bytes = json!([{"harness":harness,"session_id":"chair-42"}]).to_string();
                write_registry(home, bytes.as_bytes());
                assert!(listed_event(home, harness, &event));
                assert_eq!(
                    if listed_event(home, harness, &event) {
                        CallerIdentity::Own
                    } else {
                        baseline()
                    },
                    CallerIdentity::Own
                );
                // The cached proof is private to the core, and survives folder/marker narrowing.
                let mut seated =
                    super::super::Caller::from_markers(home.join("campaign"), vec![], []);
                seated.machine_seat = listed_event(home, harness, &event);
                seated.agent_marker = true;
                assert_eq!(super::super::identity_for(&seated), CallerIdentity::Own);
                assert!(super::super::sides_for(&seated).spoken);
                assert!(!listed_event(
                    home,
                    harness,
                    &json!({"session_id":"other","transcript_path":path})
                ));
                let unrelated = home.join("unrelated.jsonl");
                fs::write(&unrelated, "{}").unwrap();
                assert!(!listed_event(
                    home,
                    harness,
                    &json!({"session_id":"chair-42","transcript_path":unrelated})
                ));
                assert!(!listed_event(home, "unknown", &event));
                fs::remove_file(&path).unwrap();
                assert!(!listed_event(home, harness, &event));
                assert!(listed_transcript(home, harness, "chair-42", None).is_none());
                assert_eq!(baseline(), CallerIdentity::Worker);
                assert_eq!(fs::read(registry(home)).unwrap(), bytes.as_bytes());
            }
        }

        #[test]
        fn claude_code_session_variable_precedes_legacy_fallback() {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let path = plant(home, "claude", "chair");
            // Replace the campaign opening by an ordinary own-session opening.
            fs::write(path, json!({"type":"user","cwd":home,"message":{"role":"user","content":"ordinary own question"}}).to_string()).unwrap();
            let caller =
                super::super::Caller::from_markers(home.into(), vec![home.join("campaign")], []);
            for variables in [
                vec![("CLAUDE_CODE_SESSION_ID", "chair")],
                vec![("CLAUDE_SESSION_ID", "chair")],
                vec![
                    ("CLAUDE_CODE_SESSION_ID", "chair"),
                    ("CLAUDE_SESSION_ID", "wrong"),
                ],
            ] {
                let (harness, id) = native_session_from(|name| {
                    variables
                        .iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| (*value).into())
                })
                .unwrap();
                assert_eq!((harness, id.as_str()), ("claude", "chair"));
                let path = native_transcript(home, harness, &id, None).unwrap();
                assert_eq!(
                    unlisted_event_identity(harness, &json!({"transcript_path":path}), &caller),
                    CallerIdentity::Own
                );
            }
            for primary in ["", "wrong", "../chair"] {
                let (harness, id) = native_session_from(|name| match name {
                    "CLAUDE_CODE_SESSION_ID" => Some(primary.into()),
                    "CLAUDE_SESSION_ID" => Some("chair".into()),
                    _ => None,
                })
                .unwrap();
                assert!(native_transcript(home, harness, &id, None).is_none());
            }
            // Neither a role nor a made-up registry override is native evidence.
            assert!(native_session_from(|name| match name {
                "LORENGINE_SEATS" | "QREAM_ROLE" => Some("operator-session".into()),
                _ => None,
            })
            .is_none());
        }

        #[test]
        fn launch_folder_is_looked_up_directly_and_the_scan_has_no_low_cap() {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            let projects = home.join(".claude/projects");
            // More project folders than the old 1,024 cap; the session sits in none of the
            // first ones the directory lists.
            for i in 0..1_100 {
                fs::create_dir_all(projects.join(format!("-other-{i}"))).unwrap();
            }
            let launch = home.join("06_memory/runs/x/2026-10-29_y");
            let folder = projects.join(claude_project_folder(&launch));
            fs::create_dir_all(&folder).unwrap();
            let transcript = folder.join("s-1.jsonl");
            fs::write(&transcript, "{}").unwrap();
            assert_eq!(
                claude_project_folder(&launch),
                format!(
                    "{}-06-memory-runs-x-2026-10-29-y",
                    claude_project_folder(home)
                )
            );
            // From a folder below the launch folder: found among its ancestors.
            let deeper = launch.join("work/T04");
            assert_eq!(
                native_transcript(home, "claude", "s-1", Some(&deeper)),
                Some(transcript.clone())
            );
            // Without a hint the scan still finds it.
            assert_eq!(
                native_transcript(home, "claude", "s-1", None),
                Some(transcript)
            );
            // A relative or unrelated hint is no shortcut, and an absent id is none.
            assert!(native_transcript(home, "claude", "s-2", Some(&deeper)).is_none());
            assert!(native_transcript(home, "claude", "s-1", Some(Path::new("rel"))).is_some());
        }

        #[test]
        fn malformed_registry_cannot_partially_grant_or_traverse_session_ids() {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path();
            plant(home, "claude", "chair");
            for seats in [
                json!([{"harness":"claude","session_id":"chair","extra":true}]),
                json!([{"harness":"claude","session_id":"chair"},{"harness":"claude","session_id":"../escape"}]),
                json!([{"harness":"claude","session_id":""}]),
            ] {
                write_registry(home, seats.to_string().as_bytes());
                assert!(listed_transcript(home, "claude", "chair", None).is_none());
            }
            write_registry(home, &vec![b' '; 65537]);
            assert!(listed_transcript(home, "claude", "chair", None).is_none());
        }
    }
}

#[cfg(test)]
mod authored_guard_tests {
    use super::*;
    #[test]
    fn sql_and_runtime_authorship_match_before_candidate_limits() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        for (author, ordinary, native_allowed) in [
            (Some("operator"), false, false),
            (Some("\tOperator\n"), false, false),
            (Some("\u{2003}operator\u{3000}"), false, false),
            (Some(" user "), false, false),
            (Some("Human"), false, false),
            (Some("You"), false, false),
            (Some("assistant"), true, true),
            (Some("\tAgent\n"), true, true),
            (Some("editor"), true, false),
            (None, true, false),
        ] {
            for identity in [
                CallerIdentity::Own,
                CallerIdentity::Worker,
                CallerIdentity::Unknown,
            ] {
                for native in [false, true] {
                    let expected = identity == CallerIdentity::Own
                        || if native { native_allowed } else { ordinary };
                    let sql = format!(
                        "SELECT {} FROM (SELECT ?1 AS author,?2 AS native)",
                        authored_sql(identity, "author", "native")
                    );
                    let selected: bool = db
                        .query_row(&sql, rusqlite::params![author, native], |r| r.get(0))
                        .unwrap();
                    assert_eq!(
                        selected, expected,
                        "{identity:?} {author:?} native={native}"
                    );
                    assert_eq!(authored_passage_allowed(identity, author, native), expected);
                }
            }
        }
    }
}
