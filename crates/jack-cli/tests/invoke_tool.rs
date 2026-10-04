//! Tests for `jack --invoke-tool` (#46) — Jack's single-tool test surface.

use std::process::Command;

fn jack(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .output()
        .expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn tmp(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("jack-inv-{}-{name}", std::process::id()))
}

#[test]
fn read_reports_numbered_content_and_raw_data() {
    let path = tmp("read.txt");
    std::fs::write(&path, "alpha\nbravo\n").unwrap();
    let (code, stdout, _) = jack(&[
        "--invoke-tool",
        "Read",
        "--input",
        &format!("{{\"file_path\":\"{}\"}}", path.display()),
    ]);
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["content"], "1\talpha\n2\tbravo\n3\t"); // model-facing, numbered
    assert_eq!(v["data"]["file"]["content"], "alpha\nbravo\n"); // record, raw
}

#[test]
fn edit_without_a_prior_read_is_error_but_exit_zero() {
    let path = tmp("edit.txt");
    std::fs::write(&path, "present\n").unwrap();
    let (code, stdout, _) = jack(&[
        "--invoke-tool",
        "Edit",
        "--input",
        &format!(
            "{{\"file_path\":\"{}\",\"old_string\":\"present\",\"new_string\":\"x\"}}",
            path.display()
        ),
    ]);
    // A tool-level error is a *result*, not a harness failure → exit 0.
    assert_eq!(code, Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "error");
    assert_eq!(
        v["content"],
        "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
    );
    assert_eq!(
        v["data"],
        "Error: File has not been read yet. Read it first before writing to it."
    );
}

#[test]
fn unknown_tool_is_a_harness_error_exit_two() {
    let (code, stdout, _) = jack(&["--invoke-tool", "Nope"]);
    assert_eq!(code, Some(2));
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["status"], "error");
}

#[test]
fn bad_input_json_is_a_harness_error_exit_two() {
    let (code, _, _) = jack(&["--invoke-tool", "Read", "--input", "not json"]);
    assert_eq!(code, Some(2));
}
