//! The `jack-hunch` shim must not `exec` a bundled interpreter it cannot know will run (#815).
//!
//! Domain: the `install.sh` shim, extracted and run for real against a synthesized prefix.
//!
//! ## Why this exists
//!
//! An `-x` test is a permission-bit test, not an execution test. The field run installed a
//! **linux-arm64** bundle into a container that was not necessarily arm64, so the bundled
//! `lib/jack/python/bin/python3` carried the exec bit and still died `ENOEXEC`; `sh` then reported
//! the corpse as a bare `not found`. The shim `exec`ed it *before* ever considering the host
//! `python3`, so every judge call exited non-zero, the startup smoke failed, and the child's
//! stderr was discarded — the judge was dead on every trial with nothing saying so.
//!
//! ## The property
//!
//! The bundled interpreter stays **preferred** when it runs (that is #516's point: no host
//! dependency), and only a bundled interpreter that fails a one-shot probe falls through to the
//! host. Both arms are pinned here, so a future edit cannot quietly restore the blind `exec` or
//! invert the preference.
//!
//! Fully deterministic with no Python anywhere: both "interpreters" are `/bin/sh` scripts, and the
//! host one is first on a scrubbed `PATH`, so the real `python3` on a runner is never consulted.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The shim exactly as `install.sh` writes it, so this test tracks the shipped bytes rather than a
/// copy that can drift.
fn shim_source() -> String {
    let install = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../install.sh");
    let text = std::fs::read_to_string(&install)
        .unwrap_or_else(|err| panic!("read {}: {err}", install.display()));
    let mut shim = String::new();
    let mut inside = false;
    for line in text.lines() {
        if !inside {
            if line.trim_end().ends_with("<<'SHIM'") {
                inside = true;
            }
            continue;
        }
        if line.trim_end() == "SHIM" {
            break;
        }
        shim.push_str(line);
        shim.push('\n');
    }
    assert!(
        !shim.is_empty(),
        "no SHIM heredoc found in {}",
        install.display()
    );
    shim
}

fn write_exec(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

struct Prefix {
    root: PathBuf,
    /// Where the shim lives. Beside `lib` in a real prefix, but a benchmark mounts the judge tree
    /// separately, so a test can put it in its own tree (#815).
    shim_dir: PathBuf,
    /// Set as `JACK_PREFIX` when the payload is NOT beside the shim, so the well-known search
    /// reaches it deterministically without depending on the runner's own `/usr/local`.
    jack_prefix: Option<PathBuf>,
}

impl Prefix {
    /// A prefix whose shim resolves `../lib/jack/...` beside itself, exactly as installed.
    fn new(tag: &str) -> Self {
        let root = Self::root(tag);
        let shim_dir = root.join("bin");
        std::fs::create_dir_all(&shim_dir).expect("mkdir bin");
        write_exec(&shim_dir.join("jack-hunch"), &shim_source());
        std::fs::create_dir_all(root.join("lib/jack")).expect("mkdir lib");
        std::fs::write(root.join("lib/jack/hunch.pyz"), "PK\u{3}\u{4}").expect("zipapp");
        Self {
            root,
            shim_dir,
            jack_prefix: None,
        }
    }

    /// The benchmark layout (#815): the judge tree is a SEPARATE read-only mount holding only
    /// `bin/jack-hunch`, and the payload stays in the prefix. A shim that looks only beside itself
    /// finds nothing here, which is what killed every judge call in the field.
    fn separate_judge_tree(tag: &str) -> Self {
        let root = Self::root(tag);
        let shim_dir = root.join("judge/bin");
        std::fs::create_dir_all(&shim_dir).expect("mkdir judge/bin");
        write_exec(&shim_dir.join("jack-hunch"), &shim_source());
        let prefix = root.join("prefix");
        std::fs::create_dir_all(prefix.join("lib/jack")).expect("mkdir prefix lib");
        std::fs::write(prefix.join("lib/jack/hunch.pyz"), "PK\u{3}\u{4}").expect("zipapp");
        Self {
            root,
            shim_dir,
            jack_prefix: Some(prefix),
        }
    }

    fn root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "jack-shim-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn shim(&self) -> PathBuf {
        self.shim_dir.join("jack-hunch")
    }

    fn bundled(&self) -> PathBuf {
        let base = self
            .jack_prefix
            .clone()
            .unwrap_or_else(|| self.root.clone());
        base.join("lib/jack/python/bin/python3")
    }

    /// Run the shim with a host `python3` first on `PATH`. The script records its run in `marker`,
    /// so "which interpreter ran" is observable without any Python. It also REQUIRES its `.pyz`
    /// argument to exist and exits 9 otherwise: a stub that exits 0 regardless would pass even
    /// when the shim hands it a path no mount provides (#815).
    fn run(&self) -> (i32, String) {
        let marker = self.root.join("host-ran");
        let host_dir = self.root.join("hostbin");
        write_exec(
            &host_dir.join("python3"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n\
                 for a in \"$@\"; do case \"$a\" in *.pyz) [ -f \"$a\" ] || exit 9;; esac; done\n\
                 exit 0\n",
                marker.display()
            ),
        );
        let path = format!("{}:/bin:/usr/bin", host_dir.display());
        let mut cmd = Command::new("sh");
        cmd.arg(self.shim()).arg("--selftest").env("PATH", path);
        if let Some(prefix) = &self.jack_prefix {
            cmd.env("JACK_PREFIX", prefix);
        }
        let out = cmd.output().expect("run the shim");
        let recorded = std::fs::read_to_string(&marker).unwrap_or_default();
        (out.status.code().unwrap_or(-1), recorded)
    }
}

impl Drop for Prefix {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// #815, the layout that actually killed the field run: the judge tree is mounted SEPARATELY
/// (only `bin/jack-hunch` at /opt/jack-judge) while the payload lives in the prefix. A shim that
/// looks only beside itself computes `/opt/jack-judge/bin/../lib/jack/hunch.pyz`, which no mount
/// provides, and python reports it as `can't open file` — exit 2 with a host python3 present, 127
/// without one. Either way the smoke never gets a verdict and every trial runs judge-less.
#[test]
fn a_separately_mounted_judge_tree_still_finds_the_payload() {
    let prefix = Prefix::separate_judge_tree("separate-tree");

    let (code, recorded) = prefix.run();
    assert_eq!(
        code, 0,
        "the shim must find the payload in the prefix, not only beside itself"
    );
    assert!(
        recorded.contains("hunch.pyz"),
        "the interpreter must receive the zipapp, got {recorded:?}"
    );
    assert!(
        !prefix
            .shim()
            .parent()
            .expect("a parent")
            .join("../lib/jack/hunch.pyz")
            .exists(),
        "precondition: nothing may be found beside the shim in this layout"
    );
}

/// #815: a bundled interpreter that is executable but cannot run must not kill the child while a
/// host `python3` sits unused on `PATH`. Before the fix this exited `3` having never tried the host.
#[test]
fn an_unrunnable_bundled_interpreter_falls_through_to_the_host() {
    let prefix = Prefix::new("broken-bundled");
    // `-x` passes, the run fails: the shape of a wrong-arch bundle.
    write_exec(&prefix.bundled(), "#!/bin/sh\nexit 3\n");

    let (code, recorded) = prefix.run();
    assert_eq!(
        code, 0,
        "the host interpreter answered, so the shim must exit 0"
    );
    assert!(
        recorded.contains("hunch.pyz"),
        "the host interpreter must receive the zipapp as its argument, got {recorded:?}"
    );
}

/// #516 must keep holding: a bundled interpreter that DOES run is used, host `python3` or not.
#[test]
fn a_working_bundled_interpreter_is_still_preferred() {
    let prefix = Prefix::new("working-bundled");
    let marker = prefix.root.join("bundled-ran");
    write_exec(
        &prefix.bundled(),
        &format!("#!/bin/sh\nprintf ran > '{}'\nexit 0\n", marker.display()),
    );

    let (code, host_recorded) = prefix.run();
    assert_eq!(code, 0, "the bundled interpreter answered");
    assert!(
        marker.exists(),
        "the bundled interpreter must be preferred over the host one"
    );
    assert!(
        host_recorded.is_empty(),
        "the host interpreter must not be touched when the bundled one works, got {host_recorded:?}"
    );
}

/// With neither a runnable bundled interpreter nor a host `python3`, the shim still fails loudly and
/// names the cause rather than leaning on a bare `exec`.
#[test]
fn no_runnable_interpreter_fails_loudly() {
    let prefix = Prefix::new("none");
    write_exec(&prefix.bundled(), "#!/bin/sh\nexit 3\n");
    let empty = prefix.root.join("emptybin");
    std::fs::create_dir_all(&empty).expect("mkdir");

    // Absolute `/bin/sh`: this test scrubs `PATH`, so `sh` cannot be looked up through it. The
    // shim's own `#!/bin/sh` shebang and both interpreter scripts are absolute and unaffected.
    let out = Command::new("/bin/sh")
        .arg(prefix.shim())
        .env("PATH", empty.display().to_string())
        .output()
        .expect("run the shim");
    assert_eq!(
        out.status.code(),
        Some(127),
        "127 is the shim's own refusal code"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no interpreter"),
        "the refusal names its cause on stderr"
    );
}
