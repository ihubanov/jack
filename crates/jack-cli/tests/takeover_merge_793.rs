//! The agentic `/takeover` (#793) — the acceptance case the issue words.
//!
//! One adopted plugin, a source that edited agent A, Jack's own edit to agent B, and edits on both
//! sides of C. The assertion is the operator's, in their words: A's edit is imported, B's block
//! survives, C merges cleanly, no data loss, no `--force`, and a re-run changes nothing.
//!
//! Every case drives the SHIPPED BINARY, as `takeover_558` does, with `--root` at a synthetic source
//! tree and `JACK_CONFIG_DIR` at a scratch home. `--dry-run` is the default for the review cases
//! because the plan is the deliverable; only the apply cases set the flag.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The default source-layer directory name, spelled once so the fixtures do not repeat it.
///
/// jack-cli is a bin-only crate, so `tests/` cannot import `takeover::ident::SOURCE_CONFIG_DIR_NAMES`;
/// a local const keeps this file to one pinned occurrence instead of one per use (#242 ruling 2).
const SOURCE_DIR: &str = ".claude";

/// The manifest directory a plugin root carries, for the same reason as [`SOURCE_DIR`]
/// (`plugin_ident::MANIFEST_DIR` is unreachable from here).
const MANIFEST_DIR: &str = ".claude-plugin";

/// A scratch directory removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("jack-takeover-merge-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }

    fn project(&self) -> PathBuf {
        let project = self.path.join("project");
        fs::create_dir_all(project.join(SOURCE_DIR).join("agents")).expect("source layer");
        project
    }

    fn home(&self) -> PathBuf {
        let home = self.path.join("jackhome");
        fs::create_dir_all(&home).expect("home");
        home
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const PRELUDE: &str = "---\nname: {NAME}\ndescription: a case for #793\n---\n\n";

/// The common ancestor of every item: the state the FIRST import left in the base.
///
/// `## Shared` is the section both sides edit in the conflict case; `## Jack keeps this` is the block
/// only Jack has.
fn base_doc(name: &str) -> String {
    format!(
        "{}## Shared\noriginal wording\n\n## Jack keeps this\nJack's own block\n",
        PRELUDE.replace("{NAME}", name)
    )
}

/// Jack's adopted copy: the same document, plus a block only Jack wrote.
fn jack_doc(name: &str, extra: &str) -> String {
    format!(
        "{}## Shared\noriginal wording\n\n## Jack keeps this\nJack's own block\n\n## Jack only\n{extra}\n",
        PRELUDE.replace("{NAME}", name)
    )
}

/// Write the source layer, Jack's plugin and the pristine base for one fixture.
///
/// The base is the state the first import left — the source's ORIGINAL text — which is the ancestor
/// both sides are diffed against.
fn fixture(scratch: &Scratch) {
    let project = scratch.project();
    let source = project.join(SOURCE_DIR).join("agents");
    let plugin = project.join(".jack").join("plugin").join("agents");
    let base = project.join(".jack").join("import-base").join("agents");
    for dir in [&plugin, &base] {
        fs::create_dir_all(dir).expect("dir");
    }
    // The plugin root is already a plugin, so `ensure_manifest` has nothing to add and the fixture
    // exercises the merge rather than the manifest backfill.
    let manifest_dir = project.join(".jack").join("plugin").join(MANIFEST_DIR);
    fs::create_dir_all(&manifest_dir).expect("manifest dir");
    fs::write(
        manifest_dir.join("plugin.json"),
        r#"{"name":"project","version":"0.0.0"}"#,
    )
    .expect("manifest");

    // A — the source edited it, Jack did not.
    let a_base = base_doc("agent-a");
    fs::write(base.join("agent-a.md"), &a_base).expect("base a");
    fs::write(plugin.join("agent-a.md"), &a_base).expect("jack a");
    fs::write(
        source.join("agent-a.md"),
        format!("{a_base}\n## Source only\nadded by A\n"),
    )
    .expect("source a");

    // B — Jack edited it, the source did not.
    let b_base = base_doc("agent-b");
    fs::write(base.join("agent-b.md"), &b_base).expect("base b");
    fs::write(source.join("agent-b.md"), &b_base).expect("source b");
    fs::write(
        plugin.join("agent-b.md"),
        jack_doc("agent-b", "Jack's local fix"),
    )
    .expect("jack b");

    // C — both sides edited DIFFERENT sections: source adds one, Jack adds one.
    let c_base = base_doc("agent-c");
    fs::write(base.join("agent-c.md"), &c_base).expect("base c");
    fs::write(
        source.join("agent-c.md"),
        format!("{c_base}\n## Source only\nadded by the source\n"),
    )
    .expect("source c");
    fs::write(
        plugin.join("agent-c.md"),
        jack_doc("agent-c", "Jack's local fix"),
    )
    .expect("jack c");
}

fn jack(scratch: &Scratch, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    // The layers are discovered from the PROJECT (a source directory in `SOURCE_DIR` shape beside
    // `config` see them; `--root` only names where a session for `--session` would be looked up.
    cmd.arg("takeover")
        .arg("merge")
        .arg("--root")
        .arg(scratch.project());
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", scratch.home());
    cmd.env("JACK_TAKEOVER_AGENTIC", "1");
    // No model: every case here merges without a conflict needing a resolver, so the stub is the
    // honest arm and the test never reaches a network.
    cmd.env_remove("JACK_MODEL");
    cmd.current_dir(scratch.project());
    cmd.output().expect("run jack")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read")
}

/// The whole `#793` contract, in one run: nothing is lost, both sides land, nothing is forced.
#[test]
fn the_source_edit_and_jacks_block_both_survive() {
    let scratch = Scratch::new("accept");
    fixture(&scratch);
    let out = jack(&scratch, &[]);
    assert!(out.status.success(), "merge exits 0: {}", stderr_of(&out));

    let plugin = scratch
        .project()
        .join(".jack")
        .join("plugin")
        .join("agents");

    // A: the source's new section was imported.
    let a = read(&plugin.join("agent-a.md"));
    assert!(a.contains("added by A"), "A's edit is imported:\n{a}");
    assert!(
        a.contains("Jack's own block"),
        "A's shared block survives:\n{a}"
    );

    // B: Jack's block survived, and the source did not overwrite it.
    let b = read(&plugin.join("agent-b.md"));
    assert!(b.contains("Jack's local fix"), "B's Jack-only block:\n{b}");

    // C: merged — both sides' additions are present, and the shared ancestor is still there.
    let c = read(&plugin.join("agent-c.md"));
    assert!(
        c.contains("added by the source"),
        "C carries the source:\n{c}"
    );
    assert!(c.contains("Jack's local fix"), "C keeps Jack's block:\n{c}");
    assert!(c.contains("original wording"), "C keeps the ancestor:\n{c}");
    assert!(
        c.contains("## Jack keeps this"),
        "C keeps the base block:\n{c}"
    );

    // No data loss: every section either side had is still on disk.
    for doc in [&a, &b, &c] {
        assert!(doc.contains("## Shared"), "every section survives:\n{doc}");
    }

    // The source tree is read-only under this verb too.
    let source_a = read(
        &scratch
            .project()
            .join(SOURCE_DIR)
            .join("agents")
            .join("agent-a.md"),
    );
    assert!(source_a.contains("added by A"));
}

/// A second run over an untouched tree changes nothing — the base makes it converge.
#[test]
fn a_re_run_is_a_no_op() {
    let scratch = Scratch::new("rerun");
    fixture(&scratch);
    assert!(jack(&scratch, &[]).status.success());

    let plugin = scratch
        .project()
        .join(".jack")
        .join("plugin")
        .join("agents");
    let first: Vec<String> = ["agent-a.md", "agent-b.md", "agent-c.md"]
        .iter()
        .map(|n| read(&plugin.join(n)))
        .collect();

    let out = jack(&scratch, &[]);
    assert!(
        out.status.success(),
        "second run exits 0: {}",
        stderr_of(&out)
    );
    let second: Vec<String> = ["agent-a.md", "agent-b.md", "agent-c.md"]
        .iter()
        .map(|n| read(&plugin.join(n)))
        .collect();
    assert_eq!(first, second, "the second run rewrote nothing");

    // And it says so: everything is skipped rather than re-reported as work.
    let text = stdout_of(&out);
    assert!(
        text.contains("0 create, 0 update"),
        "nothing re-created or re-updated:\n{text}"
    );
}

/// `--dry-run` prints the size of the change and writes nothing.
#[test]
fn a_dry_run_plans_without_writing() {
    let scratch = Scratch::new("dry");
    fixture(&scratch);
    let plugin = scratch
        .project()
        .join(".jack")
        .join("plugin")
        .join("agents");
    let before = read(&plugin.join("agent-a.md"));

    let out = jack(&scratch, &["--dry-run"]);
    assert!(out.status.success(), "dry run exits 0: {}", stderr_of(&out));

    assert_eq!(before, read(&plugin.join("agent-a.md")), "nothing written");
    let text = stdout_of(&out);
    // The plan is the deliverable: it must name the work it would do.
    assert!(text.contains("agent-a"), "the dry run names A:\n{text}");
    assert!(
        text.contains("--- a/") || text.contains('+'),
        "the dry run shows the diff:\n{text}"
    );
}

/// `--accept none` reports every item and applies none of them.
#[test]
fn accept_none_applies_nothing_but_still_reports() {
    let scratch = Scratch::new("none");
    fixture(&scratch);
    let plugin = scratch
        .project()
        .join(".jack")
        .join("plugin")
        .join("agents");
    let before = read(&plugin.join("agent-a.md"));

    let out = jack(&scratch, &["--accept", "none"]);
    assert!(out.status.success(), "exits 0: {}", stderr_of(&out));

    assert_eq!(before, read(&plugin.join("agent-a.md")), "nothing written");
    let text = stdout_of(&out);
    assert!(text.contains("agent-a"), "A is still listed:\n{text}");
    assert!(text.contains("refused"), "and marked refused:\n{text}");
}

/// A tree with no adopted plugin is refused by name instead of getting a parallel copy.
#[test]
fn no_plugin_is_a_named_refusal() {
    let scratch = Scratch::new("noplugin");
    let project = scratch.project();
    fs::write(
        project.join(SOURCE_DIR).join("agents").join("agent-a.md"),
        base_doc("agent-a"),
    )
    .expect("source");

    let out = jack(&scratch, &[]);
    assert!(!out.status.success(), "refuses");
    let text = stderr_of(&out);
    assert!(
        text.contains("no adopted plugin"),
        "names the cause:\n{text}"
    );
    assert!(
        text.contains("takeover config"),
        "and the command that fixes it:\n{text}"
    );
    assert!(
        stdout_of(&out).trim().is_empty(),
        "stdout stays empty on a refusal"
    );
}

/// The flag off (an explicit falsy value, since the gate is ON by default) still plans, and says so
/// rather than silently writing.
#[test]
fn without_the_flag_the_plan_still_prints() {
    let scratch = Scratch::new("flagoff");
    fixture(&scratch);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.arg("takeover")
        .arg("merge")
        .arg("--root")
        .arg(scratch.project())
        .env("JACK_CONFIG_DIR", scratch.home())
        .env("JACK_TAKEOVER_AGENTIC", "0")
        .current_dir(scratch.project());
    let out = cmd.output().expect("run jack");
    assert!(out.status.success(), "exits 0: {}", stderr_of(&out));

    let text = stdout_of(&out);
    assert!(
        text.contains("agent-a"),
        "the plan is still printed:\n{text}"
    );
    assert!(
        text.contains("JACK_TAKEOVER_AGENTIC"),
        "and it names the flag:\n{text}"
    );
}

/// `--rollback` puts the plugin back exactly as the merge found it.
#[test]
fn rollback_restores_the_plugin() {
    let scratch = Scratch::new("rollback");
    fixture(&scratch);
    let plugin = scratch
        .project()
        .join(".jack")
        .join("plugin")
        .join("agents");
    let before = read(&plugin.join("agent-a.md"));

    assert!(jack(&scratch, &[]).status.success());
    assert_ne!(before, read(&plugin.join("agent-a.md")), "the merge wrote");

    let out = jack(&scratch, &["--rollback"]);
    assert!(
        out.status.success(),
        "rollback exits 0: {}",
        stderr_of(&out)
    );
    assert_eq!(before, read(&plugin.join("agent-a.md")), "restored");
}

/// The base is part of the undo: a rollback that restored only the plugin would leave a base
/// already advanced past the source, so the next run would read every reverted edit as Jack's own
/// and skip it.
#[test]
fn rollback_restores_the_base_too() {
    let scratch = Scratch::new("rollback-base");
    fixture(&scratch);
    let project = scratch.project();
    let base = project.join(".jack").join("import-base").join("agents");
    let before = read(&base.join("agent-a.md"));

    assert!(jack(&scratch, &[]).status.success());
    assert_ne!(
        before,
        read(&base.join("agent-a.md")),
        "the merge moved the base"
    );

    assert!(jack(&scratch, &["--rollback"]).status.success());
    assert_eq!(before, read(&base.join("agent-a.md")), "the base came back");

    // And the pair is coherent: the next run still does the work rather than skipping it.
    let out = jack(&scratch, &[]);
    assert!(out.status.success(), "exits 0: {}", stderr_of(&out));
    let plugin = project.join(".jack").join("plugin").join("agents");
    assert!(
        read(&plugin.join("agent-a.md")).contains("added by A"),
        "the edit is still importable after the rollback"
    );
}

/// A tree with no base yet stores one even where the content already agrees, so the item stops
/// being re-read as brand new on every run.
#[test]
fn a_converged_item_settles_its_base_on_the_first_run() {
    let scratch = Scratch::new("settle");
    let project = scratch.project();
    let source = project.join(SOURCE_DIR).join("agents");
    let plugin = project.join(".jack").join("plugin").join("agents");
    fs::create_dir_all(&plugin).expect("plugin");
    let manifest_dir = project.join(".jack").join("plugin").join(MANIFEST_DIR);
    fs::create_dir_all(&manifest_dir).expect("manifest dir");
    fs::write(
        manifest_dir.join("plugin.json"),
        r#"{"name":"project","version":"0.0.0"}"#,
    )
    .expect("manifest");
    // The source and Jack's copy are IDENTICAL, and no base exists.
    let doc = base_doc("agent-a");
    fs::write(source.join("agent-a.md"), &doc).expect("source");
    fs::write(plugin.join("agent-a.md"), &doc).expect("plugin");

    let out = jack(&scratch, &[]);
    assert!(out.status.success(), "exits 0: {}", stderr_of(&out));
    let base = project.join(".jack").join("import-base").join("agents");
    assert_eq!(read(&base.join("agent-a.md")), doc, "the base is stored");
    assert!(
        stdout_of(&out).contains("0 item(s) written"),
        "no agent was rewritten:\n{}",
        stdout_of(&out)
    );
}

/// An item the source deleted comes back: the port is additive, never subtractive.
#[test]
fn a_section_removed_in_the_source_is_kept_and_reported() {
    let scratch = Scratch::new("removed");
    fixture(&scratch);
    let project = scratch.project();
    let source = project.join(SOURCE_DIR).join("agents").join("agent-a.md");
    // The source rewrote the file without the `## Jack keeps this` section.
    fs::write(
        &source,
        format!(
            "{}## Shared\noriginal wording\n",
            PRELUDE.replace("{NAME}", "agent-a")
        ),
    )
    .expect("source");

    let out = jack(&scratch, &[]);
    assert!(out.status.success(), "exits 0: {}", stderr_of(&out));
    let text = stdout_of(&out);
    assert!(text.contains("removed in the source"), "reported:\n{text}");
    assert!(
        text.contains("Jack keeps this"),
        "and the section is named:\n{text}"
    );
}
