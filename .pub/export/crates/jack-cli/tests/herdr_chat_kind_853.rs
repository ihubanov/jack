//! #853 note — the chat launcher and the agent-kind installer.
//!
//! Both cases drive the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) as a launcher does, and both are
//! built around a fact about herdr that a hand-rolled wrapper gets wrong silently:
//!
//! * a chat pane only becomes message-level chat when Jack advertises a `stream-json` stream, which
//!   needs BOTH format flags — so `chat` must supply the pair without being asked, and must still
//!   honour an explicit override;
//! * herdr resolves an agent-kind override by ITS OWN label for an agent it already knows, so the
//!   file must not be installed as `jack.toml` — a file there is never read.
//!
//! Neither verb performs a turn, so both are exercised through `--dry-run` and a scratch `HOME`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A scratch directory removed on drop, so a failing assertion does not leak a tree.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-853k-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Run `jack` with `HOME` at the scratch root and no ambient config overrides, so the agent-kind
/// path is decided by the case and never by the operator's real config home.
fn jack(home: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("HOME", home);
    cmd.env_remove("XDG_CONFIG_HOME");
    cmd.current_dir(home);
    cmd.output().expect("run jack")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The `argv` of a `--dry-run` chat, which prints one JSON object.
fn chat_argv(output: &Output) -> Vec<String> {
    assert!(
        output.status.success(),
        "chat --dry-run succeeds: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc: serde_json::Value = serde_json::from_str(&stdout(output)).expect("one JSON object");
    doc["argv"]
        .as_array()
        .expect("argv array")
        .iter()
        .map(|v| v.as_str().expect("string argv").to_string())
        .collect()
}

/// Strip adjacent flag/value pairs into single strings so a case can assert on them as units
/// without depending on argument order.
fn pairs(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let this = &argv[index];
        if this.starts_with("--") {
            if let Some(next) = argv.get(index + 1) {
                if !next.starts_with("--") {
                    out.push(format!("{this}={next}"));
                    index += 2;
                    continue;
                }
            }
        }
        out.push(this.clone());
        index += 1;
    }
    out
}

#[test]
fn chat_supplies_the_format_pair_a_chat_pane_needs() {
    let scratch = Scratch::new("pair");
    let argv = chat_argv(&jack(&scratch.path, &["herdr", "chat", "--dry-run", "--"]));

    let pairs = pairs(&argv);
    assert!(
        pairs.contains(&"--input-format=stream-json".to_string()),
        "the input format is supplied by the verb, got {argv:?}"
    );
    assert!(
        pairs.contains(&"--output-format=stream-json".to_string()),
        "the output format is supplied by the verb, got {argv:?}"
    );
}

#[test]
fn chat_forwards_the_callers_arguments_untouched() {
    let scratch = Scratch::new("fwd");
    let argv = chat_argv(&jack(
        &scratch.path,
        &["herdr", "chat", "--dry-run", "--", "--model", "m-1"],
    ));

    assert!(
        pairs(&argv).contains(&"--model=m-1".to_string()),
        "a caller argument reaches the session, got {argv:?}"
    );
}

#[test]
fn chat_keeps_an_explicit_format_choice() {
    let scratch = Scratch::new("keep");
    let argv = chat_argv(&jack(
        &scratch.path,
        &[
            "herdr",
            "chat",
            "--dry-run",
            "--",
            "--output-format",
            "text",
        ],
    ));

    let pairs = pairs(&argv);
    assert!(
        pairs.contains(&"--output-format=text".to_string()),
        "an explicit output format wins over the default, got {argv:?}"
    );
    assert!(
        !pairs.contains(&"--output-format=stream-json".to_string()),
        "the default is not also passed, got {argv:?}"
    );
    // The input half is still supplied: it is what makes the pane a chat pane at all.
    assert!(pairs.contains(&"--input-format=stream-json".to_string()));
}

#[test]
fn install_kind_writes_the_label_herdr_actually_reads() {
    let scratch = Scratch::new("kind");
    let output = jack(&scratch.path, &["herdr", "install-kind"]);
    assert!(
        output.status.success(),
        "install-kind succeeds: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // `claude.toml`, NOT `jack.toml` — herdr only reads an override for an agent its own enum
    // knows, and it has no `jack`.
    let written = scratch
        .path
        .join(".config")
        .join("herdr")
        .join("agent-detection")
        .join("claude.toml");
    assert!(written.is_file(), "wrote {}", written.display());

    let body = fs::read_to_string(&written).expect("read the installed file");
    assert!(
        body.contains(r#"aliases = ["claude"]"#),
        "the file names the label it is installed under"
    );
    assert!(body.contains(r#"id = "jack""#), "and keeps its own id");
}

#[test]
fn install_kind_refuses_an_existing_file_unless_forced() {
    let scratch = Scratch::new("force");
    assert!(jack(&scratch.path, &["herdr", "install-kind"])
        .status
        .success());

    let again = jack(&scratch.path, &["herdr", "install-kind"]);
    assert!(!again.status.success(), "a second install refuses");
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("--force"),
        "and names the flag that overrides it"
    );

    assert!(
        jack(&scratch.path, &["herdr", "install-kind", "--force"])
            .status
            .success(),
        "--force overwrites"
    );
}

#[test]
fn install_kind_honours_xdg_config_home() {
    let scratch = Scratch::new("xdg");
    let xdg = scratch.path.join("xdg");
    fs::create_dir_all(&xdg).expect("xdg dir");

    let output = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["herdr", "install-kind"])
        .env("HOME", &scratch.path)
        .env("XDG_CONFIG_HOME", &xdg)
        .current_dir(&scratch.path)
        .output()
        .expect("run jack");
    assert!(
        output.status.success(),
        "install succeeds: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        xdg.join("herdr")
            .join("agent-detection")
            .join("claude.toml")
            .is_file(),
        "the XDG home is used when set, as herdr does"
    );
}
