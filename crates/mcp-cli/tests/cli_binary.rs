//! Process-level e2e: the actual `lbap` binary prints exactly one JSON
//! document and exits with the stable code (the println path the library
//! tests bypass).

use std::process::Command;

#[test]
fn binary_version_prints_one_json_doc_and_exits_zero() {
    let out = Command::new(env!("CARGO_BIN_EXE_lbap"))
        .arg("version")
        .output()
        .expect("spawn lbap");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("exactly one JSON document on stdout");
    assert_eq!(doc["name"], "lbap");
    assert!(stderr_is_empty(&out.stderr), "stdout is the contract");
}

#[test]
fn binary_transport_failure_exits_two_with_json_on_stdout() {
    let out = Command::new(env!("CARGO_BIN_EXE_lbap"))
        .args(["--base-url", "http://127.0.0.1:9", "runs", "list"])
        .output()
        .expect("spawn lbap");
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("JSON failure doc on stdout");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["exit"], 2);
}

#[test]
fn binary_usage_error_exits_one_with_json_on_stdout() {
    let out = Command::new(env!("CARGO_BIN_EXE_lbap"))
        .arg("no-such-command")
        .output()
        .expect("spawn lbap");
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: serde_json::Value =
        serde_json::from_str(stdout.trim()).expect("JSON usage doc on stdout");
    assert_eq!(doc["exit"], 1);
}

fn stderr_is_empty(stderr: &[u8]) -> bool {
    stderr.iter().all(|b| b.is_ascii_whitespace())
}
