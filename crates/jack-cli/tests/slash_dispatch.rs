//! #171 S9 — non-interactive slash-command dispatch, graded against the observed capture.
//!
//! Fixture: `conformance/fixtures/core/171-slash-dispatch-noninteractive.json` (five `-p` runs of
//! the observed CLI). The contract under test (`docs/spec/core/slash-dispatch.md` §1.3, §3):
//!
//! * `-p "/name"` is a **skill lookup only** — a built-in name (`help`, `model`, `clear`, `exit`,
//!   `quit`) is `Unknown skill: <name>`, exit 0, `num_turns: 1`, `duration_api_ms: 0`, and **no
//!   model request**;
//! * a bare `-p "/"` prints the usage line;
//! * `--disable-slash-commands` empties the registry, so a name that WOULD resolve becomes
//!   `Unknown skill` (§1.4).
//!
//! Every case is local: the dispatch runs before any provider work, so no gateway is needed. A
//! dead base URL is set anyway, so a regression that misses the dispatch fails fast instead of
//! reaching a real endpoint.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const FIXTURE: &str =
    include_str!("../../../conformance/fixtures/core/171-slash-dispatch-noninteractive.json");

/// A scratch config home + cwd, TRUSTED exactly as a user records it (#188).
fn scratch(tag: &str) -> PathBuf {
    let home = std::env::temp_dir().join(format!(
        "jack-slash-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&home).expect("scratch home");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
    home
}

/// Run `jack` in the scratch home with the dead base URL and return `(exit, stdout, stderr)`.
fn run(home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .env("JACK_CONFIG_DIR", home)
        .env("HOME", home)
        .env("JACK_BASE_URL", "http://127.0.0.1:1")
        .env("JACK_MODEL", "slash-probe-model")
        .current_dir(home)
        .output()
        .expect("run jack");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// One user-layer skill, so the registry has a name the fixture does not (a
/// `--disable-slash-commands` contrast that cannot be an artefact of Jack's bundled set).
fn write_probe_skill(home: &Path) {
    let dir = home.join("skills").join("probe-skill");
    std::fs::create_dir_all(&dir).expect("probe skill dir");
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: probe-skill\ndescription: a dispatch probe\n---\n\nProbe body.\n",
    )
    .expect("probe skill");
}

#[test]
fn the_observed_five_names_are_unknown_skills_with_no_model_request() {
    let home = scratch("fixture");
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture JSON");
    let cases = fixture["cases"].as_array().expect("cases array");
    assert_eq!(cases.len(), 5, "the capture pins five runs");

    for case in cases {
        let input = case["input"].as_str().expect("input");
        let (code, stdout, stderr) = run(&home, &["-p", input, "--output-format", "json"]);
        let record: Value = match serde_json::from_str(stdout.trim()) {
            Ok(record) => record,
            Err(err) => {
                panic!("{input}: stdout is not one JSON result ({err}): {stdout:?} / {stderr:?}")
            }
        };

        let expected_exit = case["exit"].as_i64().expect("fixture exit") as i32;
        assert_eq!(code, expected_exit, "{input}: exit (stderr={stderr:?})");
        for field in [
            "type",
            "subtype",
            "is_error",
            "num_turns",
            "duration_api_ms",
            "result",
        ] {
            assert_eq!(record[field], case[field], "{input}: field {field}");
        }
    }
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn a_bare_slash_prints_the_usage_line_and_runs_nothing() {
    let home = scratch("usage");
    let (code, stdout, stderr) = run(&home, &["-p", "/"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert_eq!(
        stdout, "Commands are in the form `/command [args]`\n",
        "the bare-`/` line is the observed one (§1.3)"
    );
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn disable_slash_commands_empties_the_registry() {
    let home = scratch("flag");
    write_probe_skill(&home);

    // A real, discovered skill resolves — the run then needs a provider, so assert only that the
    // dispatcher did NOT answer `Unknown skill`. (The dead base URL makes the failure fast.)
    let (_, stdout, stderr) = run(&home, &["-p", "/probe-skill", "--output-format", "json"]);
    assert!(
        !stdout.contains("Unknown skill: probe-skill"),
        "a discovered skill must resolve without the flag: stdout={stdout:?} stderr={stderr:?}"
    );

    // ... and the observed flag turns the SAME name into an unknown skill, exit 0.
    let (code, stdout, stderr) = run(
        &home,
        &[
            "--disable-slash-commands",
            "-p",
            "/probe-skill",
            "--output-format",
            "json",
        ],
    );
    assert_eq!(
        code, 0,
        "the flag run is answered locally (stderr={stderr:?})"
    );
    let record: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(record["result"], "Unknown skill: probe-skill");
    assert_eq!(record["num_turns"], 1);
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn a_bundled_skill_is_unknown_when_the_registry_is_emptied() {
    // The observed probe used a real, listed skill (`/update-config`) — Jack's equivalent is a
    // compiled-in bundled skill. `board` ships in every build (#176).
    let home = scratch("bundled");

    let (_, stdout, _) = run(&home, &["-p", "/board", "--output-format", "json"]);
    assert!(
        !stdout.contains("Unknown skill: board"),
        "a bundled skill must resolve without the flag: {stdout:?}"
    );

    let (code, stdout, _) = run(
        &home,
        &[
            "--disable-slash-commands",
            "-p",
            "/board",
            "--output-format",
            "json",
        ],
    );
    assert_eq!(code, 0);
    let record: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(record["result"], "Unknown skill: board");
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn orchestrate_resolves_without_the_flag_and_is_unknown_with_it() {
    // #177 slice 1: `/orchestrate` (no arguments) is the one bundled command whose expansion is
    // observed. The expansion itself is asserted in-crate (`slash.rs`); this proves the binary
    // actually consults it rather than answering `Unknown skill: orchestrate`.
    let home = scratch("orchestrate");

    let (_, stdout, stderr) = run(&home, &["-p", "/orchestrate", "--output-format", "json"]);
    assert!(
        !stdout.contains("Unknown skill: orchestrate"),
        "the bundled command must resolve without the flag: stdout={stdout:?} stderr={stderr:?}"
    );

    let (code, stdout, _) = run(
        &home,
        &[
            "--disable-slash-commands",
            "-p",
            "/orchestrate",
            "--output-format",
            "json",
        ],
    );
    assert_eq!(code, 0);
    let record: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(record["result"], "Unknown skill: orchestrate");
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn remember_now_resolves_and_spends_a_turn_like_a_bundled_skill() {
    // #177, slice 3: `remember` was one of the four operator-approved clean-room targets, and when
    // this row was written the reference resolved it to no skill and ended the turn with no model
    // request (fixture `agents/177-bundled-command-behaviour.txt` §A). Jack then shipped it — #852
    // added `remember` to `jack-skills::bundled::BUNDLED`, which is the later change, so the
    // unresolved-name parity answer no longer applies to it and the row had to move.
    //
    // `verify` and `loop` are still not bundled, so their rows below keep pinning the unresolved
    // path. This one pins the OPPOSITE: the name resolves, and a real model turn is spent. The
    // base URL is dead, so the turn cannot complete and the process exits 1 — which is exactly the
    // signal that a turn was attempted rather than answered locally.
    //
    // `docs/claude-local-inventory.md` §2 already listed `remember` as a vendor-derived command
    // *file*; what was wrong was reading that file list as the runtime surface (§2.1). Shipping the
    // skill made the two agree.
    let home = scratch("remember");

    let (code, stdout, stderr) = run(
        &home,
        &["-p", "/remember PROBE_MARKER", "--output-format", "json"],
    );

    // The turn was ATTEMPTED and died on the transport, rather than being answered locally.
    assert_eq!(
        code, 1,
        "a resolved skill spends a turn, and the dead endpoint fails it (stderr={stderr:?})"
    );
    assert!(
        !stdout.contains("Unknown skill"),
        "`remember` is bundled now, so it must not take the unresolved path: {stdout:?}"
    );
    // Two builds, two wordings, one meaning: a turn was attempted. With the transport compiled in
    // the dead endpoint refuses the connection; without it the build refuses before dialling. Both
    // are exit 1 and neither is the local unresolved answer, which is the whole contract here.
    assert!(
        (stderr.contains("/v1/messages") && stderr.contains("Connection refused"))
            || stderr.contains("compiled without the live provider transport"),
        "the failure must be the attempted turn, not some other error: {stderr:?}"
    );
    // No JSON result: the turn never returned, so there is nothing to parse. That absence is the
    // contract — asserting on `duration_api_ms` here would need a completable endpoint.
    assert!(
        serde_json::from_str::<Value>(stdout.trim()).is_err(),
        "an unresolvable turn emits no result record: {stdout:?}"
    );

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn verify_is_unreachable_exactly_as_the_reference_reports() {
    // #177, slice 4: `verify` is the third of the four operator-approved clean-room targets, and
    // like `remember` the reference has no behaviour to rebuild — invoked as a slash command it
    // resolves to no skill and ends the turn with no model request (fixture
    // `agents/177-bundled-command-behaviour.txt` §A). Jack ships no `verify`, so the generic
    // unresolved-name path is already the parity answer; this pins it so a later bundled `verify`
    // cannot begin resolving silently. `docs/claude-local-inventory.md` §2 lists it as a
    // vendor-derived command *file* — the file list and the runtime surface disagree, and §2.1
    // settled that the runtime surface is the observed one.
    let home = scratch("verify");

    let (code, stdout, stderr) = run(
        &home,
        &["-p", "/verify PROBE_MARKER", "--output-format", "json"],
    );
    assert_eq!(
        code, 0,
        "an unresolved name is answered locally (stderr={stderr:?})"
    );
    let record: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(record["result"], "Unknown skill: verify");
    assert_eq!(record["subtype"], "success");
    assert_eq!(record["is_error"], false);
    // No model turn was spent: zero API time, matching the reference's report for this case.
    assert_eq!(record["duration_api_ms"], 0);

    // DELIBERATELY NOT ASSERTED — `num_turns`, for the same reason as `remember` above: fixture §A
    // records the reference at 2 (`stream-json`), Jack emits 1 under both formats, and the cause is
    // undetermined because a lane may not re-run the reference. Asserting 1 would record a
    // divergence as if it were parity; it is carried in the provenance row instead.

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn loop_is_unreachable_exactly_as_the_reference_reports() {
    // #177, slice 5, the fourth and last of the four operator-approved clean-room targets: `loop`
    // has no reference behaviour to rebuild either. Invoked as a slash command it resolves to no
    // skill and ends the turn with no model request (fixture
    // `agents/177-bundled-command-behaviour.txt` §A). Jack ships no `/loop`, so the generic
    // unresolved-name path is already the parity answer; this pins it so a later bundled `loop`
    // cannot begin resolving silently. `docs/claude-local-inventory.md` §2 lists it as a
    // vendor-derived command *file* — the file list and the runtime surface disagree, and §2.1
    // settled that the runtime surface is the observed one.
    let home = scratch("loop");

    let (code, stdout, stderr) = run(
        &home,
        &["-p", "/loop PROBE_MARKER", "--output-format", "json"],
    );
    assert_eq!(
        code, 0,
        "an unresolved name is answered locally (stderr={stderr:?})"
    );
    let record: Value = serde_json::from_str(stdout.trim()).expect("one JSON result");
    assert_eq!(record["result"], "Unknown skill: loop");
    assert_eq!(record["subtype"], "success");
    assert_eq!(record["is_error"], false);
    // No model turn was spent: zero API time, matching the reference's report for this case.
    assert_eq!(record["duration_api_ms"], 0);

    // DELIBERATELY NOT ASSERTED — `num_turns`, for the same reason as `remember` above: fixture §A
    // records the reference at 2 (`stream-json`), Jack emits 1 under both formats, and the cause is
    // undetermined because a lane may not re-run the reference. Asserting 1 would record a
    // divergence as if it were parity; it is carried in the provenance row instead.

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn a_doubled_slash_is_model_bound_and_not_a_lookup() {
    let home = scratch("escape");
    // `/probe-skill` would resolve, but `//probe-skill` is the literal escape: it must NOT be
    // answered with `Unknown skill`, and it must not be answered as the skill either.
    let (_, stdout, _) = run(&home, &["-p", "//probe-skill", "--output-format", "json"]);
    assert!(
        !stdout.contains("Unknown skill"),
        "a doubled slash is model-bound, not a lookup (§1.2): {stdout:?}"
    );
    std::fs::remove_dir_all(&home).ok();
}

/// #638 — the acceptance's binary witness: a DEEP task runs more than one execute round.
///
/// Driven through `--dump-orchestrate` rather than a `-p` turn so the block is produced without a
/// backend (the wrapped prompt is not echoed by `-p`), against a scratch cwd the test controls.
/// The request carries two distinct searchable words, so the plan expands to two rounds; a
/// single-word request must keep the observed three-step shape, which is asserted alongside so the
/// pipeline is not simply always deep.
#[test]
fn orchestrate_plans_and_executes_more_than_one_round_for_a_deep_task() {
    let home = scratch("deep-rounds");
    std::fs::write(home.join("alpha.rs"), "gateway\nprovenance\n").expect("write alpha");

    let (code, stdout, stderr) = run(&home, &["--dump-orchestrate", "gateway provenance"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    // Two structural steps plus two execute rounds; the synthesise section is not counted.
    assert!(
        stdout.contains("### Search for keywords (round 2: provenance)"),
        "a deep task must run a second execute round: {stdout:?}"
    );
    assert!(
        stdout.contains("*Executed 4 exploration steps (4 successful)*"),
        "{stdout:?}"
    );
    assert!(stdout.contains("alpha.rs:1: gateway"), "{stdout:?}");
    assert!(stdout.contains("### Synthesise"), "{stdout:?}");

    std::fs::remove_dir_all(&home).ok();
}

/// The shallow contrast on the same surface: one searchable word means one round and the observed
/// three-step block, so `--dump-orchestrate` reports the pipeline honestly rather than always
/// expanding.
#[test]
fn orchestrate_keeps_one_round_for_a_shallow_task() {
    let home = scratch("shallow-rounds");
    std::fs::write(home.join("alpha.rs"), "needle\n").expect("write alpha");

    let (code, stdout, stderr) = run(&home, &["--dump-orchestrate", "find needle"]);
    assert_eq!(code, 0, "stderr={stderr:?}");
    assert!(
        stdout.contains("*Executed 3 exploration steps (3 successful)*"),
        "{stdout:?}"
    );
    // The heading itself must be the bare observed title — `!contains("round 2")` alone would also
    // pass if a FILE's text said "round 2", so assert the heading prefix and its absence.
    assert!(
        stdout.contains("### Search for keywords\n"),
        "the single round keeps the observed bare title: {stdout:?}"
    );
    assert!(
        !stdout.contains("### Search for keywords (round"),
        "a shallow request must not number its only round: {stdout:?}"
    );

    std::fs::remove_dir_all(&home).ok();
}
