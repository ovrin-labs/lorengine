#[path = "first_class.rs"]
mod fixture;
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Instant,
};

#[test]
#[ignore = "explicit 200-process kernel-size measurement"]
fn kernel_size_hook_speed() {
    let root = std::env::var_os("T32_SCRATCH")
        .map(std::path::PathBuf::from)
        .expect("T32_SCRATCH names task scratch");
    let db = fixture::fixture(&root.join("kernel"), 6000, 10);
    let call = || {
        let start = Instant::now();
        let mut command = Command::new(env!("CARGO_BIN_EXE_lorengine-instant-hook"));
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("LORENGINE_") {
                command.env_remove(key);
            }
        }
        let mut child = command
            .arg("claude")
            .env("LORENGINE_HOOKS_ENABLED", "1")
            .env("LORENGINE_WORKING_STORE", &db)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&fixture::event())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        let elapsed = start.elapsed().as_secs_f64() * 1000.;
        assert!(output.status.success());
        let response = serde_json::from_slice(&output.stdout).unwrap();
        assert!(
            !fixture::entries(&response).is_empty(),
            "empty result: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        elapsed
    };
    let first = call();
    let mut times = (0..200).map(|_| call()).collect::<Vec<_>>();
    times.sort_by(f64::total_cmp);
    let mut connection = rusqlite::Connection::open(&db).unwrap();
    let source = root.join("kernel/source-0.txt");
    let old = std::fs::read_to_string(&source).unwrap();
    let mut lines = old.lines().map(str::to_owned).collect::<Vec<_>>();
    lines[0].push_str(" checkpoint");
    std::fs::write(&source, lines.join("\n")).unwrap();
    let vector = lorengine::embedder::Embedder::embed_batch(
        &lorengine::embedder::HashingEmbedder::new(64, "lorengine-hashing-v1".into()),
        &lines[..1],
    )
    .unwrap()
    .remove(0);
    let hash = blake3::hash(lines[0].as_bytes()).to_hex().to_string();
    let tx = connection.transaction().unwrap();
    tx.execute("UPDATE chunks SET content=?1,content_hash=?2,metadata=json_set(metadata,'$.content_hash',?2) WHERE id='file-0-chunk-0'",
        rusqlite::params![lines[0],hash]).unwrap();
    tx.execute(
        "UPDATE vectors SET data=?1 WHERE chunk_id='file-0-chunk-0'",
        [lorengine::light_store::encode_vector(&vector, 64).unwrap()],
    )
    .unwrap();
    tx.execute("UPDATE store_info SET manifest=json_set(manifest,'$.generation_id','fixture-after-update')",[]).unwrap();
    tx.commit().unwrap();
    drop(connection);
    let updated = call();
    println!("files=6000 chunks=60000 dimensions=64 calls=200/200 nonempty p50_ms={:.3} p95_ms={:.3} first_ms={first:.3} after_update_ms={updated:.3}; reference=14ms; OS cache not flushed",times[99],times[189]);
    assert!(times[99] <= 20., "p50 {}", times[99]);
    assert!(times[189] <= 100., "p95 {}", times[189]);
}
