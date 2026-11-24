//! Query stores: campaigns, voice notes and decisions, each one SQLite file under Lorengine's state
//! folder, so an agent can pull a precise, cited answer before acting (`lorengine ask`) and see where
//! a rule file departs from what he said (`lorengine contradictions`). Two more collections answer
//! the same way from the engine's own indexes: the namespace and past agent sessions.
//!
//! Sources stay the authority: every passage carries the path and line (or segment) that reopens it.
//! Updates are incremental by source fingerprint and finish in seconds; reads never write. The voice
//! store holds his spoken words and is read only where the side rule lets the hook read them.
pub mod ask;
pub mod campaigns;
pub mod collections;
pub mod contradictions;
pub(crate) mod db;
pub mod decisions;
pub mod handoff;
pub mod source;
pub mod text;
pub mod voice;
pub use source::{
    open_source_projection, project_reference, project_source, SourceComparison, SourceLocation,
    SourceProjection,
};

pub use crate::source_readers::CallerIdentity;
pub use db::Passage;

use crate::{error::IoContext, Error, Result};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

/// The collections a question can be asked of: three query stores and two index collections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreKind {
    Campaigns,
    Voice,
    Decisions,
    /// Past agent sessions: session references (agent words), and his typed turns on his side.
    Sessions,
    /// The working index of the namespace.
    Namespace,
}

impl StoreKind {
    /// Every collection, in the order a picker lists them: the namespace above all.
    pub const ALL: [StoreKind; 5] = [
        StoreKind::Namespace,
        StoreKind::Campaigns,
        StoreKind::Voice,
        StoreKind::Decisions,
        StoreKind::Sessions,
    ];
    /// The three query stores: what a question naming no collection is asked of.
    pub const STORES: [StoreKind; 3] =
        [StoreKind::Campaigns, StoreKind::Voice, StoreKind::Decisions];
    pub fn name(self) -> &'static str {
        match self {
            Self::Campaigns => "campaigns",
            Self::Voice => "voice",
            Self::Decisions => "decisions",
            Self::Sessions => "sessions",
            Self::Namespace => "namespace",
        }
    }
    /// Read from the engine's indexes (built by the checkpoint), not from a query store.
    pub fn is_index(self) -> bool {
        matches!(self, Self::Sessions | Self::Namespace)
    }
    pub fn parse(word: &str) -> Result<Self> {
        match word.trim().to_ascii_lowercase().as_str() {
            "campaigns" | "campaign" => Ok(Self::Campaigns),
            "voice" | "notes" | "voice-notes" => Ok(Self::Voice),
            "decisions" | "decision" | "rules" => Ok(Self::Decisions),
            "sessions" | "session" | "chats" | "chat" => Ok(Self::Sessions),
            "namespace" | "working" | "index" => Ok(Self::Namespace),
            other => Err(Error::InvalidInput(format!(
                "unknown store {other:?}; stores are namespace, campaigns, voice, decisions, sessions"
            ))),
        }
    }
    pub fn file(self, stores: &Path) -> PathBuf {
        stores.join(format!("{}.sqlite", self.name()))
    }
}

/// Where the stores read from. Defaults follow the namespace; tests point them at fixtures.
#[derive(Debug, Clone, Serialize)]
pub struct Sources {
    /// Campaign folders and filed voice notes live under this folder.
    pub runs: PathBuf,
    /// Filed voice notes (`runs/voice`).
    pub voice: PathBuf,
    /// Canonical project and product names.
    pub names: PathBuf,
    /// The operator decision ledger.
    pub ledger: PathBuf,
    /// Agent memory files (`*.md`).
    pub memory: PathBuf,
    /// The workspace rules file.
    pub agents: PathBuf,
    /// Skills; each `*/SKILL.md` is a rule file.
    pub skills: PathBuf,
}

impl Sources {
    /// Today's locations under a home folder.
    pub fn under_home(home: &Path) -> Self {
        let runs = home.join("06_memory/runs");
        Self {
            voice: runs.join("voice"),
            names: home.join("01_governance/skills/voice-note-ledger/names.json"),
            ledger: runs.join("fable/2026-10-02_prepared_work/OPERATOR_DECISIONS.json"),
            memory: home.join(".claude/projects/-example-operator/memory"),
            agents: home.join("AGENTS.md"),
            skills: home.join("01_governance/skills"),
            runs,
        }
    }
    /// The home folder's sources (`$HOME`).
    pub fn from_environment() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|h| h.is_absolute())
            .ok_or_else(|| Error::Config("HOME is not an absolute folder".into()))?;
        Ok(Self::under_home(&home))
    }
}

/// The stores folder inside a Lorengine state folder (`<state>/.lorengine`).
pub fn stores_dir(state: &Path) -> PathBuf {
    state.join("stores")
}

/// A unit of one store: its key and a fingerprint that changes when its sources change.
pub(crate) struct Unit {
    pub key: String,
    pub fingerprint: String,
}

/// Reads one store's sources: a cheap listing of units, then the passages of a changed unit.
pub(crate) trait Scanner {
    fn units(&self) -> Result<Vec<Unit>>;
    fn parse(&self, unit: &str) -> Result<Vec<Passage>>;
}

/// Size and modification time of a file, or `-` when absent.
pub(crate) fn stamp(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            format!("{}:{}", meta.len(), modified)
        }
        Err(_) => "-".into(),
    }
}

/// What one store's update did.
#[derive(Debug, Clone, Serialize)]
pub struct StoreReceipt {
    pub store: StoreKind,
    pub path: PathBuf,
    pub units: usize,
    pub changed: usize,
    pub removed: usize,
    pub passages: i64,
    pub bytes: u64,
    pub milliseconds: u128,
    pub updated_at: String,
}

fn scanner(kind: StoreKind, sources: &Sources) -> Box<dyn Scanner> {
    let names = text::Names::load(&sources.names);
    match kind {
        StoreKind::Campaigns => Box::new(campaigns::CampaignScanner::new(sources)),
        StoreKind::Voice => Box::new(voice::VoiceScanner::new(sources, names)),
        StoreKind::Decisions => Box::new(decisions::DecisionScanner::new(sources, names)),
        StoreKind::Sessions | StoreKind::Namespace => {
            unreachable!("update refuses index collections before choosing a scanner")
        }
    }
}

/// Brings the chosen stores up to date with their sources: only changed units are re-read.
/// One writer at a time (a lock file beside the stores); a second caller waits for it.
pub fn update(stores: &Path, sources: &Sources, which: &[StoreKind]) -> Result<Vec<StoreReceipt>> {
    std::fs::create_dir_all(stores).at(stores)?;
    let lock_path = stores.join("update.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .at(&lock_path)?;
    fs2::FileExt::lock_exclusive(&lock).at(&lock_path)?;
    if let Some(index) = which.iter().find(|k| k.is_index()) {
        return Err(Error::InvalidInput(format!(
            "{} is read from the engine's index, built by `lorengine update`",
            index.name()
        )));
    }
    let which = if which.is_empty() {
        StoreKind::STORES.to_vec()
    } else {
        which.to_vec()
    };
    let mut receipts = Vec::new();
    for kind in which {
        receipts.push(update_one(stores, sources, kind)?);
    }
    fs2::FileExt::unlock(&lock).at(&lock_path)?;
    Ok(receipts)
}

/// The readers' version: a store read by other readers is re-read whole at its next update.
pub const READERS: &str = "r13.4-authorship-source-projection";

fn update_one(stores: &Path, sources: &Sources, kind: StoreKind) -> Result<StoreReceipt> {
    let started = Instant::now();
    let path = kind.file(stores);
    let mut store = db::Db::open_write(&path)?;
    let scanner = scanner(kind, sources);
    let units = scanner.units()?;
    let reset = store.meta("readers").as_deref() != Some(READERS);
    let known = if reset {
        Default::default()
    } else {
        store.fingerprints()?
    };
    let mut parsed = Vec::new();
    for unit in &units {
        if known.get(&unit.key) != Some(&unit.fingerprint) {
            let passages = scanner.parse(&unit.key)?;
            let fingerprints = source::fingerprints(&passages);
            parsed.push((unit, passages, fingerprints));
        }
    }
    // Fingerprints describe the indexed read only if its unit stayed stable through capture.
    if !parsed.is_empty() {
        let after: std::collections::BTreeMap<_, _> = scanner
            .units()?
            .into_iter()
            .map(|u| (u.key, u.fingerprint))
            .collect();
        for (unit, _, fingerprints) in &mut parsed {
            if after.get(&unit.key) != Some(&unit.fingerprint) {
                fingerprints.clear();
            }
        }
    }
    let present: std::collections::BTreeSet<&str> = units.iter().map(|u| u.key.as_str()).collect();
    let gone: Vec<&String> = known
        .keys()
        .filter(|k| !present.contains(k.as_str()))
        .collect();
    let tx = store.connection.transaction().map_err(db::sql)?;
    if reset {
        tx.execute_batch("DELETE FROM passages; DELETE FROM sources; DELETE FROM source_bytes;")
            .map_err(db::sql)?;
    }
    for (unit, passages, fingerprints) in &parsed {
        db::replace_unit(&tx, &unit.key, &unit.fingerprint, passages)?;
        tx.execute("DELETE FROM source_bytes WHERE unit=?1", [&unit.key])
            .map_err(db::sql)?;
        for (path, digest) in fingerprints {
            tx.execute(
                "INSERT INTO source_bytes VALUES(?1,?2,?3)",
                rusqlite::params![unit.key, path, digest],
            )
            .map_err(db::sql)?;
        }
    }
    for key in &gone {
        db::remove_unit(&tx, key)?;
    }
    let passages: i64 = tx
        .query_row("SELECT count(*) FROM passages", [], |r| r.get(0))
        .map_err(db::sql)?;
    let updated_at = text::now_stamp();
    let milliseconds = started.elapsed().as_millis();
    for (key, value) in [
        ("updated_at", updated_at.clone()),
        ("update_ms", milliseconds.to_string()),
        ("units", units.len().to_string()),
        ("readers", READERS.to_string()),
    ] {
        tx.execute(
            "INSERT INTO meta VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [key, value.as_str()],
        )
        .map_err(db::sql)?;
    }
    tx.commit().map_err(db::sql)?;
    if !parsed.is_empty() || !gone.is_empty() {
        store
            .connection
            .execute_batch("INSERT INTO passages_fts(passages_fts) VALUES('optimize');")
            .map_err(db::sql)?;
    }
    drop(store);
    let bytes = std::fs::metadata(&path)
        .map(|m| m.len())
        .unwrap_or_default();
    Ok(StoreReceipt {
        store: kind,
        path,
        units: units.len(),
        changed: parsed.len(),
        removed: gone.len(),
        passages,
        bytes,
        milliseconds: started.elapsed().as_millis(),
        updated_at,
    })
}

/// One store as it stands, read without writing.
#[derive(Debug, Clone, Serialize)]
pub struct StoreStatus {
    pub store: StoreKind,
    pub path: PathBuf,
    pub built: bool,
    pub passages: i64,
    pub units: i64,
    pub bytes: u64,
    pub updated_at: Option<String>,
    pub update_ms: Option<String>,
}

pub fn status(stores: &Path) -> Result<Vec<StoreStatus>> {
    status_for(stores, &spoken_side(None))
}

/// Health is filtered before opening a store, including absent or corrupt private stores.
pub fn status_for(stores: &Path, side: &SpokenSide) -> Result<Vec<StoreStatus>> {
    StoreKind::ALL
        .iter()
        .filter(|&&kind| side.allows_store(kind))
        .map(|&kind| {
            if kind.is_index() {
                return collections::status(kind, &collections::Indexes::for_side(stores, side));
            }
            let path = kind.file(stores);
            let Some(db) = db::Db::open_read(&path)? else {
                return Ok(StoreStatus {
                    store: kind,
                    path,
                    built: false,
                    passages: 0,
                    units: 0,
                    bytes: 0,
                    updated_at: None,
                    update_ms: None,
                });
            };
            let count = |table: &str| -> Result<i64> {
                db.connection
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                    .map_err(db::sql)
            };
            Ok(StoreStatus {
                store: kind,
                built: true,
                passages: count("passages")?,
                units: count("sources")?,
                bytes: std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or_default(),
                updated_at: db.meta("updated_at"),
                update_ms: db.meta("update_ms"),
                path,
            })
        })
        .collect()
}

/// Whether this session may read his spoken words, and why.
#[derive(Debug, Clone, Serialize)]
pub struct SpokenSide {
    pub identity: CallerIdentity,
    pub allowed: bool,
    pub reason: String,
}

impl SpokenSide {
    pub fn allows_store(&self, kind: StoreKind) -> bool {
        kind != StoreKind::Voice || self.allowed
    }
}

/// Shared caller resolution. Declarations can narrow access, never promote a worker.
pub fn spoken_side(directive: Option<&Path>) -> SpokenSide {
    let folder = std::env::current_dir().unwrap_or_default();
    let mut roots = std::env::var_os("LORENGINE_CAMPAIGN_ROOTS")
        .map(|v| std::env::split_paths(&v).collect::<Vec<_>>())
        .unwrap_or_default();
    // An override cannot remove the institutional campaign boundary.
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(home).join("06_memory/runs"));
    }
    let caller = crate::source_readers::Caller::from_environment(folder, roots);
    spoken_side_for(&caller, directive)
}

/// A named note permits a direct read outside Lorengine, never a wider lookup here.
pub fn spoken_side_for(
    caller: &crate::source_readers::Caller,
    _directive: Option<&Path>,
) -> SpokenSide {
    let identity = crate::source_readers::identity_for(caller);
    SpokenSide {
        identity,
        allowed: identity == CallerIdentity::Own,
        reason: match identity {
            CallerIdentity::Own => "his own verified session or terminal",
            CallerIdentity::Worker => "campaign or agent caller",
            CallerIdentity::Unknown => "unverified caller",
        }
        .into(),
    }
}

/// Shared observation boundary for census, policy explain/find and source opening.
/// Call before filesystem access, traversal, counting or serializing a record. `declared_side`
/// comes from the admitted policy, never from the request. Unknown sides fail closed.
pub fn may_observe_source(side: &SpokenSide, path: &Path, declared_side: &str) -> bool {
    if !path.is_absolute() || !matches!(declared_side, "working" | "private") {
        return false;
    }
    if side.allowed {
        return true;
    }
    if declared_side != "working" {
        return false;
    }
    // Lexical check first: a denied private path does not need filesystem observation.
    if crate::source_readers::caller::private_path(path) {
        return false;
    }
    // Resolve existing aliases and existing ancestors of missing descendants.
    let mut ancestor = path;
    while !ancestor.as_os_str().is_empty() {
        if let Ok(real) = ancestor.canonicalize() {
            return !crate::source_readers::caller::private_path(&real);
        }
        let Some(parent) = ancestor.parent() else {
            break;
        };
        ancestor = parent;
    }
    false
}

/// All query-store readers use this guard before opening private storage.
pub(crate) fn open_for(
    stores: &Path,
    kind: StoreKind,
    side: &SpokenSide,
) -> Result<Option<db::Db>> {
    if !side.allows_store(kind) || kind.is_index() {
        return Ok(None);
    }
    db::Db::open_read(&kind.file(stores))
}

/// Open an answer source only after checking its side. Workers never open private material,
/// even if a stale result or an edited caller supplies its locator.
pub fn open_source(kind: StoreKind, passage: &Passage, side: &SpokenSide) -> Result<String> {
    String::from_utf8(source_bytes(kind, passage, side)?)
        .map_err(|_| Error::InvalidInput("source unavailable".into()))
}
/// Reject closed native/operator source access before locator, byte or fingerprint work.
pub(crate) fn validate_source_access(
    kind: StoreKind,
    passage: &Passage,
    side: &SpokenSide,
) -> Result<()> {
    if !side.allows_store(kind)
        || (!side.allowed
            && matches!(
                passage.kind.as_str(),
                "memory" | "conversation" | "chat" | "native_chat" | "typed"
            ))
        || !crate::source_readers::authored_passage_allowed(
            side.identity,
            passage.author.as_deref(),
            matches!(
                passage.kind.as_str(),
                "conversation" | "chat" | "native_chat" | "typed" | "reference"
            ),
        )
    {
        return Err(Error::InvalidInput(
            "source unavailable for this caller".into(),
        ));
    }
    Ok(())
}
pub(crate) fn source_bytes(
    kind: StoreKind,
    passage: &Passage,
    side: &SpokenSide,
) -> Result<Vec<u8>> {
    validate_source_access(kind, passage, side)?;
    // A session reference opens from the index (`collections::open_session`), never its transcript.
    if kind == StoreKind::Sessions {
        return Err(Error::InvalidInput(
            "source unavailable for this caller".into(),
        ));
    }
    let path = Path::new(&passage.path);
    if !may_observe_source(
        side,
        path,
        if kind == StoreKind::Voice {
            "private"
        } else {
            "working"
        },
    ) {
        return Err(Error::InvalidInput(
            "source unavailable for this caller".into(),
        ));
    }
    let resolved = path
        .canonicalize()
        .map_err(|_| Error::InvalidInput("source unavailable".into()))?;
    if !side.allowed && crate::source_readers::caller::private_path(&resolved) {
        return Err(Error::InvalidInput(
            "source unavailable for this caller".into(),
        ));
    }
    source::bounded_bytes(&resolved).ok_or_else(|| Error::InvalidInput("source unavailable".into()))
}

/// Checkpoint label interchange; model outputs cannot change permissions or source facts.
pub mod labels;
