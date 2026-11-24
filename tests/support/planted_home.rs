// A planted home folder with every collection built: three query stores, a namespace index with
// a current source and its shadow, and session relations (agent and his) with a typed turn of his.
// Shared by the collection tests and the terminal view's tests (`include!`, so no inner docs).
use lorengine::light_store::LightStore;
use lorengine::query_stores::{self, Sources, StoreKind};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Planted words of his: they must never reach a worker, an unknown caller or a saved file.
pub const HIS_TYPED: &str = "zebrafinch typed wish for the Soliton mobile screen calendar";
pub const HIS_SPOKEN: &str = "zebrafinch spoken wish for the mobile screen calendar";
pub const SPEC: &str = "# Soliton Mobile screens\n\n## Calendar screen\nThe mobile calendar screen specification: Day, Three Days, Week and Month layouts.\nEach layout keeps the desktop palette.\n\n## Settings screen\nPairing lives on the settings screen.\n";
pub const AGENT: &str = "The mobile calendar screen specification is settled in MOBILE_SCREENS.md under Calendar screen.";

pub fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn chunk(id: &str, file_path: &str, content: &str, line: u32, extra: Value) -> Value {
    let mut chunk = json!({
        "id": id, "content_hash": blake3::hash(content.as_bytes()).to_hex().to_string(),
        "file_path": file_path, "corpus": "project", "chunk_type": "document",
        "language": "markdown", "symbol": null, "section_headers": ["Calendar screen"],
        "content": "", "line_start": line, "line_end": line + 1,
        "modified_at_unix_ms": 1_792_000_000_000i64, "indexed_at_unix_ms": 1_792_000_000_000i64,
        "session_id": null, "turn_start": null, "turn_end": null, "metadata": {}
    });
    for (key, value) in extra.as_object().unwrap() {
        chunk[key] = value.clone();
    }
    chunk
}

/// A light store holding the given chunks (created by the store's own schema).
fn light(path: &Path, chunks: &[(Value, &str)]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(LightStore::open(path).unwrap());
    let db = rusqlite::Connection::open(path).unwrap();
    for (chunk, content) in chunks {
        let file = chunk["file_path"].as_str().unwrap();
        db.execute("INSERT OR IGNORE INTO files VALUES(?1,'{}')", [file])
            .unwrap();
        db.execute(
            "INSERT INTO chunks VALUES(?1,?2,?3,?4,?5)",
            rusqlite::params![
                chunk["id"].as_str().unwrap(),
                chunk["content_hash"].as_str().unwrap(),
                file,
                content,
                chunk.to_string()
            ],
        )
        .unwrap();
    }
}

/// A session relation with one session reference and its agent message.
fn relation(path: &Path, transcript: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE sessions(id TEXT PRIMARY KEY, subject TEXT, first TEXT, last TEXT);
         CREATE TABLE session_campaign(session TEXT NOT NULL, unit TEXT NOT NULL, via TEXT NOT NULL, weight INTEGER NOT NULL);
         CREATE TABLE refs(session TEXT PRIMARY KEY, kind TEXT NOT NULL, source TEXT NOT NULL, digest TEXT NOT NULL);
         CREATE TABLE ref_text(session TEXT NOT NULL, part INTEGER NOT NULL, line INTEGER, at TEXT, body TEXT NOT NULL, PRIMARY KEY(session, part));
         CREATE VIRTUAL TABLE ref_fts USING fts5(body, content='ref_text', content_rowid='rowid');
         CREATE TABLE edges(session TEXT, path TEXT, operation TEXT, weight INTEGER, at TEXT);
         CREATE TABLE files(path TEXT, file_path TEXT);",
    )
    .unwrap();
    let session = "claude:11111111-2222-3333-4444-555555555555";
    db.execute(
        "INSERT INTO sessions VALUES(?1,'','2026-10-20T14:00:00Z','2026-10-20T15:30:00Z')",
        [session],
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_campaign VALUES(?1,'soliton/2026-10-20_mobile','cwd',3)",
        [session],
    )
    .unwrap();
    db.execute(
        "INSERT INTO refs VALUES(?1,'claude',?2,?3)",
        rusqlite::params![
            session,
            transcript.display().to_string(),
            blake3::hash(&fs::read(transcript).unwrap_or_default())
                .to_hex()
                .to_string()
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO ref_text VALUES(?1,0,NULL,NULL,'soliton/2026-10-20_mobile 02_ovrin/soliton/docs/MOBILE_SCREENS.md')",
        [session],
    )
    .unwrap();
    db.execute(
        "INSERT INTO ref_text VALUES(?1,1,7,'2026-10-20T15:20:00Z',?2)",
        [session, AGENT],
    )
    .unwrap();
    db.execute(
        "INSERT INTO edges VALUES(?1,'02_ovrin/soliton/docs/MOBILE_SCREENS.md','write',2,'2026-10-20T15:10:00Z')",
        [session],
    )
    .unwrap();
    db.execute_batch("INSERT INTO ref_fts(ref_fts) VALUES('rebuild');")
        .unwrap();
}

pub struct Home {
    pub dir: tempfile::TempDir,
}

impl Home {
    pub fn path(&self) -> &Path {
        self.dir.path()
    }
    pub fn stores(&self) -> PathBuf {
        self.path().join(".lorengine/stores")
    }
    pub fn spec(&self) -> PathBuf {
        self.path().join("02_ovrin/soliton/docs/MOBILE_SCREENS.md")
    }
    pub fn private(&self) -> PathBuf {
        self.path().join(".local/share/ovrin-private/lorengine")
    }
}

/// A home folder laid out as the namespace lays it out, with every collection built.
pub fn home() -> Home {
    let home = Home {
        dir: tempfile::tempdir().unwrap(),
    };
    let h = home.path();
    let sources = Sources::under_home(h);
    write(
        &sources.names,
        r#"[{"canonical":"Soliton"},{"canonical":"Lorengine"}]"#,
    );
    write(
        &sources.runs.join("soliton/2026-10-20_mobile/OUTCOME.md"),
        "# Soliton Mobile\n\n## Outcome\nThe mobile calendar screen follows its specification.\n",
    );
    write(
        &sources
            .voice
            .join("2026-10-20-2026-10-20-09_00/corrected_transcript.md"),
        &format!("# Corrected transcript\n\n---\n\n[0] {HIS_SPOKEN}.\n"),
    );
    write(
        &sources.agents,
        "# Rules\n\n## Mobile\nThe mobile calendar screen keeps the desktop palette.\n",
    );
    query_stores::update(&home.stores(), &sources, &StoreKind::STORES).unwrap();
    // The namespace: the current specification and its older candidate copy (a shadow).
    write(&home.spec(), SPEC);
    let shadow = "06_memory/runs/soliton/2026-10-01_old/work/T01/candidate/MOBILE_SCREENS.md";
    write(&h.join(shadow), SPEC);
    let calendar = "## Calendar screen\nThe mobile calendar screen specification: Day, Three Days, Week and Month layouts.\nEach layout keeps the desktop palette.";
    let digest = blake3::hash(SPEC.as_bytes()).to_hex().to_string();
    let reference = json!({"source_reference": {"schema_version": 1, "source_id": "admitted:x",
        "source_kind": "document", "admitted_path": "02_ovrin/soliton/docs/MOBILE_SCREENS.md",
        "admitted_blake3": digest, "original_path": null, "original_blake3": null,
        "locator": {"line_start": 3, "line_end": 5, "session_id": null, "turn_id": null,
            "segment_id": null, "start_ms": null, "end_ms": null},
        "standing": "unknown", "authority": "unknown", "supersedes": [], "annotations": {}}});
    light(
        &h.join(".lorengine/index/light.sqlite"),
        &[
            (
                chunk(
                    "spec",
                    "02_ovrin/soliton/docs/MOBILE_SCREENS.md",
                    calendar,
                    3,
                    reference,
                ),
                calendar,
            ),
            (chunk("shadow", shadow, calendar, 3, json!({})), calendar),
            (
                chunk(
                    "other",
                    "02_ovrin/soliton/docs/OPERATIONS.md",
                    "Backups run nightly.",
                    1,
                    json!({}),
                ),
                "Backups run nightly.",
            ),
        ],
    );
    write(
        &h.join(".lorengine/hook-working.json"),
        &json!({"schema": 1, "store": h.join(".lorengine/index/light.sqlite")}).to_string(),
    );
    // Sessions: the agent store (every caller) and his own store with a typed turn of his.
    let transcript = h.join(".claude/projects/-home/11111111-2222-3333-4444-555555555555.jsonl");
    write(&transcript, "{\"type\":\"assistant\"}\n");
    let typed = chunk(
        "typed",
        "/transcript.jsonl:line:4#reader-segment=m:part:0:0",
        HIS_TYPED,
        4,
        json!({"corpus": "conversation", "chunk_type": "conversation",
            "session_id": "claude:11111111-2222-3333-4444-555555555555",
            "metadata": {"author": "operator", "layer": "typed", "kind": "claude",
                "event_time": "2026-10-20T14:05:00Z",
                "source_locator": format!("{}:line:4", transcript.display())}}),
    );
    for side in ["agent", "private"] {
        let store = home.private().join(format!("{side}.sqlite"));
        if side == "private" {
            light(&store, &[(typed.clone(), HIS_TYPED)]);
        } else {
            light(&store, &[]);
        }
        relation(
            &home.private().join(format!("{side}.relations.sqlite")),
            &transcript,
        );
        write(
            &home.private().join(format!("hook-{side}.json")),
            &json!({"schema": 1, "store": store}).to_string(),
        );
    }
    home
}

