//! One SQLite file per store: passages with a word index, the sources they came from, and a receipt.
use crate::{error::IoContext, Error, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::Serialize;
use std::{
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) fn sql(error: rusqlite::Error) -> Error {
    Error::Storage(format!("query store: {error}"))
}

/// Schema version of every query store; a different version is rebuilt from its sources.
pub const SCHEMA: i64 = 1;

/// One passage, the unit a question returns: what it says, when, and where on disk.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Passage {
    /// Byte receipt captured with this indexed answer, never refreshed while opening its source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indexed_blake3: Option<String>,
    /// Explicit source authorship where recorded. Missing attribution is never invented.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Kind within the store (campaign, result, task, passage, ledger, decision, memory, rule …).
    pub kind: String,
    /// Project keys named by the passage (lowercase letters and digits).
    pub projects: Vec<String>,
    /// First date (`YYYY-MM-DD`) the passage belongs to.
    pub date: Option<String>,
    /// Last date for spans (a campaign); otherwise the same as `date`.
    pub date_end: Option<String>,
    /// Clock time `HH:MM` where known.
    pub time: Option<String>,
    /// Identifier: decision id, campaign, note label, memory file, skill name.
    pub reference: String,
    /// Ledger category or decision kind, where present.
    pub category: String,
    /// Standing or stance, where present.
    pub standing: String,
    pub text: String,
    /// Absolute source path the reader opens to check.
    pub path: String,
    /// 1-based line in `path` (0 when the source has no lines).
    pub line: u32,
    /// Finer locator: segment and character, JSON pointer, table row.
    pub locator: String,
}

pub(crate) struct Db {
    pub connection: Connection,
}

impl Db {
    /// Opens or creates a private store file and its schema; a store of another schema is reset.
    pub fn open_write(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).at(parent)?;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).at(parent)?;
        }
        match fs::symlink_metadata(path) {
            Ok(meta) if !meta.is_file() || meta.file_type().is_symlink() => {
                return Err(Error::Storage("unsafe query store path".into()))
            }
            Ok(_) => {}
            Err(_) => {
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .at(path)?;
            }
        }
        let connection = Connection::open(path).map_err(sql)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(5))
            .map_err(sql)?;
        connection
            .execute_batch("PRAGMA journal_mode=DELETE;")
            .map_err(sql)?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql)?;
        if version != SCHEMA {
            connection
                .execute_batch(
                    "DROP TABLE IF EXISTS passages_fts; DROP TABLE IF EXISTS passages;
                     DROP TABLE IF EXISTS sources; DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS source_bytes;",
                )
                .map_err(sql)?;
        }
        connection
            .execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS sources(unit TEXT PRIMARY KEY, fingerprint TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS source_bytes(unit TEXT NOT NULL,path TEXT NOT NULL,blake3 TEXT NOT NULL,PRIMARY KEY(unit,path));
                 CREATE INDEX IF NOT EXISTS source_bytes_path ON source_bytes(path);
                 CREATE TABLE IF NOT EXISTS passages(
                   id INTEGER PRIMARY KEY, unit TEXT NOT NULL, kind TEXT NOT NULL, projects TEXT NOT NULL,
                   date TEXT, date_end TEXT, time TEXT, reference TEXT NOT NULL, category TEXT NOT NULL,
                   standing TEXT NOT NULL, text TEXT NOT NULL, path TEXT NOT NULL, line INTEGER NOT NULL,
                   locator TEXT NOT NULL);
                 CREATE INDEX IF NOT EXISTS passages_unit ON passages(unit);
                 CREATE INDEX IF NOT EXISTS passages_date ON passages(date);
                 CREATE VIRTUAL TABLE IF NOT EXISTS passages_fts USING fts5(
                   text, content='passages', content_rowid='id', tokenize='porter unicode61');
                 CREATE TRIGGER IF NOT EXISTS passages_ai AFTER INSERT ON passages BEGIN
                   INSERT INTO passages_fts(rowid,text) VALUES(new.id,new.text); END;
                 CREATE TRIGGER IF NOT EXISTS passages_ad AFTER DELETE ON passages BEGIN
                   INSERT INTO passages_fts(passages_fts,rowid,text) VALUES('delete',old.id,old.text); END;
                 PRAGMA user_version={SCHEMA};"
            ))
            .map_err(sql)?;
        let has_author: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('passages') WHERE name='author')",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !has_author {
            connection
                .execute("ALTER TABLE passages ADD COLUMN author TEXT", [])
                .map_err(sql)?;
        }
        Ok(Self { connection })
    }

    /// Opens an existing store read-only; `None` when it has not been built.
    pub fn open_read(path: &Path) -> Result<Option<Self>> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {}
            Ok(_) => return Err(Error::Storage("unsafe query store path".into())),
            Err(_) => return Ok(None),
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sql)?;
        connection
            .busy_timeout(std::time::Duration::from_secs(2))
            .map_err(sql)?;
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql)?;
        if version != SCHEMA {
            return Ok(None);
        }
        // Passage rows and their source-byte receipts belong to one read snapshot.
        connection.execute_batch("BEGIN").map_err(sql)?;
        Ok(Some(Self { connection }))
    }

    pub fn fingerprints(&self) -> Result<std::collections::BTreeMap<String, String>> {
        let mut statement = self
            .connection
            .prepare("SELECT unit, fingerprint FROM sources")
            .map_err(sql)?;
        let rows = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        rows.collect::<std::result::Result<_, _>>().map_err(sql)
    }

    pub fn meta(&self, key: &str) -> Option<String> {
        self.connection
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .ok()
    }
}

/// Replaces one unit's passages and fingerprint inside an open transaction.
pub(crate) fn replace_unit(
    tx: &rusqlite::Transaction<'_>,
    unit: &str,
    fingerprint: &str,
    passages: &[Passage],
) -> Result<()> {
    tx.execute("DELETE FROM passages WHERE unit=?1", [unit])
        .map_err(sql)?;
    let mut insert = tx
        .prepare_cached(
            "INSERT INTO passages(unit,kind,projects,date,date_end,time,reference,category,standing,text,path,line,locator,author)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        )
        .map_err(sql)?;
    for p in passages {
        let projects = if p.projects.is_empty() {
            String::new()
        } else {
            format!(",{},", p.projects.join(","))
        };
        insert
            .execute(params![
                unit,
                p.kind,
                projects,
                p.date,
                p.date_end.as_ref().or(p.date.as_ref()),
                p.time,
                p.reference,
                p.category,
                p.standing,
                p.text,
                p.path,
                p.line,
                p.locator,
                p.author
            ])
            .map_err(sql)?;
    }
    tx.execute(
        "INSERT INTO sources VALUES(?1,?2) ON CONFLICT(unit) DO UPDATE SET fingerprint=excluded.fingerprint",
        params![unit, fingerprint],
    )
    .map_err(sql)?;
    Ok(())
}

pub(crate) fn remove_unit(tx: &rusqlite::Transaction<'_>, unit: &str) -> Result<()> {
    tx.execute("DELETE FROM source_bytes WHERE unit=?1", [unit])
        .map_err(sql)?;
    tx.execute("DELETE FROM passages WHERE unit=?1", [unit])
        .map_err(sql)?;
    tx.execute("DELETE FROM sources WHERE unit=?1", [unit])
        .map_err(sql)?;
    Ok(())
}

/// Reads one passage row in the column order of `PASSAGE_COLUMNS`.
pub(crate) const PASSAGE_COLUMNS: &str =
    "p.kind,p.projects,p.date,p.date_end,p.time,p.reference,p.category,p.standing,p.text,p.path,p.line,p.locator";

pub(crate) fn has_author(db: &Db) -> Result<bool> {
    db.connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('passages') WHERE name='author')",
            [],
            |r| r.get(0),
        )
        .map_err(sql)
}
pub(crate) fn passage_columns(db: &Db) -> Result<String> {
    Ok(format!(
        "{PASSAGE_COLUMNS},{}",
        if has_author(db)? { "p.author" } else { "NULL" }
    ))
}

pub(crate) fn passage_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Passage> {
    let projects: String = row.get(1)?;
    Ok(Passage {
        indexed_blake3: None,
        author: row.get(12)?,
        kind: row.get(0)?,
        projects: projects
            .split(',')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect(),
        date: row.get(2)?,
        date_end: row.get(3)?,
        time: row.get(4)?,
        reference: row.get(5)?,
        category: row.get(6)?,
        standing: row.get(7)?,
        text: row.get(8)?,
        path: row.get(9)?,
        line: row.get(10)?,
        locator: row.get(11)?,
    })
}

/// A store's word list (porter-stemmed, as its word index keeps them) for weighing a question's
/// subject the way the hook weighs a prompt's. The list is a view in the connection's own
/// temporary space, so a read-only store stays untouched.
pub(crate) struct StoreWords<'a> {
    db: &'a Db,
    documents: u64,
}

impl<'a> StoreWords<'a> {
    pub fn open(db: &'a Db) -> Option<Self> {
        db.connection
            .execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS temp.passage_terms
                 USING fts5vocab(main, passages_fts, row);",
            )
            .ok()?;
        let documents: i64 = db
            .connection
            .query_row("SELECT count(*) FROM passages", [], |r| r.get(0))
            .ok()?;
        Some(Self {
            db,
            documents: documents.max(0) as u64,
        })
    }
}

impl crate::subject::Vocabulary for StoreWords<'_> {
    fn documents(&self) -> Option<u64> {
        (self.documents > 0).then_some(self.documents)
    }
    fn starting_with(&self, prefix: &str, limit: usize) -> Option<Vec<(String, u64)>> {
        let mut statement = self
            .db
            .connection
            .prepare_cached(
                "SELECT term, doc FROM temp.passage_terms WHERE term >= ?1 AND term < ?2
                 ORDER BY term LIMIT ?3",
            )
            .ok()?;
        let upper = format!("{prefix}\u{10ffff}");
        let rows = statement
            .query_map(params![prefix, upper, limit as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
            })
            .ok()?;
        Some(rows.filter_map(std::result::Result::ok).collect())
    }
}

/// The two texts as one when one runs on into the other (a passage window overlapping the next) or
/// holds it; `None` when they do not overlap by at least `min` characters.
pub fn join_overlap(a: &str, b: &str, min: usize) -> Option<String> {
    if a.contains(b) {
        return Some(a.to_owned());
    }
    if b.contains(a) {
        return Some(b.to_owned());
    }
    let run_on = |first: &str, second: &str| -> Option<String> {
        let longest = first.len().min(second.len());
        (min..=longest).rev().find_map(|k| {
            let tail = first.get(first.len() - k..)?;
            let head = second.get(..k)?;
            (tail == head).then(|| format!("{first}{}", &second[k..]))
        })
    };
    run_on(a, b).or_else(|| run_on(b, a))
}

impl Passage {
    /// True when two passages come from the same place in the same source and overlap.
    pub fn overlaps(&self, other: &Passage) -> bool {
        self.path == other.path
            && self.line == other.line
            && self.kind == other.kind
            && join_overlap(&self.text, &other.text, 40).is_some()
    }
}
