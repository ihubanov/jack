//! `jack plugin validate <dir>` (#301): the pre-flight a plugin root is checked against before
//! anyone is told it is finished.
//!
//! **Reads only, except for one thing**: a hook script is RUN with a sample event on stdin, so a
//! hook that hangs, crashes, or answers outside its own time limit is caught before a session meets
//! it. The limit is the entry's own `timeout` when it declares one — the same value the runtime
//! holds it to — and [`HOOK_BUDGET`] only when it declares none. Because that execution is arbitrary
//! plugin shell code with the operator's own environment and no sandbox, `--no-run` skips it and
//! keeps every static check, for a root the operator has not read.
//!
//! Because that execution is arbitrary plugin shell code with the operator's own environment and no
//! sandbox, `jack plugin validate --no-run <dir>` skips it and keeps every static check — the form
//! for a root the operator has not read.
//!
//! Every finding is one line, `check: detail`, and the run exits non-zero when any finding stands —
//! so "validate is green" is a claim a shell can test rather than a mood in a transcript.
//!
//! Six checks, chosen because each one has already cost a real plugin:
//!
//! * `manifest` — the manifest directory's `plugin.json` exists, is JSON, and names the plugin;
//! * `hooks` — the hooks file LOADS through the reader the session loads it with, so a file the
//!   runtime would drop whole is a finding instead of a clean report of hooks that never fire; every
//!   plugin-root FILE a hook command references exists (only a reference to the root directory itself
//!   may be a directory); and the command runs through the shell (as the runtime runs it) and answers
//!   a sample payload of its own event inside its own `timeout` (or [`HOOK_BUDGET`] when it declares
//!   none) with `0` (carry on) or `2` (deny). The program name of a command is NOT treated as a
//!   plugin file: `cat "${JACK_PLUGIN_ROOT}/x.md"` names a program, not a path in the root;
//! * `secrets` — no credential is pasted into the payload's own files;
//! * `mcp` — every server's command resolves, and a plugin that declares servers also declares its
//!   `scope`, because the default is user-wide and a project-only server fires in every tree;
//! * `frontmatter` — every `SKILL.md` and `*.md` under `agents/` opens with `name`/`description`;
//! * `components` — the root carries at least one thing a session loads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::plugin_ident::{MANIFEST_DIR, MCP_FILE, PLUGIN_FILE};

/// How long a hook gets when its entry declares no `timeout` of its own. A limit exists at all so a
/// script that hangs is caught rather than stalling the run; it is deliberately far below the
/// runtime's 600 s default, because validating one root is a wait a human sits through and a
/// session's 10 minutes is not. **An entry that does declare a `timeout` gets that instead**, which
/// is the value the runtime will actually hold it to — so the 10 s is validate's own clip, not a
/// claim about the product's ceiling.
pub const HOOK_BUDGET: Duration = Duration::from_secs(10);

/// Credential shapes worth refusing outright. Deliberately short and prefix-based: a false positive
/// costs one line of review, and a false negative ships a key.
const SECRET_MARKERS: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "AKIA",
    "ghp_",
    "gho_",
    "xoxb-",
    "-----BEGIN ",
];

/// What one root produced. Findings are rendered in check order, so the same defect reads at the
/// same place on every run.
#[derive(Debug, Default)]
pub struct Validation {
    /// `check: detail`, one per defect.
    pub findings: Vec<String>,
}

impl Validation {
    /// Whether the root passed every check.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.findings.is_empty()
    }

    /// One line per finding.
    #[must_use]
    pub fn render(&self) -> String {
        self.findings.join("\n")
    }
}

/// Check the plugin root at `root`.
///
/// **The root is canonicalised once, here, and every check below derives from that one value.** The
/// root arrives from argv, so `jack plugin validate ./demo` handed a relative path to the whole
/// module: the exported root was relative *and* the run's `current_dir` was the root itself, so the
/// #502 golden hook became `cat "./demo/hooks/notes.md"` executed from inside `demo/` and exited 1 —
/// while the static probe, resolving against Jack's own cwd, had just passed. The two halves of the
/// check contradicted each other and a correct plugin was refused; only an absolute invocation
/// worked. Canonicalising also folds `..` and a symlinked spelling, so what is exported, what is
/// probed and what is used as the cwd are all the same place. A root that does not resolve (not yet
/// created, say) keeps its lexical spelling so the `manifest` check can still name it.
/// Whether the sample run happens at all.
///
/// Validate executes plugin shell code, so an operator handed a root they have not read may want the
/// static half alone: `jack plugin validate --no-run <dir>` keeps the manifest, load, file, mode,
/// secret, mcp and frontmatter checks and skips only the execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    /// Fire every hook with a sample event (the default).
    Run,
    /// Static checks only; no hook is executed.
    Skip,
}

/// Check the plugin root at `root`, firing each hook with a sample event.
#[must_use]
#[cfg(test)]
pub fn validate(root: &Path) -> Validation {
    validate_with(root, Sample::Run)
}

/// Check the plugin root at `root`; [`Sample::Skip`] leaves every hook unexecuted.
#[must_use]
pub fn validate_with(root: &Path, sample: Sample) -> Validation {
    let canonical = std::fs::canonicalize(root);
    let root = canonical.as_deref().unwrap_or(root);
    let mut out = Validation::default();
    let manifest = check_manifest(root, &mut out);
    check_hooks(root, sample, &mut out);
    check_secrets(root, &mut out);
    check_mcp(root, manifest.as_ref(), &mut out);
    check_frontmatter(root, &mut out);
    check_components(root, &mut out);
    out
}

/// The manifest must exist and parse. Returns the document when it does, so the scope check reads
/// one parse rather than a second one.
fn check_manifest(root: &Path, out: &mut Validation) -> Option<serde_json::Value> {
    let path = root.join(MANIFEST_DIR).join(PLUGIN_FILE);
    match crate::plugin_interop::read_manifest(root) {
        Ok(manifest) if !manifest.name.trim().is_empty() => {}
        Ok(_) => out
            .findings
            .push(format!("manifest: {} names nothing", path.display())),
        Err(err) => {
            out.findings.push(format!("manifest: {err}"));
            return None;
        }
    }
    // The parse above is the product's own reader (the one `install` uses), so a root that fails
    // here fails the same way at install time. The raw document is read again only for `scope`,
    // which the reader does not model.
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|body| serde_json::from_str(&body).ok())
}

/// The hooks file LOADS, every hook command's plugin-root references exist, and the command answers
/// a sample event in budget.
///
/// The load comes first because everything below it would otherwise measure a file the session
/// never holds: a `hooks.json` the runtime cannot deserialize is dropped whole at the merge, so its
/// hooks never fire and a report that checked their references would be reassuring and empty.
///
/// **The program name is not a plugin file.** A real hook is `cat "${JACK_PLUGIN_ROOT}/x.md"`,
/// `sh $JACK_PLUGIN_ROOT/hooks/run.sh`, or a bare script; treating the first token of such a
/// command as a root-relative path flagged every interpreter (`cat`, `sh`, `node`) as "not a file
/// in the plugin". Instead the command is expanded through the SAME reader the runtime uses
/// ([`jack_core::hooks::expand_plugin_root_with_paths`]), and only the files those `${…}`/`$…`
/// references actually name are checked. A reference to the root directory itself (`cd $ROOT`) is
/// allowed — a present directory is not a missing file; every other probe must be a FILE, because a
/// directory is not an execution and a text file answers 2, which reads as a deliberate deny.
///
/// The command word is the first token that is not a shell assignment (`FOO=1`), because a decorated
/// command is otherwise read as having no command word and the exec arm switches itself off — which
/// is exactly the case a `|| true` tail can then mask.
///
/// The file and mode checks run under both samples; `sample` gates only [`run_hook`], so `--no-run`
/// does not soften what can be judged without executing anything.
fn check_hooks(root: &Path, sample: Sample, out: &mut Validation) {
    let commands = match hook_commands(root) {
        Ok(commands) => commands,
        Err(finding) => {
            // The file is dropped whole at runtime, so there is nothing else to measure here: the
            // references below would be checked against a config no session ever holds.
            out.findings.push(finding);
            return;
        }
    };
    let root_text = root.to_string_lossy();
    for (event, command, timeout) in commands {
        if command.split_whitespace().next().is_none() {
            out.findings.push(format!(
                "hooks: `{event}` carries an entry with no `command`, so it never runs - an entry \
                 runs what its `command` says, and a `cmd` alias is not read"
            ));
            continue;
        }
        let (expanded, mut probes) =
            jack_core::hooks::expand_plugin_root_with_paths(&command, &root_text);
        // The **command word** is what the shell invokes directly. It is the first token that is not
        // a leading `NAME=value` assignment — the shell sets those and skips on — and it is the only
        // place the exec bit matters. When that word is itself a reference (`$ROOT/hooks/run.sh`)
        // the shell exec's the file and a non-`+x` script fails with 126 at run time; when the word
        // is an interpreter (`sh $ROOT/run.sh`, `cat "…"`) the script is read, not exec'd, and its
        // mode is irrelevant.
        //
        // The probe is the word's OWN, expanded from that word alone — not `probes.first()`. The
        // first probe of the whole command belongs to the first root reference anywhere, which is
        // the ARGUMENT when the command word carries some other `$` (`$HOME/guard.sh "${ROOT}/x"`).
        let word_probe =
            command_word_of(&command).and_then(|word| command_word_probe(root, word, &root_text));
        if let Some(probe) = word_probe.as_ref().filter(|probe| !probes.contains(probe)) {
            // Deduped: for a root-reference word the whole-command expansion already collected it,
            // and a probe pushed twice would report one absence twice.
            probes.push(probe.to_path_buf());
        }

        let mut missing = false;
        // A `cd`/`pushd` operand is a working directory, not an execution, so a present DIRECTORY is
        // what it needs; every other probe is still held to being a file (#885 review M-E).
        // The pairs are CONSUMED in probe order, one per probe, so the exemption lands on the
        // occurrence that IS the operand and not on a later word that merely spells the same path:
        // `cd "$ROOT/hooks" && cat "$ROOT/hooks" || true` enters the directory and then OPENS it, and
        // the `cat` must still be held to a file — matching on the path alone exempted both (#885
        // review N1). Each pair is removed once spent, so a repeat is judged as an `Opened` probe.
        let mut dir_operands = directory_operands(&command, root, &root_text);
        for path in &probes {
            // A probe that IS the root directory is allowed — `cd $ROOT` names a directory and a
            // present one is not a missing file. Every other probe must be a FILE: `/bin/sh` on a
            // directory is not an execution, and on a text file it exits 2, which the run below
            // reads as a deliberate deny — so a hook that cannot execute its own script would
            // validate clean and then read as an intentional block for ever.
            let is_root = path.as_path() == root;
            // The operand pair is SPENT by the probe that consumes it, so the `cd` exemption covers
            // one occurrence only; every other probe — including a later one spelling the same path
            // — resolves to `Opened` and keeps the file rule.
            let role = dir_operands
                .iter()
                .position(|(operand, _)| operand == path)
                .map_or(OperandRole::Opened, |at| dir_operands.remove(at).1);
            let is_dir_operand = role == OperandRole::Entered;
            let present = if is_root || is_dir_operand {
                path.exists()
            } else {
                path.is_file()
            };
            if !present {
                let shown = path.strip_prefix(root).unwrap_or(path.as_path());
                // A missing subdirectory is still a finding, worded as the directory it was meant to
                // be, so the fix reads "create it" rather than "make it a file".
                out.findings.push(if is_dir_operand {
                    format!(
                        "hooks: `{event}` enters `{}`, which is not a directory in the plugin",
                        shown.display()
                    )
                } else {
                    format!(
                        "hooks: `{event}` references `{}`, which is not a file in the plugin",
                        shown.display()
                    )
                });
                missing = true;
            }
        }
        if missing {
            continue;
        }
        #[cfg(unix)]
        if let Some(path) = &word_probe {
            use std::os::unix::fs::PermissionsExt;
            let executable =
                std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0);
            if !executable {
                let shown = path.strip_prefix(root).unwrap_or(path.as_path());
                out.findings.push(format!(
                    "hooks: `{event}` runs `{}` directly, which is not executable (chmod +x it, or \
                     the session cannot run it)",
                    shown.display()
                ));
                continue;
            }
        }
        if sample == Sample::Run {
            run_hook(root, &event, &expanded, hook_budget(timeout), out);
        }
    }
}

/// How long the run may wait for one entry: the entry's own `timeout` when it declares one, else
/// [`HOOK_BUDGET`].
///
/// The declared value is the one the runtime will hold the hook to, so honouring it is what makes
/// the sample run measure the same hook the session will. Reading the constant alone was false by
/// 60×: a `sleep 30` entry with `"timeout": 600` was refused here in 10 s and never timed out in a
/// session. A declared `0` is kept as-is rather than folded into the floor, because it is what the
/// runtime does (`Duration::from_secs(0)` expires on the first poll).
fn hook_budget(timeout: Option<u64>) -> Duration {
    timeout.map_or(HOOK_BUDGET, Duration::from_secs)
}

/// The command word of `command` — the token the shell actually invokes.
///
/// That is the first word which is **not** a leading shell assignment (`FOO=1`, which the shell
/// sets and skips on its way to the real command). Reading the literal first token instead made any
/// decorated command look like it had no command word at all, which switched the exec check off for
/// exactly the forms (`FOO=1 $ROOT/x`) where a `|| true` tail can then mask the 126.
///
/// A pass-through program (`env`, `time`, `nohup`) does not end the search either: it runs the word
/// after its own options, so `nohup $ROOT/x` is judged on `$ROOT/x` like the bare form.
fn command_word_of(command: &str) -> Option<&str> {
    let words = split_words(command);
    // Index of the first word the shell would actually run, past the leading assignments.
    let first = words.iter().position(|word| !is_assignment(word))?;
    let word = words[first];
    if !is_passthrough(word) {
        return Some(word);
    }
    // The wrapper runs the next real word, so skip its own flags (`time -p`, `env -i`) and any
    // assignment `env` carries, and judge THAT word. A wrapper with nothing after it has none.
    words[first + 1..]
        .iter()
        .find(|word| !is_flag(word) && !is_assignment(word))
        .copied()
}

/// Split `command` into its words, dropping the unquoted separators.
///
/// Quoting is tracked so a space inside `"…"` or `'…'` does not split a word, and a backslash
/// escapes the scalar after it everywhere but inside single quotes. The scan stops at the first
/// unquoted operator ([`is_operator`]), so only the FIRST simple command is described — a `;` or a
/// `||` starts one whose `$` references are already covered by the whole-command expansion.
fn split_words(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'\\' && quote != Some(b'\'') {
            start.get_or_insert(i);
            // Skip the escaped SCALAR, not the next bytes: a two-byte skip lands inside a
            // multi-byte character, and a word sliced from a continuation byte would not be UTF-8.
            i += 1;
            let scalar = command.get(i..).and_then(|rest| rest.chars().next());
            i += scalar.map_or(0, char::len_utf8);
            continue;
        }
        if quote.is_some_and(|q| q == byte) {
            quote = None;
        } else if quote.is_none() && (byte == b'\'' || byte == b'"') {
            quote = Some(byte);
            start.get_or_insert(i);
        } else if quote.is_none() && byte.is_ascii_whitespace() {
            if let Some(from) = start.take() {
                words.push(&command[from..i]);
            }
        } else if quote.is_none() && is_operator(byte) {
            if let Some(from) = start.take() {
                words.push(&command[from..i]);
            }
            break;
        } else {
            start.get_or_insert(i);
        }
        i += 1;
    }
    if let Some(from) = start {
        words.push(&command[from..]);
    }
    words
}

/// Whether `byte` ends an unquoted word and also ends the simple command.
fn is_operator(byte: u8) -> bool {
    matches!(byte, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'`')
}

/// A leading `NAME=value` assignment, which the shell consumes instead of running it.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// An option word (`-p`, `--login`), which a pass-through program consumes itself.
fn is_flag(word: &str) -> bool {
    word.trim_matches(['\'', '"']).starts_with('-')
}

/// What the line does with one plugin-root path, which decides the presence test it gets (#885 N1).
#[derive(Clone, Copy, PartialEq, Eq)]
enum OperandRole {
    /// A working directory the line ENTERS (`cd`/`pushd` operand): a present DIRECTORY satisfies it.
    Entered,
    /// A path the line OPENS (command word, argument, redirect target): it must be a FILE.
    Opened,
}

/// The `cd`/`pushd` targets in `command`, expanded — probes that may legitimately name a DIRECTORY.
///
/// A hook entering a subdirectory it ships (`cd "$JACK_PLUGIN_ROOT/hooks"`) is ordinary and the
/// directory is present, yet the file rule flagged it: nothing exec's a directory, so "must be a
/// file" was applied to every reference alike (#885 review M-E). The distinction is the operand's
/// ROLE — a command or file ARGUMENT must be a file, a working-directory target need not be.
///
/// Only the two movers are read, because only they take a directory on purpose. The target is the
/// next non-flag word, resolved exactly as a probe is so the caller can match it against the probe
/// list. A missing subdirectory is still a finding — it is just reported as a missing directory
/// rather than a missing file.
///
/// Each entry is a `(path, role)` PAIR, and the caller consumes the pairs in probe order. A role
/// alone would not do: `cd "$ROOT/hooks" &amp;&amp; cat "$ROOT/hooks" || true` yields the SAME path twice,
/// once as the directory being entered and once as the argument `cat` opens, so matching on the
/// path exempted both and held the `cat` to `exists()` — a hook whose `cat` target was really a
/// directory validated clean. Only the occurrence that IS the operand is exempt (#885 review N1).
fn directory_operands(
    command: &str,
    root: &Path,
    root_text: &str,
) -> Vec<(std::path::PathBuf, OperandRole)> {
    let words = split_words(command);
    let mut out = Vec::new();
    for (at, word) in words.iter().enumerate() {
        let bare = word.trim_matches(['\'', '"']);
        let bare = bare.rsplit('/').next().unwrap_or(bare);
        if !matches!(bare, "cd" | "pushd") {
            continue;
        }
        let Some(target) = words[at + 1..].iter().find(|word| !is_flag(word)) else {
            continue;
        };
        if target.contains('$') {
            let (_, probes) = jack_core::hooks::expand_plugin_root_with_paths(target, root_text);
            out.extend(
                probes
                    .into_iter()
                    .map(|probe| (probe, OperandRole::Entered)),
            );
            continue;
        }
        let target: String = target
            .chars()
            .filter(|c| !matches!(c, '\'' | '"'))
            .collect();
        let path = Path::new(&target);
        if target.is_empty() {
            continue;
        }
        if path.is_absolute() {
            // The same `/` guard as the probe rule: `/a/bc` is not under root `/a/b`.
            let inside = target
                .strip_prefix(root_text)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
            if inside {
                out.push((path.to_path_buf(), OperandRole::Entered));
            }
        } else if target.contains('/') {
            out.push((root.join(&target), OperandRole::Entered));
        }
    }
    out
}

/// A program that runs the word after its own options instead of being the thing that runs.
///
/// Only the ones a hook realistically uses, and matched on the bare name so `/usr/bin/env` counts.
fn is_passthrough(word: &str) -> bool {
    let name = word.trim_matches(['\'', '"']);
    let name = name.rsplit('/').next().unwrap_or(name);
    matches!(
        name,
        "env" | "time" | "nohup" | "nice" | "ionice" | "stdbuf" | "setsid" | "command" | "exec"
    )
}

/// The plugin-root file the command word itself names, if it names one.
///
/// `None` for a word that is a program (`cat`, `sh`, `/bin/sh`): PATH resolves it and the exec bit
/// on a file elsewhere is not this check's business. A word carrying an expansion is expanded
/// **alone**, so the probe is this word's own rather than whichever reference happens to come first
/// in the whole command (`$HOME/guard.sh "${ROOT}/data.json"` used to check `data.json`, an
/// argument).
fn command_word_probe(root: &Path, word: &str, root_text: &str) -> Option<PathBuf> {
    if word.contains('$') {
        let (_, probes) = jack_core::hooks::expand_plugin_root_with_paths(word, root_text);
        return probes.into_iter().next();
    }
    let word: String = word.chars().filter(|c| !matches!(c, '\'' | '"')).collect();
    if word.is_empty() {
        return None;
    }
    let path = Path::new(&word);
    if path.is_absolute() {
        // A program outside the root is PATH's business; a file the plugin ships under its own
        // root is ours, and both its absence and its mode matter. The `/` keeps a sibling whose
        // name merely starts with the root's (`/a/bc` against root `/a/b`) out of it.
        let inside = word
            .strip_prefix(root_text)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        return inside.then(|| path.to_path_buf());
    }
    // A `dir/name` or `./name` word is unambiguously a file, relative to the root the run uses as
    // its cwd. A BARE word (`run.sh`, `cat`, `exit`) is left to `run_hook`: the shell does not
    // PATH-search `.`, so a bare script is a 127 whatever its mode and the word does not need the
    // exec arm to say so.
    word.contains('/').then(|| root.join(&word))
}

/// Fire one hook command with a sample payload of its own event and judge the answer.
///
/// Mirrors the runtime: a `command` hook is a **shell string**, run through `/bin/sh -c` with the
/// root exported under every [`PLUGIN_ROOT_ENVS`] name (so a script that reads the variable itself
/// sees it, whichever spelling it used) and the payload on stdin. Running the whole command — not a
/// single resolved path — is what lets a `cat "${JACK_PLUGIN_ROOT}/x.md"` hook be judged correctly
/// instead of being mistaken for a plugin-relative executable.
///
/// The child is put in **its own session** (`setsid`, as the runtime does at #363) so a kill can
/// reach a grandchild the shell left behind — killing `sh` alone orphans it and it keeps the run's
/// pipes open. stdout is a PIPE and drained by a reader thread, so a hook that prints more than a
/// pipe buffer is not stalled by its own output; the reader also carries the control object the
/// runtime's [`jack_hooks::interpret_control`] would parse.
///
/// `budget` is the entry's own time limit (see [`hook_budget`]) and is named in the finding whether
/// it came from the entry or from the floor, so a refusal never looks like a product limit the hook
/// actually cleared.
fn run_hook(root: &Path, event: &str, command: &str, budget: Duration, out: &mut Validation) {
    let payload = serde_json::to_vec(&sample_payload(event)).unwrap_or_else(|_| b"{}".to_vec());
    let mut spawn = Command::new("/bin/sh");
    spawn
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe, which
        // is what the between-fork-and-exec contract requires.
        unsafe {
            spawn.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // EXPORTED under each name the runtime expands, so the sample run sees what a real fire sees.
    for name in jack_core::hooks::PLUGIN_ROOT_ENVS {
        spawn.env(name, root);
    }
    let spawn = spawn.spawn();
    let mut child = match spawn {
        Ok(child) => child,
        Err(err) => {
            out.findings
                .push(format!("hooks: `{event}` could not start: {err}"));
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(&payload);
    }
    // Drained on its own thread so a hook that outruns the pipe buffer cannot block on write, and
    // so the read reaches EOF (or the group's death) rather than the child's exit alone.
    let stdout = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let deadline = Instant::now() + budget;
    let killed = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() > deadline => {
                kill_group(&mut child);
                let _ = child.wait();
                out.findings.push(format!(
                    "hooks: `{event}` did not answer inside {}s",
                    budget.as_secs()
                ));
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(err) => {
                kill_group(&mut child);
                out.findings
                    .push(format!("hooks: `{event}` could not be waited on: {err}"));
                return;
            }
        }
    };
    let mut printed = Vec::new();
    if let Some(reader) = stdout {
        printed = reader.join().unwrap_or_default();
    }
    let printed = String::from_utf8_lossy(&printed);
    // 0 is "carry on" and 2 is the deny convention; anything else is a crash a session would meet.
    //
    // 126 and 127 are the shell saying WHY rather than merely failing: `127` is the command word
    // absent from `PATH`, `126` is a word that exists but cannot be executed (no `+x`, or a shebang
    // naming an absent interpreter). Every hook is a `/bin/sh -c` child, so the wrapper — not the
    // plugin — produces both. Naming the word is the whole value of the message: the bare code sends
    // the reader hunting a fault inside the plugin when the fault is on `PATH` or in a mode bit.
    //
    // `0` also covers a hook that answered a `{"decision":"block"}` object instead of exit 2: the
    // runtime parses stdout through `interpret_control` and blocks on it, so a hook that denies that
    // way is behaving, not crashing, and is not a finding. Where the hook DID print such an object
    // the failure message says so, so a reader can tell the two ways of answering apart.
    let answered = jack_hooks::interpret_control(&printed);
    match killed {
        Some(0) | Some(2) => {}
        Some(127) => out.findings.push(format!(
            "hooks: `{event}` could not run `{}`: not found on `PATH` (exit 127)",
            command_word_of(command).unwrap_or("the command word")
        )),
        Some(126) => out.findings.push(format!(
            "hooks: `{event}` could not run `{}`: not executable (exit 126 - a missing `+x`, or a \
             shebang naming an interpreter that is not there)",
            command_word_of(command).unwrap_or("the command word")
        )),
        other => out.findings.push(format!(
            "hooks: `{event}` exited {} on a sample event (0 or 2 expected){}",
            other.map_or_else(|| "by signal".to_string(), |c| c.to_string()),
            match answered {
                // The control object parsed, but the exit code says the shell did not finish
                // cleanly — the pair is worth naming, because the decision alone reads as a deny.
                Some(_) => format!(
                    " — it did print a control object, so the code and the decision disagree: {}",
                    short_stdout(&printed)
                ),
                None if !printed.trim().is_empty() => {
                    format!(" — its output was: {}", short_stdout(&printed))
                }
                None => String::new(),
            }
        )),
    }
}

/// The first line of a hook's output, bounded, for a one-line finding.
fn short_stdout(printed: &str) -> String {
    let line = printed.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(200) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None if line.is_empty() => "(empty)".to_string(),
        None => line.to_string(),
    }
}

/// Kill the whole process group the hook child leads, then the child itself.
///
/// The child is a session leader (see the `setsid` above), so its pid is the group id; signalling
/// the group reaches anything the shell spawned and left running, which is what a bare `child.kill()`
/// leaves behind. A no-op on a platform without process groups.
fn kill_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        if pid > 0 {
            // SAFETY: a plain `kill(2)` on a group we own; a stale pgid is a harmless `ESRCH`.
            unsafe {
                libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// A stand-in payload for one event, compact but field-complete enough that a strict script parses
/// it. `hook_event_name` is the real one so a script switching on it takes its own branch.
fn sample_payload(event: &str) -> serde_json::Value {
    let mut doc = serde_json::json!({
        "session_id": "validate",
        "hook_event_name": event,
        "cwd": ".",
    });
    if let serde_json::Value::Object(map) = &mut doc {
        match event {
            "PreToolUse" | "PostToolUse" => {
                map.insert("tool_name".into(), "Bash".into());
                map.insert(
                    "tool_input".into(),
                    serde_json::json!({ "command": "echo validate" }),
                );
                map.insert("tool_use_id".into(), "validate".into());
            }
            "UserPromptSubmit" => {
                map.insert("prompt".into(), "validate".into());
            }
            "Notification" => {
                map.insert("message".into(), "validate".into());
                map.insert("title".into(), "validate".into());
            }
            _ => {}
        }
    }
    doc
}

/// The plugin's hook entries as `(event, command, timeout)` triples, read through the reader the
/// SESSION reads them with — [`jack_core::hooks::plugin_hooks_object`], then `HooksConfig` — keeping
/// only the entries that actually run a command.
///
/// The `timeout` is the entry's own declared limit, and it is carried rather than folded in here so
/// [`run_hook`] can hold the sample run to the same value the runtime will (see [`hook_budget`]).
///
/// This used to walk the raw JSON itself and accept far more than the runtime does (`command` **or**
/// `cmd`, an untyped entry, a bare string under the event), so it reported green on files the
/// session drops **whole**: `from_value` fails, the whole layer is discarded at the merge, and not
/// one hook of that plugin fires. A green check over a dead file is worse than a red one, so this
/// measures what fires. A file the runtime will not load comes back as the `Err` reason rather than
/// an empty list, because an empty list reads exactly like "no hooks here".
fn hook_commands(root: &Path) -> Result<Vec<(String, String, Option<u64>)>, String> {
    let Some(hooks) = jack_core::hooks::plugin_hooks_object(root) else {
        // The reader is `None` both for a root with no file and for one it cannot parse, and only
        // the second is a defect — so the file is read once more, purely to say which case this is.
        // A top-level `hooks` key always yields `Some` from the reader (whatever its type), so what
        // is left here is: unreadable, not JSON, or JSON with no `hooks` at all.
        let path = root.join("hooks").join("hooks.json");
        let Ok(body) = std::fs::read_to_string(&path) else {
            return Ok(Vec::new());
        };
        let detail = match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(_) => "it carries no `hooks` object",
            Err(_) => "it is not valid JSON",
        };
        return Err(format!(
            "hooks: {} does not load ({detail}), so not one of its hooks fires",
            path.display()
        ));
    };
    let config = serde_json::from_value::<jack_hooks::HooksConfig>(hooks).map_err(|err| {
        format!(
            "hooks: hooks/hooks.json does not load ({err}), so not one of its hooks fires — an entry \
             needs a `\"type\": \"command\"` and a `command`; a bare string under an event and a `cmd` \
             alias are not read"
        )
    })?;
    let mut out = Vec::new();
    for (event, matchers) in config.0 {
        for matcher in matchers {
            for hook in matcher.hooks {
                if hook.kind != "command" {
                    // A kind that does not run a command is not this check's business; a kind
                    // nothing implements is the runtime's `inert_hooks` report, not this one's.
                    continue;
                }
                // An entry with no `command` cannot run at all; the empty string keeps it visible
                // here so it falls through to the existing "carries an empty command" arm.
                out.push((
                    event.clone(),
                    hook.command.unwrap_or_default(),
                    hook.timeout,
                ));
            }
        }
    }
    Ok(out)
}

/// No credential pasted into the plugin's own files.
fn check_secrets(root: &Path, out: &mut Validation) {
    for rel in tracked_files(root) {
        let path = root.join(&rel);
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (index, line) in body.lines().enumerate() {
            // A line that hands the value to an environment lookup is a reference, not a copy; the
            // marker on such a line names the variable and is what the plugin is SUPPOSED to do.
            if line.contains("${") || line.contains("$JACK_") || line.contains("env.") {
                continue;
            }
            for marker in SECRET_MARKERS {
                if line.contains(marker) {
                    out.findings.push(format!(
                        "secrets: {}:{} looks like a credential ({marker}) — reference it from the \
                         environment instead",
                        rel.display(),
                        index + 1
                    ));
                    break;
                }
            }
        }
    }
}

/// Every MCP server's command resolves, and a server-bearing plugin declares its scope.
fn check_mcp(root: &Path, manifest: Option<&serde_json::Value>, out: &mut Validation) {
    // Read through the merged leaf so a plugin that declares its servers in
    // the manifest `plugin.json` under `mcpServers` (the portable format) is validated exactly like one
    // that uses `.mcp.json` — same scope check, same command resolution, no drift.
    let Some(declared) = crate::plugin_cmd::read_mcp_servers(root) else {
        return;
    };
    // A refused `mcpServers` path means the manifest contributed nothing. It only reached stderr
    // before, so `read_mcp_servers` returned `None` and this function returned early, reporting
    // VALID on exactly the case the confinement check exists for.
    //
    // The "registers no server" tail is only true when NOTHING else contributes: the merge with
    // `.mcp.json` is unconditional, so a root whose `.mcp.json` still declares servers registers
    // them fine and a blanket tail would overstate the refusal.
    let registers_nothing = declared.servers.is_empty() && declared.skipped.is_empty();
    for why in &declared.refused {
        out.findings.push(if registers_nothing {
            format!("mcp: {why} — the plugin registers no server")
        } else {
            format!("mcp: {why}")
        });
    }
    // A server dropped for a `${user_config.*}` placeholder is VALID but will not register, so the
    // report must say so instead of staying quiet about a plugin that silently loses a server.
    for (name, _var) in &declared.skipped {
        out.findings.push(format!(
            "mcp: server `{name}` references `${{user_config.*}}`, which Jack does not resolve — \
             the server is declared but will not register"
        ));
    }
    let served = declared.servers;
    if served.is_empty() {
        return;
    }
    // Name the FILE a server actually came from: with two possible declarations, "declares 2
    // server(s)" alone does not tell the author where to add the scope.
    let where_from = declared.sources.join(" and ");
    let scope = manifest
        .and_then(|doc| doc.get("scope"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    match scope {
        None => out.findings.push(format!(
            "mcp: {where_from} declares {} server(s) but the manifest declares no `scope` — the \
             default is user-wide, so a server that only serves one project would fire in every tree",
            served.len()
        )),
        Some(other) if !matches!(other, "project" | "user") => out.findings.push(format!(
            "mcp: manifest `scope` is `{other}`; expected `project` or `user`"
        )),
        Some(_) => {}
    }
    for (name, config) in served {
        // `url`-only entries are remote and have no command to resolve.
        let Some(command) = config.get("command").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(binary) = first_word(command) else {
            out.findings
                .push(format!("mcp: server `{name}` declares an empty command"));
            continue;
        };
        if let Some(problem) = unresolvable(root, binary, &config) {
            out.findings.push(format!("mcp: server `{name}` {problem}"));
        }
    }
}

/// The command word of a `command` string, with a quoted first argument kept whole.
///
/// `split_whitespace` is wrong for the shapes a real server uses. `"$JACK_PLUGIN_ROOT/my server"`
/// names one file but splits into `"$JACK_PLUGIN_ROOT/my`, which is then reported missing. Quotes
/// are honoured here for the same reason a shell honours them: the word only ends at an unquoted
/// space. Nothing is unescaped — the caller resolves the text as written, and a quote character is
/// a delimiter, not part of the name.
fn first_word(command: &str) -> Option<&str> {
    let mut quote: Option<char> = None;
    for (i, ch) in command.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                // A leading quote: the word starts AFTER it, so the delimiter never leaks into the
                // returned path.
                if command[..i].trim().is_empty() {
                    return word_after(command, i + ch.len_utf8(), ch);
                }
            }
            None if ch.is_whitespace() => {
                let word = command[..i].trim();
                if !word.is_empty() {
                    return Some(word);
                }
            }
            None => {}
        }
    }
    let word = command.trim();
    (!word.is_empty()).then_some(word)
}

/// The unquoted remainder of a word that begins with `open` at `start`, up to the matching close.
///
/// Returns the inside of the quotes only when the close is found; an unbalanced quote yields the
/// rest of the command, which is what a shell would do too.
fn word_after(command: &str, start: usize, open: char) -> Option<&str> {
    let rest = &command[start..];
    let end = rest.find(open).unwrap_or(rest.len());
    let word = &rest[..end];
    (!word.is_empty()).then_some(word)
}

/// Why `binary` cannot be started from here, or `None` when it can.
///
/// A `${JACK_PLUGIN_ROOT}/…` command is resolved INSIDE the root, exactly as a hook command is: a
/// plugin that ships its own server names it that way, and resolving it against the caller's CWD
/// would refuse every correct plugin.
///
/// `ssh` is special-cased: its first argument is a host, and an alias that exists only in the
/// operator's ssh config is resolvable by `ssh -G` long before any network is involved. That is the
/// shape a remote server most often takes, and `command -v ssh` alone says nothing about the host.
fn unresolvable(root: &Path, binary: &str, config: &serde_json::Value) -> Option<String> {
    let in_root = binary
        .strip_prefix("$JACK_PLUGIN_ROOT/")
        .or_else(|| binary.strip_prefix("./"));
    if let Some(rel) = in_root {
        return if root.join(rel).is_file() {
            None
        } else {
            Some(format!("names `{rel}`, which is not a file in the plugin"))
        };
    }
    if binary == "ssh" {
        let host = config
            .get("args")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .find(|arg| !arg.starts_with('-'))?;
        let resolved = Command::new("ssh")
            .args(["-G", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return match resolved {
            Ok(status) if status.success() => None,
            Ok(_) => Some(format!("names ssh host `{host}`, which does not resolve")),
            Err(_) => Some("runs `ssh`, which is not on PATH".to_string()),
        };
    }
    if binary.contains('/') {
        return if Path::new(binary).is_file() {
            None
        } else {
            Some(format!("names `{binary}`, which is not a file"))
        };
    }
    match on_path(binary) {
        true => None,
        false => Some(format!("runs `{binary}`, which is not on PATH")),
    }
}

/// Is `binary` on `PATH`? A manual walk rather than a `which` subprocess, so a host without `which`
/// still answers.
fn on_path(binary: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    path.split(':').any(|dir| {
        let candidate = Path::new(dir).join(binary);
        candidate.is_file()
    })
}

/// Every `skills/*/SKILL.md` and `agents/*.md` opens with `name` and `description` frontmatter.
fn check_frontmatter(root: &Path, out: &mut Validation) {
    let mut files: Vec<PathBuf> = Vec::new();
    for (_, path) in read_dir_sorted(&root.join("skills")) {
        if path.join("SKILL.md").is_file() {
            files.push(path.join("SKILL.md"));
        }
    }
    for (name, path) in read_dir_sorted(&root.join("agents")) {
        if name.ends_with(".md") && path.is_file() {
            files.push(path);
        }
    }
    for path in files {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        let shown = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if !body.starts_with("---\n") {
            out.findings.push(format!(
                "frontmatter: {shown} does not open with a `---` block"
            ));
            continue;
        }
        let block = body
            .split_once("---\n")
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        let block = block.split("\n---").next().unwrap_or_default();
        for key in ["name:", "description:"] {
            if !block.lines().any(|line| line.starts_with(key)) {
                out.findings
                    .push(format!("frontmatter: {shown} declares no `{key}`"));
            }
        }
    }
}

/// At least one thing a session would load.
fn check_components(root: &Path, out: &mut Validation) {
    let markers = [
        root.join("skills"),
        root.join("agents"),
        root.join("commands"),
        root.join("hooks").join("hooks.json"),
        root.join(MCP_FILE),
    ];
    if !markers.iter().any(|marker| marker.exists()) {
        out.findings.push(
            "components: the root carries nothing a session loads (no skills, agents, commands, \
             hooks or MCP servers)"
                .to_string(),
        );
    }
}

/// `(name, path)` pairs under `dir`, sorted, ignoring an unreadable directory.
fn read_dir_sorted(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Root-relative paths of every file the secret scan reads: the manifest directory, `hooks/`,
/// `skills/`, `agents/`, `commands/` and `.mcp.json`. `target/` and friends are out of the walk
/// because only these six places are payload.
fn tracked_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![
        root.join(MANIFEST_DIR),
        root.join("hooks"),
        root.join("skills"),
        root.join("agents"),
        root.join("commands"),
    ];
    while let Some(dir) = dirs.pop() {
        for (_, path) in read_dir_sorted(&dir) {
            if path.is_dir() {
                dirs.push(path);
            } else if path.is_file() {
                out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
    }
    if root.join(MCP_FILE).is_file() {
        out.push(PathBuf::from(MCP_FILE));
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch root, removed when the [`Root`] guard drops — so a failing `assert!` does not leak
    /// the directory into `TMPDIR`. Tags key on pid, so a leak is bounded rather than permanent, but
    /// litter-free tests are one line cheaper to read than careful ones are to write.
    fn root(tag: &str) -> Root {
        let dir = std::env::temp_dir().join(format!("jack-val-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        Root(dir)
    }

    /// An owned scratch path that cleans itself up. Derefs to `Path`, so it is used exactly as the
    /// `PathBuf` it replaces.
    struct Root(PathBuf);

    impl std::ops::Deref for Root {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl AsRef<Path> for Root {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn manifest(dir: &Path, body: &str) {
        let path = dir.join(MANIFEST_DIR);
        std::fs::create_dir_all(&path).expect("manifest dir");
        std::fs::write(path.join(PLUGIN_FILE), body).expect("manifest");
    }

    /// The happy path, and the negative control that the checks are not vacuous: the same root
    /// without its manifest is refused.
    #[test]
    fn a_well_formed_root_passes_and_the_same_root_without_a_manifest_does_not() {
        let dir = root("happy");
        manifest(
            &dir,
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project"}"#,
        );
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("a.md"),
            "---\nname: a\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
        std::fs::remove_file(dir.join(MANIFEST_DIR).join(PLUGIN_FILE)).unwrap();
        assert!(!validate(&dir).ok());
    }

    /// #873 F1: a REFUSED `mcpServers` path must be a FINDING, so validation FAILS.
    ///
    /// The refusal only reached stderr before, and `read_mcp_servers` then returned `None`, so
    /// `check_mcp` took its let-else early return and reported the plugin VALID — on exactly the
    /// case the confinement check exists for, from the command whose job is to report it.
    #[test]
    fn a_refused_mcp_servers_path_fails_validation() {
        let dir = root("refused-path");
        let clean =
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project"}"#;
        manifest(&dir, clean);
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("a.md"),
            "---\nname: a\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        // The control: this root passes as it stands, so the failure below is about the path.
        assert!(validate(&dir).ok(), "{}", validate(&dir).render());

        manifest(
            &dir,
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project", "mcpServers": "/etc/servers.json"}"#,
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("mcp:") && f.contains("/etc/servers.json")),
            "the refusal must be a finding naming the path: {}",
            report.render()
        );
        assert!(
            !report.ok(),
            "a refused `mcpServers` path must FAIL validation: {}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server-bearing plugin with no `scope` is refused: user-wide is the default and the case
    /// that fires a project-only server in every tree.
    #[test]
    fn a_server_bearing_root_without_a_scope_is_refused() {
        let dir = root("scope");
        manifest(&dir, r#"{"name": "demo"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"p":{"command":"sh","args":["-c","true"]}}}"#,
        )
        .unwrap();
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("mcp:") && f.contains("no `scope`")),
            "{}",
            report.render()
        );
    }

    /// An unresolvable command is named, and a resolvable one is not.
    #[test]
    fn an_unresolvable_server_command_is_named() {
        let dir = root("unresolvable");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"gone":{"command":"no-such-binary-301"}}}"#,
        )
        .unwrap();
        assert!(validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("no-such-binary-301")));
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"sh":{"command":"sh"}}}"#,
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("mcp:")));
    }

    /// A pasted key is refused; the same marker behind an environment lookup is not.
    #[test]
    fn a_pasted_credential_is_refused_and_an_environment_reference_is_not() {
        let dir = root("secrets");
        manifest(&dir, r#"{"name": "demo"}"#);
        let key = dir.join("hooks");
        std::fs::create_dir_all(&key).unwrap();
        std::fs::write(key.join("authed.json"), r#"{"token": "sk-ant-abc123"}"#).unwrap();
        assert!(validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("secrets:")));
        std::fs::write(
            key.join("authed.json"),
            r#"{"token": "${JACK_PLUGIN_TOKEN}"}"#,
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("secrets:")));
    }

    /// Frontmatter is required on both kinds, and the finding names the file's own key.
    #[test]
    fn a_skill_without_frontmatter_is_refused() {
        let dir = root("frontmatter");
        manifest(&dir, r#"{"name": "demo"}"#);
        let skill = dir.join("skills").join("s");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "no frontmatter here\n").unwrap();
        let report = validate(&dir);
        assert!(report.findings.iter().any(|f| f.contains("SKILL.md")));
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: s\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("frontmatter:")));
    }

    /// The command word ends at an unquoted space, so a quoted path stays one word.
    ///
    /// This is the shape a real server uses when its own path carries a space; splitting on
    /// whitespace instead yields `$ROOT/my` and reports a file that is not missing.
    #[test]
    fn a_quoted_command_word_survives_an_embedded_space() {
        assert_eq!(
            first_word(r#""$JACK_PLUGIN_ROOT/my server/x""#),
            Some("$JACK_PLUGIN_ROOT/my server/x")
        );
        assert_eq!(first_word("sh"), Some("sh"));
        assert_eq!(first_word("  sh  -c true"), Some("sh"));
        assert_eq!(first_word("'a b' rest"), Some("a b"));
        // An unbalanced quote keeps the rest rather than losing the word, as a shell would.
        assert_eq!(
            first_word("\"$JACK_PLUGIN_ROOT/x"),
            Some("$JACK_PLUGIN_ROOT/x")
        );
        assert_eq!(first_word(""), None);
        assert_eq!(first_word("   "), None);
    }

    /// A quoted command word with a space resolves inside the root, so the one file it names is
    /// found instead of a truncated prefix being reported missing.
    #[test]
    fn a_quoted_server_command_naming_a_real_file_is_not_flagged() {
        let dir = root("quoted");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::create_dir_all(dir.join("srv")).unwrap();
        let path = dir.join("srv").join("my server.py");
        std::fs::write(&path, "").unwrap();
        let full = path.display().to_string().replace('"', "");
        std::fs::write(
            dir.join(MCP_FILE),
            format!(r#"{{"mcpServers":{{"p":{{"command":"\"{full}\""}}}}}}"#),
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("mcp:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server dropped for a `${user_config.*}` placeholder is reported, not silently lost: the
    /// plugin is valid, but the server will never register.
    #[test]
    fn a_user_config_server_is_reported_as_not_registering() {
        let dir = root("userconfig");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"p":{"command":"sh","args":["${user_config.token}"]}}}"#,
        )
        .unwrap();
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("`p`") && f.contains("will not register")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scope finding names the FILE the servers came from, so the author knows where to go.
    #[test]
    fn the_scope_finding_names_the_declaring_file() {
        let dir = root("source");
        manifest(
            &dir,
            r#"{"name": "demo", "mcpServers": {"p": {"command": "sh"}}}"#,
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("no `scope`") && f.contains("plugin.json#mcpServers")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write a `hooks/hooks.json` whose single `SessionStart` command is `command`.
    fn hooks(dir: &Path, command: &str) {
        let path = dir.join("hooks");
        std::fs::create_dir_all(&path).expect("hooks dir");
        let doc = serde_json::json!({
            "hooks": {
                "SessionStart": [ { "hooks": [ { "type": "command", "command": command } ] } ]
            }
        });
        std::fs::write(path.join("hooks.json"), doc.to_string()).expect("hooks.json");
    }

    /// `--no-run`: a root whose hook fails at run time is clean when the sample run is skipped,
    /// because the static half is what `--no-run` keeps — and the same root without it is refused.
    #[test]
    fn the_static_half_survives_no_run_and_the_run_does_not() {
        let dir = hook_root("no-run", "exit 1");
        let ran = validate(&dir);
        assert!(
            !ran.ok(),
            "without --no-run the failing hook is a finding: {}",
            ran.render()
        );
        let skipped = validate_with(&dir, Sample::Skip);
        assert!(skipped.ok(), "{}", skipped.render());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Negative control for the test above: `Sample::Skip` skips only the EXECUTION. A root with a
    /// static defect — a missing manifest — is still refused under `--no-run`.
    #[test]
    fn no_run_keeps_the_static_checks() {
        let dir = root("no-run-static");
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("a.md"),
            "---\nname: a\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        let report = validate_with(&dir, Sample::Skip);
        assert!(
            report.findings.iter().any(|f| f.starts_with("manifest:")),
            "--no-run must still check the manifest: {}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A minimal manifest plus a hooks block, so a hook-only root is otherwise valid.
    fn hook_root(tag: &str, command: &str) -> Root {
        let dir = root(tag);
        manifest(&dir, r#"{"name": "demo"}"#);
        hooks(&dir, command);
        dir
    }

    /// A root whose `hooks/hooks.json` is `body` verbatim, for shapes [`hooks`] cannot build.
    fn raw_hooks_root(tag: &str, body: &str) -> Root {
        let dir = root(tag);
        manifest(&dir, r#"{"name": "demo"}"#);
        std::fs::create_dir_all(dir.join("hooks")).expect("hooks dir");
        std::fs::write(dir.join("hooks").join("hooks.json"), body).expect("hooks.json");
        dir
    }

    /// Whether the report carries a `hooks:` finding that names the hooks file.
    fn refused_as_unloadable(report: &Validation) -> bool {
        report
            .findings
            .iter()
            .any(|f| f.starts_with("hooks:") && f.contains("hooks.json"))
    }

    /// The reported bug: `cat "${JACK_PLUGIN_ROOT}/hooks/x.md"` named `cat` as the program and a
    /// real file as its argument, yet validate flagged `cat` as "not a file in the plugin". With the
    /// referenced file present the root must be clean.
    #[test]
    fn a_program_run_on_an_existing_plugin_file_is_not_flagged() {
        let dir = hook_root(
            "program-reader",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/existing.md\"",
        );
        std::fs::write(dir.join("hooks").join("existing.md"), "read me\n").unwrap();
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
    }

    /// Negative control: the fix must not make the hook check vacuous. A command that references a
    /// plugin file that is genuinely absent is still refused, and the finding names the path.
    #[test]
    fn a_hook_referencing_a_missing_plugin_file_is_still_flagged() {
        let dir = hook_root(
            "missing-ref",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/missing.md\"",
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("missing.md")),
            "{}",
            report.render()
        );
    }

    /// Regression: the unbraced `$JACK_PLUGIN_ROOT/…` spelling a real plugin ships (see the golden
    /// example) still resolves and validates — the check did not regress the form that already worked.
    #[cfg(unix)]
    #[test]
    fn a_bare_jack_plugin_root_hook_script_still_validates() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root("bare-root", "$JACK_PLUGIN_ROOT/hooks/run.sh");
        let script = dir.join("hooks").join("run.sh");
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
    }

    /// A script the shell executes DIRECTLY (the command word names the script) must be `+x`, or
    /// the session cannot run it. Without this check a hook that will fail with 126 at run time
    /// would pass validation.
    #[cfg(unix)]
    #[test]
    fn a_directly_run_hook_script_must_be_executable() {
        let dir = hook_root("not-executable", "$JACK_PLUGIN_ROOT/hooks/run.sh");
        std::fs::write(
            dir.join("hooks").join("run.sh"),
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
        )
        .unwrap();
        // 0o644 — present and runnable as an argument, but not exec-able as a command.
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("not executable")),
            "{}",
            report.render()
        );
    }

    /// The same script, invoked through an interpreter, is READ rather than exec'd — so its mode is
    /// irrelevant and a `0o644` file must pass. This is what keeps the exec check off the
    /// `sh $ROOT/run.sh` form.
    ///
    /// The assertion is the WHOLE report, not the absence of one string: as a bare negative this
    /// stayed green if the exec block were deleted outright, or if some unrelated check started
    /// failing. Its sibling above pins that the arm exists; this one pins that the arm leaves a
    /// correct root clean.
    #[cfg(unix)]
    #[test]
    fn a_hook_run_through_an_interpreter_need_not_be_executable() {
        let dir = hook_root("via-interpreter", "sh $JACK_PLUGIN_ROOT/hooks/run.sh");
        std::fs::write(
            dir.join("hooks").join("run.sh"),
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
        )
        .unwrap();
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
    }

    /// #868 M5, shape 1 of 3: an entry with no `"type"` is dropped by `HooksConfig`, so the whole
    /// file is dropped at the merge and nothing fires. The old reader walked the raw JSON, found the
    /// `command` anyway, ran it, saw 0 and went green over a dead file.
    #[test]
    fn an_entry_without_a_type_is_refused_not_run() {
        let dir = raw_hooks_root(
            "no-type",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"exit 0"}]}]}}"#,
        );
        let report = validate(&dir);
        assert!(
            refused_as_unloadable(&report),
            "an untyped entry drops the file at runtime: {}",
            report.render()
        );
    }

    /// #868 M5, shape 2 of 3: a bare string under the event. The runtime never reads this form.
    #[test]
    fn a_bare_string_under_an_event_is_refused_not_run() {
        let dir = raw_hooks_root("bare-string", r#"{"hooks":{"SessionStart":"exit 0"}}"#);
        let report = validate(&dir);
        assert!(
            refused_as_unloadable(&report),
            "a bare string is not a matcher list: {}",
            report.render()
        );
    }

    /// #868 M5, shape 3 of 3: the `cmd` alias. The old reader accepted it; `Hook` has no such field,
    /// so the entry loads with no command and can never run.
    #[test]
    fn a_cmd_alias_is_refused() {
        let dir = raw_hooks_root(
            "cmd-alias",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","cmd":"exit 0"}]}]}}"#,
        );
        // The file itself LOADS here (an unknown field is ignored, not fatal), so it is not the
        // unloadable arm — the entry arrives with no command, and the finding names `command` and
        // the `cmd` alias that was not read.
        let report = validate(&dir);
        assert!(
            report.findings.iter().any(|f| f.starts_with("hooks:")
                && f.contains("no `command`")
                && f.contains("`cmd`")),
            "{}",
            report.render()
        );
    }

    /// A RELATIVE spelling of `dir`, the way `jack plugin validate ./demo` is typed: built against the
    /// process cwd by stripping the common prefix and climbing back out, so no `chdir` is needed (a
    /// `chdir` in one test would race every other test in this binary).
    fn relative_to_cwd(dir: &Path) -> PathBuf {
        let cwd = std::env::current_dir().expect("cwd");
        let cwd = std::fs::canonicalize(&cwd).expect("canonical cwd");
        let target = std::fs::canonicalize(dir).expect("canonical scratch");
        let cwd_parts: Vec<_> = cwd.components().collect();
        let target_parts: Vec<_> = target.components().collect();
        let common = cwd_parts
            .iter()
            .zip(&target_parts)
            .take_while(|(a, b)| a == b)
            .count();
        let mut out = PathBuf::new();
        for _ in common..cwd_parts.len() {
            out.push("..");
        }
        for part in &target_parts[common..] {
            out.push(part);
        }
        assert!(!out.is_absolute(), "{} is not relative", out.display());
        out
    }

    /// #868 M2: a RELATIVE root must validate a correct plugin. The root arrives from argv, so
    /// `jack plugin validate ./demo` made the exported root relative *and* the run's cwd the root: the
    /// golden `cat "${JACK_PLUGIN_ROOT}/hooks/notes.md"` was executed from inside `demo/` as
    /// `cat "./demo/hooks/notes.md"` and exited 1, while the static probe — resolving against Jack's
    /// own cwd — had just passed. The two halves contradicted each other and a correct plugin was
    /// refused; only an absolute invocation worked. The negative control below keeps the test honest.
    #[test]
    fn a_relative_root_validates_a_correct_plugin() {
        let dir = hook_root(
            "relative-root",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/notes.md\"",
        );
        std::fs::write(dir.join("hooks").join("notes.md"), "read me\n").unwrap();
        let rel = relative_to_cwd(&dir);
        let report = validate(&rel);
        assert!(report.ok(), "{}", report.render());
    }

    /// Negative control for the test above: under the same relative root a genuinely absent reference
    /// is still refused, and the finding is still rendered root-relative — canonicalising the root
    /// must not blind the check or dump an absolute path into the report.
    #[test]
    fn a_relative_root_still_flags_a_missing_reference() {
        let dir = hook_root(
            "relative-missing",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/missing.md\"",
        );
        let rel = relative_to_cwd(&dir);
        let report = validate(&rel);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("hooks/missing.md")),
            "{}",
            report.render()
        );
    }

    /// #868 H1: an assignment in front of the command word must not switch the exec check off.
    /// `FOO=1 "$ROOT/run.sh" || true` is the attack: the shell still exec's the `0o644` script and
    /// exits 126, but `|| true` makes the run answer 0, so the exit status is masked and the exec
    /// check is the only unmaskable judge left. It must therefore see through the assignment.
    #[cfg(unix)]
    #[test]
    fn an_assignment_before_the_command_word_keeps_the_exec_check() {
        let dir = hook_root(
            "assignment-masked",
            "FOO=1 \"${JACK_PLUGIN_ROOT}/hooks/run.sh\" || true",
        );
        std::fs::write(
            dir.join("hooks").join("run.sh"),
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
        )
        .unwrap();
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("not executable")),
            "the run exits 0 through `|| true`; only the exec check can refuse: {}",
            report.render()
        );
    }

    /// The control for the test above: the same command with the script `+x` is clean, so the
    /// assignment arm is not simply refusing everything it sees.
    #[cfg(unix)]
    #[test]
    fn an_assignment_before_an_executable_command_word_passes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root(
            "assignment-exec",
            "FOO=1 \"${JACK_PLUGIN_ROOT}/hooks/run.sh\" || true",
        );
        let script = dir.join("hooks").join("run.sh");
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
    }

    /// `command_word_of` skips assignments and stops at the first real word, quoted or not.
    #[test]
    fn the_command_word_skips_assignments() {
        assert_eq!(command_word_of("FOO=1 $R/x.sh"), Some("$R/x.sh"));
        assert_eq!(
            command_word_of("A=1 B='x y' \"$R/z.sh\""),
            Some("\"$R/z.sh\"")
        );
        assert_eq!(command_word_of("$R/a.sh || true"), Some("$R/a.sh"));
        assert_eq!(command_word_of("cat \"$R/x\""), Some("cat"));
        assert_eq!(command_word_of("FOO=1"), None);
        // `=` inside a word that is not an assignment is part of the word.
        assert_eq!(command_word_of("./a=b.sh"), Some("./a=b.sh"));
        // Only the FIRST simple command is described; an operator ends the scan.
        assert_eq!(command_word_of("FOO=1; $R/after.sh"), None);
    }

    /// A pass-through program runs the word after its own flags, so it is not the command word and
    /// the file after it is still judged. Without this, `env`/`nohup`/`./x` sat behind the very
    /// off-switch H1 is about.
    #[test]
    fn a_pass_through_program_is_not_the_command_word() {
        assert_eq!(command_word_of("nohup ./x.sh"), Some("./x.sh"));
        assert_eq!(command_word_of("env ./x.sh"), Some("./x.sh"));
        assert_eq!(command_word_of("/usr/bin/env ./x.sh"), Some("./x.sh"));
        assert_eq!(command_word_of("env -i FOO=1 ./x.sh"), Some("./x.sh"));
        assert_eq!(command_word_of("time -p ./x.sh"), Some("./x.sh"));
        // A wrapper with nothing after it yields no word, and an interpreter stays the word.
        assert_eq!(command_word_of("nohup -p"), None);
        assert_eq!(command_word_of("sh ./x.sh"), Some("sh"));
    }

    /// #868 M1: the probe is the word's OWN. A `$` word with no root reference is a program
    /// (`$HOME/guard.sh`), so it yields no probe even though the command goes on to reference the
    /// root; using the first probe of the whole command instead would stat the ARGUMENT.
    #[test]
    fn the_word_probe_is_the_words_own() {
        let root = Path::new("/r");
        let command = "$HOME/g.sh \"${JACK_PLUGIN_ROOT}/d.json\"";
        let word = command_word_of(command).expect("a command word");
        assert_eq!(command_word_probe(root, word, "/r"), None);
        assert_eq!(
            command_word_probe(root, "./g.sh", "/r"),
            Some(PathBuf::from("/r/./g.sh"))
        );
    }

    /// #868 M1: the probe is the command WORD, never a later reference. `./run.sh` is a plain word
    /// with no `$`, so the old reader saw no reference word and switched the exec arm off — while
    /// `probes.first()` was the ARGUMENT `data.json`. It must judge `run.sh` (the `0o644` word) and
    /// leave the `0o755` argument alone.
    #[cfg(unix)]
    #[test]
    fn the_exec_probe_is_the_command_word_not_an_argument() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root(
            "word-offset",
            "./run.sh \"${JACK_PLUGIN_ROOT}/hooks/data.json\"",
        );
        for (rel, body, mode) in [
            ("run.sh", "#!/bin/sh\ncat >/dev/null\nexit 0\n", 0o644),
            ("hooks/data.json", "{}\n", 0o755),
        ] {
            let path = dir.join(rel);
            std::fs::write(&path, body).unwrap();
            let mut perm = std::fs::metadata(&path).unwrap().permissions();
            perm.set_mode(mode);
            std::fs::set_permissions(&path, perm).unwrap();
        }
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("not executable") && f.contains("run.sh")),
            "{}",
            report.render()
        );
        assert!(
            !report.findings.iter().any(|f| f.contains("data.json")),
            "the executable argument is not the word: {}",
            report.render()
        );
    }

    /// A second shape of the same misread, this one through a variable the reader cannot expand:
    /// `${JACK_PLUGIN_ROOT:-}` gives the word no probe at all, so `probes.first()` was the argument
    /// and the `0o755` script was reported as "runs `data.json` directly".
    #[cfg(unix)]
    #[test]
    fn a_defaulting_root_word_falls_back_to_no_probe_not_to_the_argument() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root(
            "defaulting-word",
            "\"${JACK_PLUGIN_ROOT:-}/hooks/run.sh\" \"${JACK_PLUGIN_ROOT}/hooks/data.json\"",
        );
        for (name, body, mode) in [
            ("run.sh", "#!/bin/sh\ncat >/dev/null\nexit 0\n", 0o755),
            ("data.json", "{}\n", 0o644),
        ] {
            let path = dir.join("hooks").join(name);
            std::fs::write(&path, body).unwrap();
            let mut perm = std::fs::metadata(&path).unwrap().permissions();
            perm.set_mode(mode);
            std::fs::set_permissions(&path, perm).unwrap();
        }
        let report = validate(&dir);
        assert!(
            !report.findings.iter().any(|f| f.contains("data.json")),
            "the data file is an argument and its mode is irrelevant: {}",
            report.render()
        );
    }

    /// A `./`-relative command word is a script in the root, so it must be `+x` like any other
    /// directly-run word — the bare-relative form the old check accepted was never exercised.
    #[cfg(unix)]
    #[test]
    fn a_dot_relative_command_word_must_be_executable() {
        let dir = hook_root("dot-relative", "./run.sh");
        std::fs::write(dir.join("run.sh"), "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        let report = validate(&dir);
        assert!(
            report.findings.iter().any(|f| f.contains("not executable")),
            "{}",
            report.render()
        );
    }

    /// The positive control for all three shapes above: the form the runtime DOES read stays green,
    /// so the new strictness has not simply made every hooks file fail.
    #[test]
    fn the_typed_form_the_runtime_reads_still_passes() {
        let dir = hook_root("typed-form", "exit 0");
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());
    }

    /// L4: stdout is kept and judged, not discarded. A hook that denies by printing a control
    /// object and exiting `0` is behaving — the runtime parses it through `interpret_control` and
    /// blocks — so the empty stdout of the old code read the `0` alone and went green over a hook
    /// that will deny every tool call. This asserts the object is parsed at all.
    #[test]
    fn a_control_object_on_stdout_is_read_not_discarded() {
        let dir = hook_root(
            "prints-deny",
            "printf '%s' '{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'; exit 0",
        );
        let report = validate(&dir);
        // The exit is 0 and the object parsed, so the pair agrees and the root is clean...
        assert!(
            report.ok(),
            "a clean deny is not a crash: {}",
            report.render()
        );
        // ...while a hook that denies and then FAILS is named with the object that says why, which
        // is only possible if stdout reached the judge.
        let noisy = hook_root(
            "prints-deny-and-fails",
            "printf '%s' '{\"hookSpecificOutput\":{\"permissionDecision\":\"deny\"}}'; exit 3",
        );
        let caught = validate(&noisy);
        let finding = caught
            .findings
            .iter()
            .find(|f| f.contains("exited 3"))
            .unwrap_or_else(|| panic!("no exit finding: {}", caught.render()));
        assert!(
            finding.contains("permissionDecision"),
            "the printed object reaches the finding: {finding}"
        );
    }

    /// L4: stdout is judged, not discarded. A hook that answers `{"decision":"block"}` with exit 0
    /// is BLOCKING, not broken — the runtime parses that object through `interpret_control` — so it
    /// must validate clean, and the two ways of denying must stay distinguishable in a failure.
    #[test]
    fn a_decision_object_with_exit_zero_validates_clean() {
        let dir = hook_root("decision-block", r#"echo '{"decision":"block"}'"#);
        let report = validate(&dir);
        assert!(report.ok(), "{}", report.render());

        let bad = hook_root(
            "decision-block-exit1",
            r#"echo '{"decision":"block"}'; exit 1"#,
        );
        let failing = validate(&bad);
        let finding = failing
            .findings
            .iter()
            .find(|f| f.starts_with("hooks:"))
            .unwrap_or_else(|| panic!("no hooks finding: {}", failing.render()));
        assert!(
            finding.contains("control object"),
            "the message names the disagreeing decision: {finding}"
        );
    }

    /// L1+M-E: the operand's ROLE decides. A command or file ARGUMENT must be a file — nothing
    /// exec's a directory and `/bin/sh` on a text file answers 2, which reads as a deliberate deny,
    /// so such a hook would validate clean and then block for ever. A `cd`/`pushd` TARGET is a
    /// working directory, so a directory the plugin ships is ordinary and must pass; one that is
    /// MISSING is still a finding.
    #[test]
    fn a_directory_reference_is_flagged_but_the_root_directory_is_not() {
        // A subdirectory the plugin ships is a legitimate `cd` target.
        let shipped = hook_root(
            "dir-ref-shipped",
            "cd \"$JACK_PLUGIN_ROOT/hooks\" && exit 0",
        );
        std::fs::write(shipped.join("hooks").join("notes.md"), "x\n").unwrap();
        let clean = validate_with(&shipped, Sample::Skip);
        assert!(
            !clean.findings.iter().any(|f| f.contains("not a file")),
            "a shipped subdirectory is a valid cd target: {}",
            clean.render()
        );

        // A subdirectory that is NOT there is still flagged, worded as the directory it was.
        let absent = hook_root(
            "dir-ref-absent",
            "cd \"$JACK_PLUGIN_ROOT/missing\" && exit 0",
        );
        let report = validate_with(&absent, Sample::Skip);
        let finding = report
            .findings
            .iter()
            .find(|f| f.starts_with("hooks:") && f.contains("missing"))
            .unwrap_or_else(|| panic!("no directory finding: {}", report.render()));
        assert!(
            finding.contains("not a directory"),
            "the finding says what is wrong: {finding}"
        );

        // A FILE operand keeps the file rule: a directory is still wrong where a file is needed.
        let file_operand = hook_root("dir-ref-file", "cat \"$JACK_PLUGIN_ROOT/hooks\" && exit 0");
        let wrong = validate_with(&file_operand, Sample::Skip);
        assert!(
            wrong
                .findings
                .iter()
                .any(|f| f.contains("references `hooks`") && f.contains("not a file")),
            "a directory handed to `cat` is still a finding: {}",
            wrong.render()
        );

        let at_root = hook_root("dir-ref-root", "cd \"$JACK_PLUGIN_ROOT\" && exit 0");
        let clean = validate_with(&at_root, Sample::Skip);
        assert!(
            !clean.findings.iter().any(|f| f.contains("not a file")),
            "the root directory is allowed: {}",
            clean.render()
        );
    }

    /// N1: the `cd` exemption is per OCCURRENCE, not per path.
    ///
    /// `cd X && cat X || true` is a common hook shape: X is ENTERED by the `cd` and then OPENED by
    /// the `cat`. Matching the exemption on the path alone exempted both occurrences at once, so
    /// the `cat` was handed `exists()` — a plugin whose X is a directory validated clean, and the
    /// hook then read as a deliberate deny for ever, which is exactly what the `|| true` hides.
    /// Only the operand occurrence may be exempt.
    #[test]
    fn a_cd_operand_does_not_exempt_the_same_path_where_the_line_opens_it() {
        let opened = hook_root(
            "cd-same-path-opened",
            "cd \"$JACK_PLUGIN_ROOT/hooks\" && cat \"$JACK_PLUGIN_ROOT/hooks\" || true",
        );
        let report = validate_with(&opened, Sample::Skip);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.contains("references `hooks`")
                    && finding.contains("not a file")),
            "the `cat` of a directory is still a finding: {}",
            report.render()
        );

        // The operand occurrence itself stays exempt, so the `cd` half does not regress with it.
        let entered = hook_root(
            "cd-same-path-entered",
            "cd \"$JACK_PLUGIN_ROOT/hooks\" && exit 0",
        );
        let clean = validate_with(&entered, Sample::Skip);
        assert!(
            !clean.findings.iter().any(|f| f.contains("not a file")),
            "the `cd` operand is still a directory: {}",
            clean.render()
        );
    }

    /// A file that is not JSON at all is dropped by the runtime — and was silently green before.
    #[test]
    fn a_malformed_hooks_file_is_refused() {
        let dir = raw_hooks_root("malformed-json", "{ not json");
        let report = validate(&dir);
        assert!(refused_as_unloadable(&report), "{}", report.render());
    }

    /// An `http` entry runs a URL, not a command, so it must not be reported as an empty command.
    #[test]
    fn a_non_command_kind_is_not_run_as_a_command() {
        let dir = raw_hooks_root(
            "http-kind",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"http","url":"http://x.invalid/h"}]}]}}"#,
        );
        let report = validate(&dir);
        assert!(
            !report.findings.iter().any(|f| f.contains("empty command")),
            "an http hook has no command to run: {}",
            report.render()
        );
    }

    /// #868 M4: the budget is the entry's own `timeout`, not the constant. A `sleep 3` entry that
    /// declares `"timeout": 1` must be refused at 1 s and NAME that 1 s; against the old flat
    /// `HOOK_BUDGET` the same entry passed in 3 s, so this discriminates rather than merely passing.
    #[test]
    fn a_short_declared_timeout_refuses_before_the_floor() {
        let dir = raw_hooks_root(
            "own-timeout",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"sleep 3","timeout":1}]}]}}"#,
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("did not answer inside 1s")),
            "the entry's own 1s limit is the one that bites: {}",
            report.render()
        );
    }

    /// And a declared limit above the floor is honoured the same way, so the value is read in both
    /// directions: `exit 0` with `"timeout": 60` is not refused, and the helper carries the declared
    /// value through rather than the constant.
    #[test]
    fn a_generous_declared_timeout_is_not_clipped_to_the_floor() {
        let dir = raw_hooks_root(
            "generous-timeout",
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"exit 0","timeout":60}]}]}}"#,
        );
        let report = validate(&dir);
        assert!(
            !report.findings.iter().any(|f| f.starts_with("hooks:")),
            "a 60s entry clears the sample run: {}",
            report.render()
        );
        assert_eq!(hook_budget(Some(60)).as_secs(), 60);
        assert_eq!(hook_budget(None), HOOK_BUDGET);
    }

    /// #868 M3: an exit 127 names the word that was not found. Every hook is a `/bin/sh -c` child,
    /// so the WRAPPER answers 127 ("command not found") for a program word absent from `PATH`. The
    /// bare code alone sends the reader hunting a fault inside the plugin when the fault is the
    /// operator's `PATH`.
    #[test]
    fn a_missing_program_is_named_in_the_127_message() {
        let dir = hook_root("no-such-program", "regraft-does-not-exist --version");
        let report = validate(&dir);
        let finding = report
            .findings
            .iter()
            .find(|f| f.contains("127"))
            .unwrap_or_else(|| panic!("no 127 finding: {}", report.render()));
        assert!(
            finding.contains("regraft-does-not-exist"),
            "the message names the word: {finding}"
        );
        assert!(
            finding.contains("PATH"),
            "and says where to look for it: {finding}"
        );
    }

    /// The other wrapper-produced code: a word that exists but cannot be executed, the common cause
    /// being a shebang naming an interpreter that is not installed. The script here is `+x`, so the
    /// static exec-bit arm passes and only the RUN can answer — which is exactly the case the bare
    /// code left indistinguishable from a plugin crashing on its own.
    ///
    /// Shells disagree on the code for an unresolvable shebang (`126` for dash, `127` for bash), so
    /// this asserts the part that is the finding: the word is named and the message says it could
    /// not be run. Either branch is a fix over the bare `exited NN`.
    #[cfg(unix)]
    #[test]
    fn an_unrunnable_word_is_named_as_unrunnable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root("no-such-interpreter", "$JACK_PLUGIN_ROOT/hooks/run.sh");
        let script = dir.join("hooks").join("run.sh");
        std::fs::write(&script, "#!/nonexistent/interpreter\nexit 0\n").unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();
        let report = validate(&dir);
        let finding = report
            .findings
            .iter()
            .find(|f| f.contains("could not run"))
            .unwrap_or_else(|| panic!("no could-not-run finding: {}", report.render()));
        assert!(
            finding.contains("run.sh"),
            "the message names the word: {finding}"
        );
    }
}
