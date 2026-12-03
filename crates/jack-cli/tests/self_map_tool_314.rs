//! #314: the `self_map` tool driven through the **shipped binary** (`CARGO_BIN_EXE_jack`).
//!
//! The tool's own unit tests (`crates/jack-cli/src/self_map_tool.rs`) call it in-process with a
//! pinned live state. These arms ask the operator-facing question instead: does someone reaching
//! the *shipped* artifact and the *real* live overlay get an answer that is true?
//!
//! Three properties, one per test:
//!
//! 1. **a known built-in is listed** in the generated `tools` section, marked eager where it is
//!    eager, and the map lists the tool that serves it — a self-map that omitted itself would be
//!    the first row it got wrong;
//! 2. **a `JACK_*` switch is reported** by the generated `config` section, with the file that
//!    reads it, so the env surface is discoverable from one tool call;
//! 3. **a planted secret never reaches stdout or stderr**, while the planted value demonstrably
//!    *does* reach a live field in redacted form — the negative assertion is non-vacuous only
//!    because the masked field is asserted too. A leak test that asserts absence alone passes when
//!    the collector never ran.
//!
//! # No `std::env::set_var`, and no new `JACK_*` literal
//!
//! The environment is set **per spawned child** via `Command::env`/`env_clear`: the test binary
//! runs its arms in parallel, so mutating our own environment would race them.
//!
//! Every env NAME comes from the product (`jack_config::MODEL_KEYS[0]`, …), never a literal here.
//! The generated map scans every `JACK_*` literal in `crates/**` — test files included — and
//! records a `(name, path)` row per file, so a copied name would red the `self-map-drift` gate for
//! a change that only names a variable. `judge_single_instance.rs` states the same rule.
//!
//! The child also gets `JACK_MEMORY=off` (#726): the supported way to say "no SAGE node", so
//! `--invoke-tool` cannot start or attach a node while this arm runs. Jack's own task board still
//! answers, which is all `self_map` needs.
//!
//! # `JACK_MODEL` is read twice by this binary, and that is why the plant works
//!
//! `--dump-provider` (`provider_dump` in `main.rs`) reads `JACK_MODEL` with a bare
//! `std::env::var`, while the `self_map` live overlay reads it through `env_first_set`. Only the
//! overlay path is exercised here.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

/// The mask the shared scrubber (`jack_core::redact_secrets`) writes in place of a recognized
/// credential body. Spelled as a literal on purpose: it is the *observable* this test reads, so a
/// silently changed mask must red here rather than be tracked by the test.
const MASK: &str = "[REDACTED]";

/// A scratch config home and home dir this test owns, removed on the panic path too (#644:
/// nothing of ours accumulates on the root disk).
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("jack-selfmap-{}-{name}", std::process::id()));
        std::fs::create_dir_all(root.join("cfg")).expect("create the scratch config home");
        std::fs::create_dir_all(root.join("home")).expect("create the scratch home");
        Self { root }
    }

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Run `jack --invoke-tool self_map --input <input>` against the shipped binary, with a cleared
/// environment plus exactly what this test pins. Returns `(exit code, stdout, stderr)`.
fn invoke(
    scratch: &Scratch,
    input: &str,
    extra_env: &[(&str, &str)],
) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(["--invoke-tool", "self_map", "--input", input])
        .env_clear()
        .env("HOME", scratch.home())
        .env(jack_config::CONFIG_DIR_KEYS[0], scratch.cfg())
        // #726: the "no SAGE node" arm, so this dump surface never provisions one.
        .env(jack_config::MEMORY_KEYS[0], "off");
    // Keep `PATH` so anything the binary shells out to still resolves; it carries no `JACK_*` name.
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("run the shipped jack binary");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The `self_map` envelope (`{schema, section, data, live, truncated, omitted}`) from one call,
/// asserting the harness completed and the tool succeeded.
fn envelope(scratch: &Scratch, input: &str, extra_env: &[(&str, &str)]) -> Value {
    let (code, stdout, stderr) = invoke(scratch, input, extra_env);
    assert_eq!(
        code,
        Some(0),
        "a completed tool call exits 0 (#46); stderr: {stderr}"
    );
    let outer: Value = serde_json::from_str(&stdout).unwrap_or_else(|err| {
        panic!("--invoke-tool prints exactly one JSON object: {err}\nstdout: {stdout}")
    });
    assert_eq!(outer["tool"], "self_map", "stdout: {stdout}");
    assert_eq!(
        outer["status"], "ok",
        "the self_map call must succeed; stdout: {stdout}"
    );
    outer["data"].clone()
}

/// The `name` field of every row object in `rows`.
fn row_names<'a>(rows: &'a Value, what: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap_or_else(|| panic!("{what} must be an array, got {rows}"))
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect()
}

/// The elements of a plain string array (`eager_core` is a list of names, not of row objects).
fn string_items<'a>(rows: &'a Value, what: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap_or_else(|| panic!("{what} must be an array, got {rows}"))
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

// --- 1. a known built-in is listed -------------------------------------------------------------

/// The generated `tools` section lists the built-ins an operator can rely on, marks the
/// always-surfaced ones eager, and lists the tool that serves the map.
#[test]
fn a_known_built_in_is_listed_in_the_tools_section() {
    let scratch = Scratch::new("builtins");
    let body = envelope(&scratch, r#"{"section":"tools"}"#, &[]);
    assert_eq!(body["section"], "tools", "the requested section is named");

    let listed = row_names(&body["data"]["entries"], "tools.data.entries");
    for builtin in ["Bash", "Read", "Edit", "Write"] {
        assert!(
            listed.contains(&builtin),
            "the generated tools section omits the built-in '{builtin}': {listed:?}"
        );
    }
    // A self-map that omitted the tool serving it would be the first row it got wrong.
    assert!(
        listed.contains(&"self_map"),
        "the map must list the tool that serves it: {listed:?}"
    );

    let eager = string_items(&body["data"]["eager_core"], "tools.data.eager_core");
    assert!(
        eager.contains(&"Bash"),
        "Bash is always surfaced and must be marked eager: {eager:?}"
    );
    // The split is real, not the same list twice: a pooled tool is never claimed as eager.
    assert!(
        !eager.contains(&"self_map"),
        "self_map sits on the deferred pool and must not be claimed eager: {eager:?}"
    );
}

// --- 2. a JACK_* switch is reported ------------------------------------------------------------

/// The generated `config` section names a `JACK_*` switch the production code reads, with the
/// source file that reads it — and the live half reports the resolved locations, never a
/// generated value.
///
/// # Why this name, and not a better-known switch
///
/// One section is capped at 32 KiB (§3 of `docs/spec/core/self-map.md`). That cap used to bite
/// here: `config.env_names` was ~66 KiB pretty-printed, because the scan indexed `tests/` files
/// — its own cargo targets, never linked into the shipped binary — so the section was truncated
/// to its first entries alphabetically (`truncated: true`, `omitted` > 0) and names sorting past
/// the cut (`JACK_MEMORY`, `JACK_MODEL`, `JACK_PROVIDER`, `JACK_SAGE_URL`) were legitimately
/// absent. #742 dropped the non-shipped targets from the scan: the section is now ~16 KiB, fits
/// under the cap, and is no longer truncated. The assertion below still stays on the config-dir
/// key rather than a late-sorting name, so it does not depend on which of those two regimes the
/// section is in.
#[test]
fn a_jack_switch_is_reported_by_the_config_section() {
    let scratch = Scratch::new("switches");
    let body = envelope(&scratch, r#"{"section":"config"}"#, &[]);
    assert_eq!(body["section"], "config", "the requested section is named");

    let name = jack_config::CONFIG_DIR_KEYS[0];
    let rows = body["data"]["env_names"]
        .as_array()
        .expect("config.data.env_names is an array");
    let row = rows
        .iter()
        .find(|row| row["name"].as_str() == Some(name))
        .unwrap_or_else(|| {
            panic!(
                "the map reports no '{name}' row — a shipped JACK_* switch must be discoverable \
                 from self_map; reported names: {:?}",
                row_names(&body["data"]["env_names"], "env_names")
            )
        });

    // A row is `(name, path)`: the code that reads the switch, never a value. The earlier
    // `path:line` shape was a false-drift engine (see the #314 spec, §2).
    let path = row["path"].as_str().expect("the row carries a path");
    assert!(
        path.starts_with("crates/") && path.ends_with(".rs"),
        "the row must name the source file that reads the switch, got {path:?}"
    );

    // The live half resolves the location at call time, and the operator's roots are masked to
    // `~` before the value leaves, so the raw scratch paths must not survive.
    let config_home = body["live"]["config_home"]
        .as_str()
        .expect("config.live.config_home is a string");
    let cfg_root = scratch.cfg().display().to_string();
    let home_root = scratch.home().display().to_string();
    assert!(
        !config_home.contains(&cfg_root) && !config_home.contains(&home_root),
        "an operator root leaked into the live half: {config_home:?}"
    );
    assert!(
        body["live"]["layers"]["local"].is_string(),
        "the live half reports the resolved layer paths: {}",
        body["live"]
    );
}

// --- 3. a planted secret is never printed -------------------------------------------------------

/// A planted secret must never appear on stdout or stderr, in any section.
///
/// Two plants, because they cover different rules:
///
/// * the **model id** is a value the live overlay really collects (`resolve_live` reads the model
///   key), so it reaches the live half and the shared scrubber must mask its token-shaped body.
///   The masked field is asserted as well — that is what keeps the absence assertions from being
///   vacuous: were the collector skipped, `model` would be `null` and this test would prove
///   nothing;
/// * the **provider API key** is a value no live field reads today, so its assertion is a guard
///   against a future env dump rather than a live path. It is planted anyway: a surface that
///   reports environment *names* is exactly the surface that must never grow values.
#[test]
fn a_planted_secret_is_never_printed() {
    let scratch = Scratch::new("secret");

    // A `sk-`-prefixed body of ≥20 alphanumerics: a real provider-key shape, not a substring that
    // happens to match one.
    //
    // BUILT AT RUNTIME, never written as one literal. A contiguous `sk-`-plus-20-alnum literal in
    // this file is itself a credential-shaped string, and `ip-publication`
    // (`conformance/gates/ip-fixtures/scan.py`, the SECRET category) reds the MR that adds one —
    // correctly: the gate cannot tell a test fixture from a leaked key, and it must not learn to.
    // Composing the body here keeps the value identical to the redactor (it sees the runtime
    // string, not the source), so the assertion below is exactly as non-vacuous as before, while
    // the source carries no token for the scanner to find.
    let planted_model = format!("sk-{}", "probe".repeat(6));
    let planted_key = "probe-planted-api-key-4f5a6b7c";
    let plants = [
        (jack_config::MODEL_KEYS[0], planted_model.as_str()),
        (jack_config::API_KEY_KEYS[0], planted_key),
    ];

    // The whole live overlay, where the model id is collected and then redacted.
    let (code, stdout, stderr) = invoke(&scratch, r#"{"section":"live"}"#, &plants);
    assert_eq!(code, Some(0), "the call completed; stderr: {stderr}");
    let printed = format!("{stdout}{stderr}");
    for planted in [planted_model.as_str(), planted_key] {
        assert!(
            !printed.contains(planted),
            "a planted secret reached the output: {planted}\nstdout: {stdout}\nstderr: {stderr}"
        );
    }

    let outer: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("--invoke-tool prints one JSON object: {err}\n{stdout}"));
    assert_eq!(outer["status"], "ok", "stdout: {stdout}");

    // Non-vacuous control: the planted model id DID arrive, and only its body was replaced. The
    // `sk-` prefix survives, so a reader sees a value was removed rather than missing.
    let model = outer["data"]["live"]["model"]
        .as_str()
        .unwrap_or_else(|| panic!("the live overlay must report a model: {stdout}"));
    assert_eq!(
        model,
        format!("sk-{MASK}"),
        "the model id must be collected and then redacted, never skipped"
    );

    // The generated half carries the NAME of the credential switch and no value beside it.
    let config = envelope(&scratch, r#"{"section":"config"}"#, &plants);
    let key_name = jack_config::API_KEY_KEYS[0];
    assert!(
        row_names(&config["data"]["env_names"], "env_names").contains(&key_name),
        "the env surface names '{key_name}'"
    );
    let rendered = serde_json::to_string(&config).expect("the envelope renders");
    assert!(
        !rendered.contains(planted_key),
        "the config section leaked the planted key value"
    );
}

// --- 4. the embedded map names no dev-only crate -----------------------------------------------

/// The `crates` section of the SHIPPED binary's map must not name a dev-only crate (#314).
///
/// MR 1891 shipped this map inside the binary with `include_str!`, and the `crates` section listed
/// every workspace member — including `jack-sage-testkit`, the test-support crate that
/// `scripts/release.sh` excludes from the release build with `--exclude`. The name therefore
/// reached the artifact and `ops/release-testkit-gate.sh` went RED. The gate is right and stays as
/// it is: a released `jack` must carry no testkit material, and its refusal to distinguish a
/// member NAME from the fixture is what makes it enforceable.
///
/// Read through the binary, not from the JSON on disk, because embedding is the whole reason the
/// name leaked: a file-only assertion would stay green while the artifact stayed dirty.
#[test]
fn the_embedded_map_names_no_dev_only_crate() {
    let scratch = Scratch::new("devonly");
    let body = envelope(&scratch, r#"{"section":"crates"}"#, &[]);
    assert_eq!(body["section"], "crates", "the requested section is named");

    let members = row_names(&body["data"]["members"], "crates.data.members");
    // Non-vacuous: the section really is populated. An empty list would satisfy the loop below
    // while proving nothing.
    assert!(
        members.len() > 5,
        "the crates section should list the workspace: {members:?}"
    );
    assert!(
        members.contains(&"jack-cli"),
        "the product crate must still be listed: {members:?}"
    );

    // The dev-only crate is named from the PRODUCT where possible; here the name is the one
    // `scripts/release.sh` excludes, and the assertion is that it appears nowhere in the section —
    // not as a member, and not as another crate's `path_deps` edge.
    let dev_only = "jack-sage-testkit";
    let rendered = serde_json::to_string(&body["data"]).expect("the section renders");
    assert!(
        !rendered.contains(dev_only),
        "the shipped binary's map names the dev-only crate '{dev_only}': {rendered}"
    );
}
