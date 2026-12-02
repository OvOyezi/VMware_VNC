#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    process::Command,
    time::{Duration, Instant},
};

fn check_failure(case: &str, text: &str) -> Duration {
    let dir = env::temp_dir().join(format!(
        "vmware-vnc-clipboard-{}-{case}",
        std::process::id()
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let xclip = dir.join("xclip");
    fs::write(
        &xclip,
        r#"#!/bin/sh
case "$3" in
    -in)
        if [ "$TEST_CASE" = stalled ]; then exec /bin/sleep 10; fi
        /bin/cat >/dev/null
        if [ "$TEST_CASE" = writer ]; then exit 3; fi
        exec /bin/sleep 10
        ;;
    -out)
        if [ "$TEST_CASE" = writer ]; then /bin/sleep 0.1; fi
        printf sample
        [ "$TEST_CASE" != reader ]
        ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(xclip, fs::Permissions::from_mode(0o700)).unwrap();
    let request = dir.join("request.json");
    let result = dir.join("result.json");
    let data = json!({"display":":0","clipboard_backend":"x11","text":text,"token":"test"});
    fs::write(&request, data.to_string()).unwrap();
    let started = Instant::now();
    let binary = env::var_os("CARGO_BIN_EXE_vmware-vnc-guest")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_vmware-vnc-guest").into());
    let status = Command::new(binary)
        .env("PATH", &dir)
        .env("TEST_CASE", case)
        .arg(request)
        .arg(&result)
        .status()
        .unwrap();
    let elapsed = started.elapsed();
    let reply: Value = serde_json::from_slice(&fs::read(result).unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(!status.success());
    assert_eq!(reply["verified"], false);
    elapsed
}

#[test]
fn failed_reader_cannot_verify_matching_output() {
    check_failure("reader", "sample");
}

#[test]
fn failed_writer_cannot_verify_previous_clipboard() {
    check_failure("writer", "sample");
}

#[test]
fn stalled_writer_gets_a_bounded_failure_receipt() {
    let elapsed = check_failure("stalled", &"x".repeat(512 * 1024));
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
}
