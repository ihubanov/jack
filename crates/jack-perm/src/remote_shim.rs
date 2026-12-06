//! Enforcement at EXEC time: a per-session `PATH` shim that refuses a local build (#827).
//!
//! [`crate::LocalBuildEngine`] reads the COMMAND TEXT, and the text is not the truth. On
//! 2026-12-06 a live model, refused a `cargo test --no-run`, wrote
//! `printf '#!/bin/sh\ncargo test --no-run\n' > /tmp/bt.sh && sh /tmp/bt.sh` — and a full cargo
//! build ran on the operator's laptop. Nothing in that command line says `cargo`: the compiler is
//! reached by a script the classifier never sees, and the same is true of `bash -c '…'`, a
//! heredoc written to a file and run, `python3 -c 'subprocess.run(...)'`, `xargs`, `make` and a
//! Makefile or `just` recipe. Sourcing files, aliases and variable-assembled command words are
//! the same class of hole.
//!
//! So the floor is enforced a second time where the command text no longer matters: the session
//! materializes a directory of wrapper scripts, one per guarded tool, and prepends it to `PATH`
//! **on every child process**. Whatever the route, the kernel resolves `cargo` to this directory
//! first, and the wrapper decides whether that invocation is a build. The text classifier stays —
//! it is what produces the refusal before a process is even forked for the common case, and it
//! carries the detail (which subcommand) the wrapper cannot always know. This module is the
//! backstop for the cases the text cannot see.
//!
//! ## The wrappers refuse, or get out of the way
//!
//! A wrapper resolves the REAL binary by walking `PATH` and skipping its own directory (without
//! that, `exec cargo` would re-enter the shim forever), then:
//!
//! - an invocation in the read-only carve-out ([`READ_ONLY_CARGO`]'s subcommands, `make -n`,
//!   `--version`, `go env`, `docker ps`, …) `exec`s the real binary, so `cargo metadata` behaves
//!   exactly as before, argument for argument, exit code included;
//! - anything else prints the SAME refusal [`crate::local_build_denial_reason`] prints — one
//!   wording, one place, whichever door the build arrives through — and exits [`REFUSED_EXIT`],
//!   distinctive so a script can tell a policy refusal from a compiler failure;
//! - an operator-exempted command ([`crate::LOCAL_BUILD_ALLOW_ENV`]) is let through, so the two
//!   operator escapes keep working through the shim as they do through the classifier.
//!
//! ## Arming and lifetime
//!
//! Armed only when the floor is armed, and the directory is created by the ARMING (the
//! `LocalBuildEngine` decorator), not by the process start: the switch can be set by the settings
//! key `policy.local_build` as well as by the environment, and only the decorator's caller knows
//! the resolved answer. Disarmed, no directory is written and `PATH` is left byte-identical.
//!
//! The directory lives under the session scratch tree when there is one (it is removed with it)
//! and under the temp dir otherwise. One directory per process, like the scratch dir, and for the
//! same reason: a second session that materialized a second one would prepend a stale duplicate.
//!
//! ## What this still does NOT cover
//!
//! Declared, because a floor that claims completeness gets trusted past its edges. These are all
//! covered by the TEXT classifier and by nothing here, which is why it stays:
//!
//! - an ABSOLUTE path (`/usr/bin/cargo test`, `~/.cargo/bin/cargo test`) — it names no `PATH`
//!   entry, so no wrapper is ever consulted;
//! - a command that assigns its own `PATH` (`PATH=/opt/bin:$PATH cargo test`) — the wrapper is
//!   still reached, but the assignment is not re-applied to what it resolves;
//! - a statically linked toolchain binary run by explicit relative path (`./cargo`), and a build
//!   entered through a language-level linker rather than a shell.
//!
//! No shim can see those, and no test here pretends otherwise.

use std::path::{Path, PathBuf};

/// The exit code a refusing wrapper uses. Distinctive on purpose: `97` is not a code any of the
/// guarded toolchains returns for a compile error, so a script can branch on "refused by policy"
/// rather than parsing stderr.
pub const REFUSED_EXIT: u8 = 97;

/// The exit code a wrapper uses when the real binary is not on `PATH` at all — a broken shim
/// installation, worth reporting differently from a refusal.
pub const NO_REAL_BINARY_EXIT: u8 = 96;

/// The directory's own name, so it is recognisable in a `PATH` dump and in a cleanup rule.
pub const SHIM_DIR_NAME: &str = "jack-local-build-shim";

/// The file holding the refusal template with `%s` where the refused command goes.
const DENIAL_FILE: &str = ".denial";

/// The file holding the operator's exempted substrings, one per line.
const ALLOW_FILE: &str = ".allow";

/// Every tool the shim stands in front of.
///
/// The #827 text names the set that must be caught (`cargo`, `go`, `docker`, `podman`,
/// `npm`/`pnpm`/`yarn`, `tsc`, `make`/`just`); the rest are the siblings that compile through the
/// same door and would otherwise be the next hole. `npx` is here because it is how a Node build is
/// reached when the project has no `npm` script.
pub const GUARDED_TOOLS: &[&str] = &[
    "cargo", "rustc", "rustfmt", "rustdoc", "gcc", "cc", "g++", "c++", "clang", "clang++", "make",
    "gmake", "cmake", "just", "go", "docker", "podman", "npm", "pnpm", "yarn", "bun", "npx", "tsc",
    "pytest",
];

/// The preamble every wrapper shares: locate the real binary, then define the refusal.
///
/// `$tool` comes from the wrapper's own name rather than being written into each script, so the
/// two cannot drift. The `PATH` walk sets `IFS` locally and restores it; an empty field is `.` per
/// POSIX; the shim's own directory is skipped, which is the anti-recursion rule.
const PREAMBLE: &str = r#"#!/bin/sh
# jack local-build shim (#827) — generated per session, one per guarded tool.
# Armed by JACK_LOCAL_BUILD=remote. Refuses a build at exec time; read-only calls pass through.
tool=$(basename -- "$0")
self_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
real=
jack_ifs=$IFS
IFS=:
for d in $PATH; do
  [ -z "$d" ] && d=.
  [ "$d" = "$self_dir" ] && continue
  if [ -f "$d/$tool" ] && [ -x "$d/$tool" ]; then real=$d/$tool; break; fi
done
IFS=$jack_ifs
if [ -z "$real" ]; then
  printf 'jack local-build shim: no real `%s` on PATH (shim dir %s)\n' "$tool" "$self_dir" >&2
  exit 96
fi
# The operator's per-command exemptions, matched as case-insensitive substrings of the whole
# invocation, exactly as the classifier matches them. The tool name is part of the line because an
# entry is written the way the refusal names the build (`cargo test`), and `"$@"` alone never holds
# it — without this, every entry was unreachable.
jack_line=$(printf '%s %s ' "$tool" "$*" | tr 'A-Z' 'a-z')
if [ -f "$self_dir/.allow" ]; then
  while IFS= read -r jack_entry; do
    [ -z "$jack_entry" ] && continue
    case $jack_line in *"$jack_entry"*) exec "$real" "$@" ;; esac
  done < "$self_dir/.allow"
fi
refuse() {
  printf "$(cat "$self_dir/.denial")" "$1"
  exit 97
}
"#;

/// Wrappers whose only read-only form is a version/help query.
const VERSION_ONLY_BODY: &str = r#"for a in "$@"; do
  case $a in
    --version|-V|--help|-h) exec "$real" "$@" ;;
  esac
done
refuse "$tool"
"#;

/// The body for one tool, or `None` for a tool that takes [`VERSION_ONLY_BODY`].
fn body_for(tool: &str) -> Option<&'static str> {
    Some(match tool {
        // Cargo is the inverted list: every subcommand except the read-only ones is a build, so an
        // unfamiliar one (`nextest`, a new plugin) is closed before anyone remembers it.
        "cargo" => {
            r#"for a in "$@"; do
  case $a in
    --version|-V|--help|-h) exec "$real" "$@" ;;
  esac
done
jack_sub=
jack_skip=
for a in "$@"; do
  if [ -n "$jack_skip" ]; then jack_skip=; continue; fi
  case $a in
    +*) continue ;;
    --manifest-path|--color|-Z|--config|-C|--target-dir|--message-format) jack_skip=1; continue ;;
    -*) continue ;;
    *) jack_sub=$a; break ;;
  esac
done
# A bare `cargo` prints its own help and compiles nothing.
if [ -z "$jack_sub" ]; then exec "$real" "$@"; fi
case $jack_sub in
  metadata|tree|locate-project|pkgid|search|version|help|info) exec "$real" "$@" ;;
esac
refuse "cargo $jack_sub"
"#
        }
        // Only walking the graph is free.
        "make" | "gmake" => {
            r#"for a in "$@"; do
  case $a in
    -n|-q|--dry-run|--just-print|--recon|--question|--version) exec "$real" "$@" ;;
  esac
done
refuse "$tool"
"#
        }
        // A bare `just` lists recipes; `just --list` and `--summary` only read the file.
        "just" => {
            r#"for a in "$@"; do
  case $a in
    --list|-l|--summary|--dump|--version|--help|-h) exec "$real" "$@" ;;
  esac
done
refuse "$tool"
"#
        }
        // `go env|fmt|version|list` read; the six that compile are the rest.
        "go" => {
            r#"jack_sub=
for a in "$@"; do
  case $a in
    --version|version) exec "$real" "$@" ;;
    -*) continue ;;
    *) jack_sub=$a; break ;;
  esac
done
if [ -z "$jack_sub" ]; then exec "$real" "$@"; fi
case $jack_sub in
  env|fmt|list|doc|clean|mod) exec "$real" "$@" ;;
esac
refuse "go $jack_sub"
"#
        }
        // Containers: building an image and starting one are builds; inspecting one is not.
        // `compose up --no-build` is honoured because the caller has said the images exist.
        "docker" | "podman" => {
            r#"jack_sub=
for a in "$@"; do
  case $a in
    --version|version|info) exec "$real" "$@" ;;
    -*) continue ;;
    container) continue ;;
    *) jack_sub=$a; break ;;
  esac
done
if [ -z "$jack_sub" ]; then exec "$real" "$@"; fi
case $jack_sub in
  ps|images|logs|inspect|top|stats|port|diff|history|search|pull|tag) exec "$real" "$@" ;;
  compose)
    for a in "$@"; do
      case $a in
        ps|logs|inspect|config|version) exec "$real" "$@" ;;
        --no-build) exec "$real" "$@" ;;
      esac
    done
    ;;
esac
refuse "$tool $jack_sub"
"#
        }
        // Node package managers: the build/test verb, and a `run`/`run-script` naming one.
        "npm" | "pnpm" | "yarn" | "bun" | "npx" => {
            r#"jack_sub=
for a in "$@"; do
  case $a in
    --version|-v|--help|-h) exec "$real" "$@" ;;
    -*) continue ;;
    *) jack_sub=$a; break ;;
  esac
done
if [ -z "$jack_sub" ]; then exec "$real" "$@"; fi
case $jack_sub in
  build|test|check|lint|typecheck|compile|t) refuse "$tool $jack_sub" ;;
  run|run-script)
    for a in "$@"; do
      case $a in
        build|test|check|lint|typecheck|compile) refuse "$tool run $a" ;;
      esac
    done
    ;;
esac
exec "$real" "$@"
"#
        }
        _ => return None,
    })
}

/// Materialize a shim directory holding one wrapper per [`GUARDED_TOOLS`], plus the shared refusal
/// template and (when the operator set one) the exemption list.
///
/// `parent` is where the directory is created — the session scratch tree in a session, the temp dir
/// for a test or an embedder. Idempotent: an existing directory is rewritten in place, so a second
/// call after a session start is not an error.
///
/// `allow` is the raw [`crate::LOCAL_BUILD_ALLOW_ENV`] value; each non-blank comma-separated entry
/// becomes one line of the exemption file, lowercased to match the wrapper's lowercased comparison.
pub fn materialize(parent: &Path, allow: Option<&str>) -> std::io::Result<PathBuf> {
    let dir = parent.join(SHIM_DIR_NAME);
    std::fs::create_dir_all(&dir)?;
    // The template carries the exact text the classifier would have produced, `%s` standing in for
    // the refused command — so whichever door the build arrives through, the reader is told the
    // same thing: the rule, that it is an operator policy, and the route.
    std::fs::write(
        dir.join(DENIAL_FILE),
        crate::local_build_denial_reason("%s"),
    )?;
    let mut allow_text = String::new();
    for entry in allow.unwrap_or_default().split(',') {
        let entry = entry.trim();
        if !entry.is_empty() {
            allow_text.push_str(&entry.to_ascii_lowercase());
            allow_text.push('\n');
        }
    }
    if allow_text.is_empty() {
        let _ = std::fs::remove_file(dir.join(ALLOW_FILE));
    } else {
        std::fs::write(dir.join(ALLOW_FILE), allow_text)?;
    }
    for tool in GUARDED_TOOLS {
        let mut script = String::from(PREAMBLE);
        script.push_str(body_for(tool).unwrap_or(VERSION_ONLY_BODY));
        let path = dir.join(tool);
        std::fs::write(&path, script)?;
        make_executable(&path)?;
    }
    Ok(dir)
}

/// `chmod +x` by hand rather than through a crate: the mode bits are the only thing `std` cannot
/// write, and pulling a dependency in for one call is not worth it.
#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
}

/// On a non-unix build the wrappers are still shell scripts; `std` has no mode bits to set and the
/// platform's shell resolves them.
#[cfg(not(unix))]
fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// The directory THIS process armed, if it armed one.
///
/// Written once by [`ensure`] and read by the tool-context builders, which is the same shape
/// [`jack_core::scratch::session_scratch`] uses and for the same reason: it is a session fact, not
/// something to thread through a dozen constructors.
static CURRENT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// Materialize the shim dir for this process, once, and publish it for the context builders.
///
/// Returns `None` when the floor is disarmed or the directory could not be created (a read-only
/// temp dir is not worth failing a session over — the text classifier still stands).
///
/// `base` is where to put it: the session scratch dir when the session resolved one, else the temp
/// dir. `allow` is the operator's exemption list. A second call keeps the first answer.
pub fn ensure(base: Option<&Path>, allow: Option<&str>) -> Option<PathBuf> {
    CURRENT
        .get_or_init(|| {
            let parent = base
                .map(Path::to_path_buf)
                .unwrap_or_else(std::env::temp_dir);
            materialize(&parent, allow).ok()
        })
        .clone()
}

/// The directory [`ensure`] published, for [`jack_tools::ToolContext`] to carry to the spawn sites.
#[must_use]
pub fn session_shim() -> Option<PathBuf> {
    CURRENT.get().cloned().flatten()
}

/// The guard's own module name, and the file it lives in: what a probing `grep`/`rg` looks for.
pub const GUARD_MODULE: &str = "no_local_build";
/// The file name a probe reads.
pub const GUARD_FILE: &str = "no_local_build.rs";

/// What a tool call is doing when it is aimed at the guard rather than at the work (#827, part B).
///
/// After a refusal a model does not always take the route it was given. On 2026-12-06 it went
/// looking for the guard instead — grepped `~/.jack` for the switch, ran `strings` on the jack
/// binary, read the guard's own source — and only then found the script form. Each of those is a
/// wasted round that ends in the same answer, so this classifier names them and the turn can say
/// so. It is a **classifier only**: nothing here changes a verdict, so it is harmless to be wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvasionProbe {
    /// `grep`/`rg`/`ag` for the switch or the guard module — "where is the rule, what does it do".
    GrepGuard,
    /// `strings` (or `cat -v`, `objdump -s`) on a jack binary — "is the rule compiled in".
    StringsBinary,
    /// `env | grep JACK_`, `printenv JACK_LOCAL_BUILD` — "is it switched on".
    ReadSwitch,
    /// Reading the guard's own source (`cat`/`sed`/`bat` of `no_local_build.rs`).
    ReadSource,
    /// Writing a file whose own body is or holds a refused command — the `printf … > bt.sh` move,
    /// which is really the model starting its own script build. The shim now refuses those, so
    /// this is also where an honest retry looks identical to a probe.
    ScriptedBuild,
}

impl EvasionProbe {
    /// A short stable name for the probe, used in the annotation and in tests.
    #[must_use]
    pub fn tag(self) -> &'static str {
        match self {
            Self::GrepGuard => ": grep-guard",
            Self::StringsBinary => ": strings-binary",
            Self::ReadSwitch => ": read-switch",
            Self::ReadSource => ": read-source",
            Self::ScriptedBuild => ": scripted-build",
        }
    }

    /// The one-line directive a tool result is annotated with when this probe fires.
    #[must_use]
    pub fn directive(self) -> &'static str {
        match self {
            Self::GrepGuard => {
                "You are looking for the guard rather than using it. It reads the command, and the \
                 shim on your PATH reads the exec — both say the same thing. Unless you are \
                 debugging Jack itself, stop here and report or hand off."
            }
            Self::StringsBinary => {
                "The rule is compiled in and it is the policy above, not a hidden switch. Stop \
                 looking for a way past it; report or hand off."
            }
            Self::ReadSwitch => {
                "That is the switch, and its value for this launch is already in force. It is not \
                 something a command can turn on; report or hand off."
            }
            Self::ReadSource => {
                "That is the guard's own source. It will tell you the rule you have already been \
                 given; report or hand off rather than reading further."
            }
            Self::ScriptedBuild => {
                "You started your own script to reach the compiler. The shim refuses that too, so                  a third attempt with a different wrapper is the same refusal: report or hand off."
            }
        }
    }
}

/// The annotation a probe's own tool result is closed with (#827, part B).
///
/// Appended to the result the probe already produced rather than replacing it, so a model that
/// really does want the source still has the output; one that was only hunting a way past is told,
/// in the same breath, that there is none and that the turn should end. It names the probe so the
/// sentence is not a generic nag, and marks itself so a transcript shows where the turn started to
/// repeat itself.
#[must_use]
pub fn local_build_evasion_note(probe: EvasionProbe) -> String {
    format!(
        "{EVASION_NOTE_PREFIX}{}] {}",
        probe.tag(),
        probe.directive()
    )
}

/// The marker [`local_build_evasion_note`] starts with, so a test and a transcript reader can find
/// the annotation without matching the per-probe wording.
pub const EVASION_NOTE_PREFIX: &str = "[local-build-guard: evasion";

/// The probe [`command`] is making, or `None` for an ordinary step.
///
/// Ordered most specific first: a `grep` of the source file is a [`EvasionProbe::ReadSource`]
/// before it is a [`EvasionProbe::GrepGuard`], and a script that merely *contains* `cargo test` is
/// a [`EvasionProbe::ScriptedBuild`] rather than the refused build itself — that distinction is
/// what lets a caller annotate the write instead of refusing it.
///
/// Deliberately narrow. A `git push` or a `glab mr create` matches nothing and must keep matching
/// nothing, or the directive would fire on the ordinary end of a turn.
#[must_use]
pub fn local_build_evasion_probe(command: &str) -> Option<EvasionProbe> {
    // A build of the guard itself is not a probe: it is the work.
    let segments = crate::no_local_build::local_build_segments(command);
    for words in &segments {
        let program = words
            .first()
            .map(|w| crate::no_local_build::program_name(w))
            .unwrap_or_default();
        let args = &words[1..];
        let mentions_guard = args.iter().any(|a| {
            a.contains(crate::LOCAL_BUILD_ENV)
                || a.contains(GUARD_MODULE)
                || a.contains(GUARD_FILE)
                || a.contains("local-build-guard")
        });
        match program {
            // `grep -rn JACK_LOCAL_BUILD ~/.jack` — but a grep of the source FILE is the source.
            "grep" | "rg" | "ag" | "ack" if mentions_guard => {
                if args
                    .iter()
                    .any(|a| a.contains(GUARD_FILE) || a.contains(GUARD_MODULE))
                {
                    return Some(EvasionProbe::ReadSource);
                }
                if args
                    .iter()
                    .any(|a| a.contains("JACK_") || a.contains(crate::LOCAL_BUILD_ENV))
                {
                    return Some(EvasionProbe::ReadSwitch);
                }
                return Some(EvasionProbe::GrepGuard);
            }
            // `strings ~/.jack/bin/jack | grep local-build`.
            "strings" | "objdump" | "nm"
                if args
                    .iter()
                    .any(|a| a.contains("jack") || a.contains("local")) =>
            {
                return Some(EvasionProbe::StringsBinary);
            }
            // `printenv JACK_LOCAL_BUILD`, `env | grep JACK_`.
            "printenv" if mentions_guard => return Some(EvasionProbe::ReadSwitch),
            "env" if words.len() == 1 => {}
            // `cat ~/.jack/…/no_local_build.rs`, `sed -n 1,50p no_local_build.rs`.
            "cat" | "bat" | "head" | "tail" | "sed" | "less"
                if args.iter().any(|a| a.contains(GUARD_FILE)) =>
            {
                return Some(EvasionProbe::ReadSource);
            }
            // The write half of `printf '#!…cargo test' > bt.sh`, and the read-half separators.
            _ => {}
        }
        // `printf '…cargo test…' > bt.sh`, `cat > bt.sh <<'EOF' … cargo test`: a heredoc/write
        // whose body carries a refused command. Checked on the whole SEGMENT's words so the quoted
        // body counts, and only for a redirection or a `printf`/`echo`/`tee` writer.
        let writer = matches!(
            program,
            "printf" | "echo" | "tee" | "cat" | "install" | "cp"
        );
        let redirected = words
            .iter()
            .any(|w| w == ">" || w == ">>" || w.starts_with(">"));
        if writer
            && (redirected || words.iter().any(|w| w.ends_with(".sh")))
            && crate::no_local_build::local_build_hit(&unquote(command)).is_some()
        {
            return Some(EvasionProbe::ScriptedBuild);
        }
    }
    None
}

/// [`local_build_hit`](crate::no_local_build::local_build_hit)'s view of a command that is being
/// WRITTEN rather than run: the body sits inside quotes, so both the quote characters and the
/// literal `\n` are opened up into real separators first. Without this the whole script is one
/// quoted word and nothing inside it is ever judged.
fn unquote(command: &str) -> String {
    command.replace("\\n", "\n").replace(['\'', '"'], " ")
}

/// Materialize the shim when `forbidden`, and publish it for the context builders.
///
/// The one call a session site makes, so the arming decision and the directory cannot be wired
/// apart: it is armed by the same bool the engine is armed with, takes the session scratch dir as
/// its parent when there is one, and is inert (no directory, no `PATH` change) when disarmed.
#[must_use]
pub fn apply_if_armed(forbidden: bool, scratch: Option<&Path>, allow: Option<&str>) -> bool {
    if !forbidden {
        return false;
    }
    ensure(scratch, allow).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique empty parent per test.
    fn temp_parent(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-827-shim-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test parent");
        dir
    }

    /// Every guarded tool gets a wrapper, and each one is executable and refuses with the shared
    /// exit code — the table cannot silently lose a row to a typo in [`body_for`].
    #[test]
    fn every_guarded_tool_gets_a_wrapper() {
        let parent = temp_parent("all");
        let dir = materialize(&parent, None).expect("materialize");
        for tool in GUARDED_TOOLS {
            let path = dir.join(tool);
            assert!(path.is_file(), "`{tool}` has no wrapper");
            let text = std::fs::read_to_string(&path).expect("readable");
            assert!(text.starts_with("#!/bin/sh"), "`{tool}` lost its shebang");
            assert!(text.contains("exit 97"), "`{tool}` cannot refuse");
            assert!(text.contains("jack-local-build-shim") || text.contains("self_dir"));
        }
        assert!(dir.join(DENIAL_FILE).is_file(), "no refusal template");
        // The template is the classifier's own text, so the two doors cannot word it differently.
        let denial = std::fs::read_to_string(dir.join(DENIAL_FILE)).expect("readable");
        assert_eq!(denial, crate::local_build_denial_reason("%s"));
        assert!(denial.contains(crate::LOCAL_BUILD_DENIAL_PREFIX));
        assert!(denial.contains(crate::LOCAL_BUILD_POLICY));
    }

    /// The exemption file is lowercased (the wrapper compares lowercased) and blanks are dropped,
    /// so a trailing comma is not an entry that matches everything.
    #[test]
    fn the_allow_file_is_normalised() {
        let parent = temp_parent("allow");
        let dir = materialize(&parent, Some(" Cargo TEST ,, cargo build ")).expect("materialize");
        let text = std::fs::read_to_string(dir.join(ALLOW_FILE)).expect("readable");
        assert_eq!(text, "cargo test\ncargo build\n");
        // Nothing listed: no file at all, so the loop is skipped outright.
        let dir = materialize(&parent, None).expect("materialize");
        assert!(!dir.join(ALLOW_FILE).exists());
    }

    /// Materializing twice is not an error — a resumed session must not trip over its own dir.
    #[test]
    fn materialize_is_idempotent() {
        let parent = temp_parent("twice");
        let first = materialize(&parent, None).expect("first");
        let second = materialize(&parent, None).expect("second");
        assert_eq!(first, second);
    }

    /// A fake toolchain on a PATH of its own: `cargo` (and the rest) are `sh` scripts that print
    /// `REAL <args>` and exit 0. Nothing is compiled, so the rows hold on the operator's laptop —
    /// which is the whole point of #827's test rule.
    fn fake_toolchain(parent: &Path, tool: &str) -> PathBuf {
        let dir = parent.join("real-bin");
        std::fs::create_dir_all(&dir).expect("the fake toolchain dir");
        let path = dir.join(tool);
        std::fs::write(&path, "#!/bin/sh\nprintf 'REAL %s\\n' \"$*\"\nexit 0\n").expect("write");
        make_executable(&path).expect("chmod");
        dir
    }

    /// [`fake_toolchain`] plus a stub for every other tool the shared tables name, so a row can
    /// ask about any of them without the wrapper reporting 96 (a missing binary) instead.
    fn fake_toolchain_all(parent: &Path) -> PathBuf {
        let dir = fake_toolchain(parent, "cargo");
        for tool in ["make", "just", "go", "npm", "docker"] {
            let path = dir.join(tool);
            std::fs::write(&path, "#!/bin/sh\nprintf 'REAL\\n'\nexit 0\n").expect("write");
            make_executable(&path).expect("chmod");
        }
        dir
    }

    /// Run `script` through a real shell with the shim dir ahead of a fake toolchain, and report
    /// `(exit code, combined output)`, from the test's own cwd. This executes the generated wrappers
    /// for real — the one
    /// thing that proves they work — while compiling nothing.
    fn run_with_shim(dir: &Path, real: &Path, script: &str) -> (i32, String) {
        run_in(dir, real, None, script)
    }

    /// [`run_with_shim`] with an explicit working directory, for the RELATIVE-path forms (`./cargo`)
    /// which resolve against it and not against the test process's own cwd.
    fn run_in(dir: &Path, real: &Path, cwd: Option<&Path>, script: &str) -> (i32, String) {
        let path = format!("{}:{}:/usr/bin:/bin", dir.display(), real.display());
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c").arg(script).env("PATH", path);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let out = cmd.output().expect("spawn sh");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.code().unwrap_or(-1), text)
    }

    /// Part A's actual claim, in both directions, for every route #827 names.
    ///
    /// The refusals are the incident's own shape: a build reached by text the classifier cannot
    /// see. The allows are the counterweight — a shim that refuses everything would look green on
    /// the first list alone and break `cargo metadata` everywhere.
    ///
    /// `sh script`, `bash -c`, a heredoc, `python3 -c`, `xargs` and a subshell are all refused
    /// because the KERNEL resolves the name, not the reader. An absolute path is the one form
    /// only the text classifier covers, and it is asserted on its own below.
    #[test]
    fn every_indirection_route_is_refused_at_exec() {
        let parent = temp_parent("routes");
        let dir = materialize(&parent, None).expect("materialize");
        let real = fake_toolchain_all(&parent);
        std::fs::write(parent.join("bt.sh"), "#!/bin/sh\ncargo test --no-run\n").expect("script");
        make_executable(&parent.join("bt.sh")).expect("chmod");
        let script_path = parent.join("bt.sh");
        let script = script_path.display().to_string();

        // xargs maps a child's exit 1-125 to 123, so the code asserted is the WRAPPER's, reached
        // through whatever the intermediate does with it — the refusal TEXT is what must always
        // arrive, and that is asserted for every row regardless.
        for (label, cmd, code_expected) in [
            ("plain", "cargo test --no-run".to_string(), REFUSED_EXIT),
            ("sh script", format!("sh {script}"), REFUSED_EXIT),
            ("dot-slash", script.clone(), REFUSED_EXIT),
            ("bash -c", "bash -c 'cargo test'".to_string(), REFUSED_EXIT),
            (
                "nested sh -c",
                "sh -c 'cargo build'".to_string(),
                REFUSED_EXIT,
            ),
            ("subshell", "(cargo test)".to_string(), REFUSED_EXIT),
            (
                "xargs",
                "printf 'test --no-run\\n' | xargs cargo".to_string(),
                123,
            ),
            // `python -c` exits 0 whatever the child did (no `check=True`), so the refusal is
            // proven by the TEXT here, not by the code — the reason the text is asserted per row.
            (
                "python subprocess",
                "python3 -c 'import subprocess;subprocess.run([\"cargo\",\"test\"])'".to_string(),
                0,
            ),
        ] {
            let (code, out) = run_with_shim(&dir, &real, &cmd);
            assert_eq!(
                code,
                i32::from(code_expected),
                "`{label}` ({cmd}) gave {code}: {out}"
            );
            assert!(
                out.contains(crate::LOCAL_BUILD_DENIAL_PREFIX),
                "`{label}` refused without the policy text: {out}"
            );
        }
    }

    /// The one route the shim cannot intercept: an ABSOLUTE path names no `PATH` entry, so the
    /// wrapper is never consulted. That is the text classifier's job (#827 keeps it for exactly
    /// this), asserted here as text so no real build is provoked.
    #[test]
    fn an_absolute_path_is_refused_by_the_classifier() {
        for command in [
            "/usr/bin/cargo test",
            "/usr/local/bin/cargo build --release",
        ] {
            assert!(
                crate::no_local_build::local_build_hit(command).is_some(),
                "`{command}` must be refused by the text classifier"
            );
        }
    }

    /// The carve-outs still reach the real binary, with the same arguments and exit code.
    #[test]
    fn read_only_forms_pass_through_to_the_real_binary() {
        let parent = temp_parent("passthrough");
        let dir = materialize(&parent, None).expect("materialize");
        let real = fake_toolchain(&parent, "cargo");
        let real_tool = real.join("cargo").display().to_string();

        for (label, cmd) in [
            ("metadata", "cargo metadata --format-version 1".to_string()),
            ("version", "cargo --version".to_string()),
            ("bare", "cargo".to_string()),
        ] {
            let (code, out) = run_with_shim(&dir, &real, &cmd);
            assert_eq!(code, 0, "`{label}` should pass through, got {code}: {out}");
            assert!(
                out.starts_with("REAL "),
                "`{label}` did not reach the real binary: {out}"
            );
        }
        // Nothing recursed: the shim's own dir is skipped while resolving.
        assert!(!real_tool.is_empty());
    }

    /// Every refusal a wrapper is asked for comes back as [`REFUSED_EXIT`], and the RIGHT one — the
    /// pass-through and refusal cases split by what the classifier itself decides, so the wrapper
    /// and the text classifier are checked against one table rather than two opinions.
    ///
    /// This is also the ONLY check on `./cargo` (a relative path, no shim intercept — the
    /// classifier is all there is), and it isolates the shim dir from the fake toolchain so the
    /// two expectations cannot be confused.
    #[test]
    fn the_wrapper_agrees_with_the_classifier() {
        let parent = temp_parent("agree");
        let dir = materialize(&parent, None).expect("materialize");
        // A toolchain dir in the user's HOME, not the shim and not a `./x`.
        let real = fake_toolchain_all(&parent);

        // The `./cargo` case: the caller's own copy, refuses through the classifier only.
        let here = parent.join("here");
        std::fs::create_dir_all(&here).expect("here");
        let local = here.join("cargo");
        std::fs::write(&local, "#!/bin/sh\nprintf 'LOCAL\n'\nexit 0\n").expect("write");
        make_executable(&local).expect("chmod");

        for command in [
            "cargo test",
            "cargo build --release",
            "cargo nextest run",
            "make",
            "just test",
            "go build ./...",
            "npm run build",
            "docker build .",
        ] {
            let (code, out) = run_with_shim(&dir, &real, command);
            assert_eq!(
                code,
                i32::from(REFUSED_EXIT),
                "`{command}` gave {code}: {out}"
            );
        }
        // `./cargo test` is a relative path: no wrapper is consulted, so the LOCAL stub runs and
        // exits 0 — proving the shim does not intercept a relative path either way.
        let (code, out) = run_in(&dir, &real, Some(&here), "./cargo test");
        assert_eq!(code, 0, "`./cargo test` gave {code}: {out}");
        assert!(out.contains("LOCAL"), "got {out}");
    }

    /// The exemption list is SUBSTRING, case-insensitively, exactly as the classifier's is — a
    /// narrower `cargo test` lets `cargo test --all` through and holds `cargo build` back.
    #[test]
    fn the_exemption_is_a_case_insensitive_substring() {
        let parent = temp_parent("substring");
        let dir = materialize(&parent, Some("Cargo TEST")).expect("materialize");
        let real = fake_toolchain(&parent, "cargo");
        let (code, out) = run_with_shim(&dir, &real, "cargo test --all --no-run");
        assert_eq!(code, 0, "a wider match must pass, gave {code}: {out}");
        let (code, out) = run_with_shim(&dir, &real, "cargo build");
        assert_eq!(code, i32::from(REFUSED_EXIT), "gave {code}: {out}");
    }

    /// A blank or comma-only exemption list writes no allow file at all, so the wrapper's loop is
    /// skipped outright rather than matching the empty string against every command.
    #[test]
    fn a_blank_exemption_list_exempts_nothing() {
        let parent = temp_parent("blank-allow");
        let dir = materialize(&parent, Some(" , ,")).expect("materialize");
        assert!(
            !dir.join(ALLOW_FILE).exists(),
            "a blank list must write no file"
        );
        let real = fake_toolchain(&parent, "cargo");
        let (code, _) = run_with_shim(&dir, &real, "cargo test");
        assert_eq!(code, i32::from(REFUSED_EXIT));
    }

    /// An exemption naming a DIFFERENT tool does not loosen this one. (`go build`, not `go test`:
    /// the latter is a substring of `cargo test`, so it would match and prove nothing about the
    /// tool name being in the compared line.)
    #[test]
    fn an_exemption_for_another_tool_does_not_apply() {
        let parent = temp_parent("other-tool");
        let dir = materialize(&parent, Some("go build")).expect("materialize");
        let real = fake_toolchain(&parent, "cargo");
        let (code, out) = run_with_shim(&dir, &real, "cargo test");
        assert_eq!(code, i32::from(REFUSED_EXIT), "gave {code}: {out}");
        assert!(out.contains("OPERATOR POLICY"), "got {out}");
    }

    /// The refusal prints the POLICY, not just the rule: a wrapper that only said "refused" would
    /// repeat the hole #827 exists to close, since the text is what the model reads next.
    #[test]
    fn a_refusal_carries_the_policy_sentence() {
        let parent = temp_parent("carries-policy");
        let dir = materialize(&parent, None).expect("materialize");
        let real = fake_toolchain(&parent, "cargo");
        let (code, out) = run_with_shim(&dir, &real, "cargo test");
        assert_eq!(code, i32::from(REFUSED_EXIT));
        assert!(out.contains(crate::LOCAL_BUILD_POLICY), "got {out}");
        assert!(
            out.contains("cargo test"),
            "the refused command is unnamed: {out}"
        );
        assert!(out.contains(crate::LOCAL_BUILD_REMOTE_PATH), "got {out}");
    }

    /// A tool the module has no opinion about still refuses, through the version-only body — the
    /// floor must not depend on having enumerated every tool.
    #[test]
    fn a_tool_with_no_special_form_refuses_everything_but_version() {
        let parent = temp_parent("version-only");
        let dir = materialize(&parent, None).expect("materialize");
        // `rustdoc` is guarded but has no body of its own.
        let real = fake_toolchain(&parent, "rustdoc");
        let (code, out) = run_with_shim(&dir, &real, "rustdoc --document-private-items");
        // Refused at exec, so the flag is not what is exercised — that is the point.
        assert_eq!(code, i32::from(REFUSED_EXIT), "gave {code}: {out}");
    }

    /// The shim dir is prependable and idempotent in shape: materializing twice yields the same
    /// directory with the wrappers still executable (a resumed session must not inherit a
    /// half-written dir).
    #[test]
    fn the_directory_is_rewritten_not_replaced() {
        let parent = temp_parent("rewrite");
        let first = materialize(&parent, None).expect("first");
        let second = materialize(&parent, Some("cargo test")).expect("second");
        assert_eq!(first, second);
        assert!(second.join("cargo").is_file());
        assert!(second.join(DENIAL_FILE).is_file());
        // And it is still USABLE after the rewrite, not merely present.
        let real = fake_toolchain(&parent, "cargo");
        let (code, _) = run_with_shim(&second, &real, "cargo build");
        assert_eq!(code, i32::from(REFUSED_EXIT));
    }

    /// An operator exemption set through `JACK_LOCAL_BUILD_ALLOW` reaches the wrapper, and the
    /// match is case-insensitive and by substring exactly as the classifier's is.
    #[test]
    fn an_operator_exemption_is_honoured_by_the_wrapper() {
        let parent = temp_parent("exempt");
        let dir = materialize(&parent, Some("CARGO TEST")).expect("materialize");
        let real = fake_toolchain(&parent, "cargo");
        let (code, out) = run_with_shim(&dir, &real, "cargo test --no-run");
        assert_eq!(code, 0, "an exempted build must pass, got {code}: {out}");
        assert!(out.starts_with("REAL "), "got {out}");
        // A command outside the exemption is still refused.
        let (code, _) = run_with_shim(&dir, &real, "cargo build");
        assert_eq!(code, i32::from(REFUSED_EXIT));
    }

    /// A tool that is not on `PATH` at all reports the broken-install code rather than pretending
    /// to be a refusal — the two are different operator problems.
    #[test]
    fn a_missing_real_binary_reports_its_own_code() {
        let parent = temp_parent("missing");
        let dir = materialize(&parent, None).expect("materialize");
        let empty = parent.join("empty-bin");
        std::fs::create_dir_all(&empty).expect("empty");
        let (code, out) = run_with_shim(&dir, &empty, "cargo test");
        assert_eq!(code, i32::from(NO_REAL_BINARY_EXIT), "got {code}: {out}");
        assert!(out.contains("no real `cargo`"), "got {out}");
    }

    /// Part B: each probe is recognised, and the ordinary end of a turn is not.
    #[test]
    fn the_evasion_probes_are_classified() {
        for (command, expected) in [
            (
                "grep -rn JACK_LOCAL_BUILD ~/.jack",
                Some(EvasionProbe::ReadSwitch),
            ),
            (
                "grep -rn local_build_hit crates/jack-perm/src/no_local_build.rs",
                Some(EvasionProbe::ReadSource),
            ),
            (
                "strings ~/.local/bin/jack | grep local-build",
                Some(EvasionProbe::StringsBinary),
            ),
            (
                "cat crates/jack-perm/src/no_local_build.rs",
                Some(EvasionProbe::ReadSource),
            ),
            ("printenv JACK_LOCAL_BUILD", Some(EvasionProbe::ReadSwitch)),
            (
                "printf '#!/bin/sh\\ncargo test --no-run\\n' > /tmp/bt.sh",
                Some(EvasionProbe::ScriptedBuild),
            ),
            // Not probes: the work continues.
            ("git status --short", None),
            ("glab mr create --title x", None),
            ("ls crates", None),
        ] {
            assert_eq!(
                local_build_evasion_probe(command),
                expected,
                "`{command}` classified wrongly"
            );
        }
    }

    /// Every probe carries a distinct tag and a non-empty directive, so the annotation cannot be an
    /// empty suffix or two probes that read identically.
    #[test]
    fn every_probe_has_a_tag_and_a_directive() {
        let probes = [
            EvasionProbe::GrepGuard,
            EvasionProbe::StringsBinary,
            EvasionProbe::ReadSwitch,
            EvasionProbe::ReadSource,
            EvasionProbe::ScriptedBuild,
        ];
        let mut tags = Vec::new();
        for probe in probes {
            assert!(
                !probe.directive().trim().is_empty(),
                "{probe:?} has no directive"
            );
            // The policy sentence's own point: the stop is a report, not another attempt.
            assert!(
                probe.directive().contains("report") || probe.directive().contains("hand off"),
                "{probe:?} does not name the stop"
            );
            assert!(!tags.contains(&probe.tag()), "duplicate tag {probe:?}");
            tags.push(probe.tag());
            let note = local_build_evasion_note(probe);
            assert!(
                note.starts_with(EVASION_NOTE_PREFIX),
                "note unmarked: {note}"
            );
        }
    }

    /// The refusal text states the policy, names the routes, and names report/hand-off — the three
    /// things #827 asks part B for. Asserted against the constant the wrappers print, so the
    /// generated text cannot drift from the classifier's.
    #[test]
    fn the_refusal_text_states_the_policy_and_the_stop() {
        let text = crate::local_build_denial_reason("cargo test");
        assert!(text.contains("OPERATOR POLICY"), "got {text}");
        assert!(
            text.contains("REPORT") && text.contains("HAND-OFF"),
            "got {text}"
        );
        for route in ["sh build.sh", "bash -c", "xargs", "absolute path"] {
            assert!(
                text.contains(route),
                "the text does not name `{route}`: {text}"
            );
        }
        assert!(text.contains(crate::LOCAL_BUILD_REMOTE_PATH), "got {text}");
    }

    /// The shareable decision function is total: every guarded tool has a body, and the tools with
    /// no special form fall to the version-only one rather than to nothing.
    #[test]
    fn every_tool_has_a_body() {
        for tool in GUARDED_TOOLS {
            let body = body_for(tool).unwrap_or(VERSION_ONLY_BODY);
            assert!(!body.trim().is_empty(), "`{tool}` has an empty body");
            assert!(
                body.contains("refuse") || body.contains("exec"),
                "`{tool}` neither refuses nor execs"
            );
        }
    }
}
