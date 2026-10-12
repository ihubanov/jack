//! Parser-surface tests for the `jack` binary (issue #28).
//!
//! These assert the observable contract from `docs/spec/core/cli-surface.md` (§1, §3, §6)
//! against the built binary — the same strings captured in
//! `conformance/fixtures/core/cli-exit-codes.json`. Implemented from the spec + fixtures,
//! never the reference source.

use std::process::Command;

fn jack() -> Command {
    Command::new(env!("CARGO_BIN_EXE_jack"))
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = jack().args(args).output().expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn version_prints_a_jack_version_and_exits_zero() {
    for flag in ["--version", "-v", "-V"] {
        let (code, stdout, stderr) = run(&[flag]);
        assert_eq!(code, Some(0), "{flag}");
        assert!(stdout.starts_with("jack "), "{flag}: {stdout:?}");
        assert_eq!(stderr, "", "{flag}");
    }
}

#[test]
fn unknown_flag_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--badflag"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(stderr, "error: unknown option '--badflag'\n");
}

#[test]
fn missing_option_argument_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--model"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(stderr, "error: option '--model <model>' argument missing\n");
}

#[test]
fn invalid_choice_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--output-format", "xml", "-p", "hi"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: option '--output-format <format>' argument 'xml' is invalid. \
         Allowed choices are text, json, stream-json.\n"
    );
}

#[test]
fn help_exits_zero_and_names_jack() {
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("Usage: jack"), "{stdout:?}");
}

#[test]
fn a_leading_token_is_a_prompt_not_a_subcommand_error() {
    // §2: an unrecognized first token falls through to the prompt — it is NOT an
    // unknown-option parse error. (Whether a turn then runs depends on the build: the live
    // provider transport is feature-gated. This pins the *parser* contract.)
    let (_, _, stderr) = run(&["frobnicate"]);
    assert!(!stderr.contains("unknown option"), "{stderr:?}");
}

#[test]
fn help_exposes_the_held_session_surface() {
    // #96 / M6 gate contract C1: the long-lived session needs both flags visible.
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("--input-format"), "{stdout:?}");
    assert!(stdout.contains("--print"), "{stdout:?}");
}

#[test]
fn invalid_input_format_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--input-format", "xml", "-p", "hi"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: option '--input-format <format>' argument 'xml' is invalid. \
         Allowed choices are text, stream-json.\n"
    );
}

#[test]
fn missing_input_format_argument_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--input-format"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: option '--input-format <format>' argument missing\n"
    );
}

#[test]
fn stream_json_input_requires_stream_json_output() {
    // Observed reference contract (entrypoint, stdin closed): the requirement is on
    // `--output-format`, not on `--print`.
    let (code, stdout, stderr) = run(&["--input-format", "stream-json"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "Error: --input-format=stream-json requires output-format=stream-json.\n"
    );
}

#[test]
fn valid_output_formats_are_accepted_by_the_parser() {
    // The three documented choices parse without the invalid-choice diagnostic.
    for fmt in ["text", "json", "stream-json"] {
        let (_, _, stderr) = run(&["-p", "hi", "--output-format", fmt]);
        assert!(!stderr.contains("is invalid"), "{fmt}: {stderr:?}");
    }
}

#[test]
fn no_guardrails_is_an_accepted_flag() {
    // §3: Jack's OWN flag (operator ruling 2026-10-12, docs/operator-decisions.md) — the
    // reference's `--dangerously-skip-permissions` is REMOVED, not aliased. Both new names must
    // parse (the turn then needs a provider, which the gated build may not have).
    for flag in ["--no-guardrails", "--allow-no-guardrails"] {
        let (_, _, stderr) = run(&[flag, "-p", "hi"]);
        assert!(!stderr.contains("unknown option"), "{flag}: {stderr:?}");
    }
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("--no-guardrails"),
        "the flag is visible in help (§3): {stdout:?}"
    );
    assert!(
        !stdout.contains("dangerously-skip-permissions"),
        "the removed reference flag must not appear in help: {stdout:?}"
    );

    // Removal, not aliasing: the OLD reference flag is now an unknown argument (non-zero exit).
    let (code, _, stderr) = run(&["--dangerously-skip-permissions", "-p", "hi"]);
    assert_ne!(
        code,
        Some(0),
        "the removed flag must be rejected, not accepted"
    );
    assert!(
        stderr.contains("--dangerously-skip-permissions"),
        "the unknown-argument error should name the rejected flag: {stderr:?}"
    );
}
