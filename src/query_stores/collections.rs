//! Two collections read from the engine's own indexes instead of a query store: the namespace
//! (the working index, read with the engine's word planes and subject gate, never a model) and
//! past agent sessions (session references with their agents' words; his typed turns on his
//! side only). Both answer through `ask` exactly like the stores, so every front sees one order.
//!
//! The indexes are built by the checkpoint (`lorengine update`), never here; reads never write.
use super::{
    ask::{Hit, Interpretation},
    text, Passage, SpokenSide, StoreKind, StoreStatus,
};
use crate::{
    light_store::LightStore,
    source_readers::CallerIdentity,
    subject::Subject,
    types::{Chunk, ChunkType},
    Error, Result,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How long one collection read may take before it answers with what it has (today's setting).
const READ_BUDGET: Duration = Duration::from_secs(20);
/// Code passages read by full-text rank before they are ranked by what they name (today's setting).
const CODE_POOL: usize = 400;
/// Code passages read by meaning, and most offered by meaning per question (today's settings).
const MEANING_POOL: usize = 24;
const MEANING_SHOWN: usize = 3;
/// Cosine below which a code passage is not near enough in meaning to offer (today's setting:
/// on the index's static embedder, unrelated code sat at 0.34 to 0.38 and related code at 0.44 to
/// 0.61 on the questions looked at).
const MEANING_FLOOR: f32 = 0.42;
/// Characters of a session's agent message kept as its passage, around the subject (today's setting).
const EXCERPT_CHARS: usize = 1200;

fn sql(error: rusqlite::Error) -> Error {
    Error::Storage(format!("collection: {error}"))
}

/// Where the two index collections are read from, settled once per caller.
#[derive(Debug, Clone, Default)]
pub struct Indexes {
    /// The working index (`light.sqlite`) the hook's working side reads.
    pub working: Option<PathBuf>,
    /// The folder the working index's relative paths are under.
    pub root: PathBuf,
    /// The session words store whose relation holds the session references: his own store for
    /// his session, the agent store for everyone else.
    pub sessions: Option<PathBuf>,
    /// Whether his typed turns are read from `sessions` (his session only).
    pub typed: bool,
}

fn settings_store(variable: &str, fallback: PathBuf) -> Option<PathBuf> {
    let settings = std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or(fallback);
    crate::instant_hooks::resolve_store_path(Some(&settings), None).ok()
}

impl Indexes {
    /// The installed indexes beside a stores folder (`<home>/.lorengine/stores`), as the hook
    /// settings name them; each side's settings variable overrides its default file.
    pub fn for_side(stores: &Path, side: &SpokenSide) -> Self {
        let state = stores.parent().unwrap_or(stores).to_path_buf();
        let working = settings_store(
            "LORENGINE_WORKING_SETTINGS",
            state.join("hook-working.json"),
        )
        .or_else(|| Some(state.join("index/light.sqlite")).filter(|p| p.is_file()));
        let root = working
            .as_deref()
            .and_then(index_root)
            .or_else(|| state.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        // His private folder beside the state folder's home (`<home>/.lorengine/stores`).
        let private = state
            .parent()
            .unwrap_or(&state)
            .join(".local/share/ovrin-private/lorengine");
        let own = side.identity == CallerIdentity::Own && side.allowed;
        let sessions = if own {
            settings_store(
                "LORENGINE_PRIVATE_SETTINGS",
                private.join("hook-private.json"),
            )
        } else {
            settings_store("LORENGINE_AGENT_SETTINGS", private.join("hook-agent.json"))
        };
        Self {
            working,
            root,
            sessions,
            typed: own,
        }
    }
}

/// `<root>/.lorengine/index/<file>` gives `<root>`.
fn index_root(store: &Path) -> Option<PathBuf> {
    let state = store.parent()?.parent()?;
    (state.file_name()? == ".lorengine").then(|| state.parent().map(Path::to_path_buf))?
}

fn readonly(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sql)?;
    connection
        .busy_timeout(Duration::from_secs(2))
        .map_err(sql)?;
    Ok(connection)
}

fn regular(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

fn modified_stamp(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let at = time::OffsetDateTime::from(modified)
        .to_offset(time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC));
    Some(format!(
        "{} {:02}:{:02}:{:02}",
        text::iso(at.date()),
        at.hour(),
        at.minute(),
        at.second()
    ))
}

/// One index collection as it stands, read without writing.
pub fn status(kind: StoreKind, indexes: &Indexes) -> Result<StoreStatus> {
    let path = match kind {
        StoreKind::Namespace => indexes.working.clone(),
        StoreKind::Sessions => indexes
            .sessions
            .as_deref()
            .map(crate::planes::episodes::relation_path),
        _ => None,
    };
    let empty = |path: PathBuf| StoreStatus {
        store: kind,
        path,
        built: false,
        passages: 0,
        units: 0,
        bytes: 0,
        updated_at: None,
        update_ms: None,
    };
    let Some(path) = path else {
        return Ok(empty(PathBuf::new()));
    };
    if !regular(&path) {
        return Ok(empty(path));
    }
    let connection = readonly(&path)?;
    let count =
        |query: &str| -> Result<i64> { connection.query_row(query, [], |r| r.get(0)).map_err(sql) };
    let (units, passages) = if kind == StoreKind::Namespace {
        let counts: Option<(i64, i64)> = connection
            .query_row(
                "SELECT json_extract(manifest,'$.file_count'),json_extract(manifest,'$.chunk_count') FROM store_info WHERE singleton=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(sql)?;
        match counts {
            Some(counts) => counts,
            None => (
                count("SELECT count(*) FROM files")?,
                count("SELECT count(*) FROM chunks")?,
            ),
        }
    } else {
        (
            count("SELECT count(*) FROM refs")?,
            count("SELECT count(*) FROM ref_text WHERE part>0")?,
        )
    };
    Ok(StoreStatus {
        store: kind,
        built: true,
        passages,
        units,
        bytes: std::fs::metadata(&path)
            .map(|m| m.len())
            .unwrap_or_default(),
        updated_at: modified_stamp(&path),
        update_ms: None,
        path,
    })
}

/// What one index collection found for a question.
pub(super) struct Found {
    pub hits: Vec<Hit>,
    pub subject: Subject,
    pub as_of: Option<String>,
}

/// Whether a passage passes the question's date, project and kind filters, as the stores' SQL does.
fn passes(reading: &Interpretation, store: StoreKind, passage: &Passage) -> bool {
    let first = passage.date.as_deref();
    let last = passage.date_end.as_deref().or(first);
    if !reading.dates.is_empty()
        && !reading.dates.iter().any(|d| {
            first.is_some_and(|f| f <= d.as_str()) && last.is_some_and(|l| l >= d.as_str())
        })
    {
        return false;
    }
    if let Some(from) = &reading.from {
        if last.is_none_or(|l| l < from.as_str()) {
            return false;
        }
    }
    if let Some(to) = &reading.to {
        if first.is_none_or(|f| f > to.as_str()) {
            return false;
        }
    }
    if !reading.projects.is_empty()
        && !reading
            .projects
            .iter()
            .any(|p| passage.projects.contains(p))
    {
        return false;
    }
    let kinds: Vec<&String> = reading
        .kinds
        .iter()
        .filter(|k| super::ask::store_has_kind(store, k))
        .collect();
    reading.kinds.is_empty() || kinds.iter().any(|k| **k == passage.kind)
}

/// The question's subject words, as the hook reads a prompt; a question naming only a project
/// is about that project.
fn wording(reading: &Interpretation) -> String {
    if reading.terms.is_empty() {
        reading.projects.join(" ")
    } else {
        reading.terms.join(" ")
    }
}

/// The namespace: the working index read by the engine's word planes (the words as asked, the
/// subject's most specific concepts together, its variant spellings), shadows and older copies
/// left out so the current source is never replaced by its copy.
pub(super) fn namespace(
    indexes: &Indexes,
    reading: &Interpretation,
    pool: usize,
    side: &SpokenSide,
) -> Result<Option<Found>> {
    let Some(path) = indexes.working.as_deref().filter(|p| regular(p)) else {
        return Ok(None);
    };
    let deadline = Instant::now() + READ_BUDGET;
    let store = LightStore::open_read_only(path, deadline)?.for_caller(side.identity);
    let as_of = modified_stamp(path);
    let documents: u64 = store
        .connection
        .query_row(
            "SELECT coalesce(json_extract(manifest,'$.chunk_count'),0) FROM store_info WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .unwrap_or(0);
    let words = wording(reading);
    let subject = if words.is_empty() {
        Subject::default()
    } else {
        let vocabulary = crate::prepared_query::StoreVocabulary {
            store: &store,
            documents,
        };
        Subject::of(&words, Some(&vocabulary))
    };
    if subject.is_empty() {
        return Ok(Some(Found {
            hits: Vec::new(),
            subject,
            as_of,
        }));
    }
    let mut ids = Vec::new();
    let mut seen = BTreeSet::new();
    // A question naming only a project asks for that project's files, newest indexed first.
    let mut by_place = Vec::new();
    if reading.terms.is_empty() {
        let mut named = store
            .connection
            .prepare("SELECT id FROM chunks WHERE file_path LIKE ?1 ORDER BY rowid DESC LIMIT ?2")
            .map_err(sql)?;
        for project in &reading.projects {
            for id in named
                .query_map(
                    rusqlite::params![format!("%/{project}/%"), pool as i64],
                    |r| r.get::<_, String>(0),
                )
                .map_err(sql)?
            {
                by_place.push(id.map_err(sql)?);
            }
        }
    }
    for list in [
        store.search_subject(&subject, pool)?,
        store.search_prompt(&words, pool)?,
        store.search_variants(&subject, &words, pool)?,
        by_place,
    ] {
        for id in list {
            if seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }
    let about_tests = reading.terms.iter().any(|w| {
        matches!(
            w.as_str(),
            "test" | "tests" | "testing" | "fixture" | "fixtures"
        )
    });
    let mut copies = store
        .connection
        .prepare_cached(
            "SELECT file_path FROM chunks WHERE content_hash=?1 AND file_path<>?2 LIMIT 8",
        )
        .map_err(sql)?;
    let mut hits = Vec::new();
    for id in ids {
        if Instant::now() >= deadline {
            break;
        }
        let Some(chunk) = store.chunk(&id)? else {
            continue;
        };
        if crate::instant_hooks::is_shadow(&chunk.file_path)
            || (!about_tests && crate::instant_hooks::is_test_material(&chunk.file_path))
        {
            continue;
        }
        let absolute = indexes.root.join(&chunk.file_path);
        if !side.allowed && crate::source_readers::caller::private_path(&absolute) {
            continue;
        }
        let mine = chunk.modified_at_unix_ms;
        let newer = copies
            .query_map([&chunk.content_hash, &chunk.file_path], |r| {
                r.get::<_, String>(0)
            })
            .map_err(sql)?
            .flatten()
            .any(|other| {
                !crate::instant_hooks::is_shadow(&other)
                    && changed_ms(&indexes.root.join(&other)).is_some_and(|t| t > mine)
            });
        if newer {
            continue;
        }
        let passage = file_passage(&chunk, &absolute, &indexes.root);
        if passes(reading, StoreKind::Namespace, &passage) {
            hits.push(Hit::found(StoreKind::Namespace, passage, None));
        }
    }
    Ok(Some(Found {
        hits,
        subject,
        as_of,
    }))
}

/// Code and scripts by what a question would name: the question's words matched against each code
/// passage's path words, description, declared names, comments and identifiers (built at the
/// checkpoint), so a script reached by none of the question's wording in its text is still found.
/// One passage per file, best first; a passage off the question's subject is not offered.
pub(super) fn code(
    indexes: &Indexes,
    reading: &Interpretation,
    words: &[String],
    wanted: usize,
    side: &SpokenSide,
) -> Result<Option<Found>> {
    let Some(path) = indexes.working.as_deref().filter(|p| regular(p)) else {
        return Ok(None);
    };
    let deadline = Instant::now() + READ_BUDGET;
    let store = LightStore::open_read_only(path, deadline)?.for_caller(side.identity);
    let as_of = modified_stamp(path);
    let documents: u64 = store
        .connection
        .query_row(
            "SELECT coalesce(json_extract(manifest,'$.chunk_count'),0) FROM store_info WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?
        .unwrap_or(0);
    let pool = CODE_POOL;
    let subject = if words.is_empty() {
        Subject::default()
    } else {
        let vocabulary = crate::prepared_query::StoreVocabulary {
            store: &store,
            documents,
        };
        Subject::of(&words.join(" "), Some(&vocabulary))
    };
    if subject.is_empty() {
        return Ok(Some(Found {
            hits: Vec::new(),
            subject,
            as_of,
        }));
    }
    let about_tests = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "test" | "tests" | "testing" | "fixture" | "fixtures"
        )
    });
    // Per file name, its best passage: the one whose file's path and description name the most
    // of the subject, then the best full-text rank. A tool copied into several campaigns under
    // one name is offered once.
    let mut best: std::collections::BTreeMap<String, (usize, f64, crate::prepared_query::CodeHit)> =
        Default::default();
    for found in store.search_code(words, pool)? {
        let name = found
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&found.path)
            .to_owned();
        let named = subject
            .coverage(&format!("{}\n{}", found.terms.head, found.terms.symbols))
            .matched;
        // Code is offered for what it names: a passage whose path, description and declared
        // names hold none of the subject is not.
        if named == 0 {
            continue;
        }
        if best
            .get(&name)
            .is_some_and(|(n, r, _)| (*n, -*r) >= (named, -found.rank))
        {
            continue;
        }
        best.insert(name, (named, found.rank, found));
    }
    let mut ranked: Vec<_> = best.into_values().collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.total_cmp(&b.1)));
    let mut hits = Vec::new();
    for (_, rank, found) in ranked {
        if Instant::now() >= deadline || hits.len() >= wanted {
            break;
        }
        if crate::instant_hooks::is_shadow(&found.path)
            || (!about_tests && crate::instant_hooks::is_test_material(&found.path))
        {
            continue;
        }
        let absolute = indexes.root.join(&found.path);
        if !side.allowed && crate::source_readers::caller::private_path(&absolute) {
            continue;
        }
        let coverage = subject.coverage(&store.code_terms_of(&found)?.text());
        if !(subject.about(&coverage) && subject.agrees(&coverage)) {
            continue;
        }
        let Some(chunk) = store.chunk(&found.id)? else {
            continue;
        };
        let passage = file_passage(&chunk, &absolute, &indexes.root);
        if passes(reading, StoreKind::Namespace, &passage) {
            hits.push(Hit::found(StoreKind::Namespace, passage, Some(rank)));
        }
    }
    // Code by meaning: passages whose vectors lie near the question's, for code that writes a
    // thing in other words than the question ("temp" for temperature). They fill the code places
    // (half the answer) the passages found by name leave, after them, one file each.
    let floor = crate::subject::setting("ASK_MEANING_FLOOR", MEANING_FLOOR);
    let room = wanted
        .div_ceil(2)
        .saturating_sub(hits.len())
        .min(MEANING_SHOWN);
    let mut by_meaning = Vec::new();
    let name_of = |path: &str| path.rsplit('/').next().unwrap_or(path).to_owned();
    let mut listed: BTreeSet<String> = hits.iter().map(|h| name_of(&h.passage.path)).collect();
    let near = if room == 0 {
        Vec::new()
    } else {
        store.code_by_meaning(&words.join(" "), MEANING_POOL, deadline)?
    };
    for (found, score) in near {
        if by_meaning.len() >= room || score < floor {
            break;
        }
        if !listed.insert(name_of(&found.path))
            || crate::instant_hooks::is_shadow(&found.path)
            || (!about_tests && crate::instant_hooks::is_test_material(&found.path))
        {
            continue;
        }
        let absolute = indexes.root.join(&found.path);
        if !side.allowed && crate::source_readers::caller::private_path(&absolute) {
            continue;
        }
        let Some(chunk) = store.chunk(&found.id)? else {
            continue;
        };
        let passage = file_passage(&chunk, &absolute, &indexes.root);
        if passes(reading, StoreKind::Namespace, &passage) {
            by_meaning.push(Hit::found(
                StoreKind::Namespace,
                passage,
                Some(-f64::from(score)),
            ));
        }
    }
    hits.extend(by_meaning);
    Ok(Some(Found {
        hits,
        subject,
        as_of,
    }))
}

fn changed_ms(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64,
    )
}

fn day_of_ms(ms: i64) -> (Option<String>, Option<String>) {
    if ms <= 0 {
        return (None, None);
    }
    let at = std::time::UNIX_EPOCH + Duration::from_millis(ms as u64);
    let (date, clock) = text::file_date(at);
    (Some(text::iso(date)), Some(clock))
}

/// A working-index passage with its file's origin.
fn file_passage(chunk: &Chunk, absolute: &Path, root: &Path) -> Passage {
    let path = absolute.display().to_string();
    let (date, time) = day_of_ms(chunk.modified_at_unix_ms);
    let (project, _) = crate::instant_hooks::place_in(&path, root);
    let name = absolute
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let section = chunk
        .symbol
        .clone()
        .or_else(|| chunk.section_headers.last().cloned())
        .unwrap_or_default();
    Passage {
        indexed_blake3: chunk
            .source_reference
            .as_ref()
            .map(|r| r.admitted_blake3.clone())
            .filter(|d| !d.is_empty()),
        author: chunk.metadata.get("author").cloned(),
        kind: if chunk.chunk_type == ChunkType::Code {
            "code"
        } else {
            "document"
        }
        .into(),
        projects: project.into_iter().collect(),
        date_end: date.clone(),
        date,
        time,
        reference: name,
        category: text::clip(&section, 120),
        standing: "current".into(),
        text: chunk.content.clone(),
        path,
        line: chunk.line_start,
        locator: String::new(),
    }
}

/// Past agent sessions: session references whose search card or agent messages the question's
/// words reach (agent words only, for every caller), and on his side his typed turns.
pub(super) fn sessions(
    indexes: &Indexes,
    reading: &Interpretation,
    pool: usize,
    side: &SpokenSide,
) -> Result<Option<Found>> {
    let Some(store) = indexes.sessions.as_deref() else {
        return Ok(None);
    };
    let relation_file = crate::planes::episodes::relation_path(store);
    if !regular(&relation_file) {
        return Ok(None);
    }
    let as_of = modified_stamp(&relation_file);
    let words = wording(reading);
    let subject = if words.is_empty() {
        Subject::default()
    } else {
        Subject::of(&words, None)
    };
    let mut hits = Vec::new();
    let relation = readonly(&relation_file)?;
    // Sessions whose agent messages hold the subject's concepts together first, then any of
    // them; a session's search card names its campaigns, so the question's projects find it.
    let mut queries: Vec<String> = [subject.all_of(3), subject.all_of(2), subject.any_of()]
        .into_iter()
        .flatten()
        .collect();
    if let Some(projects) = any_word(&reading.projects) {
        queries.push(match subject.any_of() {
            Some(any) => format!("({projects}) AND ({any})"),
            None => projects,
        });
    }
    let mut sessions = Vec::new();
    {
        let mut found = relation
            .prepare("SELECT t.session FROM ref_fts JOIN ref_text t ON t.rowid=ref_fts.rowid WHERE ref_fts MATCH ?1 ORDER BY ref_fts.rank LIMIT ?2")
            .map_err(sql)?;
        let mut seen = BTreeSet::new();
        'queries: for query in queries {
            for row in found
                .query_map(rusqlite::params![query, (pool * 4) as i64], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(sql)?
            {
                let session = row.map_err(sql)?;
                if seen.insert(session.clone()) {
                    sessions.push(session);
                }
                if sessions.len() >= pool {
                    break 'queries;
                }
            }
        }
    }
    let own = own_caller(side);
    for session in sessions {
        if let Some(mut passage) = reference_passage(&relation, &session, &subject, own)? {
            // A session is about the projects its campaigns name and those its agent's words name.
            let body = passage.text.to_lowercase();
            for project in &reading.projects {
                if !passage.projects.contains(project) && body.contains(project.as_str()) {
                    passage.projects.push(project.clone());
                }
            }
            if passes(reading, StoreKind::Sessions, &passage) {
                hits.push(Hit::found(StoreKind::Sessions, passage, None));
            }
        }
    }
    // His typed turns: only for his own session, read through the core's caller guard.
    if indexes.typed && side.allowed && !subject.is_empty() && regular(store) {
        let deadline = Instant::now() + READ_BUDGET;
        let typed = LightStore::open_read_only(store, deadline)?.for_caller(side.identity);
        let mut seen = BTreeSet::new();
        for id in typed
            .search_subject(&subject, pool)?
            .into_iter()
            .chain(typed.search_prompt(&words, pool)?)
        {
            if Instant::now() >= deadline || !seen.insert(id.clone()) {
                continue;
            }
            let Some(chunk) = typed.chunk(&id)? else {
                continue;
            };
            if chunk.metadata.get("layer").map(String::as_str) != Some("typed")
                || !crate::source_readers::chunk_allowed(side.identity, &chunk)
            {
                continue;
            }
            let mut passage = typed_passage(&chunk);
            let body = passage.text.to_lowercase();
            passage.projects = reading
                .projects
                .iter()
                .filter(|p| body.contains(p.as_str()))
                .cloned()
                .collect();
            if passes(reading, StoreKind::Sessions, &passage) {
                hits.push(Hit::found(StoreKind::Sessions, passage, None));
            }
        }
    }
    Ok(Some(Found {
        hits,
        subject,
        as_of,
    }))
}

/// The words as an FTS any-of query (quoted, each once).
fn any_word(words: &[String]) -> Option<String> {
    let mut seen = BTreeSet::new();
    let quoted: Vec<String> = words
        .iter()
        .map(|w| w.replace('"', ""))
        .filter(|w| !w.is_empty() && seen.insert(w.clone()))
        .map(|w| format!("\"{w}\""))
        .collect();
    (!quoted.is_empty()).then(|| quoted.join(" OR "))
}

/// His own seat: the only caller a session reference shows its transcript and reopen command to
/// (OD-2026-10-29-03). A worker cannot tell his seats' sessions from its own without reading his
/// transcripts, so every reference reaches a worker without them.
fn own_caller(side: &SpokenSide) -> bool {
    side.allowed && side.identity == CallerIdentity::Own
}

/// A session's first and last moments as his own days and its start time.
fn session_days(
    first: &Option<String>,
    last: &Option<String>,
) -> (Option<String>, Option<String>, Option<String>) {
    let local = |at: &Option<String>| at.as_deref().and_then(text::local_day);
    let start = local(first);
    let end = local(last);
    (
        start.as_ref().map(|(d, _)| text::iso(*d)),
        end.map(|(d, _)| text::iso(d)),
        start.map(|(_, t)| t),
    )
}

/// How to reopen a session in its own harness.
fn reopen(kind: &str, session: &str) -> String {
    let id = session.split_once(':').map_or(session, |(_, id)| id);
    match kind {
        "claude" => format!("claude --resume {id}"),
        _ => format!("codex resume {id}"),
    }
}

type ReferenceRow = (String, String, Option<String>, Option<String>);

fn reference_row(relation: &Connection, session: &str) -> Result<Option<ReferenceRow>> {
    relation
        .prepare_cached("SELECT r.kind,r.source,s.first,s.last FROM refs r LEFT JOIN sessions s ON s.id=r.session WHERE r.session=?1")
        .map_err(sql)?
        .query_row([session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()
        .map_err(sql)
}

fn campaigns_of(relation: &Connection, session: &str) -> Result<Vec<String>> {
    relation
        .prepare_cached(
            "SELECT unit FROM session_campaign WHERE session=?1 ORDER BY weight DESC, unit LIMIT 3",
        )
        .map_err(sql)?
        .query_map([session], |r| r.get(0))
        .map_err(sql)?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql)
}

/// A session reference as one passage: the agent message that names most of the question's
/// words (the latest on a tie), dated by the session's span. Agent words only.
fn reference_passage(
    relation: &Connection,
    session: &str,
    subject: &Subject,
    own: bool,
) -> Result<Option<Passage>> {
    let Some((kind, source, first, last)) = reference_row(relation, session)? else {
        return Ok(None);
    };
    // The agent message covering most of the question's subject; the latest on a tie.
    let mut best: Option<(f32, Option<i64>, String)> = None;
    for row in relation
        .prepare_cached("SELECT line,body FROM ref_text WHERE session=?1 AND part>0 ORDER BY part")
        .map_err(sql)?
        .query_map([session], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sql)?
    {
        let (line, body) = row.map_err(sql)?;
        let share = subject.coverage(&body).share;
        if best.as_ref().is_none_or(|b| share >= b.0) {
            best = Some((share, line, body));
        }
    }
    let Some((_, line, body)) = best else {
        return Ok(None);
    };
    let units = campaigns_of(relation, session)?;
    let mut projects: Vec<String> = units
        .iter()
        .filter_map(|u| u.split('/').next())
        .map(text::project_key)
        .collect();
    projects.dedup();
    let (date, date_end, time) = session_days(&first, &last);
    let text = if subject.is_empty() {
        text::clip(&body, EXCERPT_CHARS)
    } else {
        subject.passage(&body, EXCERPT_CHARS)
    };
    Ok(Some(Passage {
        indexed_blake3: None,
        author: Some("agent".into()),
        kind: "reference".into(),
        projects,
        date,
        date_end,
        time,
        reference: session.to_owned(),
        category: units.join(", "),
        standing: "reference".into(),
        // A worker's excerpt carries quoted speech as a mark, as the saved file does.
        text: if own {
            text
        } else {
            text::without_quotes(&text)
        },
        path: if own { source } else { String::new() },
        line: line.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
        locator: if own {
            reopen(&kind, session)
        } else {
            String::new()
        },
    }))
}

/// One of his typed turns, located by its session and transcript line.
fn typed_passage(chunk: &Chunk) -> Passage {
    let locator = chunk
        .metadata
        .get("source_locator")
        .cloned()
        .unwrap_or_else(|| chunk.file_path.clone());
    let locator = locator.split('#').next().unwrap_or_default().to_owned();
    let (path, line) = match locator.split_once(":line:") {
        Some((path, line)) => (path.to_owned(), line.parse().unwrap_or(0)),
        None => (locator.clone(), 0),
    };
    let session = chunk.session_id.clone().unwrap_or_default();
    let kind = chunk
        .metadata
        .get("kind")
        .cloned()
        .unwrap_or_else(|| session.split(':').next().unwrap_or_default().to_owned());
    let (date, time) = match chunk
        .metadata
        .get("event_time")
        .and_then(|at| text::local_day(at))
    {
        Some((day, clock)) => (Some(text::iso(day)), Some(clock)),
        None => (chunk.metadata.get("period").cloned(), None),
    };
    Passage {
        indexed_blake3: None,
        author: chunk.metadata.get("author").cloned(),
        kind: "typed".into(),
        projects: Vec::new(),
        date_end: date.clone(),
        date,
        time,
        reference: session.clone(),
        category: String::new(),
        standing: "typed".into(),
        text: chunk.content.clone(),
        path,
        line,
        locator: reopen(&kind, &session),
    }
}

/// A session source opened in place: the reference as the index holds it (its span, campaigns,
/// files touched, reopen command and every agent message kept), or his typed turn on his side.
/// The transcript itself reopens in its harness; it is never read for another caller.
pub fn open_session(
    indexes: &Indexes,
    passage: &Passage,
    side: &SpokenSide,
) -> Result<super::SourceProjection> {
    let unavailable = || Error::InvalidInput("source unavailable for this caller".into());
    let location = super::SourceLocation::JsonLine {
        line: passage.line,
        pointer: None,
    };
    if passage.kind == "typed" {
        if !(indexes.typed && side.allowed && side.identity == CallerIdentity::Own) {
            return Err(unavailable());
        }
        return Ok(super::SourceProjection {
            text: Some(format!("{}\nReopen: {}", passage.text, passage.locator)),
            location,
            comparison: super::SourceComparison::Unknown,
            indexed_blake3: None,
            current_blake3: String::new(),
            truncated: false,
        });
    }
    let relation_file = indexes
        .sessions
        .as_deref()
        .map(crate::planes::episodes::relation_path)
        .filter(|p| regular(p))
        .ok_or_else(unavailable)?;
    let relation = readonly(&relation_file)?;
    let session = passage.reference.as_str();
    let (kind, source, first, last) = reference_row(&relation, session)?.ok_or_else(unavailable)?;
    let digest: String = relation
        .query_row("SELECT digest FROM refs WHERE session=?1", [session], |r| {
            r.get(0)
        })
        .map_err(sql)?;
    let mut out = vec![
        format!(
            "{} session {session}",
            if kind == "claude" {
                "Claude Code"
            } else {
                "Codex"
            }
        ),
        format!(
            "Ran {} to {} UTC",
            first.as_deref().unwrap_or("unknown"),
            last.as_deref().unwrap_or("unknown")
        ),
    ];
    let units = campaigns_of(&relation, session)?;
    if !units.is_empty() {
        out.push(format!("Campaign {}", units.join(", ")));
    }
    let own = own_caller(side);
    if own {
        out.push(format!("Reopen: {}", reopen(&kind, session)));
        out.push(format!("Transcript: {source}"));
    }
    let touched: Vec<String> = relation
        .prepare_cached("SELECT DISTINCT COALESCE(f.file_path,e.path),e.operation FROM edges e LEFT JOIN files f ON f.path=e.path WHERE e.session=?1 ORDER BY e.weight DESC, e.path LIMIT 12")
        .map_err(sql)?
        .query_map([session], |r| {
            Ok(format!("{} ({})", r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(sql)?
        .collect::<std::result::Result<_, _>>()
        .map_err(sql)?;
    if !touched.is_empty() {
        out.push("Touched:".into());
        out.extend(touched.into_iter().map(|t| format!("  {t}")));
    }
    out.push(String::new());
    out.push("Its agent wrote:".into());
    for row in relation
        .prepare_cached(
            "SELECT line,at,body FROM ref_text WHERE session=?1 AND part>0 ORDER BY part",
        )
        .map_err(sql)?
        .query_map([session], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(sql)?
    {
        let (line, at, body) = row.map_err(sql)?;
        out.push(format!(
            "— record {} · {}",
            line.map_or("unknown".into(), |n| n.to_string()),
            at.as_deref().unwrap_or("time unknown")
        ));
        out.push(if own {
            body
        } else {
            text::without_quotes(&body)
        });
    }
    // The transcript is compared with its indexed digest on his side only; another caller never
    // touches his session files.
    let (comparison, current) = if side.allowed && side.identity == CallerIdentity::Own {
        match digest_of(Path::new(&source)) {
            Some(current) if current == digest => (super::SourceComparison::Same, current),
            Some(current) => (super::SourceComparison::Changed, current),
            None => (super::SourceComparison::Unknown, String::new()),
        }
    } else {
        (super::SourceComparison::Unknown, String::new())
    };
    Ok(super::SourceProjection {
        text: Some(out.join("\n")),
        location,
        comparison,
        indexed_blake3: Some(digest).filter(|d| !d.is_empty()),
        current_blake3: current,
        truncated: false,
    })
}

fn digest_of(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relation() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE refs(session TEXT PRIMARY KEY, kind TEXT, source TEXT, digest TEXT);
             CREATE TABLE sessions(id TEXT PRIMARY KEY, subject TEXT, first TEXT, last TEXT);
             CREATE TABLE ref_text(session TEXT, part INTEGER, line INTEGER, at TEXT, body TEXT);
             CREATE TABLE session_campaign(session TEXT, unit TEXT, via TEXT, weight INTEGER);
             INSERT INTO refs VALUES('claude:s-1','claude','/home/x/.claude/projects/p/s-1.jsonl','d');
             INSERT INTO sessions VALUES('claude:s-1','', '2026-10-28T23:40:00Z','2026-10-29T01:10:00Z');
             INSERT INTO ref_text VALUES('claude:s-1',0,NULL,NULL,'card');
             INSERT INTO ref_text VALUES('claude:s-1',1,7,NULL,'The hook latency fell; you asked \u{201c}keep it\u{201d} here.');
             INSERT INTO session_campaign VALUES('claude:s-1','lorengine/2026-10-28_answers','cwd',3);",
        )
        .unwrap();
        c
    }

    #[test]
    fn a_worker_reference_carries_no_transcript_path_or_reopen_command() {
        let subject = Subject::of("hook latency", None);
        let relation = relation();
        let worker = reference_passage(&relation, "claude:s-1", &subject, false)
            .unwrap()
            .unwrap();
        assert!(
            worker.path.is_empty() && worker.locator.is_empty(),
            "{worker:?}"
        );
        assert!(worker.text.contains("[quote withheld]") && !worker.text.contains("keep it"));
        assert_eq!(worker.category, "lorengine/2026-10-28_answers");
        assert_eq!(worker.line, 7);
        let own = reference_passage(&relation, "claude:s-1", &subject, true)
            .unwrap()
            .unwrap();
        assert!(own.path.ends_with("s-1.jsonl"));
        assert_eq!(own.locator, "claude --resume s-1");
    }

    #[test]
    fn a_session_is_dated_by_his_own_day() {
        let (date, _, time) = session_days(
            &Some("2026-10-28T23:40:00Z".into()),
            &Some("2026-10-29T01:10:00Z".into()),
        );
        let (day, clock) = text::local_day("2026-10-28T23:40:00Z").unwrap();
        assert_eq!(date, Some(text::iso(day)));
        assert_eq!(time, Some(clock));
        // A fixed offset is read as written.
        let (day, clock) = text::local_day("2026-10-29T01:10:00+00:00").unwrap();
        let (same, again) = text::local_day("2026-10-28T21:10:00-04:00").unwrap();
        assert_eq!((day, clock), (same, again));
    }
}
