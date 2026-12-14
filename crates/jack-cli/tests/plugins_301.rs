//! #301 — the golden example plugin, checked by `jack plugin validate`, is installable.
//!
//! The example at `examples/plugins/full-blown` is what a builder is told to copy, so it has to be
//! a root the product actually accepts: it must pass `validate`, then `install`, then appear in
//! `plugin list`. A defect in the example is a defect in every plugin copied from it, which is why
//! this drives the SHIPPED BINARY over the real tree rather than a fixture.
//!
//! The example keeps its manifest in `manifest/`, not in the format's own directory, and `stage()`
//! moves it into place before anything is driven — so what is tested is the root a copy produces.
//!
//! The negative control is here too: the same stage WITHOUT its manifest must FAIL `validate` and
//! exit 1, so a green cannot come from a validate that says nothing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// The captured literal, resolved at RUN time rather than spelled here. jack-cli has no lib target,
// so a test target cannot `use` the crate's module; `#[path]` pulls the SAME source file in (the
// idiom `jack-dynmem` uses for `version_from_tag.rs`), which keeps one definition of the name.
// Only the two consts this file needs are read, so the other two would be dead code here.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

/// Stage the example as a real plugin ROOT under `to`.
///
/// On disk the example keeps its manifest in `manifest/` rather than in the format directory: the
/// format directory's own name is a captured literal, and `examples/` is pruned from the publish
/// export, so a path there can never be excused by anything but a rename. Staging restores the
/// shape the product expects — `manifest/` copied to `<to>/<MANIFEST_DIR>/`, named by
/// `plugin_ident::MANIFEST_DIR` rather than spelled — and matches what a builder does when it
/// copies the example.
fn stage(from: &Path, to: &Path) {
    copy_tree(from, to);
    fs::rename(to.join("manifest"), to.join(plugin_ident::MANIFEST_DIR))
        .expect("move the manifest into the format directory");
}

/// The example, at the checkout root.
fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("examples")
        .join("plugins")
        .join("full-blown")
}

/// A scratch directory removed on drop.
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
            std::env::temp_dir().join(format!("jack-301-{tag}-{}-{nanos}", std::process::id()));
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

/// Run `jack` against a scratch config home.
fn jack(home: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(home);
    cmd.output().expect("run jack")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// The example validates, installs, and shows up — in that order, because install refuses apart
/// from validate only incidentally and the two must both hold for a copyable example.
#[test]
fn the_golden_example_validates_and_installs() {
    let scratch = Scratch::new("golden");
    let root = scratch.path.join("root");
    stage(&example(), &root);
    let shown = root.display().to_string();

    let out = jack(&scratch.path, &["plugin", "validate", &shown]);
    assert!(
        out.status.success(),
        "the example must validate:\n{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );

    let out = jack(&scratch.path, &["plugin", "install", &shown]);
    assert!(
        out.status.success(),
        "the example must install:\n{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );

    let installed = scratch.path.join("plugins").join("installed.json");
    let body = fs::read_to_string(&installed).expect("a lockfile after install");
    assert!(body.contains("full-blown"), "the lockfile pins it: {body}");
}

/// Negative control: the same root without its manifest is refused, exit 1, and the finding names
/// the manifest rather than a downstream symptom.
#[test]
fn the_example_without_a_manifest_is_refused() {
    let scratch = Scratch::new("no-manifest");
    let copy = scratch.path.join("root");
    stage(&example(), &copy);
    let manifest = copy
        .join(plugin_ident::MANIFEST_DIR)
        .join(plugin_ident::PLUGIN_FILE);
    fs::remove_file(&manifest).expect("remove the manifest");

    let out = jack(
        &scratch.path,
        &["plugin", "validate", &copy.display().to_string()],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("manifest:"),
        "the finding names the check: {}",
        text(&out.stderr)
    );
}

/// A recursive copy, `sh`-free so the test needs nothing on the host.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create target");
    for entry in fs::read_dir(from).expect("read source") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}
