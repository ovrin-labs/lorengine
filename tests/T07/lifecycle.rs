#[test]
fn composed_owned_process_lifecycle() {
    let result = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/lifecycle.py"))
        .env("T07_PROCESS_BINARY", env!("CARGO_BIN_EXE_t07-process"))
        .output().expect("owned integration lifecycle verifier");
    assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
}
