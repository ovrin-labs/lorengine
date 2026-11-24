//! An unreadable directory never aborts a checkpoint; all words are planted.
use lorengine::{
    config::{Config, EmbeddingBackendKind},
    engine::Engine,
    indexer,
    light_store::LightStore,
    store::Store,
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

fn put(root: &Path, name: &str, text: &str) {
    let p = root.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}
fn fixture() -> (tempfile::TempDir, Config) {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path(),
        "ovrin.build.json",
        include_str!("fixtures/namespace-v3.json"),
    );
    put(
        t.path(),
        "04_zavent/lorengine/src/lib.rs",
        "pub fn current() {}\n",
    );
    let mut c = Config::default();
    c.indexing.policy_v2 = true;
    c.indexing.namespace_manifest = Some(t.path().join("ovrin.build.json"));
    c.corpus.roots = vec![".".into()];
    c.indexing.store = "light".into();
    c.embedding.backend = EmbeddingBackendKind::Hashing;
    (t, c)
}
/// Mode 000 folder like an overlay work directory; restored on drop so the fixture can be cleaned.
struct Locked(std::path::PathBuf);
impl Locked {
    fn plant(root: &Path) -> Self {
        let dir = root.join("04_zavent/lorengine/src/runtime/overlay-work/work");
        put(&dir, "hidden.rs", "pub fn hidden() {}\n");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        Self(dir)
    }
}
impl Drop for Locked {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
    }
}
fn names(root: &Path) -> Vec<String> {
    LightStore::open(&Store::with_backend(root, true).light_path())
        .unwrap()
        .files()
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect()
}
fn assert_skipped(census: &lorengine::policy_v2::PolicyCensus) {
    assert_eq!(
        census.pruned_by_rule.get("unreadable"),
        Some(&1),
        "{census:?}"
    );
}

#[test]
fn unreadable_directory_is_skipped_counted_and_named_on_the_fresh_path() {
    if fs::read_dir("/root").is_ok() {
        return; // permission bits do not bind this caller
    }
    let (t, c) = fixture();
    let _locked = Locked::plant(t.path());
    let census = indexer::census(t.path(), &c, &[t.path().into()]).unwrap();
    assert_skipped(&census);
    let manifest = Engine::open(t.path(), c)
        .unwrap()
        .update(&[])
        .unwrap()
        .unwrap();
    assert_skipped(manifest.policy_census.as_ref().unwrap());
    assert!(manifest
        .omissions
        .iter()
        .any(|o| o.path.ends_with("overlay-work/work") && o.detail.contains("unreadable")));
    let stored = names(t.path());
    assert!(
        stored.iter().any(|p| p.ends_with("src/lib.rs")),
        "{stored:?}"
    );
    assert!(!stored.iter().any(|p| p.contains("hidden")));
}

#[test]
fn unreadable_directory_is_skipped_on_the_incremental_path_over_existing_state() {
    if fs::read_dir("/root").is_ok() {
        return;
    }
    let (t, c) = fixture();
    let engine = Engine::open(t.path(), c.clone()).unwrap();
    engine.update(&[]).unwrap().unwrap();
    // Existing live state, then a folder becomes unreadable and another source changes.
    let _locked = Locked::plant(t.path());
    put(
        t.path(),
        "04_zavent/lorengine/src/next.rs",
        "pub fn next() {}\n",
    );
    let manifest = engine.update(&[]).unwrap().unwrap();
    assert_skipped(manifest.policy_census.as_ref().unwrap());
    let stored = names(t.path());
    assert!(
        stored.iter().any(|p| p.ends_with("src/next.rs")),
        "{stored:?}"
    );
    assert!(stored.iter().any(|p| p.ends_with("src/lib.rs")));
    assert!(manifest
        .omissions
        .iter()
        .any(|o| o.path.ends_with("overlay-work/work") && o.detail.contains("unreadable")));
    // Repeated and scoped checkpoints recount the boundary rather than accumulating it.
    let again = engine.update(&[]).unwrap().unwrap();
    assert_skipped(again.policy_census.as_ref().unwrap());
    let scoped = engine
        .update(&[t.path().join("04_zavent/lorengine/src")])
        .unwrap()
        .unwrap();
    assert_skipped(scoped.policy_census.as_ref().unwrap());
    assert_eq!(
        scoped
            .omissions
            .iter()
            .filter(|o| o.detail.contains("unreadable directory"))
            .count(),
        1
    );
    // Once readable again, the boundary leaves the census and its source is read.
    drop(_locked);
    let open = engine.update(&[]).unwrap().unwrap();
    let census = open.policy_census.unwrap();
    assert_eq!(census.pruned_by_rule.get("unreadable"), None);
    assert!(!open
        .omissions
        .iter()
        .any(|o| o.detail.contains("unreadable directory")));
    assert!(names(t.path()).iter().any(|p| p.ends_with("hidden.rs")));
}
