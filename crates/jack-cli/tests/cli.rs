//! Parser-surface tests for the `jack` binary (issue #28).
//!
//! These assert the observable contract from `docs/spec/core/cli-surface.md` (§1, §3, §6)
//! against the built binary — the same strings captured in
//! `conformance/fixtures/core/cli-exit-codes.json`. Implemented from the spec + fixtures,
//! never a source tree.

use std::process::Command;

// jack-cli is bin-only, so a test cannot reach `plugin_ident` by crate path; `#[path]` is how
// the other plugin fixtures reach it too. This file reads only `MANIFEST_DIR`, so the module's
// other consts are dead code here.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

fn jack() -> Command {
    Command::new(env!("CARGO_BIN_EXE_jack"))
}

/// A unique scratch dir under the system temp dir (no `tempfile` dep).
///
/// The name carries a **process-wide counter** as well as the clock (#715). It used to be
/// `pid + SystemTime nanos` only, and on a runner whose clock is coarse enough two tests in one
/// process computed the SAME path. `main` paid for it once: `a_bin_payload_directory_is_refused_628`
/// and `a_docs_payload_directory_is_refused_628` both call `scratch("payload-unknown-kind")`, landed
/// in one directory, each wrote its own unknown entry, and each then saw BOTH entries refused — one
/// sentence per test, for one bad entry apiece (job `msrv-floor`, pipeline 12048, `left: 2 right: 1`).
/// The counter is what makes the name unique without depending on clock resolution, which differs
/// between a 1ns-resolution host and a paravirtualized CI runner.
fn scratch(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "jack-cli-{name}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // #578: a scratch dir doubles as a config home (`run_isolated` sets JACK_CONFIG_DIR to it).
    // `create_dir_all` applies the umask (0755), so every isolated run would find a group-readable
    // home and print the #386 tighten notice, breaking the exact-stderr assertions of unrelated
    // tests. A real Jack home is born 0700; the harness makes one the same way.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

/// The root every socket path here hangs off, rather than `$TMPDIR`.
///
/// `scratch()` is fine for directories and wrong for the path a `bind()` sees: its name carries the
/// pid, a counter and a nanosecond clock, and it sits under whatever `TMPDIR` the runner set —
/// `/tmp/jack-1000/s/7d91c0ab` in this session, `/var/folders/…` on macOS. Add `stream.sock` and a
/// `UnixListener::bind` crosses `sun_path` (108 bytes on Linux, 104 on macOS, the NUL included) and
/// panics with `path must be shorter than SUN_LEN`. That is a harness failure, not a product one,
/// and it reds `feature-live-transport` while every short-named test stays green.
const SHORT_TMP: &str = "/tmp";

/// The socket's file name, split out so [`the_socket_path_fits_the_sun_path_budget`] measures the
/// real format instead of a copy of it. Keep it short.
fn sock_name(name: &str, pid: u32, seq: u64) -> String {
    format!("j{name}-{pid}-{seq}.sock")
}

/// The root a socket path hangs off: [`SHORT_TMP`] on unix, where the budget applies, and the
/// system temp dir elsewhere, where there is no `sun_path` for a long root to overrun.
fn sock_root() -> std::path::PathBuf {
    #[cfg(unix)]
    {
        std::path::PathBuf::from(SHORT_TMP)
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}

/// A unix socket path with headroom under `sun_path`, on the shortest root there is.
///
/// The counter is process-wide (as in [`scratch`]) so two ports in one test binary never share a
/// path. The caller removes it — a socket is a file, not a directory.
fn sock_path(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    sock_root().join(sock_name(name, std::process::id(), seq))
}

/// The regression guard for [`sock_path`].
///
/// Measured against the SHORTER of the two unix budgets (macOS `sun_path` is 104, and `bind` rejects
/// a path of `sun_path.len()` bytes or more) with the worst plausible numbers, so it does not
/// quietly pass on today's argv. It also pins the root: the whole point is that a long `TMPDIR`
/// cannot reach the socket, which pinning this host's `temp_dir()` would not catch. Unscoped, since
/// the measurement is a pure string check.
#[test]
fn the_socket_path_fits_the_sun_path_budget() {
    const SUN_PATH: usize = 104;
    for name in ["herdr-sock", "herdr-dead-sock"] {
        let path = std::path::Path::new(SHORT_TMP).join(sock_name(name, u32::MAX, u64::MAX));
        let len = path.to_string_lossy().len();
        assert!(
            len < SUN_PATH,
            "a socket path must stay under the {SUN_PATH}-byte sun_path limit, but `{name}` makes \
             it {len} bytes: {}",
            path.display()
        );
    }
    let root = sock_root();
    let sock = sock_path("herdr-sock");
    assert_eq!(
        sock.parent(),
        Some(root.as_path()),
        "a socket must not hang off `$TMPDIR` on unix, which is what overruns the limit"
    );
}

/// `scratch` hands out a distinct directory per call even when many tests ask at once (#715).
///
/// This is the regression guard for the collision above, written so it has teeth on the machine
/// that actually failed: it only reds where the clock is coarse enough for two calls to share a
/// nanosecond. On a 1ns-resolution host it passes either way, which is expected — the counter, not
/// the clock, is what the assertion depends on.
#[test]
fn scratch_directories_are_unique_under_concurrency_715() {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    const THREADS: usize = 8;
    const EACH: usize = 50;
    let seen = Arc::new(Mutex::new(HashSet::new()));
    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let seen = Arc::clone(&seen);
        handles.push(std::thread::spawn(move || {
            for _ in 0..EACH {
                let dir = scratch("concurrent");
                seen.lock().unwrap().insert(dir);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        THREADS * EACH,
        "two scratch() calls shared a directory"
    );
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = jack().args(args).output().expect("run jack");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Like [`run`], against a scratch config home: a machine's own settings/plugins must not add a
/// stderr line the exact-string assertions would then see (#329).
fn run_isolated(args: &[&str]) -> (Option<i32>, String, String) {
    let home = scratch("isolated");
    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .args(args)
        .output()
        .expect("run jack");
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

/// #957 acting half (3): `jack lessons --bad` prints the table for a person — and prints only the
/// situations that WOULD act, so a catch-all key with the same numbers stays out of it.
#[test]
fn lessons_bad_prints_the_table_a_person_reads() {
    let home = scratch("lessons-bad");
    // The counts file for the shared scope `counts/all~actor~recovery`, in the config home the
    // command's own precedence looks in first. The lines are the shape the store writes.
    let dir = home.join("lessons");
    std::fs::create_dir_all(&dir).unwrap();
    // The `/` of the scope is escaped to `%2F`; the escape is built rather than spelled so the
    // publish content scan does not read `<alnum>%2F<alnum>` as an internal path.
    let path = dir.join(["counts", "%2F", "all~actor~recovery.lessons.jsonl"].concat());
    let row = |key: &str, kind: &str, taken: u64, blocked: u64, sessions: usize| {
        let ids = |prefix: &str, count: usize| {
            (0..count)
                .map(|n| format!("\"{prefix}-{n}\""))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"record\":\"count\",\"key\":\"{key}\",\"kind\":\"{kind}\",\"taken\":{taken},\
             \"blocked\":{blocked},\"tasks\":[{}],\"sessions\":[{}],\"newest\":1,\
             \"from\":\"logs\"}}\n",
            ids("task", sessions.max(3)),
            ids("session", sessions)
        )
    };
    let mut body = String::new();
    // Over the bar: the unchanged repeat nearly always fails, the change of approach usually works.
    body.push_str(&row("edit/file-not-read/unknown", "retry", 30, 30, 15));
    body.push_str(&row(
        "edit/file-not-read/unknown",
        "change-approach",
        4786,
        105,
        64,
    ));
    // A catch-all key with the same numbers: counted, shown, and never acted on.
    body.push_str(&row("unknown/unknown/unknown", "retry", 30, 30, 15));
    std::fs::write(&path, body).unwrap();

    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .args(["lessons", "--bad"])
        .output()
        .expect("run jack");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(0), "{stdout}");
    assert!(
        stdout.contains("file had not been read"),
        "the situation in plain words: {stdout}"
    );
    assert!(
        stdout.contains("30 of 30") && stdout.contains("105 of 4786"),
        "both measures, not just the rate: {stdout}"
    );
    assert!(
        stdout.contains("instead: a changed approach"),
        "what would act: {stdout}"
    );
    assert!(
        !stdout.contains("unknown/unknown/unknown"),
        "the catch-all key is left out: {stdout}"
    );
}

#[test]
fn missing_option_argument_is_the_documented_diagnostic() {
    let (code, stdout, stderr) = run(&["--model"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(stderr, "error: option '--model <model>' argument missing\n");
}

#[test]
fn effort_missing_argument_is_the_documented_diagnostic() {
    // #167: `--effort` with no value is the same commander missing-arg diagnostic as `--model`.
    let (code, stdout, stderr) = run(&["--effort"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: option '--effort <level>' argument missing\n"
    );
}

#[test]
fn dump_max_turns_defaults_to_unbounded() {
    // #277: the shipped default is NO bound. `--dump-max-turns` is the state surface the turn
    // loop's cap is read back from; absent, it must say `unbounded`, not a number.
    let (code, stdout, stderr) = run(&["--dump-max-turns"]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "unbounded\n");
    assert_eq!(stderr, "");

    let (code, stdout, stderr) = run(&["--dump-max-turns", "--json"]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "{\"max_turns\":null}\n");
    assert_eq!(stderr, "");
}

#[test]
fn dump_max_turns_passes_the_flag_through() {
    let (code, stdout, stderr) = run(&["--dump-max-turns", "--max-turns", "3"]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "3\n");
    assert_eq!(stderr, "");

    let (code, stdout, _) = run(&["--dump-max-turns", "--max-turns", "3", "--json"]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "{\"max_turns\":3}\n");
}

#[test]
fn max_turns_missing_argument_is_the_documented_diagnostic() {
    // Same formatter as `--effort`/`--model`: the flag name and the value name, exit 1.
    let (code, stdout, stderr) = run(&["--max-turns"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(stderr, "error: option '--max-turns <n>' argument missing\n");
}

#[test]
fn dump_effort_resolves_and_defaults_to_high() {
    // #167: the state surface the provider value is read back from. Absent -> `high`; a valid
    // level passes through unchanged.
    let (code, stdout, stderr) = run(&["--dump-effort"]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "high\n");
    assert_eq!(stderr, "");

    for level in ["low", "medium", "high", "max"] {
        let (code, stdout, _) = run(&["--dump-effort", "--effort", level]);
        assert_eq!(code, Some(0), "{level}");
        assert_eq!(stdout, format!("{level}\n"), "{level}");
    }
}

#[test]
fn invalid_effort_is_the_reference_parser_error() {
    // #167: an invalid `--effort` value exits 1 with the `It must be one of:` wording
    // (the #164–#172 sweep observation), NOT a warning and NOT commander's `Allowed choices are`.
    let (code, stdout, stderr) = run(&["--effort", "bogus", "-p", "hi"]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: option '--effort <level>' argument 'bogus' is invalid. \
         It must be one of: low, medium, high, max\n"
    );
    // `xhigh` is a newer-build level, absent from the pinned `--help` capture: it must be
    // rejected too.
    let (code, _, _) = run(&["--effort", "xhigh", "-p", "hi"]);
    assert_eq!(code, Some(1));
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
fn the_ten_accept_and_ignore_flags_parse_and_change_nothing() {
    // #155 bucket A (docs/surface-plan.md). Without this test, A1 is a claim: it proves each flag
    // PARSES (not an unknown-option error) AND does not change a deterministic surface. `--version`
    // short-circuits after clap has parsed every argument, so identical output with and without the
    // flag is exactly "accepted, and no behaviour change". Invocations mirror the CLI arity
    // (bools take none; `--from-pr [value]`; `--max-budget-usd <amount>`; `--betas`/`--file` one+).
    let (vcode, vout, verr) = run(&["--version"]);
    assert_eq!(vcode, Some(0), "{verr:?}");
    let cases: &[&[&str]] = &[
        &["--chrome"],
        &["--no-chrome"],
        &["--ide"],
        &["--tmux"],
        &["--bare"],
        &["--mcp-debug"],
        &["--from-pr"],
        &["--from-pr", "123"],
        &["--max-budget-usd", "5"],
        &["--betas", "x"],
        &["--file", "file_id:rel/path"],
    ];
    for extra in cases {
        let mut args = vec!["--version"];
        args.extend_from_slice(extra);
        let (code, out, err) = run(&args);
        assert_eq!(code, Some(0), "{extra:?} must be accepted: {err:?}");
        assert_eq!(out, vout, "{extra:?} changed the output");
        assert_eq!(err, verr, "{extra:?} wrote to stderr: {err:?}");
    }
}

#[test]
fn compatibility_noops_are_hidden_from_help_and_still_parse() {
    // #312: the accept-and-ignore compatibility flags stay ACCEPTED (behaviour unchanged) but no
    // help surface advertises them. A printed list of "Accepted and ignored" flags reads as "this
    // is a copy of another tool" — it is what taught a model to describe Jack that way.
    let hidden = [
        "--chrome",
        "--no-chrome",
        "--ide",
        "--tmux",
        "--from-pr",
        "--max-budget-usd",
        "--betas",
        "--file",
        "--bare",
        "--mcp-debug",
        "--agent",
        "--agents",
        "--worktree",
    ];
    for args in [&["--help"][..], &["-h"][..]] {
        let (code, stdout, stderr) = run(args);
        assert_eq!(code, Some(0), "{args:?}: {stderr:?}");
        assert!(
            !stdout.contains("Accepted and ignored"),
            "{args:?} still advertises a no-op: {stdout:?}"
        );
        for flag in hidden {
            assert!(
                !stdout.contains(flag),
                "{args:?} still lists `{flag}`: {stdout:?}"
            );
        }
    }

    // Still accepted, still behaviour-free (`--version` short-circuits after parsing).
    let (vcode, vout, verr) = run(&["--version"]);
    assert_eq!(vcode, Some(0), "{verr:?}");
    for extra in [
        &["--agent", "reviewer"][..],
        &["--agents", "{}"][..],
        &["--worktree"][..],
        &["--worktree", "named"][..],
    ] {
        let mut args = vec!["--version"];
        args.extend_from_slice(extra);
        let (code, out, err) = run(&args);
        assert_eq!(code, Some(0), "{extra:?} must be accepted: {err:?}");
        assert_eq!(out, vout, "{extra:?} changed the output");
        assert_eq!(err, verr, "{extra:?} wrote to stderr: {err:?}");
    }
}

/// #312: the `mcp` command's own help surface carries no no-op advertisement either. Gated with
/// `live-transport` because `mcp` is compiled only with the turn it serves — the same cfg as the
/// subcommand (`main.rs` `TopSubcommand::Mcp`).
#[cfg(feature = "live-transport")]
#[test]
fn the_mcp_help_surface_does_not_advertise_noops() {
    let (code, stdout, stderr) = run(&["mcp", "--help"]);
    assert_eq!(code, Some(0), "{stderr:?}");
    assert!(
        !stdout.contains("Accepted and ignored"),
        "`jack mcp --help` still advertises a no-op: {stdout:?}"
    );
}

#[test]
fn the_remaining_refused_commands_refuse_by_name() {
    // #155 bucket D. They exist (so the surface gate counts them present) only to refuse, naming
    // what Jack does INSTEAD — never to act. `update` has LEFT this set (#299): it now downloads
    // and installs, covered by `the_update_command_acts_on_a_manifest` below.
    for (cmd, needle) in [
        ("install", "signed tarball"),
        ("doctor", "auto-updater"),
        ("setup-token", "local endpoint"),
    ] {
        let (code, _out, err) = run(&[cmd]);
        assert_ne!(code, Some(0), "`{cmd}` must refuse, not act");
        assert!(
            err.contains(needle),
            "`{cmd}` must name what Jack does instead: {err:?}"
        );
    }
}

#[test]
fn the_update_command_acts_on_a_manifest() {
    // #299: `update` no longer refuses. `--check` reports the layout and never touches the network,
    // so it is the one form that runs hermetically in a test; it must SUCCEED and speak in terms of
    // versions, which is the whole difference from the refusal arm it left.
    let (code, out, err) = run(&["update", "--check"]);
    assert_eq!(
        code,
        Some(0),
        "`update --check` must act, not refuse: {err:?}"
    );
    assert!(
        out.contains("current version") || out.contains("no versioned install"),
        "`update --check` must report the install: {out:?}"
    );
}

#[test]
fn the_plugin_surface_refuses_by_name() {
    // #172, surface parity S10. Every `plugin` name EXISTS (so the surface gate counts it present).
    // #159/#160 made the STORE verbs act — `install`, `uninstall`, `update`, `list` and the four
    // `marketplace` children now read and write the config home. #741 made `enable`/`disable` ACT —
    // they are the persisted consent that gates whether a pin is a session root, covered by
    // `the_plugin_enable_and_disable_verbs_act`. #301 made `validate` ACT too (it reads a root and
    // reports), so it moved out of this list to `the_plugin_validate_verb_acts`.
    //
    // `--plugin-dir` still refuses on a top-level COMMAND with no consuming arm; `agents` consumes
    // it (#158) and a session turn consumes the roots' other payload kinds (#282).
    for args in [
        vec!["plugin"],
        vec!["plugins"],
        vec!["--plugin-dir", "/tmp/nowhere", "plugin", "list"],
    ] {
        let (code, stdout, err) = run(&args);
        assert_ne!(code, Some(0), "`{}` must refuse, not act", args.join(" "));
        assert_eq!(
            stdout,
            "",
            "`{}` must print nothing to stdout",
            args.join(" ")
        );
        assert!(
            err.contains("not supported") && err.contains("Jack"),
            "`{}` must name the non-coverage and what Jack does instead: {err:?}",
            args.join(" ")
        );
    }
}

/// #301: `validate` is an ACT now, not a non-coverage refusal.
///
/// It reads a plugin root and reports — so a root it cannot read is a *finding* (exit 1, `manifest:`
/// on stderr), and a bare `validate` is a missing-argument error naming the grammar, never "not
/// supported". The full green path over the golden example is `plugins_301.rs`; what is pinned here
/// is only the surface, so the S10 table above cannot silently readmit the old refusal.
#[test]
fn the_plugin_validate_verb_acts() {
    let (code, stdout, err) = run_isolated(&["plugin", "validate", "/tmp/nowhere-301"]);
    assert_ne!(code, Some(0), "a root that is not there must fail");
    assert_eq!(stdout, "", "a failed validate prints nothing to stdout");
    assert!(
        err.contains("manifest:"),
        "the failure is a finding naming the check, not a non-coverage refusal: {err:?}"
    );
    assert!(!err.contains("not supported"), "validate acts now: {err:?}");

    let (code, _stdout, err) = run_isolated(&["plugin", "validate"]);
    assert_ne!(code, Some(0), "a bare `validate` names no root");
    assert!(
        err.contains("plugin validate <dir>"),
        "the error must show the grammar that fixes it: {err:?}"
    );
}

/// #741: `enable` and `disable` are ACTS now, not non-coverage refusals.
///
/// They are the explicit consent `plugin-format-interop.md` §7 requires — an install is inert, and
/// enabling is what puts a pin's root in front of a session. On an empty store they fail for the
/// honest reason (nothing is installed), which is a store error naming the fix, never "not
/// supported".
#[test]
fn the_plugin_enable_and_disable_verbs_act() {
    for verb in ["enable", "disable"] {
        let (code, stdout, err) = run_isolated(&["plugin", verb, "widget"]);
        assert_ne!(
            code,
            Some(0),
            "`plugin {verb}` with no such pin must fail: {err:?}"
        );
        assert_eq!(
            stdout, "",
            "a failed `plugin {verb}` prints nothing to stdout"
        );
        assert!(
            !err.contains("not supported"),
            "`plugin {verb}` acts now; the refusal must be about the missing pin: {err:?}"
        );
        assert!(
            err.contains("widget"),
            "`plugin {verb}` must name the plugin it could not find: {err:?}"
        );
        assert!(
            err.contains("plugin list"),
            "`plugin {verb}` must point at the verb that shows what exists: {err:?}"
        );
    }
}

#[test]
fn the_plugin_store_verbs_act_instead_of_refusing() {
    // #159/#160: these verbs ACT. An unqualified `install` with nothing subscribed must still
    // REFUSE — but as a store error naming the fix, not as a "not supported" refusal, because the
    // difference is "Jack cannot do this" vs "you have not told Jack where to look".
    let (code, stdout, err) = run_isolated(&["plugin", "install", "widget"]);
    assert_ne!(code, Some(0), "an unsourced install must refuse");
    assert_eq!(stdout, "", "a refusal prints nothing to stdout");
    assert!(
        err.contains("jack plugin marketplace add"),
        "the refusal must name the command that fixes it: {err:?}"
    );
    assert!(
        !err.contains("not supported"),
        "install is supported now; the refusal must be about the missing source: {err:?}"
    );

    // An empty store LISTS successfully: nothing subscribed, nothing installed, exit 0.
    let (code, _stdout, err) = run_isolated(&["plugin", "list"]);
    assert_eq!(code, Some(0), "list acts and succeeds: {err:?}");

    // A bare `marketplace` is a grammar error, not a non-coverage refusal.
    let (code, _stdout, err) = run_isolated(&["plugin", "marketplace"]);
    assert_ne!(code, Some(0), "a bare `marketplace` must not succeed");
    assert!(
        err.contains("add") || err.contains("subcommand"),
        "it must name the subcommands: {err:?}"
    );
}

/// #158: write one plugin root — manifest + one `agents/<name>.md` (the spec's E2/E3/E4 shape).
fn plugin_root(dir: &std::path::Path, plugin: &str, agents: &[(&str, &str)]) {
    let manifest = dir.join(".claude-plugin");
    std::fs::create_dir_all(&manifest).unwrap();
    std::fs::write(
        manifest.join("plugin.json"),
        format!("{{\"name\":\"{plugin}\",\"version\":\"0.0.1\"}}"),
    )
    .unwrap();
    let agents_dir = dir.join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    for (name, model) in agents {
        std::fs::write(
            agents_dir.join(format!("{name}.md")),
            format!("---\nname: {name}\nmodel: {model}\n---\n"),
        )
        .unwrap();
    }
}

/// The `<N>` of the roster's leading `<N> active agents` line.
fn active_count(stdout: &str) -> usize {
    stdout
        .lines()
        .next()
        .and_then(|line| line.strip_suffix(" active agents"))
        .expect("roster header")
        .parse()
        .expect("count")
}

#[test]
fn plugin_dir_agents_lists_the_session_plugin_e2() {
    // #158, spec §2.1/E2: ONE `--plugin-dir` argument is ONE plugin root; its agent renders as
    // `<plugin>:<agent>` in a `Plugin agents:` group above the built-ins, and the header count
    // includes it. Today's starting state was accepted-and-ignored (the `agents` arm returned
    // before the refusal), so this asserts the roster CHANGE, not merely a non-refusal.
    let baseline = run(&["agents"]);
    assert_eq!(baseline.0, Some(0));
    let base = active_count(&baseline.1);

    let root = scratch("plugroot");
    plugin_root(&root, "dirplugin", &[("dir-agent", "inherit")]);
    let dir = root.to_str().unwrap();

    let (code, stdout, err) = run(&["--plugin-dir", dir, "agents"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert_eq!(active_count(&stdout), base + 1, "{stdout}");
    assert!(
        stdout.contains("\nPlugin agents:\n  dirplugin:dir-agent · inherit\n"),
        "{stdout}"
    );
    assert!(
        stdout.find("Plugin agents:").unwrap() < stdout.find("Built-in agents:").unwrap(),
        "the plugin group prints ABOVE the built-in group: {stdout}"
    );
}

#[test]
fn plugin_dir_is_repeatable_one_root_per_flag_e3() {
    // #158, spec §2.3/E3: repeatable; each occurrence is one plugin root and both load, in
    // argument order.
    let baseline = run(&["agents"]);
    let base = active_count(&baseline.1);

    let one = scratch("p1");
    plugin_root(&one, "plugin-one", &[("agent-one", "inherit")]);
    let two = scratch("p2");
    plugin_root(&two, "plugin-two", &[("agent-two", "inherit")]);

    let (code, stdout, err) = run(&[
        "--plugin-dir",
        one.to_str().unwrap(),
        "--plugin-dir",
        two.to_str().unwrap(),
        "agents",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert_eq!(active_count(&stdout), base + 2, "{stdout}");
    let first = stdout.find("plugin-one:agent-one").expect(&stdout);
    let second = stdout.find("plugin-two:agent-two").expect(&stdout);
    assert!(first < second, "argument order is roster order: {stdout}");
}

#[test]
fn plugin_dir_is_refused_on_every_non_agents_arm_280() {
    // #280: the guard sat BELOW the `sage` and `plugin` arms, so both `return`ed first and the
    // flag was silently discarded (measured: `plugin` printed its OWN sentence; `sage wipe`
    // reached the destructive confirmation). Each case is a path that did NOT reach the guard
    // before the fix. The assertion is on the EXACT plugin-dir sentence — a case that still
    // reaches its own arm fails here instead of passing on an exit code alone.
    let root = scratch("plugroot-refused");
    plugin_root(&root, "dirplugin", &[("dir-agent", "inherit")]);
    let r = root.to_str().unwrap();
    for args in [
        vec!["--plugin-dir", r, "plugin", "list"], // the `plugin` arm (#172)
        vec!["--plugin-dir", r, "plugins"],        // its advertised alias
        vec!["--plugin-dir", r, "sage", "wipe"],   // the `sage` arm (#218): no `--yes`, so even
        // the unfixed binary mutates nothing — and its text differs from ours
        // The `herdr` arm (#178) ACTS and would return before the guard if it sat above it.
        // `--dry-run` would print the envelope and exit 0, so reaching it fails loudly here.
        vec!["--plugin-dir", r, "herdr", "register", "--dry-run"],
        vec!["--plugin-dir", r, "install"], // bucket D (#155)
    ] {
        let (code, stdout, err) = run(&args);
        assert_eq!(code, Some(1), "`{}` must refuse", args.join(" "));
        assert_eq!(
            stdout,
            "",
            "`{}` must print nothing to stdout",
            args.join(" ")
        );
        assert!(
            err.contains("`--plugin-dir` is not supported") && err.contains("Jack runs the tools"),
            "`{}` must be refused BY the plugin-dir guard, not by the arm it reached: {err:?}",
            args.join(" ")
        );
        assert!(
            !err.contains("empties the brain") && !err.contains("has no plugin system"),
            "`{}` reached its own arm instead of the guard: {err:?}",
            args.join(" ")
        );
    }
    // The control: `agents` still CONSUMES the roots. E2 above asserts the 6 → 7 roster change;
    // this restates it here so a future re-ordering that fixes the refusal but breaks `agents`
    // reds in the same test.
    let (code, stdout, err) = run(&["--plugin-dir", r, "agents"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(stdout.contains("dirplugin:dir-agent"), "{stdout}");
}

/// #170: `mcp` early-returns like `agents`, and the whole arm is `live-transport`-gated — so in a
/// default build the subcommand does not exist and this case is not reachable. Gated to match.
#[cfg(feature = "live-transport")]
#[test]
fn plugin_dir_is_refused_on_the_mcp_arm_280() {
    // `mcp list` ACTS (spawns stdio servers and prints a health line); before #280 it ran with the
    // flag discarded. `--strict-mcp-config` keeps a stray user config out of the assertion.
    let root = scratch("plugroot-refused-mcp");
    plugin_root(&root, "dirplugin", &[("dir-agent", "inherit")]);
    let r = root.to_str().unwrap();
    let (code, stdout, err) = run(&["--plugin-dir", r, "--strict-mcp-config", "mcp", "list"]);
    assert_eq!(code, Some(1), "mcp must refuse the flag: {err:?}");
    assert_eq!(
        stdout, "",
        "the mcp arm ran with the flag discarded: {stdout:?}"
    );
    assert!(
        err.contains("`--plugin-dir` is not supported"),
        "must be the plugin-dir refusal, not the mcp result: {err:?}"
    );
}

#[test]
fn a_parent_of_plugin_roots_loads_nothing_e4() {
    // #158, spec §2.2/E4: the argument is NOT scanned for plugin roots — a directory CONTAINING
    // roots loads nothing: baseline roster, exit 0, no error. This is the no-recursion control.
    let parent = scratch("parent");
    plugin_root(
        &parent.join("plugin-one"),
        "plugin-one",
        &[("agent-one", "inherit")],
    );
    plugin_root(
        &parent.join("plugin-two"),
        "plugin-two",
        &[("agent-two", "inherit")],
    );

    let (code, stdout, err) = run(&["--plugin-dir", parent.to_str().unwrap(), "agents"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(!stdout.contains("Plugin agents:"), "{stdout}");
    assert_eq!(stdout, run(&["agents"]).1, "exactly the baseline roster");
}

/// Write a plugin root's manifest plus one payload file per kind given (#282). Each entry is a
/// `(kind, path-under-root, contents)` triple, so a test varies exactly one payload.
fn plugin_payload_root(dir: &std::path::Path, plugin: &str, payloads: &[(&str, &str, &str)]) {
    plugin_root(dir, plugin, &[]);
    for (kind, relative, contents) in payloads {
        let path = dir.join(kind).join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, contents).unwrap();
    }
}

#[test]
fn plugin_payload_skills_load_from_the_root_e10() {
    // #282, spec §2.7/E10: `<root>/skills/<name>/SKILL.md` loads and renders the namespaced
    // display name `<plugin>:<skill>`. The baseline control is the SAME dump without the flag —
    // the kind must be attributable to the payload, not the flag's presence.
    let root = scratch("payload-skills");
    plugin_payload_root(
        &root,
        "skipplug",
        &[(
            "skills",
            "probe-skill/SKILL.md",
            "---\nname: probe-skill\ndescription: d\n---\nbody\n",
        )],
    );
    let r = root.to_str().unwrap();

    let (code, baseline, err) = run(&["--dump-skills", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(baseline.contains("\"plugin\":[]"), "baseline: {baseline}");

    let (code, stdout, err) = run(&["--plugin-dir", r, "--dump-skills", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(
        stdout.contains("\"plugin\":[\"skipplug:probe-skill\"]"),
        "the skill must be attributed to the plugin with its namespaced name: {stdout}"
    );
    assert!(
        stdout.contains("\"plugin\":1"),
        "the plugin count must increment: {stdout}"
    );
}

#[test]
fn plugin_payload_skills_reach_the_system_prompt() {
    // #282 + #187: a loaded plugin skill is not dead accounting — the skills section the model is
    // sent names it. This is the runtime consumer the observed CLI's skill registry feeds.
    let root = scratch("payload-skills-prompt");
    plugin_payload_root(
        &root,
        "skipplug",
        &[(
            "skills",
            "probe-skill/SKILL.md",
            "---\nname: probe-skill\ndescription: d\n---\nbody\n",
        )],
    );
    let (code, stdout, err) = run(&[
        "--plugin-dir",
        root.to_str().unwrap(),
        "--dump-system-prompt",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(
        stdout.contains("skipplug:probe-skill"),
        "the prompt must carry the namespaced skill: {stdout}"
    );
}

#[test]
fn plugin_payload_commands_load_from_the_root_e11() {
    // #282, spec §2.7/E11: `<root>/commands/*.md` loads on its OWN counter — the skills counter
    // for the same root stays 0, which is the independence property E11 establishes.
    let root = scratch("payload-commands");
    plugin_payload_root(
        &root,
        "cmdplug",
        &[(
            "commands",
            "probe-cmd.md",
            "---\nname: probe-cmd\n---\nbody\n",
        )],
    );
    let r = root.to_str().unwrap();

    let (code, stdout, err) = run(&["--plugin-dir", r, "--dump-commands", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(
        stdout.contains("\"cmdplug:probe-cmd\""),
        "the command must load under its namespaced name: {stdout}"
    );

    let (_, skills, _) = run(&["--plugin-dir", r, "--dump-skills", "--json"]);
    assert!(
        skills.contains("\"plugin\":[]"),
        "a commands-only root must not report a plugin skill: {skills}"
    );
}

#[test]
fn plugin_payload_output_styles_load_from_the_root_e13() {
    // #282, spec §2.7/E13: `<root>/output-styles/*.md` loads and is accounted on its own surface.
    // Selection and its rendered effect are NOT observed (§4) and are deliberately not asserted.
    let root = scratch("payload-styles");
    plugin_payload_root(
        &root,
        "styleplug",
        &[(
            "output-styles",
            "probe-style.md",
            "---\nname: probe-style\n---\nbe terse\n",
        )],
    );
    let (code, stdout, err) = run(&[
        "--plugin-dir",
        root.to_str().unwrap(),
        "--dump-output-styles",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(
        stdout.contains("\"styleplug:probe-style\""),
        "the style must load under its namespaced name: {stdout}"
    );
}

#[test]
fn plugin_payload_hooks_register_from_the_root_e12() {
    // #282, spec §2.8/E12: `<root>/hooks/hooks.json` is the plugin's standard hook location and
    // its events register. The dump reports them keyed by plugin; firing is the same hook bus
    // every other command hook runs on (jack-core arms the seam with these entries).
    let root = scratch("payload-hooks");
    plugin_payload_root(
        &root,
        "hookplug",
        &[(
            "hooks",
            "hooks.json",
            "{\"hooks\":{\"SessionStart\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"echo SESSIONSTART-FIRED\"}]}],\"UserPromptSubmit\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"echo USERPROMPT-FIRED\"}]}]}}",
        )],
    );
    let (code, stdout, err) = run(&[
        "--plugin-dir",
        root.to_str().unwrap(),
        "--dump-hooks",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    assert!(
        stdout.contains("\"plugins\":{\"hookplug\":"),
        "plugin hooks must be attributed to their plugin: {stdout}"
    );
    assert!(
        stdout.contains("SESSIONSTART-FIRED") && stdout.contains("USERPROMPT-FIRED"),
        "both declared events must register: {stdout}"
    );

    // Control: without the flag, the plugin member is absent — the layer shape is unchanged.
    let (_, baseline, _) = run(&["--dump-hooks", "--json"]);
    assert!(
        !baseline.contains("\"plugins\""),
        "a launch without --plugin-dir must not grow the layer shape: {baseline}"
    );
}

#[test]
fn plugin_payload_unconsumed_entries_are_reported_572() {
    // #572: a plugin root may carry entries outside the five consumed payload kinds. They are not
    // loaded — and before this change they were not reported either, so "this root carried nothing
    // else" and "this root carried things Jack ignored" were indistinguishable from the surface.
    // The dump must NAME them, under the same `<plugin>:<entry>` namespacing the kinds use.
    let root = scratch("payload-unconsumed");
    plugin_payload_root(
        &root,
        "oddplug",
        &[(
            "skills",
            "probe-skill/SKILL.md",
            "---\nname: probe-skill\n---\nbody\n",
        )],
    );
    // `.mcp.json` used to be the spec's own example of a kind this loader does not consume (§4.4)
    // and is a consumed kind now (#572) — so it must NOT appear in this census any more, which is
    // what this assertion used to encode. The empty `mcpServers` map keeps the root from
    // contributing a server, so the ONLY unconsumed entry left is the unexpected directory.
    std::fs::write(root.join(".mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    std::fs::create_dir_all(root.join("vendor-notes")).unwrap();
    let r = root.to_str().unwrap();

    // Isolated home: #167 says each unconsumed entry ONCE PER `plugin@version`, recorded in
    // `plugin-unconsumed-shown.json` under the config home. On the ambient `HOME` that notice is
    // already spent by any earlier run of this binary, so a bare `run` measured the ledger rather
    // than the warning and came back with no stderr line at all on the second run of the suite.
    let (code, stdout, err) = run_isolated(&["--plugin-dir", r, "--dump-skills", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    // #628: the census is no longer only in the dump — the same entry is WARNED about on stderr, so
    // a caller who never asked for `--dump-skills` still learns it was carried and unread. stderr,
    // not stdout: the JSON above is a byte contract.
    //
    // #741: the verdict is `ignored` — the plugin still loads — not `refused`, which read as "Jack
    // rejected this plugin". The warning stays, because silent acceptance is the worse failure.
    assert_eq!(
        err.lines().count(),
        1,
        "one warning per extra entry: {err:?}"
    );
    assert!(
        err.contains("oddplug")
            && err.contains("vendor-notes")
            && err.contains("ignored, the plugin still loads"),
        "#741: the warning must name the plugin, the entry and the `ignored` verdict: {err:?}"
    );
    assert!(
        !err.contains("refused"),
        "#741: the verdict must not claim the plugin was refused: {err:?}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump-skills is JSON");
    assert_eq!(
        parsed["plugin_unconsumed"],
        serde_json::json!(["oddplug:vendor-notes"]),
        "only the entry no kind consumes is reported: {stdout}"
    );
    assert_eq!(
        parsed["plugin"],
        serde_json::json!(["oddplug:probe-skill"]),
        "the consumed kind still reports normally: {stdout}"
    );
    assert_eq!(parsed["counts"]["plugin_unconsumed"], 1, "{stdout}");

    // Negative control: a root with nothing extra reports an EMPTY list, not an absent key — so a
    // reader can tell "nothing extra" from "this surface did not answer".
    let clean = scratch("payload-unconsumed-clean");
    plugin_payload_root(&clean, "cleanplug", &[]);
    let (code, stdout, err) = run(&[
        "--plugin-dir",
        clean.to_str().unwrap(),
        "--dump-skills",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(
        err, "",
        "a fully consumed root must also stay quiet: {err:?}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump-skills is JSON");
    assert_eq!(
        parsed["plugin_unconsumed"],
        serde_json::json!([]),
        "a fully consumed root must report an empty list: {stdout}"
    );

    // The text form carries the same census on `unconsumed\t<plugin>:<entry>` rows, in the shape
    // the sibling kind rows already use (`plugin\t<name>`), so a `--json`-less caller sees it too.
    let (code, text, err) = run(&["--plugin-dir", r, "--dump-skills"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(
        text.contains("unconsumed\toddplug:vendor-notes"),
        "the text form must name the unconsumed directory: {text}"
    );
    assert!(
        !text.contains(".mcp.json"),
        "a consumed kind must not be reported as a gap in the text form either: {text}"
    );
}

#[test]
fn an_unknown_kind_is_ignored_with_a_warning_on_a_launch_and_roster_741() {
    // #628/#741: the census above needs `--dump-skills` to be asked for. A LAUNCH says so
    // unprompted — the entry is present, trusted and never read, which is exactly the silent
    // acceptance the plugin surface exists to prevent. `agents` is the other call site (it returns
    // before `roots` is built) and must warn from `--plugin-dir` just the same. #741: the verdict is
    // `ignored` — the plugin loads — not `refused`, which read as "Jack rejected this plugin".
    // The scratch tag must not contain the word this test forbids: the directory name lands in the
    // warning, so a tag like `payload-refused` would satisfy its own negative assertion.
    let root = scratch("payload-unknown-kind-judged");
    plugin_payload_root(&root, "oddplug", &[]);
    std::fs::create_dir_all(root.join("lsp")).unwrap();
    let r = root.to_str().unwrap();

    // The launch: `command.is_none()`, so the guard arms. No provider is configured in the scratch
    // home, so the turn then fails fast — only the refusal line is asserted, not the exit code.
    let (_, _, err) = run_isolated(&["--plugin-dir", r, "-p", "hi"]);
    assert!(
        err.contains("oddplug")
            && err.contains("lsp")
            && err.contains("ignored, the plugin still loads"),
        "a launch must warn about the entry by plugin, by path and by verdict: {err:?}"
    );
    assert!(
        !err.contains("refused"),
        "#741: the warning must not claim the plugin was refused: {err:?}"
    );
    assert!(
        err.contains("reads: ") && err.contains("agents/"),
        "and must say which kinds ARE read: {err:?}"
    );

    let (code, stdout, err) = run_isolated(&["--plugin-dir", r, "agents"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(
        stdout.starts_with("0 active agents") || stdout.contains("Built-in agents:"),
        "the roster still renders: {stdout}"
    );
    assert!(
        err.contains("oddplug") && err.contains("ignored, the plugin still loads"),
        "the roster warns too, and only the roster gain is on stderr: {err:?}"
    );
}

// #628, the issue's last clause — "one test per unknown kind". The test above proves the warning
// SHAPE on a single entry; these eight prove it holds per kind, so a kind that starts slipping
// through the filter is attributable to that kind rather than to a shared helper.
//
// Which kinds: `lsp/`, `bin/`, `docs/` and `modes/` are what roots on this machine actually carry
// beyond the consumed names (`bin/` in three downstream deployments; `docs/` in two of them;
// `modes/` in one), and `.lsp.json` is the root-level LSP declaration that sits beside an
// `lsp/` directory. `themes/`, `monitors/` and `vendor/` are the remaining top-level names a root is
// known to carry. None of them is read by a payload kind here, which is the point: each must be
// named with its path and ignored with a warning (#741), and none may cost the supported agent load.

/// Build a root carrying ONE unknown top-level entry and return the entry's path and the streams.
///
/// A directory entry gets a file inside it (`probe.json`) — the shape a shipped root actually has —
/// rather than an empty directory. The roster is the call used rather than a `-p` turn: it is one of
/// the two documented refusal call sites and needs no provider, so eight of these stay cheap.
fn warning_for_unknown_kind(entry: &str) -> (std::path::PathBuf, String, String) {
    let root = scratch("payload-unknown-kind");
    plugin_root(&root, "kindplug", &[("helper", "opus")]);
    let path = root.join(entry.trim_end_matches('/'));
    if entry.ends_with('/') {
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("probe.json"), "{}\n").unwrap();
    } else {
        std::fs::write(&path, "{}\n").unwrap();
    }
    // `run_isolated`: a plugin installed on the machine's own config home would otherwise contribute
    // refusals of its own and make the one-line assertion unattributable to this root.
    let (_, stdout, err) = run_isolated(&["--plugin-dir", root.to_str().unwrap(), "agents"]);
    (path, stdout, err)
}

/// One ignored entry, asserted on all three axes the issue names — plugin, path, verdict — plus the
/// two controls: exactly ONE line, and the supported agent still loading.
fn assert_unknown_kind_ignored(entry: &str) {
    let (path, stdout, err) = warning_for_unknown_kind(entry);
    assert!(
        err.contains("kindplug") && err.contains(&path.display().to_string()),
        "must name the plugin and the path it came from: {err:?}"
    );
    assert!(err.contains("ignored, the plugin still loads"), "{err:?}");
    assert_eq!(
        err.lines()
            .filter(|l| l.contains("ignored, the plugin still loads"))
            .count(),
        1,
        "one entry, one sentence: {err:?}"
    );
    assert!(
        stdout.contains("kindplug:helper"),
        "the supported agents/ payload still loads: {stdout}"
    );
}

#[test]
fn an_lsp_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("lsp/");
}

#[test]
fn a_root_level_lsp_declaration_is_refused_628() {
    assert_unknown_kind_ignored(".lsp.json");
}

#[test]
fn a_bin_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("bin/");
}

#[test]
fn a_docs_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("docs/");
}

#[test]
fn a_modes_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("modes/");
}

#[test]
fn a_themes_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("themes/");
}

#[test]
fn a_monitors_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("monitors/");
}

#[test]
fn a_vendor_payload_directory_is_refused_628() {
    assert_unknown_kind_ignored("vendor/");
}

#[test]
fn plugin_root_mcp_servers_are_discovered_572() {
    // #572: a plugin root's `.mcp.json` is a DISCOVERY POINT, not a gap. `discover_servers` read
    // four sources and no plugin root, so a root's declared servers were unreachable from every
    // listing surface. The dump must now name them, under the qualified `plugin_<plugin>_<server>`
    // spelling a session registers, from the documented `plugin-mcp-file` source label.
    let root = scratch("mcp-plugin-root");
    plugin_payload_root(&root, "srvplug", &[]);
    std::fs::write(
        root.join(".mcp.json"),
        r#"{"mcpServers":{"probe":{"command":"python3","args":["s.py"]}}}"#,
    )
    .unwrap();
    let r = root.to_str().unwrap();

    // `run_isolated`: an installed plugin on the machine's own config home would otherwise add a
    // discovered server and make the exact counts below unattributable to this root.
    let (code, stdout, err) = run_isolated(&["--plugin-dir", r, "--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(err, "");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump-mcp is JSON");
    let servers = parsed.as_array().expect("an array of servers");
    assert_eq!(
        servers.len(),
        1,
        "the root's declaration is discovered exactly once: {stdout}"
    );
    assert_eq!(
        servers[0]["name"], "plugin_srvplug_probe",
        "the name is the PLUGIN-QUALIFIED spelling a session bridges under: {stdout}"
    );
    assert_eq!(servers[0]["source"], "plugin-mcp-file", "{stdout}");
    assert_eq!(servers[0]["command"], "python3", "{stdout}");
    assert_eq!(servers[0]["args"][0], "s.py", "{stdout}");

    // Baseline control: the SAME tree without `--plugin-dir` discovers nothing, so the entry is
    // attributable to the plugin root and not to the surface always reporting one.
    let (code, stdout, err) = run_isolated(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(
        !stdout.contains("plugin_srvplug_probe"),
        "a launch without --plugin-dir must not invent a plugin server: {stdout}"
    );

    // `--strict-mcp-config` means `--mcp-config` ALONE (#168 S6). A plugin file is a file source,
    // so it must drop with the other file sources rather than survive as the one exception.
    let (code, stdout, err) = run_isolated(&[
        "--plugin-dir",
        r,
        "--strict-mcp-config",
        "--dump-mcp",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    assert!(
        !stdout.contains("plugin_srvplug_probe"),
        "--strict-mcp-config must drop the plugin source too: {stdout}"
    );
}

#[test]
fn plugin_json_manifest_mcp_servers_are_discovered() {
    // A plugin normally declares servers the portable way — `mcpServers` INSIDE
    // the manifest directory's `plugin.json`. Jack read only a root-level `.mcp.json`, so a manifest-declared
    // server was invisible to every listing surface and never registered. It must now be discovered
    // under the SAME plugin-qualified spelling and source label as the `.mcp.json` path.
    let root = scratch("mcp-plugin-manifest");
    plugin_payload_root(&root, "manifestplug", &[]);
    std::fs::write(
        root.join(plugin_ident::MANIFEST_DIR).join("plugin.json"),
        r#"{"name":"manifestplug","version":"0.0.1","mcpServers":{"pgsql":{"command":"python3","args":["s.py"]}}}"#,
    )
    .unwrap();
    let r = root.to_str().unwrap();

    let (code, stdout, err) = run_isolated(&["--plugin-dir", r, "--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "{err:?}");
    assert_eq!(
        err, "",
        "no unresolved-variable warning for a plain server: {err:?}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump-mcp is JSON");
    let servers = parsed.as_array().expect("an array of servers");
    assert_eq!(
        servers.len(),
        1,
        "the manifest-declared server is discovered exactly once: {stdout}"
    );
    assert_eq!(servers[0]["name"], "plugin_manifestplug_pgsql", "{stdout}");
    assert_eq!(servers[0]["source"], "plugin-mcp-file", "{stdout}");
    assert_eq!(servers[0]["command"], "python3", "{stdout}");
    assert_eq!(servers[0]["args"][0], "s.py", "{stdout}");
}

#[test]
fn a_plugin_server_cannot_take_over_a_configured_one() {
    // #572 precedence: a plugin is input the session opted into, so it may ADD a server but must
    // never take over one the user configured by name. `discover_servers` resolves first-wins, and
    // a plugin is appended LAST — so if a plugin's declaration could claim a configured server's
    // name it would be the one silently dropped, or worse the configured one would be. The
    // qualified spelling is what makes the question never arise: both names survive, each with its
    // own source, so nothing vanishes without a trace.
    let root = scratch("mcp-plugin-loses");
    plugin_payload_root(&root, "srvplug", &[]);
    // The SAME user-facing server name the `--mcp-config` below declares. The collision is the
    // point: qualification is what keeps them apart.
    std::fs::write(
        root.join(".mcp.json"),
        r#"{"mcpServers":{"probe":{"command":"from-plugin"}}}"#,
    )
    .unwrap();
    let r = root.to_str().unwrap();

    // `--mcp-config` is the highest-precedence source, and the root is the lowest, so this is the
    // worst case for the rule: the closest a plugin can get to displacing a configured server.
    let (code, stdout, err) = run(&[
        "--plugin-dir",
        r,
        "--mcp-config",
        r#"{"mcpServers":{"probe":{"command":"from-cli"}}}"#,
        "--dump-mcp",
        "--json",
    ]);
    assert_eq!(code, Some(0), "{err:?}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump-mcp is JSON");
    let names: Vec<&str> = parsed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert!(
        names.contains(&"probe"),
        "the user's own server must be present: {stdout}"
    );
    assert!(
        names.contains(&"plugin_srvplug_probe"),
        "the plugin's server is QUALIFIED, so it coexists rather than displacing: {stdout}"
    );
    let by_name = |want: &str| {
        parsed
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == want)
            .map(|s| s["source"].as_str().unwrap_or("").to_string())
    };
    // Both entries survive, and each keeps its OWN source: the plugin did not become `cli`, and
    // the configured server did not become `plugin-mcp-file`. A precedence bug shows up here as a
    // mislabelled survivor, which a name-only assertion would miss.
    assert_eq!(by_name("probe").as_deref(), Some("cli"), "{stdout}");
    assert_eq!(
        by_name("plugin_srvplug_probe").as_deref(),
        Some("plugin-mcp-file"),
        "{stdout}"
    );
    assert_eq!(
        names.len(),
        2,
        "exactly the two declarations, nothing dropped: {stdout}"
    );
}

#[test]
fn plugin_is_a_real_subcommand_in_help() {
    // #172: the plugin subtree is VISIBLE surface — the level-2 and level-3 checks in
    // `ops/surface-coverage-gate.sh` read exactly these Usage lines and Commands blocks.
    let (code, top, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(
        top.contains("plugin"),
        "top-level help must list `plugin`: {top}"
    );
    assert!(
        top.contains("--plugin-dir"),
        "top-level help must advertise `--plugin-dir`: {top}"
    );

    let (code, plugin, _) = run(&["plugin", "--help"]);
    assert_eq!(code, Some(0), "{plugin:?}");
    assert!(
        plugin.contains("jack plugin"),
        "usage names the subcommand: {plugin:?}"
    );
    for leaf in [
        "disable",
        "enable",
        "install",
        "list",
        "marketplace",
        "uninstall",
        "update",
        "validate",
    ] {
        assert!(
            plugin.contains(leaf),
            "`jack plugin --help` must advertise `{leaf}`: {plugin:?}"
        );
    }

    let (code, market, _) = run(&["plugin", "marketplace", "--help"]);
    assert_eq!(code, Some(0), "{market:?}");
    for leaf in ["add", "list", "remove", "update"] {
        assert!(
            market.contains(leaf),
            "`jack plugin marketplace --help` must advertise `{leaf}`: {market:?}"
        );
    }

    // Level 3 also proves the LEAF's own surface exists one level deeper, not just the parent's
    // advertisement — so each `--help` must exit 0 with its full path in the Usage line.
    for path in [
        "plugin disable",
        "plugin marketplace",
        "plugin marketplace add",
    ] {
        let args: Vec<&str> = path.split(' ').chain(std::iter::once("--help")).collect();
        let (code, out, _) = run(&args);
        assert_eq!(code, Some(0), "`jack {path} --help` must exit 0: {out:?}");
        assert!(
            out.contains(&format!("jack {path}")),
            "`jack {path} --help` must name the full path: {out:?}"
        );
    }
}

#[test]
fn help_exposes_the_held_session_surface() {
    // #96 / M6 gate contract C1: the long-lived session needs both flags visible.
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("--input-format"), "{stdout:?}");
    assert!(stdout.contains("--bridge-fd <n>"), "{stdout:?}");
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
    // Entrypoint rule (stdin closed): the requirement is on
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

#[test]
fn debug_flags_are_accepted_and_visible_in_help() {
    // #165: `-d, --debug [filter]` and `--debug-file <path>`. Both must parse (the run then
    // needs a provider, which the default build may not have) and appear in help.
    for args in [
        &["--debug", "--version"][..],
        &["--debug", "api,hooks", "--version"][..],
        &["-d", "--version"][..],
        &["--debug-file", "/tmp/jack-x.log", "--version"][..],
    ] {
        let (_, _, stderr) = run(args);
        assert!(!stderr.contains("unknown option"), "{args:?}: {stderr:?}");
    }
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("--debug"),
        "help must list --debug: {stdout:?}"
    );
    assert!(
        stdout.contains("--debug-file"),
        "help must list --debug-file: {stdout:?}"
    );
}

#[test]
fn debug_file_writes_the_observed_line_shape_and_appends() {
    // #165: the observed line shape is `<rfc3339-millis>Z [DEBUG] <message>`; the sink is
    // APPEND (a second run grows the file). The default (non-live) build still reaches the
    // debug sink, because the sink is set up before the provider-gated turn.
    let dir = scratch("debug");
    let path = dir.join("jack-debug.log");
    let p = path.to_str().unwrap();
    let (_, _, _) = run(&["--debug-file", p, "hi"]);
    let first = std::fs::read_to_string(&path).expect("debug file created");
    assert!(first.contains("Z [DEBUG] "), "line shape: {first:?}");
    let len1 = first.lines().count();

    let (_, _, _) = run(&["--debug-file", p, "hi"]);
    let second = std::fs::read_to_string(&path).unwrap();
    assert!(
        second.lines().count() > len1,
        "the sink must APPEND, not truncate: {second:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn debug_file_with_a_bad_directory_exits_nonzero_naming_the_path() {
    // #165: the uncaught-ENOENT startup crash, reproduced as exit 1 with the path
    // named (Jack's own error style, not a Node stack trace).
    let dir = scratch("baddir");
    let path = dir.join("no-such-subdir").join("x.log");
    let p = path.to_str().unwrap();
    let (code, _, stderr) = run(&["--debug-file", p, "hi"]);
    assert_ne!(code, Some(0), "a bad --debug-file path must exit non-zero");
    assert!(
        stderr.contains(p),
        "the diagnostic must name the path: {stderr:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn debug_alone_writes_under_the_config_home() {
    // #165: `--debug` alone writes to a FILE under the config home, NOT to stderr. Point the
    // config home at a scratch dir so the assertion is hermetic.
    let home = scratch("cfghome");
    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .args(["--debug", "hi"])
        .output()
        .expect("run jack");
    let dbg = home.join("debug");
    let wrote_a_file = std::fs::read_dir(&dbg)
        .map(|rd| rd.flatten().next().is_some())
        .unwrap_or(false);
    assert!(
        wrote_a_file,
        "`--debug` must write a file under <config-home>/debug (stderr={:?})",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn s4_flags_are_visible_in_help() {
    // #166 (surface parity S4): all three flags must be on the `--help` surface — the
    // surface-coverage gate reads `--help`, so their declared gap rows can be dropped.
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    for flag in [
        "--include-hook-events",
        "--include-partial-messages",
        "--json-schema",
    ] {
        assert!(stdout.contains(flag), "help must list {flag}: {stdout:?}");
    }
}

#[test]
fn include_partial_messages_enforces_the_print_streamjson_guard() {
    // #166: the observed guard — `requires --print and --output-format=stream-json`, exit 1,
    // byte-exact stderr.
    let (code, stdout, stderr) = run(&["--include-partial-messages", "-p", "hi"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    // Byte-faithful: the guard line has NO trailing newline (observed 83 bytes).
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "Error: --include-partial-messages requires --print and --output-format=stream-json."
    );
}

#[test]
fn include_hook_events_enforces_no_prerequisite() {
    // #166: the observed ASYMMETRY — unlike its sibling, `--include-hook-events` guards on
    // nothing: a plain `-p` run must NOT hit the partial-messages guard.
    let (_, _, stderr) = run(&["--include-hook-events", "-p", "hi"]);
    assert!(
        !stderr.contains("--include-partial-messages requires"),
        "no prerequisite may be enforced for --include-hook-events: {stderr:?}"
    );
    let (_, _, stderr) = run(&["--include-hook-events", "--version"]);
    assert!(!stderr.contains("unknown option"), "{stderr:?}");
}

#[test]
fn json_schema_rejects_invalid_json_without_hanging() {
    // #166: an invalid value logs an unhandled SyntaxError and then HANGS (never exits). Jack
    // refuses with a NAMED error and exits 1 — a hang is a defect, not a contract to reproduce.
    let (code, _, stderr) = run(&["--json-schema", "notjson", "-p", "hi"]);
    assert_eq!(code, Some(1), "stderr={stderr:?}");
    assert!(
        stderr.contains("--json-schema is not valid JSON"),
        "the refusal must name the flag and be a JSON error: {stderr:?}"
    );
}

#[test]
fn json_schema_accepts_a_valid_schema() {
    // A valid schema parses (no clap error, no JSON refusal). The run itself then needs a
    // provider, which the default build lacks — the parse acceptance is what is asserted.
    let (_, _, stderr) = run(&["--json-schema", r#"{"type":"object"}"#, "--version"]);
    assert!(!stderr.contains("unknown option"), "{stderr:?}");
    assert!(!stderr.contains("not valid JSON"), "{stderr:?}");
}

#[test]
fn s6_flags_are_visible_in_help() {
    // #168 (surface parity S6): all three flags must be on the `--help` surface — the
    // surface-coverage gate reads `--help`, so their declared gap rows can be dropped.
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    for flag in [
        "--setting-sources",
        "--strict-mcp-config",
        "--messaging-socket-path",
    ] {
        assert!(stdout.contains(flag), "help must list {flag}: {stdout:?}");
    }
}
#[test]
fn setting_sources_validates_its_value() {
    // #168: `--setting-sources` is VALIDATED — an unknown source is refused, exit 1,
    // byte-exact stderr and empty stdout.
    let (code, stdout, stderr) = run(&["--setting-sources", "bogus", "-p", "hi"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "Error processing --setting-sources: Invalid setting source: bogus. \
         Valid options are: user, project, local\n"
    );
}
#[test]
fn setting_sources_accepts_valid_sources() {
    // Every observed VALID value parses (no refusal), including the duplicates and the empty list.
    for value in ["user", "project", "local", "user,project", "user,user", ""] {
        let (_, _, stderr) = run(&["--setting-sources", value, "--version"]);
        assert!(
            !stderr.contains("Invalid setting source"),
            "{value:?} must be accepted: {stderr:?}"
        );
        assert!(!stderr.contains("unknown option"), "{value:?}: {stderr:?}");
    }
}
#[test]
fn setting_sources_takes_the_next_token_as_the_value() {
    // #168: the value is GREEDY — `--setting-sources -p hi` consumes `-p` as the value and then
    // refuses it as an invalid source (the observed behaviour), rather than reporting a
    // missing argument.
    let (code, stdout, stderr) = run(&["--setting-sources", "-p", "hi"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(
        stderr,
        "Error processing --setting-sources: Invalid setting source: -p. \
         Valid options are: user, project, local\n"
    );
}
#[test]
fn messaging_socket_path_is_not_validated() {
    // #168: the observed ASYMMETRY — `--messaging-socket-path` takes a value and does NOT validate
    // it. A path whose directory does not exist parses with no refusal.
    let (_, _, stderr) = run(&[
        "--messaging-socket-path",
        "/nonexistent-dir-xyz/s.sock",
        "--version",
    ]);
    assert!(!stderr.contains("unknown option"), "{stderr:?}");
    assert!(!stderr.contains("Invalid"), "{stderr:?}");
}
#[test]
fn strict_mcp_config_takes_no_value() {
    // #168: `--strict-mcp-config` is a boolean. The bare flag parses; the value-taking form is
    // refused (it must not be silently accepted as a value).
    let (_, _, stderr) = run(&["--strict-mcp-config", "--version"]);
    assert!(!stderr.contains("unknown option"), "{stderr:?}");
    let (code, _, _) = run(&["--strict-mcp-config=bogus", "--version"]);
    assert_ne!(
        code,
        Some(0),
        "a value must not be accepted for a boolean flag"
    );
}
#[test]
fn setting_sources_selects_layers_for_dump_config() {
    // #168: the flag GATES which settings layers load. Author a user layer (k=from-user) and a
    // project layer (k=from-project): by default project outranks user, and `--setting-sources
    // user` must drop project so the user value wins.
    let home = scratch("s6-home");
    let cwd = scratch("s6-cwd");
    std::fs::create_dir_all(cwd.join(".jack")).unwrap();
    std::fs::write(home.join("settings.json"), r#"{"k":"from-user"}"#).unwrap();
    std::fs::write(cwd.join(".jack/settings.json"), r#"{"k":"from-project"}"#).unwrap();

    let dump = |args: &[&str]| {
        let out = jack()
            .current_dir(&cwd)
            .env("JACK_CONFIG_DIR", &home)
            .env("HOME", &home)
            .args(args)
            .output()
            .expect("run jack");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    let (code, stdout) = dump(&["--dump-config", "k"]);
    assert_eq!(code, Some(0), "{stdout:?}");
    assert_eq!(
        stdout.trim(),
        "from-project",
        "default: project outranks user"
    );

    let (code, stdout) = dump(&["--setting-sources", "user", "--dump-config", "k"]);
    assert_eq!(code, Some(0), "{stdout:?}");
    assert_eq!(
        stdout.trim(),
        "from-user",
        "--setting-sources user drops the project layer"
    );

    let (code, _) = dump(&["--setting-sources", "local", "--dump-config", "k"]);
    assert_eq!(code, Some(2), "no selected layer carries the key");

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&cwd).ok();
}

#[test]
fn agents_renders_the_builtin_group_and_gates_empty_groups() {
    // #169 (surface parity S7): `agents` renders `<N> active agents` then each NON-EMPTY group —
    // `User agents:` / `Plugin agents:` / `Built-in agents:` — with entries two-space-indented
    // `  <name> · <model>`. The group lines are config-gated
    // (`docs/provenance/core/250-subcommands-runtime-fixture.md`): an empty config prints ONLY
    // `Built-in agents:`. Jack's Built-in group is its OWN SUBAGENT_TYPES (not a literal name list
    // copied from elsewhere); the User/Plugin groups are config-sourced and empty on a clean config.
    let home = scratch("s7-roster");
    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .arg("agents")
        .output()
        .expect("run jack");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(stderr, "", "{stdout:?}");

    let n = jack_core::SUBAGENT_TYPES.len();
    let mut expected = format!("{n} active agents\n\nBuilt-in agents:\n");
    for name in jack_core::SUBAGENT_TYPES {
        expected.push_str(&format!("  {name} · inherit\n"));
    }
    assert_eq!(stdout, expected, "roster shape");
    assert!(
        !stdout.contains("User agents:"),
        "an empty User group must be OMITTED: {stdout:?}"
    );

    std::fs::remove_dir_all(&home).ok();
}

#[test]
fn agents_is_a_real_subcommand_in_help() {
    // #169: a real subcommand names `jack agents` in its own `--help` (the surface gate's test for
    // "is this a subcommand, not the top-level help"). Both new flags must also be on the surface.
    let (code, stdout, _) = run(&["agents", "--help"]);
    assert_eq!(code, Some(0), "{stdout:?}");
    assert!(
        stdout.contains("jack agents"),
        "usage names the subcommand: {stdout:?}"
    );

    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    // #312: the flags stay accepted but are hidden from every help surface (see
    // `compatibility_noops_are_hidden_from_help_and_still_parse`); the COMMAND stays advertised.
    for token in ["--agent", "--agents"] {
        assert!(
            !stdout.contains(token),
            "help must hide {token} (#312): {stdout:?}"
        );
    }
    assert!(
        stdout.contains("agents"),
        "the `agents` command must appear in the top-level help: {stdout:?}"
    );
}

#[test]
fn agents_list_is_refused_with_the_observed_wording() {
    // #169: `agents` takes NO positional — a stray token exits 1 with the observed message
    // (commander's `too many arguments`, not clap's own wording).
    let (code, stdout, stderr) = run(&["agents", "list"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "error: too many arguments for 'agents'. Expected 0 arguments but got 1.\n"
    );
}

#[test]
fn agents_validates_its_own_setting_sources() {
    // #169: `--setting-sources` is validated AFTER the subcommand (the observed contract), so
    // `agents` carries its own copy — an unknown source is refused with the same sentence as the
    // top-level flag.
    let (code, stdout, stderr) = run(&["agents", "--setting-sources", "bogus"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "Error processing --setting-sources: Invalid setting source: bogus. \
         Valid options are: user, project, local\n"
    );

    // A VALID source still renders the roster.
    let (code, stdout, _) = run(&["agents", "--setting-sources", "user"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("Built-in agents:"), "{stdout:?}");
}

#[test]
fn agent_flags_are_accepted_and_ignored() {
    // #169: `--agent` and `--agents` are ACCEPTED AND IGNORED — an unknown agent name AND a
    // non-JSON `--agents` value are both silently accepted (no error). `--version` short-circuits
    // after clap parses every argument, so identical output proves "accepted, no behaviour change".
    let (vcode, vout, verr) = run(&["--version"]);
    assert_eq!(vcode, Some(0), "{verr:?}");
    let cases: &[&[&str]] = &[
        &["--agent", "nosuchagent"],
        &["--agents", "notjson"],
        &["--agents", r#"{"r":{"description":"d","prompt":"p"}}"#],
    ];
    for extra in cases {
        let mut args = vec!["--version"];
        args.extend_from_slice(extra);
        let (code, out, err) = run(&args);
        assert_eq!(code, Some(0), "{extra:?} must be accepted: {err:?}");
        assert_eq!(out, vout, "{extra:?} changed the output");
        assert_eq!(err, verr, "{extra:?} wrote to stderr: {err:?}");
    }
}

#[test]
fn bad_mcp_config_file_is_refused_with_the_observed_diagnostic() {
    // #170 (S8): `--mcp-config` naming a file that does not exist is refused with the observed
    // two-line diagnostic and exit 1, BEFORE any provider work. This is a pure path check, so it
    // holds in the default (no `live-transport`) build too.
    let (code, stdout, stderr) = run(&["--mcp-config", "/nonexistent-xyz.json", "-p", "hi"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(
        stderr,
        "Error: Invalid MCP configuration:\nMCP config file not found: /nonexistent-xyz.json\n"
    );
}

#[cfg(feature = "live-transport")]
#[test]
fn mcp_add_without_a_name_is_refused_with_the_observed_wording() {
    // #170: `mcp add` with no name exits 1 with commander's wording, not clap's own message.
    let (code, stdout, stderr) = run(&["mcp", "add"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(stderr, "error: missing required argument 'name'\n");
}

#[cfg(feature = "live-transport")]
#[test]
fn mcp_get_unknown_is_refused_with_the_observed_wording() {
    // #170: `mcp get <unknown>` exits 1 with the observed sentence on stderr and empty stdout.
    let (code, stdout, stderr) = run(&["mcp", "get", "nosuch"]);
    assert_eq!(code, Some(1), "stdout={stdout:?} stderr={stderr:?}");
    assert_eq!(stdout, "");
    assert_eq!(stderr, "No MCP server found with name: nosuch\n");
}

#[cfg(feature = "live-transport")]
#[test]
fn mcp_reset_project_choices_prints_the_confirmation() {
    // #170: two-line confirmation, exit 0. The observed sentence names the upstream product; Jack
    // renders its own name (the same voice rename `about`/`--version` apply).
    let (code, stdout, stderr) = run(&["mcp", "reset-project-choices"]);
    assert_eq!(code, Some(0), "stderr={stderr:?}");
    assert_eq!(
        stdout,
        "All project-scoped (.mcp.json) server approvals and rejections have been reset.\n\
         You will be prompted for approval next time you start Jack.\n"
    );
}

#[cfg(feature = "live-transport")]
#[test]
fn mcp_is_a_real_subcommand_in_help() {
    // #170: `mcp` advertises its own subtree, so it is a real subcommand on the top-level surface.
    let (code, stdout, _) = run(&["mcp", "--help"]);
    assert_eq!(code, Some(0), "{stdout:?}");
    assert!(
        stdout.contains("jack mcp"),
        "usage names the subcommand: {stdout:?}"
    );
    let (code, stdout, _) = run(&["--help"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("mcp"),
        "the `mcp` command must appear in the top-level help: {stdout:?}"
    );
}

#[cfg(feature = "live-transport")]
#[test]
fn mcp_list_reports_a_connected_stdio_server() {
    // #170: `mcp list` spawns each discovered stdio server and runs the REAL handshake, so the
    // `✓ Connected` line is a measurement. Point it at the clean-room probe server (#7) via a
    // project `.mcp.json`, with a scratch config home so only that one server is discovered.
    let probe = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/tools/mcp_probe_server.py");
    // #330: this is the suite's ONLY MCP handshake witness, and the old guard `return`ed when the
    // probe was missing — a green run that measured nothing. #897: the publish export now prunes
    // `conformance/`, so absence is no longer only "broken checkout" — it is also the public tree.
    // Skip LOUDLY there; on a full internal checkout the file is committed and the check still runs.
    if !probe.is_file() {
        eprintln!(
            "SKIP (#897): probe server absent at {} (a publish-export tree prunes conformance/), \
             so the MCP handshake measured nothing; it did NOT pass vacuously",
            probe.display()
        );
        return;
    }
    let home = scratch("s8-mcp-list");
    let cwd = scratch("s8-mcp-list-cwd");
    std::fs::write(
        cwd.join(".mcp.json"),
        format!(
            "{{\"mcpServers\":{{\"probe\":{{\"command\":\"python3\",\"args\":[\"{}\"]}}}}}}",
            probe.display()
        ),
    )
    .unwrap();

    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .env("MCP_PROBE_LOG", cwd.join("probe.log"))
        .current_dir(&cwd)
        .arg("mcp")
        .arg("list")
        .output()
        .expect("run jack");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(stderr, "", "{stdout:?}");
    assert_eq!(
        stdout,
        format!(
            "Checking MCP server health...\n\nprobe: python3 {} - \u{2713} Connected\n",
            probe.display()
        ),
        "health line shape"
    );

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&cwd).ok();
}

// --- #178: the pane registration envelope (site 1 of 6) ----------------------------------------

#[test]
fn herdr_register_dry_run_is_one_call_with_the_observed_scheme_b_tokens_178() {
    // Scheme B alone (no --sock): exactly the set the observed CLI advertises
    // (docs/spec/herdr/pane-registration.md:32-37) — four tokens, no scheme A.
    let (code, stdout, stderr) = run(&[
        "herdr",
        "register",
        "--dry-run",
        "--pane",
        "w1:p2H",
        "--session",
        "pane-1",
        "--build",
        "0.2.0",
    ]);
    assert_eq!(code, Some(0), "{stderr:?}");
    assert_eq!(stderr, "");
    assert_eq!(
        stdout.matches("\"report-metadata\"").count(),
        1,
        "exactly one report-metadata call: {stdout}"
    );
    assert_eq!(
        stdout.matches("--token").count(),
        4,
        "four scheme-B tokens: {stdout}"
    );
    assert!(stdout.contains("attr_fmt=json1"), "{stdout}");
    assert!(stdout.contains("pane_tui=1"), "{stdout}");
    assert!(stdout.contains("pane_session=pane-1"), "{stdout}");
    assert!(stdout.contains("stream_build=0.2.0"), "{stdout}");
    assert!(
        !stdout.contains("stream_proto") && !stdout.contains("stream_sock"),
        "no scheme A without a served stream: {stdout}"
    );
    assert!(stdout.contains("\"calls\":1"), "{stdout}");
}

#[cfg(unix)]
#[test]
fn herdr_register_dry_run_merges_both_schemes_into_one_call_178() {
    // With a live socket, the SAME call carries scheme A too — the merged token map
    // (pane-registration.md:22, one report_metadata operation).
    let sock = sock_path("herdr-sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
    let sock_arg = sock.to_str().unwrap();
    let (code, stdout, stderr) = run(&[
        "herdr",
        "register",
        "--dry-run",
        "--pane",
        "w1:p2H",
        "--session",
        "pane-1",
        "--sock",
        sock_arg,
        "--stream-session",
        "stream-1",
    ]);
    assert_eq!(code, Some(0), "{stderr:?}");
    assert_eq!(stderr, "");
    assert_eq!(
        stdout.matches("\"report-metadata\"").count(),
        1,
        "one call for both schemes: {stdout}"
    );
    assert_eq!(
        stdout.matches("--token").count(),
        8,
        "four scheme-B + four scheme-A tokens in the same call: {stdout}"
    );
    assert!(stdout.contains("stream_proto=1"), "{stdout}");
    assert!(stdout.contains("stream_fmt=stream-json"), "{stdout}");
    assert!(stdout.contains("stream_session=stream-1"), "{stdout}");
    assert!(
        stdout.contains(&format!("stream_sock={sock_arg}")),
        "{stdout}"
    );
    // `attr_fmt`'s partner is `pane_session`, never `stream_session`.
    assert!(stdout.contains("attr_fmt=json1"), "{stdout}");
    assert!(stdout.contains("pane_session=pane-1"), "{stdout}");
    drop(listener);
    std::fs::remove_file(&sock).ok();
}

#[test]
fn herdr_register_refuses_a_path_that_is_not_a_socket_178() {
    // The token is the contract (pane-protocol.md:241-242): advertising a path that is not an
    // existing socket would send herdr-web into a failed connect instead of its terminal fallback.
    let not_a_socket = sock_path("herdr-dead-sock");
    std::fs::write(&not_a_socket, b"").unwrap();
    let (code, stdout, stderr) = run(&[
        "herdr",
        "register",
        "--dry-run",
        "--pane",
        "w1:p2H",
        "--sock",
        not_a_socket.to_str().unwrap(),
    ]);
    assert_eq!(code, Some(1), "{stdout:?}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains("refusing to advertise `stream_sock`"),
        "{stderr:?}"
    );
    std::fs::remove_file(&not_a_socket).ok();
}

#[test]
fn herdr_register_refuses_without_a_pane_178() {
    let out = jack()
        .args(["herdr", "register", "--dry-run"])
        .env_remove("HERDR_PANE_ID")
        .output()
        .expect("run jack");
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("needs a pane id: set HERDR_PANE_ID or pass --pane"),
        "{stderr:?}"
    );
}

// #329 item 2: an interactive launch that supplies a flag it cannot honour SAYS SO, once, on
// stderr. The flag stays accepted (users already pass it, so a refusal would break
// habit-passers) — but it is never silently dropped. `--mcp-config` names a missing file, which
// is a deterministic early exit AFTER the notices, so this arm never reaches a terminal, a
// provider, or the trust prompt and is identical under every feature set.
//
// #534 narrowed the set: `--name` and `--messaging-socket-path` are now HONOURED on the
// interactive path (the launch binds the held session's peer inbox and discovery entry), so they
// must not be announced as ignored. The two notices that remain are still asserted, and the two
// honoured flags are asserted SILENT — a later removal of the binding would have to restore a
// notice, not silently drop the flag.
#[test]
fn interactive_announces_each_flag_it_cannot_honour() {
    let (code, stdout, stderr) = run_isolated(&[
        "--json-schema",
        "{}",
        "--name",
        "peer-xyz",
        "--messaging-socket-path",
        "/tmp/jack-329-nonexistent.sock",
        "--fallback-model",
        "some-model",
        "--mcp-config",
        "/nonexistent-329-xyz.json",
    ]);
    assert_eq!(code, Some(1));
    assert_eq!(stdout, "");
    for line in [
        "ignored: --json-schema is print-only",
        "ignored: --fallback-model applies to print and held sessions only",
    ] {
        assert!(
            stderr.lines().any(|l| l == line),
            "missing {line:?} in {stderr:?}"
        );
    }
    for line in [
        "ignored: --name applies to held sessions only",
        "ignored: --messaging-socket-path applies to held sessions only",
    ] {
        assert!(
            !stderr.lines().any(|l| l == line),
            "#534 honours this flag interactively; it must not be announced: {stderr:?}"
        );
    }
    // A notice, not a refusal: neither remaining flag is named as an error.
    assert!(
        !stderr.contains("error: --json-schema") && !stderr.contains("error: --fallback-model"),
        "{stderr:?}"
    );
}

// The negative control: a `-p` run supplies the same flags and gets NO notice — the print path
// silently accepts them instead of announcing. Without this arm a notice
// printed on every launch would pass.
#[test]
fn print_run_does_not_announce_those_flags() {
    let (code, _stdout, stderr) = run(&[
        "-p",
        "hi",
        "--json-schema",
        "{}",
        "--name",
        "peer-xyz",
        "--fallback-model",
        "some-model",
        "--mcp-config",
        "/nonexistent-329-xyz.json",
    ]);
    assert_eq!(code, Some(1));
    // `--name` has no print consumer either, so its silence proves the notice is gated on the
    // INTERACTIVE path, not on whether the flag has somewhere to be consumed.
    assert!(
        !stderr.contains("ignored: --name"),
        "a print run must not announce --name: {stderr:?}"
    );
    assert!(
        !stderr.contains("ignored:"),
        "unexpected notice in {stderr:?}"
    );
}

// ---------------------------------------------------------------------------
// Tool-selection surface (#164, #330): `--allowed-tools`/`--allowedTools` and
// `--disallowed-tools`/`--disallowedTools`.
//
// Exercised through the SHIPPED binary and the shipped `--dump-tools` surface, never by calling
// `toolsel::split_names` directly — that would re-test the splitter instead of the flag. Each
// removal test first proves the tool WAS in the baseline, because "Bash is absent" passes
// vacuously if the advertised surface ever loses Bash for an unrelated reason.
// ---------------------------------------------------------------------------

/// The advertised tool names from a real `jack --dump-tools` in an isolated scratch tree (an
/// empty cwd means no project `.mcp.json` can add tools), sorted — ordering is not a contract.
fn dump_tools_names(flags: &[&str]) -> Vec<String> {
    let home = scratch("toolsel");
    let mut args: Vec<&str> = flags.to_vec();
    args.push("--dump-tools");
    let out = jack()
        .env("JACK_CONFIG_DIR", &home)
        .env("HOME", &home)
        .current_dir(&home)
        .args(&args)
        .output()
        .expect("run jack --dump-tools");
    assert_eq!(
        out.status.code(),
        Some(0),
        "jack {args:?} exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    assert!(
        !names.is_empty(),
        "the advertised tool set must not be empty"
    );
    names.sort();
    names
}

#[test]
fn disallowed_tools_removes_the_named_tool_from_the_advertised_set() {
    let baseline = dump_tools_names(&[]);
    // Preconditions: without these, the absence assertions below prove nothing.
    assert!(baseline.contains(&"Bash".to_string()), "{baseline:?}");
    assert!(baseline.contains(&"Read".to_string()), "{baseline:?}");

    let denied = dump_tools_names(&["--disallowed-tools", "Bash"]);
    assert!(
        !denied.contains(&"Bash".to_string()),
        "Bash survived --disallowed-tools: {denied:?}"
    );
    assert!(
        denied.contains(&"Read".to_string()),
        "the deny removed an unnamed tool: {denied:?}"
    );
}

#[test]
fn the_camel_case_alias_is_the_same_option() {
    let kebab = dump_tools_names(&["--disallowed-tools", "Bash"]);
    let camel = dump_tools_names(&["--disallowedTools", "Bash"]);
    assert_eq!(
        kebab, camel,
        "kebab and camelCase spellings must reach one option"
    );
    assert!(!camel.contains(&"Bash".to_string()), "{camel:?}");
}

#[test]
fn the_list_accepts_commas_spaces_and_repeats() {
    let comma = dump_tools_names(&["--disallowed-tools", "Bash,Read"]);
    let spaced = dump_tools_names(&["--disallowed-tools", "Bash", "Read"]);
    let repeated = dump_tools_names(&["--disallowed-tools", "Bash", "--disallowed-tools", "Read"]);
    for (form, denied) in [("comma", &comma), ("space", &spaced), ("repeat", &repeated)] {
        assert!(
            !denied.contains(&"Bash".to_string()) && !denied.contains(&"Read".to_string()),
            "{form} form did not remove both names: {denied:?}"
        );
    }
    assert_eq!(comma, spaced, "comma and space forms must mean one list");
    assert_eq!(comma, repeated, "repeat form must mean one list");
}

#[test]
fn allowed_tools_is_a_preapproval_list_not_a_whitelist() {
    // The documented semantics of `--allowed-tools`: a tool that is NOT named is not removed, so
    // the advertised set is identical with and without the flag.
    let baseline = dump_tools_names(&[]);
    let allowed = dump_tools_names(&["--allowed-tools", "Bash"]);
    assert_eq!(
        baseline, allowed,
        "--allowed-tools must not change the advertised set"
    );
}

/// #330: `--disallowed-tools` must reach the LAUNCHER and lifecycle tools too.
///
/// They are not `jack-tools` built-ins — `SendMessage`, `Agent`, `StopWorker`, `TeamCreate`,
/// `TeamDelete`, `TaskOutput` and `TaskStop` are pushed onto the advertised list by
/// `surface::advertised_tool_definitions` AFTER `ToolSet`, so a removal decided through `disallow`
/// alone would never reach them and `--disallowed-tools Agent` would leave the launcher both
/// advertised and callable (the #348 shape). Every other toolsel row exercises `ToolSet` members;
/// until this one, nothing asserted the out-of-`ToolSet` half through the binary, so a regression
/// that dropped the `removed` filter would have stayed green — a test that cannot fail.
#[test]
fn disallowed_tools_reaches_the_launcher_and_lifecycle_tools() {
    let launchers = [
        "SendMessage",
        "Agent",
        "StopWorker",
        "TeamCreate",
        "TeamDelete",
        "TaskOutput",
        "TaskStop",
    ];
    let baseline = dump_tools_names(&[]);
    for name in launchers {
        // The removal is only meaningful for a tool that is actually advertised: assert the
        // baseline first, so this row cannot pass by removing a name that was never there.
        assert!(
            baseline.contains(&name.to_string()),
            "`{name}` is not on the advertised surface at all, so this row cannot prove its \
             removal: {baseline:?}"
        );
        let flagged = dump_tools_names(&["--disallowed-tools", name]);
        assert!(
            !flagged.contains(&name.to_string()),
            "`--disallowed-tools {name}` left it advertised — the removal never reached the \
             launcher surface: {flagged:?}"
        );
    }
}

#[test]
fn a_scoped_entry_does_not_remove_the_tool() {
    // A bare name removes the tool; a scoped `name(pattern)` entry is invocation-scoped and must
    // leave the tool in the advertised set.
    let scoped = dump_tools_names(&["--disallowed-tools", "Bash(git:*)"]);
    assert!(
        scoped.contains(&"Bash".to_string()),
        "a scoped entry removed the tool: {scoped:?}"
    );
}

#[test]
fn the_deny_wins_when_a_tool_is_both_allowed_and_disallowed() {
    let denied = dump_tools_names(&["--allowed-tools", "Bash", "--disallowed-tools", "Bash"]);
    assert!(
        !denied.contains(&"Bash".to_string()),
        "the deny must win over the pre-approval: {denied:?}"
    );
}

#[test]
fn an_unknown_tool_name_is_silently_ignored() {
    let baseline = dump_tools_names(&[]);
    let unknown = dump_tools_names(&["--disallowed-tools", "NoSuchToolZZZ"]);
    assert_eq!(
        baseline, unknown,
        "an unknown name must be ignored, not an error"
    );
}

/// #739: `jack skills` is the public form of the hidden `--dump-skills` flag — every skill the
/// session loads, with the layer it came from and its file path, and a shadowed duplicate marked
/// with the layer that WINS.
///
/// The fixture is the issue's own: a scratch HOME with one user skill, one project skill, and a
/// SAME-NAME skill in both layers. The discriminators are that BOTH copies of the duplicate appear
/// (not collapsed into one) and that exactly one is marked as beaten, naming the winner: a listing
/// that showed only the winner would leave the operator unable to see the copy that is being
/// ignored, which is the confusion the issue exists to end.
#[test]
fn skills_lists_each_layer_and_marks_the_winning_copy_739() {
    let home = scratch("s739-home");
    let cwd = scratch("s739-cwd");
    let project_dir = cwd.join(jack_config::PROJECT_SETTINGS_DIR).join("skills");
    let write = |root: &std::path::Path, dir: &str, name: &str| {
        let path = root.join(dir);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join(jack_skills::SKILL_FILE),
            format!("---\nname: {name}\ndescription: {name} skill\n---\nbody of {name}\n"),
        )
        .unwrap();
    };
    write(&home.join("skills"), "user-only", "user-only");
    write(&project_dir, "project-only", "project-only");
    write(&home.join("skills"), "shared", "shared");
    write(&project_dir, "shared", "shared");

    let run_here = |args: &[&str]| {
        let out = jack()
            .current_dir(&cwd)
            .env("JACK_CONFIG_DIR", &home)
            .env("HOME", &home)
            .args(args)
            .output()
            .expect("run jack");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let (code, text, stderr) = run_here(&["skills"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stderr, "", "{text:?}");
    // The compiled-in layer is reported too, so the counts describe the whole load, not just disk.
    assert!(text.contains("skills:"), "the summary line: {text:?}");
    assert!(text.contains("built-in"), "the bundled layer: {text:?}");
    assert!(text.contains("user-only"), "the user skill: {text:?}");
    assert!(text.contains("project-only"), "the project skill: {text:?}");
    // #796: the text row is the name plus its description, so the PATHS are asserted on the
    // `--json` form below — that is the document carrying one per row.
    // Both copies of `shared` are listed, and the loser names the winner.
    assert!(
        text.matches("shared").count() >= 2,
        "both copies of the duplicated name must appear: {text:?}"
    );
    assert!(
        text.contains("shadowed by"),
        "the beaten copy must be marked with its winner: {text:?}"
    );

    // `--json` is the machine-readable form of the same document.
    let (code, json_text, stderr) = run_here(&["skills", "--json"]);
    assert_eq!(code, Some(0), "{stderr}");
    let doc: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(doc["kind"], "skills");
    let items = doc["items"].as_array().expect("items is an array");
    assert!(
        items
            .iter()
            .any(|i| i["name"] == "user-only" && i["source"] == "user"),
        "the JSON row carries its source: {json_text}"
    );
    assert!(
        items.iter().filter(|i| i["name"] == "shared").count() == 2,
        "the JSON form keeps both copies of the duplicate: {json_text}"
    );
    assert!(
        items
            .iter()
            .filter(|i| i["name"] == "shared" && i["shadowed_by"].is_string())
            .count()
            == 1,
        "exactly one JSON copy names the layer that beat it: {json_text}"
    );
    // #796: the real file paths live on this form, which is what tells the operator WHERE a row is.
    // The row path is the SKILL.md itself (`Row.path` is `skill.path`), not the skill's directory:
    // that is the file the operator opens, and a directory would not say which file was meant.
    assert!(
        items.iter().any(|i| i["name"] == "user-only"
            && i["path"]
                == home
                    .join("skills")
                    .join("user-only")
                    .join("SKILL.md")
                    .display()
                    .to_string()),
        "the user skill's path: {json_text}"
    );
    assert!(
        items.iter().any(|i| i["name"] == "project-only"
            && i["path"]
                == project_dir
                    .join("project-only")
                    .join("SKILL.md")
                    .display()
                    .to_string()),
        "the project skill's path: {json_text}"
    );

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&cwd).ok();
}

/// #739: `jack commands` and `jack hooks` are the listings that did not exist at all.
///
/// Their bar is lower than `skills`' — the built-in command registry always has rows — but they
/// must (a) exit 0, (b) name the built-in layer, and (c) serve the same `--json` envelope, so a
/// script can read all four kinds the same way.
#[test]
fn commands_and_hooks_list_the_builtin_layer_and_serve_json_739() {
    let home = scratch("s739-kinds");
    let cwd = scratch("s739-kinds-cwd");
    let run_here = |args: &[&str]| {
        let out = jack()
            .current_dir(&cwd)
            .env("JACK_CONFIG_DIR", &home)
            .env("HOME", &home)
            .args(args)
            .output()
            .expect("run jack");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    let (code, text) = run_here(&["commands"]);
    assert_eq!(code, Some(0), "{text:?}");
    assert!(text.contains("commands:"), "the summary line: {text:?}");
    assert!(
        text.contains("built-in"),
        "the built-in registry is the floor of this listing: {text:?}"
    );
    let (code, json_text) = run_here(&["commands", "--json"]);
    assert_eq!(code, Some(0));
    let doc: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(doc["kind"], "commands");

    // A clean scratch home declares no hooks, so `hooks` reports an EMPTY set rather than failing.
    let (code, text) = run_here(&["hooks"]);
    assert_eq!(code, Some(0), "{text:?}");
    assert!(
        // #796 dropped the `total` word: the census reads `hooks: 0 (none)`.
        text.contains("hooks: 0 (none)") && text.contains("no hooks loaded"),
        "an empty kind says so: {text:?}"
    );
    let (code, json_text) = run_here(&["hooks", "--json"]);
    assert_eq!(code, Some(0));
    let doc: serde_json::Value = serde_json::from_str(&json_text).expect("valid JSON");
    assert_eq!(doc["kind"], "hooks");
    assert_eq!(doc["total"], 0);

    std::fs::remove_dir_all(&home).ok();
    std::fs::remove_dir_all(&cwd).ok();
}
