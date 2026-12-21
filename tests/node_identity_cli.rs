//! `d2-server node-identity --print-fp` prints the node certificate fingerprint for hub enrollment.

#![cfg(feature = "quic")]

use std::process::Command;

fn print_fp(base: &std::path::Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_d2-server"))
        .args(["node-identity", "--quic-identity"])
        .arg(base)
        .arg("--print-fp")
        .output()
        .unwrap()
}

#[test]
fn node_identity_prints_one_stable_lowercase_hex_line() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().join("node");
    let first = print_fp(&base);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let text = String::from_utf8(first.stdout.clone()).unwrap();
    let line = text.strip_suffix('\n').expect("one newline-terminated line");
    assert_eq!(line.len(), 64);
    assert!(line.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(print_fp(&base).stdout, first.stdout, "the identity persists across runs");
}

#[test]
fn node_identity_needs_its_options() {
    let output = Command::new(env!("CARGO_BIN_EXE_d2-server")).arg("node-identity").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("node-identity requires --quic-identity BASE"));
}
