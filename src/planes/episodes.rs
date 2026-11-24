//! Source-grounded episode relations, prepared once at checkpoints and read without mutation.
//!
//! A relation links each admitted session to what its recorded tool calls touched, to its time
//! span and to the campaigns it worked in; campaigns link to their status, task and report files.
//! The finite checkpoint builds it from admitted sources only; the prompt path reads its indexes.
use super::transcript::{self, Operation};
use crate::{error::IoContext, Error, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    time::Instant,
};

fn sql(e: rusqlite::Error) -> Error {
    Error::Storage(format!("episode relation: {e}"))
}
fn readonly(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)
}
pub fn relation_path(store: &Path) -> PathBuf {
    store.with_extension("relations.sqlite")
}

/// Layout of the relation file; a reader treats any other layout as absent (today's value).
const LAYOUT: i64 = 4;
/// Largest transcript a checkpoint reads (today's setting).
const MAX_SOURCE: u64 = 512 << 20;
/// Chunk ids kept per session for the prompt path (today's setting).
const SESSION_CHUNKS: usize = 32;
/// Campaign links kept per session (today's setting).
const SESSION_UNITS: usize = 16;
/// Campaign rows a prompt's words may score (today's setting).
const SCORED_ROWS: usize = 2000;
/// Agent excerpts kept per session reference (today's setting).
const REFERENCE_EXCERPTS: usize = 8;
/// Paths kept on a reference's search card (today's setting).
const CARD_PATHS: usize = 64;
/// Reference text rows a prompt's words may reach before sessions are chosen (today's setting).
const REFERENCE_ROWS: i64 = 400;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventContext {
    /// The prompt's calendar day, in the prompt clock's own offset.
    pub date: Option<String>,
    pub project: Option<String>,
    /// The prompt clock's offset; the machine's when the clock named none or was UTC.
    #[serde(default)]
    pub offset_seconds: Option<i32>,
    /// The prompt's own instant (UTC): nothing written after it is offered.
    #[serde(default)]
    pub as_of: Option<String>,
}
impl EventContext {
    /// The native prompt clock and established project are separate from its text.
    pub fn from_event(event: &Value) -> Self {
        let stamp = ["timestamp", "prompt_timestamp", "as_of"]
            .into_iter()
            .filter_map(|k| event.get(k).and_then(Value::as_str))
            .find(|s| {
                s.get(..10)
                    .and_then(crate::query_stores::text::parse_iso)
                    .is_some()
            });
        let offset = stamp
            .and_then(transcript::stamp_offset)
            .filter(|o| !o.is_utc())
            .unwrap_or_else(transcript::machine_offset);
        let project = event
            .get("project")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(crate::query_stores::text::project_key);
        Self {
            date: stamp.and_then(|s| transcript::local_day(s, offset)),
            project,
            offset_seconds: stamp.map(|_| offset.whole_seconds()),
            // A clock with no time of day still bounds what was written: nothing after the end of
            // its day (in the clock's offset) is evidence for it.
            as_of: stamp.and_then(|s| {
                transcript::utc_instant(s).or_else(|| {
                    let day = transcript::local_day(s, offset)?;
                    transcript::day_bounds(&day, offset).map(|(_, end)| end)
                })
            }),
        }
    }
    pub fn resolved_date(&self, prompt: &str) -> Option<String> {
        if let Some(day) = prompt
            .split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_ascii_digit()))
            .find(|word| crate::query_stores::text::parse_iso(word).is_some())
        {
            return Some(day.into());
        }
        let day = crate::query_stores::text::parse_iso(self.date.as_deref()?)?;
        let words: Vec<_> = prompt
            .to_ascii_lowercase()
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_ascii_alphabetic())
                    .trim_end_matches("'s")
                    .to_owned()
            })
            .collect();
        let offset = if words.iter().any(|w| w == "yesterday") {
            1
        } else if words.windows(2).any(|w| w == ["last", "week"]) {
            7
        } else {
            0
        };
        day.checked_sub(time::Duration::days(offset))
            .map(crate::query_stores::text::iso)
    }
    /// The resolved day as UTC instants `[start, end)`, in the prompt clock's offset.
    pub fn resolved_window(&self, prompt: &str) -> Option<(String, String)> {
        let offset = self
            .offset_seconds
            .and_then(|s| time::UtcOffset::from_whole_seconds(s).ok())
            .unwrap_or_else(transcript::machine_offset);
        transcript::day_bounds(&self.resolved_date(prompt)?, offset)
    }
}

/// What a checkpoint built; counts only.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Receipt {
    pub generation: String,
    pub sources: usize,
    pub sessions: usize,
    pub edges: usize,
    pub skipped: usize,
    pub skipped_by_reason: BTreeMap<String, usize>,
    pub sessions_with_edges: usize,
    pub edges_by_operation: BTreeMap<String, usize>,
    pub sessions_with_campaign: usize,
    pub campaign_links_by_way: BTreeMap<String, usize>,
    /// Sessions offered as references (agent text only), and their excerpts.
    pub sessions_with_reference: usize,
    pub reference_excerpts: usize,
    /// Inventoried transcripts that grew since the inventory (running sessions), read as they stand.
    pub read_as_grown: usize,
}

/// An admitted transcript: by the content hashes its passages carry, or by the words store's own
/// inventory stamp when none of its turns became a passage.
#[derive(Debug, Default)]
struct Source {
    session: Option<String>,
    digests: BTreeSet<String>,
    stamp: Option<String>,
}

/// A past session as a reference: where to reopen it and what its agent wrote.
#[derive(Debug)]
struct Reference {
    kind: &'static str,
    source: String,
    digest: String,
    excerpts: Vec<transcript::Excerpt>,
    card: BTreeSet<String>,
}

/// The harness a words-store inventory stamp names (`reader-vN:<Kind>:...`), if a native one.
fn stamp_kind(stamp: &str) -> Option<&'static str> {
    match stamp.split(':').nth(1)? {
        "Claude" => Some("claude"),
        "Codex" => Some("codex"),
        _ => None,
    }
}

/// Whether a file is still exactly as the inventory stamped it (size, modified and changed clocks).
fn stamp_matches(stamp: &str, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let now = [
        meta.len().to_string(),
        meta.mtime().to_string(),
        meta.mtime_nsec().to_string(),
        meta.ctime().to_string(),
        meta.ctime_nsec().to_string(),
    ];
    let parts: Vec<&str> = stamp.split(':').collect();
    parts.len() >= 7 && parts[2..7] == now.iter().map(String::as_str).collect::<Vec<_>>()[..]
}

/// The session name a native reader gives a transcript that records none (its file name).
fn fallback_session(path: &Path, kind: &str) -> String {
    let stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    if kind == "claude" {
        format!("claude:{stem}")
    } else {
        format!(
            "codex:{}",
            stem.get(stem.len().saturating_sub(36)..).unwrap_or(stem)
        )
    }
}

#[derive(Clone, Debug)]
struct Edge {
    session: String,
    path: String,
    operation: Operation,
    locator: String,
    at: Option<String>,
}

#[derive(Debug, Default)]
struct Session {
    subject: String,
    first: Option<String>,
    last: Option<String>,
    chunks: Vec<String>,
}
impl Session {
    fn span(&mut self, first: Option<&String>, last: Option<&String>) {
        if let Some(at) = first {
            if self.first.as_ref().is_none_or(|d| at < d) {
                self.first = Some(at.clone());
            }
        }
        if let Some(at) = last {
            if self.last.as_ref().is_none_or(|d| at > d) {
                self.last = Some(at.clone());
            }
        }
    }
}

type CampaignRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
);

/// The campaign folder a passage path sits in, by its unit key (`<project>/<campaign>`).
fn campaign_root(unit: &str, path: &str) -> Option<PathBuf> {
    if unit.is_empty() {
        return None;
    }
    let marker = format!("/{unit}/");
    if let Some(at) = path.find(&marker) {
        return Some(PathBuf::from(&path[..at + 1 + unit.len()]));
    }
    path.ends_with(&format!("/{unit}"))
        .then(|| PathBuf::from(path))
}

/// The namespace manifest's retired roots (`retired_roots`: old folder to its successor, or
/// none), beside the project root. No manifest, no table.
pub fn retired_roots(project_root: &Path) -> Vec<(PathBuf, Option<PathBuf>)> {
    let Ok(bytes) = std::fs::read(project_root.join("ovrin.build.json")) else {
        return Vec::new();
    };
    let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    let single = |name: &str| {
        let path = Path::new(name);
        (path.components().count() == 1
            && matches!(
                path.components().next(),
                Some(std::path::Component::Normal(_))
            ))
        .then(|| project_root.join(path))
    };
    manifest
        .get("retired_roots")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(old, new)| {
            let old = single(old)?;
            match new {
                Value::Null => Some((old, None)),
                Value::String(new) => Some((old, Some(single(new)?))),
                _ => None,
            }
        })
        .collect()
}

/// Publish a generation-bound relation beside an admitted light store. No discovery of new roots:
/// sources are the store's own admitted transcripts, verified against their admitted hashes.
pub fn checkpoint(
    store: &Path,
    campaigns: Option<&Path>,
    working: Option<&Path>,
    project_root: &Path,
) -> Result<Receipt> {
    if !project_root.is_absolute() {
        return Err(Error::InvalidInput(
            "episode project root must be absolute".into(),
        ));
    }
    let absolute = |path: &str| {
        if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            project_root.join(path)
        }
        .display()
        .to_string()
    };
    let db = readonly(store)?;
    db.execute_batch("BEGIN").map_err(sql)?;
    let generation: String = db
        .query_row(
            "SELECT generation FROM query_revision WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let mut statement = db
        .prepare("SELECT metadata FROM chunks ORDER BY id")
        .map_err(sql)?;
    let rows = statement
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?;
    let mut admitted = HashSet::new();
    let mut aliases = BTreeMap::new();
    let mut sources: BTreeMap<String, Source> = BTreeMap::new();
    let mut sessions: BTreeMap<String, Session> = BTreeMap::new();
    for row in rows {
        let chunk: crate::types::Chunk = serde_json::from_str(&row.map_err(sql)?)?;
        let file = absolute(&chunk.file_path);
        admitted.insert(file.clone());
        aliases.insert(file, chunk.file_path.clone());
        if let Some(reference) = &chunk.source_reference {
            let source = absolute(&reference.admitted_path);
            admitted.insert(source.clone());
            aliases.insert(source, chunk.file_path.clone());
        }
        let Some(session) = chunk.session_id.clone() else {
            continue;
        };
        let entry = sessions.entry(session.clone()).or_default();
        if entry.subject.len() < 8192 {
            entry.subject.push(' ');
            entry.subject.push_str(
                chunk
                    .metadata
                    .get("project")
                    .map(String::as_str)
                    .unwrap_or_default(),
            );
        }
        if entry.chunks.len() < SESSION_CHUNKS {
            entry.chunks.push(chunk.id.clone());
        }
        if let Some(reference) = chunk.source_reference {
            if reference.source_kind == crate::types::SourceKind::NativeChat {
                let source = sources
                    .entry(absolute(&reference.admitted_path))
                    .or_default();
                source.session.get_or_insert(session);
                source.digests.insert(reference.admitted_blake3);
            }
        }
    }
    drop(statement);
    // Every native transcript the words store inventoried, whether or not any of its turns became
    // a passage: each is offered as a reference with its agent's words only.
    let inventory: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='native_sources')",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if inventory {
        let mut query = db
            .prepare("SELECT path,stamp FROM native_sources ORDER BY path")
            .map_err(sql)?;
        for row in query
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sql)?
        {
            let (path, stamp) = row.map_err(sql)?;
            if stamp_kind(&stamp).is_some() && Path::new(&path).is_absolute() {
                sources.entry(path).or_default().stamp = Some(stamp);
            }
        }
    }
    let mut working_generation = None;
    if let Some(working) = working.filter(|path| *path != store) {
        let working_db = readonly(working)?;
        working_db.execute_batch("BEGIN").map_err(sql)?;
        working_generation = Some(
            working_db
                .query_row(
                    "SELECT generation FROM query_revision WHERE singleton=1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .map_err(sql)?,
        );
        let mut query = working_db
            .prepare("SELECT metadata FROM chunks")
            .map_err(sql)?;
        for row in query
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(sql)?
        {
            let chunk: crate::types::Chunk = serde_json::from_str(&row.map_err(sql)?)?;
            let file = absolute(&chunk.file_path);
            admitted.insert(file.clone());
            aliases.insert(file, chunk.file_path.clone());
            if let Some(reference) = chunk.source_reference {
                let source = absolute(&reference.admitted_path);
                admitted.insert(source.clone());
                aliases.insert(source, chunk.file_path);
            }
        }
    }
    // Campaign folders and their admitted files, from the campaign store's own links.
    let mut roots: HashMap<PathBuf, String> = HashMap::new();
    let mut campaign_rows: Vec<CampaignRow> = Vec::new();
    if let Some(folder) = campaigns {
        if let Ok(campaign_db) = readonly(&folder.join("campaigns.sqlite")) {
            let mut query = campaign_db.prepare("SELECT unit,projects,date,date_end,kind,path,text,locator,category FROM passages ORDER BY id").map_err(sql)?;
            let rows = query
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                })
                .map_err(sql)?;
            for row in rows {
                let row: CampaignRow = row.map_err(sql)?;
                if let Some(root) = campaign_root(&row.0, &row.5) {
                    roots.entry(root).or_insert_with(|| row.0.clone());
                }
                if admitted.contains(&row.5) {
                    campaign_rows.push(row);
                }
            }
        }
    }
    let unit_of = |path: &Path| path.ancestors().find_map(|a| roots.get(a)).cloned();
    let retired = retired_roots(project_root);
    let mut receipt = Receipt {
        sources: sources.len(),
        ..Default::default()
    };
    fn skip(receipt: &mut Receipt, reason: &str) {
        receipt.skipped += 1;
        *receipt.skipped_by_reason.entry(reason.into()).or_default() += 1;
    }
    let mut edges = Vec::new();
    let mut links: BTreeMap<(String, String), BTreeMap<&'static str, usize>> = BTreeMap::new();
    let mut references: BTreeMap<String, Reference> = BTreeMap::new();
    for (source, admission) in &sources {
        let path = Path::new(source);
        let Ok(meta) = std::fs::metadata(path) else {
            skip(&mut receipt, "missing");
            continue;
        };
        if !meta.is_file() {
            skip(&mut receipt, "missing");
            continue;
        }
        if meta.len() > MAX_SOURCE {
            skip(&mut receipt, "over size limit");
            continue;
        }
        let stamped = admission
            .stamp
            .as_deref()
            .filter(|stamp| stamp_matches(stamp, &meta));
        // A session's transcript only grows while the session runs: an inventoried transcript
        // that grew since the inventory is the same admitted source, read as it now stands (its
        // digest is of the bytes read). Without this every running session, the long ones
        // above all, was dropped at every checkpoint.
        let grown = admission.stamp.is_some() && stamped.is_none();
        if admission.digests.is_empty() && stamped.is_none() && !grown {
            skip(&mut receipt, "changed since admitted");
            continue;
        }
        let Ok(file) = std::fs::File::open(path) else {
            skip(&mut receipt, "unreadable");
            continue;
        };
        // The bytes parsed are the bytes hashed; a changed transcript adds nothing until the
        // next checkpoint admits it again.
        let mut hasher = blake3::Hasher::new();
        let Ok(activity) = transcript::read(BufReader::new(file.take(MAX_SOURCE + 1)), |b| {
            hasher.update(b);
        }) else {
            skip(&mut receipt, "unreadable");
            continue;
        };
        let digest = hasher.finalize().to_hex().to_string();
        // A stamped transcript must still carry its stamp after the read: unchanged throughout.
        let unchanged = stamped.is_some_and(|stamp| {
            std::fs::metadata(path).is_ok_and(|after| stamp_matches(stamp, &after))
        });
        if !admission.digests.contains(&digest) && !unchanged {
            if admission.stamp.is_none() {
                skip(&mut receipt, "changed since admitted");
                continue;
            }
            receipt.read_as_grown += 1;
        }
        // The harness: from the inventory stamp, else from the session id the transcript records.
        let harness = |named: &str| {
            ["claude", "codex"]
                .into_iter()
                .find(|k| named.starts_with(&format!("{k}:")))
        };
        let kind = admission
            .stamp
            .as_deref()
            .and_then(stamp_kind)
            .or_else(|| admission.session.as_deref().and_then(harness))
            .or_else(|| activity.session.as_deref().and_then(harness));
        let Some(session) = admission
            .session
            .clone()
            .or_else(|| activity.session.clone())
            .or_else(|| kind.map(|kind| fallback_session(path, kind)))
        else {
            skip(&mut receipt, "unknown harness");
            continue;
        };
        let session = &session;
        sessions
            .entry(session.clone())
            .or_default()
            .span(activity.first.as_ref(), activity.last.as_ref());
        let mut unnamed = Reference {
            kind: "",
            source: String::new(),
            digest: String::new(),
            excerpts: Vec::new(),
            card: BTreeSet::new(),
        };
        let reference = match kind {
            Some(kind) => references
                .entry(session.clone())
                .or_insert_with(|| Reference {
                    kind,
                    source: source.clone(),
                    digest: digest.clone(),
                    excerpts: Vec::new(),
                    card: BTreeSet::new(),
                }),
            // A transcript whose harness is unknown has no reopen command: no reference.
            None => &mut unnamed,
        };
        // A session's own transcript is its reference; a sub-agent's file adds what it touched.
        let own = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| session.ends_with(stem));
        if own && reference.source != *source {
            reference.source = source.clone();
            reference.digest = digest.clone();
        }
        for excerpt in &activity.excerpts {
            if reference.excerpts.len() == REFERENCE_EXCERPTS {
                break;
            }
            reference.excerpts.push(transcript::Excerpt {
                text: crate::source_readers::mask(&excerpt.text),
                ..excerpt.clone()
            });
        }
        let mut link = |way: &'static str, path: &Path| {
            if let Some(unit) = unit_of(path) {
                *links
                    .entry((session.clone(), unit))
                    .or_default()
                    .entry(way)
                    .or_default() += 1;
            }
        };
        // Paths recorded before the namespace moved are read at their present place.
        for dir in &activity.cwds {
            if let Some(dir) = transcript::rebase(dir, &retired) {
                link("cwd", &dir);
            }
        }
        for named in &activity.named {
            if let Some(named) = transcript::rebase(named, &retired) {
                link("handover", &named);
            }
        }
        let mut card = |path: &Path| {
            if reference.card.len() < CARD_PATHS {
                reference.card.insert(path.display().to_string());
            }
        };
        for dir in &activity.cwds {
            if let Some(dir) = transcript::rebase(dir, &retired) {
                card(&dir);
            }
        }
        for touch in activity.touches {
            let Some(current) = transcript::rebase(&touch.path, &retired) else {
                continue;
            };
            card(&current);
            link("touched", &current);
            // Edges point only to already admitted file identities, never widen the index.
            let path = current.display().to_string();
            if admitted.contains(&path) {
                edges.push(Edge {
                    session: session.clone(),
                    path,
                    operation: touch.operation,
                    locator: format!("line:{}", touch.line),
                    at: touch.at,
                });
            }
        }
    }
    receipt.sessions = sessions.len();
    let out = relation_path(store);
    let temporary = out.with_extension(format!("sqlite.{}.new", uuid::Uuid::new_v4()));
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .at(&temporary)?;
    let mut relation = Connection::open(&temporary).map_err(sql)?;
    let tx = relation.transaction().map_err(sql)?;
    tx.execute_batch(
        "CREATE TABLE meta(generation TEXT NOT NULL, working_generation TEXT);
        CREATE TABLE layout(version INTEGER NOT NULL);
        CREATE TABLE files(path TEXT PRIMARY KEY, file_path TEXT NOT NULL);
        CREATE INDEX files_file_path ON files(file_path);
        CREATE TABLE sessions(id TEXT PRIMARY KEY, subject TEXT, first TEXT, last TEXT);
        CREATE TABLE session_chunks(session TEXT NOT NULL, position INTEGER NOT NULL, chunk_id TEXT NOT NULL, PRIMARY KEY(session,position));
        CREATE TABLE edges(session TEXT NOT NULL, path TEXT NOT NULL, operation TEXT NOT NULL, weight INTEGER NOT NULL, locator TEXT NOT NULL, at TEXT);
        CREATE INDEX edges_session ON edges(session, weight DESC, at DESC);
        CREATE INDEX edges_path ON edges(path, weight DESC, at DESC);
        CREATE TABLE campaigns(unit TEXT, project TEXT, first TEXT, last TEXT, kind TEXT, path TEXT, body TEXT, locator TEXT, verdict TEXT);
        CREATE INDEX campaigns_unit ON campaigns(unit);
        CREATE INDEX campaigns_path ON campaigns(path);
        CREATE VIRTUAL TABLE campaigns_fts USING fts5(body, content='campaigns', content_rowid='rowid');
        CREATE TABLE campaign_projects(project TEXT NOT NULL, row INTEGER NOT NULL);
        CREATE INDEX campaign_projects_project ON campaign_projects(project);
        CREATE TABLE campaign_roots(unit TEXT NOT NULL, root TEXT PRIMARY KEY);
        CREATE TABLE session_campaign(session TEXT NOT NULL, unit TEXT NOT NULL, via TEXT NOT NULL, weight INTEGER NOT NULL);
        CREATE INDEX session_campaign_session ON session_campaign(session, weight DESC);
        CREATE INDEX session_campaign_unit ON session_campaign(unit, weight DESC);
        CREATE TABLE named_files(path TEXT PRIMARY KEY, file_path TEXT NOT NULL, name TEXT NOT NULL);
        CREATE INDEX named_files_name ON named_files(name);
        CREATE VIRTUAL TABLE named_fts USING fts5(file_path, content='named_files', content_rowid='rowid');
        CREATE TABLE refs(session TEXT PRIMARY KEY, kind TEXT NOT NULL, source TEXT NOT NULL, digest TEXT NOT NULL);
        CREATE TABLE ref_text(session TEXT NOT NULL, part INTEGER NOT NULL, line INTEGER, at TEXT, body TEXT NOT NULL, PRIMARY KEY(session, part));
        CREATE VIRTUAL TABLE ref_fts USING fts5(body, content='ref_text', content_rowid='rowid');",
    )
    .map_err(sql)?;
    tx.execute(
        "INSERT INTO meta VALUES(?1,?2)",
        params![generation, working_generation],
    )
    .map_err(sql)?;
    tx.execute("INSERT INTO layout VALUES(?1)", [LAYOUT])
        .map_err(sql)?;
    {
        let mut insert = tx.prepare("INSERT INTO files VALUES(?1,?2)").map_err(sql)?;
        for (path, file_path) in &aliases {
            insert.execute(params![path, file_path]).map_err(sql)?;
        }
        // Admitted files by the words of their paths (project, campaign, folder and file names);
        // native session locators are not files.
        let mut insert = tx
            .prepare("INSERT INTO named_files VALUES(?1,?2,?3)")
            .map_err(sql)?;
        for (path, file_path) in &aliases {
            if !file_path.contains(".jsonl") && !file_path.contains('#') {
                let name = base_name(file_path);
                insert
                    .execute(params![path, file_path, name])
                    .map_err(sql)?;
            }
        }
        let mut insert = tx
            .prepare("INSERT INTO sessions VALUES(?1,?2,?3,?4)")
            .map_err(sql)?;
        let mut chunk = tx
            .prepare("INSERT INTO session_chunks VALUES(?1,?2,?3)")
            .map_err(sql)?;
        for (id, session) in &sessions {
            insert
                .execute(params![id, session.subject, session.first, session.last])
                .map_err(sql)?;
            for (position, chunk_id) in session.chunks.iter().enumerate() {
                chunk
                    .execute(params![id, position as i64, chunk_id])
                    .map_err(sql)?;
            }
        }
        let mut insert = tx
            .prepare("INSERT INTO edges VALUES(?1,?2,?3,?4,?5,?6)")
            .map_err(sql)?;
        let mut with_edges = HashSet::new();
        for edge in &edges {
            insert
                .execute(params![
                    edge.session,
                    edge.path,
                    edge.operation.as_str(),
                    edge.operation.weight(),
                    edge.locator,
                    edge.at
                ])
                .map_err(sql)?;
            with_edges.insert(edge.session.as_str());
            *receipt
                .edges_by_operation
                .entry(edge.operation.as_str().into())
                .or_default() += 1;
        }
        receipt.edges = edges.len();
        receipt.sessions_with_edges = with_edges.len();
        let mut insert = tx
            .prepare("INSERT INTO campaigns VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)")
            .map_err(sql)?;
        let mut project = tx
            .prepare("INSERT INTO campaign_projects VALUES(?1,?2)")
            .map_err(sql)?;
        for (unit, projects, first, last, kind, path, body, locator, verdict) in &campaign_rows {
            insert
                .execute(params![
                    unit, projects, first, last, kind, path, body, locator, verdict
                ])
                .map_err(sql)?;
            let row = tx.last_insert_rowid();
            for name in projects.split(',').filter(|p| !p.is_empty()) {
                project.execute(params![name, row]).map_err(sql)?;
            }
        }
        let mut insert = tx
            .prepare("INSERT INTO campaign_roots VALUES(?1,?2)")
            .map_err(sql)?;
        for (root, unit) in &roots {
            insert
                .execute(params![unit, root.display().to_string()])
                .map_err(sql)?;
        }
        // References: part 0 is the search card (campaigns, working folders and touched paths;
        // never shown), the rest are the agent's own messages.
        let mut units_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (session, unit) in links.keys() {
            units_of.entry(session).or_default().push(unit);
        }
        let mut insert = tx
            .prepare("INSERT INTO refs VALUES(?1,?2,?3,?4)")
            .map_err(sql)?;
        let mut text = tx
            .prepare("INSERT INTO ref_text VALUES(?1,?2,?3,?4,?5)")
            .map_err(sql)?;
        for (session, reference) in &references {
            insert
                .execute(params![
                    session,
                    reference.kind,
                    reference.source,
                    reference.digest
                ])
                .map_err(sql)?;
            let card: Vec<&str> = units_of
                .get(session.as_str())
                .into_iter()
                .flatten()
                .copied()
                .chain(reference.card.iter().map(String::as_str))
                .collect();
            text.execute(params![
                session,
                0,
                None::<i64>,
                None::<String>,
                card.join(" ")
            ])
            .map_err(sql)?;
            for (part, excerpt) in reference.excerpts.iter().enumerate() {
                text.execute(params![
                    session,
                    part as i64 + 1,
                    excerpt.line as i64,
                    excerpt.at,
                    excerpt.text
                ])
                .map_err(sql)?;
            }
            receipt.reference_excerpts += reference.excerpts.len();
        }
        receipt.sessions_with_reference = references.len();
        let mut per_session: BTreeMap<&str, Vec<(usize, &str, String)>> = BTreeMap::new();
        for ((session, unit), ways) in &links {
            let weight = ways.values().sum();
            let via = ways.keys().copied().collect::<Vec<_>>().join(",");
            per_session
                .entry(session)
                .or_default()
                .push((weight, unit, via));
            for way in ways.keys() {
                *receipt
                    .campaign_links_by_way
                    .entry((*way).into())
                    .or_default() += 1;
            }
        }
        receipt.sessions_with_campaign = per_session.len();
        let mut insert = tx
            .prepare("INSERT INTO session_campaign VALUES(?1,?2,?3,?4)")
            .map_err(sql)?;
        for (session, mut units) in per_session {
            units.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
            for (weight, unit, via) in units.into_iter().take(SESSION_UNITS) {
                insert
                    .execute(params![session, unit, via, weight as i64])
                    .map_err(sql)?;
            }
        }
    }
    tx.execute_batch(
        "INSERT INTO campaigns_fts(campaigns_fts) VALUES('rebuild');
        INSERT INTO ref_fts(ref_fts) VALUES('rebuild');
        INSERT INTO named_fts(named_fts) VALUES('rebuild');",
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    drop(relation);
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).at(&temporary)?;
    std::fs::rename(&temporary, &out).at(&out)?;
    receipt.generation = generation;
    Ok(receipt)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Current,
    Session,
    Union,
    EventTime,
    ProjectVerdict,
}
impl Route {
    pub fn from_environment() -> Self {
        match std::env::var("LORENGINE_HOOK_ROUTE").as_deref() {
            Ok("session") => Self::Session,
            Ok("union") => Self::Union,
            Ok("event-time") => Self::EventTime,
            Ok("project-verdict") => Self::ProjectVerdict,
            _ => Self::Current,
        }
    }
}

/// Whether a campaign the prompt selects also offers the sessions that worked in it
/// (`LORENGINE_HOOK_CAMPAIGN_SESSIONS=0` turns it off for measurement; on by default).
fn campaign_sessions() -> bool {
    std::env::var("LORENGINE_HOOK_CAMPAIGN_SESSIONS").as_deref() != Ok("0")
}

pub struct RouteRequest {
    pub route: Route,
    pub identity: crate::source_readers::CallerIdentity,
}
impl From<Route> for RouteRequest {
    fn from(route: Route) -> Self {
        Self {
            route,
            identity: crate::source_readers::CallerIdentity::Own,
        }
    }
}

/// An insertion-ordered set: what is found first is kept first when a bound truncates.
#[derive(Default)]
struct Ordered {
    list: Vec<String>,
    seen: HashSet<String>,
}
impl Ordered {
    fn push(&mut self, value: String) {
        if self.seen.insert(value.clone()) {
            self.list.push(value);
        }
    }
    fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.list.retain(|v| keep(v));
        self.seen = self.list.iter().cloned().collect();
    }
}

/// Round-robin over ordered lists, without repeats, up to `cap` values.
fn interleave(lists: &[&Ordered], cap: usize) -> Vec<String> {
    let mut out = Ordered::default();
    let longest = lists.iter().map(|l| l.list.len()).max().unwrap_or(0);
    for at in 0..longest {
        for list in lists {
            if let Some(value) = list.list.get(at) {
                out.push(value.clone());
                if out.list.len() == cap {
                    return out.list;
                }
            }
        }
    }
    out.list
}

fn layout_current(relation: &Connection) -> Result<bool> {
    let has: bool = relation
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='layout')",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if !has {
        return Ok(false);
    }
    let version: Option<i64> = relation
        .query_row("SELECT version FROM layout", [], |r| r.get(0))
        .optional()
        .map_err(sql)?;
    Ok(version == Some(LAYOUT))
}

/// An FTS5 query matching any of the words as a prefix; quoting is FTS5's own, never SQL.
fn any_word(words: &[String]) -> Option<String> {
    // Each word by its stem when the stem is still a word's worth ("evaluation" reaches
    // "evaluate" as "evaluat*").
    let terms: Vec<String> = words
        .iter()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| {
            let stem = crate::subject::stem(w);
            let prefix = if stem.chars().count() >= 4 && w.starts_with(&stem) {
                stem
            } else {
                w.clone()
            };
            format!("\"{}\"*", prefix.replace('"', "\"\""))
        })
        .collect();
    (!terms.is_empty()).then(|| terms.join(" OR "))
}

/// Expand existing subject seeds through the checkpoint relation. Absent/stale relations add nothing.
/// The fixed caps are shared by every experimental route; no source file is read on this path,
/// and every lookup is an index read.
pub fn candidates(
    store: &Path,
    generation: &str,
    seeds: &[crate::types::Chunk],
    prompt: &str,
    context: &EventContext,
    request: impl Into<RouteRequest>,
    working: Option<&Path>,
) -> Result<Vec<(crate::types::Chunk, bool)>> {
    let RouteRequest { route, identity } = request.into();
    let authored_guard = crate::source_readers::chunk_sql(identity, "c");
    if route == Route::Current {
        return Ok(Vec::new());
    }
    let relation_file = relation_path(store);
    if !relation_file.is_file() {
        return Ok(Vec::new());
    }
    let relation = readonly(&relation_file)?;
    relation.execute_batch("BEGIN").map_err(sql)?;
    if !layout_current(&relation)? {
        return Ok(Vec::new());
    }
    let actual: String = relation
        .query_row("SELECT generation FROM meta", [], |r| r.get(0))
        .map_err(sql)?;
    if actual != generation {
        return Ok(Vec::new());
    }
    let date = context.resolved_date(prompt);
    let window = if route == Route::EventTime {
        context.resolved_window(prompt)
    } else {
        None
    };
    // Each source of evidence keeps its own list; the bounded lists are merged fairly so that
    // no one source crowds out the others.
    let mut seed_sessions = Ordered::default();
    let mut seed_paths = Ordered::default();
    for seed in seeds.iter().take(64) {
        if !crate::source_readers::chunk_allowed(identity, seed) {
            continue;
        }
        if let Some(id) = &seed.session_id {
            seed_sessions.push(id.clone());
        }
        seed_paths.push(seed.file_path.clone());
    }
    let (start, end) = window.clone().unzip();
    let mut units_of_session = relation
        .prepare_cached(
            "SELECT unit FROM session_campaign WHERE session=?1 ORDER BY weight DESC, unit LIMIT 4",
        )
        .map_err(sql)?;
    let mut unit_paths = relation
        .prepare_cached("SELECT DISTINCT path FROM campaigns WHERE unit=?1 ORDER BY path LIMIT 24")
        .map_err(sql)?;
    // Busiest first, then latest; on the event-time route only sessions active that day.
    let mut unit_sessions = relation
        .prepare_cached("SELECT sc.session FROM session_campaign sc JOIN sessions s ON s.id=sc.session WHERE sc.unit=?1 AND (?2 IS NULL OR (s.first<?3 AND s.last>=?2)) ORDER BY sc.weight DESC, s.last DESC, sc.session LIMIT 4")
        .map_err(sql)?;
    let mut path_sessions = relation
        .prepare_cached("SELECT session FROM edges WHERE path IN (SELECT path FROM files WHERE file_path=?1 UNION SELECT ?1) ORDER BY weight DESC, at DESC, session LIMIT 32")
        .map_err(sql)?;
    let mut linked = Ordered::default();
    let mut matched = Ordered::default();
    let mut unit_files = Ordered::default();
    let mut episode_sessions = Ordered::default();
    let mut file_sessions = Ordered::default();
    let words: Vec<String> = crate::subject::subject_words(prompt)
        .into_iter()
        .map(|(_, word)| word)
        .collect();
    // Sessions whose agent wrote, or whose work touched, what the prompt's words name: offered as
    // references, so a session none of whose turns are his words is still found.
    let mut reference_sessions = Ordered::default();
    if let Some(query) = any_word(&words) {
        let mut found = relation
            .prepare_cached("SELECT t.session FROM ref_fts JOIN ref_text t ON t.rowid=ref_fts.rowid WHERE ref_fts MATCH ?1 ORDER BY ref_fts.rank LIMIT ?2")
            .map_err(sql)?;
        for row in found
            .query_map(params![query, REFERENCE_ROWS], |r| r.get::<_, String>(0))
            .map_err(sql)?
        {
            reference_sessions.push(row.map_err(sql)?);
            if reference_sessions.list.len() == 16 {
                break;
            }
        }
    }
    // Files whose path names what the prompt names (a project, campaign, folder or file, however
    // loosely), and the campaigns they sit in. `LORENGINE_HOOK_PATHS=0` turns this off.
    let mut named = Ordered::default();
    let mut named_units = Ordered::default();
    if crate::subject::setting("PATHS", 1.0) > 0.0 {
        if let Some(query) = any_word(&words) {
            let mut found = relation
                .prepare_cached("SELECT n.path FROM named_fts JOIN named_files n ON n.rowid=named_fts.rowid WHERE named_fts MATCH ?1 ORDER BY named_fts.rank LIMIT 64")
                .map_err(sql)?;
            for row in found
                .query_map([query], |r| r.get::<_, String>(0))
                .map_err(sql)?
            {
                named.push(row.map_err(sql)?);
            }
        }
        let mut unit_at = relation
            .prepare_cached("SELECT unit FROM campaign_roots WHERE root=?1")
            .map_err(sql)?;
        for path in named.list.iter().take(8) {
            for folder in Path::new(path).ancestors().skip(1) {
                if let Some(unit) = unit_at
                    .query_row([folder.display().to_string()], |r| r.get::<_, String>(0))
                    .optional()
                    .map_err(sql)?
                {
                    named_units.push(unit);
                    break;
                }
            }
        }
    }
    if route != Route::Session {
        // The seeds' sessions lead to their campaigns' files.
        for session in seed_sessions.list.iter().take(16) {
            let units: Vec<String> = units_of_session
                .query_map([session], |r| r.get(0))
                .map_err(sql)?
                .collect::<std::result::Result<_, _>>()
                .map_err(sql)?;
            for unit in units {
                for row in unit_paths
                    .query_map([&unit], |r| r.get::<_, String>(0))
                    .map_err(sql)?
                {
                    linked.push(row.map_err(sql)?);
                }
            }
        }
        // Only rows the prompt's words or project reach are scored, through the indexes.
        let mut rows: BTreeSet<i64> = BTreeSet::new();
        if let Some(query) = any_word(&words) {
            let mut found = relation
                .prepare_cached(
                    "SELECT rowid FROM campaigns_fts WHERE campaigns_fts MATCH ?1 ORDER BY rank LIMIT ?2",
                )
                .map_err(sql)?;
            for row in found
                .query_map(params![query, SCORED_ROWS as i64], |r| r.get::<_, i64>(0))
                .map_err(sql)?
            {
                rows.insert(row.map_err(sql)?);
            }
        }
        if route == Route::ProjectVerdict {
            let mut by_project = relation
                .prepare_cached("SELECT row FROM campaign_projects WHERE project=?1 LIMIT ?2")
                .map_err(sql)?;
            let names: BTreeSet<&str> = context
                .project
                .as_deref()
                .into_iter()
                .chain(words.iter().map(String::as_str))
                .collect();
            for name in names {
                for row in by_project
                    .query_map(params![name, SCORED_ROWS as i64], |r| r.get::<_, i64>(0))
                    .map_err(sql)?
                {
                    rows.insert(row.map_err(sql)?);
                }
            }
        }
        let mut read_row = relation
            .prepare_cached("SELECT unit,project,first,last,kind,path,body,verdict FROM campaigns WHERE rowid=?1")
            .map_err(sql)?;
        let mut scored = Vec::new();
        for rowid in rows {
            let Some((unit, project, first, last, kind, path, body, verdict)) = read_row
                .query_row([rowid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                })
                .optional()
                .map_err(sql)?
            else {
                continue;
            };
            if route == Route::EventTime {
                if let Some(day) = date.as_deref() {
                    if first.as_deref().is_none_or(|d| d > day)
                        || last.as_deref().is_some_and(|d| d < day)
                    {
                        continue;
                    }
                }
            }
            let body = body.to_ascii_lowercase();
            let score = words.iter().filter(|w| body.contains(w.as_str())).count();
            let project_match = project.split(',').filter(|p| !p.is_empty()).any(|p| {
                context.project.as_deref() == Some(p) || words.iter().any(|word| word == p)
            });
            let score = score
                + if route == Route::ProjectVerdict {
                    usize::from(project_match) * 4
                        + usize::from(
                            kind == "campaign" && words.iter().any(|word| verdict.contains(word)),
                        ) * 2
                        + usize::from(
                            date.as_deref().is_some_and(|d| {
                                first.as_deref().is_some_and(|f| f <= d)
                                    && last.as_deref().is_none_or(|l| l >= d)
                            }) && (project_match || score > 0),
                        ) * 2
                } else {
                    0
                };
            if score > 0 {
                scored.push((score, unit, path));
            }
        }
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut by_passage = Ordered::default();
        for (_, unit, _) in &scored {
            if by_passage.list.len() == 8 {
                break;
            }
            by_passage.push(unit.clone());
        }
        // Campaigns reached by their passages and by their paths' names, fairly.
        let mut selected = Ordered::default();
        for unit in interleave(&[&by_passage, &named_units], 8) {
            selected.push(unit);
        }
        // The passages that matched come first, then the rest of each selected campaign.
        for (_, unit, path) in &scored {
            if selected.seen.contains(unit) {
                matched.push(path.clone());
            }
        }
        for unit in &selected.list {
            for row in unit_paths
                .query_map([unit], |r| r.get::<_, String>(0))
                .map_err(sql)?
            {
                unit_files.push(row.map_err(sql)?);
            }
            // The episode: the sessions that worked in the campaign the prompt names.
            if campaign_sessions() {
                for row in unit_sessions
                    .query_map(params![unit, start, end], |r| r.get::<_, String>(0))
                    .map_err(sql)?
                {
                    episode_sessions.push(row.map_err(sql)?);
                }
            }
        }
        // Who worked on the files reached so far: the strongest touch first, then the latest.
        for path in interleave(&[&matched, &named, &unit_files, &seed_paths], 128) {
            let mut kept = 0;
            for row in path_sessions
                .query_map([&path], |r| r.get::<_, String>(0))
                .map_err(sql)?
            {
                let session = row.map_err(sql)?;
                if !file_sessions.seen.contains(&session) {
                    file_sessions.push(session);
                    kept += 1;
                }
                if kept == 8 {
                    break;
                }
            }
        }
    }
    let mut sessions = Ordered::default();
    for session in interleave(
        &[
            &episode_sessions,
            &seed_sessions,
            &reference_sessions,
            &file_sessions,
        ],
        64,
    ) {
        sessions.push(session);
    }
    if let (Some(start), Some(end)) = (&start, &end) {
        let mut overlaps = relation
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND first<?3 AND last>=?2)",
            )
            .map_err(sql)?;
        let mut kept = HashSet::new();
        for session in &sessions.list {
            let yes: bool = overlaps
                .query_row(params![session, start, end], |r| r.get(0))
                .map_err(sql)?;
            if yes {
                kept.insert(session.clone());
            }
        }
        sessions.retain(|s| kept.contains(s));
    }
    sessions.list.truncate(16);
    // What the episode's sessions touched: changes first, then reads, then the latest.
    let mut session_files = Ordered::default();
    {
        let mut session_paths = relation
            .prepare_cached("SELECT path,at FROM edges WHERE session=?1 ORDER BY weight DESC, at DESC, path LIMIT 64")
            .map_err(sql)?;
        for session in &sessions.list {
            let mut kept = 0;
            for row in session_paths
                .query_map([session], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .map_err(sql)?
            {
                let (path, at) = row.map_err(sql)?;
                if let (Some(start), Some(end)) = (&start, &end) {
                    if at.as_ref().is_none_or(|a| a < start || a >= end) {
                        continue;
                    }
                }
                if !session_files.seen.contains(&path) {
                    session_files.push(path);
                    kept += 1;
                }
                if kept == 32 {
                    break;
                }
            }
        }
    }
    if route == Route::Session {
        // Session-first: the seeds' own files are already candidates.
        seed_paths = Ordered::default();
        named = Ordered::default();
    }
    let mut paths = Ordered::default();
    for path in interleave(
        &[
            &matched,
            &named,
            &session_files,
            &unit_files,
            &linked,
            &seed_paths,
        ],
        256,
    ) {
        paths.push(path);
    }
    if let (Some(day), Some(start), Some(end)) = (date.as_deref(), &start, &end) {
        let mut on_day = relation
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM edges WHERE path IN (SELECT path FROM files WHERE file_path=?1 UNION SELECT ?1) AND at>=?2 AND at<?3) OR EXISTS(SELECT 1 FROM campaigns WHERE path IN (SELECT path FROM files WHERE file_path=?1 UNION SELECT ?1) AND first<=?4 AND COALESCE(last,first)>=?4)")
            .map_err(sql)?;
        let mut kept = HashSet::new();
        for path in &paths.list {
            let yes: bool = on_day
                .query_row(params![path, start, end, day], |r| r.get(0))
                .map_err(sql)?;
            if yes {
                kept.insert(path.clone());
            }
        }
        paths.retain(|p| kept.contains(p));
    }
    let db = readonly(store)?;
    db.execute_batch("BEGIN").map_err(sql)?;
    let actual: String = db
        .query_row(
            "SELECT generation FROM query_revision WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    if actual != generation {
        return Ok(Vec::new());
    }
    let companion = if let Some(path) = working.filter(|p| *p != store) {
        let connection = readonly(path)?;
        connection.execute_batch("BEGIN").map_err(sql)?;
        let expected: Option<String> = relation
            .query_row("SELECT working_generation FROM meta", [], |r| r.get(0))
            .map_err(sql)?;
        let current: String = connection
            .query_row(
                "SELECT generation FROM query_revision WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if expected.as_deref() != Some(&current) {
            return Ok(Vec::new());
        }
        Some(connection)
    } else {
        None
    };
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    // Each episode session first as a reference: one compact entry, never crowded out by files.
    for session in sessions.list.iter().take(16) {
        if let Some(chunk) = reference(&relation, session, &words)? {
            if ids.insert((false, chunk.id.clone())) {
                out.push((chunk, false));
            }
        }
    }
    let file_db = companion.as_ref().unwrap_or(&db);
    let mut stored = relation
        .prepare_cached("SELECT file_path FROM files WHERE path=?1")
        .map_err(sql)?;
    let mut by_file = file_db
        .prepare(&format!("SELECT c.metadata,c.content FROM chunks c WHERE c.file_path=?1 AND {authored_guard} ORDER BY c.id LIMIT 4"))
        .map_err(sql)?;
    for path in paths.list.iter().take(128) {
        let stored_path: String = stored
            .query_row([path], |r| r.get(0))
            .optional()
            .map_err(sql)?
            .unwrap_or_else(|| path.clone());
        for row in by_file
            .query_map([&stored_path], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(sql)?
        {
            let (metadata, content) = row.map_err(sql)?;
            let mut chunk: crate::types::Chunk = serde_json::from_str(&metadata)?;
            chunk.content = content;
            if ids.insert((companion.is_some(), chunk.id.clone())) {
                out.push((chunk, companion.is_some()));
            }
            if out.len() == 128 {
                return Ok(out);
            }
        }
    }
    // A session's passages come from the ids its checkpoint kept, each read by its unique key.
    let mut session_chunks = relation
        .prepare_cached("SELECT chunk_id FROM session_chunks WHERE session=?1 ORDER BY position")
        .map_err(sql)?;
    let mut by_id = db
        .prepare(&format!(
            "SELECT c.metadata,c.content FROM chunks c WHERE c.id=?1 AND {authored_guard}"
        ))
        .map_err(sql)?;
    for session in sessions.list.iter().take(16) {
        let ids_of: Vec<String> = session_chunks
            .query_map([session], |r| r.get(0))
            .map_err(sql)?
            .collect::<std::result::Result<_, _>>()
            .map_err(sql)?;
        let mut kept = 0;
        for id in ids_of {
            let Some((metadata, content)) = by_id
                .query_row([&id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()
                .map_err(sql)?
            else {
                continue;
            };
            let mut chunk: crate::types::Chunk = serde_json::from_str(&metadata)?;
            chunk.content = content;
            if ids.insert((false, chunk.id.clone())) {
                out.push((chunk, false));
                kept += 1;
            }
            if out.len() == 128 {
                return Ok(out);
            }
            if kept == 4 {
                break;
            }
        }
    }
    Ok(out)
}

/// A file's name without its revision marks: lowercased, extension kept, and a trailing
/// revision, draft, copy or version number dropped ("Strategy Brief - revision 3.md" and
/// "strategy_brief_r2.md" are both "strategy brief.md").
pub fn base_name(file_path: &str) -> String {
    let name = file_path
        .rsplit('/')
        .next()
        .unwrap_or(file_path)
        .to_lowercase();
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_owned(), format!(".{extension}")),
        _ => (name.clone(), String::new()),
    };
    let mut words: Vec<String> = stem
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    while let Some(last) = words.last() {
        let numbered = |prefix: &str| {
            last.strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
        };
        if last.chars().all(|c| c.is_ascii_digit())
            || numbered("r")
            || numbered("v")
            || matches!(
                last.as_str(),
                "revision" | "rev" | "draft" | "copy" | "old" | "prep"
            )
        {
            words.pop();
        } else {
            break;
        }
    }
    if words.is_empty() {
        return name;
    }
    format!("{}{extension}", words.join(" "))
}

/// A store's relation when it is current: present, of today's layout, and built from the store's
/// present generation. None otherwise (it then adds nothing).
fn current_relation(store: &Path) -> Result<Option<Connection>> {
    let relation_file = relation_path(store);
    if !relation_file.is_file() || !store.is_file() {
        return Ok(None);
    }
    let relation = readonly(&relation_file)?;
    relation.execute_batch("BEGIN").map_err(sql)?;
    if !layout_current(&relation)? {
        return Ok(None);
    }
    let built: String = relation
        .query_row("SELECT generation FROM meta", [], |r| r.get(0))
        .map_err(sql)?;
    let db = readonly(store)?;
    let present: Option<String> = db
        .query_row(
            "SELECT generation FROM query_revision WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    Ok((present.as_deref() == Some(built.as_str())).then_some(relation))
}

/// The admitted files whose path words the prompt's words reach (by stem), best first, at most
/// `limit`: one index read on the lean route.
pub fn files_named(store: &Path, words: &[String], limit: usize) -> Result<Vec<String>> {
    let Some(relation) = current_relation(store)? else {
        return Ok(Vec::new());
    };
    let Some(query) = any_word(words) else {
        return Ok(Vec::new());
    };
    let mut out = Ordered::default();
    let mut found = relation
        .prepare_cached("SELECT n.file_path FROM named_fts JOIN named_files n ON n.rowid=named_fts.rowid WHERE named_fts MATCH ?1 ORDER BY named_fts.rank LIMIT ?2")
        .map_err(sql)?;
    for row in found
        .query_map(params![query, (limit * 4) as i64], |r| {
            r.get::<_, String>(0)
        })
        .map_err(sql)?
    {
        out.push(row.map_err(sql)?);
        if out.list.len() == limit {
            break;
        }
    }
    Ok(out.list)
}

/// Campaign records whose passages the prompt's words reach (by stem), best first, as the
/// stored file paths of admitted files; at most `limit`.
pub fn campaign_files_named(store: &Path, words: &[String], limit: usize) -> Result<Vec<String>> {
    let Some(relation) = current_relation(store)? else {
        return Ok(Vec::new());
    };
    let Some(query) = any_word(words) else {
        return Ok(Vec::new());
    };
    let mut out = Ordered::default();
    let mut found = relation
        .prepare_cached("SELECT COALESCE(f.file_path, c.path) FROM campaigns_fts JOIN campaigns c ON c.rowid=campaigns_fts.rowid LEFT JOIN files f ON f.path=c.path WHERE campaigns_fts MATCH ?1 ORDER BY campaigns_fts.rank LIMIT ?2")
        .map_err(sql)?;
    for row in found
        .query_map(params![query, (limit * 4) as i64], |r| {
            r.get::<_, String>(0)
        })
        .map_err(sql)?
    {
        out.push(row.map_err(sql)?);
        if out.list.len() == limit {
            break;
        }
    }
    Ok(out.list)
}

/// Sessions whose search card (campaigns, working folders, touched paths) or agent messages the
/// prompt's words reach, best first, as references with agent words only; at most `limit`.
pub fn sessions_named(
    store: &Path,
    words: &[String],
    limit: usize,
) -> Result<Vec<crate::types::Chunk>> {
    let Some(relation) = current_relation(store)? else {
        return Ok(Vec::new());
    };
    let Some(query) = any_word(words) else {
        return Ok(Vec::new());
    };
    let mut sessions = Ordered::default();
    {
        let mut found = relation
            .prepare_cached("SELECT t.session FROM ref_fts JOIN ref_text t ON t.rowid=ref_fts.rowid WHERE ref_fts MATCH ?1 ORDER BY ref_fts.rank LIMIT ?2")
            .map_err(sql)?;
        for row in found
            .query_map(params![query, REFERENCE_ROWS], |r| r.get::<_, String>(0))
            .map_err(sql)?
        {
            sessions.push(row.map_err(sql)?);
            if sessions.list.len() == limit {
                break;
            }
        }
    }
    let mut out = Vec::new();
    for session in &sessions.list {
        out.extend(reference(&relation, session, words)?);
    }
    Ok(out)
}

/// A store's relation of today's layout, whatever generation built it: for lookups that read the
/// relation's own records (campaign activity, session references), never a store passage by id.
fn relation_of_layout(store: &Path) -> Result<Option<Connection>> {
    let relation_file = relation_path(store);
    if !relation_file.is_file() {
        return Ok(None);
    }
    let relation = readonly(&relation_file)?;
    relation.execute_batch("BEGIN").map_err(sql)?;
    Ok(layout_current(&relation)?.then_some(relation))
}

/// Each campaign unit's latest session activity at the clock (a session begun by `as_of` counts
/// up to `as_of`), from the sessions linked to it by their working folder or a hand-over. Units
/// no such session reached are absent.
pub fn campaign_activity(
    store: &Path,
    units: &[String],
    as_of: Option<&str>,
) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    let Some(relation) = relation_of_layout(store)? else {
        return Ok(out);
    };
    let clock = as_of.unwrap_or("9999");
    let mut latest = relation
        .prepare_cached("SELECT MAX(CASE WHEN s.last<=?2 THEN s.last ELSE ?2 END) FROM session_campaign sc JOIN sessions s ON s.id=sc.session WHERE sc.unit=?1 AND (sc.via LIKE '%cwd%' OR sc.via LIKE '%handover%') AND s.first<>'' AND s.first<=?2")
        .map_err(sql)?;
    for unit in units {
        let at: Option<String> = latest
            .query_row(params![unit, clock], |r| r.get(0))
            .map_err(sql)?;
        if let Some(at) = at {
            out.insert(unit.clone(), at);
        }
    }
    Ok(out)
}

/// The sessions that worked in a campaign, begun by the clock and linked by their working folder
/// or a hand-over: its first `opening` sessions in order of their start, then the `matched` whose
/// agent messages best match the prompt's words, as references with agent words only.
pub fn campaign_sessions_offered(
    store: &Path,
    unit: &str,
    words: &[String],
    as_of: Option<&str>,
    opening: usize,
    matched: usize,
) -> Result<Vec<crate::types::Chunk>> {
    let Some(relation) = relation_of_layout(store)? else {
        return Ok(Vec::new());
    };
    let clock = as_of.unwrap_or("9999");
    let mut sessions = Ordered::default();
    for row in relation
        .prepare_cached("SELECT sc.session FROM session_campaign sc JOIN sessions s ON s.id=sc.session WHERE sc.unit=?1 AND (sc.via LIKE '%cwd%' OR sc.via LIKE '%handover%') AND s.first<>'' AND s.first<=?2 AND EXISTS(SELECT 1 FROM refs r WHERE r.session=sc.session) ORDER BY s.first, sc.session LIMIT ?3")
        .map_err(sql)?
        .query_map(params![unit, clock, opening as i64], |r| r.get::<_, String>(0))
        .map_err(sql)?
    {
        sessions.push(row.map_err(sql)?);
    }
    if let Some(query) = any_word(words).filter(|_| matched > 0) {
        let wanted = sessions.list.len() + matched;
        for row in relation
            .prepare_cached("SELECT t.session FROM ref_fts JOIN ref_text t ON t.rowid=ref_fts.rowid JOIN session_campaign sc ON sc.session=t.session JOIN sessions s ON s.id=t.session WHERE ref_fts MATCH ?1 AND sc.unit=?2 AND (sc.via LIKE '%cwd%' OR sc.via LIKE '%handover%') AND s.first<>'' AND s.first<=?3 ORDER BY ref_fts.rank LIMIT ?4")
            .map_err(sql)?
            .query_map(params![query, unit, clock, REFERENCE_ROWS], |r| {
                r.get::<_, String>(0)
            })
            .map_err(sql)?
        {
            sessions.push(row.map_err(sql)?);
            if sessions.list.len() >= wanted {
                break;
            }
        }
    }
    let mut out = Vec::new();
    for session in &sessions.list {
        out.extend(reference(&relation, session, words)?);
    }
    Ok(out)
}

/// The session that worked most on a file (changes before reads, then the latest), as a
/// reference with its agent's words only; None when the relation knows none.
pub fn session_for_file(
    store: &Path,
    file_path: &str,
    words: &[String],
) -> Result<Option<crate::types::Chunk>> {
    let Some(relation) = current_relation(store)? else {
        return Ok(None);
    };
    let session: Option<String> = relation
        .prepare_cached("SELECT e.session FROM edges e WHERE e.path IN (SELECT path FROM files WHERE file_path=?1 UNION SELECT ?1) AND EXISTS(SELECT 1 FROM refs r WHERE r.session=e.session) ORDER BY e.weight DESC, e.at DESC, e.session LIMIT 1")
        .map_err(sql)?
        .query_row([file_path], |r| r.get(0))
        .optional()
        .map_err(sql)?;
    match session {
        Some(session) => reference(&relation, &session, words),
        None => Ok(None),
    }
}

/// Other admitted files bearing each file's name (its namesakes), from the relation's index.
/// An absent or stale relation knows none.
pub fn namesakes(
    store: &Path,
    generation: &str,
    file_paths: &[String],
) -> Result<HashMap<String, Vec<String>>> {
    let mut out = HashMap::new();
    let relation_file = relation_path(store);
    if file_paths.is_empty() || !relation_file.is_file() {
        return Ok(out);
    }
    let relation = readonly(&relation_file)?;
    relation.execute_batch("BEGIN").map_err(sql)?;
    if !layout_current(&relation)? {
        return Ok(out);
    }
    let actual: String = relation
        .query_row("SELECT generation FROM meta", [], |r| r.get(0))
        .map_err(sql)?;
    if actual != generation {
        return Ok(out);
    }
    let mut same = relation
        .prepare_cached("SELECT DISTINCT file_path FROM named_files WHERE name=?1 AND file_path<>?2 ORDER BY file_path LIMIT 16")
        .map_err(sql)?;
    for file_path in file_paths {
        let name = base_name(file_path);
        let others: Vec<String> = same
            .query_map(params![name, file_path], |r| r.get(0))
            .map_err(sql)?
            .collect::<std::result::Result<_, _>>()
            .map_err(sql)?;
        if !others.is_empty() {
            out.insert(file_path.clone(), others);
        }
    }
    Ok(out)
}

/// A session as a reference: when it ran, its campaigns, the admitted files it changed or read,
/// how to reopen it, and the one message of its agent that best matches the prompt's words.
/// Built only from the agent's own text; none of a person's turns is ever part of it.
fn reference(
    relation: &Connection,
    session: &str,
    words: &[String],
) -> Result<Option<crate::types::Chunk>> {
    use crate::types::*;
    let Some((kind, source, digest, first, last)) = relation
        .prepare_cached("SELECT r.kind,r.source,r.digest,s.first,s.last FROM refs r LEFT JOIN sessions s ON s.id=r.session WHERE r.session=?1")
        .map_err(sql)?
        .query_row([session], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })
        .optional()
        .map_err(sql)?
    else {
        return Ok(None);
    };
    let units: Vec<String> = relation
        .prepare_cached(
            "SELECT unit FROM session_campaign WHERE session=?1 ORDER BY weight DESC, unit LIMIT 2",
        )
        .map_err(sql)?
        .query_map([session], |r| r.get(0))
        .map_err(sql)?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql)?;
    let mut files = Ordered::default();
    let mut touched = Ordered::default();
    for row in relation
        .prepare_cached("SELECT COALESCE(f.file_path,e.path),e.operation FROM edges e LEFT JOIN files f ON f.path=e.path WHERE e.session=?1 ORDER BY e.weight DESC, e.at DESC, e.path LIMIT 64")
        .map_err(sql)?
        .query_map([session], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(sql)?
    {
        let (path, operation) = row.map_err(sql)?;
        if !touched.seen.contains(&path) && files.list.len() < 6 {
            files.push(format!("{path} ({operation})"));
        }
        touched.push(path);
    }
    // The agent's message that names most of the prompt's words; the latest on a tie.
    let mut best: Option<(usize, i64, Option<i64>, String)> = None;
    for row in relation
        .prepare_cached(
            "SELECT part,line,body FROM ref_text WHERE session=?1 AND part>0 ORDER BY part",
        )
        .map_err(sql)?
        .query_map([session], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?
    {
        let (part, line, body) = row.map_err(sql)?;
        let lower = body.to_lowercase();
        let hits = words.iter().filter(|w| lower.contains(w.as_str())).count();
        if best.as_ref().is_none_or(|b| hits >= b.0) {
            best = Some((hits, part, line, body));
        }
    }
    let id = session.split_once(':').map_or(session, |(_, id)| id);
    let command = match kind.as_str() {
        "claude" => vec!["claude", "--resume", id],
        _ => vec!["codex", "resume", id],
    };
    let day = |at: &Option<String>| {
        at.as_deref()
            .and_then(|a| a.get(..16))
            .map(|a| a.replace('T', " "))
    };
    let mut content = format!(
        "{} session {session}",
        if kind == "claude" {
            "Claude Code"
        } else {
            "Codex"
        }
    );
    if let (Some(first), Some(last)) = (day(&first), day(&last)) {
        content.push_str(&format!(", {first} to {last} UTC"));
    }
    if !units.is_empty() {
        content.push_str(&format!(", campaign {}", units.join(" and ")));
    }
    content.push_str(&format!(". Reopen: {}.", command.join(" ")));
    if !files.list.is_empty() {
        content.push_str(&format!(" Touched: {}.", files.list.join(", ")));
    }
    let line = best.as_ref().and_then(|b| b.2);
    if let Some((_, _, _, body)) = &best {
        content.push_str(&format!("\nIts agent wrote: {body}"));
    }
    let locator = match line {
        Some(n) => format!("{source}:line:{n}"),
        None => source.clone(),
    };
    let reopen = serde_json::json!({"kind": kind, "session_id": id, "source": locator,
        "command": command});
    let mut metadata = BTreeMap::from([
        ("author".to_owned(), "agent".to_owned()),
        ("layer".to_owned(), "reference".to_owned()),
        ("kind".to_owned(), kind.clone()),
        ("campaigns".to_owned(), units.join(",")),
        // Every admitted file the session touched, one per line: what a file pairs with.
        ("touched".to_owned(), touched.list.join("\n")),
        ("reopen".to_owned(), reopen.to_string()),
    ]);
    // When the session began: a session begun after a prompt is never offered to it.
    if let Some(first) = &first {
        metadata.insert("event_time".to_owned(), first.clone());
    }
    // When it last worked: how old the session's reference is.
    if let Some(last) = &last {
        metadata.insert("last_time".to_owned(), last.clone());
    }
    let line = line.and_then(|n| u32::try_from(n).ok());
    Ok(Some(Chunk {
        id: blake3::hash(format!("session-reference\0{session}").as_bytes())
            .to_hex()
            .to_string(),
        content_hash: blake3::hash(content.as_bytes()).to_hex().to_string(),
        file_path: locator,
        corpus: CorpusKind::Conversation,
        chunk_type: ChunkType::Conversation,
        language: None,
        symbol: None,
        section_headers: Vec::new(),
        content,
        line_start: line.unwrap_or(0),
        line_end: line.unwrap_or(0),
        modified_at_unix_ms: 0,
        indexed_at_unix_ms: 0,
        session_id: Some(session.to_owned()),
        turn_start: None,
        turn_end: None,
        metadata,
        source_reference: Some(SourceReference {
            schema_version: STANDALONE_SCHEMA_VERSION,
            source_id: blake3::hash(session.as_bytes()).to_hex().to_string(),
            source_kind: SourceKind::NativeChat,
            admitted_path: source,
            admitted_blake3: digest,
            original_path: None,
            original_blake3: None,
            locator: SourceLocator {
                line_start: line,
                line_end: line,
                session_id: Some(session.to_owned()),
                ..Default::default()
            },
            standing: SourceStanding::Derived,
            authority: AuthorityStanding::Agent,
            supersedes: Vec::new(),
            annotations: BTreeMap::new(),
        }),
    }))
}

/// What an offline self-check reports: counts and lookup times only, never a name, path or text.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SelfCheck {
    pub relation_present: bool,
    pub layout_current: bool,
    pub generation_matches: bool,
    pub sessions: usize,
    pub sessions_with_edges: usize,
    pub edges: usize,
    pub edges_by_operation: BTreeMap<String, usize>,
    pub sessions_with_campaign: usize,
    pub campaign_links_by_way: BTreeMap<String, usize>,
    pub campaign_units: usize,
    pub campaign_rows: usize,
    pub sessions_with_reference: usize,
    pub reference_excerpts: usize,
    pub lookups: usize,
    pub lookups_with_candidates: usize,
    pub first_lookup_ms: f64,
    pub lookup_ms_p50: f64,
    pub lookup_ms_p95: f64,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let at = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[at.min(sorted.len() - 1)]
}

/// Count a published relation and time union lookups seeded from up to `samples` sessions that
/// have edges, spread across the relation. The caller has already passed the side guard.
pub fn self_check(store: &Path, working: Option<&Path>, samples: usize) -> Result<SelfCheck> {
    let mut check = SelfCheck::default();
    let relation_file = relation_path(store);
    if !relation_file.is_file() {
        return Ok(check);
    }
    check.relation_present = true;
    let relation = readonly(&relation_file)?;
    check.layout_current = layout_current(&relation)?;
    if !check.layout_current {
        return Ok(check);
    }
    let generation: String = relation
        .query_row("SELECT generation FROM meta", [], |r| r.get(0))
        .map_err(sql)?;
    let db = readonly(store)?;
    let current: String = db
        .query_row(
            "SELECT generation FROM query_revision WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .map_err(sql)?;
    check.generation_matches = current == generation;
    let count = |query: &str| -> Result<usize> {
        relation
            .query_row(query, [], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .map_err(sql)
    };
    check.sessions = count("SELECT count(*) FROM sessions")?;
    check.sessions_with_edges = count("SELECT count(DISTINCT session) FROM edges")?;
    check.edges = count("SELECT count(*) FROM edges")?;
    check.sessions_with_campaign = count("SELECT count(DISTINCT session) FROM session_campaign")?;
    check.campaign_units = count("SELECT count(*) FROM campaign_roots")?;
    check.campaign_rows = count("SELECT count(*) FROM campaigns")?;
    check.sessions_with_reference = count("SELECT count(*) FROM refs")?;
    check.reference_excerpts = count("SELECT count(*) FROM ref_text WHERE part>0")?;
    let mut by = relation
        .prepare("SELECT operation,count(*) FROM edges GROUP BY operation")
        .map_err(sql)?;
    for row in by
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(sql)?
    {
        let (operation, n) = row.map_err(sql)?;
        check.edges_by_operation.insert(operation, n as usize);
    }
    let mut ways = relation
        .prepare("SELECT via FROM session_campaign")
        .map_err(sql)?;
    for row in ways.query_map([], |r| r.get::<_, String>(0)).map_err(sql)? {
        for way in row.map_err(sql)?.split(',') {
            *check.campaign_links_by_way.entry(way.into()).or_default() += 1;
        }
    }
    if !check.generation_matches || samples == 0 {
        return Ok(check);
    }
    let with_edges: Vec<(String, String)> = relation
        .prepare("SELECT s.id, coalesce(s.subject,'') FROM sessions s WHERE EXISTS(SELECT 1 FROM edges e WHERE e.session=s.id) ORDER BY s.id")
        .map_err(sql)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sql)?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql)?;
    let step = (with_edges.len() / samples.max(1)).max(1);
    let mut times = Vec::new();
    for (session, subject) in with_edges.iter().step_by(step).take(samples) {
        let seed: Option<String> = relation
            .query_row(
                "SELECT chunk_id FROM session_chunks WHERE session=?1 ORDER BY position LIMIT 1",
                [session],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        let mut seeds = Vec::new();
        if let Some(seed) = seed {
            if let Some(metadata) = db
                .query_row("SELECT metadata FROM chunks WHERE id=?1", [&seed], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(sql)?
            {
                seeds.push(serde_json::from_str::<crate::types::Chunk>(&metadata)?);
            }
        }
        // The session's own project names, else its campaign's, stand in for a prompt:
        // metadata, never words.
        let prompt = if subject.trim().is_empty() {
            relation
                .query_row(
                    "SELECT unit FROM session_campaign WHERE session=?1 ORDER BY weight DESC LIMIT 1",
                    [session],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sql)?
                .unwrap_or_default()
                .replace(['/', '_', '-'], " ")
        } else {
            subject.clone()
        };
        let start = Instant::now();
        let found = candidates(
            store,
            &generation,
            &seeds,
            &prompt,
            &EventContext::default(),
            Route::Union,
            working,
        )?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        check.lookups += 1;
        check.lookups_with_candidates += usize::from(!found.is_empty());
    }
    if let Some(first) = times.first() {
        check.first_lookup_ms = *first;
    }
    let mut warm: Vec<f64> = times.iter().skip(1).copied().collect();
    warm.sort_by(f64::total_cmp);
    check.lookup_ms_p50 = percentile(&warm, 0.5);
    check.lookup_ms_p95 = percentile(&warm, 0.95);
    Ok(check)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn event_clock_never_substitutes_wall_time() {
        let context = EventContext::from_event(
            &serde_json::json!({"timestamp":"2026-10-25T03:00:00-04:00","project":"Lorengine"}),
        );
        assert_eq!(context.offset_seconds, Some(-4 * 3600));
        assert_eq!(
            context.resolved_date("yesterday's work"),
            Some("2026-10-24".into())
        );
        assert_eq!(
            context.resolved_date("what happened yesterday"),
            Some("2026-10-24".into())
        );
        assert_eq!(
            context.resolved_window("yesterday"),
            Some(("2026-10-24T04:00:00Z".into(), "2026-10-25T04:00:00Z".into()))
        );
        assert_eq!(EventContext::default().resolved_date("yesterday"), None);
        assert_eq!(EventContext::default().resolved_window("yesterday"), None);
        assert_eq!(context.project.as_deref(), Some("lorengine"));
    }
    fn plant_store(path: &Path, generation: &str, chunks: &[crate::types::Chunk]) {
        drop(crate::light_store::LightStore::open(path).unwrap());
        let db = Connection::open(path).unwrap();
        db.execute("INSERT INTO query_revision VALUES(1,?1)", [generation])
            .unwrap();
        for chunk in chunks {
            db.execute(
                "INSERT OR IGNORE INTO files VALUES(?1,'{}')",
                [&chunk.file_path],
            )
            .unwrap();
            db.execute(
                "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
                params![
                    chunk.id,
                    chunk.content_hash,
                    chunk.file_path,
                    chunk.content,
                    serde_json::to_string(chunk).unwrap()
                ],
            )
            .unwrap();
        }
    }
    fn chunk(id: &str, path: &str) -> crate::types::Chunk {
        use crate::types::*;
        Chunk {
            id: id.into(),
            content_hash: "hash".into(),
            file_path: path.into(),
            corpus: CorpusKind::Project,
            chunk_type: ChunkType::Document,
            language: None,
            symbol: None,
            section_headers: vec![],
            content: format!("nebula orchard {id}"),
            line_start: 1,
            line_end: 2,
            modified_at_unix_ms: 0,
            indexed_at_unix_ms: 0,
            session_id: None,
            turn_start: None,
            turn_end: None,
            metadata: BTreeMap::new(),
            source_reference: None,
        }
    }
    fn native(session: &mut crate::types::Chunk, admitted: &str, bytes: &[u8]) {
        use crate::types::*;
        session.source_reference = Some(SourceReference {
            schema_version: 1,
            source_id: format!("native-{admitted}"),
            source_kind: SourceKind::NativeChat,
            admitted_path: admitted.into(),
            admitted_blake3: blake3::hash(bytes).to_hex().to_string(),
            original_path: None,
            original_blake3: None,
            locator: SourceLocator::default(),
            standing: SourceStanding::Original,
            authority: AuthorityStanding::Governance,
            supersedes: vec![],
            annotations: BTreeMap::new(),
        });
    }
    #[test]
    fn checkpoint_keeps_admitted_edges_and_binds_both_generations() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("session.jsonl");
        let transcript = [
            serde_json::json!({"cwd":tmp.path(),"timestamp":"2026-10-20T12:00:00Z"}),
            serde_json::json!({"timestamp":"2026-10-24T12:00:00Z","payload":{"type":"custom_tool_call","call_id":"edit","name":"functions.apply_patch","input":"*** Begin Patch\n*** Update File: src/one.rs\n@@\n-old\n+new\n*** End Patch"}}),
            serde_json::json!({"payload":{"type":"custom_tool_call_output","call_id":"edit","output":"{\"metadata\":{\"exit_code\":0}}"}}),
            serde_json::json!({"payload":{"type":"function_call","call_id":"read","name":"functions.read_file","arguments":"{\"path\":\"unadmitted/private.txt\"}"}}),
            serde_json::json!({"timestamp":"2026-10-25T12:00:00Z","type":"user","message":{"content":"done"}}),
        ].iter().map(|v| format!("{v}\n")).collect::<String>();
        std::fs::write(&source, &transcript).unwrap();
        let mut session = chunk("same-id", "sessions/one");
        session.session_id = Some("session-one".into());
        native(&mut session, "session.jsonl", transcript.as_bytes());
        let file = chunk("same-id", "src/one.rs");
        let agent = tmp.path().join("agent.sqlite");
        let working = tmp.path().join("working.sqlite");
        plant_store(&agent, "a1", std::slice::from_ref(&session));
        plant_store(&working, "w1", std::slice::from_ref(&file));
        let receipt = checkpoint(&agent, None, Some(&working), tmp.path()).unwrap();
        assert_eq!(receipt.edges, 1);
        assert_eq!(receipt.sessions_with_edges, 1);
        assert_eq!(receipt.edges_by_operation.get("edit"), Some(&1));
        let relation = readonly(&relation_path(&agent)).unwrap();
        assert_eq!(
            relation
                .query_row("SELECT operation,locator,at FROM edges", [], |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?
                )))
                .unwrap(),
            (
                "edit".into(),
                "line:2".into(),
                "2026-10-24T12:00:00Z".into()
            )
        );
        assert_eq!(
            relation
                .query_row("SELECT first,last FROM sessions", [], |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                )))
                .unwrap(),
            ("2026-10-20T12:00:00Z".into(), "2026-10-25T12:00:00Z".into())
        );
        let context = EventContext {
            date: Some("2026-10-25".into()),
            project: None,
            offset_seconds: Some(0),
            as_of: None,
        };
        let found = candidates(
            &agent,
            "a1",
            std::slice::from_ref(&session),
            "yesterday orchard",
            &context,
            Route::Session,
            Some(&working),
        )
        .unwrap();
        assert_eq!(
            found.len(),
            2,
            "same chunk ids across sides remain separate"
        );
        assert!(found
            .iter()
            .any(|(c, side)| *side && c.file_path == "src/one.rs"));
        assert!(found.iter().all(|(c, _)| !c.file_path.contains("private")));
        // The edit was made on the 24th: the event-time route keeps it for "yesterday" only.
        let on_day = candidates(
            &agent,
            "a1",
            std::slice::from_ref(&session),
            "yesterday orchard",
            &context,
            Route::EventTime,
            Some(&working),
        )
        .unwrap();
        assert!(on_day
            .iter()
            .any(|(c, side)| *side && c.file_path == "src/one.rs"));
        let other_day = candidates(
            &agent,
            "a1",
            std::slice::from_ref(&session),
            "orchard on 2026-10-22",
            &context,
            Route::EventTime,
            Some(&working),
        )
        .unwrap();
        assert!(!other_day.iter().any(|(c, _)| c.file_path == "src/one.rs"));
        assert!(candidates(
            &agent,
            "a2",
            std::slice::from_ref(&session),
            "orchard",
            &context,
            Route::Session,
            Some(&working)
        )
        .unwrap()
        .is_empty());
        Connection::open(&working)
            .unwrap()
            .execute("UPDATE query_revision SET generation='w2'", [])
            .unwrap();
        assert!(candidates(
            &agent,
            "a1",
            std::slice::from_ref(&session),
            "orchard",
            &context,
            Route::Session,
            Some(&working)
        )
        .unwrap()
        .is_empty());
        std::fs::write(&source, "changed source").unwrap();
        drop(relation);
        let receipt = checkpoint(&agent, None, Some(&working), tmp.path()).unwrap();
        assert_eq!(receipt.skipped, 1);
        assert_eq!(
            receipt.skipped_by_reason.get("changed since admitted"),
            Some(&1)
        );
        assert_eq!(receipt.edges, 0);
    }

    fn campaign_store(dir: &Path, rows: &[(&str, &str, &str, &str, PathBuf)]) {
        let campaign = Connection::open(dir.join("campaigns.sqlite")).unwrap();
        campaign.execute_batch("CREATE TABLE passages(id INTEGER,unit TEXT,projects TEXT,date TEXT,date_end TEXT,kind TEXT,path TEXT,text TEXT,locator TEXT,category TEXT);").unwrap();
        for (n, (unit, projects, kind, text, path)) in rows.iter().enumerate() {
            campaign
                .execute(
                    "INSERT INTO passages VALUES(?1,?2,?3,'2026-10-24','2026-10-24',?4,?5,?6,'line:1','met')",
                    params![n as i64, unit, projects, kind, path.display().to_string(), text],
                )
                .unwrap();
        }
    }

    #[test]
    fn campaign_routes_use_project_verdict_and_event_date_without_wall_clock() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("working.sqlite");
        let file = chunk("report", "campaign/report.md");
        plant_store(&store, "w1", std::slice::from_ref(&file));
        // A campaign source which was not admitted cannot become a candidate through a link.
        campaign_store(
            tmp.path(),
            &[
                (
                    "campaign-one",
                    ",lorengine,",
                    "campaign",
                    "nebula orchard",
                    tmp.path().join(&file.file_path),
                ),
                (
                    "campaign-one",
                    ",lorengine,",
                    "task",
                    "nebula orchard",
                    tmp.path().join("unadmitted.md"),
                ),
            ],
        );
        checkpoint(&store, Some(tmp.path()), None, tmp.path()).unwrap();
        let context = EventContext {
            date: Some("2026-10-25".into()),
            project: Some("lorengine".into()),
            offset_seconds: Some(0),
            as_of: None,
        };
        assert!(candidates(
            &store,
            "w1",
            &[],
            "unrelated",
            &context,
            Route::Current,
            None
        )
        .unwrap()
        .is_empty());
        assert!(
            candidates(&store, "w1", &[], "unrelated", &context, Route::Union, None)
                .unwrap()
                .is_empty()
        );
        let project = candidates(
            &store,
            "w1",
            &[],
            "unrelated",
            &context,
            Route::ProjectVerdict,
            None,
        )
        .unwrap();
        assert_eq!(project.len(), 1);
        assert_eq!(project[0].0.file_path, file.file_path);
        let union = candidates(&store, "w1", &[], "nebula", &context, Route::Union, None).unwrap();
        assert_eq!(union.len(), 1);
        assert!(candidates(
            &store,
            "w1",
            &[],
            "nebula today",
            &context,
            Route::EventTime,
            None
        )
        .unwrap()
        .is_empty());
        assert_eq!(
            candidates(
                &store,
                "w1",
                &[],
                "nebula yesterday",
                &context,
                Route::EventTime,
                None
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            candidates(
                &store,
                "w1",
                &[],
                "nebula yesterday",
                &EventContext::default(),
                Route::EventTime,
                None
            )
            .unwrap()
            .len(),
            1
        );
    }

    #[test]
    fn paths_recorded_before_the_namespace_moved_are_read_at_their_present_place() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("ovrin.build.json"),
            r#"{"retired_roots":{"04_memory":"06_memory","02_divisions":null,"../escape":"x"}}"#,
        )
        .unwrap();
        let line = |id: &str, path: PathBuf| {
            [
                serde_json::json!({"type":"assistant","cwd":root,"timestamp":"2026-10-12T12:00:00Z","message":{"content":[{"type":"tool_use","id":id,"name":"Read","input":{"file_path":path}}]}}),
                serde_json::json!({"type":"user","cwd":root,"timestamp":"2026-10-12T12:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"x"}]}}),
            ]
        };
        let transcript = line("a", root.join("04_memory/runs/demo/STATE.md"))
            .into_iter()
            .chain(line("b", root.join("02_divisions/old.md")))
            .map(|v| format!("{v}\n"))
            .collect::<String>();
        std::fs::write(root.join("old.jsonl"), &transcript).unwrap();
        let mut session = chunk("s", "sessions/old");
        session.session_id = Some("old-session".into());
        native(&mut session, "old.jsonl", transcript.as_bytes());
        let private = root.join("private.sqlite");
        let working = root.join("working.sqlite");
        plant_store(&private, "p1", std::slice::from_ref(&session));
        plant_store(
            &working,
            "w1",
            &[
                chunk("state", "06_memory/runs/demo/STATE.md"),
                chunk("divisions", "02_divisions/old.md"),
            ],
        );
        let receipt = checkpoint(&private, None, Some(&working), root).unwrap();
        assert_eq!(receipt.edges, 1, "{receipt:?}");
        let relation = readonly(&relation_path(&private)).unwrap();
        let (path, operation): (String, String) = relation
            .query_row("SELECT path,operation FROM edges", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(
            path,
            root.join("06_memory/runs/demo/STATE.md")
                .display()
                .to_string()
        );
        assert_eq!(operation, "read");
    }

    /// Real record shapes (synthetic content): a Claude Code worker and a Codex worker in one
    /// campaign. Edges carry their operations; sessions link to the campaign by working folder,
    /// hand-over file and touched files; a prompt naming the campaign reaches both sessions.
    /// The inventory stamp a words store records for a native transcript.
    fn stamp(path: &Path, kind: &str) -> String {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(path).unwrap();
        format!(
            "reader-v4:{kind}:{}:{}:{}:{}:{}",
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        )
    }

    #[test]
    fn revision_marks_leave_a_files_base_name() {
        for (path, base) in [
            ("docs/Strategy Brief - revision 3.md", "strategy brief.md"),
            ("docs/strategy_brief_r2.md", "strategy brief.md"),
            ("docs/Strategy Brief.md", "strategy brief.md"),
            ("plan-v2.json", "plan.json"),
            ("OUTCOME.md", "outcome.md"),
            ("wave3.json", "wave3.json"),
            ("2026.md", "2026.md"),
        ] {
            assert_eq!(base_name(path), base, "{path}");
        }
    }

    #[test]
    fn a_loosely_named_campaign_is_reached_through_its_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let working = root.join("working.sqlite");
        // Neither passage says the campaign's name; only their paths do.
        let plan = chunk("plan", "runs/lantern_relay/PLAN.md");
        let outcome = chunk("outcome", "runs/lantern_relay/OUTCOME.md");
        let other = chunk("other", "runs/harbour_lights/PLAN.md");
        plant_store(&working, "w1", &[plan, outcome, other]);
        campaign_store(
            root,
            &[(
                "lantern_relay",
                ",demo,",
                "campaign",
                "nebula orchard",
                root.join("runs/lantern_relay/OUTCOME.md"),
            )],
        );
        checkpoint(&working, Some(root), None, root).unwrap();
        let found = candidates(
            &working,
            "w1",
            &[],
            "how is the lantern relay going",
            &EventContext::default(),
            Route::Union,
            None,
        )
        .unwrap();
        let paths: BTreeSet<&str> = found.iter().map(|(c, _)| c.file_path.as_str()).collect();
        assert!(paths.contains("runs/lantern_relay/PLAN.md"), "{paths:?}");
        assert!(paths.contains("runs/lantern_relay/OUTCOME.md"), "{paths:?}");
        assert!(!paths.contains("runs/harbour_lights/PLAN.md"), "{paths:?}");
        // A word reaches its other forms through its stem ("evaluation" ~ "evaluate").
        assert_eq!(
            any_word(&["evaluation".into()]).as_deref(),
            Some("\"evaluat\"*")
        );
        assert_eq!(any_word(&["kev".into()]).as_deref(), Some("\"kev\"*"));
    }

    #[test]
    fn sessions_without_his_turns_are_references_with_agent_words_only() {
        use crate::source_readers::CallerIdentity;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let runs = root.join("runs/demo_campaign");
        std::fs::create_dir_all(&runs).unwrap();
        let mut stamps = Vec::new();
        for (name, fixture, kind) in [
            (
                "claude/cc-synthetic-1.jsonl",
                include_str!("../../tests/fixtures/transcripts/claude_code.jsonl"),
                "Claude",
            ),
            (
                "codex/rollout-cx-synthetic-1.jsonl",
                include_str!("../../tests/fixtures/transcripts/codex_rollout.jsonl"),
                "Codex",
            ),
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                fixture.replace("@ROOT@", &root.display().to_string()),
            )
            .unwrap();
            stamps.push((path.display().to_string(), stamp(&path, kind)));
        }
        // A voice recording is inventoried too; it is never a reference.
        stamps.push((
            root.join("voice/transcript.json").display().to_string(),
            "reader-v4:Voxtype:1:2:3:4:5".into(),
        ));
        let changed = root.join("claude/changed.jsonl");
        std::fs::write(&changed, "{}\n").unwrap();
        stamps.push((
            changed.display().to_string(),
            "reader-v4:Claude:1:2:3:4:5".into(),
        ));
        // No passage of his in either session: the words store holds only its inventory.
        let agent = root.join("agent.sqlite");
        let working = root.join("working.sqlite");
        plant_store(&agent, "a1", &[]);
        let db = Connection::open(&agent).unwrap();
        db.execute_batch("CREATE TABLE native_sources(path TEXT PRIMARY KEY,stamp TEXT NOT NULL);")
            .unwrap();
        for (path, stamp) in &stamps {
            db.execute("INSERT INTO native_sources VALUES(?1,?2)", [path, stamp])
                .unwrap();
        }
        drop(db);
        plant_store(
            &working,
            "w1",
            &[chunk("repo/src/alpha.rs", "repo/src/alpha.rs")],
        );
        campaign_store(
            root,
            &[(
                "demo_campaign",
                ",demo,",
                "campaign",
                "Outcome: the lantern relay ships",
                runs.join("OUTCOME.md"),
            )],
        );
        let receipt = checkpoint(&agent, Some(root), Some(&working), root).unwrap();
        // The transcript that grew since its inventory (a running session) is read as it stands;
        // it holds no agent message, so it adds a session but no excerpt.
        assert_eq!(receipt.read_as_grown, 1, "{receipt:?}");
        assert_eq!(
            receipt.skipped, 0,
            "a voice recording is not read: {receipt:?}"
        );
        assert_eq!(receipt.sessions_with_reference, 3, "{receipt:?}");
        assert_eq!(receipt.sessions, 3, "{receipt:?}");
        let check = self_check(&agent, Some(&working), 10).unwrap();
        assert_eq!(check.sessions_with_reference, 3);
        assert_eq!(check.reference_excerpts, 3);
        for (identity, prompt, session) in [
            (
                CallerIdentity::Worker,
                "what happened to the alpha parser",
                "claude:cc-synthetic-1",
            ),
            (
                CallerIdentity::Unknown,
                "the failed patch on the old module",
                "codex:cx-synthetic-1",
            ),
            (
                CallerIdentity::Own,
                "the demo ledger summary",
                "claude:cc-synthetic-1",
            ),
        ] {
            let found = candidates(
                &agent,
                "a1",
                &[],
                prompt,
                &EventContext::default(),
                RouteRequest {
                    route: Route::Union,
                    identity,
                },
                Some(&working),
            )
            .unwrap();
            let reference = found
                .iter()
                .map(|(c, _)| c)
                .find(|c| c.session_id.as_deref() == Some(session))
                .unwrap_or_else(|| panic!("{identity:?} {prompt}: {found:?}"));
            assert_eq!(reference.metadata["author"], "agent");
            assert_eq!(reference.metadata["layer"], "reference");
            assert!(crate::source_readers::chunk_allowed(identity, reference));
            assert!(
                reference.content.contains("Its agent wrote: "),
                "{}",
                reference.content
            );
            assert!(
                reference.content.contains("Reopen: "),
                "{}",
                reference.content
            );
            for (chunk, _) in &found {
                assert!(
                    !chunk.content.contains("Please keep")
                        && !chunk.content.contains("A person's words")
                        && !chunk.content.contains("carry on"),
                    "a person's turn is never part of a reference: {}",
                    chunk.content
                );
            }
        }
        let found = candidates(
            &agent,
            "a1",
            &[],
            "what happened to the alpha parser",
            &EventContext::default(),
            RouteRequest {
                route: Route::Union,
                identity: CallerIdentity::Worker,
            },
            Some(&working),
        )
        .unwrap();
        let claude = found
            .iter()
            .find(|(c, _)| c.session_id.as_deref() == Some("claude:cc-synthetic-1"))
            .unwrap();
        assert!(
            claude.0.content.contains("repo/src/alpha.rs (edit)"),
            "admitted files it changed are named: {}",
            claude.0.content
        );
        assert!(claude.0.content.contains("campaign demo_campaign"));
        assert!(claude.0.content.contains("claude --resume cc-synthetic-1"));
        // The current route adds nothing; a stale relation adds nothing.
        assert!(candidates(
            &agent,
            "a1",
            &[],
            "alpha parser",
            &EventContext::default(),
            Route::Current,
            Some(&working)
        )
        .unwrap()
        .is_empty());
        assert!(candidates(
            &agent,
            "a2",
            &[],
            "alpha parser",
            &EventContext::default(),
            Route::Union,
            Some(&working)
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn real_shapes_build_operations_campaign_links_and_the_episode_route() {
        use crate::types::*;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let runs = root.join("runs/demo_campaign");
        std::fs::create_dir_all(&runs).unwrap();
        let mut stored = Vec::new();
        let mut working_files = Vec::new();
        for (name, fixture, id) in [
            (
                "claude.jsonl",
                include_str!("../../tests/fixtures/transcripts/claude_code.jsonl"),
                "cc-synthetic-1",
            ),
            (
                "codex.jsonl",
                include_str!("../../tests/fixtures/transcripts/codex_rollout.jsonl"),
                "cx-synthetic-1",
            ),
        ] {
            let text = fixture.replace("@ROOT@", &root.display().to_string());
            std::fs::write(root.join(name), &text).unwrap();
            let mut agent = chunk(&format!("{id}-agent"), &format!("sessions/{id}"));
            agent.session_id = Some(id.into());
            agent.corpus = CorpusKind::Conversation;
            agent.metadata.insert("author".into(), "assistant".into());
            agent.metadata.insert("project".into(), "demo".into());
            native(&mut agent, name, text.as_bytes());
            let mut operator = agent.clone();
            operator.id = format!("{id}-operator");
            operator.metadata.insert("author".into(), "user".into());
            stored.push(agent);
            stored.push(operator);
        }
        for path in [
            "repo/src/alpha.rs",
            "repo/src/lib.rs",
            "repo/src/new.rs",
            "repo/docs/notes.md",
            "runs/demo_campaign/OUTCOME.md",
            "runs/demo_campaign/STATE.md",
        ] {
            working_files.push(chunk(path, path));
        }
        let private = root.join("private.sqlite");
        let working = root.join("working.sqlite");
        plant_store(&private, "p1", &stored);
        plant_store(&working, "w1", &working_files);
        campaign_store(
            root,
            &[
                (
                    "demo_campaign",
                    ",demo,",
                    "campaign",
                    "Outcome: the lantern relay ships",
                    runs.join("OUTCOME.md"),
                ),
                (
                    "demo_campaign",
                    ",demo,",
                    "status",
                    "lantern relay state of play",
                    runs.join("STATE.md"),
                ),
            ],
        );
        let receipt = checkpoint(&private, Some(root), Some(&working), root).unwrap();
        assert_eq!(receipt.skipped, 0, "{receipt:?}");
        assert_eq!(receipt.sessions_with_edges, 2, "{receipt:?}");
        assert_eq!(receipt.sessions_with_campaign, 2, "{receipt:?}");
        for operation in ["read", "edit", "write"] {
            assert!(
                receipt
                    .edges_by_operation
                    .get(operation)
                    .is_some_and(|n| *n > 0),
                "{operation} in {receipt:?}"
            );
        }
        for way in ["cwd", "handover", "touched"] {
            assert!(
                receipt.campaign_links_by_way.contains_key(way),
                "{way} in {receipt:?}"
            );
        }
        let relation = readonly(&relation_path(&private)).unwrap();
        let alpha: Vec<String> = relation
            .prepare("SELECT operation FROM edges WHERE path=?1 ORDER BY operation")
            .unwrap()
            .query_map(
                [root.join("repo/src/alpha.rs").display().to_string()],
                |r| r.get(0),
            )
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(alpha, ["edit", "read"]);
        assert!(!relation
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM edges WHERE path LIKE '%beta.rs' AND operation!='mention')",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        drop(relation);
        // No seed at all: the campaign the prompt names leads to its sessions and their files.
        for identity in [
            crate::source_readers::CallerIdentity::Own,
            crate::source_readers::CallerIdentity::Worker,
        ] {
            let found = candidates(
                &private,
                "p1",
                &[],
                "where did the lantern relay land",
                &EventContext::default(),
                RouteRequest {
                    route: Route::Union,
                    identity,
                },
                Some(&working),
            )
            .unwrap();
            let sessions: BTreeSet<_> = found
                .iter()
                .filter_map(|(c, _)| c.session_id.clone())
                .collect();
            assert_eq!(sessions.len(), 2, "{identity:?}: {found:?}");
            assert!(found
                .iter()
                .any(|(c, side)| *side && c.file_path == "repo/src/alpha.rs"));
            assert!(found
                .iter()
                .any(|(c, side)| *side && c.file_path == "runs/demo_campaign/STATE.md"));
            let operator_words = found
                .iter()
                .any(|(c, _)| c.metadata.get("author").map(String::as_str) == Some("user"));
            assert_eq!(
                operator_words,
                identity == crate::source_readers::CallerIdentity::Own,
                "closed callers never receive operator-authored passages"
            );
        }
        let check = self_check(&private, Some(&working), 10).unwrap();
        assert!(check.layout_current && check.generation_matches);
        assert_eq!(check.sessions_with_edges, 2);
        assert_eq!(check.sessions_with_campaign, 2);
        assert_eq!(check.lookups, 2);
        assert!(check.lookups_with_candidates > 0);
        let printed = serde_json::to_string(&check).unwrap();
        assert!(
            !printed.contains(&root.display().to_string()) && !printed.contains("synthetic"),
            "the self-check prints counts only"
        );
    }
}
