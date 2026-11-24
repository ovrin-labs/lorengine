#[test]
fn real_process_lifecycle_and_bounded_source_observation() {
    let result = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/verify.py"))
        .output()
        .expect("run private lifecycle verifier");
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
