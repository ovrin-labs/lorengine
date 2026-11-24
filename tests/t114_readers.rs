use lorengine::source_readers::{mask, read_sources, Author, Kind, Layer, SourceRoot};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};
fn fixture() -> tempfile::TempDir {
    match std::env::var_os("T114_TEST_ROOT") {
        Some(root) => tempfile::tempdir_in(root).unwrap(),
        None => tempfile::tempdir().unwrap(),
    }
}
fn put(root: &Path, name: &str, text: &str) {
    let p = root.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}
fn root(t: &tempfile::TempDir, kind: Kind, sub: &str) -> SourceRoot {
    SourceRoot {
        kind,
        path: t.path().join(sub),
    }
}
#[test]
fn native_formats_roles_malformed_and_masking() {
    let t = fixture();
    put(t.path(), "claude/a.jsonl", concat!(
        "{\"sessionId\":\"s\",\"uuid\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"synthetic intent\"}}\n",
        "{\"sessionId\":\"s\",\"uuid\":\"2\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"synthetic answer\"}]}}\n",
        "{\"sessionId\":\"s\",\"uuid\":\"3\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"content\":\"API_KEY=planted-secret\"}]}}\n",
        "{\"message\":{\"role\":\"developer\",\"content\":\"instruction\"}}\n",
        "{\"message\":{\"role\":\"mystery\",\"content\":\"unknown\"}}\n", "{bad}\n"));
    put(t.path(), "codex/b.jsonl", concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"cs\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"id\":\"u\",\"content\":[{\"type\":\"input_text\",\"text\":\"user text\"}]}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"answer\"}]}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"output\":\"Bearer planted-secret\"}}\n",
        "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"system\",\"content\":\"system\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"duplicate\"}}\n", "bad\n"));
    put(t.path(), "chatgpt/raw/chat.json", &json!({"conversation_id":"gpt", "mapping": {
        "u":{"message":{"id":"u","author":{"role":"user"},"content":{"parts":["human"]}}},
        "a":{"message":{"id":"a","author":{"role":"assistant"},"content":{"parts":["answer"]}}},
        "t":{"message":{"id":"t","author":{"role":"tool"},"content":{"parts":["token: planted-secret"]}}},
        "s":{"message":{"author":{"role":"system"},"content":{"parts":["instructions"]}}}
    }}).to_string());
    put(
        t.path(),
        "voice/n/transcript.json",
        &json!({"segments":[
        {"id":0,"chunk_id":0,"source":"microphone","speaker_id":"You","text":"voice"},
        {"id":0,"chunk_id":2,"source":"loopback","speaker_id":"other","text":"unknown speaker"}
    ],"total_chunks":4})
        .to_string(),
    );
    let roots = [
        root(&t, Kind::Claude, "claude"),
        root(&t, Kind::Codex, "codex"),
        root(&t, Kind::Chatgpt, "chatgpt"),
        root(&t, Kind::Voxtype, "voice"),
    ];
    let mut chunks = Vec::new();
    let census = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(chunks.len(), 4);
    assert_eq!(census.roots[0].omissions["malformed_record"], 1);
    assert_eq!(census.roots[1].omissions["malformed_record"], 1);
    assert_eq!(
        chunks
            .iter()
            .filter(|c| c.author == Author::Operator)
            .count(),
        4
    );
    assert_eq!(
        census
            .roots
            .iter()
            .map(|c| c.omissions.get("assistant_turn").copied().unwrap_or(0))
            .sum::<u64>(),
        3
    );
    assert_eq!(
        census
            .roots
            .iter()
            .map(|c| c.omissions.get("tool_output").copied().unwrap_or(0))
            .sum::<u64>(),
        3
    );
    assert_eq!(
        census
            .roots
            .iter()
            .map(|c| c.omissions.get("unattributed_text").copied().unwrap_or(0))
            .sum::<u64>(),
        2
    );
    assert!(chunks
        .iter()
        .all(|c| !c.text.contains("planted-secret") && !c.id.is_empty() && !c.locator.is_empty()));
    assert!(chunks.iter().all(|c| c.layer == Layer::Original));
    let encoded = serde_json::to_string(&census).unwrap();
    assert!(!encoded.contains("human") && !encoded.contains("answer"));
    let first: Vec<_> = chunks.iter().map(|c| c.id.clone()).collect();
    let mut second = Vec::new();
    read_sources(&roots, |c| second.push(c.id));
    assert_eq!(first, second);
}
fn correction_fixture(t: &tempfile::TempDir, corrupt: bool) -> Vec<SourceRoot> {
    let source = t.path().join("corrected/n/transcript.json");
    put(
        t.path(),
        "corrected/n/transcript.json",
        &json!({"segments":[{"chunk_id":0,"source":"microphone","speaker_id":"You","text":"raw"}]})
            .to_string(),
    );
    let text="# Corrected\n\n- synthetic header\n\n---\n\n[0] corrected voice\n## Editorial ledger\neditor contribution\n";
    put(t.path(), "corrected/n/corrected_transcript.md", text);
    let digest = if corrupt {
        "0".repeat(64)
    } else {
        format!("{:x}", Sha256::digest(text.as_bytes()))
    };
    put(t.path(),"corrected/n/corrections.json", &json!({"source":{"kind":"voxtype","path":source,"ref":"voxtype:n","units":1},"outputs":{"corrected_transcript.md":digest}}).to_string());
    vec![
        root(t, Kind::Voxtype, "corrected"),
        root(t, Kind::CorrectedVoice, "corrected"),
    ]
}
#[test]
fn corrected_preference_dedup_and_editorial_boundary() {
    let t = fixture();
    let roots = correction_fixture(&t, false);
    let mut chunks = Vec::new();
    let c = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(c.roots[0].omissions["superseded_by_corrected"], 1);
    assert_eq!(
        chunks
            .iter()
            .filter(|c| c.author == Author::Operator && c.layer == Layer::Corrected)
            .count(),
        1
    );
    assert_eq!(c.roots[1].omissions["editor_text"], 2);
    assert!(chunks.iter().all(|c| c.author == Author::Operator));
    assert!(!chunks.iter().any(|c| c.text == "raw"));
    assert_eq!(chunks[0].text, "corrected voice");
}
#[test]
fn invalid_correction_does_not_hide_original() {
    let t = fixture();
    let roots = correction_fixture(&t, true);
    let mut chunks = Vec::new();
    let c = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(c.roots[1].omissions["correction_hash_mismatch"], 1);
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].text, "raw");
    assert_eq!(chunks[0].layer, Layer::Original);
}
#[test]
fn deterministic_unicode_chunking_and_secret_boundary() {
    let t = fixture();
    let text = format!(
        "{}\nAuthorization: Bearer planted-secret\n{}",
        "é".repeat(5000),
        "字".repeat(5000)
    );
    put(
        t.path(),
        "v/n/transcript.json",
        &json!({"segments":[{"source":"microphone","speaker_id":"You","chunk_id":0,"text":text}]})
            .to_string(),
    );
    let roots = [root(&t, Kind::Voxtype, "v")];
    let mut chunks = Vec::new();
    read_sources(&roots, |c| chunks.push(c));
    assert_eq!(chunks.len(), 3);
    assert!(chunks
        .iter()
        .all(|c| c.text.chars().count() <= 4096 && !c.text.contains("planted-secret")));
    assert_eq!(
        chunks.iter().map(|c| c.text.clone()).collect::<String>(),
        mask(&text)
    );
    let mut second = Vec::new();
    read_sources(&roots, |c| second.push(c.id));
    assert_eq!(
        second,
        chunks.iter().map(|c| c.id.clone()).collect::<Vec<_>>()
    );
    assert!(!mask(
        "-----BEGIN RSA PRIVATE KEY-----\nplanted-secret\n-----END RSA PRIVATE KEY-----"
    )
    .contains("planted-secret"));
    for s in [
        "key = planted-secret",
        "api_key = planted-secret",
        "token: planted-secret",
        "Bearer planted-secret",
        "sk-planted-secret",
        "https://user:planted-secret@host",
    ] {
        assert!(!mask(s).contains("planted-secret"));
    }
}
#[test]
fn readonly_sources_and_symlink_omission() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let t = fixture();
    put(t.path(), "v/n/transcript.json", "{\"segments\":[]}");
    let p = t.path().join("v/n/transcript.json");
    let before = fs::read(&p).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(p.parent().unwrap(), fs::Permissions::from_mode(0o555)).unwrap();
    symlink(&p, t.path().join("v/link.json")).unwrap();
    let roots = [root(&t, Kind::Voxtype, "v")];
    let c = read_sources(&roots, |_| panic!("empty source must emit no text"));
    assert_eq!(c.roots[0].omissions["symlink_skipped"], 1);
    assert_eq!(c.roots[0].omissions["empty_segments"], 1);
    assert_eq!(before, fs::read(&p).unwrap());
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o444
    );
    fs::set_permissions(p.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
}
#[test]
fn missing_root_and_unknown_provenance_explicit() {
    let t = fixture();
    put(t.path(), "v/n/transcript.json", "broken");
    let c = read_sources(
        &[
            root(&t, Kind::Voxtype, "v"),
            root(&t, Kind::Codex, "absent"),
        ],
        |_| {},
    );
    assert_eq!(c.roots[0].omissions["malformed_json"], 1);
    assert!(!c.roots[1].present);
    assert_eq!(c.roots[1].omissions["missing_root"], 1);
}

fn rewrite_correction(
    t: &tempfile::TempDir,
    text: &str,
    units: u64,
    native_texts: &[&str],
) -> Vec<SourceRoot> {
    let source = t.path().join("corrected/n/transcript.json");
    let segments: Vec<_> = native_texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            json!({
                "chunk_id":i*2,"source":"microphone","speaker_id":"You","text":text
            })
        })
        .collect();
    put(
        t.path(),
        "corrected/n/transcript.json",
        &json!({"segments":segments}).to_string(),
    );
    put(t.path(), "corrected/n/corrected_transcript.md", text);
    put(t.path(), "corrected/n/corrections.json", &json!({
        "source":{"kind":"voxtype","path":source,"ref":"voxtype:n","units":units,"first_index":0},
        "outputs":{"corrected_transcript.md":format!("{:x}",Sha256::digest(text.as_bytes()))}
    }).to_string());
    vec![
        root(t, Kind::Voxtype, "corrected"),
        root(t, Kind::CorrectedVoice, "corrected"),
    ]
}
#[test]
fn corrected_multiline_keeps_exact_paragraphs_and_segment_provenance() {
    let t = fixture();
    // Indexed first line is physical line 7; continuation at line 8 was silently
    // discarded before the fix. Line 10 is a second paragraph in the same unit.
    let body = "corrected first\ncontinued second\n\nparagraph third";
    let text = format!("# Corrected\n\n- synthetic header\n\n---\n\n[0] {body}\n");
    let roots = rewrite_correction(&t, &text, 1, &["raw first"]);
    let mut chunks = Vec::new();
    let c = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0].text, body);
    assert_eq!(chunks[0].author, Author::Operator);
    assert_eq!(chunks[0].layer, Layer::Corrected);
    assert!(chunks[0].locator.ends_with(":line:7"));
    assert_eq!(chunks[0].segment_id, "segment:0:0");
    assert!(!c.roots[1]
        .omissions
        .contains_key("unindexed_corrected_portion"));
    assert_eq!(c.roots[0].omissions["superseded_by_corrected"], 1);
    let mut original = Vec::new();
    read_sources(&roots[..1], |c| original.push(c));
    assert_eq!(original[0].source_id, chunks[0].source_id);
    assert_eq!(original[0].session_id, chunks[0].session_id);
    assert_eq!(original[0].message_id, chunks[0].message_id);
    let mut second = Vec::new();
    read_sources(&roots, |c| second.push(c.id));
    assert_eq!(second, vec![chunks[0].id.clone()]);
}
#[test]
fn incomplete_correction_preserves_all_native_units() {
    let t = fixture();
    let roots = rewrite_correction(
        &t,
        "[0] corrected first\ncontinuation\n",
        2,
        &["raw first", "raw second"],
    );
    let mut chunks = Vec::new();
    let c = read_sources(&roots, |c| chunks.push(c));
    assert_eq!(c.roots[1].omissions["correction_unit_count_mismatch"], 1);
    assert!(!c.roots[0].omissions.contains_key("superseded_by_corrected"));
    assert_eq!(
        chunks.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
        vec!["raw first", "raw second"]
    );
    assert!(chunks
        .iter()
        .all(|c| c.author == Author::Operator && c.layer == Layer::Original));
    assert_eq!(c.roots[0].by_author[&Author::Operator], 2);
    assert_eq!(c.roots[0].by_layer[&Layer::Original], 2);
    assert_eq!(c.roots[1].chunks, 0);
}
#[test]
fn duplicate_and_wrong_indices_never_suppress_native_units() {
    let t = fixture();
    for (text, reason) in [
        (
            "[0] corrected first\n[0] duplicated index\n",
            "duplicate_corrected_unit",
        ),
        (
            "[0] corrected first\n[2] incorrect index\n",
            "correction_unit_count_mismatch",
        ),
        ("[0] \n[1] corrected second\n", "empty_corrected_unit"),
        // Manifest claims one unit while native has two; hash/count alone must
        // not hide the second unit even when the declared count matches text.
        (
            "[0] corrected first\n",
            "correction_native_unit_count_mismatch",
        ),
    ] {
        let declared = if reason == "correction_native_unit_count_mismatch" {
            1
        } else {
            2
        };
        let roots = rewrite_correction(&t, text, declared, &["raw first", "raw second"]);
        let mut chunks = Vec::new();
        let c = read_sources(&roots, |c| chunks.push(c));
        assert_eq!(c.roots[1].omissions[reason], 1);
        assert!(!c.roots[0].omissions.contains_key("superseded_by_corrected"));
        assert_eq!(
            chunks.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["raw first", "raw second"]
        );
        assert!(chunks
            .iter()
            .all(|c| c.author == Author::Operator && c.layer == Layer::Original));
        assert_eq!(c.roots[1].chunks, 0);
    }
}
#[test]
fn corrected_multiline_masks_secrets_and_keeps_editor_boundary() {
    let t = fixture();
    let roots=rewrite_correction(&t,"[0] corrected first\nkey = planted-secret\n\nparagraph third\n## Editorial ledger\neditor continuation\n",1,&["raw first"]);
    let mut chunks = Vec::new();
    read_sources(&roots, |c| chunks.push(c));
    assert_eq!(
        chunks[0].text,
        "corrected first\n[MASKED]\n\nparagraph third"
    );
    assert_eq!(chunks[0].author, Author::Operator);
    assert_eq!(chunks[0].layer, Layer::Corrected);
    assert!(chunks.iter().all(|c| !c.text.contains("planted-secret")));
    assert_eq!(chunks.len(), 1);
}
