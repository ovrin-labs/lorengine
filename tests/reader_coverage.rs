//! Reader coverage remains complete after an oversized record and across stores.
use lorengine::source_readers::{read_sources, Kind, SourceRoot};
use serde_json::json;
use std::{
    fs,
    io::Write,
    time::{Duration, UNIX_EPOCH},
};
#[test]
fn oversized_tool_record_does_not_drop_its_session_or_later_sessions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for i in 0..3 {
        let path = root.join(format!("s{i}.jsonl"));
        let mut file = fs::File::create(&path).unwrap();
        writeln!(file,"{}",json!({"sessionId":format!("session{i}"),"message":{"role":"user","content":format!("before{i}")}})).unwrap();
        if i == 2 {
            file.write_all(b"{\"message\":{\"role\":\"tool\",\"content\":\"")
                .unwrap();
            file.write_all(&vec![b'x'; 3 * 1024 * 1024]).unwrap();
            file.write_all(b"\"}}\n").unwrap();
        }
        writeln!(file,"{}",json!({"sessionId":format!("session{i}"),"message":{"role":"user","content":format!("after{i}")}})).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i))
            .unwrap();
    }
    let mut chunks = Vec::new();
    let census = read_sources(
        &[SourceRoot {
            kind: Kind::Claude,
            path: root.into(),
        }],
        |c| chunks.push(c),
    );
    let c = &census.roots[0];
    assert_eq!((c.read_files, c.discovered_files, c.his_turns), (3, 3, 6));
    assert_eq!(chunks[0].session_id, "claude:session2");
    assert_eq!(chunks[1].text, "after2");
    assert_eq!(c.omissions["line_budget"], 1);
    println!("oversized tool skipped; sessions=3/3 turns=6/6; newest session first; later turns retained");
}
#[test]
fn large_chat_export_streams_every_message_after_oversized_tool() {
    let temp = tempfile::tempdir().unwrap();
    let raw = temp.path().join("raw");
    fs::create_dir(&raw).unwrap();
    let mut file = fs::File::create(raw.join("session.json")).unwrap();
    file.write_all(b"{\"mapping\":{\"a\":{\"message\":{\"author\":{\"role\":\"tool\"},\"content\":{\"parts\":[\"").unwrap();
    file.write_all(&vec![b'x'; 17 * 1024 * 1024]).unwrap();
    file.write_all(b"\"]}}},\"z\":{\"message\":{\"id\":\"after\",\"author\":{\"role\":\"user\"},\"content\":{\"parts\":[\"retained after oversized tool\"]}}}},\"conversation_id\":\"planted-export\"}").unwrap();
    drop(file);
    let mut chunks = Vec::new();
    let census = read_sources(
        &[SourceRoot {
            kind: Kind::Chatgpt,
            path: temp.path().into(),
        }],
        |c| chunks.push(c),
    );
    assert_eq!(census.roots[0].read_files, 1);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].session_id, "chatgpt:planted-export");
    assert_eq!(census.roots[0].omissions["record_byte_budget"], 1);
    println!(
        "large export files=1/1 session=1/1 later operator turns=1/1 oversized record skipped"
    );
}

#[test]
fn selection_is_applied_before_opening_native_bodies() {
    use lorengine::source_readers::read_sources_selected;
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("selected.jsonl"), "{\"sessionId\":\"selected\",\"message\":{\"role\":\"user\",\"content\":\"planted selected intention\"}}\n").unwrap();
    fs::write(
        temp.path().join("excluded.jsonl"),
        "not JSON; must never be parsed",
    )
    .unwrap();
    let census = read_sources_selected(
        &[SourceRoot {
            kind: Kind::Claude,
            path: temp.path().into(),
        }],
        |_, path| path.file_name().unwrap() == "selected.jsonl",
        |_| {},
    );
    assert_eq!(
        (
            census.roots[0].read_files,
            census.roots[0].discovered_files,
            census.roots[0].his_turns
        ),
        (1, 1, 1)
    );
    assert!(!census.roots[0].omissions.contains_key("malformed_record"));
}
