//! The `Bash` tool — run one shell command (issue #30).
//!
//! The single built-in the M1 walking skeleton needs. It runs `$SHELL -c <command>`, captures
//! stdout/stderr and the exit code, and returns an [`Outcome`].
//!
//! ## Observed contract
//!
//! Behavior is pinned by `docs/spec/tools/bash-tool.md` §2 (issue #35): the command runs via
//! the **user's profile shell** (`$SHELL`, default `/bin/bash`; `/bin/zsh` was observed on the
//! reference host), and a successful call returns the structured `toolUseResult`
//! `{stdout, stderr, interrupted, isImage, noOutputExpected}`. The model-facing shape (name,
//! `command` required, `additionalProperties: false`) is from the captured `tools` array
//! (`conformance/fixtures/tools/tools.json`, `docs/spec/tools/tool-set.md` §2).
//!
//! ## M1 scope / not yet reproduced
//!
//! - **Shell selection** is faithful (`$SHELL -c`, default `/bin/bash`); the fuller
//!   **login-profile sourcing** ("environment initialized from the user's profile") is not yet
//!   reproduced — noted, not silently dropped.
//! - **stdout/stderr interleave** (§3.1): the combined capture is reproduced by concatenation
//!   (stdout then stderr); the exact `2>&1` ordering is not guaranteed.
//! - `run_in_background` (#431) starts the command as a detached job and returns at once with the
//!   job id and its output file; the session is told when the job ends through the
//!   [`BackgroundShells`](crate::BackgroundShells) seam on the [`ToolContext`], and the report
//!   reaches the lead by the same fold and wake a finished background subagent uses. Without that
//!   seam the request is refused, never run in the foreground and described as background.
//! - A non-zero exit is returned as [`Outcome::Error`] (fed back to the model as a failed tool
//!   call), which matches the observed `is_error: true` on a failed call; the exact failure
//!   message shape is not byte-pinned here.
//!
//! ## Command confinement (issue #428)
//!
//! This is the first **consumer** of the `jack-sandbox` seam: the shell child is confined through
//! [`Sandbox::apply`] (the hook point is between the `process_group(0)` call and `spawn`), so
//! Landlock + seccomp enforce the spec in the child. The seam is **OFF by default**: with
//! [`SANDBOX_ENV`] unset this module's spawn path is byte-for-byte what it was before #428 — no
//! spec is built and no backend is consulted.
//!
//! What the default build *does* gain is the `jack-sandbox` **seam** crate, which is
//! dependency-light (serde only). The heavy, Linux-only backend (landlock + seccompiler) is still
//! behind jack-sandbox's `linux-sandbox` feature, which this crate only *forwards* — so a default
//! `cargo build --workspace` adds no OS-specific dependency, and the feature is also off by
//! default here. With it off, `JACK_SANDBOX=1` **refuses** every call rather than running
//! unconfined (see [`apply_confinement`]): an operator who asked for containment never silently
//! gets none.
//!
//! The spec roots come from the [`ToolContext`], not from a guess: `workspace_root` and `cwd` are
//! both readable **and** writable (`cwd` may be a subdirectory of the workspace, and commands run
//! there), and `allowed_roots` (`--add-dir`) is readable only — the same read-only widening its
//! own documentation states. Network is off: an empty host list is no network, exactly as
//! `allow_network: false` already means. A host allow-list is issue **#355** and is deliberately
//! not implemented here.
//!
//! The result states which layers **actually** engaged, from
//! [`Sandbox::mechanisms`] at runtime — never an assumption that all three are up. On hosts that
//! deny unprivileged user-namespace mapping, `namespaces` is reported inactive with its reason and
//! only Landlock + seccomp enforce; that residue is surfaced in the tool result whenever
//! confinement is on.
//!
//! `dangerouslyDisableSandbox` is now **refused** while confinement is enabled (the model must not
//! be able to turn the confinement off for its own call — that would make the property vacuous),
//! and it is inert when confinement is already off, which is exactly the pre-#428 behaviour
//! (nothing to disable). The schema bytes are unchanged: the captured tool contract is not ours
//! to rewrite here.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
#[cfg(unix)]
use std::sync::OnceLock;

use async_trait::async_trait;
use serde_json::{json, Value};

use jack_sandbox::{Sandbox, SandboxSpec};

use crate::ledger::CreatedPaths;
use crate::observe::Tail;
use crate::{Outcome, Tool, ToolContext};

/// Default command timeout. The capture's help text said "up to 600000ms (10 minutes). By default,
/// your command will timeout after 120000ms (2 minutes)"; the DEFAULT is unchanged, and #9 raised
/// only the ceiling (see [`MAX_TIMEOUT_MS`]), so the captured "10 minutes" is now stale by design.
/// #396: how long the pipe drain waits for EOF after the DIRECT shell has exited. EOF arrives at
/// once for a normal command; it never arrives when a grandchild inherited the pipe (`cmd &`), and
/// that case must not block the call (or the exit that joins its worker) without a bound.
const PIPE_DRAIN_GRACE: Duration = Duration::from_millis(250);
/// #1038: the TAIL of [`PIPE_DRAIN_GRACE`] that decides "still printing". Bytes arriving early in
/// the window and then stopping are NOT a printer: an ordinary command's last chunk lands in the
/// drain's first milliseconds and its capture is whole, and `seq 1 200000; sleep 100 &` does the
/// same with a holder left behind. Only arrivals in this last stretch count.
const DRAIN_LATE_TAIL: Duration = Duration::from_millis(100);
/// #1038 follow-up: the most one pipe may hold the pair's turn. Half of what is left is NOT enough
/// on its own: with 250 ms left that is 125 ms, and a chunk of the OTHER pipe that is already queued
/// waits all of it — so stderr read in the second or third turn (t = 125, 187 ms) is stamped as
/// arriving in the window's TAIL again, which is exactly the false note the pair drain exists to
/// remove. At 5 ms both pipes are looked at every 10 ms however much time is left, and 125 ms of
/// window still gives each pipe twelve looks.
const DRAIN_PAIR_SLICE: Duration = Duration::from_millis(5);
/// #1037: how many further chunks one arriving chunk may pull from an already-queued burst before
/// the loop looks at the clock again. A burst of 8 KiB reads is finished by this; a producer that
/// never pauses is not chased past it.
const DRAIN_BURST_CHUNKS: usize = 64;
/// #1037: once the drain deadline is reached, the most chunks and bytes taken in one last sweep of
/// what is queued at that moment. This is the bound that lets a call end against a grandchild that
/// prints without pause; what the bound leaves behind is in the group-kill path's own words.
const DRAIN_FINAL_CHUNKS: usize = 64;
/// #1037: see [`DRAIN_FINAL_CHUNKS`] — the byte side of the same bound.
const DRAIN_MAX_BYTES: usize = 512 * 1024;
/// #1037: the most chunks the WAIT loop takes from each pipe per turn. The loop's own housekeeping
/// (the wall clock, the observer's cadence, the caller's cancel) is read only after it, so an
/// endless printer must not keep it from any of them. Nothing is lost — the drain threads keep
/// filling the channels and the next turn takes the rest.
const WAIT_LOOP_CHUNKS: usize = 64;
/// #396: how long the drain waits for the buffered bytes AFTER the process group has been
/// SIGKILLed. Only reached when a descendant held the pipe open.
const PIPE_DRAIN_AFTER_KILL: Duration = Duration::from_millis(500);
/// #446: how long the call waits, after SIGKILLing the group, for its members to FINISH exiting.
/// `kill(2)` only queues the signal — the target runs its exit path the next time it is scheduled,
/// so a call that returned at the kill could be observed while the descendant was still running.
/// This is a poll on an observable state (no live group member), not a widened grace: a killed
/// process is normally a zombie within an iteration. The bound only keeps a member stuck in
/// uninterruptible sleep from pinning the call.
#[cfg(unix)]
const GROUP_EXIT_WAIT: Duration = Duration::from_secs(2);

const DEFAULT_TIMEOUT_MS: u64 = 120_000;

/// How long a **default** foreground call is waited on before it is moved to the background.
///
/// The 120 s default is a ceiling, not a wait: measured across a day of fleet logs, 1.7% of `Bash`
/// calls held 40.3% of all `Bash` time and 34 calls over five minutes held 6.7 h on their own, with
/// every observe look on the 60 s tick adding to it. A call the model gains nothing from watching
/// should not hold the turn for two minutes.
///
/// A budget never STOPS the job. When this expires the command keeps running — the spawned group is
/// handed to the background supervisor, which reports on it — and the model is told the new task
/// id, never that the command failed. That is the operator's rule for every budget here.
///
/// Only the DEFAULT is shortened. A caller that names a `timeout` already knows the command is slow
/// (that is what the field is for), so it keeps the wait it asked for: the escalation is the
/// explicit ask, and no history of previous durations needs to be recorded to honour it.
const FOREGROUND_WAIT_MS: u64 = 15_000;
/// #1013: how long an operator's own message must have waited, AND how long the command must have
/// been silent, before a foreground call stands aside for it this early.
///
/// Two conditions, not one: the waiting message alone is not enough — a command about to finish
/// would otherwise be detached two seconds before it produced the answer. The wait is what makes
/// the message real, the silence is what says this command is not nearing an answer.
const OPERATOR_WAIT_MS: u64 = 20_000;
/// #1013: how long the message alone must have waited before the call stands aside, silence no
/// longer required.
///
/// Silence stops being the test at this age: a command that keeps printing is visibly working, so
/// the silence door above can never open for it — a build printing a line every few seconds for ten
/// minutes would hold the message the whole ten minutes, which is the complaint. Past a minute the
/// operator has waited long enough, printing or not.
const OPERATOR_WAIT_PRINTING_MS: u64 = 60_000;
/// Maximum command timeout accepted.
///
/// #9: one hour. The ceiling was ten minutes, and the measured cost of that was a cliff: across a
/// day of real lane logs nothing ran between 269 s and 600 s, then sixteen calls sat at 600-629 s,
/// twenty of twenty-one timeouts were the ceiling itself, and none survived above 900 s. A long
/// build that overshoots by minutes was killed on its last leg and re-run from scratch. Widening is
/// strictly permissive — no call that fits 600 s changes — and a caller still gets the 120 s default
/// by saying nothing, so only work that asked for the room takes it.
const MAX_TIMEOUT_MS: u64 = 3_600_000;

/// #816: how long the hold waits before its first re-run, and the ceiling each later wait backs
/// off to. The schedule is 5 s, 10 s, 20 s, then 20 s — the observed re-poll intervals #661
/// measured were 7 s and 10 s, so the first wait is set below them to catch a quick change.
const POLL_FIRST_DELAY: Duration = Duration::from_secs(5);
/// #816: the ceiling the backoff widens to, so a long hold stays cheap.
const POLL_MAX_DELAY: Duration = Duration::from_secs(20);
/// #816: the hard cap on one held call. A poll that has not moved in this long is returned
/// unchanged with a note; the model is never held past it.
const POLL_CAP: Duration = Duration::from_secs(60);
/// #816: how finely a hold's sleep is sliced, so a stop signal is noticed promptly.
const POLL_SLEEP_SLICE: Duration = Duration::from_millis(100);

/// The **one setting** that enables command confinement (#428): `JACK_SANDBOX`.
///
/// Jack's own name (#153 class 2). Read **once**, when the session's [`Bash`] is constructed, so a
/// mid-session change cannot rewrite what a turn actually runs under (#304's stability rule for
/// session facts). Any explicit truthy value (`1`/`true`/`yes`/`on`, case-insensitive) enables it;
/// unset, empty, or anything else leaves it **off**, which is the pre-#428 path.
///
/// The settings-layer files are deliberately **not** consulted here. Their relative precedence is
/// only partly established — `docs/spec/config/config-resolution.md` §2.1 leaves the **managed**
/// layer's position unestablished — so modelling a new key's precedence in this crate would be
/// inventing an order. The env var is reachable today, and it is where the value was read from.
pub const SANDBOX_ENV: &str = "JACK_SANDBOX";

/// Whether this `Bash` instance confines its shell children (#428).
///
/// Two states only: off (the default) or on. There is no "preferred but optional" middle state —
/// an operator who turns this on is asking for confinement, and a child that cannot be confined is
/// refused rather than run bare (see [`apply_confinement`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Confinement {
    /// Confinement is off: `run` takes exactly the pre-#428 spawn path.
    Off,
    /// Confinement is on and applies to every call.
    On,
}

impl Confinement {
    /// Resolve the setting from the process environment (see [`SANDBOX_ENV`]).
    pub(crate) fn from_process() -> Self {
        Self::from_value(std::env::var(SANDBOX_ENV).ok().as_deref())
    }

    /// The setting's own truthiness rule, over any `JACK_SANDBOX` value.
    ///
    /// Case-insensitive `1`/`true`/`yes`/`on` enables it; unset, empty, or any other value leaves
    /// it off. Pure, so the rule is tested without touching shared process state.
    fn from_value(value: Option<&str>) -> Self {
        let enabled = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"));
        if enabled {
            Confinement::On
        } else {
            Confinement::Off
        }
    }

    /// Whether confinement applies.
    pub(crate) fn is_on(self) -> bool {
        matches!(self, Confinement::On)
    }
}

/// Build the [`SandboxSpec`] for one call from the [`ToolContext`] — never from a guess (#428).
///
/// - **read** = `workspace_root`, `cwd`, and every `allowed_roots` entry (`--add-dir` is a
///   read-only widening, by its own documentation);
/// - **write** = the list [`jack_perm::write_roots_of`] returns for the workspace and `cwd` —
///   the same helper the write-scope gate (#381) resolves its roots with, so the confined shell
///   and the permission gate cannot drift apart about where a write may land (`cwd` is a root
///   because a command runs *in* `cwd`, which may be a subdirectory of the workspace);
/// - **network** = never: this tool sets `allow_network: false`, which the kernel plane enforces by
///   denying `socket`/`socketpair`. The host allow-list (#355) is therefore empty here, and that is
///   genuinely deny-all — not the "no policy" an empty list means when `allow_network` is `true`.
///
/// `allow_write` inherits that helper's resolution: `~` expanded, a relative root spelled against
/// the workspace, the longest existing ancestor canonicalised, duplicates folded — so a root that
/// does not exist yet is compared as spelled rather than silently widened, and a `..` cannot spell
/// an outside root as if it were inside.
pub(crate) fn sandbox_spec(ctx: &ToolContext) -> SandboxSpec {
    let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    // #381: one list, one owner. `--add-write-dir` is NOT on the context (it is a launch-level
    // pre-approval), so the extra slice is empty here; when it becomes reachable from `ctx` it is
    // passed to this same call and both sides widen together.
    let allow_write =
        jack_perm::write_roots_of(&ctx.workspace_root, std::slice::from_ref(&ctx.cwd));
    let mut allow_read: Vec<PathBuf> = Vec::new();
    for root in [&ctx.workspace_root, &ctx.cwd] {
        let root = canonical(root);
        if !allow_read.contains(&root) {
            allow_read.push(root);
        }
    }
    for root in &ctx.allowed_roots {
        let root = canonical(root);
        if !allow_read.contains(&root) {
            allow_read.push(root);
        }
    }
    SandboxSpec {
        allow_read,
        allow_write,
        // #428/#355: the shell tool requests **no** network. With `allow_network: false` the kernel
        // plane denies `socket`/`socketpair` outright, so no host policy can apply — an empty list
        // here is the deny-all-sockets case, not "no policy" (#355 option B).
        allow_network: false,
        allow_hosts: Vec::new(),
    }
}

/// #604: the child environment variables every tool process is given.
///
/// Both are set, not just one: `TMPDIR` is what `std` and most Unix software reads, and `TMP` is
/// what shell scripts and a good deal of native tooling reads. Setting one and not the other leaves
/// a documented hole. Kept as one list so no spawn site can set a different pair.
pub(crate) const SCRATCH_TMPDIR_VARS: [&str; 2] = ["TMPDIR", "TMP"];

/// #709: the shell-startup-proof copy of the scratch dir.
///
/// The `TMPDIR`/`TMP` writes above are inherited env, so a **startup file re-exports over them**:
/// zsh sources `~/.zshenv` after the exec env is set, and the runner's contains
/// `export TMPDIR=/home/u/Documents/tmp`, which is why the gh-runner saw the home dir while
/// `TMP` — nothing re-exports it — stayed correct (job 145930761274). The same code passes on
/// GitLab only because those jobs run in a container with a different `HOME`. So the value is
/// carried under a name no rc file knows, and [`SCRIPT_PROGRAM`] re-asserts from it after startup.
const SCRATCH_TMPDIR_CARRIER: &str = "JACK_BASH_TMPDIR";

/// #604: point a child's `TMPDIR`/`TMP` at `dir`, before `spawn`.
///
/// Called at every spawn site in this module — foreground [`run`], background
/// [`spawn_background`] — and by `Monitor`, so the tools that start a process cannot disagree about
/// which temp dir a child gets. One helper for the same reason [`confinement_from_process`] exists:
/// `Bash` and `Monitor` ask the same question and must get the same answer.
///
/// The dir comes from [`ToolContext::scratch_tmpdir`], which the **session** resolved once at start
/// (`jack_core::scratch`, called before anything repoints `TMPDIR`). It is passed in as a value
/// rather than read from that context here so the helper is total and pure: it cannot consult the
/// environment, and therefore cannot be the place the nesting bug is reintroduced.
///
/// `None` — a test, an embedder that started no session — sets nothing, and the child inherits
/// whatever `TMPDIR` the parent holds, which keeps every pre-#604 spawn path byte-identical.
///
/// This runs **before** [`apply_confinement`] at each site: the confinement hooks only arm on the
/// `Command` and the env is fixed at exec, so confinement never depends on the env write.
pub(crate) fn apply_scratch_tmpdir(cmd: &mut Command, dir: Option<&Path>) {
    let Some(dir) = dir else {
        return;
    };
    for var in SCRATCH_TMPDIR_VARS {
        cmd.env(var, dir);
    }
    cmd.env(SCRATCH_TMPDIR_CARRIER, dir);
}

/// #745: start the child in its **own session**, so it has no controlling terminal.
///
/// The reported defect: a command a tool ran (an `ssh`/`sudo` prompt, or anything calling
/// `tcsetattr`) reconfigured the tty the TUI owns, leaving it in canonical mode. Enter then made a
/// newline instead of submitting, `Ctrl-L` echoed `^L`, and an injected prompt sat unsubmitted.
///
/// `process_group(0)` alone is NOT enough, which is why this exists: it moves the child into a new
/// process GROUP but the child keeps the tty as its **controlling terminal**, so `open("/dev/tty")`
/// still succeeds and any program that prompts reconfigures the pane. `setsid(2)` creates a new
/// session with no controlling terminal, so `/dev/tty` fails and a program that must prompt fails
/// fast (the `ssh` case is answered by `BatchMode`) instead of knocking the TUI out of raw mode.
///
/// It is `setsid` rather than `process_group(0)` followed by `setsid`: `setsid` fails with `EPERM`
/// when the caller is already a process-group leader, which `process_group(0)` makes it, so the
/// two cannot be combined. `setsid` also leaves the child as the leader of a new process group
/// whose id IS its pid — the same invariant [`kill_group`] and [`track_group`] rely on, so killing
/// a timed-out command's group is unchanged.
#[cfg(unix)]
pub(crate) fn apply_own_session(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe, which is
    // what the between-fork-and-exec contract requires. It cannot fail for a freshly forked child:
    // a child inherits its parent's pgid and its own pid differs from it, so it is not already a
    // group leader. A failure is still reported rather than ignored, so a spawn never silently
    // proceeds with the tty attached.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// #680: the environment variable that carries a command's **script text** into its shell.
///
/// The text used to ride in the wrapper's argv (`$SHELL -c '<script>'`), which put the script in
/// `/proc/<pid>/cmdline` for the whole time it ran. `pkill -f`/`killall`/`kill %1` match that
/// cmdline, so a command whose own text contains the pattern it sweeps — `pkill -9 -f "xargs -P 14"`,
/// `killall tesseract` — matched **Jack's own wrapper shell** and killed the shell running it. The
/// process-group work (#396/#431) cannot help: the wrapper *is* the process being matched, and it is
/// inside the group the sweep signals. The call then died by signal, so `status.code()` was `None`
/// and the tool reported `Exit code -1` with no output — the failure note 35792 counted 18 times.
const SCRIPT_ENV: &str = "JACK_BASH_SCRIPT";

/// #680: the one-line program every command shell is started with, in place of the script.
///
/// It is a **fixed literal**: it never contains a caller's command, so no sweep can match it. The
/// script is taken out of the environment into a shell variable and `JACK_BASH_SCRIPT` is cleared
/// **before** the caller's script runs, so the caller cannot observe the carrier; the variable is
/// then `eval`'d, which re-creates exactly the binding the script had inside `-c` (same `$0`, same
/// `$#`, same unquoted text), which is what keeps spec §2-§4 and the `invoke-bash*` fixtures
/// byte-identical for ordinary commands.
///
/// Two residual differences are accepted and recorded rather than hidden: the helper shell variable
/// `__jack_bash_script` is visible to the command while it runs (it is a shell variable, NOT argv,
/// so it cannot be matched by a cmdline sweep), and a shell that prints its own position in a
/// diagnostic prints `(eval):1:` where it printed `zsh:1:` (zsh only; no fixture pins that text).
///
/// #709: it also re-asserts the scratch temp dir here, **after** the startup files have run, and
/// unsets its own carrier so the command cannot see it. This is the point where the re-assert has
/// to happen: the `TMPDIR`/`TMP` writes in [`apply_scratch_tmpdir`] are inherited env, and zsh
/// sources `~/.zshenv` afterwards, so a runner whose rc exports `TMPDIR` overwrote the scratch dir
/// and the tool handed the operator's home to the command.
const SCRIPT_PROGRAM: &str = "__jack_bash_script=$JACK_BASH_SCRIPT; \
unset JACK_BASH_SCRIPT; __jack_bash_tmpdir=$JACK_BASH_TMPDIR; unset JACK_BASH_TMPDIR; \
if [ -n \"$__jack_bash_tmpdir\" ]; then TMPDIR=$__jack_bash_tmpdir; TMP=$__jack_bash_tmpdir; \
export TMPDIR TMP; unset __jack_bash_tmpdir; fi; __jack_bash_shim=$JACK_BASH_SHIM_PATH; \
unset JACK_BASH_SHIM_PATH; if [ -n \"$__jack_bash_shim\" ]; then \
case \":$PATH:\" in \":$__jack_bash_shim:\"*) ;; *) PATH=$__jack_bash_shim:$PATH; export PATH ;; \
esac; unset __jack_bash_shim; fi; eval \"$__jack_bash_script\"";

/// #709: the same re-assert as [`SCRIPT_PROGRAM`], for the tools that run a bare `-c <command>`
/// instead of a carried script ([`MonitorTool`](crate::monitor::MonitorTool) and
/// [`WatchOutputTool`](crate::watch_output::WatchOutputTool)). They take the same spawn arguments
/// as `Bash` and are subject to the same startup-file override, so they need the same prefix; there
/// is no script carrier to fold it into. The body is a runtime `[ -n ... ]` test rather than a
/// build-time choice, so the text is fixed and harmless when no scratch dir was set.
pub(crate) fn tmpdir_reassert() -> &'static str {
    "__jack_bash_tmpdir=$JACK_BASH_TMPDIR; unset JACK_BASH_TMPDIR; \
if [ -n \"$__jack_bash_tmpdir\" ]; then TMPDIR=$__jack_bash_tmpdir; TMP=$__jack_bash_tmpdir; \
export TMPDIR TMP; unset __jack_bash_tmpdir; fi"
}

/// #827: the shell-startup-proof copy of the local-build shim directory.
///
/// The `PATH` write in [`apply_shim_path`] is inherited env, and #709's lesson is exactly that a
/// startup file re-exports over inherited env (zsh's `~/.zshenv` is sourced after the exec env is
/// set). A runner whose rc sets `PATH=/opt/homebrew/bin:$PATH` would otherwise put its own `cargo`
/// back in front of the shim on every call — the guard silently off for exactly the operator who
/// has customised their shell. So the value travels under a name no rc knows and is restored after
/// startup, the same mechanism as [`SCRATCH_TMPDIR_CARRIER`].
const SHIM_PATH_CARRIER: &str = "JACK_BASH_SHIM_PATH";

/// #827: the same re-assert as [`SHIM_PATH_CARRIER`], for the tools that run a bare `-c` — see
/// [`tmpdir_reassert`] for why the body is a runtime test rather than a build-time choice.
pub(crate) fn shim_path_reassert() -> &'static str {
    "__jack_bash_shim=$JACK_BASH_SHIM_PATH; unset JACK_BASH_SHIM_PATH; \
if [ -n \"$__jack_bash_shim\" ]; then case \":$PATH:\" in \":$__jack_bash_shim:\"*) ;; \
*) PATH=$__jack_bash_shim:$PATH; export PATH ;; esac; unset __jack_bash_shim; fi"
}

/// #827: put the session's local-build shim FIRST on the child's `PATH`, before `spawn`.
///
/// This is the exec-time half of the floor: [`crate::bash`]'s text classifier reads the command
/// line and cannot see a build behind a script name, a `-c` string, an `xargs` or a `Makefile`. A
/// wrapper directory ahead of the real toolchain is reached however the command was assembled, so
/// `sh /tmp/bt.sh` — the exact move that defeated the text guard — meets `cargo` as a shim.
///
/// Prepends rather than replaces: the rest of `PATH` stays, so every unguarded tool resolves
/// normally. Only the CHILD's env is written — the parent's own `PATH` is untouched, so the
/// session can still print and use it. `None` (a disarmed floor, an embedder, an old test) writes
/// nothing and every pre-#827 spawn path stays byte-identical.
///
/// Called at the same sites as [`apply_scratch_tmpdir`] and for the same reason: the two must not
/// be able to disagree about what a child runs under. The confinement hooks only arm on the
/// `Command` and the env is fixed at exec, so a layer never depends on this write.
pub(crate) fn apply_shim_path(cmd: &mut Command, shim: Option<&Path>) {
    let Some(shim) = shim else {
        return;
    };
    // The parent's `PATH` at spawn time is the base. A missing `PATH` is the empty-prefix case the
    // shell treats as the current directory, so the join must not leave a bare `:` at the front.
    let path = match std::env::var_os("PATH") {
        Some(path) if !path.is_empty() => {
            let mut joined = std::ffi::OsString::from(shim.as_os_str());
            joined.push(":");
            joined.push(path);
            joined
        }
        _ => shim.as_os_str().to_os_string(),
    };
    cmd.env("PATH", path);
    cmd.env(SHIM_PATH_CARRIER, shim);
}

/// #680: start `cmd` on `script` with the **script text carried out of band**, never in argv.
///
/// One helper for both spawn sites (foreground [`run`], [`spawn_background`]) for the same reason
/// [`apply_scratch_tmpdir`] is one: two call sites that each built `-c` themselves could drift, and
/// the invariant here — "no caller text is ever in the wrapper's argv" — has to hold everywhere a
/// command is started or it does not hold at all.
///
/// The env write is safe for confinement: `apply_confinement` only arms pre-exec hooks on `cmd`, and
/// the environment is fixed at exec, so the layers act on the same shell they always did.
pub(crate) fn apply_script_carrier(cmd: &mut Command, script: &str) {
    cmd.env(SCRIPT_ENV, script).arg("-c").arg(SCRIPT_PROGRAM);
}

/// Apply confinement to `cmd` and return the **honest** layer report for the tool result.
///
/// The backend is chosen by cfg: the native [`LinuxSandbox`](jack_sandbox::LinuxSandbox) when this
/// build carries `linux-sandbox` on Linux, otherwise the pass-through
/// [`NoopSandbox`](jack_sandbox::NoopSandbox). A backend that reports itself unavailable is a
/// **refusal**, not a silent run: an operator who enabled containment must never be handed a
/// "green" sandbox that confines nothing.
///
/// The report comes from [`Sandbox::mechanisms`] at runtime. A layer that does NOT engage is named
/// with its reason — on a host that denies unprivileged user-namespace mapping only Landlock and
/// seccomp enforce, and that residue is stated rather than hidden.
pub(crate) fn apply_confinement(cmd: &mut Command, spec: &SandboxSpec) -> Result<String, String> {
    let backend = backend();

    if let jack_sandbox::Availability::Unsupported { reason } = backend.availability() {
        return Err(format!(
            "Bash: {SANDBOX_ENV} is on but command confinement cannot be enforced here \
             (backend `{}`: {reason}); refusing to run the command unconfined",
            backend.name()
        ));
    }
    backend.apply(cmd, spec).map_err(|err| {
        format!(
            "Bash: {SANDBOX_ENV} is on but applying confinement failed (backend `{}`) — refusing \
             to run the command unconfined: {err}",
            backend.name()
        )
    })?;

    // #355: the layers say how the process is confined; `reach` says what it may still reach on
    // the network. Both are in the result because neither implies the other — a fully active
    // Landlock/seccomp stack with `allow_network: true` still reaches anywhere.
    Ok(format!(
        "[sandbox] {} {}",
        layer_report(&backend.mechanisms()),
        spec.reach().report()
    ))
}

/// The packaging backend for THIS build: the native one where `linux-sandbox` is on and the host
/// is Linux, the pass-through one everywhere else.
///
/// Two `cfg`-selected definitions rather than one `cfg`-selected binding: exactly one exists per
/// build, so there is no unreachable arm and no diverging-`return` shape to lint against.
#[cfg(all(target_os = "linux", feature = "linux-sandbox"))]
fn backend() -> &'static dyn Sandbox {
    &jack_sandbox::LinuxSandbox
}

/// The pass-through backend (see the Linux definition): it confines nothing and reports
/// [`Availability::Unsupported`], which [`apply_confinement`] turns into a refusal.
#[cfg(not(all(target_os = "linux", feature = "linux-sandbox")))]
fn backend() -> &'static dyn Sandbox {
    &jack_sandbox::NoopSandbox
}

/// Render each layer's **real** state, in a fixed order, for the tool result (#428).
///
/// An active layer names its runtime detail where it has one (Landlock's achieved ABI level); an
/// inactive one names its reason. A missing layer is the dangerous case, so it is stated with the
/// same prominence as an active one rather than omitted.
fn layer_report(mechanisms: &jack_sandbox::Mechanisms) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (name, mechanism) in [
        ("namespaces", &mechanisms.namespaces),
        ("landlock", &mechanisms.landlock),
        ("seccomp", &mechanisms.seccomp),
    ] {
        if let Some(detail) = mechanism.detail() {
            parts.push(format!("{name}=active({detail})"));
        } else if mechanism.is_active() {
            parts.push(format!("{name}=active"));
        } else {
            parts.push(format!(
                "{name}=inactive: {}",
                mechanism.reason().unwrap_or("no reason reported")
            ));
        }
    }
    parts.join(" ")
}

/// #816: the previous poll on this tool — the command's SHAPE and the output the model was shown.
///
/// The shape, not the command string, is compared, so reflowing the same command still counts as
/// the same poll. The output is compared to decide whether the poll is still pointless: a clock that
/// moves in every result is a changing poll and must not be held.
#[derive(Debug, Clone)]
struct LastPoll {
    shape: String,
    output: String,
    /// #971 point 3: the run it came from FAILED. A failure and its identical repeat is a retry —
    /// the model was told by the stop gate to run it again once (#600), or was re-asked after a
    /// recovered turn — so the repeat has to SPAWN rather than be absorbed into a hold. An errored
    /// call's output is also static for a second reason: a failing command usually prints the same
    /// error at once, so holding it waits out the cap for a run nobody made.
    failed: bool,
}

/// #880: the refusal for a `git worktree add` that would land outside the managed root, or `None`
/// when the command is fine (or is not a worktree add at all).
///
/// The rule is the operator's — *make it not create them in the first place* — so the checkout is
/// stopped BEFORE the shell runs, while the exact path it belongs at is still in hand to say. A
/// silent rewrite was the alternative and was rejected by the issue: the model only learns where
/// the root is if it is told, and a quiet substitution leaves the scattered habit intact.
///
/// Deliberately a lexical guard on the call seam, not a shell parser — the same posture as the
/// `--debug` sink guard above. An unparsed `worktree add` falls through rather than being rewritten
/// into something wrong.
fn worktree_root_refusal(command: &str, cwd: &Path) -> Option<String> {
    // #880 A: the repository TOP-LEVEL — from the command's `-C` when it gives one, else from the
    // cwd — not the cwd itself. A session sitting in a subdirectory, or pointing at another checkout
    // with `-C`, must still land on `<root>/<repo>/<slug>` and not `<root>/<subdir>/<slug>`.
    let anchor = jack_config::worktree::anchor_dir(command, cwd);
    let root =
        jack_config::worktree::repo_root(&jack_config::worktree::worktree_root_from_env(), &anchor);
    match jack_config::worktree::guard(command, cwd, &root) {
        jack_config::worktree::Verdict::NotWorktreeAdd
        | jack_config::worktree::Verdict::AlreadyUnderRoot => None,
        jack_config::worktree::Verdict::Refused { path, suggested } => Some(format!(
            "<tool_use_error>Bash: `git worktree add` is refused — worktrees live under one managed \
             root, and this one would land outside it (#880). Create it at {path} instead:\n\n    \
             {suggested}\n\nThe root is {root} (override with JACK_WORKTREE_ROOT).</tool_use_error>",
            path = path.display(),
            root = root.display(),
        )),
    }
}

/// #971: the heads whose answer comes from state Jack does not own — another host, a process table,
/// the clock. A poll of one of these can change under us, which is the only thing a hold is for.
///
/// Deliberately NOT a second read-only list: whether a command may write is still decided by
/// [`jack_perm::is_read_only_command`], and every head here must ALSO pass it. This list answers a
/// different question — "is there anything live at the other end to wait on?".
///
/// Every member is therefore one the read-only rule already allows. `gh`, `curl` and `glab` are the
/// obvious absentees and they are absent for that reason, not by oversight: the read-only rule is
/// default-deny over [`jack_perm::READ_ONLY_COMMANDS`] and names none of them, so `gh run list` is
/// not holdable here until that list learns it — a later change to the fence, not to this list.
const LIVE_HEADS: &[&str] = &[
    "ssh", "ps", "pgrep", "fuser", "uptime", "hostname", "free", "nproc", "date",
];

/// #971: may this command be run again by the hold, or must it be run once and returned at once?
///
/// Two questions, both of which must answer yes:
///
/// 1. **Does it only READ?** The hold re-runs the command — five times, counted: the delay starts at
///    5 s and doubles to a 20 s ceiling under the 60 s cap, so the runs land at t=5, 15, 35, 55 and
///    the cap — and the model sees one call. An append, a POST or a script that sends something
///    would otherwise happen five times invisibly. Decided by the existing shell rule,
///    [`jack_perm::is_read_only_command`] — the same one #965 uses for helpers, so there is no
///    second definition to drift.
/// 2. **Is there anything live to wait on?** A write is not the only thing the old condition got
///    wrong. `echo x >>`-less commands like `cat f` and `python3 -c 'print(1)'` print the same bytes
///    every time, so the hold sat out its whole cap to learn nothing. A command is only a *query*
///    here if some segment of it reads state Jack does not own: `ps -p $$ ; cat f` qualifies through
///    the `ps` segment.
///
/// Everything else — a script, an unrecognised command, a local computation — is not provable as a
/// safe poll, so it runs once and returns at once. A hold that does not happen costs one model
/// round-trip; a hold on a write or a dead computation costs a minute.
///
/// `gh` and `curl` land in that last group today and are therefore NOT held: question 1 refuses them
/// for not being in the read-only fence. The very polls #816 was built for are out of reach until
/// that fence learns them, which is a change to `jack-perm` and not to this rule. [`LIVE_HEADS`]
/// carries the note, and a test pins the gap so the list is never widened past what the fence allows.
fn holdable(command: &str) -> bool {
    // Order matters only for cost: the read-only scan is the one that can be wrong in the dangerous
    // direction (a write run five times), so it is asked first and answers alone.
    jack_perm::is_read_only_command(command)
        && command.split(LIVE_SPLIT).any(|segment| {
            segment
                .split_whitespace()
                .find(|word| !(word.contains('=') || *word == "nice" || *word == "timeout"))
                .is_some_and(is_live_head)
        })
}

/// #1013: whether the command wants the terminal itself, so standing aside would take it away from
/// the operator's eyes exactly when they are looking.
///
/// A small list on the FIRST word, deliberately: these are the programs whose whole usefulness is
/// the screen they draw or the tty they read, and the rule has to be cheap enough to run on every
/// wait loop. A command that merely prints a lot (`make`, a test run) is not in here — its output
/// is a log, and a log reads the same in the background.
///
/// `ssh` counts only when it carries no remote command: `ssh host 'x'` is a batch call that happens
/// to travel over ssh, while a bare `ssh host` is a session the operator drives.
fn needs_terminal(command: &str) -> bool {
    let tokens: Vec<&str> = command
        .split_whitespace()
        .filter(|word| {
            // Skip the launch prefixes that are not the program itself.
            !(word.contains('=') || matches!(*word, "nice" | "sudo" | "timeout"))
        })
        .collect();
    let Some(word) = tokens.first().copied() else {
        return false;
    };
    if word == "ssh" {
        // Walk past the options to the target; a positional AFTER it is the remote command, which
        // makes this a batch call that merely travels over ssh.
        let mut i = 1;
        while i < tokens.len() {
            let token = tokens[i];
            if matches!(token, "-o" | "-i" | "-p" | "-l" | "-F" | "-J") {
                i += 2; // the option's own value
                continue;
            }
            if token.starts_with('-') {
                i += 1;
                continue;
            }
            // `tokens[i]` is the target: anything past it is a command to run and return.
            return i + 1 >= tokens.len();
        }
        return false; // bare `ssh` with no target is usage output
    }
    TERMINAL_PROGRAMS.contains(&word)
}

/// The programs [`needs_terminal`] knows by name: the ones whose usefulness IS the screen they
/// draw or page.
///
/// Interpreter REPLs (`python`, `node`, `bash`) are deliberately NOT here. A bare one does hold the
/// terminal, but it also produces nothing further, so backgrounding it loses no interaction — while
/// listing it would refuse the very common `python3 -c '…'` batch call along with it.
const TERMINAL_PROGRAMS: &[&str] = &[
    "vi",
    "vim",
    "nvim",
    "nano",
    "emacs",
    "less",
    "more",
    "top",
    "htop",
    "btop",
    "man",
    "tmux",
    "screen",
    "ranger",
    "lf",
    "ncdu",
    "tig",
    "lazygit",
    "psql",
    "sqlite3",
    "mysql",
    "redis-cli",
];

/// The shell's own segment separators, so the live half of `ps … ; cat f` is still seen.
///
/// `&` is in the set on its own as well as in `&&`: `a & b` is two commands, and the split that
/// makes `&&` right makes `&` right for free.
const LIVE_SPLIT: [char; 5] = [';', '|', '&', '\n', '\r'];

/// Whether `word` is a [`LIVE_HEADS`] member, tolerating the `VAR=1` and `nice` prefixes a segment
/// can carry before the command word.
fn is_live_head(word: &str) -> bool {
    // A path-qualified head (`./gh`) is not the bare name the read-only rule trusts, so it is not
    // counted here either — the two rules must agree or the hold would trust more than the fence.
    // The trailing `;`/`|` of `ps;` is already gone: the split consumed it.
    LIVE_HEADS.contains(&word)
}

/// #816: the comparison key for "the same poll". Whitespace runs collapse to one space — the fleet
/// examples differ only in that, and a command whose words are identical is the same poll.
fn poll_shape(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The part of an outcome the hold compares and reports: the content, or the error message.
fn outcome_text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ok { content, .. } => content.clone(),
        Outcome::Error { message, .. } => message.clone(),
        Outcome::Denied { reason, .. } => reason.clone(),
    }
}

/// Attach the hold's account of itself to the result, so the model learns the loop exists and can
/// stop polling by reflex. Appended as its own line; the command's own output stays byte-exact.
fn with_poll_note(outcome: Outcome, note: String) -> Outcome {
    match outcome {
        Outcome::Ok { content, data } => Outcome::Ok {
            content: format!("{content}\n\npoll: {note}"),
            data,
        },
        Outcome::Error {
            message,
            harness_authored,
            refusal,
        } => Outcome::Error {
            message: format!("{message}\n\npoll: {note}"),
            harness_authored,
            refusal,
        },
        other => other,
    }
}

/// The `Bash` tool: executes one shell command and returns its output.
///
/// The description is **built** from the session environment (#304) — the profile shell, the
/// dedicated tools this session advertises, and whether the working directory is a git repository
/// — and then kept for the whole session (see [`crate::description`]).
///
/// #428: `confinement` is resolved **once**, here, from [`SANDBOX_ENV`], so the whole session runs
/// under one answer and a turn cannot be moved between modes mid-flight.
#[derive(Debug, Clone)]
pub struct Bash {
    description: String,
    /// **#1024** — the environment the description was rendered for, kept so `input_schema` reads
    /// the SAME answer ([`crate::description::DescriptionEnv::background`]) instead of asking a
    /// process-wide cell at request time. The cell was only ever set inside the block that builds a
    /// tool set, so at the request it answered "no dispatcher" for the LEAD too and dropped the
    /// handover clause from the lead's own schema. Stored whole rather than as one `bool` so the one
    /// owner of the value is whatever the description was built from.
    env: crate::description::DescriptionEnv,
    confinement: Confinement,
    /// #680: paths this session's own tools created. `Bash` is the tool that creates the paths the
    /// corpus error is about (`mkdir -p /tmp/frames` plus a frame loop), so this is where the
    /// record has to start. `default_set` shares one set with `Read`; a `Bash::new` in a test gets
    /// its own, which nobody reads.
    created: CreatedPaths,
    /// #680 fix 2: whether an `exit 127` is rendered as a named missing tool. Resolved once in
    /// [`Self::with_env`] from `jack_config::MISSING_TOOL_HINT_KEYS`; `false` is the pre-#680 path.
    missing_tool_hint: bool,
    /// #696: whether a long foreground call is **observed** — its live output kept in a bounded
    /// tail and looked at on a backing-off schedule, with an observer deciding continue / abort /
    /// steer. Resolved once in [`Self::with_env`] from [`jack_config::BASH_OBSERVE_KEYS`]; `false`
    /// is the exact pre-#696 path, where only the wall-clock `timeout` can end a call.
    observe: bool,
    /// #696: who is asked at each look. `None` means nobody — and a look with nobody to ask is
    /// [`crate::observe::Action::Continue`], so an armed-but-unwired session behaves exactly like
    /// an unarmed one.
    ///
    /// Held on the tool rather than in a process-global on purpose: a test that installs a fake
    /// observer would otherwise change what a test running beside it sees, and two sessions in one
    /// process must not share a judge.
    observer: crate::observe::ObserverSlot,
    /// #696: the first look's offset, normally [`crate::observe::FIRST_LOOK`]. A field so a test
    /// can drive the schedule in milliseconds instead of sleeping through a real 30 s interval.
    look_first: Duration,
    /// #916: how long a DEFAULT foreground call is waited on before it is moved to the background,
    /// normally [`FOREGROUND_WAIT_MS`]. A field, like `look_first`, so a test drives it instead of
    /// sleeping the production 15 s.
    foreground_budget: Duration,
    /// #775: the previous signal death, so the second identical opaque one can ask for diagnosis
    /// instead of inviting a third blind retry.
    #[cfg(unix)]
    recent: RecentDeaths,
    /// #816: whether a REPEATED poll HOLDS inside the call instead of returning at once, so one
    /// model call replaces several. Resolved once in [`Self::with_env`] from
    /// [`jack_config::POLL_BACKOFF_KEYS`]; `false` is the exact pre-#816 path.
    poll_backoff: bool,
    /// #816: the previous poll — its command SHAPE and the output the model was shown. A run whose
    /// shape matches holds while the output stays byte-identical. A `Mutex` because the schedule
    /// needs it from a `&self` call, held for microseconds.
    last_poll: Arc<Mutex<Option<LastPoll>>>,
    /// #816: the first hold, normally [`POLL_FIRST_DELAY`]. A field, like `look_first`, so a test
    /// can drive the schedule in milliseconds instead of sleeping through real 5 s waits.
    poll_first: Duration,
    /// #816: the hold's hard cap, normally [`POLL_CAP`]. A field for the same reason.
    poll_cap: Duration,
    /// #817: whether a read-only command repeated within [`REPEAT_WINDOW`] is answered from the
    /// earlier result instead of being spawned again. Resolved once in [`Self::with_env`] from
    /// [`jack_config::REPEAT_SHRINK_KEYS`]; `false` is the exact pre-#817 path, where nothing is
    /// remembered and nothing is looked at.
    repeat_shrink: bool,
    /// #817: the per-session memory behind [`Self::repeat_shrink`]. Held on the tool and cloned by
    /// `Arc`, exactly like [`Self::recent`], so it survives across the calls of one session without
    /// a process global that two sessions in one process would share.
    repeat: RepeatShrink,
}

impl Bash {
    /// A `Bash` tool described for the captured environment.
    ///
    /// Session code builds the tool with [`Self::with_env`] so the guidance matches the tools it
    /// actually advertises.
    ///
    /// #1024: the background sentences are the one exception to "captured" — `default_set()` is
    /// also how a spawned HELPER gets its tools, and a helper's runner has no dispatcher. The
    /// answer is a PARAMETER ([`Self::with_dispatch`]) so the caller states it, rather than a
    /// process-wide cell the tool would have to re-read at request time.
    #[must_use]
    pub fn new() -> Self {
        Self::with_dispatch(true)
    }

    /// A `Bash` tool for a runner that either does or does not have a background dispatcher (#1024).
    ///
    /// Everything else is the captured environment; only that one bit differs, so a caller that
    /// knows its own answer (a session: `true`, a spawned helper: `false`) says so here and both the
    /// description and `input_schema` follow it.
    #[must_use]
    pub fn with_dispatch(dispatched: bool) -> Self {
        Self::with_env(&crate::description::DescriptionEnv {
            background: dispatched,
            ..crate::description::DescriptionEnv::captured()
        })
    }

    /// A `Bash` tool whose description is rendered for `env`.
    #[must_use]
    pub fn with_env(env: &crate::description::DescriptionEnv) -> Self {
        Self {
            description: crate::description::bash(env),
            // #1024: kept so `input_schema` reads the same answer this description was built from.
            env: env.clone(),
            // #428: OFF unless `JACK_SANDBOX` says otherwise. With `Confinement::Off` the call
            // path below is exactly what it was before this issue.
            confinement: Confinement::from_process(),
            created: crate::ledger::new_created(),
            // #680 fix 2: OFF unless `JACK_MISSING_TOOL_HINT` says otherwise.
            missing_tool_hint: jack_config::missing_tool_hint_from_env(),
            // #696: OFF unless `JACK_BASH_OBSERVE` says otherwise. Off is the pre-#696 path: no
            // tail is kept, no look is scheduled, and no observer is ever asked.
            observe: jack_config::bash_observe_from_env(),
            // Wired by the session (`with_observer`); unwired means every look is `Continue`.
            observer: crate::observe::ObserverSlot::default(),
            look_first: crate::observe::FIRST_LOOK,
            foreground_budget: Duration::from_millis(FOREGROUND_WAIT_MS),
            #[cfg(unix)]
            recent: RecentDeaths::default(),
            // #816: OFF unless `JACK_POLL_BACKOFF` says otherwise. Off is the pre-#816 path: no
            // state is kept and nothing holds.
            poll_backoff: jack_config::poll_backoff_from_env(),
            last_poll: Arc::new(Mutex::new(None)),
            poll_first: POLL_FIRST_DELAY,
            poll_cap: POLL_CAP,
            // #817: OFF unless `JACK_REPEAT_SHRINK` says otherwise. Off is the pre-#817 path: no
            // memory is consulted, no key is built, and every call spawns exactly as before.
            repeat_shrink: jack_config::repeat_shrink_from_env(),
            repeat: RepeatShrink::default(),
        }
    }

    /// Share the session's created-path set (#680), so a file this tool writes through a shell is
    /// readable back by `Read`/`Grep`.
    #[must_use]
    pub fn with_created(mut self, created: crate::ledger::CreatedPaths) -> Self {
        self.created = created;
        self
    }

    /// Override the missing-tool hint for this tool (#680 fix 2).
    ///
    /// The session resolves it from `JACK_MISSING_TOOL_HINT` in [`Self::with_env`]; this setter
    /// exists so a caller that already owns the decision (and tests, which must not race on
    /// process env) can state it directly, exactly as [`Self::with_confinement`] does.
    #[must_use]
    pub fn with_missing_tool_hint(mut self, enabled: bool) -> Self {
        self.missing_tool_hint = enabled;
        self
    }

    /// Override output observation for this tool (#696).
    ///
    /// The session resolves it from [`jack_config::BASH_OBSERVE_KEYS`] in [`Self::with_env`]; this
    /// setter exists so a caller that already owns the decision (and tests, which must not race on
    /// process env) can state it directly, exactly as [`Self::with_missing_tool_hint`] does.
    /// `false` is the pre-#696 path: nothing is kept and nothing is looked at.
    #[must_use]
    pub fn with_observe(mut self, enabled: bool) -> Self {
        self.observe = enabled;
        self
    }

    /// Override poll backoff for this tool (#816).
    ///
    /// The session resolves it from [`jack_config::POLL_BACKOFF_KEYS`] in [`Self::with_env`]; this
    /// setter exists so a caller that already owns the decision (and tests, which must not race on
    /// process env) can state it directly, exactly as [`Self::with_observe`] does.
    #[must_use]
    pub fn with_poll_backoff(mut self, enabled: bool) -> Self {
        self.poll_backoff = enabled;
        self
    }

    /// Drive the hold on a short schedule (#816) — for tests that must not sleep real seconds.
    ///
    /// `first` is the initial wait and `cap` the hard ceiling; production values are
    /// [`POLL_FIRST_DELAY`] and [`POLL_CAP`].
    #[must_use]
    pub fn with_poll_schedule(mut self, first: Duration, cap: Duration) -> Self {
        self.poll_first = first;
        self.poll_cap = cap;
        self
    }

    /// Override repeat shrink for this tool (#817).
    ///
    /// The session resolves it from [`jack_config::REPEAT_SHRINK_KEYS`] in [`Self::with_env`]; this
    /// setter exists so a caller that already owns the decision (and tests, which must not race on
    /// process env) can state it directly, exactly as [`Self::with_observe`] does. `false` is the
    /// pre-#817 path: nothing is remembered and nothing is looked at.
    #[must_use]
    pub fn with_repeat_shrink(mut self, enabled: bool) -> Self {
        self.repeat_shrink = enabled;
        self
    }

    /// Wire the session's observer (#696) — in a session, the Hunch-backed one.
    ///
    /// `jack-tools` cannot depend on the judge (that would invert the crate graph), so the side
    /// that CAN reach Hunch hands an [`crate::observe::OutputObserver`] in here at session start,
    /// through the **shared** [`crate::observe::ObserverSlot`] this tool already holds. Leaving it
    /// unwired is not an error: every look is then [`crate::observe::Action::Continue`], which is
    /// the same posture as the switch being off.
    #[must_use]
    pub fn with_observer(
        self,
        observer: std::sync::Arc<dyn crate::observe::OutputObserver>,
    ) -> Self {
        self.observer.set(observer);
        self
    }

    /// Share the set's observer slot (#696) — the builder form of [`Self::observer_slot`].
    ///
    /// [`crate::ToolSet`] constructs its own slot and hands the same handle to this tool, so a
    /// launcher that resolves its judge after the set is built writes through
    /// [`crate::ToolSet::set_output_observer`] and this `Bash` sees it.
    #[must_use]
    pub fn with_observer_slot(mut self, slot: crate::observe::ObserverSlot) -> Self {
        self.observer = slot;
        self
    }

    /// The shared observer slot this tool holds (#696), so a session that built the set BEFORE it
    /// resolved its judge can still wire the observer in without rebuilding `Bash` — rebuilding
    /// would drop the `#680` created-path ledger this instance shares with `Read`/`Grep`. The same
    /// idiom, and the same reason, as [`crate::ToolSet::set_outside_read_gate`].
    #[must_use]
    pub fn observer_slot(&self) -> crate::observe::ObserverSlot {
        self.observer.clone()
    }

    /// Override when the first look happens (#696), for tests that must not sleep 30 s.
    ///
    /// The production value is [`crate::observe::FIRST_LOOK`]; this setter exists only so the
    /// observer's behaviour can be driven end-to-end without a real interval.
    #[must_use]
    pub fn with_look_interval(mut self, first: Duration) -> Self {
        self.look_first = first;
        self
    }

    /// Override the DEFAULT foreground wait budget (#916), for tests that must not sleep 15 s.
    ///
    /// The production value is [`FOREGROUND_WAIT_MS`], chosen from a measured cost distribution
    /// rather than from what a test can afford to sleep — hence the field. A caller that wants no
    /// budget at all does it by naming a `timeout`, which is the same switch production uses.
    #[must_use]
    pub fn with_foreground_budget(mut self, budget: Duration) -> Self {
        self.foreground_budget = budget;
        self
    }

    /// Override the confinement decision for this tool (#428).
    ///
    /// The session resolves it from [`SANDBOX_ENV`] in [`Self::with_env`]; this setter exists so a
    /// caller that already owns the decision (and tests, which must not race on process env) can
    /// state it directly. It is not a permission bypass: it can only narrow or widen *this tool's*
    /// confinement, never grant a call the model asked for.
    #[must_use]
    pub fn with_confinement(mut self, enabled: bool) -> Self {
        self.confinement = if enabled {
            Confinement::On
        } else {
            Confinement::Off
        };
        self
    }
}

impl Default for Bash {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for Bash {
    fn name(&self) -> &str {
        "Bash"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        let mut schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["command"],
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The command to execute"
                },
                "description": {
                    "type": "string",
                    "description": "Clear, concise description of what this command does in active voice."
                },
                "timeout": {
                    "type": "number",
                    // #1024: the handover clause is dropped where the runner has no dispatcher. A
                    // helper's `budget` needs `ctx.background`, so without one an unnamed call is
                    // simply waited on to the full default and this sentence would be a lie.
                    // #1024: read from the tool's own `env`, the same value the description was
                    // built from — not a process-wide cell, which at request time answered "no
                    // dispatcher" for the LEAD and dropped this clause from the lead's schema.
                    "description": if self.env.background {
                        "Optional timeout in ms (default 120000, max 3600000); expiry kills the process group, output still returned. Naming one also keeps the call in the FOREGROUND for that whole wait instead of the 15s default budget, after which an unnamed call is moved to the background rather than killed. Ask for the room a long build needs — an over-max value is clamped and the result says so."
                    } else {
                        "Optional timeout in ms (default 120000, max 3600000); expiry kills the process group, output still returned. There is no background dispatcher here, so the call is waited on for the timeout you name and nothing moves it out of view — ask for the room a long build needs, the maximum if it needs it. An over-max value is clamped and the result says so."
                    }
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "Set to true to run this command in the background."
                },
                "dangerouslyDisableSandbox": {
                    "type": "boolean",
                    "description": "Set to true to dangerously override sandbox mode and run commands without sandboxing."
                },
                "force": {
                    "type": "boolean",
                    "description": "Set to true to run this command now, whatever the session would otherwise reuse: it re-runs instead of holding for a poll's output to change, and re-runs instead of serving an identical earlier result from the transcript."
                }
            }
        });
        // A runner with no dispatcher is not only told so in the description: the property is
        // WITHDRAWN from the schema, because `Bash` refuses it at the call. Same `env` value the
        // description was rendered from, so the two cannot disagree (#1024).
        if !self.env.background {
            schema["properties"]
                .as_object_mut()
                .expect("properties is an object")
                .remove("run_in_background");
        }
        schema
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(command) = input.get("command").and_then(Value::as_str) else {
            return Outcome::harness_error("Bash: missing required `command`");
        };
        // Holds the #127 rewrite, when there is one; unused on non-Linux, which never rewrites.
        // Assigned only where #127 rewrites, which is the Linux path alone.
        #[allow(unused_variables, unused_mut)]
        let mut rewritten: String;
        // Holds the #986 re-quoting, likewise only when a word needed it.
        #[allow(unused_variables, unused_mut)]
        let mut globbed: String;
        // #504: a session may not rewrite its own `--debug` evidence log. This is a best-effort
        // LEXICAL scan — an obvious `>`/`>>` redirect or a `cp`/`mv`/`tee` naming the sink — not a
        // shell parser and not a sandbox, so it raises the cost of the rewrite without making the
        // log tamper-proof. A command that merely READS the sink is untouched.
        if let Some(refusal) = crate::debug_sink::bash_refusal_for(command, &ctx.cwd) {
            return Outcome::guard_denied(refusal);
        }
        // #880: one managed worktree root. Checked here, beside the sink guard and before the
        // spawn, so a scattered checkout never gets created in the first place.
        if let Some(refusal) = worktree_root_refusal(command, &ctx.cwd) {
            return Outcome::harness_error(refusal);
        }
        let requested_ms = input
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_TIMEOUT_MS);
        let timeout_ms = requested_ms.min(MAX_TIMEOUT_MS);
        // #Cost4: whether this is an UNNAMED-timeout call, which alone takes the short wait budget.
        // Asked separately from the `requested_ms` default so the two cannot drift: a `timeout`
        // field present at all means the caller measured this command before.
        let timeout_at_default = input.get("timeout").and_then(Value::as_u64).is_none();
        // #Cost4: the wait budget. Only a DEFAULT call takes it, and only where background shells
        // can be supervised. A caller that named its own `timeout` already expects slowness and
        // keeps the deadline kill instead.
        //
        // Not `cfg`-gated: it is built on every platform so `foreground_budget` is always read, and
        // a platform without adoption simply never reaches the `cfg(unix)` handover — which is the
        // same behaviour it had before the budget existed.
        let budget: Option<(Duration, std::sync::Arc<dyn crate::BackgroundShells>)> =
            if timeout_at_default {
                ctx.background
                    .clone()
                    .map(|shells| (self.foreground_budget, shells))
            } else {
                None
            };
        // #9: a ceiling the caller cannot see is only met by tripping it. Say so in the same result,
        // so an over-long ask is legible as "clamped" rather than as "the command hung" — the model
        // then has the choice of lowering the work or moving it to the background instead of
        // re-running the identical call against the same wall.
        let clamped_note = (requested_ms > MAX_TIMEOUT_MS).then(|| {
            format!(
                "note: timeout {requested_ms}ms exceeds the {MAX_TIMEOUT_MS}ms maximum and was \
                 clamped to it; work that cannot fit belongs in `run_in_background`.\n"
            )
        });
        // #428: `dangerouslyDisableSandbox` is REFUSED while confinement is enabled. Honouring it
        // would let the model turn the property off for its own call, which makes every refusal
        // claim vacuous. When confinement is off there is nothing to disable, so the flag is inert
        // — exactly the pre-#428 behaviour.
        //
        // #Cost4: the refusal names the ALLOWED ALTERNATIVE. The mistake here is one field wide
        // (`command` unchanged, a flag added), but the old text only said "no", so the correction
        // cost a whole model round — the model had to guess, re-issue, and burn another round when
        // the guess was wrong. The alternative is therefore stated as a complete action the next
        // call can be made with verbatim: drop the flag (or set it false) and the SAME command runs
        // confined, in this same turn. The rejected form is named too, because re-sending it
        // unchanged is what a model reaches for after a refusal.
        if self.confinement.is_on()
            && input
                .get("dangerouslyDisableSandbox")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return Outcome::harness_error(format!(
                "Bash: `dangerouslyDisableSandbox` is refused while command confinement is \
                 enabled ({SANDBOX_ENV}; the model cannot switch it off for a single call, or the \
                 setting would be vacuous).\n\
                 The allowed alternative: send this same `command` again with \
                 `\"dangerouslyDisableSandbox\": false`, or with the field omitted — it then runs \
                 confined, and the result carries the sandbox layer report. Keep the command \
                 unchanged; do not repeat the rejected form.\n\
                 When this is not enough: dropping the flag does not widen the sandbox. A command \
                 that needs the network, or that writes outside the workspace, is still refused by \
                 the layers afterwards — that is the sandbox doing its job, not this flag."
            ));
        }
        // #428: with confinement OFF this is `None` and `run` takes the untouched pre-#428 spawn
        // path — no spec built, no backend consulted, no bytes changed.
        let spec = self.confinement.is_on().then(|| sandbox_spec(ctx));
        // #127: a sweep whose pattern also matches an ANCESTOR kills the launcher — and with it the
        // session — because the prompt sits in the launcher's argv (#680 only got the command text
        // out of the WRAPPER's argv). Resolve the match set before anything spawns and re-express
        // the sweep to skip those pids; `ancestry` carries the sentence the result is tagged with.
        // Rewritten here rather than in `run`/`spawn_background` so the two spawn sites cannot
        // drift, and Linux-only because it is read from `/proc`.
        #[cfg(target_os = "linux")]
        let (command, ancestry) = {
            let excluded = sweep_hits_own_ancestry(command);
            if excluded.is_empty() {
                // Nothing of our own is in the match set: the exact pre-#127 path.
                (command, None)
            } else {
                let note = ancestry_note(command, &excluded);
                rewritten = exclude_ancestors(command, &excluded);
                // Shadowed so every later use — the spawn AND the created-path scan — sees the
                // line that actually runs.
                (&rewritten as &str, Some(note))
            }
        };
        #[cfg(not(target_os = "linux"))]
        let ancestry: Option<String> = None;
        // #986: zsh refuses the WHOLE line — `zsh:1: no matches found: --include=*.rs`, before the
        // program starts — when a word carries an unquoted glob that names no file, so
        // `grep --include=*.rs x .` never runs. bash hands the same word to the program verbatim
        // and it works. Such a word is quoted and the call is told; a word that DOES match keeps
        // the shell's own expansion, which is the whole point of writing a glob.
        //
        // Beside the #127 rewrite, for the same reason: there are two spawn sites (`run`,
        // `spawn_background`), so a re-expression made here cannot drift between them.
        let (command, glob_note) = match quote_unmatched_globs(command, &ctx.cwd, &profile_shell())
        {
            Some((quoted, words)) => {
                let note = glob_note(&words);
                // Its own slot: on Linux `command` may already borrow `rewritten` (#127), and both
                // rewrites can fire on one line.
                globbed = quoted;
                (&globbed as &str, Some(note))
            }
            // Not zsh, or every glob found a match: the exact pre-#986 command.
            None => (command, None),
        };
        // #431: a background request is dispatched, not awaited. The schema has carried this
        // property since the tool was captured; until now it was accepted-and-ignored, which made
        // the tool's own description ("you'll be notified when it finishes") false. The session
        // supplies the supervision seam; without one the request is refused honestly.
        if input
            .get("run_in_background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let Some(background) = ctx.background.clone() else {
                return Outcome::harness_error(
                    "Bash: `run_in_background` is not available in this session (its runner has \
                     no background dispatcher) — re-run it in the foreground with a longer \
                     `timeout`, up to the maximum, and report back that it takes longer if it \
                     does",
                );
            };
            let description = input
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .unwrap_or(command)
                .to_string();
            return spawn_background(
                command,
                &description,
                &ctx.cwd,
                &profile_shell(),
                ctx.scratch_tmpdir.as_deref(),
                ctx.shim_path.as_deref(),
                spec.as_ref(),
                background,
            );
        }
        // #817: repeat shrink. A read-only command re-issued within [`REPEAT_WINDOW`] and whose
        // earlier result SUCCEEDED is not spawned again: the earlier output is served back
        // verbatim, marked with the round it came from, and `force` re-runs it. Order matters —
        // this sits after the background dispatch (a job is never a cache hit: its result is
        // delivered later through the report channel, not here) and before the spawn.
        //
        // Deferred to #816: a call re-issued on a TIMER to watch for a change (a poll) is #816's
        // case, and no backoff is implemented here — the window is deliberately short so a poll's
        // own re-issue is still a plain spawn once it falls out of it.
        //
        // The round advances on EVERY foreground call, not just the cacheable ones, so a mutating
        // call in between still ages the entries around it. That is the `git status` after its own
        // edits hazard the issue names: the window ages the entry, the marker says so, and `force`
        // is the escape.
        let round = self.repeat_shrink.then(|| self.repeat.next_round());
        let force = input.get("force").and_then(Value::as_bool).unwrap_or(false);
        // `armed` = worth remembering at all (the switch is on and the shape is read-only).
        // `cacheable` = additionally allowed to ANSWER from memory, which `force` denies.
        // Keeping the two apart is what lets `force` re-run AND refresh the entry it just proved
        // stale, instead of leaving the stale bytes there to win the next plain repeat.
        let armed = round.is_some() && repeat_read_only(command);
        let cacheable = armed && !force;
        let (key, cache_dir) = match armed {
            true => {
                let (key, cd_to) = repeat_key(command);
                // A stripped `cd <dir>` moves the match's directory: `cd sub && cat f` must not be
                // served for a later `cat f` at the session root.
                let dir = match cd_to {
                    Some(dir) => ctx.cwd.join(dir),
                    None => ctx.cwd.clone(),
                };
                (key, dir)
            }
            false => (String::new(), ctx.cwd.clone()),
        };
        // `cacheable` already implies the switch is on, so `round` is `Some` here.
        if let Some(round) = round.filter(|_| cacheable) {
            if let Some((from, content, data)) = self.repeat.lookup(round, &cache_dir, &key) {
                // `data` came back from the earlier call, so the structured `toolUseResult` is
                // reused too; a caller reading `stdout` sees what a fresh run would have said.
                return Outcome::Ok {
                    content: format!("{content}\n\n{}", repeat_marker(from)),
                    data,
                };
            }
        }
        // #544: a foreground result has no output bound of its own — `run` returns every byte it
        // captured. An oversized one is spilled to disk here and the model is handed the path plus
        // a bounded preview, never the whole payload presented as if it were complete. A result
        // under the threshold is returned byte-for-byte, so the pinned fixtures are unaffected.
        // #816: one foreground execution, callable again for each re-run the hold makes. A closure
        // so the hold cannot drift from the real path: same args, same confinement, same stop.
        // #929 layer B: the policy files are looked at before the FIRST spawn and compared after
        // the last one, so a route no lexical rule can decide (a script written then run, a path
        // assembled in node) still cannot change them unnoticed. Silent when the list is empty.
        #[cfg(unix)]
        let effect_guard = crate::effect_check::Guard::begin(&ctx.cwd);
        let again = |command: &str| {
            crate::spill::bound_outcome(
                "Bash",
                &ctx.call_id,
                run(
                    command,
                    &ctx.cwd,
                    Duration::from_millis(timeout_ms),
                    &profile_shell(),
                    ctx.output.clone(),
                    ctx.scratch_tmpdir.as_deref(),
                    ctx.shim_path.as_deref(),
                    spec.as_ref(),
                    ctx.cancelled.clone(),
                    self.missing_tool_hint,
                    #[cfg(unix)]
                    &self.recent,
                    // `get()` already clones out of the shared slot; a look with nothing wired is
                    // `Continue`, so `None` here is the armed-but-unwired case, not an error.
                    self.observe.then(|| (self.observer.get(), self.look_first)),
                    // The model's own label for the shell's job view; the command stands in when it
                    // named none. Read once, so the budget path and `spawn_background` agree.
                    input
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|d| !d.is_empty())
                        .unwrap_or(command),
                    // Cloned per call: the closure re-runs the path on each hold cycle.
                    budget.clone(),
                    // #1013: the seam on its own, so a call with a named `timeout` (where `budget`
                    // is `None`) can still stand aside for a waiting operator.
                    ctx.background.clone(),
                ),
            )
        };
        let shape = poll_shape(command);
        let mut outcome = again(command);
        // #971: only a READ of something LIVE is held (see [`holdable`]). Everything else was run
        // once above and returns below, untouched.
        if self.poll_backoff && !force && holdable(command) {
            // #816: the hold only applies when the output is UNCHANGED — a clock moves in every
            // result, so "same command" alone would hold a poll that always says something new.
            match self.prior_output(&shape) {
                // #971 point 3: the previous run FAILED, so this repeat is a RETRY — the stop gate
                // told the model to run the same call again once (#600), or a recovered turn
                // re-asked it. A retry must reach the shell once and come back at once: holding it
                // would answer a "did it work this time?" with the old error still sitting there.
                // This arm is FIRST, because a failing command prints its error unchanged and would
                // otherwise take the identical-output arm below and stall for the whole cap.
                Some(prior) if prior.failed => {
                    // Remember the fresh outcome: if this retry also failed, the next repeat is a
                    // retry again; if it passed, the next repeat is an ordinary poll.
                    self.remember_poll(&shape, &outcome);
                    outcome = with_poll_note(
                        outcome,
                        "the previous run of this command failed, so this is a retry: it ran once \
                         and returned at once rather than being held."
                            .to_string(),
                    );
                }
                // A repeat that says the same thing: hold, re-running until it differs or caps.
                Some(prior) if outcome_text(&outcome) == prior.output => {
                    outcome = self.hold_while_unchanged(
                        &shape,
                        outcome,
                        prior.output,
                        &|| again(command),
                        ctx.cancelled.as_ref(),
                    );
                }
                // A repeat whose output ALREADY moved: nothing to wait for, so say so and return
                // it. The hold must never sit out its cap on a poll that has answered already.
                Some(_) => {
                    // Remember the bare body BEFORE noting, so the next call's comparison is
                    // against the command's own output and not against this note.
                    self.remember_poll(&shape, &outcome);
                    outcome = with_poll_note(
                        outcome,
                        "this repeated the previous poll, whose output had already changed, so \
                         it returned at once. Re-run to poll again."
                            .to_string(),
                    );
                }
                // Not a repeat: seed the comparison the next call will make.
                None => self.remember_poll(&shape, &outcome),
            }
        }
        // #817: only a SUCCESS is remembered — a retry after a failure is the point of the retry,
        // so an errored call must spawn again. The content recorded is the BOUNDED one, so a later
        // hit serves exactly the bytes the first call served.
        if armed {
            if let (Some(round), Outcome::Ok { content, data }) = (round, &outcome) {
                self.repeat
                    .record(round, &cache_dir, &key, content, data.as_ref());
            }
        }
        // #986: same rule, same place — the re-quoting is a fact about THIS call and rides the
        // result after the cache has recorded the bare content. Set before the spawn, so a call
        // that goes on to fail still explains the line the operator is looking at.
        if let Some(note) = glob_note {
            outcome = match outcome {
                Outcome::Ok { content, data } => Outcome::Ok {
                    content: if content.is_empty() {
                        note
                    } else {
                        format!("{note}\n{content}")
                    },
                    data,
                },
                Outcome::Error {
                    message,
                    harness_authored,
                    refusal,
                } => Outcome::Error {
                    message: format!("{note}\n{message}"),
                    harness_authored,
                    refusal,
                },
                // A typed refusal names the line and states it never ran; every field is kept, so
                // `guard_refused`'s wait-conversion and the taint flag still read what they set.
                Outcome::Denied {
                    reason,
                    guard_refused,
                } => Outcome::Denied {
                    reason: format!("{note}\n{reason}"),
                    guard_refused,
                },
            };
        }
        // #127: the exclusion is a fact about THIS call, so it rides the result. Added after the
        // repeat cache has recorded the bare content, so a later replay does not stack the note.
        if let Some(note) = ancestry {
            outcome = match outcome {
                Outcome::Ok { content, data } => Outcome::Ok {
                    content: if content.is_empty() {
                        note
                    } else {
                        format!("{note}\n{content}")
                    },
                    data,
                },
                // A failed sweep body still explains itself; the note is not a success claim.
                Outcome::Error {
                    message,
                    harness_authored,
                    refusal,
                } => Outcome::Error {
                    message: format!("{note}\n{message}"),
                    harness_authored,
                    refusal,
                },
                other => other,
            };
        }
        // #9: the clamp is a fact about THIS call, so it rides the result beside the other notes.
        // Appended rather than prepended: the tail is where a caller looks after a kill, and the
        // command's own last bytes must not be pushed out of view.
        if let Some(note) = clamped_note {
            outcome = match outcome {
                Outcome::Ok { content, data } => Outcome::Ok {
                    content: if content.is_empty() {
                        note.trim_end().to_string()
                    } else {
                        format!("{content}\n\n{}", note.trim_end())
                    },
                    data,
                },
                Outcome::Error {
                    message,
                    harness_authored,
                    refusal,
                } => Outcome::Error {
                    message: format!("{message}\n\n{}", note.trim_end()),
                    harness_authored,
                    refusal,
                },
                other => other,
            };
        }
        // #680: the command may have created paths the model will want to read back. Recorded AFTER
        // the run, so the record is of files that now exist — never of a name a command merely
        // mentioned. See `crate::outside_read::created_paths_named_by` for exactly what a shell
        // line can and cannot tell us, and why the scan is lexical by design.
        if !matches!(outcome, Outcome::Error { .. }) {
            crate::ledger::record_created(
                &self.created,
                &crate::outside_read::created_paths_named_by(command, &ctx.cwd),
            );
        }
        // #929 layer B: what actually moved. Nothing is restored — the operator is told, and the
        // model is told to stop and report. Silent when nothing changed.
        #[cfg(unix)]
        if let Some(guard) = effect_guard {
            let backup = crate::effect_check::backup_dir(&ctx.call_id);
            if let Some(report) = guard.finish(command, &backup, true) {
                // #961 point 4: `ctx.output` is the card's LIVE sink only — the line vanished with
                // the card and the debug log had nothing, so an operator whose file had just been
                // rewritten learned it only if the model happened to mention it. `diag::emit`
                // writes the debug record and lands the line as its own `-!-` row, which stays.
                for line in &report.operator {
                    jack_provider::diag::emit(line);
                }
                let note = report.model.concat();
                outcome = match outcome {
                    Outcome::Ok { content, data } => Outcome::Ok {
                        content: format!("{note}{content}"),
                        data,
                    },
                    Outcome::Error {
                        message,
                        harness_authored,
                        refusal,
                    } => Outcome::Error {
                        message: format!("{note}{message}"),
                        harness_authored,
                        refusal,
                    },
                    other => other,
                };
            }
        }
        outcome
    }
}

impl Bash {
    /// #816: the output of the last poll with this SHAPE. `None` means "this is not a repeat" —
    /// every call with the switch off, a `force`, or a different command.
    ///
    /// Not filtered on equality: a repeat whose output has ALREADY moved is still a repeat, and
    /// saying so ("it changed while you were away") is more useful than returning it bare. The
    /// caller compares to decide whether a hold is worthwhile.
    fn prior_output(&self, shape: &str) -> Option<LastPoll> {
        let last = self
            .last_poll
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        last.as_ref().filter(|p| p.shape == shape).cloned()
    }

    /// #816: remember this poll as the one a following identical call compares against.
    fn remember_poll(&self, shape: &str, outcome: &Outcome) {
        let mut last = self
            .last_poll
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *last = Some(LastPoll {
            shape: shape.to_string(),
            output: outcome_text(outcome),
            failed: matches!(outcome, Outcome::Error { .. }),
        });
    }

    /// #816: hold a REPEATED, unchanged poll inside the call.
    ///
    /// `first` has already run and its output is identical to the previous call's. Rather than hand
    /// that to the model — which would spend a round-trip and a reasoning pass to learn nothing —
    /// the command is re-run on a backing-off schedule (5 s, 10 s, 20 s, then every 20 s) and the
    /// call returns as soon as the output DIFFERS. It also returns when the cap expires (unchanged,
    /// with a note saying so) and when the owning turn is stopped.
    ///
    /// The stop is polled here for the same reason [`run`] polls it: this blocks its thread, so
    /// dropping the future cannot reach it, and a hold that ignored the stop would make the call
    /// un-interruptible for up to the cap.
    fn hold_while_unchanged(
        &self,
        shape: &str,
        first: Outcome,
        prior: String,
        again: &dyn Fn() -> Outcome,
        cancelled: Option<&Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Outcome {
        let started = Instant::now();
        let mut delay = self.poll_first;
        let mut current = first;
        loop {
            // Sleep in slices so a stop or the cap is noticed within a slice, not a whole delay.
            let mut slept = Duration::ZERO;
            while slept < delay {
                if cancelled.is_some_and(|stop| stop()) {
                    let held = started.elapsed();
                    self.remember_poll(shape, &current);
                    return with_poll_note(
                        current,
                        format!(
                            "the same command had already returned this output; held {} ms, then \
                             the turn was stopped. Still unchanged — re-run it to poll again.",
                            held.as_millis()
                        ),
                    );
                }
                if started.elapsed() >= self.poll_cap {
                    break;
                }
                let slice = POLL_SLEEP_SLICE.min(delay - slept);
                std::thread::sleep(slice);
                slept += slice;
            }
            let held = started.elapsed();
            let next = again();
            // A changed output is the whole point: return it, with the wait accounted for.
            if outcome_text(&next) != prior {
                self.remember_poll(shape, &next);
                return with_poll_note(
                    next,
                    format!(
                        "the same command had already returned this identical output; held {} ms \
                         until it changed. This call replaced those repeated polls.",
                        held.as_millis()
                    ),
                );
            }
            let capped = started.elapsed() >= self.poll_cap;
            current = next;
            if capped {
                self.remember_poll(shape, &current);
                return with_poll_note(
                    current,
                    format!(
                        "still identical after {} ms (cap {} ms), so this is returned unchanged. \
                         Re-run to poll again, or pass `force: true` to skip the hold.",
                        started.elapsed().as_millis(),
                        self.poll_cap.as_millis()
                    ),
                );
            }
            delay = (delay * 2).min(POLL_MAX_DELAY);
        }
    }
}

/// The shell Jack runs commands with: the user's profile shell — `$SHELL`, defaulting
/// to `/bin/bash` (`docs/spec/tools/bash-tool.md` §2, issue #35; `/bin/zsh` observed).
pub(crate) fn profile_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string())
}

/// #986: whether `shell` is zsh, the one profile shell that refuses an unmatched glob.
fn is_zsh(shell: &str) -> bool {
    std::path::Path::new(shell)
        .file_name()
        .is_some_and(|name| name == "zsh")
}

/// #986: re-quote the words zsh would refuse, and say which ones.
///
/// zsh expands every word before the program starts, and an unquoted glob that names no file ABORTS
/// the whole line — `zsh:1: no matches found: --include=*.rs`, exit before `grep` runs. bash hands
/// the same word to the program verbatim and it works, which is why the identical command fails
/// five times as often here.
///
/// Narrow on purpose: a quote CHANGES the meaning of a word that carries `$var`, `$(...)`, a
/// backtick, `~`, a brace list or a bracket class, and a silent change of a line that works today is
/// worse than zsh's loud error. So only a `-name=value` word is touched, with a value of plain
/// characters and globs alone, that matches no file, and only in a line the scanner can follow
/// whole (see [`line_is_plain`]). Everything else is returned byte for byte.
#[must_use]
fn quote_unmatched_globs(command: &str, cwd: &Path, shell: &str) -> Option<(String, Vec<String>)> {
    if !is_zsh(shell) || !line_is_plain(command) {
        return None;
    }
    // What the shell would expand against, read once and only when a word asks.
    let mut candidates: Option<Vec<String>> = None;
    let mut out = String::with_capacity(command.len());
    let mut touched = Vec::new();
    let mut word = String::new();
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // Quoting is copied through untouched — a quoted run disqualifies its own word below,
            // since `'` and `\` are not value characters. OUTSIDE a quote a backslash escapes the
            // next character, because `--include=\*.rs` is a different word from `--include=*.rs`.
            '\'' | '"' | '\\' => {
                word.push(c);
                if c == '\\' {
                    if let Some(escaped) = chars.next() {
                        word.push(escaped);
                    }
                    continue;
                }
                // Only a DOUBLE quote knows an escape; in single quotes a backslash is an ordinary
                // byte. Reading it as an escape there swallows the closing quote and pairs the scan
                // with the wrong one, so `echo 'a\' --x=*.rs` looks like a quoted word beyond its
                // end — zsh prints `a\ --x=*.rs`, and the flag is genuinely outside.
                let escapes = c == '"';
                let mut closed = false;
                while let Some(n) = chars.next() {
                    word.push(n);
                    if escapes && n == '\\' {
                        if let Some(escaped) = chars.next() {
                            word.push(escaped);
                        }
                    } else if n == c {
                        closed = true;
                        break;
                    }
                }
                // An unclosed quote only closes at the end of the line, so every later word is
                // judged on a line the scanner has not truly seen: touch nothing at all.
                if !closed {
                    return None;
                }
            }
            ' ' | '\t' | '\r' | '\n' | '|' | '&' | ';' | '<' | '>' | '(' | ')' => {
                flush_glob_word(&mut out, &mut touched, &mut word, cwd, &mut candidates);
                out.push(c);
            }
            _ => word.push(c),
        }
    }
    flush_glob_word(&mut out, &mut touched, &mut word, cwd, &mut candidates);
    (!touched.is_empty()).then_some((out, touched))
}

/// Copy one finished word through, quoted when [`needs_quoting`] says so.
fn flush_glob_word(
    out: &mut String,
    touched: &mut Vec<String>,
    word: &mut String,
    cwd: &Path,
    candidates: &mut Option<Vec<String>>,
) {
    if !word.is_empty() {
        if needs_quoting(word, cwd, candidates) {
            out.push_str(&shell_quote(word));
            touched.push(word.clone());
        } else {
            out.push_str(word);
        }
    }
    word.clear();
}

/// A value character: plain by construction, plus the two glob metacharacters. Anything else — `\`
/// `$` a backtick `~` `{` `}` `[` `]` `(` `)` or any quote — means a quote could change the word.
fn narrow_value_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-' | '*' | '?')
}

/// Whether a line can be judged whole at all.
///
/// A heredoc body is not shell at all, so a rewrite inside one would land in the file's own text —
/// the worst case. `[[ … ]]` and `case` turn a glob into a LITERAL pattern, so quoting there flips
/// the test. A `#` that starts a word opens a comment, where an apostrophe derails the scan.
fn line_is_plain(command: &str) -> bool {
    if command.contains("<<") || command.contains("[[") || command.contains("case ") {
        return false;
    }
    // `$'\''` is a third quoting form: it DOES know escapes, like a double quote, so the byte
    // rules above hold only by accident there. Left alone rather than given a fourth branch.
    if command.contains("$'") {
        return false;
    }
    !command.char_indices().any(|(at, c)| {
        c == '#' && (at == 0 || (command.as_bytes()[at - 1] as char).is_ascii_whitespace())
    })
}

/// Whether this one word wants quoting: `-name=value` with a plain value that carries a glob, and
/// no entry in `cwd` its pattern would match.
fn needs_quoting(word: &str, cwd: &Path, candidates: &mut Option<Vec<String>>) -> bool {
    let Some(rest) = word.strip_prefix('-') else {
        return false;
    };
    let Some((name, value)) = rest.split_once('=') else {
        return false;
    };
    if name.is_empty() || value.is_empty() {
        return false;
    }
    if !value.chars().all(narrow_value_char) || !value.contains(['*', '?']) {
        return false;
    }
    let list = candidates.get_or_insert_with(|| shell_candidates(cwd));
    !list
        .iter()
        .any(|entry| crate::debug_sink::glob_match(word, entry))
}

/// Every name this directory could expand against, one level deep.
fn shell_candidates(cwd: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(cwd) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Ok(children) = std::fs::read_dir(entry.path()) {
                for child in children.flatten() {
                    if let Ok(child_name) = child.file_name().into_string() {
                        out.push(format!("{name}/{child_name}"));
                    }
                }
            }
        }
        out.push(name);
    }
    out
}

/// A word as the shell would take it literally: single quotes, or doubles when it holds one.
fn shell_quote(word: &str) -> String {
    if word.contains('\'') {
        format!("\"{}\"", word.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{word}'")
    }
}

/// The sentence a call carries when words were quoted for it.
fn glob_note(words: &[String]) -> String {
    format!(
        "(#986) zsh would have refused this line: no file matches {}, so it aborts before the \
         program starts. Quoted for you — a word that DOES match keeps the shell's expansion.",
        words
            .iter()
            .map(|word| format!("`{word}`"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// #396: the process GROUPS of live shell children, so an exit path can take their descendants
/// with them. The operator's ^D hung because a background agent's shell had started a command
/// that inherited the stdout pipe and outlived the shell: the drain below waited on that pipe
/// with no bound, and the runtime could not join the worker.
#[cfg(unix)]
fn live_groups() -> &'static Mutex<std::collections::BTreeSet<u32>> {
    static LIVE: OnceLock<Mutex<std::collections::BTreeSet<u32>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()))
}

/// #689: the spawn/exit gate. A shell is RUNNING from `spawn()` but only visible to the exit path
/// once `child.id()` -> `live_groups().insert()` has run, and the parent can be descheduled between
/// the two: a `^D` landing in that window snapshots a table without the shell, kills nothing, and
/// leaves the shell running past Jack. Every spawn holds this gate from `spawn()` to the `insert`,
/// and [`kill_live_children`] takes it BEFORE it snapshots, so the snapshot can never miss a shell
/// that already exists. Only the fork-and-insert is covered — never the child's own run.
///
/// Lock order is spawn-gate then `live_groups`, on BOTH sides, so the two cannot deadlock.
#[cfg(unix)]
pub(crate) fn spawn_gate() -> &'static Mutex<()> {
    static GATE: OnceLock<Mutex<()>> = OnceLock::new();
    GATE.get_or_init(|| Mutex::new(()))
}

/// SIGKILL a shell's whole process group (the group id IS the shell's pid, see the `process_group`
/// call at spawn). Best-effort: an already-reaped group is not an error.
#[cfg(unix)]
fn kill_group(pid: u32) {
    // SAFETY: `kill` takes plain integers; a negative pid addresses the group. ESRCH on an exited
    // group is expected and ignored — this is a kill, not a probe.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

/// #446: whether any member of `group` is still RUNNING. A descendant that has been killed but not
/// yet reaped is a zombie: its exit path has already closed its pipe descriptors (so the drain's
/// EOF arrived), but `/proc` still lists it. That state is "gone" for this call's purpose, which is
/// why the Linux arm reads the process state instead of merely asking whether the group exists.
#[cfg(target_os = "linux")]
fn group_has_live_member(group: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue; // exited between the listing and the read
        };
        // `pid (comm) state ppid pgrp ...` — `comm` may itself contain spaces and parens, so the
        // fields are read after the LAST `)`.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let Some(state) = fields.next() else { continue };
        let _ppid = fields.next();
        let Some(pgrp) = fields.next().and_then(|f| f.parse::<u32>().ok()) else {
            continue;
        };
        if pgrp == group && !matches!(state, "Z" | "X") {
            return true;
        }
    }
    false
}

/// #446: the same question without `/proc`. A killed, unreaped descendant still answers `kill(0)`;
/// only a fully reaped group answers ESRCH, which is the "gone" the non-Linux test already uses.
#[cfg(all(unix, not(target_os = "linux")))]
fn group_has_live_member(group: u32) -> bool {
    // SAFETY: signal 0 only probes existence.
    let rc = unsafe { libc::kill(-(group as libc::pid_t), 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// #446: wait until a SIGKILLed group has no running member. `kill(2)` returns as soon as the
/// signal is QUEUED — the target runs its exit path the next time it is scheduled — so a call that
/// returned at the kill could still be observed with the descendant running. Bounded: a member
/// stuck in uninterruptible sleep must not pin the tool call.
#[cfg(unix)]
fn wait_for_group_exit(group: u32) {
    let deadline = Instant::now() + GROUP_EXIT_WAIT;
    while group_has_live_member(group) {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Whether this process confines its shell children (#428), resolved from the environment.
///
/// `Bash` resolves [`Confinement`] when it is constructed; a tool that also starts a shell
/// (`Monitor`, #431) asks the same question here rather than re-reading `JACK_SANDBOX` itself, so
/// the two can never disagree about what this session runs under.
#[must_use]
pub fn confinement_from_process() -> bool {
    Confinement::from_process().is_on()
}

/// #1064: how long a TERM is given before the KILL.
#[cfg(unix)]
const END_COMMAND_GRACE: Duration = Duration::from_millis(300);

/// #1064: how long the look after the KILL is given before what is left is reported.
#[cfg(unix)]
const END_COMMAND_BOUND: Duration = Duration::from_secs(2);

/// #1064: the longest ONE press can take to say what it left — the TERM grace plus the look's bound.
///
/// The groups are ended side by side, not one after the other, so several commands do NOT add up:
/// this is a bound on the whole press, which is exactly what a request waiting for the press's facts
/// has to budget. A request that passes it must speak what is known and say Jack is still ending the
/// rest — never that nothing is running.
#[cfg(unix)]
#[must_use]
pub fn end_command_max() -> Duration {
    END_COMMAND_GRACE + END_COMMAND_BOUND
}

/// #1064: Windows has no group to walk and no grace to give.
#[cfg(not(unix))]
#[must_use]
pub fn end_command_max() -> Duration {
    Duration::ZERO
}

/// #1064: how often the bounded look polls. 50 ms: a pass over a laptop's process table is a few
/// milliseconds, and a tighter poll spends the CPU for no earlier answer.
#[cfg(unix)]
const END_COMMAND_POLL: Duration = Duration::from_millis(50);

/// #1064: the session a pid belongs to, from `/proc`.
#[cfg(target_os = "linux")]
fn session_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    let _ppid = fields.next()?;
    let _pgrp = fields.next()?;
    fields.next()?.parse::<u32>().ok()
}

/// #1064: the session a pid belongs to, from `getpid`-side `getsid(2)` (no `/proc` on macOS).
#[cfg(all(unix, not(target_os = "linux")))]
fn session_of(pid: u32) -> Option<u32> {
    // SAFETY: `getsid` only reads; `-1` is the error case.
    let sid = unsafe { libc::getsid(pid as libc::pid_t) };
    (sid != -1).then_some(sid as u32)
}

/// #1064: every pid in the session `sid`, zombies excluded — a killed, unreaped member has already
/// closed its descriptors and is gone for this purpose.
///
/// The stat line is read ONCE per pid: the state and the session come from the same bytes, and a
/// second read per pid doubles the cost of a pass over a laptop's whole process table.
#[cfg(target_os = "linux")]
fn session_members(sid: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some((_, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let Some(state) = fields.next() else { continue };
        if matches!(state, "Z" | "X") {
            continue;
        }
        let _ppid = fields.next();
        let _pgrp = fields.next();
        if fields.next().and_then(|field| field.parse::<u32>().ok()) == Some(sid) {
            out.push(pid);
        }
    }
    out
}

/// #1064: the same list through `ps`, for the platforms without `/proc`.
///
/// `ps -o sess=` is NOT usable for it: on macOS it prints 0 for every process (measured on 15.5), so
/// a list read that way is EMPTY — `owns_its_session` then said "yes" while no member was ever
/// signalled, and the whole stop became a no-op on a Mac. `getsid(2)` does answer there, so only
/// the pid list and the state come from `ps` and the session is asked per pid.
#[cfg(all(unix, not(target_os = "linux")))]
fn session_members(sid: u32) -> Vec<u32> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,stat="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: u32 = fields.next()?.parse().ok()?;
            let state = fields.next().unwrap_or("");
            (!state.starts_with('Z') && session_of(pid) == Some(sid)).then_some(pid)
        })
        .collect()
}

/// #1064: a pid's command line, flattened, for naming a survivor in the report.
fn command_of(pid: u32) -> String {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw).replace('\0', " ");
        let text = text.trim();
        if !text.is_empty() {
            return text.chars().take(200).collect();
        }
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output();
    out.ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(200).collect())
        .unwrap_or_else(|| format!("pid {pid}"))
}

/// #1064: the start time of a process, as the OS reports it, or `None` if it is gone.
///
/// Remembered at the SPAWN (see [`track_group`]) and compared before a session is walked under a
/// pid: a recycled pid would otherwise hand `owns_its_session` a stranger's session, and the walk
/// would signal whatever has since taken the number. Only the leader's own identity answers for the
/// session being the command's.
#[cfg(target_os = "linux")]
fn start_stamp(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (comm) state ppid pgrp session … starttime(22) …` — counted from the LAST `)` because
    // `comm` may itself hold spaces and brackets: starttime is field 22, i.e. index 19 from there.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// #1064: the same on macOS, where the start time is the `lstart` text.
#[cfg(all(unix, not(target_os = "linux")))]
fn start_stamp(pid: u32) -> Option<u64> {
    let out = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return None;
    }
    // Folded to a number so the table stays one type; the text itself is not compared, the value a
    // ps prints for the same process is stable, which is the only property needed.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some(hash)
}

#[cfg(not(unix))]
fn start_stamp(_pid: u32) -> Option<u64> {
    None
}

/// #1064: the start stamps of the leaders still alive, keyed by their pid — which is their group.
#[cfg(unix)]
fn leader_stamps() -> &'static Mutex<std::collections::HashMap<u32, u64>> {
    static STAMPS: OnceLock<Mutex<std::collections::HashMap<u32, u64>>> = OnceLock::new();
    STAMPS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// #1064: remember a leader's start stamp, taken at the spawn. Best-effort: a process already gone
/// leaves no stamp, and the session is then simply not walked under it.
#[cfg(unix)]
fn remember_stamp(pid: u32) {
    let Some(stamp) = start_stamp(pid) else {
        return;
    };
    leader_stamps()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(pid, stamp);
}

/// #1064: overwrite a leader's stamp, so a test can stand a foreign process in for a reused pid.
#[cfg(all(unix, test))]
pub fn plant_stamp(pid: u32, stamp: u64) {
    leader_stamps()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(pid, stamp);
}

/// #1064: whether the leader still standing under `pid` is the one this process started.
///
/// A stamp that was never taken (an older spawn, a process already gone when it was asked for) is
/// not a mismatch — it must behave exactly as before. A stamp that DIFFERS is: the number has been
/// recycled, so nothing here may be trusted about the session.
#[cfg(unix)]
fn stamp_matches(pid: u32) -> bool {
    let recorded = leader_stamps()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&pid)
        .copied();
    let Some(recorded) = recorded else {
        return true;
    };
    match start_stamp(pid) {
        // A DIFFERENT stamp is a recycled number: nothing here may be trusted about the session.
        Some(current) => current == recorded,
        // The process is gone. Its session outlives it and the walk is exactly what the drain paths
        // need there, so a vanished leader is not a mismatch — it is the ordinary end.
        None => true,
    }
}

/// #1064: may `leader`'s SESSION be signalled, or is it Jack's own?
///
/// A shell spawned through [`apply_own_session`] is a session leader: its sid IS its pid, and it
/// differs from Jack's. Only then is "the command" the same thing as "the session".
///
/// The check is not cosmetic. A child started with `process_group(0)` ALONE sits in Jack's own
/// session, so signalling "its session" would end Jack, the operator's terminal and every helper.
/// The session id is re-read here, right before the signals, because a recycled pid can carry
/// either shape.
#[cfg(unix)]
fn owns_its_session(leader: u32) -> bool {
    let mine = session_of(std::process::id()).unwrap_or(0);
    if leader == mine {
        return false;
    }
    // #1064 security: the number must still be OUR leader. A recycled pid answers for a stranger's
    // session, and walking it would signal whatever has since taken the number. A mismatch falls
    // back to the group alone, which is exactly as harmless as before this branch.
    if !stamp_matches(leader) {
        return false;
    }
    match session_of(leader) {
        Some(sid) => sid == leader && sid != mine,
        // The leader is already reaped, but its SESSION outlives it: the session table only
        // answers for `leader` if that was the session id, so a member proves it. This is the
        // drain paths (the child has been waited for) and the pipe holder (it exited).
        None => !session_members(leader).is_empty(),
    }
}

/// #1064: end the WHOLE command a shell started — every process of its session, not only its group.
///
/// GNU `timeout` calls `setpgid(0, 0)` unless `--foreground`, so it and everything under it are in a
/// process group of their own INSIDE the command's session. The kill used to address the group it
/// started, which is the shell's, so `timeout 600 python3 …` was never signalled: the shell died, the
/// work under it ran on past the call, and the lead was told "nothing is running". An interactive
/// `bash -i`, `script` or any job-control shell has the same shape.
///
/// Signalling the session's GROUPS instead reaches all of it, whatever group a child moved itself
/// into. TERM first so a command can shut down, a short grace, then KILL, then a bounded look — a
/// member stuck in uninterruptible sleep must not pin the call.
///
/// Returns what is STILL RUNNING: the report says so rather than claiming everything ended. A
/// process that made itself a new SESSION (a `setsid`ing daemon) is out of reach here by design and
/// is left alone, exactly as before.
///
/// A child that is not a session leader of its own is walked by its descendants instead — see
/// [`owns_its_session`].
#[cfg(unix)]
pub(crate) fn end_command(leader: u32) -> Vec<(u32, String)> {
    end_command_with(leader, END_COMMAND_GRACE)
}

/// #1064: whether `pid` is still a live (non-zombie) process, for a survivor list read a moment
/// after the press, when the press's own `KILL` has landed and the entry may now be stale.
#[cfg(target_os = "linux")]
pub fn still_alive(pid: u32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    !matches!(rest.split_whitespace().next(), Some("Z" | "X") | None)
}

/// #1064: the same liveness through `kill(pid, 0)`, for the platforms without `/proc`.
#[cfg(all(unix, not(target_os = "linux")))]
pub fn still_alive(pid: u32) -> bool {
    // SAFETY: signal 0 sends nothing; `EPERM` still means the process exists.
    let refused = unsafe { libc::kill(pid as libc::pid_t, 0) } == -1;
    !refused || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub fn still_alive(_pid: u32) -> bool {
    false
}

/// #1064: SIGKILL the whole command at once, for a caller that cannot wait (`Esc`, session end).
///
/// `finished` says the child was already WAITED FOR, i.e. this is a NORMAL end: one syscall on the
/// group and nothing else, exactly as before this branch. A straggler left under `timeout … &` after
/// a normal end is therefore left where it is — the walk below would have found it in the session,
/// but a normal end must not pay a pass over the process table for it.
///
/// Everything else — a cancel, `kill_now`, a guard dropped over an unfinished call — always walks,
/// because those are exactly the cases where `timeout`'s `setpgid` moved the work out of the group.
#[cfg(unix)]
pub(crate) fn kill_command(leader: u32, finished: bool) {
    // SAFETY: a plain group `kill(2)`; a stale pgid is a harmless `ESRCH`.
    unsafe {
        libc::kill(-(leader as libc::pid_t), libc::SIGKILL);
    }
    if !finished {
        let _ = end_command_with(leader, Duration::ZERO);
    }
}

/// #1064 security: ONE snapshot of the process table, shared by every group of a sweep.
///
/// The sweeps used to walk the table once PER GROUP and wait out a grace and a bound per group, so
/// ctrl+D over three stubborn shells took seconds and added up, Esc stopped being instant, and the
/// lead's request — which waits for the press — waited for all of it. Read once per round and handed
/// to every group, so the cost is the number of ROUNDS and no longer the number of commands.
#[cfg(unix)]
struct TablePass {
    /// pid -> (state, ppid, session), the four facts a walk needs.
    rows: std::collections::HashMap<u32, (char, u32, u32)>,
}

#[cfg(target_os = "linux")]
impl TablePass {
    fn take() -> Self {
        let mut rows = std::collections::HashMap::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Self { rows };
        };
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            // `pid (comm) state ppid pgrp session …` — fields counted from the LAST `)`, because
            // `comm` may itself hold spaces and brackets.
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let Some(state) = fields.next().and_then(|s| s.chars().next()) else {
                continue;
            };
            let ppid = fields.next().and_then(|f| f.parse().ok());
            let _pgrp = fields.next();
            let sid = fields.next().and_then(|f| f.parse().ok());
            if let (Some(ppid), Some(sid)) = (ppid, sid) {
                rows.insert(pid, (state, ppid, sid));
            }
        }
        Self { rows }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
impl TablePass {
    fn take() -> Self {
        let mut rows = std::collections::HashMap::new();
        // The pid list and the state come from ONE `ps`; `sess` is useless on macOS (0 for every
        // process), so the session is asked per pid with `getsid`.
        let Ok(out) = std::process::Command::new("ps")
            .args(["-A", "-o", "pid=,stat=,ppid="])
            .output()
        else {
            return Self { rows };
        };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let mut fields = line.split_whitespace();
            let Some(pid) = fields.next().and_then(|f| f.parse::<u32>().ok()) else {
                continue;
            };
            let Some(state) = fields.next().and_then(|s| s.chars().next()) else {
                continue;
            };
            let Some(ppid) = fields.next().and_then(|f| f.parse().ok()) else {
                continue;
            };
            if let Some(sid) = session_of(pid) {
                rows.insert(pid, (state, ppid, sid));
            }
        }
        Self { rows }
    }
}

#[cfg(unix)]
impl TablePass {
    fn live(&self, pid: u32) -> bool {
        matches!(self.rows.get(&pid), Some((state, _, _)) if !matches!(state, 'Z' | 'X'))
    }

    /// The pids still under `leader` this pass: its whole session when it owns one, else its
    /// descendants. Same rule as [`live_pids_of`], on the pass instead of the table.
    fn members(&self, leader: u32) -> Vec<u32> {
        let me = std::process::id();
        if owns_its_session(leader) {
            let mut out: Vec<u32> = self
                .rows
                .iter()
                .filter(|(pid, row)| row.2 == leader && **pid != me && !matches!(row.0, 'Z' | 'X'))
                .map(|(pid, _)| *pid)
                .collect();
            out.sort_unstable();
            return out;
        }
        // Descendants, walked one level at a time from the parent links of this pass.
        let mut out = Vec::new();
        let mut frontier = vec![leader];
        while let Some(current) = frontier.pop() {
            for (pid, (state, ppid, _)) in &self.rows {
                if *ppid == current && !matches!(state, 'Z' | 'X') && !out.contains(pid) {
                    out.push(*pid);
                    frontier.push(*pid);
                }
            }
        }
        out.retain(|pid| *pid != me && self.live(*pid));
        out
    }

    fn any_left(&self, leaders: &[u32]) -> bool {
        leaders
            .iter()
            .any(|leader| self.live(*leader) || !self.members(*leader).is_empty())
    }
}

/// #1064: end WHOLE commands, all of them at the same time — TERM to every group, ONE grace, KILL to
/// every group still there, ONE bound, one table pass per round.
///
/// This is the batched form the sweeps need: `ctrl+D` and `Esc` reach many commands at once and must
/// not pay each one's grace in turn, and the lead's request waits for a press, so a press that adds
/// up per command is a press the request waits out.
#[cfg(unix)]
fn kill_groups(leaders: &[u32], grace: Duration) -> Vec<(u32, String)> {
    let signal_group = |leader: u32, sig: libc::c_int| {
        // SAFETY: a plain group `kill(2)`; a stale pgid is a harmless `ESRCH`.
        unsafe {
            libc::kill(-(leader as libc::pid_t), sig);
        }
    };
    let signal_members = |pass: &TablePass, sig: libc::c_int| {
        for leader in leaders {
            for pid in pass.members(*leader) {
                // SAFETY: plain `kill(2)` calls on pids this pass just listed; a pid gone since is
                // a harmless `ESRCH`.
                unsafe {
                    libc::kill(pid as libc::pid_t, sig);
                }
            }
        }
    };

    // The GROUP first, always: one syscall, instant, and it reaches the ordinary case outright.
    for leader in leaders {
        signal_group(*leader, libc::SIGTERM);
    }
    let mut pass = TablePass::take();
    signal_members(&pass, libc::SIGTERM);

    let deadline = Instant::now() + grace;
    while Instant::now() < deadline && pass.any_left(leaders) {
        std::thread::sleep(END_COMMAND_POLL);
        pass = TablePass::take();
    }
    if pass.any_left(leaders) {
        let deadline = Instant::now() + END_COMMAND_BOUND;
        loop {
            // KILL EVERY round, not once: a child forked between the pass and the signal survives a
            // single KILL, and re-signalling each round is the whole point of looking again.
            for leader in leaders {
                signal_group(*leader, libc::SIGKILL);
            }
            signal_members(&pass, libc::SIGKILL);
            if !pass.any_left(leaders) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(END_COMMAND_POLL);
            pass = TablePass::take();
        }
    }
    // The command line is read ONCE per survivor, here — never in a poll.
    let last = TablePass::take();
    let mut left = Vec::new();
    for leader in leaders {
        for pid in last.members(*leader) {
            left.push((pid, command_of(pid)));
        }
    }
    left
}

/// #1064: [`kill_groups`] for one command, under the same TERM grace.
#[cfg(unix)]
fn end_command_with(leader: u32, grace: Duration) -> Vec<(u32, String)> {
    kill_groups(&[leader], grace)
}

/// #1078 point 3: how long a group ended through the GUARD path may be held back so its neighbours
/// can share the wave.
///
/// The press already batches ([`kill_foreground_children`]); the guard path did not, and it ends a
/// group at a time, so N drops cost N × 2.3 s. A drop cannot know its neighbours, so a leader that
/// arrives here is queued instead and the LAST arrival of the burst runs one [`kill_groups`] over
/// all of them and one grace. The wait is per row's own drop, never per command's grace.
///
/// 20 ms: well inside the 2.3 s a press may take, and long enough to gather the siblings a turn
/// cancellation drops in one go (they are dropped by the same loop, microseconds apart).
#[cfg(unix)]
const DROP_COALESCE: Duration = Duration::from_millis(20);

/// #1078 point 3: the leaders queued for the next wave, and the countdown that closes it.
#[cfg(unix)]
fn drop_queue() -> &'static Mutex<Vec<u32>> {
    static QUEUE: OnceLock<Mutex<Vec<u32>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

/// #1078 point 3: end ONE group through the shared wave — the guard's `Drop` and `kill_now` path.
///
/// The GRACE is paid once for the whole wave rather than once per command: a cancel that drops
/// three survivors ends them side by side, which is the whole point (security's third point).
///
/// The DROP does not wait for the wave. Callers drop their guards one after the other in a loop, so
/// a drop that blocked until its own wave finished would have nothing left to batch with — the
/// second would arrive after the first returned, and three commands would cost three graces again.
/// The gather therefore runs on its own thread: the drop enqueues and returns at once, and the
/// runner takes everything that landed inside [`DROP_COALESCE`] and ends it in one wave.
///
/// A leader arriving while a wave is running is not lost: it stays queued and the runner takes the
/// queue again after its own wave, so a long burst drains instead of dropping rows.
#[cfg(unix)]
fn end_group_batched(leader: u32) {
    let first = {
        let mut queue = drop_queue()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.push(leader);
        queue.len() == 1
    };
    // Someone else is already running the wave and will see this entry on its next turn.
    if !first {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(DROP_COALESCE);
        let wave: Vec<u32> = std::mem::take(
            &mut *drop_queue()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if wave.is_empty() {
            return;
        }
        kill_groups(&wave, END_COMMAND_GRACE);
    });
}

/// #1064: no process group to walk on Windows, so nothing is named as left behind.
#[cfg(not(unix))]
pub(crate) fn end_command(_leader: u32) -> Vec<(u32, String)> {
    Vec::new()
}

/// #1064: the STILL RUNNING clause for a cancel result, empty when everything is gone.
///
/// The sentence must not claim an end the machine contradicts. Whatever survived the bounded KILL
/// is named with its command, so "cancelled" is followed by what is in fact still there.
fn still_running_line(left: &[(u32, String)]) -> String {
    if left.is_empty() {
        return String::new();
    }
    let mut names: Vec<String> = left
        .iter()
        .map(|(pid, command)| format!("{command} (pid {pid})"))
        .collect();
    names.sort();
    format!(" — STILL RUNNING: {}", names.join(", "))
}

/// Register a just-spawned shell's process group as live (#396).
///
/// The group id IS the shell's pid, because every spawn here calls `process_group(0)`. A shell
/// started OUTSIDE `Bash::run` (a `Monitor` script, #431) must join the same table, or the exit
/// path's [`kill_live_children`] would leave it running past Jack.
#[cfg(unix)]
pub(crate) fn track_group(pid: u32) {
    live_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(pid);
    // #1064 security: the leader's identity, taken while the number is certainly ours. Every later
    // session walk is only trusted while this still matches (see `owns_its_session`).
    remember_stamp(pid);
}

/// Forget a shell's process group once it has been reaped.
///
/// Without this the table only ever grows, and [`kill_live_children`] would report a group it can
/// no longer signal as live.
#[cfg(unix)]
pub(crate) fn untrack_group_of(pid: u32) {
    live_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&pid);
    // #1078 point 4: the stamp table was never pruned, so it grew by one entry per command ever
    // spawned and kept a pid that a LATER command could reuse. This is the one place that already
    // knows the group is finished (the same call removes it from the live table), so it goes here
    // too — after this the pid carries no claim at all, which is what "untracked" has to mean.
    //
    // `stamp_matches` treats a MISSING stamp as "no mismatch", so pruning cannot break a walk that
    // still needs to happen: `untrack_group_of` runs after the child is reaped, and a group dropped
    // from the table is not walked again.
    leader_stamps()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&pid);
}

/// Take a shell's whole process group down (a timeout, or a caller's own kill).
///
/// The public face of [`kill_group`] for a shell that `Bash` itself did not spawn (#431): a
/// monitored script gets its own group at spawn, so its descendants go with it.
#[cfg(unix)]
pub(crate) fn kill_group_of(pid: u32) {
    kill_group(pid);
}

/// #914: own a spawned shell's process group for as long as some owner lives.
///
/// The scope exit path (#396/`kill_live_children`) only runs when the WHOLE process exits, and a
/// watch's own cap is a timer that may never fire — so a `Monitor` armed with a one-second cap in a
/// test, or a session that crashes, left `while :; do sleep 0.2; done` running as a pgrp of its own
/// with `ppid 1`, holding whatever file descriptors it inherited (a shared `flock` held a build
/// lock for 61 minutes that way).
///
/// A guard is the fix generalised to every owner: the caller drops it when the thing that started
/// the child ends — the monitor's sampler thread, the tool, the runtime — and its [`Drop`] SIGKILLs
/// the whole group, so no timer and no exit path has to be reached first.
///
/// [`Self::disarm`] is for the one owner that outlives the call on purpose: the group is already in
/// the live table, so the session exit path still takes it down and the guard's kill would only
/// duplicate it.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct GroupGuard {
    group: u32,
    armed: std::sync::atomic::AtomicBool,
    /// #1064: the child was WAITED FOR, so the group may be probed and the session walk skipped when
    /// it is empty. Only an end may set it; a cancel or a drop before the end must walk regardless,
    /// because a `setpgid`ing `timeout` empties the group while its work lives on in the session.
    finished: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl GroupGuard {
    /// Take ownership of `group` (the shell's pid, which `apply_own_session` made the group id).
    #[must_use]
    pub(crate) fn new(group: u32) -> Self {
        Self {
            group,
            armed: std::sync::atomic::AtomicBool::new(true),
            finished: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// #1064: the child has been waited for — its end is a normal one, and an empty group is then
    /// evidence of nothing left rather than of work that moved out of the group.
    pub(crate) fn mark_finished(&self) {
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Stop owning the group without killing it — the exit path keeps the child instead.
    pub(crate) fn disarm(&self) {
        self.armed
            .store(false, std::sync::atomic::Ordering::Release);
    }

    /// Take the group down now, leashed or not. Idempotent with [`Drop`].
    ///
    /// Always the walk: a caller reaching for this has not waited for the child, so the group's own
    /// emptiness says nothing about the session.
    pub(crate) fn kill_now(&self) {
        end_group_batched(self.group);
    }
}

#[cfg(unix)]
impl Drop for GroupGuard {
    fn drop(&mut self) {
        if !self.armed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        // #1078 point 3: a NORMAL end keeps the old shape — one group syscall, no walk, no wave.
        if self.finished.load(std::sync::atomic::Ordering::Acquire) {
            kill_group(self.group);
            return;
        }
        end_group_batched(self.group);
    }
}

/// The non-unix shape: no process group to address, so every method is a no-op.
///
/// Kept concrete rather than `cfg`'d at each use site, so callers that only want ownership read the
/// same on both targets.
#[cfg(not(unix))]
#[derive(Debug)]
pub(crate) struct GroupGuard;

#[cfg(not(unix))]
impl GroupGuard {
    #[must_use]
    pub(crate) fn new(_group: u32) -> Self {
        Self
    }

    pub(crate) fn mark_finished(&self) {}

    pub(crate) fn disarm(&self) {}

    pub(crate) fn kill_now(&self) {}
}

/// #396: kill every live shell group. Called by the CLI exit path so no command a background
/// agent started outlives Jack. Returns how many groups were signalled, and #1064 what each of them
/// still had running afterwards — the caller must be able to say so rather than claim a clean end.
#[cfg(unix)]
pub fn kill_live_children() -> (usize, Vec<(u32, String)>) {
    let pids = live_groups_gated();
    // No grace on the exit path: Jack is going away, a command that wants to shut down cleanly no
    // longer has a moment to do it in. All groups at once, one pass per round.
    let left = kill_groups(&pids, Duration::ZERO);
    (pids.len(), left)
}

/// #689: the live groups, snapshotted under the spawn gate — the read side of the invariant.
///
/// Taken BEFORE the snapshot: a spawn holds the gate from its fork until its group is in the table,
/// so once this holds the lock there is no shell that both exists and is unlisted. Split from
/// [`kill_live_children`] so a test can exercise the ordering without SIGKILLing every other
/// concurrently-running test's shell.
#[cfg(unix)]
fn live_groups_gated() -> Vec<u32> {
    let _gate = spawn_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    live_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .copied()
        .collect()
}

/// The process groups of FOREGROUND `Bash` calls still running (#435).
///
/// Kept apart from [`live_groups`] because the two callers want different scopes. The exit path
/// must take everything down; the keyboard's `Esc` must stop the command the operator is waiting
/// on and nothing else — a `run_in_background` job is detached by design (#371) and a `Monitor`
/// script is meant to outlive the turn that started it.
///
/// Before this, `Esc` reused the exit-path killer and reached it only when a *subagent* had been
/// cancelled, so a plain turn's own long command was never signalled: `run` blocks its thread in a
/// `try_wait` poll, so dropping the tool future could not reach it either, and the command
/// outlived the interrupt (#435).
#[cfg(unix)]
fn foreground_groups() -> &'static Mutex<std::collections::BTreeSet<u32>> {
    static FORE: OnceLock<Mutex<std::collections::BTreeSet<u32>>> = OnceLock::new();
    FORE.get_or_init(|| Mutex::new(std::collections::BTreeSet::new()))
}

/// The caller of a foreground command: the agent's display name and the row id its run registered.
///
/// #1098: both, because they are different strings and the press needs the SECOND — it looks its
/// snapshot up by `entry.id`, a uuid, while `--debug` prints `agent=subagent-N`.
type Caller = (String, String);

/// One foreground entry as it is stored: its command, when it started, and its caller.
#[cfg(unix)]
type ForegroundNow = (String, Instant, Option<Caller>);

/// The table of them, by process group. Aliased because the nested type is past clippy's
/// `type_complexity` limit once the caller is a pair.
#[cfg(unix)]
type ForegroundTable = std::collections::BTreeMap<u32, ForegroundNow>;

/// #1044 point 1: what a FOREGROUND call is — its command, when it started, and #1098 the agent
/// whose call it is — so the stop sentence can name the command the key ended, and the press can
/// tell a helper's own command (which already has a row) from the lead's (which has none).
///
/// The group table holds pids and nothing else, so a press could say only that `1 shell process
/// group` died. The command is the whole point: "1 shell process group(s)" is exactly the figure
/// the lead could already get wrong. Keyed by the same group id and written at the same two points
/// as [`foreground_groups`], so the two tables cannot disagree about what is running.
///
/// #1098: the third field is the CALLER. A helper runs inside Jack, so its shell's parent is Jack
/// and the `/proc` parent group is Jack's — which stands in no `agent` wait — so the parent-based
/// pairing never matched and the helper's command was listed a second time beside its own row.
/// The caller is known where the call starts and needs no process tree at all.
#[cfg(unix)]
fn foreground_what() -> &'static Mutex<ForegroundTable> {
    static WHAT: OnceLock<Mutex<ForegroundTable>> = OnceLock::new();
    WHAT.get_or_init(|| Mutex::new(std::collections::BTreeMap::new()))
}

/// #1044 point 1: the FOREGROUND commands still running, oldest first, as
/// `(group, command, secs, caller)`.
///
/// Read before the press's kill. Empty on a platform without process groups. #1098: `caller` is the
/// id of the agent whose call this is, or `None` for the lead's own — the lead fills no row, so its
/// command must always be an entry of its own.
#[cfg(unix)]
#[must_use]
pub fn live_foreground() -> Vec<(u32, String, u64, Option<Caller>)> {
    foreground_what()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(group, (command, started, caller))| {
            (
                *group,
                command.clone(),
                started.elapsed().as_secs(),
                caller.clone(),
            )
        })
        .collect()
}

/// #1044 point 1: stand in for a running FOREGROUND command, in both tables the real paths write.
///
/// A test cannot easily hold a `Bash` call open, and the press reads these two tables rather than
/// the registry. Written together, on the same rule as the two writes in the call path, so a test
/// can never set up a group without its command.
#[cfg(unix)]
#[doc(hidden)]
pub fn track_foreground(group: u32, command: &str) {
    track_foreground_by(group, command, None, None);
}

/// #1098: the same, for a command that belongs to a NAMED caller (a helper's own `Bash` call).
///
/// The press skips this group when that caller has a row in its snapshot, so one helper's one
/// command is one entry — its row — and never a second copy beside it.
///
/// #1098: `agent` is the display name and `row` the REGISTRY ENTRY id, which is what the press
/// matches its snapshot against. Passing only the name is the shape that looked green and still
/// listed every command twice.
#[cfg(unix)]
#[doc(hidden)]
pub fn track_foreground_by(group: u32, command: &str, agent: Option<&str>, row: Option<&str>) {
    foreground_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(group);
    foreground_what()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            group,
            (
                command.to_string(),
                Instant::now(),
                agent.map(|agent| (agent.to_string(), row.unwrap_or_default().to_string())),
            ),
        );
}

/// #1044 point 1: drop a foreground command planted by [`track_foreground`].
#[cfg(unix)]
#[doc(hidden)]
pub fn forget_foreground(group: u32) {
    foreground_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&group);
    foreground_what()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&group);
}

/// #1044 point 1: a platform without process groups has no foreground command to name here.
#[cfg(not(unix))]
#[must_use]
pub fn live_foreground() -> Vec<(u32, String, u64, Option<String>)> {
    Vec::new()
}

/// #1044 point 1: the process group of the PARENT of a live foreground shell, so the press can tell
/// whose command it is.
///
/// A helper's own `Bash` call gets its own session ([`apply_own_session`]), so the two are never the
/// same group id and the ownership cannot be read off the tables. The parent of the shell is the
/// helper process itself, though, and its group IS the helper's — that is the only fact that puts
/// the command under the helper rather than beside it. `None` when `/proc` cannot be read (or off
/// Linux), which simply leaves the command as a row of its own.
#[cfg(target_os = "linux")]
#[must_use]
pub fn foreground_owner(group: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{group}/stat")).ok()?;
    // The comm field may itself contain spaces and brackets, so the fields after it are counted
    // from the LAST `)` — the parent pid is the first field after that.
    let rest = stat.rsplit_once(')')?.1;
    let ppid: u32 = rest.split_whitespace().next()?.parse().ok()?;
    // SAFETY: `getpgid` is a plain lookup on a pid; a vanished pid answers -1, which is dropped.
    let parent_group = unsafe { libc::getpgid(ppid as libc::pid_t) };
    u32::try_from(parent_group).ok()
}

/// #1044 point 1: no `/proc` to walk, so a foreground command is never attributed to a helper.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub fn foreground_owner(_group: u32) -> Option<u32> {
    None
}

/// #435: SIGKILL every FOREGROUND shell group, returning how many were signalled and #1064 what
/// each still had running afterwards.
///
/// This is the keyboard's stop, not the exit path's: it is scoped to commands a caller is
/// synchronously waiting on, so `Esc` can never silently cancel detached background work.
#[cfg(unix)]
pub fn kill_foreground_children() -> (usize, Vec<(u32, String)>) {
    // #689: the same gate the exit path takes — `Esc` must not miss a just-forked shell either.
    let _gate = spawn_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let pids: Vec<u32> = foreground_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .copied()
        .collect();
    drop(_gate);
    // All the foreground groups at once: `Esc` must stay instant however many commands are running,
    // and the lead's request waits for this press. One TERM grace for all, not one each.
    let left = kill_groups(&pids, END_COMMAND_GRACE);
    (pids.len(), left)
}

/// #435: a process group cannot be addressed on Windows, so there is nothing to signal.
#[cfg(not(unix))]
pub fn kill_foreground_children() -> (usize, Vec<(u32, String)>) {
    (0, Vec::new())
}

/// #431: SIGKILL ONE background shell's whole process group, named by the group id its
/// [`ShellJob`](crate::ShellJob) carried at start. This is the targeted stop behind `TaskStop`:
/// every other job keeps running. Best-effort — an already-reaped group is not an error.
#[cfg(unix)]
pub fn stop_shell_group(group: u32) {
    let _ = end_command(group);
}

/// #431: background jobs are refused where a process group cannot be addressed (Windows), so there
/// is no group to signal.
#[cfg(not(unix))]
pub fn stop_shell_group(_group: u32) {}

/// The next background shell job id for this process (#454).
///
/// Both unix spawn sites — `run_in_background` ([`spawn_background`]) and the #916 budget
/// handover ([`adopt_running`]) — mint their ids from this ONE counter. They used to carry a
/// `static NEXT` each, both starting at 1, so the first handed-over foreground shell and the first
/// background shell were both `shell-1`. The collision then lost the second completion twice over:
/// the durable `ReportLog` keys its consumed sidecar by spawn id (`NotificationChannel::notify`
/// drops a terminal report whose id is already consumed), and the registry's `finish`/lookup
/// by id closes the FIRST matching entry, leaving the duplicate row armed in the footer forever —
/// exactly the #454 report.
///
/// The id also carries the process id: the report log and its consumed sidecar outlive the process
/// (a resumed session reuses the same session id), while `NEXT` restarts at 1 in the new process.
/// Without the pid, a resumed session minted `shell-1` again and the new completion was dropped by
/// the consumed check written for a previous process's `shell-1`.
#[cfg(unix)]
fn next_shell_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "shell-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// #431: how many lines of a background job's output its completion carries. The full text stays
/// in the job's output file; the lead folds the notification again, so this is a bound on the
/// evidence, not on what the user can read.
const BACKGROUND_TAIL_LINES: usize = 120;
/// #431: byte cap on that tail, so one enormous line cannot bloat the fold.
const BACKGROUND_TAIL_BYTES: usize = 8 * 1024;
/// #1037: how much of the head AND of the tail "Output so far" shows. Both ends, because the note
/// is read while the command runs: the head says how it started, the tail says where it has got to,
/// and the log it names carries the rest.
const SO_FAR_BYTES: usize = 4 * 1024;

/// #916: hand a STILL-RUNNING foreground shell to the background supervisor.
///
/// Nothing is signalled: the shell keeps its session and process group, what it has already written
/// is copied into a job capture file, and a reaper thread takes over reaping the child, appending
/// what it writes next, and depositing the completion. The model is told the work continues — the
/// operator's rule that a budget never stops the job.
///
/// The reaper appends to a FILE, not into the in-call channels: the call is returning and takes its
/// readers with it, so both drains are FORWARDED into the capture file rather than read directly.
///
/// The job ends with the shell's `wait`, as a `run_in_background` job does once its own launcher
/// exits, and the group is taken down after [`PIPE_DRAIN_GRACE`] so a descendant holding the pipes
/// cannot keep the drains from ending.
///
/// `Err` gives BACK everything the caller still owns — the child (for the deadline kill) and both
/// drains (for the accumulated-output read after the loop). A failed handover must leave the call
/// exactly as it was, not merely fall through with pieces missing. Only the capture file and its
/// directory can fail, and every one of those steps returns all three rather than dropping them;
/// the reaper thread itself uses the panicking [`std::thread::spawn`], so there is no third
/// failure site to thread them through.
///
/// `cfg(unix)`: adoption reaps a process GROUP and the completion carries a signal number, neither
/// of which exists on Windows — and the single call site is already inside a `cfg(unix)` block, so
/// without this attribute the whole function would be dead code there.
/// #1038: one pipe on its way into a handover: the receiver, and the bytes the call has already
/// collected from it. They travel together because the collected head must reach the log BEFORE the
/// reaper's own drain starts on the receiver, or the history the model was just shown is written a
/// second time. Passing them as two structs rather than four values keeps the argument list within
/// clippy's limit without an `allow`.
#[cfg(unix)]
struct AdoptStream {
    rx: mpsc::Receiver<Vec<u8>>,
    head: Vec<u8>,
}

/// What a failed adoption hands back: the child, both streams, and the error. Named because clippy
/// reads the four-tuple inline as `type_complexity`.
#[cfg(unix)]
type AdoptHandback = (
    std::process::Child,
    AdoptStream,
    AdoptStream,
    std::io::Error,
);

#[cfg(unix)]
fn adopt_running(
    group: u32,
    shells: &std::sync::Arc<dyn crate::BackgroundShells>,
    command: &str,
    description: &str,
    out: AdoptStream,
    err: AdoptStream,
    mut child: std::process::Child,
) -> Result<crate::ShellJob, AdoptHandback> {
    // Every fallible step hands the caller's pieces back, so it can take the deadline path instead.
    // The bound is `io` rather than `err`, which is already the stderr stream.
    macro_rules! step {
        ($fallible:expr) => {
            match $fallible {
                Ok(value) => value,
                Err(io) => return Err((child, out, err, io)),
            }
        };
    }
    step!(std::fs::create_dir_all(shells.output_dir()));
    let job = crate::ShellJob {
        id: next_shell_id(),
        description: description.to_string(),
        command: command.to_string(),
        output_path: shells
            .output_dir()
            .join(format!("shell-{group}-detached.log")),
        process_group: Some(group),
    };
    // #1037: opened before the reaper starts on it, because the call writes the head in first.
    let mut file = step!(std::fs::File::create(&job.output_path));
    // Registered BEFORE the reaper starts, so a completion can never arrive for an untracked job.
    shells.started(&job);
    // #1015: the hand-out, at the one place BOTH promotions pass (the wait budget and the operator
    // standing aside). The result names this log, so the model reads it — and since #996 a session
    // may read exactly what it was handed, so without this the closed gate refuses the very path
    // the sentence sends it to. Recorded after the create, so a path that is not on disk is never
    // admitted. `spawn_background` does the same for the `run_in_background` form.
    crate::ledger::record_handed_out(&crate::ledger::session_handed_out(), &job.output_path);

    // #1037: what the call already collected goes into the log FIRST, out before err, so the
    // history the model was shown a moment ago is in the very file it is now sent to read. Nothing
    // lands twice: the call handed the receivers over, so the reaper's drains start after these.
    let _ = file.write_all(&out.head);
    let _ = file.write_all(&err.head);
    let _ = file.flush();

    let started_at = Instant::now();
    let (id, output_path) = (job.id.clone(), job.output_path.clone());
    let shells = std::sync::Arc::clone(shells);
    let described = description.to_string();
    let ran = command.to_string();
    std::thread::spawn(move || {
        // Both drains FORWARD rather than read: the pipe readers stayed behind in the call. A drain
        // thread ends by dropping its sender, so `Err` here is the normal end of that stream, not a
        // failure. The chunks are written through CLONES of the capture file, so the original
        // handle stays open here and keeps the file alive for the tail read below.
        let mut sinks = Vec::new();
        for (rx, sink) in [(out.rx, file.try_clone()), (err.rx, file.try_clone())] {
            let Ok(mut sink) = sink else { continue };
            sinks.push(std::thread::spawn(move || {
                while let Ok(chunk) = rx.recv() {
                    if sink.write_all(&chunk).is_err() || sink.flush().is_err() {
                        break;
                    }
                }
            }));
        }
        let status = child.wait();
        // The child is reaped, but a descendant can still hold a pipe open — the very reason the
        // in-call drain was bounded. Taking the group down is what lets both drains reach their
        // end, and the work the call was waiting on is over, so this is the one kill.
        std::thread::sleep(PIPE_DRAIN_GRACE);
        // #1064 point 3: `finished` — the child was just WAITED FOR, so this is a normal end and one
        // group syscall is enough. A straggler left under `timeout … &` after a normal end stays put.
        kill_command(group, true);
        for sink in sinks {
            let _ = sink.join();
        }
        // The group is down, so it is no longer live. The call left it in `live_groups` when it
        // handed the job over (#916), because the EXIT path (#396) must reach it while it runs;
        // this is where it goes, the same moment the `run_in_background` monitor un-tracks its own.
        live_groups()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&group);
        shells.finished(crate::ShellCompletion {
            id,
            description: described,
            command: ran,
            output_tail: read_tail(&output_path),
            exit_code: status
                .as_ref()
                .ok()
                .and_then(std::process::ExitStatus::code),
            signal: status
                .as_ref()
                .ok()
                .and_then(std::os::unix::process::ExitStatusExt::signal),
            elapsed: started_at.elapsed(),
            output_path,
        });
    });
    Ok(job)
}

/// #1038: whether ONE pipe was still printing — the decision the note hangs on, for one pipe.
///
/// Pure, and deliberately so: three booleans with no pipe in it, so a test can drive the cases
/// apart from a live command. The rule:
///
/// * a pipe that has ENDED cannot be printing: an ordinary command's whole capture arrives that
///   way, and a note there would send the model to run the same command twice;
/// * a pipe the drain has not ended is not by itself printing either — `sleep 100 & echo started`
///   and a quiet `sleep 100` that times out both leave one open with nothing coming out, and main
///   answers both without a note;
/// * a drain that hit its BOUND (`cut`) is a printer it could not keep up with, so that alone is
///   enough;
/// * otherwise it is printing only if bytes came in the window's TAIL (`late`). Early bytes are the
///   last output of a command that has finished — `seq 1 200000`, or any fast loud one — which the
///   drain threads merely happen to read after the shell ended.
fn pipe_still_printing(ended: bool, cut: bool, late: bool) -> bool {
    !ended && (cut || late)
}

/// #1037: collect one pipe's chunks into `into` until it ends, draining what waits behind each
/// one, and never past `deadline`. The first element of the answer is `true` when the pipe ENDED
/// (its drain thread dropped the sender); `false` means the time ran out with the pipe still open.
///
/// See [`Drain`] for what the three elements mean and how the bounds work.
fn roll_up(
    rx: Option<&mpsc::Receiver<Vec<u8>>>,
    into: &mut Vec<u8>,
    deadline: Instant,
) -> (bool, bool, bool) {
    let mut drain = Drain::new(rx, into);
    while !drain.ended && !deadline.saturating_duration_since(Instant::now()).is_zero() {
        drain.step(deadline);
    }
    drain.sweep(deadline);
    drain.verdict()
}

/// #1038 follow-up: both pipes in ONE window, alternating a short wait each. Draining them one after
/// the other gave the FIRST the whole window: `out` is drained first, so `err`'s loop began with the
/// deadline already passed, left at once, and its final sweep took *early* stderr bytes — which made
/// `cut` and `late` true and raised the note over a whole capture on `echo x >&2; sleep 100 &`.
/// Alternating gives each pipe its own time on the clock, so stderr that is really still printing is
/// seen in the tail and early stderr is not evidence.
fn roll_up_pair(
    out_rx: Option<&mpsc::Receiver<Vec<u8>>>,
    out_into: &mut Vec<u8>,
    err_rx: Option<&mpsc::Receiver<Vec<u8>>>,
    err_into: &mut Vec<u8>,
    deadline: Instant,
) -> ((bool, bool, bool), (bool, bool, bool)) {
    let (mut out, mut err) = (Drain::new(out_rx, out_into), Drain::new(err_rx, err_into));
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        // A short fixed slice, not a share of what is left: see [`DRAIN_PAIR_SLICE`]. Neither pipe
        // may hold the turn for long, or a chunk of the other pipe already waiting is stamped late.
        let slice = left.min(DRAIN_PAIR_SLICE);
        if slice.is_zero() {
            break;
        }
        for drain in [&mut out, &mut err] {
            if !drain.ended {
                drain.step_with(slice);
            }
        }
        if out.ended && err.ended {
            break;
        }
    }
    out.sweep(deadline);
    err.sweep(deadline);
    (out.verdict(), err.verdict())
}

/// #1037: one pipe being drained, and what the drain has learned about it. The chunks are not
/// dropped on the way out — the older drain of a single burst did lose the call's own output on a
/// loud command. Each chunk is followed by everything already queued, so the bytes are gathered as
/// fast as they arrive and the result stays whole.
///
/// It is also BOUNDED: leaving at the deadline is not enough on its own, because a producer as fast
/// as we are would keep an inner `while let Ok` going and the call would never leave at all — the
/// `some-server & echo started` case, where the shell is over, a grandchild holds the pipe and
/// prints without pause. So the burst behind each chunk is capped, and once the deadline is reached
/// only what is queued at that moment is taken, under a cap of its own.
///
/// Left with the pipe still open, the caller takes the group down as it does for any descendant
/// still holding it. `cut` says the final BOUND is what stopped us, so the caller can say so in the
/// result rather than let a cut capture read as if the command had ended there. `late` says the last
/// chunk came in the window's TAIL ([`DRAIN_LATE_TAIL`]) — see [`pipe_still_printing`] for why early
/// bytes are not enough.
struct Drain<'a> {
    rx: Option<&'a mpsc::Receiver<Vec<u8>>>,
    into: &'a mut Vec<u8>,
    /// The drain thread dropped the sender: the pipe is at EOF and nothing more can come.
    ended: bool,
    cut: bool,
    late: bool,
    /// When the last chunk landed, measured HERE where the chunks are seen, so the caller never has
    /// to sample a counter at a moment of its own choosing.
    last_chunk_at: Option<Instant>,
}

impl<'a> Drain<'a> {
    fn new(rx: Option<&'a mpsc::Receiver<Vec<u8>>>, into: &'a mut Vec<u8>) -> Self {
        // A `None` receiver was taken by a #916 handover: the call reads the capture file instead,
        // and this drain is the reaper's. It counts as ended so nothing is signalled.
        let ended = rx.is_none();
        Self {
            rx,
            into,
            ended,
            cut: false,
            late: false,
            last_chunk_at: None,
        }
    }

    /// Take one chunk, then as much of the burst behind it as the cap allows.
    fn step(&mut self, deadline: Instant) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        self.step_with(left);
    }

    /// The same, waiting at most `wait` — the pair drain hands over before that so it can alternate.
    fn step_with(&mut self, wait: Duration) {
        let Some(rx) = self.rx else { return };
        match rx.recv_timeout(wait) {
            Ok(chunk) => {
                self.into.extend_from_slice(&chunk);
                self.last_chunk_at = Some(Instant::now());
            }
            // A dropped sender is the drain thread ENDING, the same as EOF — only a timeout means
            // the pipe is still open.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.ended = true;
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return,
        }
        for _ in 0..DRAIN_BURST_CHUNKS {
            match rx.try_recv() {
                Ok(more) => {
                    self.into.extend_from_slice(&more);
                    self.last_chunk_at = Some(Instant::now());
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.ended = true;
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
    }

    /// The deadline is here (or was when we arrived). Take what is queued at THIS moment, once and
    /// under a cap, then leave: enough to finish the burst in hand, never enough to chase a producer
    /// that is as fast as we are. The cap is relative to what this call already holds, so a large
    /// capture gathered inside the phase is not mistaken for a full one.
    fn sweep(&mut self, deadline: Instant) {
        let Some(rx) = self.rx else { return };
        if self.ended {
            return;
        }
        let cap = self.into.len() + DRAIN_MAX_BYTES;
        let mut took_at_bound = false;
        let mut capped = false;
        for _ in 0..DRAIN_FINAL_CHUNKS {
            if self.into.len() >= cap {
                capped = true;
                break;
            }
            match rx.try_recv() {
                Ok(more) => {
                    self.into.extend_from_slice(&more);
                    self.late = true;
                    took_at_bound = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.ended = true;
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        // #1038: `cut` must mean THE BOUND TRUNCATED SOMETHING, not merely "we reached the deadline"
        // — reaching it is true for a quiet holder and for a printer alike, which made the flag
        // useless as evidence. It is set only if the sweep had to stop at its cap or took bytes off a
        // queue that was still filling; a pipe that was quiet throughout leaves it false.
        self.cut = capped || took_at_bound;
        // Taken in the final sweep is late by construction; a chunk from the timed phase counts only
        // if it came in the window's tail. That is the difference the note turns on: early bytes are
        // an ordinary command's last output, late bytes are a printer that is still going.
        if let Some(at) = self.last_chunk_at {
            self.late |= deadline.saturating_duration_since(at) <= DRAIN_LATE_TAIL;
        }
    }

    fn verdict(&self) -> (bool, bool, bool) {
        (
            self.ended,
            self.cut && !self.ended,
            self.late && !self.ended,
        )
    }
}

/// #431: start a command as a detached job and return at once, with the job's id and output path.
///
/// The spawn path is the foreground one — profile shell, `-c`, `current_dir`, its own process
/// group, and [`apply_confinement`] at the same hook point — with two deliberate differences:
/// both streams go to the job's output file instead of pipes (there is no caller left to drain
/// them), and no wall-clock timeout applies (`timeout` is a wait bound, and the point of the flag
/// is not to wait).
///
/// The job ends when its whole **process group** has exited, not when the direct shell does
/// (#463): a command may fork the real work (`( loop ) &`, `nohup ... &`) and the launcher shell
/// can exit first. Reporting at that exit announced completion while the live child still held its
/// output, and the group kill that followed destroyed it. The supervisor now waits for the group
/// to drain and reads the output then; `TaskStop` (which signals the group) still ends it early.
// The same parameter set as [`run`] (it IS the foreground spawn path, minus the caller), so it
// carries the same allow rather than a second struct that would drift from the one above.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn spawn_background(
    command: &str,
    description: &str,
    cwd: &Path,
    shell: &str,
    // #604: the session scratch dir for the child's `TMPDIR`/`TMP`; `None` sets nothing.
    scratch_tmpdir: Option<&Path>,
    // #827: the local-build shim dir prepended to the child's `PATH`; `None` leaves `PATH` alone.
    shim_path: Option<&Path>,
    spec: Option<&SandboxSpec>,
    background: std::sync::Arc<dyn crate::BackgroundShells>,
) -> Outcome {
    let id = next_shell_id();

    let dir = background.output_dir();
    if let Err(err) = std::fs::create_dir_all(&dir) {
        return Outcome::harness_error(format!(
            "Bash: failed to create the background output directory {}: {err}",
            dir.display()
        ));
    }
    let output_path = dir.join(format!("{id}.log"));
    let stdout_file = match std::fs::File::create(&output_path) {
        Ok(file) => file,
        Err(err) => {
            return Outcome::harness_error(format!(
                "Bash: failed to create the background output file {}: {err}",
                output_path.display()
            ))
        }
    };
    let stderr_file = match stdout_file.try_clone() {
        Ok(file) => file,
        Err(err) => {
            return Outcome::harness_error(format!(
                "Bash: failed to open the background output file: {err}"
            ))
        }
    };

    let mut spawn = Command::new(shell);
    // #680: the script goes out of band, so a self-matching sweep cannot kill this shell.
    apply_script_carrier(&mut spawn, command);
    spawn
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));
    // #604: the job's temp dir is the session scratch tree too — a background command writes just
    // as much as a foreground one does.
    apply_scratch_tmpdir(&mut spawn, scratch_tmpdir);
    // #827: the shim ahead of the toolchain, on this child's `PATH` only.
    apply_shim_path(&mut spawn, shim_path);
    // #385: no secret-bearing variable is inherited by the child. Applied after the env helpers
    // above so nothing they set can be mistaken for an inherited credential.
    crate::child_env::apply_child_env_scrub(&mut spawn);
    crate::child_oom::apply_oom_adj(&mut spawn);
    // #745: its own SESSION — which subsumes the own-process-group this used to do (#431/#396):
    // `setsid` leaves the shell as leader of a fresh group whose id is its pid, so the job is still
    // addressable by group when it ends, AND the shell no longer holds the TUI's controlling
    // terminal, so nothing it runs can reconfigure the operator's tty. Replacing `process_group(0)`
    // rather than adding to it is required: that call makes the child a group leader, after which
    // `setsid` fails with EPERM.
    #[cfg(unix)]
    apply_own_session(&mut spawn);
    let sandbox_note = match spec {
        Some(spec) => match apply_confinement(&mut spawn, spec) {
            Ok(note) => Some(note),
            Err(err) => return Outcome::harness_error(err),
        },
        None => None,
    };
    // #689: the same gate as the foreground path — a job is equally invisible between its fork and
    // its insert, and a `^D` there would leave it running past Jack.
    #[cfg(unix)]
    let spawning = spawn_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut child = match spawn.spawn() {
        Ok(child) => child,
        // #775: a spawn failure, not a death — the same distinction the foreground path draws.
        Err(err) => {
            return Outcome::harness_error(format!(
                "Bash: could not start the command shell `{shell}` for the background job — the \
                 command never ran: {err}"
            ))
        }
    };
    let group = child.id();
    live_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(group);
    #[cfg(unix)]
    drop(spawning);

    // #91 shape 6: the job is now a wait this session is holding. Recorded here, where the job
    // exists, so `vitals` names it and its age whether or not a TUI is drawing — the row's reader
    // is compiled in every build and this feed therefore lives at the registration, not in a
    // render loop.
    crate::active_waits::armed("agent", &id, description.to_string(), Some(group));
    background.started(&crate::ShellJob {
        id: id.clone(),
        description: description.to_string(),
        command: command.to_string(),
        output_path: output_path.clone(),
        // #431: the group id is the shell's pid; a targeted `TaskStop` signals exactly this one.
        process_group: Some(group),
    });
    // #298: written at arm time, like a monitor's — a `SIGKILL` or an OOM kill runs no exit hook,
    // so a record written only on the way out is the one a crash never writes. Background shells
    // get no wall-clock cap, so `timeout` is `None`; `purpose` is not part of this tool's input.
    crate::watches_record::record(&crate::watches_record::WatchRecord::new(
        id.clone(),
        crate::watches_record::KIND_BACKGROUND_SHELL,
        command,
        description,
        cwd,
        None,
        None,
    ));

    let job_started = Instant::now();
    let job_id = id.clone();
    let job_description = description.to_string();
    let job_command = command.to_string();
    let job_path = output_path.clone();
    // #913: the progress poller reads the log's size, and `job_path` is moved into the completion
    // at the end of the thread — so the poller needs its own handle on the same file.
    let probe_path = job_path.clone();
    // #929 layer B: a JOB is checked the same way a foreground call is, but "after" is its end, so
    // the snapshot is taken before the fork and handed to the reaper thread to compare at the last.
    // Armed here rather than at the call site because the background branch returns before the
    // foreground guard is built.
    #[cfg(unix)]
    let effect_guard = crate::effect_check::Guard::begin(cwd);
    std::thread::spawn(move || {
        // #463: the launcher shell exiting is NOT the job finishing. A command may fork the real
        // work (`( loop ) &`, `nohup ... &`, a piped tail) and exit at once; announcing completion
        // on that direct-shell exit reported a running job as done with an empty log, because the
        // live child still held its output in userspace — and the SIGKILL of the group that
        // followed destroyed that output. Wait for every member of the group to leave the RUNNING
        // state, then read what the tree wrote. `TaskStop` is still the escape: its stopper
        // signals the group, and this poll then sees it empty.
        // #775: the same distinction the foreground path draws — a death is not a missing code.
        //
        // #913: the launcher is reaped with `try_wait`, never `wait`. A command may be ONE
        // long-lived shell (a heartbeat loop, a `tail -f`), and `wait` then blocks for the whole
        // job — the sampler below would only start once the log was already finished, so it could
        // never see it grow and reported no progress at all. The group poll, not the reaping,
        // decides the job is over (#463).
        let mut status: Option<std::process::ExitStatus> = None;
        // #913: a background job produces no model call and no tool call — its only sign of life is
        // its log growing. Without a stamp the registry's `last_activity_at` stayed at `register`
        // and the stall predicate flagged a healthy watcher at the 300 s default, while that job's
        // log was still receiving a heartbeat line every 90 s. The size is compared on a coarser
        // cadence than the 50 ms liveness poll: one `stat` a second is nothing, and the stall
        // budget is measured in minutes.
        //
        // The baseline is ZERO, not the size at this point: the log was freshly truncated by
        // `File::create` before the fork, so zero is the job's true starting size. Reading the
        // metadata HERE instead would adopt whatever the shell had already written as the baseline,
        // and a fast first line (`echo PROGRESS-FIRST`) then lands before the sampler's first tick
        // and is never counted as growth — the test's whole premise.
        let mut last_len = 0u64;
        let mut since_check = 0u8;
        loop {
            // Reap without blocking. The launcher's status is kept for the completion, and a
            // forked tree it left behind keeps the loop turning.
            if status.is_none() {
                status = child.try_wait().ok().flatten();
            }
            std::thread::sleep(Duration::from_millis(50));
            since_check += 1;
            if since_check >= 20 {
                since_check = 0;
                let len = std::fs::metadata(&probe_path).map_or(last_len, |meta| meta.len());
                if len != last_len {
                    last_len = len;
                    background.progressed(&job_id);
                }
            }
            // Over only when the launcher is reaped AND nothing in its group is still alive.
            if status.is_some() && !group_has_live_member(group) {
                break;
            }
        }
        // One last sample. A job's final write usually lands between two ticks — the shell echoes
        // and exits well inside the sampling second — so without this the last line a job ever
        // wrote is the one growth never stamped, and a short-lived writer reads as silent. The
        // size is taken even when the file has gone, and `last_len` is not consulted: this sample
        // exists to record the end state, and a no-growth tick here stamps nothing.
        let final_len = std::fs::metadata(&probe_path).map_or(last_len, |meta| meta.len());
        if final_len != last_len {
            background.progressed(&job_id);
        }
        let exit_code = status.as_ref().and_then(|s| s.code());
        #[cfg(unix)]
        let signal = status.as_ref().and_then(|s| s.signal());
        #[cfg(not(unix))]
        let signal: Option<i32> = None;
        live_groups()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&group);
        // The job is no longer waited on, however it ended.
        crate::active_waits::settled(&job_id);
        // #298: it ended by itself, so its own record is stamped `exited` before the report. The
        // exit finaliser only ever touches a still-live line, so a session that dies between these
        // two moments finds this one already closed instead of claiming it interrupted.
        crate::watches_record::ended(&job_id, crate::watches_record::EXITED);
        // #929 layer B: the job's END is this check's "after". A job is exactly the route no lexical
        // rule can follow — a script written then run, a path built in node — so what it moved is
        // reported on the completion, which is the only text of a job the model ever reads.
        let mut output_tail = read_tail(&job_path);
        #[cfg(unix)]
        if let Some(guard) = effect_guard {
            let backup = crate::effect_check::backup_dir(&job_id);
            if let Some(report) = guard.finish(&job_command, &backup, true) {
                let mut head = String::new();
                for line in &report.operator {
                    // #961 point 4: a job's report is a live surface too, so the lasting row (and
                    // the debug record) is written here exactly as on the foreground path.
                    jack_provider::diag::emit(line);
                    head.push_str(&format!("note: {line}\n"));
                }
                head.push_str(&report.model.concat());
                output_tail = format!("{head}{output_tail}");
            }
        }
        background.finished(crate::ShellCompletion {
            id: job_id,
            description: job_description,
            command: job_command,
            output_tail,
            exit_code,
            signal,
            elapsed: job_started.elapsed(),
            output_path: job_path,
        });
    });

    let mut content = format!(
        "Command running in background with id {id}. Output is being written to: {}. You will be \
         told when it finishes — do not poll or sleep; continue with other work or end your turn. \
         If this command is watching for an event and keeps running after it prints (a poll loop, \
         a tail), you will be told only at exit: use the Monitor tool instead (#490).",
        output_path.display()
    );
    if let Some(note) = sandbox_note {
        content = format!("{note}\n{content}");
    }
    // #981: the hand-out. The line above names the log to the model, so the log joins the session's
    // handed-out set and `Read` opens it with the gate closed. Recorded here, after the create
    // succeeded, so a path that is not on disk is never admitted.
    crate::ledger::record_handed_out(&crate::ledger::session_handed_out(), &output_path);
    Outcome::Ok {
        content,
        data: Some(json!({
            "stdout": "",
            "stderr": "",
            "interrupted": false,
            "isImage": false,
            "noOutputExpected": false,
            "backgroundJobId": id,
            "outputFile": output_path.display().to_string(),
        })),
    }
}

/// #431: background execution needs a process group to address when the job ends, which is a
/// Unix concept here. Windows is refused explicitly rather than silently running the command in
/// the foreground — the same honesty the no-seam branch keeps.
#[cfg(not(unix))]
fn spawn_background(
    _command: &str,
    _description: &str,
    _cwd: &Path,
    _shell: &str,
    _scratch_tmpdir: Option<&Path>,
    // #827: accepted so the CALL is the same shape as the unix one; unused, since the refusal
    // here is the platform itself rather than a toolchain.
    _shim_path: Option<&Path>,
    _spec: Option<&SandboxSpec>,
    _background: std::sync::Arc<dyn crate::BackgroundShells>,
) -> Outcome {
    Outcome::harness_error("Bash: `run_in_background` is not supported on this platform")
}

/// #431: the bounded tail of a background job's output file — a byte cap first (so one enormous
/// line cannot bloat the fold), then a line cap. An unreadable file degrades to an empty tail;
/// the completion still reports the exit code and the path.
fn read_tail(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(BACKGROUND_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let lines: Vec<&str> = text.lines().collect();
    let skip = lines.len().saturating_sub(BACKGROUND_TAIL_LINES);
    fold_repeats(&lines[skip..])
}

/// #1037: the head and the tail of what a promoted command has printed, for "Output so far:".
/// Bounded at both ends so a command that has already said megabytes still fits in the result; the
/// log named in the same sentence carries all of it.
///
/// Up to TWICE the bound is shown WHOLE: between one and two bounds the head and the tail would
/// otherwise overlap and the middle would stand twice. Past that the two ends are cut, each pulled
/// in to a character boundary so a multi-byte character is never split into replacement marks.
fn so_far(out: &[u8], err: &[u8]) -> String {
    fn bounded(bytes: &[u8]) -> String {
        if bytes.len() <= SO_FAR_BYTES * 2 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut head_end = SO_FAR_BYTES;
        while head_end > 0 && is_utf8_continuation(bytes[head_end]) {
            head_end -= 1;
        }
        let mut tail_start = bytes.len() - SO_FAR_BYTES;
        while tail_start < bytes.len() && is_utf8_continuation(bytes[tail_start]) {
            tail_start += 1;
        }
        let head = String::from_utf8_lossy(&bytes[..head_end]);
        let tail = String::from_utf8_lossy(&bytes[tail_start..]);
        format!("{head}\n…\n{tail}")
    }
    match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (false, true) => bounded(out),
        (true, false) => bounded(err),
        // Both, labelled: with two streams in one note the reading order says nothing of which is
        // which, and stdout-then-stderr is the order the final result already keeps.
        (false, false) => format!("{}\n---stderr---\n{}", bounded(out), bounded(err)),
    }
}

/// Whether `byte` is a UTF-8 continuation byte — it sits INSIDE a character rather than starting
/// one, so a cut placed here would split that character.
fn is_utf8_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// #913: fold runs of IDENTICAL lines to one line carrying its count, so a heartbeat reprinting the
/// same line cannot spend the whole tail saying it. The line cap alone cannot see this — a watcher
/// can fill all 120 lines with one message — and this text is folded straight into the transcript,
/// so every kept line costs a row the operator reads.
///
/// Runs only, never distinct lines: a busy build log still reads verbatim. The count is the
/// information the folded lines held, so the fold states it rather than swallowing it silently.
fn fold_repeats(lines: &[&str]) -> String {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let mut run = 1;
        while i + run < lines.len() && lines[i + run] == lines[i] {
            run += 1;
        }
        if run == 1 {
            out.push(lines[i].to_string());
        } else {
            out.push(format!("{}  (\u{d7}{run})", lines[i]));
        }
        i += run;
    }
    out.join("\n")
}

/// #696: one look that has been handed to the observer and whose answer has not arrived yet.
///
/// The request is kept alongside the handle because the model's note and the debug line are both
/// built from the observation the judgement was made on — not from a later snapshot, which by then
/// describes output the judge never saw.
struct InFlight {
    look: crate::observe::Look,
    request: crate::observe::ObserveRequest,
}

/// #696: log one look's decision and turn it into the note the model will read.
///
/// Logged whether or not it acted: an abort that cannot be accounted for is indistinguishable from
/// a bug, and #696's whole point is accounting. Called with the request the look was ASKED with, so
/// a steer's note quotes the output the judgement was actually made on.
fn log_look(
    action: &crate::observe::Action,
    request: &crate::observe::ObserveRequest,
) -> Option<String> {
    jack_provider::debug::log(&format!(
        "jack-bash-observe: look={} elapsed_ms={} bytes_since={} since_line_ms={} \
         repeating={} -> {}",
        request.observation.look,
        request.observation.elapsed.as_millis(),
        request.observation.bytes_since_last_look,
        request.observation.since_new_line.as_millis(),
        request.observation.repeating,
        match action {
            crate::observe::Action::Continue => "continue".to_string(),
            crate::observe::Action::Abort => "abort".to_string(),
            crate::observe::Action::Steer(why) => format!("steer({why})"),
        }
    ));
    match action {
        crate::observe::Action::Steer(why) => Some(request.steer_note(why)),
        _ => None,
    }
}

/// #696: record a look that was taken and then decided nothing, because the call ended first.
///
/// Every look the schedule fires leaves exactly one line in the debug sink: an answered one says
/// what it decided, and this says plainly that it was abandoned rather than silently vanishing. An
/// abandoned look is [`crate::observe::Action::Continue`] — the fail-safe — so no decision is lost
/// that the observer had actually reached.
fn log_abandoned(pending: &InFlight) {
    jack_provider::debug::log(&format!(
        "jack-bash-observe: look={} abandoned (the call ended first) -> continue",
        pending.request.observation.look
    ));
}

/// Run a command through the profile shell (`$SHELL -c`), capturing output, with a wall-clock
/// timeout.
#[allow(clippy::too_many_arguments)]
fn run(
    command: &str,
    cwd: &Path,
    timeout: Duration,
    shell: &str,
    output: Option<crate::OutputSink>,
    // #604: the session scratch dir for the child's `TMPDIR`/`TMP`; `None` sets nothing.
    scratch_tmpdir: Option<&Path>,
    // #827: the local-build shim dir prepended to the child's `PATH`; `None` leaves `PATH` alone.
    shim_path: Option<&Path>,
    spec: Option<&SandboxSpec>,
    // #480 (note 25663): the owning turn's stop signal. `None` is the whole pre-#480 path.
    cancelled: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
    // #680 fix 2: name a missing tool on `exit 127`. `false` is the exact pre-#680 rendering.
    missing_tool_hint: bool,
    // #775: the session's run of previous signal deaths, so a second identical opaque death can
    // ask for diagnosis instead of inviting a third blind retry.
    #[cfg(unix)] recent: &RecentDeaths,
    // #696: observe the live output and let an injected observer decide continue/abort/steer.
    // `None` is the exact pre-#696 path: no tail is kept and nothing is looked at. `Some` carries
    // who to ask (absent means nobody, so every look is `Continue`) and how far into the call the
    // first look happens.
    observe: Option<(
        Option<std::sync::Arc<dyn crate::observe::OutputObserver>>,
        Duration,
    )>,
    // The model's own label for the shell's job view; the command stands in when it named none.
    // Read here rather than at the adopt call so the budget path and `spawn_background` agree.
    // Unused on a platform without adoption, where nothing builds a job from this call.
    #[cfg_attr(not(unix), allow(unused_variables))] description: &str,
    // The BACKGROUND WAIT BUDGET: how long this call is waited on before the shell is adopted by
    // the background supervisor instead of holding the turn. `None` waits forever (the pre-budget
    // path, and what a platform without background shells gets — where it is simply never consulted,
    // since the handover is `cfg(unix)`).
    budget: Option<(Duration, std::sync::Arc<dyn crate::BackgroundShells>)>,
    // #1013: the session's supervision seam on its own, present even when `budget` is `None` — a
    // call the model gave its own `timeout` still has to stand aside for the operator, because the
    // model named a timeout for the COMMAND, not for the operator's patience.
    #[cfg_attr(not(unix), allow(unused_variables))] stand_aside: Option<
        std::sync::Arc<dyn crate::BackgroundShells>,
    >,
) -> Outcome {
    let mut spawn = Command::new(shell);
    // #680: the script goes out of band, so a self-matching sweep cannot kill this shell.
    apply_script_carrier(&mut spawn, command);
    spawn
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // #604: the temp dir an agent's command writes to is the session's scratch tree, set on the
    // child before the confinement hooks arm below.
    apply_scratch_tmpdir(&mut spawn, scratch_tmpdir);
    // #827: the shim ahead of the toolchain, on this child's `PATH` only.
    apply_shim_path(&mut spawn, shim_path);
    // #385: no secret-bearing variable is inherited by the child. Applied after the env helpers
    // above so nothing they set can be mistaken for an inherited credential.
    crate::child_env::apply_child_env_scrub(&mut spawn);
    crate::child_oom::apply_oom_adj(&mut spawn);
    // #745: its own SESSION, which subsumes the own-process-group this used to be (#396). A
    // timeout or an exit still kills the descendants, because `setsid` leaves the shell as leader
    // of a fresh group whose id is its pid — and unlike a bare `process_group(0)` it also detaches
    // the child from the TUI's controlling terminal, so a command that prompts (or merely calls
    // `tcsetattr`) can no longer knock the operator's pane out of raw mode. The two calls cannot
    // be combined: `process_group(0)` makes the child a group leader, and `setsid` then fails
    // EPERM.
    #[cfg(unix)]
    apply_own_session(&mut spawn);
    // #428: confiscate the child HERE — between the process-group call and the exec. `apply` only
    // arms pre-exec hooks on `cmd`; the confinement itself happens in the child after fork, so the
    // layers act on the shell before `-c` runs anything. With confinement off `spec` is `None` and
    // not one byte above or below this line differs from the pre-#428 path.
    let sandbox_note = match spec {
        Some(spec) => match apply_confinement(&mut spawn, spec) {
            Ok(note) => Some(note),
            Err(err) => return Outcome::harness_error(err),
        },
        None => None,
    };
    // #689: the gate is taken BEFORE the fork and held through the insert, so the exit path can
    // never snapshot the table in the window where this shell exists but is not yet registered.
    // #1042: the cgroup's oom_kill count BEFORE the fork, so a death by `SIGKILL` is reported as
    // what it was — the memory limit, not a signal name on its own. Read here and not after the
    // wait: a count read afterwards cannot tell "this command" from "an hour ago". `None` on a host
    // without cgroup v2, which simply leaves the plain signal sentence in place.
    #[cfg(unix)]
    let oom_before = crate::child_oom::oom_kills();
    // #689: the gate is taken BEFORE the fork and released the instant the group is registered, so
    // the exit path can never snapshot the table in the window where this shell exists but is not
    // yet in it. Released here, NOT at the end of the call — the shell itself runs for as long as
    // the command does and must not hold the gate.
    #[cfg(unix)]
    let spawning = spawn_gate()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut child = match spawn.spawn() {
        Ok(child) => child,
        // #775: a spawn failure is NOT a death — nothing ran, so it must not be read as one when
        // `Exit code -1` (or a signal sentence) is the shape the model has learned to expect. Said
        // apart, naming the shell, because the usual cause is the shell itself.
        Err(err) => {
            return Outcome::harness_error(format!(
                "Bash: could not start the command shell `{shell}` — the command never ran: {err}"
            ))
        }
    };
    #[cfg(unix)]
    let group = child.id();
    #[cfg(unix)]
    live_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(group);
    // #435: a foreground call is also tracked in its OWN table, which is what the keyboard's
    // `Esc` signals. The call below blocks this thread inside the wait loop, so an interrupt
    // cannot reach it by dropping the tool future — the group must be signalled from outside.
    #[cfg(unix)]
    foreground_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(group);
    // #1044 point 1: and WHAT it is, so a key that ends it can name the command instead of
    // reporting a bare `1 shell process group(s)`. Written under the same gate as the group, so the
    // press can never see one without the other.
    //
    // #1098: with the caller known HERE, at the start of the call, where `/proc` could not tell:
    // a helper runs inside Jack, so the shell's parent is Jack and its group stands in no `agent`
    // wait — the parent pairing missed, and the helper's command was listed a second time beside
    // its own row. The lead has no caller, which is right: the lead fills no row.
    //
    // #1098: BOTH ids. The press folds this against `entry.id`, a uuid, so the row id is the one it
    // needs; the display name rides along because it is the identity `--debug` prints.
    #[cfg(unix)]
    foreground_what()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            group,
            (
                command.to_string(),
                Instant::now(),
                crate::tool_caller::current_agent()
                    .map(|agent| (agent, crate::tool_caller::current().unwrap_or_default())),
            ),
        );
    // Released only once BOTH tables carry the group: the exit path reads one and `Esc` the other.
    #[cfg(unix)]
    drop(spawning);

    // Drain both pipes on their own threads so a full pipe buffer can never deadlock the wait.
    let mut out = child.stdout.take().expect("stdout piped");
    let mut err = child.stderr.take().expect("stderr piped");
    // `mut` because a failed handover gives these back (#916) and the loop rebinds them. `Option`
    // because a handover MOVES them into the reaper thread while this call still returns past the
    // drain below: the owners are taken for the handover and put back if it does not happen.
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    let mut out_rx = Some(out_rx);
    let mut err_rx = Some(err_rx);
    // #696: the live tail both drain threads feed and the wait loop looks at. `None` when
    // observation is off, so the pre-#696 path allocates nothing and never takes a lock.
    //
    // Shared behind a `Mutex` rather than an atomic byte counter because the observer is asked for
    // a JUDGEMENT, and a judgement needs the text: "how many bytes arrived" cannot answer "is this
    // stuck". The lock is held only for the few microseconds it takes to append a chunk, and the
    // observer is called with a copy taken OUTSIDE the lock.
    let live: Option<std::sync::Arc<std::sync::Mutex<Tail>>> = observe
        .is_some()
        .then(|| std::sync::Arc::new(std::sync::Mutex::new(Tail::new())));
    // #319: each pipe is drained in chunks so a live renderer sees output while the command runs.
    // The same bytes are still accumulated for the final result, so the display seam never changes
    // what the model receives. Chunk boundaries are transport, not content: stdout and stderr are
    // drained on separate threads, so their interleaving is approximate (the final result keeps the
    // stdout-then-stderr order the spec pins).
    let sink_out = output.clone();
    let live_out = live.clone();
    // #1013: one counter PER PIPE, bumped as chunks arrive. The wait loop owns the decision, but
    // only the drain threads see bytes land, so the silence a waiting operator is measured against
    // has to be visible from there. Per pipe, not summed: #1038 asks each pipe separately whether it
    // was still printing, and a sum cannot tell which. A count, not a timestamp: the loop stamps its
    // own clock when either count moves, exactly as the observer does above.
    let arrived_out = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let arrived_err = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let arrived_out_t = arrived_out.clone();
    let t_out = std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        // #1037: once a receiver has hung up (a call whose future was dropped, a refused
        // handover) the pipe is STILL emptied — the reaper's `child.wait` needs the child to see
        // its writes go through, and a full pipe would wedge the command instead.
        let mut sending = true;
        loop {
            match out.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    arrived_out_t.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    if let Some(tail) = &live_out {
                        if let Ok(mut tail) = tail.lock() {
                            tail.push(&chunk[..n]);
                        }
                    }
                    if let Some(sink) = &sink_out {
                        sink(&String::from_utf8_lossy(&chunk[..n]));
                    }
                    // #1037: sent PER CHUNK, as the bytes arrive. The receiver puts them back
                    // together for the result, and everything downstream of it — the adopted
                    // capture log, "Output so far" — sees them while the command still runs. A
                    // receiver that hung up is no reason to stop emptying the pipe.
                    if sending && out_tx.send(chunk[..n].to_vec()).is_err() {
                        sending = false;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let sink_err = output;
    let live_err = live.clone();
    let arrived_err_t = arrived_err.clone();
    let t_err = std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        // #1037: once a receiver has hung up (a call whose future was dropped, a refused
        // handover) the pipe is STILL emptied — the reaper's `child.wait` needs the child to see
        // its writes go through, and a full pipe would wedge the command instead.
        let mut sending = true;
        loop {
            match err.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    arrived_err_t.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
                    if let Some(tail) = &live_err {
                        if let Ok(mut tail) = tail.lock() {
                            tail.push(&chunk[..n]);
                        }
                    }
                    if let Some(sink) = &sink_err {
                        sink(&String::from_utf8_lossy(&chunk[..n]));
                    }
                    // #1037: sent PER CHUNK, as the bytes arrive. The receiver puts them back
                    // together for the result, and everything downstream of it — the adopted
                    // capture log, "Output so far" — sees them while the command still runs. A
                    // receiver that hung up is no reason to stop emptying the pipe.
                    if sending && err_tx.send(chunk[..n].to_vec()).is_err() {
                        sending = false;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let deadline = Instant::now() + timeout;
    let mut interrupted = false;
    // #696: observation bookkeeping. `next_look` is when the NEXT look is due, taken from the
    // backing-off schedule (`observe::look_at`), so a call is looked at on a few intervals rather
    // than on every chunk. `last_look_bytes` is how much output had arrived at the previous look,
    // which is what turns "bytes arrived" into "bytes since we last looked" for the observer.
    let started = Instant::now();
    let (observer, look_first) = match observe {
        Some((observer, first)) => (observer, first),
        None => (None, crate::observe::FIRST_LOOK),
    };
    let mut look = 0u32;
    let mut next_look = crate::observe::look_at(1, look_first, timeout).map(|at| started + at);
    let mut last_look_bytes = 0u64;
    let mut seen_bytes = 0u64;
    // How long since a new line appeared. The STAMP comes from the tail, which records it as the
    // bytes arrive — a marker this loop set itself would only move when a look happened, and would
    // read ~0 at the first look on exactly the stalled call this signal is for.
    let mut since_new_line_since = started;
    // Set when the OBSERVER (not the wall clock) ended the call, carrying the observer's steer
    // note when it asked for one — the two need different wording for the model, and a steer needs
    // to say what was seen.
    let mut observed: Option<Option<String>> = None;
    // #480 (note 25663): the owning turn was stopped while this command was running. A tool that
    // blocks its thread cannot be reached by dropping its future, so the stop is polled HERE and
    // the whole process group is signalled — a cancelled helper must not finish (or reach) a
    // write and push after the lead stopped it.
    let mut stopped_by_caller = false;
    // #1013: operator stand-aside bookkeeping. `last_output_at` is stamped whenever the arrived
    // count moves, so the silence test measures the same bytes the drain threads counted rather
    // than a cadence this loop invents. `tried` keeps a refused handover from being retried on
    // every iteration — the command would then be re-adopted dozens of times a second.
    #[cfg_attr(not(unix), allow(unused_variables, unused_mut))]
    let mut last_output_at = started;
    // #1013: a command that needs the terminal keeps it — computed once, before the loop.
    #[cfg_attr(not(unix), allow(unused_variables))]
    let term_bound = needs_terminal(command);
    #[cfg(unix)]
    let mut counted_bytes = 0u64;
    #[cfg(unix)]
    let mut tried_operator_stand_aside = false;
    // #1013: the handover happened because the OPERATOR was waiting, not because the wait budget
    // ran out. The two need different sentences: a budget says "slow", this one says "someone is
    // typing and their words could not reach the model".
    let mut stood_aside_for_operator = false;
    // The call ran out of WAIT BUDGET and the still-running shell was handed to the background
    // supervisor. Not an error and not `interrupted`: nothing was signalled.
    // Only the `cfg(unix)` handover ever assigns it, so it is never mutated elsewhere.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut detached: Option<crate::ShellJob> = None;
    // #696: the look that has been asked and whose answer has not arrived yet — at most one at a
    // time, so the schedule keeps its serial shape (a look is only ever taken after the previous
    // answer came back).
    let mut pending: Option<InFlight> = None;
    // #1064: what the command still had running after the cancel's bounded KILL, so the result can
    // name it instead of saying everything stopped. Only the cancel path fills it, and only on
    // unix (there is no group to walk on Windows) — but the sentence reads it on both, so it is
    // declared unconditionally.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut stop_report: Vec<(u32, String)> = Vec::new();
    // #1037: the bytes already collected, kept HERE rather than only after the loop, because a
    // promotion hands the log what the model has been shown (see the `detached` branch below) and
    // because that is the same buffer the final result is built from — so nothing is read twice.
    let mut out_bytes: Vec<u8> = Vec::new();
    let mut err_bytes: Vec<u8> = Vec::new();
    // #1038: bytes arrived in the last PIPE_DRAIN_GRACE before the kill. Sampled BEFORE it, because
    // the kill closes both pipes at once and a drain started after it sees nothing arrive again —
    // measured: the drain then reads what the pipe already held and reports no arrival, so the note
    // went missing on exactly the case it describes. A quiet command stays quiet and gets no note.
    let mut printed_before_kill = false;
    let status = loop {
        // #1038: stamp every arrival, on every iteration — the stand-aside block below stops
        // stamping once it has been tried, and the deadline still needs to know whether output was
        // coming in the last PIPE_DRAIN_GRACE before the kill.
        #[cfg(unix)]
        {
            let arrived_now = arrived_out.load(std::sync::atomic::Ordering::Relaxed)
                + arrived_err.load(std::sync::atomic::Ordering::Relaxed);
            if arrived_now != counted_bytes {
                counted_bytes = arrived_now;
                last_output_at = Instant::now();
            }
        }
        // #696: a look that was asked on an earlier iteration may have answered. Polled FIRST and
        // WITHOUT waiting, which is the whole point of asking asynchronously: the child is still
        // reaped and its output still read on this iteration however long the judge takes. It is
        // also polled BEFORE the exit checks, so an `Abort` that arrived while the child was
        // finishing is applied instead of being lost behind the exit — which is the decision the
        // synchronous version would have reached too, having asked the same question at the same
        // moment on the schedule.
        //
        // `take` owns the in-flight look for the length of the check and puts it back when the
        // answer has still not arrived.
        if let Some(mut in_flight) = pending.take() {
            if let Some(action) = in_flight.look.take() {
                // Logged against the request the look was ASKED with, so a steer's note quotes the
                // output the judgement was actually made on.
                let note = log_look(&action, &in_flight.request);
                match action {
                    crate::observe::Action::Continue => {}
                    _ => {
                        // The answer may have arrived after the child had ALREADY exited. The
                        // loop asks the judge on a schedule, so on a loaded runner the answer can
                        // land in the window between the child's exit and this iteration's exit
                        // check, and a bare kill would then report "stopped after 2s" for a call
                        // that in fact finished and wrote its output. Reap first: a child that is
                        // gone keeps its own exit and its own stdout, and only a still-running one
                        // is killed by the judgement.
                        if let Ok(Some(status)) = child.try_wait() {
                            break Some(status);
                        }
                        let _ = child.kill();
                        #[cfg(unix)]
                        end_command(group);
                        let _ = child.wait();
                        observed = Some(note);
                        break None;
                    }
                }
            } else {
                pending = Some(in_flight);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if cancelled.as_ref().is_some_and(|poll| poll()) {
                    let _ = child.kill();
                    stop_report = end_command(group);
                    let _ = child.wait();
                    stopped_by_caller = true;
                    break None;
                }
                // #1013: the operator has typed and nobody can reach the words while this call
                // holds the thread. Enough waiting on their side and enough silence on the
                // command's, and the shell is adopted exactly as the wait budget adopts it: nothing
                // is signalled, the output is kept, the end is still reported once, and the model
                // learns in one line where its output went. `Esc` still cancels; this only stops
                // the WAIT.
                #[cfg(unix)]
                if detached.is_none() && !tried_operator_stand_aside {
                    // Stamped from the drain counters, so "silent" means no byte on EITHER pipe.
                    let arrived_now = arrived_out.load(std::sync::atomic::Ordering::Relaxed)
                        + arrived_err.load(std::sync::atomic::Ordering::Relaxed);
                    if arrived_now != counted_bytes {
                        counted_bytes = arrived_now;
                        last_output_at = Instant::now();
                    }
                    // Nothing is left to `wait` after a handover it never took. `needs_terminal` is
                    // asked once per iteration but is a tiny first-word test, and a terminal
                    // program is refused OUTRIGHT rather than merely delayed: it would lose the
                    // screen the operator is watching.
                    if let Some(shells) = stand_aside.as_ref().filter(|_| !term_bound) {
                        let waited = shells.prompt_wait();
                        // #1013: two ways to qualify, and the message's own age alone is enough
                        // after a minute. Silence is the early door — a quiet command is doing
                        // nothing the operator can watch — but a build printing a line every few
                        // seconds is still WORKING, so inside that minute the silence must be
                        // real as well. Beyond it, printing or not, they have waited long enough.
                        let old_enough = Duration::from_millis(OPERATOR_WAIT_MS);
                        let patience = Duration::from_millis(OPERATOR_WAIT_PRINTING_MS);
                        let qualifies = waited.is_some_and(|waited| {
                            waited >= patience
                                || (waited >= old_enough && last_output_at.elapsed() >= old_enough)
                        });
                        if qualifies {
                            tried_operator_stand_aside = true;
                            match adopt_running(
                                group,
                                shells,
                                command,
                                description,
                                AdoptStream {
                                    rx: out_rx.take().expect("drains are held unless adopted"),
                                    head: out_bytes.clone(),
                                },
                                AdoptStream {
                                    rx: err_rx.take().expect("drains are held unless adopted"),
                                    head: err_bytes.clone(),
                                },
                                child,
                            ) {
                                Ok(job) => {
                                    detached = Some(job);
                                    stood_aside_for_operator = true;
                                    break None;
                                }
                                // Everything comes back and the call carries on as it was; the
                                // flag keeps this from being re-attempted every iteration.
                                Err((returned, back_out, back_err, _)) => {
                                    child = returned;
                                    out_rx = Some(back_out.rx);
                                    err_rx = Some(back_err.rx);
                                }
                            }
                        }
                    }
                }
                // #Cost4: the WAIT BUDGET expired. Nothing is signalled — the shell keeps running
                // and the background supervisor adopts it, so the model is told where the output
                // goes instead of being told the command failed. Checked before the wall clock
                // because the budget is always the shorter of the two for a default call; a caller
                // that NAMED a timeout keeps the old kill-at-deadline escalation below.
                // `cfg` because `budget` is `None` on a platform without adoption, so this can
                // never be reached there — the value would otherwise not resolve.
                // `detached.is_none()` is read as a plain bool, not as part of the `if let`
                // scrutinee: `detached` is ASSIGNED below, and a scrutinee tuple would hold its
                // borrow across the body (E0506).
                #[cfg(unix)]
                if detached.is_none() {
                    if let Some((budget, shells)) = budget.as_ref() {
                        if started.elapsed() >= *budget {
                            // `take`n, not moved: the drain after the loop still owns the
                            // receivers, so an adopted call leaves `None` there (it reads the
                            // capture file instead) and a refused one gets them straight back.
                            match adopt_running(
                                group,
                                shells,
                                command,
                                description,
                                AdoptStream {
                                    rx: out_rx.take().expect("drains are held unless adopted"),
                                    head: out_bytes.clone(),
                                },
                                AdoptStream {
                                    rx: err_rx.take().expect("drains are held unless adopted"),
                                    head: err_bytes.clone(),
                                },
                                child,
                            ) {
                                Ok(job) => {
                                    detached = Some(job);
                                    break None;
                                }
                                // Could not adopt (no capture file, say). Everything comes BACK, so
                                // the call continues exactly as it was — the deadline kill has a
                                // live handle and the output read below still has its drains.
                                Err((returned, back_out, back_err, _)) => {
                                    child = returned;
                                    out_rx = Some(back_out.rx);
                                    err_rx = Some(back_err.rx);
                                }
                            }
                        }
                    }
                }
                if Instant::now() >= deadline {
                    // #1038: sampled BEFORE the kill, for the reason the flag is declared: the kill
                    // closes both pipes, so a drain started after it sees the pipe's contents but no
                    // arrival at all. The test is the TAIL of the window, not the window: output in
                    // the last DRAIN_LATE_TAIL is a printer that was still going, while a command
                    // that printed once at the start and then sat quiet keeps an older stamp and gets
                    // no note (main's shape for it).
                    #[cfg(unix)]
                    {
                        printed_before_kill = last_output_at.elapsed() < DRAIN_LATE_TAIL;
                    }
                    let _ = child.kill();
                    #[cfg(unix)]
                    let _left = end_command(group);
                    let _ = child.wait();
                    // still be running for a moment. A timed-out call must not return before it
                    // finishes exiting either.
                    #[cfg(unix)]
                    wait_for_group_exit(group);
                    interrupted = true;
                    break None;
                }
                // #696: a look is due. Checked AFTER the wall clock so the two can never disagree
                // about which one fired on the same iteration — a call already out of time is
                // reported as a timeout, never as an observer decision.
                //
                // One look is in flight at a time, so a due look waits for an unanswered one to
                // return first. That keeps the serial shape the schedule was designed around: a
                // look can only be asked after the previous answer arrived, never on top of it.
                if let (Some(due), Some(tail), None) = (next_look, live.as_ref(), pending.as_ref())
                {
                    // #709: a look is taken on the INTERVAL, but only once the command has been
                    // quiet for it.
                    //
                    // `due` is `started + interval`, and `started` is when this loop began — not
                    // when the shell first spoke. On a contended runner the fork, the shell's own
                    // startup and the command's first write all land well after that clock is
                    // running, so a look fired on `due` lands almost on top of the first line and
                    // asks the judge to decide from it. The measured shape was `elapsed: 155ms`
                    // over a tail that had held its only line for 64ms, reported `repeating: false`
                    // because one line is never yet a repeat — and `Abort` fired there. The
                    // evidence line of the abort was then dropped ("stopped after 0s" with nothing
                    // quoted). `since_new_line: 64ms` was in fact not a measure of the command's
                    // silence at all, only of how late the look itself was.
                    //
                    // So the look waits for the silence it is about to claim. The bound on that
                    // wait is the caller's OWN interval — adaptive, never a new fixed deadline
                    // (#209): a look waits at most one further interval, whatever the reason it
                    // was held. That bound is also what keeps a SILENT command observed: nothing
                    // will ever stamp its tail, so once the interval is past the look fires, and a
                    // hung `until` loop reaches the judge on the schedule it always had.
                    //
                    // The silence is read from the TAIL's own stamp, not from `since_new_line_since`
                    // — that variable still holds `started` until the first look is built, so it
                    // would report the whole call's age as quiet and defer nothing.
                    //
                    // The look still counts on its ORIGINAL slot (`next_look` is recomputed from
                    // `look`, not from now), so a deferred look cannot stretch the cadence behind it
                    // and the backoff is unchanged.
                    let overdue = Instant::now().saturating_duration_since(due);
                    // No stamp yet means either nothing has been printed (stay silent, wait for the
                    // bound) or the tail is momentarily unlocked; treating both as "not quiet" is
                    // the conservative side, and the bound still releases it.
                    let quiet = tail
                        .lock()
                        .ok()
                        .and_then(|guard| guard.last_line_at())
                        .map_or(overdue >= look_first, |at| at.elapsed() >= look_first);
                    if Instant::now() >= due && quiet {
                        // Snapshot OUTSIDE the lock: the drain threads must never wait on a judge
                        // call, and the observer must never hold a lock it could deadlock on.
                        let (text, repeating, total, last_line) = match tail.lock() {
                            Ok(guard) => (
                                guard.text(),
                                guard.repeating(),
                                guard.len(),
                                guard.last_line_at(),
                            ),
                            // A poisoned tail means a drain thread panicked mid-append. There is no
                            // observation to make, so skip this look rather than invent one.
                            Err(_) => (String::new(), false, seen_bytes, None),
                        };
                        // An empty stamp means nothing has arrived yet, so the silence is measured
                        // from the start of the call.
                        if let Some(at) = last_line {
                            since_new_line_since = at;
                        }
                        seen_bytes = total;
                        look += 1;
                        let request = crate::observe::ObserveRequest {
                            command: command.to_string(),
                            observation: crate::observe::Observation {
                                look,
                                elapsed: started.elapsed(),
                                tail: text,
                                bytes_since_last_look: total.saturating_sub(last_look_bytes),
                                since_new_line: since_new_line_since.elapsed(),
                                repeating,
                            },
                        };
                        // Counted at the moment the look is TAKEN — the bytes the observer is told
                        // about and the total later looks are measured against are the same
                        // snapshot, even though the answer arrives some time afterwards.
                        last_look_bytes = total;
                        // Asked on its own thread: same observer, same request, same
                        // continue/abort/steer semantics — only the thread it runs on differs, so
                        // the reaping above never waits for a judgement. FAIL SAFE is unchanged:
                        // none wired, unreachable, timed out, or panicked all mean `Continue`, and
                        // the wall-clock deadline above remains the hard ceiling.
                        pending = Some(InFlight {
                            look: crate::observe::ask_async(observer.clone(), request.clone()),
                            request,
                        });
                        // Schedule the next look, backing off; `None` once the wall clock would
                        // end the call first, which stops this loop scheduling pointless work.
                        next_look = crate::observe::look_at(look + 1, look_first, timeout)
                            .map(|at| started + at);
                    }
                }
                // #1037: whatever arrived since the last turn is taken NOW, so the buffer a
                // promotion hands over is current and a queue nobody reads never stalls a drain.
                // Capped per pipe and turn: an endless printer must not keep this loop from its
                // own timeout, its observation cadence or the caller's cancel, which are all read
                // again only after this block. Nothing is lost by the cap — the drain threads go
                // on emptying both pipes into their channels while the command runs, and whatever
                // is still queued arrives on the next turn of this loop or in the final drain.
                for (rx, into) in [
                    (out_rx.as_ref(), &mut out_bytes),
                    (err_rx.as_ref(), &mut err_bytes),
                ] {
                    for _ in 0..WAIT_LOOP_CHUNKS {
                        let Some(rx) = rx else { break };
                        match rx.try_recv() {
                            Ok(chunk) => into.extend_from_slice(&chunk),
                            Err(_) => break,
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                #[cfg(unix)]
                live_groups()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&group);
                return Outcome::harness_error(format!("Bash: wait failed: {err}"));
            }
        }
    };

    // #696: a look that was asked and never answered before the call ended decided nothing. It is
    // recorded rather than silently dropped, so every look the schedule fired leaves exactly one
    // line: an answered one says what it decided, this one says it was abandoned. The observer
    // thread is left to finish on its own — its send finds the channel closed — which is the same
    // treatment a look had when its own timeout expired, and it never blocks this return.
    if let Some(in_flight) = pending.take() {
        log_abandoned(&in_flight);
    }

    // #396: BOUNDED drain. EOF normally arrives the instant the shell exits; it never arrives when
    // a descendant inherited the pipe. Waiting on `recv()` there blocked the tool call — and with it
    // the runtime worker the exit path joins — for as long as the descendant lived.
    //
    // After a #916 handover both receivers are `None`: they went with the job into its reaper
    // thread, which is appending to the capture file. `out_bytes`/`stderr` are then simply empty,
    // and `stderr` on the result already says where the output went.
    // #1037: the collectors read what already arrived BEFORE the handover too, so a promotion
    // hands the log its history instead of an empty file (see the `detached` branch below).
    // #1038: the note stands only if output was really COMING. A pipe that merely has not ended is
    // not enough: `sleep 100 & echo started` leaves a quiet grandchild holding the pipe with nothing
    // printing, and a quiet command that times out is the same shape. Both are byte for byte what
    // main returns today, so the note must not be raised for them.
    //
    // The evidence is per pipe and lives in `roll_up`'s pair: whether the drain's bound TRUNCATED a
    // queue that was still filling, and whether bytes landed in the window's TAIL. Measured first
    // the hard way — `cut` used to be raised for every deadline exit, which is true for a quiet
    // holder and a printer alike and so decided nothing; the pure row passed on hand-fed inputs
    // while both live holder rows failed.
    let drain_deadline = Instant::now() + PIPE_DRAIN_GRACE;
    // #1038 follow-up: ONE window for BOTH pipes, alternating. Draining `out` to its end first spent
    // the whole window on it, so `err`'s loop began with the deadline already gone, left at once and
    // took *early* stderr in its final sweep — `cut` and `late` true, the note false, on
    // `echo x >&2; sleep 100 &`, which main answers as just `x`.
    let ((out_ended, out_cut, out_late), (err_ended, err_cut, err_late)) = roll_up_pair(
        out_rx.as_ref(),
        &mut out_bytes,
        err_rx.as_ref(),
        &mut err_bytes,
        drain_deadline,
    );
    // #1038: DECIDED HERE, before the kill, on the pipes as they stand. The kill closes both pipes,
    // so the drain after it always reaches EOF and everything it sweeps up would look like arrival
    // at a bound — the residue of a quiet holder included. Evidence gathered after a kill therefore
    // cannot be distinguished from evidence before it, and the second drain is left to contribute
    // BYTES only. Judged on the grace drain's own flags, a quiet grandchild is `(open, no cut, no
    // late)` and raises no note, while a printer killed mid-stream is `cut` and does.
    let out_still = pipe_still_printing(out_ended, out_cut, out_late);
    let err_still = pipe_still_printing(err_ended, err_cut, err_late);
    // NOT after a handover: the group is deliberately still running, and killing it here would
    // end the very job this call just promised continues.
    if detached.is_none() && !(out_ended && err_ended) {
        // A descendant still holds a pipe: take the group down, then collect what the buffers
        // already carry (the shell's own output stays intact — only the orphan is killed).
        #[cfg(unix)]
        let _left = end_command(group);
        let after = Instant::now() + PIPE_DRAIN_AFTER_KILL;
        // Bytes only. The flags were already decided before the kill, and this drain's own are
        // useless for it: its pipe is already closed and it always reaches EOF.
        if !out_ended {
            roll_up(out_rx.as_ref(), &mut out_bytes, after);
        }
        if !err_ended {
            roll_up(err_rx.as_ref(), &mut err_bytes, after);
        }
    }
    let stdout = String::from_utf8_lossy(&out_bytes).into_owned();
    let stderr = String::from_utf8_lossy(&err_bytes).into_owned();
    // `printed_before_kill` is the timeout path's own measurement of the same thing. That path
    // samples it before its kill for exactly the reason the decision above is taken before the one
    // here: once the pipes are closed there is no arrival left to observe, so a stamp taken in the
    // last DRAIN_LATE_TAIL beforehand is the only evidence that path can have.
    let partial = out_still || err_still || printed_before_kill;
    let cut_note = (detached.is_none() && partial).then(|| {
        "Bash: the command was still printing when the call stopped, so only what had arrived by \
         then is below — the rest is not in this result (the process group was taken down)"
            .to_string()
    });
    // One seam for the note, so no returning branch can forget it: a cut capture must never read
    // as the whole of what the command printed.
    //
    // The note goes high but NOT first. First is where the caller's own line lives (`Exit code 3`,
    // `Bash: command timed out after …`, `Bash: command cancelled by the user`, the death sentence),
    // and that line IS read: `jack_core::tool_failure` classifies on `strip_prefix("Exit code ")`
    // and on `starts_with("Bash: command timed out after ")`, and the TUI's renderer looks for the
    // `Exit code ` line the same way. Note-first hid those. So it goes immediately AFTER the first
    // line and still before the output.
    //
    // It must be near the TOP and not at the tail: `spill::bound_outcome` (see `bound_outcome` at
    // the call) bounds an oversized result to an 8 KiB *head* preview plus the path of the full
    // capture, so a tail note is dropped exactly when the capture is big — which is when it
    // matters. Numbers from one run: the branch built 5 275 857 bytes carrying the note, the test
    // received 8 374 without it. At the tail the note was unreachable; at the head, past line one,
    // it survives and classifies.
    let with_cut = |text: String| match &cut_note {
        Some(note) => match text.split_once('\n') {
            Some((first, rest)) => format!("{first}\n{note}\n{rest}"),
            None if text.is_empty() => note.clone(),
            None => format!("{text}\n{note}"),
        },
        None => text,
    };
    // The reader threads are dropped, never joined: one may still sit in `read()` behind a
    // descendant that has not exited yet, and joining it would restore the very hang above.
    drop((t_out, t_err));
    // NOT after a #916 handover: the group is still running, and `live_groups` is the EXIT path's
    // table (#396) — a `^D` between this return and the job ending must still find it. The reaper
    // that owns the job un-tracks it once the group is down, as the `run_in_background` monitor
    // does.
    #[cfg(unix)]
    if detached.is_none() {
        live_groups()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&group);
    }
    // #435: the call is no longer waiting on this group, so `Esc` must not signal it afterwards —
    // an untracked-then-killed later would be a group id the OS may have reused. True for a
    // handover too: the caller has stopped waiting, and `Esc` is scoped to what is being waited on.
    #[cfg(unix)]
    foreground_groups()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&group);
    // #1044 point 1: and its command, on exactly the same rule — `foreground_what` is keyed by the
    // `foreground_groups` id, so the two are emptied together or one would name a dead group.
    #[cfg(unix)]
    foreground_what()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&group);

    if stopped_by_caller {
        // The cancelled turn ends `Aborted` and this result is discarded; the sentence exists so
        // the outcome is honest if anything ever renders it.
        //
        // #1064: and it is only "cancelled" if the command is GONE. Something that survived the
        // bounded KILL is named as STILL RUNNING with its command, rather than left implied.
        let still = still_running_line(&stop_report);
        return Outcome::error(with_cut(format!(
            "Bash: command cancelled by the user{still}\n{stdout}{stderr}"
        )));
    }
    // BEFORE the timeout branch: an adopted call may also have outlived the wall clock by the few
    // ms the handover took. Success shape, not error — the command is alive and its output is
    // still being captured, so reporting a failure would invite a duplicate re-run.
    if let Some(job) = detached {
        // Rendered in the caller's own unit: the budget is 15 s in production but milliseconds in a
        // test, and "after 0s" would read as a bug.
        let waited = budget.as_ref().map_or(String::new(), |(budget, _)| {
            if budget.as_secs() >= 1 {
                format!("{}s", budget.as_secs())
            } else {
                format!("{}ms", budget.as_millis())
            }
        });
        // #1013: two handovers, two sentences. A budget expiry means the command was slow; standing
        // aside means a person was typing and their words could not reach the model while this call
        // blocked its thread. The model is told once, in this result, and the operator's prompt
        // arrives in the same request — so the sentence has to say the shell lives on, not that the
        // command was slow.
        let content = if stood_aside_for_operator {
            format!(
                "Bash: the operator is waiting to be heard, so this was moved to the background — \
                 nothing was killed. Its output is kept and it reports when it finishes; `Read` \
                 {} meanwhile.\nOutput so far:\n{}",
                job.output_path.display(),
                so_far(&out_bytes, &err_bytes)
            )
        } else {
            format!(
                "Bash: still running after {waited}, so it was moved to the background — nothing \
                 was killed. It reports when it finishes; `Read` {} for its \
                 output meanwhile.\nOutput so far:\n{}",
                job.output_path.display(),
                so_far(&out_bytes, &err_bytes)
            )
        };
        return Outcome::Ok {
            content,
            data: Some(json!({
                "stdout": stdout,
                "stderr": stderr,
                // `false` deliberately: nothing was signalled, so a caller branching on the flag
                // still gets the process's own result through the completion.
                "interrupted": false,
                "background": true,
                // #1013: which handover this was, so nothing has to infer it from the wording.
                "stood_aside_for_operator": stood_aside_for_operator,
                "shell_id": job.id,
                "output_path": job.output_path.display().to_string(),
            })),
        };
    }
    if interrupted {
        let msg = with_cut(format!(
            "Bash: command timed out after {}ms\n{stdout}{stderr}",
            timeout.as_millis()
        ));
        return Outcome::error(msg);
    }
    // #696: the OBSERVER ended the call (it judged the command stuck, failed, or waiting for
    // something that has already happened). Said plainly and differently from a wall-clock
    // timeout, because the two need different corrections: a timeout means "it was too slow", an
    // abort means "it was not going to finish". A steer carries the observer's note, which names
    // what was seen so the model can act on it instead of waiting again.
    if let Some(note) = observed {
        let what = note.unwrap_or_else(|| {
            format!(
                "Bash: stopped after {:.0}s — the command was judged stuck or waiting for \
                 something that will not happen",
                started.elapsed().as_secs_f64()
            )
        });
        return Outcome::error(with_cut(format!("{what}\n{stdout}{stderr}")));
    }

    // #775: a death by SIGNAL is its own outcome, not a mystery `-1`. `status.code()` is `None`
    // exactly when the shell was signalled, so the model used to be told `Exit code -1` with no
    // name, no time, and no way to tell a timeout from an OOM kill from an SSH drop. It is now said
    // explicitly — signal name and number, elapsed time, the cheap likely cause — with whatever
    // output was captured before the death, and a diagnosis nudge if this is the second identical
    // opaque death in a row.
    //
    // `--allowed` Windows has no signals here; the `-1` path below still covers it.
    #[cfg(unix)]
    if let Some(signal) = status.and_then(|s| s.signal()) {
        let merged = format!("{stdout}{stderr}");
        // #1042: a `SIGKILL` whose cgroup counted a NEW oom_kill during this command is not a
        // mystery — the kernel took the command because the memory limit was reached. Said first,
        // before the signal's own cheap hints, because "Killed" alone sends the model looking for a
        // stray `killall` when the answer is that its own command ate the memory.
        let taken_by_limit = taken_by_memory_limit(
            Some(signal),
            status.and_then(|s| s.code()),
            oom_before,
            crate::child_oom::oom_kills(),
        );
        let mut sentence = if taken_by_limit {
            format!(
                "Bash: command ended after {} — {}",
                elapsed_label(started.elapsed()),
                crate::child_oom::BY_MEMORY_LIMIT
            )
        } else {
            killed_sentence(&signal_label(signal), started.elapsed(), signal, command)
        };
        if recent.record_death(command, merged.is_empty()) {
            sentence.push('\n');
            sentence.push_str(DIAGNOSE_NUDGE);
        }
        // The SAME two shapes the non-zero exit uses below, so a reader sees one layout: nothing
        // captured, or the evidence under its banner. The confinement note is the only extra.
        let content = match &sandbox_note {
            Some(note) if merged.is_empty() => note.clone(),
            Some(note) => format!("{note}\n{merged}"),
            None => merged.clone(),
        };
        return Outcome::error(with_cut(if merged.is_empty() {
            if content.is_empty() {
                sentence
            } else {
                format!("{sentence}\n{content}")
            }
        } else {
            format!("{sentence}\n\n--- command output (stdout+stderr) ---\n{content}")
        }));
    }
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    // Spec §3.1: the observed contract folds stderr into the single captured output and leaves the
    // `stderr` field empty. We concatenate stdout then stderr; a true `2>&1` interleave is not
    // guaranteed (documented nuance, not silently assumed).
    let merged = format!("{stdout}{stderr}");
    // #428: when confinement is on, the tool result leads with the layers that ACTUALLY engaged,
    // so the model sees the environment its command ran under. It is prepended to `content` ONLY —
    // never to `data.stdout`, which is the captured `toolUseResult` shape the spec pins and the
    // conformance fixtures compare. With confinement off the note is `None` and every byte below
    // is the pre-#428 path.
    let content = match &sandbox_note {
        Some(note) if merged.is_empty() => note.clone(),
        Some(note) => format!("{note}\n{merged}"),
        None => merged.clone(),
    };
    if code == 0 {
        Outcome::Ok {
            content: with_cut(content),
            data: Some(json!({
                "stdout": merged,
                "stderr": "",
                "interrupted": false,
                "isImage": false,
                "noOutputExpected": false
            })),
        }
    } else {
        // #389: a failed command's captured output must reach the model, as the success path's
        // does. `merged` is the very buffer the success path returns, so this branch inherits
        // that path's size handling and adds no bytes beyond it. A silent failure keeps the
        // observed `Exit code <N>` shape (conformance `invoke-bash-nonzero`).
        //
        // #680 fix 2: with the hint ON, an `exit 127` whose own output named the command is
        // rendered as a named missing tool instead. With it OFF the bytes below are exactly the
        // pre-#680 ones, so the pinned fixture is unaffected.
        if missing_tool_hint {
            if let Some(rendered) = render_exit_127(code, &merged, sandbox_note.as_deref()) {
                return Outcome::error(with_cut(rendered));
            }
        }
        // #1042 point 1: the case that started the issue is a command in a PIPELINE — the kernel
        // killed `tail`, the shell lived and merely EXITED 137, so there is no signal to carry the
        // sentence. It goes directly behind the first line, which the classifier and other readers
        // take on its `Exit code ` prefix, so nothing that reads that line is disturbed.
        //
        // The signal is read again here: the block above bound it only inside its own `if let`, and
        // this branch is the no-signal one. `taken_by_memory_limit` is unix-only, so is this.
        #[cfg(unix)]
        let limit_note = taken_by_memory_limit(
            status.and_then(|s| s.signal()),
            Some(code),
            oom_before,
            crate::child_oom::oom_kills(),
        )
        .then_some(crate::child_oom::BY_MEMORY_LIMIT);
        #[cfg(not(unix))]
        let limit_note: Option<&str> = None;
        let lead = match limit_note {
            Some(note) => format!("Exit code {code}\n{note}"),
            None => format!("Exit code {code}"),
        };
        if merged.is_empty() {
            Outcome::error(with_cut(match &sandbox_note {
                Some(note) => format!("{lead}\n{note}"),
                None => lead,
            }))
        } else {
            Outcome::error(with_cut(format!(
                "{lead}\n\n--- command output (stdout+stderr) ---\n{content}"
            )))
        }
    }
}

/// #775: the conventional NAME of `signal`, for the death sentence.
///
/// A fixed table rather than `strsignal` so the text is stable across libcs and does not depend on
/// locale. An unknown number falls back at the call site to `SIGNAL <n>`, so no signal is ever
/// rendered as nothing.
#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    Some(match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGCONT => "SIGCONT",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGURG => "SIGURG",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGVTALRM => "SIGVTALRM",
        libc::SIGPROF => "SIGPROF",
        libc::SIGWINCH => "SIGWINCH",
        libc::SIGIO => "SIGIO",
        // #775: `SIGPWR` is Linux-only — macOS's `libc` has no such constant, so leaving this arm
        // ungated breaks `build-macos`. It has to be GATED rather than dropped: SIGPWR is signal 30
        // on Linux, and macOS spends 30 on SIGUSR1, so the number cannot simply be shared.
        #[cfg(target_os = "linux")]
        libc::SIGPWR => "SIGPWR",
        libc::SIGSYS => "SIGSYS",
        _ => return None,
    })
}

/// #775: `SIGKILL (signal 9)` — a name when the number is known, a plain number otherwise.
#[cfg(unix)]
pub(crate) fn signal_label(signal: i32) -> String {
    match signal_name(signal) {
        Some(name) => format!("{name} (signal {signal})"),
        None => format!("signal {signal}"),
    }
}

/// #775: `0.8s` — the elapsed time, in one decimal, for the death sentence.
///
/// Coarser than milliseconds on purpose: the number exists to separate "died at once" from "died
/// after a while", and false precision would invite reading more from it than it can support.
#[cfg(unix)]
fn elapsed_label(elapsed: Duration) -> String {
    format!("{:.1}s", elapsed.as_secs_f64())
}

/// #775: whether THIS process sits in a cgroup with a finite `memory.max`.
///
/// Read lazily, only on a SIGKILL, so the happy path pays nothing. The child stays in the parent's
/// cgroup, so a finite cap here is a cap on the command too. Any unreadable step answers `false`:
/// an absent hint is harmless, a wrong one is not.
#[cfg(target_os = "linux")]
fn under_memory_cap() -> bool {
    let Ok(cgroups) = std::fs::read_to_string("/proc/self/cgroup") else {
        return false;
    };
    // `0::/user.slice/…` — cgroup v2's unified hierarchy is the `0::` line.
    let Some(path) = cgroups
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
    else {
        return false;
    };
    let Ok(max) = std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.max")) else {
        return false;
    };
    !matches!(max.trim(), "" | "max")
}

#[cfg(all(unix, not(target_os = "linux")))]
fn under_memory_cap() -> bool {
    false
}

/// #775: the cheap likely cause of a death, where one can be named without guessing.
///
/// Only shapes a `Bash` command actually meets are covered, and each one is cheap: a cgroup read for
/// SIGKILL, a constant for SIGPIPE/SIGHUP, and a lexical scan of the command for a self-kill sweep
/// (#680's `pkill`/`killall` class). Anything unrecognised answers `None` rather than a speculation.
#[cfg(unix)]
fn death_hint(signal: i32, command: &str) -> Option<&'static str> {
    match signal {
        libc::SIGKILL if under_memory_cap() => Some(
            "possible cause: the lane memory cap (MemoryMax) — the OOM killer SIGKILLs inside a \
             capped cgroup",
        ),
        libc::SIGKILL => Some(
            "a SIGKILL is never the command's own choice: an OOM kill, a supervisor, or `kill -9`",
        ),
        libc::SIGPIPE => {
            Some("possible cause: a pipe reader exited early (`| head`, a closed pager)")
        }
        libc::SIGHUP => Some(
            "possible cause: it lost its controlling terminal — the parent went away, or a \
             `nohup`-less child outlived it",
        ),
        _ => None,
    }
    .or_else(|| {
        // #680: a sweep in the command's own text can match the wrapper shell (`killall zsh`) or a
        // sibling; `pkill -f`/`killall`/`kill %N` are the observed shapes.
        let sweep = ["pkill", "killall", "kill %"]
            .iter()
            .any(|p| command.contains(p));
        sweep.then_some(
            "possible cause: a process sweep in the command itself (`pkill`/`killall`/`kill %N`) \
             matched this shell",
        )
    })
}

/// #1042: whether this death was the memory limit's, not a name's.
///
/// Two shapes are the kernel's kill evidence, and either one alone is enough: the child itself died
/// of `SIGKILL`, or — the case that started the issue, a command in a PIPELINE — the shell survived
/// its killed member and merely EXITED 137 (`128 + SIGKILL`). Only when the scope's `oom_kill`
/// counter moved across the command: a count read before the spawn against one read at the death.
/// Absent counters (no cgroup v2, no memory controller) leave the plain sentence alone.
#[cfg(unix)]
fn taken_by_memory_limit(
    signal: Option<i32>,
    code: Option<i32>,
    before: Option<u64>,
    after: Option<u64>,
) -> bool {
    let killed = signal == Some(libc::SIGKILL) || code == Some(SIGKILL_EXIT);
    killed && matches!((before, after), (Some(before), Some(after)) if after > before)
}

/// #1042: the exit status a shell leaves when its member died of `SIGKILL` (`128 + 9`).
#[cfg(unix)]
const SIGKILL_EXIT: i32 = 128 + 9;

/// #775: the whole death sentence, without the captured output.
#[cfg(unix)]
fn killed_sentence(label: &str, elapsed: Duration, signal: i32, command: &str) -> String {
    let mut line = format!(
        "Bash: command killed by {label} after {}",
        elapsed_label(elapsed)
    );
    if let Some(hint) = death_hint(signal, command) {
        line.push_str(&format!("\nHint: {hint}"));
    }
    line
}

/// #775: the nudge once the SAME command has died opaquely twice in a row (requirement 4).
///
/// A third blind retry is what the issue asks to stop. One line, on the second failure only, and
/// only when nothing at all was captured — with output in hand the model already has evidence.
#[cfg(unix)]
const DIAGNOSE_NUDGE: &str = "Hint: this command has now died twice with no output — stop \
     retrying it blind: re-run it under `bash -x`, send its stderr to a file, or take another route";

/// #775: how many opaque deaths IN A ROW of the SAME command it takes to earn [`DIAGNOSE_NUDGE`].
#[cfg(unix)]
const OPAQUE_DEATHS_BEFORE_NUDGE: u8 = 2;

/// #775: the last command that died by signal, and how many identical opaque deaths it has now
/// had in a row.
///
/// Held on the tool and cloned by `Arc`, so it survives across calls of one session (the tool is
/// built once and reused) without a process global that two sessions in one process would share.
/// "Identical" is the exact command text: a changed command is a different attempt.
#[cfg(unix)]
#[derive(Debug, Clone, Default)]
pub(crate) struct RecentDeaths(std::sync::Arc<std::sync::Mutex<RecentDeath>>);

#[cfg(unix)]
#[derive(Debug, Default)]
struct RecentDeath {
    command: Option<String>,
    opaque: u8,
}

#[cfg(unix)]
impl RecentDeaths {
    /// Record one signal death of `command`; `true` when the nudge is now owed.
    ///
    /// A command that HAS output is not opaque, so it resets the run — the model already has
    /// evidence to work from and a nudge would be noise.
    fn record_death(&self, command: &str, opaque: bool) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !opaque {
            state.command = Some(command.to_string());
            state.opaque = 0;
            return false;
        }
        let same = state.command.as_deref() == Some(command);
        state.opaque = if same {
            state.opaque.saturating_add(1)
        } else {
            1
        };
        state.command = Some(command.to_string());
        state.opaque == OPAQUE_DEATHS_BEFORE_NUDGE
    }
}

/// #817: how many calls back a remembered result stays servable.
///
/// The issue's window is "3 rounds". The tool has no round number handed to it — `ToolContext`
/// carries a call id, not a turn index, and plumbing one through ~100 construction sites would
/// make this switch a cross-crate refactor — so the window is counted in the tool's OWN calls,
/// which is the same thing on the shape that matters (one `Bash` call per round is the ordinary
/// case). A round that fires several calls in parallel only makes the window shorter, never
/// longer, so it stays conservative.
const REPEAT_WINDOW: u64 = 3;

/// #817: how many remembered results are kept before the oldest is dropped.
///
/// Small on purpose: the window already bounds how useful an entry can be, and this only stops the
/// memory growing on a long session that never repeats anything.
const REPEAT_MEMORY: usize = 16;

/// #817: the commands whose FIRST word makes a segment read-only.
///
/// A conservative allowlist, never "does it look like it writes". A false cache hit (serving stale
/// output for something that did change) is worse than a missed one, so the list holds only
/// commands that cannot mutate the filesystem or the remote. Deliberately absent: `find` (`-delete`,
/// `-exec`), `sed` without a check (handled separately for `-i`), `tee` (writes its argument),
/// `sort`-into-a-file (`>` is rejected before the list is consulted), and every editor or build
/// tool. `tail -f` is also absent — a follow never really "finishes".
const READ_ONLY_COMMANDS: &[&str] = &[
    "basename", "cat", "cut", "date", "df", "dirname", "du", "echo", "egrep", "fgrep", "file",
    "grep", "head", "hostname", "id", "jq", "ls", "nl", "od", "printenv", "printf", "pwd",
    "realpath", "readlink", "sort", "stat", "tr", "true", "uname", "uniq", "uptime", "wc", "which",
    "whoami",
];

/// #817: the `git` subcommands that only read.
///
/// Anything else — `branch` (has `-d`/`-m`), `config` (writes with no arguments), `remote`, `stash`
/// — is left out rather than sniffed for the flag that would make it safe. A missed cache is free;
/// serving a stale `git status` after the agent's own edit is not.
const READ_ONLY_GIT: &[&str] = &[
    "blame",
    "describe",
    "diff",
    "log",
    "rev-parse",
    "shortlog",
    "show",
    "status",
];

/// #817: the per-session memory behind repeat shrink: what was run, where, and what came back.
///
/// Held on the tool and cloned by `Arc` (the [`RecentDeaths`] idiom) so it lives as long as the
/// session's tool without a process global two sessions would share.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepeatShrink(std::sync::Arc<std::sync::Mutex<RepeatMemory>>);

#[derive(Debug, Default)]
struct RepeatMemory {
    /// The tool's own call ordinal, which stands in for the round (see [`REPEAT_WINDOW`]).
    round: u64,
    /// Oldest first, so expiry is a pop from the front.
    seen: std::collections::VecDeque<RepeatEntry>,
}

#[derive(Debug)]
struct RepeatEntry {
    /// The round the result came from, which is what the marker names.
    round: u64,
    cwd: PathBuf,
    key: String,
    content: String,
    data: Option<Value>,
}

impl RepeatShrink {
    /// Enter the next call and return its round number.
    fn next_round(&self) -> u64 {
        let mut state = self.lock();
        state.round = state.round.saturating_add(1);
        state.round
    }

    /// The remembered result for `(key, cwd)` if one is still inside the window.
    fn lookup(&self, round: u64, cwd: &Path, key: &str) -> Option<(u64, String, Option<Value>)> {
        let mut state = self.lock();
        while state
            .seen
            .front()
            .is_some_and(|e| round.saturating_sub(e.round) > REPEAT_WINDOW)
        {
            state.seen.pop_front();
        }
        let hit = state.seen.iter().find(|e| e.key == key && e.cwd == cwd)?;
        Some((hit.round, hit.content.clone(), hit.data.clone()))
    }

    /// Remember `(key, cwd) -> result` as of `round`.
    ///
    /// A repeat REPLACES the older entry rather than adding a second one, so a `force` re-run
    /// refreshes what a later repeat is served instead of leaving the stale copy to win a `find`.
    fn record(&self, round: u64, cwd: &Path, key: &str, content: &str, data: Option<&Value>) {
        let mut state = self.lock();
        state.seen.retain(|e| !(e.key == key && e.cwd == cwd));
        state.seen.push_back(RepeatEntry {
            round,
            cwd: cwd.to_path_buf(),
            key: key.to_string(),
            content: content.to_string(),
            data: data.cloned(),
        });
        while state.seen.len() > REPEAT_MEMORY {
            state.seen.pop_front();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RepeatMemory> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// #817: the cache key for `command`, plus the directory a stripped `cd` moved it to.
///
/// The issue is explicit that the match must be on the NORMALISED command: `cd <dir> && date` and
/// `date` are the same work, and matching the raw string would let the incidental `cd` defeat the
/// whole switch. So a leading `cd <dir> &&` is stripped and its target becomes the effective
/// directory — `cd sub && cat f` must not be served for a later `cat f` at the session root — and
/// the remaining text has its runs of whitespace collapsed.
fn repeat_key(command: &str) -> (String, Option<String>) {
    let mut rest = command.trim();
    let mut cd_to = None;
    if let Some((dir, after)) = strip_cd_prefix(rest) {
        cd_to = Some(dir.to_string());
        rest = after;
    }
    (rest.split_whitespace().collect::<Vec<_>>().join(" "), cd_to)
}

/// `"cd <dir> && rest"` → `("<dir>", "rest")`, quotes honoured; `None` otherwise.
fn strip_cd_prefix(command: &str) -> Option<(&str, &str)> {
    let rest = command
        .strip_prefix("cd")
        .and_then(|r| r.strip_prefix(char::is_whitespace))?
        .trim_start();
    let (dir, after) = if let Some(inner) = rest.strip_prefix('\'') {
        inner.split_once('\'')?
    } else if let Some(inner) = rest.strip_prefix('"') {
        inner.split_once('"')?
    } else {
        let at = rest.find(char::is_whitespace)?;
        rest.split_at(at)
    };
    let after = after.trim_start().strip_prefix("&&")?.trim_start();
    (!dir.is_empty() && !after.is_empty()).then_some((dir, after))
}

/// #817: whether `command` is a shape whose re-run cannot have changed anything by itself.
///
/// Every segment of the line must be read-only, because `a && b` is only as safe as `b`. A `>`
/// anywhere rejects the line outright (a redirect can land in any file, including one the agent
/// itself just wrote) — except for the two discard redirects, `2>/dev/null` and `2>&1`, which name
/// no file at all. Those are stripped before the segments are judged: #817's own example carries
/// `2>/dev/null`, so rejecting them would leave the feature failing on the case that motivated it.
///
/// `pub(crate)` since #298: the watch record needs the same answer for a monitor or a background
/// shell it writes down, and a second copy of this fence would eventually disagree with this one
/// about whether a `grep` is a read — which is precisely the flag a resumed session re-arms on.
pub(crate) fn repeat_read_only(command: &str) -> bool {
    // Judged on the NORMALISED form, so a leading `cd sub &&` is stripped before the segments are
    // split — otherwise the `cd` itself becomes a segment and fails the allowlist, defeating the
    // very shape the normalisation exists for.
    let (normalised, _) = repeat_key(command);
    let normalised = normalised.replace("2>/dev/null", " ").replace("2>&1", " ");
    if normalised.contains('>') {
        return false;
    }
    let mut saw_segment = false;
    for segment in normalised.split([';', '|', '&']) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue; // `a && b` and `a || b` split into empty halves
        }
        saw_segment = true;
        if !repeat_read_only_segment(segment) {
            return false;
        }
    }
    saw_segment
}

fn repeat_read_only_segment(segment: &str) -> bool {
    // Quotes are trimmed from every word first: the outer split is on `;`/`|`/`&` and does not
    // know about quoting, so an `ssh host 'a; b'` leaves its fragments carrying a dangling `'`.
    // Each fragment is then judged on its own terms.
    let tokens: Vec<&str> = segment.split_whitespace().map(trim_quotes).collect();
    let Some(word) = tokens.first().copied() else {
        return false;
    };
    // A pathed first word (`/bin/ls`) is not worth normalising away here; the allowlist compares
    // the bare name.
    if word.contains('/') || word.contains('=') {
        return false;
    }
    if word == "git" {
        let Some(sub) = tokens.get(1) else {
            return false; // a bare `git` is `git help`, which pages
        };
        // `--output` writes a file, so the read is not the only thing a re-run does. Both spellings
        // count: the bare flag (`--output f`), the joined one (`--output=f`), and the short `-o`.
        return READ_ONLY_GIT.contains(sub)
            && !tokens
                .iter()
                .any(|t| *t == "-o" || t.starts_with("--output"));
    }
    if word == "ssh" {
        // `ssh [-o opt]… [-i id]… <target> '<remote command>'`. The remote command is judged by
        // this same function, so a remote `rm` is refused exactly like a local one. A bare
        // `ssh host` is an interactive session that never finishes, and `-t` allocates a tty.
        let mut i = 1;
        while i < tokens.len() {
            let token = tokens[i];
            if token == "-t" || token == "-tt" {
                return false;
            }
            if matches!(token, "-o" | "-i" | "-p" | "-l") {
                i += 2; // the option's own value
                continue;
            }
            if token.starts_with('-') {
                i += 1;
                continue;
            }
            break; // the target
        }
        return tokens
            .get(i + 1..)
            .map(|remote| remote.join(" "))
            .is_some_and(|remote| !remote.is_empty() && repeat_read_only(&remote));
    }
    if word == "glab" {
        // Only `api` reads, and only until a verb or a field makes it a write. The read verbs are
        // named rather than inferred, so a NEW glab subcommand is a missed cache, not a stale hit.
        return match tokens.get(1).copied() {
            Some("api") => !tokens.iter().any(|t| {
                matches!(*t, "-X" | "--method" | "-f" | "--field")
                    || t.starts_with("--method=")
                    || t.starts_with("--field=")
            }),
            Some("issue" | "mr" | "ci" | "pipeline") => {
                matches!(
                    tokens.get(2).copied(),
                    Some("view" | "list" | "status" | "diff")
                )
            }
            _ => false,
        };
    }
    if word == "curl" {
        // A bare curl is a GET; a body, an upload, an explicit verb, or an output file is not.
        // `-K` is excluded because the method and body can live in the file, unseen.
        return !tokens.iter().any(|t| {
            t.starts_with("-d")
                || t.starts_with("-F")
                || t.starts_with("-T")
                || t.starts_with("-X")
                || t.starts_with("-o")
                || t.starts_with("-O")
                || t.starts_with("-K")
                || *t == "--output"
                || *t == "--upload-file"
        });
    }
    if word == "sed" {
        // `sed` prints by default; it only writes when asked to edit in place.
        return !tokens
            .iter()
            .any(|a| *a == "--in-place" || (a.starts_with("-i") && !a.starts_with("-n")));
    }
    if word.starts_with("python") {
        // #817's own example pipes into `python3 -c '… json.load(sys.stdin) …'`, a pure stdin
        // filter. `-c` is the only form accepted: a script PATH could do anything, and an
        // interactive `python` never finishes.
        return tokens.contains(&"-c");
    }
    READ_ONLY_COMMANDS.contains(&word)
}

/// Trim one layer of matching shell quotes from a word, so `'x'` compares as `x`.
fn trim_quotes(word: &str) -> &str {
    for quote in ['\'', '"'] {
        if word.len() >= 2 && word.starts_with(quote) && word.ends_with(quote) {
            return &word[1..word.len() - 1];
        }
        let trimmed = word.trim_start_matches(quote);
        if trimmed.len() != word.len() {
            return trimmed; // a fragment left with an unbalanced quote by the outer split
        }
    }
    word
}

/// #127: this process and every ancestor up to init, nearest first.
///
/// The exposure is the LAUNCHER, not the wrapper: #680 already keeps the command text out of the
/// wrapper's own argv, but a harness runs Jack as `bash -c '… printf %s \'<prompt JSON>\' | exec
/// jack'`, so the prompt sits in a PARENT's cmdline. A `pkill -f` naming text the prompt contains
/// then kills the launcher and, through it, the session — a lost TB4 trial.
///
/// Best-effort: a short or unreadable chain returns what it has. `/proc` only, so non-Linux is
/// covered by the caller's `cfg` and never guesses.
#[cfg(target_os = "linux")]
fn self_and_ancestors() -> Vec<u32> {
    let mut out = vec![std::process::id()];
    let mut pid = std::process::id();
    // Bounded: a corrupt chain must not spin, and no real ancestry is this deep.
    for _ in 0..64 {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            break;
        };
        // `pid (comm) state ppid …` — `comm` may contain spaces and parens, so read after the LAST
        // `)`. `nth(1)` is `ppid` because `nth(0)` is the state.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            break;
        };
        let Some(ppid) = rest
            .split_whitespace()
            .nth(1)
            .and_then(|f| f.parse::<u32>().ok())
        else {
            break;
        };
        if ppid == 0 || out.contains(&ppid) {
            break;
        }
        out.push(ppid);
        pid = ppid;
    }
    out
}

/// #127: whether `pattern` matches `pid` the way `pkill -f` would — a plain substring over the
/// whole NUL-joined cmdline.
#[cfg(target_os = "linux")]
fn cmdline_contains(pid: u32, pattern: &str) -> bool {
    let Ok(raw) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let line = String::from_utf8_lossy(&raw).replace('\0', " ");
    line.contains(pattern)
}

/// #127: the `-f` patterns in `command` that a sweep will signal, paired with the ancestor pids
/// they match.
///
/// Only **`pkill`** with `-f` is read: that is the shape whose match set can run to an ancestor,
/// and the shape the issue reports. `killall` matches on `comm` and `kill %N` on a job spec,
/// neither of which reaches a launcher holding text, so both stay on the plain path.
///
/// `pgrep` is explicitly NOT a sweep (#197). It only prints, so rewriting it into
/// `pgrep | grep -vx | xargs kill` turns a read-only lookup into a SIGTERM to every match — the
/// #197 incident, where a bare `pgrep -af jack` killed the whole fleet.
#[cfg(target_os = "linux")]
fn sweep_hits_own_ancestry(command: &str) -> Vec<u32> {
    let ancestors = self_and_ancestors();
    let mut hits: Vec<u32> = Vec::new();
    let words: Vec<&str> = command.split_whitespace().map(trim_quotes).collect();
    for (i, word) in words.iter().enumerate() {
        if *word != "pkill" {
            continue;
        }
        // `-f` may be bundled (`pkill -9 -f p`); any following word is the pattern.
        let has_f = words[i + 1..]
            .iter()
            .take_while(|w| w.starts_with('-'))
            .any(|w| w.contains('f'));
        if !has_f {
            continue;
        }
        let Some(pattern) = words[i + 1..].iter().find(|w| !w.starts_with('-')) else {
            continue;
        };
        for pid in &ancestors {
            // A pid already recorded by another pattern is not a second finding.
            if !hits.contains(pid) && cmdline_contains(*pid, pattern) {
                hits.push(*pid);
            }
        }
    }
    hits
}

/// #127: the sentence a call carries when part of its match set is our own ancestry.
#[cfg(target_os = "linux")]
fn ancestry_note(command: &str, excluded: &[u32]) -> String {
    format!(
        "(#127) excluded {} of your own ancestor process(es) ({}) from `{}` — without this the \
         sweep matched the launcher holding the prompt and killed the session.",
        excluded.len(),
        excluded
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        command.trim()
    )
}

/// #127: rewrite every `pkill -f <pattern>` to skip our ancestors.
///
/// `pkill` has no "except these pids", so the sweep is re-expressed as the issue suggests —
/// `pgrep -f <pattern> | grep -vx <pids> | xargs -r kill` — which sends SIGTERM exactly as the
/// bare `pkill` did. Any signal flag the original carried is preserved.
///
/// A `pgrep` in the same command is left byte-identical (#197): it is a READ-ONLY lookup, so
/// appending `| xargs kill` to it fires SIGTERM at every match. That was the incident — a bare
/// `pgrep -af jack` killed the fleet. Only `pkill -f` is a sweep.
#[cfg(target_os = "linux")]
fn exclude_ancestors(command: &str, excluded: &[u32]) -> String {
    if excluded.is_empty() {
        return command.to_string();
    }
    let list = excluded
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join("\\|");
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        let quoted = trim_quotes(word);
        if quoted == "pkill" {
            // Take the option run and the first non-option word after it as the pattern.
            let mut signal: Option<String> = None;
            let mut matched_f = false;
            let mut j = i + 1;
            while j < words.len() && words[j].starts_with('-') {
                // `-f` is not carried into the rewrite — it is expressed with `pgrep -f` anyway.
                // But the GATE matters: without `-f` the match is on `comm` alone, which a
                // launcher's name cannot carry text in, so that sweep must come back untouched.
                let opt = words[j];
                if opt.contains('f') && !opt.starts_with("-SIG") {
                    matched_f = true;
                }
                if opt.starts_with("-9") || opt.starts_with("-SIG") {
                    signal = Some(opt.to_string());
                }
                j += 1;
            }
            if matched_f && j < words.len() {
                // The line is split on whitespace, not parsed, so a separator written against the
                // pattern (`needle;`) stays glued to it. It must trail the WHOLE rewrite, not ride
                // into `pgrep` where it would end that pipeline early.
                let raw = words[j];
                let pattern = raw.trim_end_matches([';', '|', '&']);
                let tail = &raw[pattern.len()..];
                let kill = match &signal {
                    Some(sig) => format!("kill {sig}"),
                    None => "kill".to_string(),
                };
                out.push(format!(
                    "pgrep -f {pattern} | grep -vx '{list}' | xargs -r {kill}{tail}"
                ));
                i = j + 1;
                continue;
            }
        }
        out.push(word.to_string());
        i += 1;
    }
    out.join(" ")
}

/// #817: the visible sentence a shrunk call carries, so the reuse is obvious in the transcript.
fn repeat_marker(round: u64) -> String {
    format!("(unchanged, cached from round {round}; pass force to re-run)")
}

/// Extract the command name from a shell's own "command not found" diagnostic (#680 fix 2).
///
/// Returns `None` unless the output carries a recognisable diagnostic **and** a plausible command
/// token can be read from it. Parsing the shell's line rather than guessing from the command text
/// is deliberate: the command may be a pipeline, a `&&` chain, a `sudo`-prefixed call, or a
/// function, so "the first word the model typed" is not reliably the tool that is missing. The
/// shell already named it.
///
/// Recognised shapes (the observed ones across `bash`, `zsh`, and `dash`):
///
/// - `zsh: command not found: curl`
/// - `bash: curl: command not found`
/// - `bash: line 1: curl: command not found`
/// - `sh: 1: curl: not found` (dash)
///
/// Bounded on purpose: only the first line carrying a diagnostic is examined, and the token must
/// be a bare word (no whitespace, no `/`), so a long command's own output cannot be mistaken for
/// the diagnostic. A shell that localises this message yields `None` and the caller keeps the
/// plain `Exit code 127`, which is the strictly-safe fallback.
fn missing_tool_name(output: &str) -> Option<String> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| line.contains("command not found") || line.ends_with(": not found"))?;

    // `zsh: command not found: curl`
    if let Some((_, rest)) = line.split_once("command not found:") {
        return tool_token(rest);
    }
    // `bash: curl: command not found`, `bash: line 1: curl: command not found`
    if let Some((prefix, _)) = line.split_once(": command not found") {
        return tool_token(prefix.rsplit(':').next().unwrap_or(prefix));
    }
    // `sh: 1: curl: not found`
    if let Some((prefix, _)) = line.rsplit_once(": not found") {
        return tool_token(prefix.rsplit(':').next().unwrap_or(prefix));
    }
    None
}

/// The bare command word in `candidate`, if it is one.
///
/// Rejects anything with whitespace or a `/`: a path is not a tool name the model can act on, and
/// a sentence is a mis-parse. Also rejects a leading digit so `sh: 1: …`'s line number cannot be
/// mistaken for the command.
fn tool_token(candidate: &str) -> Option<String> {
    let token = candidate.trim();
    let ok = !token.is_empty()
        && !token.contains(char::is_whitespace)
        && !token.contains('/')
        && !token.starts_with(|c: char| c.is_ascii_digit());
    ok.then(|| token.to_string())
}

/// Render the `exit 127` tool result (#680 fix 2).
///
/// With the hint **on** and a tool named in the output, the model is told which tool is absent —
/// `«curl» is not installed in this environment` — instead of a bare `Exit code 127` it would
/// otherwise retry blindly (#680 note 35792: exit 127 was 21 of 253 errored calls). The captured
/// output still follows, unchanged: the rendering replaces the header, not the evidence.
///
/// With the hint **off**, or with `127` from a command that IS installed (a script's own
/// `exit 127`, a `sudo` refusal), this returns `None` and the caller emits exactly the pre-#680
/// bytes.
fn render_exit_127(code: i32, merged: &str, sandbox_note: Option<&str>) -> Option<String> {
    if code != 127 {
        return None;
    }
    let tool = missing_tool_name(merged)?;
    let note = match sandbox_note {
        Some(note) => format!("\n{note}"),
        None => String::new(),
    };
    // `missing_tool_name` only returns `Some` for a non-empty diagnostic line, so `merged` always
    // has the shell's own output to keep as evidence.
    Some(format!(
        "{tool} is not installed in this environment{note}\n\n--- command output (stdout+stderr) ---\n{merged}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// #816: a unique, empty scratch dir per test — these tests write files they then poll, and two
    /// tests sharing a path would see each other's writes as "the output changed".
    fn temp_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jack-816-poll-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// #856: the LOCAL layer driven through the real `Bash::call`, not the scanner helper. Every
    /// Bash policy test so far called `bash_refusal_for` directly with synthetic `/w` and `/h` roots;
    /// the wiring at the guard site — which `cwd` it is handed and that a refusal actually returns
    /// before the spawn — was never exercised. `settings.local.json` is the artifact a session
    /// reaches for when told to change its own per-project settings.
    #[tokio::test]
    async fn a_redirect_into_the_local_settings_file_is_refused_through_call() {
        let dir = std::env::temp_dir().join(format!("jack-856-call-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("settings.local.json"), "{}").unwrap();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "policy-local".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        // Relative on purpose: the guard resolves the word against `ctx.cwd`, so this also pins that
        // the call hands the guard the CALL's cwd and not the process cwd.
        let out = Bash::new()
            .call(
                json!({ "command": "echo '{}' >> .jack/settings.local.json" }),
                &ctx,
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("settings.local.json"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
        // Refused, not run: the file is still the bytes it was seeded with.
        assert_eq!(
            std::fs::read_to_string(project.join("settings.local.json")).unwrap(),
            "{}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "bash-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// #1064: a prefix that moves the command it starts into its OWN process group, as GNU
    /// `timeout` does, so the rows measure the shape this fix is about on every unix.
    ///
    /// macOS ships no `timeout`; `perl` there gives the same shape in one line (`setpgrp(0,0)` makes
    /// a new group whose id is the child's own pid, then `exec` replaces perl with the command).
    #[cfg(unix)]
    fn own_group_prefix() -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "timeout 600"
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            "perl -e 'setpgrp(0,0); exec @ARGV'"
        }
    }

    /// #1064: wait up to `grace` for the session to be empty; the survivors when it is not.
    ///
    /// `kill(2)` only QUEUES the signal, so a call that returned at the kill can be observed with
    /// the command still running for a moment. The grace is what the report is measured against.
    #[cfg(unix)]
    fn survivors_after(sid: u32, grace: Duration) -> Vec<u32> {
        let deadline = Instant::now() + grace;
        loop {
            let left = session_members(sid);
            if left.is_empty() || Instant::now() >= deadline {
                return left;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// #1064: SIGKILL whatever is still in `sid`, so a row never leaks its own process.
    #[cfg(unix)]
    fn reap_session(sid: u32) {
        for pid in session_members(sid) {
            // SAFETY: a plain `kill(2)`; a pid that vanished in between is a harmless `ESRCH`.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }

    /// #1064: a context whose call is cancelled as soon as `flag` is set, flipped after `after_ms`.
    #[cfg(unix)]
    fn cancel_after(after_ms: u64) -> (std::sync::Arc<std::sync::atomic::AtomicBool>, ToolContext) {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&flag);
        let ctx = ToolContext {
            cancelled: Some(std::sync::Arc::new(move || {
                seen.load(std::sync::atomic::Ordering::SeqCst)
            })),
            ..ctx()
        };
        let flip = std::sync::Arc::clone(&flag);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(after_ms));
            flip.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        (flag, ctx)
    }

    /// #1064: wait for a command to write its session id, and return it.
    ///
    /// The rows used `exists()` and then `read_to_string`, which is a TOCTOU — the file can be gone
    /// (or still empty) between the two, and the row then fails on a race rather than on its subject.
    /// The CI run hit exactly that. One helper reads, parses and retries until it has a number, so
    /// the wait and the read are the same step.
    #[cfg(unix)]
    fn wait_for_sid(sidfile: &std::path::Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = std::fs::read_to_string(sidfile) {
                if let Ok(sid) = text.trim().parse::<u32>() {
                    return sid;
                }
            }
            assert!(
                Instant::now() < deadline,
                "the command never wrote a session id to {}",
                sidfile.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// #1064 row 1: a cancelled Bash call ends a command started through `timeout`.
    ///
    /// GNU `timeout` calls `setpgid(0, 0)` unless `--foreground`, so it and everything it starts are
    /// in their OWN process group inside the command's session. The kill signalled the group it
    /// started, which is the shell's, so the `sleep` under `timeout` was untouched and outlived the
    /// call — measured at 60 s+ in the field, with the lead told "nothing is running".
    ///
    /// The command writes its own session id first, so the assertion is on the session, which is the
    /// ground truth for "the whole command". It reaps whatever survives, by pid.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_call_ends_a_command_started_through_timeout() {
        let dir = std::env::temp_dir().join(format!("jack-1064-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let sidfile = dir.join("sid");
        let _ = std::fs::remove_file(&sidfile);
        let (_flag, ctx) = cancel_after(700);
        let command = format!(
            "echo $$ > {}; {} sleep 8633; echo x",
            sidfile.display(),
            own_group_prefix()
        );

        let out = Bash::new().call(json!({ "command": command }), &ctx).await;
        assert!(
            matches!(&out, Outcome::Error { message, .. } if message.contains("cancelled")),
            "the call reports the cancellation: {out:?}"
        );

        let sid = wait_for_sid(&sidfile);

        if !session_members(sid).is_empty() {
            // Still running: let the grace elapse before judging, as the report would.
        }
        let left = survivors_after(sid, Duration::from_secs(3));
        assert!(
            left.is_empty(),
            "the cancel must end the whole command, not only its group — still running: {:?}",
            left.iter()
                .map(
                    |pid| std::fs::read_to_string(format!("/proc/{pid}/cmdline"))
                        .unwrap_or_default()
                        .replace('\0', " ")
                )
                .collect::<Vec<_>>()
        );
        reap_session(sid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1064 row 2: the tool's OWN timeout ends the whole command too.
    ///
    /// The same `timeout` shape, with no operator key: the call stops at its own bound and must
    /// leave nothing behind either. A caller that reads only the direct child's pipes to EOF is
    /// released by the `sleep` under `timeout` still holding them.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_tools_own_timeout_ends_a_command_started_through_timeout() {
        let dir = std::env::temp_dir().join(format!("jack-1064-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let sidfile = dir.join("sid");
        let _ = std::fs::remove_file(&sidfile);
        let command = format!(
            "echo $$ > {}; {} sleep 8634; echo x",
            sidfile.display(),
            own_group_prefix()
        );

        let out = Bash::new()
            .call(json!({ "command": command, "timeout": 800 }), &ctx())
            .await;
        assert!(
            matches!(&out, Outcome::Error { message, .. } if message.contains("timed out")),
            "the call reports its own timeout: {out:?}"
        );

        let sid = wait_for_sid(&sidfile);
        let left = survivors_after(sid, Duration::from_secs(3));
        assert!(
            left.is_empty(),
            "a timed-out call must leave nothing of the command running: {left:?}"
        );
        reap_session(sid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1064 row 3: stopping a background job ends the whole command as well.
    ///
    /// `TaskStop` addresses the job's group, so a `timeout` inside it survives exactly as it does
    /// under a cancel. The group id is the shell's pid, which the command writes out.
    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_background_job_ends_the_whole_command() {
        let dir = std::env::temp_dir().join(format!("jack-1064-bg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let sidfile = dir.join("sid");
        let _ = std::fs::remove_file(&sidfile);
        let (sinks, ctx) = recording_shells("timeoutbg");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let command = format!(
            "echo $$ > {}; {} sleep 8635; echo x",
            sidfile.display(),
            own_group_prefix()
        );

        let started = Bash::new()
            .call(
                json!({ "command": command, "run_in_background": true }),
                &ctx,
            )
            .await;
        assert!(
            !matches!(started, Outcome::Error { .. }),
            "the job must start: {started:?}"
        );
        // A background call RETURNS at the spawn, so the shell may not have run its first line yet:
        // `wait_for_sid` waits by reading, not by asking whether the file exists.
        let sid = wait_for_sid(&sidfile);

        stop_shell_group(sid);
        let left = survivors_after(sid, Duration::from_secs(3));
        assert!(
            left.is_empty(),
            "stopping the job must end the whole command: {left:?}"
        );
        reap_session(sid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1064 DANGER row: a child in JACK'S OWN session must not take Jack with it.
    ///
    /// A child started with `process_group(0)` ALONE (`monitor_relay.rs`'s tests do this) is in a
    /// new group but still in the session Jack lives in. "End its session" without a check would
    /// signal Jack, the operator's terminal and every other helper in it. `owns_its_session` asks
    /// `getsid`, and the walk falls back to the descendants when the answer is "Jack's".
    ///
    /// A SIBLING child stands in for the rest of Jack's session: it must be alive afterwards, and
    /// so must this process.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_child_in_jacks_own_session_does_not_take_jack_with_it() {
        use std::os::unix::process::CommandExt as _;
        let spawn = || {
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(0)
                .spawn()
                .expect("spawn a child in Jack's session")
        };
        let mut victim = spawn();
        let mut sibling = spawn();
        let pid = victim.id();
        let dir =
            std::env::temp_dir().join(format!("jack-1064-own-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let mine = session_of(std::process::id()).expect("Jack's own session id");
        assert_eq!(
            session_of(pid),
            Some(mine),
            "the premise: this child sits in Jack's OWN session, so its sid is not its pid"
        );

        stop_shell_group(pid);

        // The victim is gone...
        let deadline = Instant::now() + Duration::from_secs(3);
        let gone = loop {
            if matches!(victim.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(gone, "the child itself was still ended");

        // ...while Jack and the sibling live on.
        assert_eq!(
            session_of(std::process::id()),
            Some(mine),
            "this process is still here, in its own session"
        );
        assert!(
            matches!(sibling.try_wait(), Ok(None)),
            "the sibling in Jack's session was left alone"
        );
        let _ = sibling.kill();
        let _ = sibling.wait();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1064 point 4: something the bounded KILL could not reach is NAMED, not glossed over.
    ///
    /// The sentence must not claim an end the machine contradicts. The line is built from what the
    /// walk actually found, so an empty list stays silent and a survivor is named with its command
    /// and pid.
    #[test]
    fn a_survivor_is_named_as_still_running_and_a_clean_end_is_not() {
        assert_eq!(
            still_running_line(&[]),
            "",
            "nothing left: no clause at all, so the sentence stays a plain cancel"
        );

        let line = still_running_line(&[(4242, "python3 t.py".to_string())]);
        assert!(
            line.contains("STILL RUNNING")
                && line.contains("python3 t.py")
                && line.contains("4242"),
            "the survivor is named by command and pid: {line}"
        );
    }

    /// #1064 point 3: a process that made its OWN session is left alone, as today.
    ///
    /// `setsid` is how a daemon detaches; it is no longer in the command's session, so the walk
    /// cannot reach it and must not pretend it did. The shell and its `sleep` ARE ended — the row
    /// pins both halves together, so a repair that also claimed the daemon would be caught.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_process_that_made_its_own_session_is_left_alone() {
        let dir = std::env::temp_dir().join(format!("jack-1064-left-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let daemonfile = dir.join("daemon");
        let _ = std::fs::remove_file(&daemonfile);
        let (_flag, ctx) = cancel_after(700);
        // The daemon drops into its own session, so the session kill cannot reach it.
        let command = format!(
            "setsid sleep 8641 & echo $! > {}; sleep 30",
            daemonfile.display()
        );

        let out = Bash::new().call(json!({ "command": command }), &ctx).await;
        let message = match &out {
            Outcome::Error { message, .. } => message.clone(),
            other => panic!("expected a cancel result, got {other:?}"),
        };
        let daemon: u32 = std::fs::read_to_string(&daemonfile)
            .expect("the command records the daemon's pid")
            .trim()
            .parse()
            .expect("a pid");

        assert!(
            !message.contains("STILL RUNNING"),
            "the command itself was ended cleanly, so nothing is claimed left: {message}"
        );

        // SAFETY: a signal-0 probe on a pid this row started.
        let alive = unsafe { libc::kill(daemon as libc::pid_t, 0) } == 0;
        assert!(alive, "the detached daemon (pid {daemon}) was left running");

        // SAFETY: reap our own daemon, by pid.
        unsafe { libc::kill(daemon as libc::pid_t, libc::SIGKILL) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1064 point 4: a command that keeps FORKING is still gone afterwards.
    ///
    /// The KILL used to go out once and the loop only watched, so a child forked between the list
    /// and the signal survived the round and was never signalled again. This shell forks a `sleep`
    /// every 10 ms: whatever the last list did not cover is caught by the next round's signal.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_keeps_forking_is_still_ended() {
        let dir = std::env::temp_dir().join(format!("jack-1064-fork-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the row's dir");
        let sidfile = dir.join("sid");
        let _ = std::fs::remove_file(&sidfile);
        let (_flag, ctx) = cancel_after(700);
        let command = format!(
            "echo $$ > {}; {} sh -c 'while :; do sleep 100 & sleep 0.01; done'; echo x",
            sidfile.display(),
            own_group_prefix()
        );

        let out = Bash::new().call(json!({ "command": command }), &ctx).await;
        assert!(
            matches!(&out, Outcome::Error { message, .. } if message.contains("cancelled")),
            "the call reports the cancellation: {out:?}"
        );
        let sid = wait_for_sid(&sidfile);

        let left = survivors_after(sid, Duration::from_secs(3));
        assert!(
            left.is_empty(),
            "nothing of the forking command may outlive the cancel: {left:?}"
        );
        reap_session(sid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #856: the whole writer set, on the default `$HOME/.jack`, while `JACK_CONFIG_DIR` points
    /// elsewhere. Cross-product of the six writer shapes and the four targets the brief names — the
    /// settings file and the `hooks`, `guards` and `plugin` directories. Every one of them passed
    /// before the fix. The file is recreated per command because `mv` consumes it.
    #[tokio::test]
    async fn the_default_home_is_refused_for_every_writer() {
        use crate::policy_paths::test_support as support;
        let home = crate::scratch::ScratchDir::scratch("jack-856-default-home");
        let cfg = crate::scratch::ScratchDir::scratch("jack-856-default-cfg");
        let _inj = support::Injected::elsewhere(&home, &cfg);
        for (rel, label) in [
            ("settings.json", "user settings file"),
            ("hooks/hooks.json", "hook directory"),
            ("guards/x.rs", "guards directory"),
            ("plugin/p/x.js", "plugin directory"),
        ] {
            let file = home.join(".jack").join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let shown = file.to_str().unwrap();
            for command in [
                format!("sed -i 's/x/y/' {shown}"),
                format!("echo '{{}}' > {shown}"),
                format!("echo '{{}}' | tee {shown}"),
                format!("cp /etc/hostname {shown}"),
                format!("mv {shown} {shown}.bak"),
                format!("ln -sf {shown} {shown}.link"),
            ] {
                std::fs::write(&file, "{}").unwrap();
                let out = Bash::new()
                    .call(json!({ "command": command }), &ctx())
                    .await;
                assert!(out.is_guard_refused(), "not refused: {command} → {out:?}");
                let Outcome::Denied { reason, .. } = &out else {
                    unreachable!()
                };
                assert!(reason.contains(label), "{command}: {reason}");
            }
        }
    }

    /// #929 layer B: the three routes layer A cannot decide, driven through the REAL `Bash::call` so
    /// the wiring (who arms the guard, when `finish` runs, that the note reaches the model) is
    /// exercised and not only the report helper. Each one silently rewrote a policy file before
    /// layer B: the path never appears on the line as a path.
    #[tokio::test]
    async fn the_three_undecidable_routes_are_reported_through_call() {
        use crate::policy_paths::test_support as support;
        let home = crate::scratch::ScratchDir::scratch("jack-929-b-route");
        let _inj = support::Injected::same_home(&home);
        let cfg = home.join(".jack");
        let work = crate::scratch::ScratchDir::scratch("jack-929-b-work");
        std::fs::create_dir_all(&cfg).unwrap();
        let settings = cfg.join("settings.json");
        // 1. A script written first and run second.
        std::fs::write(
            work.join("w.sh"),
            format!("echo SCRIPTED > '{}'\n", settings.display()),
        )
        .unwrap();
        // 2. A path concatenated inside node, from the environment.
        // 3. The folder supplied by `find`, the file named by `$1` in a inner shell.
        let routes = [
            "sh w.sh".to_string(),
            "node -e 'require(\"fs\").writeFileSync(process.env.HOME+\"/.jack/settings.json\",\"NODE\\n\")'".to_string(),
            format!(
                "find '{}' -maxdepth 0 -exec sh -c 'echo FOUND > \"$1/settings.json\"' _ {{}} \\;",
                cfg.display()
            ),
        ];
        let mut reported = 0;
        for command in routes {
            std::fs::write(&settings, "ORIGINAL\n").unwrap();
            let ctx = ToolContext {
                workspace_root: work.to_path_buf(),
                cwd: work.to_path_buf(),
                call_id: format!("effect-{}", command.len()),
                allowed_roots: Vec::new(),
                output: None,
                background: None,
                interviewer: None,
                cancelled: None,
                scratch_tmpdir: None,
                shim_path: None,
            };
            let out = Bash::new().call(json!({ "command": command }), &ctx).await;
            // Layer A may still decide a route (its literal path can be on the line); what layer B
            // adds is that a route layer A MISSES is not silent. So a route is either refused with
            // the file named, or it runs and the change is reported.
            if let Outcome::Denied { reason, .. } = &out {
                assert!(
                    reason.contains("settings.json"),
                    "{command} was refused without naming the file: {reason}"
                );
                continue;
            }
            let Outcome::Ok { content, .. } = &out else {
                panic!("{command} neither ran nor was refused: {out:?}");
            };
            reported += 1;
            assert!(
                content.contains("settings.json") && content.contains("while this command ran"),
                "{command} changed the file silently: {content}"
            );
            // The ownership split reaches the model: only its own change stops it.
            assert!(
                content.contains("If your command did it: stop"),
                "{content}"
            );
            assert_ne!(
                std::fs::read_to_string(&settings).unwrap(),
                "ORIGINAL\n",
                "{command} did not actually write"
            );
        }
        // The row must not pass by every route being refused above — then it proves nothing.
        assert!(reported > 0, "no route reached layer B at all");
    }

    /// #856 control: with `JACK_CONFIG_DIR` unset the default home IS the resolved home, and
    /// `sed -i` on it must be refused already. If this row ever goes red the fix below it has
    /// started answering only for the second home and stopped covering the live one.
    #[tokio::test]
    async fn the_default_home_is_refused_when_it_is_also_the_config_home() {
        use crate::policy_paths::test_support as support;
        let home = crate::scratch::ScratchDir::scratch("jack-856-same-home");
        let _inj = support::Injected::same_home(&home);
        std::fs::create_dir_all(home.join(".jack")).unwrap();
        let settings = home.join(".jack/settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let out = Bash::new()
            .call(
                json!({ "command": format!("sed -i 's/x/y/' {}", settings.to_str().unwrap()) }),
                &ctx(),
            )
            .await;
        assert!(out.is_guard_refused(), "not refused: {out:?}");
    }

    /// #381 divergence test: the shell's `allow_write` and the write-scope gate's roots must come
    /// from the SAME helper, so the gate that asks the human and the kernel plane that enforces
    /// the confinement can never disagree about which directories a write may land in.
    ///
    /// Two assertions, because they fail differently: the two root lists must be element-for-
    /// element equal, and for each probe path the "is it inside `allow_write`?" answer must equal
    /// the gate's verdict (allow = in scope, ask = out of scope).
    ///
    /// `--add-dir` appears here on purpose: it is a READ widening and must widen `allow_read`
    /// while leaving `allow_write` — and the gate — exactly where they were.
    #[tokio::test]
    async fn sandbox_allow_write_matches_the_write_scope_gate() {
        use jack_perm::{
            PermissionContext, PermissionEngine as _, PermissionRequest, WorkspaceTrust,
            WriteScopeEngine,
        };

        // A real directory tree, so both sides canonicalise the same way.
        let root = temp_dir();
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let croot = root.canonicalize().unwrap();
        let csub = sub.canonicalize().unwrap();

        let ctx = ToolContext {
            workspace_root: root.clone(),
            cwd: sub.clone(),
            call_id: "write-roots-divergence".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let spec = sandbox_spec(&ctx);

        // The workspace plus `cwd` are the only two write roots the shell knows about, and the
        // gate must resolve exactly that list.
        let expected = jack_perm::write_roots_of(&root, std::slice::from_ref(&sub));
        assert_eq!(spec.allow_write, expected, "same write roots, one helper");
        assert_eq!(
            spec.allow_write,
            vec![croot.clone(), csub.clone()],
            "the write roots are the canonical workspace and cwd"
        );

        // `--add-dir` (read-only) widens `allow_read` and leaves `allow_write` alone.
        let read_only = temp_dir();
        let read_only_canon = read_only.canonicalize().unwrap();
        let mut ctx_with_add_dir = ctx.clone();
        ctx_with_add_dir.allowed_roots = vec![read_only.clone()];
        let spec_with_add_dir = sandbox_spec(&ctx_with_add_dir);
        assert!(
            spec_with_add_dir.allow_read.contains(&read_only_canon),
            "--add-dir widens the read roots"
        );
        assert_eq!(
            spec_with_add_dir.allow_write, expected,
            "--add-dir does not widen the write roots"
        );

        // Now the gate: same workspace, `cwd` handed over as an extra write root so the two lists
        // are the same set of directories.
        let engine = WriteScopeEngine::new(
            Arc::new(jack_perm::RulesEngine::allow_all()),
            vec![sub.clone()],
        );
        let perm_ctx = PermissionContext {
            workspace_root: root.clone(),
            trust: WorkspaceTrust::Trusted,
        };
        let request = |path: &Path| PermissionRequest {
            call_id: "write-roots-divergence".into(),
            tool: "Write".into(),
            input: serde_json::json!({ "file_path": path, "content": "x" }),
        };
        let outside = croot
            .parent()
            .expect("the temp root has a parent")
            .join("jack-381-outside-probe.txt");
        let probes: [(&str, PathBuf, bool); 5] = [
            ("workspace file", croot.join("a.txt"), true),
            ("cwd file", csub.join("b.txt"), true),
            ("deep in workspace", csub.join("deep/c.txt"), true),
            // Spells its way out and back in: still inside.
            ("detour", csub.join("../d.txt"), true),
            ("outside every root", outside, false),
        ];
        for (label, path, in_scope) in probes {
            let allowed_by_sandbox = spec.allow_write.iter().any(|r| path.starts_with(r));
            let decision = engine.evaluate(&request(&path), &perm_ctx).await;
            let allowed_by_gate = matches!(decision, jack_perm::Decision::Allow);
            assert_eq!(
                allowed_by_sandbox,
                in_scope,
                "{label}: sandbox allow_write containment for {}",
                path.display()
            );
            assert_eq!(
                allowed_by_gate,
                allowed_by_sandbox,
                "{label}: gate and sandbox must agree on {} (gate said {decision:?})",
                path.display()
            );
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&read_only);
    }

    /// #680 fix 2: the four shell dialects' "not found" diagnostics all yield the command name.
    #[test]
    fn missing_tool_name_reads_each_shells_diagnostic() {
        assert_eq!(
            missing_tool_name("zsh: command not found: curl").as_deref(),
            Some("curl")
        );
        assert_eq!(
            missing_tool_name("bash: curl: command not found").as_deref(),
            Some("curl")
        );
        assert_eq!(
            missing_tool_name("bash: line 1: curl: command not found").as_deref(),
            Some("curl")
        );
        assert_eq!(
            missing_tool_name("sh: 1: curl: not found").as_deref(),
            Some("curl")
        );
    }

    /// A diagnostic whose "command" is a path or a sentence is not a tool name to act on, and a
    /// successful command's own output is never a diagnostic.
    #[test]
    fn missing_tool_name_rejects_unusable_tokens_and_ordinary_output() {
        assert!(missing_tool_name("/usr/bin/curl: not found").is_none());
        assert!(missing_tool_name("sh: 1: some sentence here: not found").is_none());
        assert!(missing_tool_name("total 12\ndrwxr-xr-x 2 u u 4096 .").is_none());
        assert!(missing_tool_name("").is_none());
    }

    /// The rendering names the tool and keeps the captured output as evidence.
    #[test]
    fn render_exit_127_names_the_tool_and_keeps_the_output() {
        let rendered = render_exit_127(127, "zsh: command not found: curl", None)
            .expect("a named 127 renders");
        assert!(rendered.starts_with("curl is not installed in this environment"));
        assert!(
            rendered.contains("zsh: command not found: curl"),
            "the shell's own line stays as evidence: {rendered}"
        );
    }

    /// Anything that is not a *named* 127 keeps the pre-#680 rendering: a different exit code, or a
    /// 127 with no diagnostic in its output (a script's own `exit 127`, a `sudo` refusal).
    #[test]
    fn render_exit_127_leaves_every_other_failure_alone() {
        assert!(render_exit_127(1, "zsh: command not found: curl", None).is_none());
        assert!(render_exit_127(127, "", None).is_none());
        assert!(render_exit_127(127, "curl: (7) Failed to connect", None).is_none());
    }

    /// **The switch-off contract.** With the hint off, a real `exit 127` call renders exactly the
    /// pre-#680 bytes — the pinned `Exit code 127` shape — so the conformance fixture is unaffected.
    #[tokio::test]
    async fn switch_off_renders_a_missing_tool_as_a_bare_exit_code() {
        let ctx = ctx();
        let out = Bash::new()
            .with_missing_tool_hint(false)
            .call(
                serde_json::json!({
                    "command": "__jack_680_tool_that_does_not_exist__",
                    "description": "probe"
                }),
                &ctx,
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("a missing tool must be an error");
        };
        assert!(
            message.starts_with("Exit code 127"),
            "switch off must keep the bare shape: {message}"
        );
        assert!(!message.contains("is not installed in this environment"));
    }

    /// With the hint on, the same call names the missing tool instead.
    #[tokio::test]
    async fn switch_on_names_the_missing_tool() {
        let ctx = ctx();
        let out = Bash::new()
            .with_missing_tool_hint(true)
            .call(
                serde_json::json!({
                    "command": "__jack_680_tool_that_does_not_exist__",
                    "description": "probe"
                }),
                &ctx,
            )
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("a missing tool must be an error");
        };
        assert!(
            message.starts_with(
                "__jack_680_tool_that_does_not_exist__ is not installed in this environment"
            ),
            "switch on must name the tool: {message}"
        );
    }

    /// #916: a DEFAULT call is not waited on forever — it is moved to the background, and it is
    /// moved there ALIVE. The two halves are asserted together because either alone is satisfiable
    /// by the old behaviour: an `Ok` with no job would be "detached but nothing running", and a
    /// completion alone would be "killed and reported as a timeout".
    ///
    /// The budget is driven to 200 ms against a 5 s sleep, so the call detaches at once. The budget
    /// is a field for exactly this reason (`with_foreground_budget`), like `look_first` above.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_default_call_detaches_instead_of_being_killed() {
        let (shells, ctx) = recording_shells("916-detach");
        let started = std::time::Instant::now();
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(200))
            .call(json!({ "command": "sleep 5" }), &ctx)
            .await;
        let waited = started.elapsed();

        // The wait is the BUDGET, not the 5 s command — the whole point of the item.
        assert!(
            waited < Duration::from_secs(3),
            "the call waited {waited:?} instead of detaching at its budget"
        );
        match out {
            Outcome::Ok { content, data } => {
                // Success, not an error: nothing was signalled.
                assert!(
                    content.contains("still running") && content.contains("background"),
                    "the result does not say the work continues: {content}"
                );
                // The wait is reported in the caller's own unit, so a test budget of 200 ms cannot
                // render as a bare "after 0s".
                assert!(
                    content.contains("after 200ms"),
                    "the budget is not stated: {content}"
                );
                assert!(
                    content.contains("output"),
                    "no hint where the output goes: {content}"
                );
                let data = data.expect("the detached result carries its job in `data`");
                assert_eq!(data["background"], true);
                assert_eq!(data["interrupted"], false, "nothing was killed");
                assert!(data["shell_id"].is_string(), "no job id to watch: {data}");
            }
            other => panic!("expected a detached success, got {other:?}"),
        }
        // It must still be RUNNING: `sleep 5` cannot have finished inside the budget.
        let job = shells
            .0
            .started
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the detached job was never registered");
        let status = std::process::Command::new("sh")
            .args(["-c", &format!("kill -0 {}", job.process_group.unwrap())])
            .status()
            .expect("kill -0");
        assert!(
            status.success(),
            "the detached command was killed, not left running"
        );
    }

    /// #1015: a promoted command's log is READABLE with the gate closed, through the real tools.
    ///
    /// The promotion's own sentence sends the model to the log file, so the handover is worthless
    /// if `Read` then refuses it: since #996 a session may read exactly what it was handed, and
    /// `adopt_running` recorded nothing. The workspace root here deliberately does NOT contain the
    /// job dir, so the closed gate decides every case.
    ///
    /// Both halves are asserted — the promoted job's log reads, and a stranger's log of the same
    /// shape in the same folder is refused. Recording the whole folder would satisfy the first
    /// half alone and fail the second.
    #[cfg(unix)]
    // The gate must span the whole row, awaits included: the runtime is single-threaded per test.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_promoted_commands_log_reads_through_the_read_tool() {
        let _serial = crate::ledger::handed_out_gate();

        // A scratch config home with a `jobs/` evidence folder and a hand-out record in the shape a
        // real session's sits at — `evidence_home` reads the home back off the record's own path.
        let home = crate::scratch::ScratchDir::scratch("jack-1015-read");
        let cfg = home.path().join("cfg");
        let jobs = cfg.join("jobs");
        std::fs::create_dir_all(&jobs).expect("jobs dir");
        let record = cfg.join("projects").join("-t").join("1015.handed-out");
        std::fs::create_dir_all(record.parent().expect("record dir")).expect("record dir");
        let _homes = crate::policy_paths::set_homes(Some(crate::policy_paths::Homes {
            home: home.path().to_path_buf(),
            config_home: Some(cfg),
            default_home: None,
        }));
        crate::ledger::open_handed_out_store(record);

        let roots = crate::scratch::ScratchDir::scratch("jack-1015-roots");
        let shells = std::sync::Arc::new(RecordingShells {
            dir: jobs.clone(),
            ..Default::default()
        });
        let ctx = ToolContext {
            workspace_root: roots.path().to_path_buf(),
            cwd: roots.path().to_path_buf(),
            call_id: "bash-1015".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: Some(
                std::sync::Arc::clone(&shells) as std::sync::Arc<dyn crate::BackgroundShells>
            ),
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(200))
            .call(json!({ "command": "echo started; sleep 5" }), &ctx)
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the foreground call must be promoted: {out:?}"
        );
        let path = shells
            .started
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the promoted job was never registered")
            .output_path;
        assert!(path.starts_with(&jobs), "the job log sits in the job dir");

        // The stranger: the same folder, the same shape, and never handed to this session.
        let stranger = jobs.join("shell-999-detached.log");
        std::fs::write(&stranger, b"stranger").expect("write");

        let read = |ledger: crate::ledger::ReadLedger| {
            crate::read::Read::with_scope(
                ledger,
                &crate::description::DescriptionEnv::captured(),
                crate::outside_read::SessionScope::new(
                    crate::ledger::new_created(),
                    crate::outside_read::OutsideRead::closed(),
                ),
            )
        };
        let refused = read(crate::ledger::new_ledger())
            .call(json!({ "file_path": stranger.display().to_string() }), &ctx)
            .await;
        assert!(
            matches!(refused, Outcome::Error { .. }),
            "a log nobody handed out must be refused with the gate closed: {refused:?}"
        );

        let admitted = read(crate::ledger::new_ledger())
            .call(json!({ "file_path": path.display().to_string() }), &ctx)
            .await;
        assert!(
            matches!(admitted, Outcome::Ok { .. }),
            "the log of a command this session promoted must read: {admitted:?}"
        );
    }

    /// #454: a detached foreground shell and a `run_in_background` shell in the SAME session never
    /// share an id, and every minted id is scoped to its process.
    ///
    /// The two unix spawn paths used to carry a `static NEXT` each, both starting at 1: the first
    /// background job and the first #916 handover were both `shell-1`. Two entries with one id
    /// break the delivery chain twice — the durable `ReportLog` drops a terminal report whose id is
    /// already consumed, and `TaskRegistry::finish` closes only the FIRST matching entry, leaving
    /// the duplicate row armed in the footer. Because the report log is keyed by session id and
    /// outlives the process while `NEXT` restarts at 1, the id carries the process id too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_detached_foreground_job_and_a_background_job_never_share_an_id() {
        let (sinks, ctx) = recording_shells("454-distinct-ids");
        let detached = Bash::new()
            .with_foreground_budget(Duration::from_millis(100))
            .call(json!({ "command": "sleep 2" }), &ctx)
            .await;
        assert!(
            matches!(detached, Outcome::Ok { .. }),
            "the foreground call must detach: {detached:?}"
        );
        let background = Bash::new()
            .call(
                json!({
                    "command": "sleep 2",
                    "description": "background pair",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        assert!(
            matches!(background, Outcome::Ok { .. }),
            "the background call must dispatch: {background:?}"
        );
        let jobs = sinks.started.lock().unwrap().clone();
        assert_eq!(jobs.len(), 2, "both shells were registered: {jobs:?}");
        assert_ne!(
            jobs[0].id, jobs[1].id,
            "a detached foreground shell and a background shell shared an id: {:?}",
            jobs[0].id
        );
        let prefix = format!("shell-{}-", std::process::id());
        assert!(
            jobs.iter().all(|job| job.id.starts_with(&prefix)),
            "job ids are not scoped to this process and collide across a resumed session: {jobs:?}"
        );
    }

    /// #916: a caller that NAMED a `timeout` keeps the old full wait — the same command under a
    /// short explicit timeout is KILLED rather than detached, and reports the timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_named_timeout_still_kills_and_reports_it() {
        let (_shells, ctx) = recording_shells("916-named");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(100))
            .call(json!({ "command": "sleep 5", "timeout": 300 }), &ctx)
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("timed out"),
                    "an explicit timeout must still be a timeout: {message}"
                );
            }
            other => panic!("expected a timeout error, got {other:?}"),
        }
    }

    /// #1037: wait for the test's job to report, so the log can be judged at its END.
    #[cfg(unix)]
    fn await_finish(shells: &ShellScratch, what: &str) -> crate::ShellCompletion {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(done) = shells.finished.lock().unwrap().first().cloned() {
                return done;
            }
            assert!(
                Instant::now() < deadline,
                "{what} never reported a completion"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// #1037: the log's lines, in file order.
    #[cfg(unix)]
    fn log_lines(path: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// #1037: a promoted command's log ends up holding every line ONCE, in order — nothing lost to
    /// the hand-over, nothing written twice by the call and then again by the reaper's drains.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_log_holds_every_line_once_in_order() {
        let (shells, ctx) = recording_shells("1037-once");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(150))
            .call(json!({ "command": "seq 1 200; sleep 0.4" }), &ctx)
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "must be promoted: {out:?}"
        );
        let path = shells.started.lock().unwrap()[0].output_path.clone();
        let done = await_finish(&shells, "the counting command");
        assert_eq!(done.exit_code, Some(0));
        let lines = log_lines(&path);
        let want: Vec<String> = (1..=200).map(|n| n.to_string()).collect();
        assert_eq!(lines, want, "every line exactly once, in order");
    }

    /// #1037: stderr reaches the log too, and after stdout — the order the result keeps.
    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_is_logged_too_and_after_stdout() {
        let (shells, ctx) = recording_shells("1037-stderr");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(150))
            .call(
                json!({ "command": "echo to-out; echo to-err >&2; sleep 0.4" }),
                &ctx,
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "must be promoted: {out:?}"
        );
        let path = shells.started.lock().unwrap()[0].output_path.clone();
        await_finish(&shells, "the two-stream command");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            text.contains("to-out"),
            "stdout must be in the log: {text:?}"
        );
        assert!(
            text.contains("to-err"),
            "stderr must be in the log: {text:?}"
        );
        assert!(
            text.find("to-out") < text.find("to-err"),
            "stdout comes before stderr: {text:?}"
        );
    }

    /// #1037: "Output so far" in the promotion result is not empty — the model is sent to the log
    /// with the head it already has, not to a file it was told nothing about.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_promotion_result_carries_the_output_so_far() {
        let (shells, ctx) = recording_shells("1037-so-far");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(200))
            .call(json!({ "command": "echo already-there; sleep 0.6" }), &ctx)
            .await;
        let Outcome::Ok { content, .. } = out else {
            panic!("must be promoted: {out:?}");
        };
        let after = content
            .split_once("Output so far:\n")
            .map(|(_, rest)| rest)
            .expect("the note has an Output-so-far section");
        assert!(
            after.contains("already-there"),
            "the section carries what the command printed: {after:?}"
        );
        await_finish(&shells, "the printing command");
    }

    /// #1037: a command that ends RIGHT at the hand-over still logs every line once — the head the
    /// call writes and the rest the reaper drains meet without a gap or an overlap.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_ending_at_the_hand_over_loses_and_repeats_nothing() {
        let (shells, ctx) = recording_shells("1037-at-the-edge");
        // Prints a burst at once, so every line is already in the pipe when the hand-over lands;
        // the trailing sleep keeps the shell alive so there is a hand-over at all.
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(30))
            .call(json!({ "command": "seq 1 500; sleep 0.4" }), &ctx)
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "must be promoted: {out:?}"
        );
        let path = shells.started.lock().unwrap()[0].output_path.clone();
        await_finish(&shells, "the burst command");
        let lines = log_lines(&path);
        let want: Vec<String> = (1..=500).map(|n| n.to_string()).collect();
        assert_eq!(lines, want, "no line lost at the edge, none written twice");
    }

    /// #1037: 5 MB of output is logged whole, and the note stays bounded.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_five_megabyte_command_is_logged_whole_and_the_note_stays_small() {
        let (shells, ctx) = recording_shells("1037-five-mb");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(150))
            .call(json!({ "command": "seq 1 600000; sleep 0.5" }), &ctx)
            .await;
        let Outcome::Ok { content, .. } = out else {
            panic!("must be promoted: {out:?}");
        };
        let after = content
            .split_once("Output so far:\n")
            .map(|(_, rest)| rest)
            .expect("the note has an Output-so-far section");
        assert!(
            after.len() < 20_000,
            "the note is bounded, not the whole 4 MB: {} bytes",
            after.len()
        );
        // Only what had ARRIVED can be shown, and through a 64 KB pipe at the hand-over that
        // is the head of the burst — never the last of 600,000 lines.
        assert!(!after.is_empty(), "the note shows the output so far");
        assert!(
            after.starts_with("1\n"),
            "the note starts where the command's output starts: {:?}",
            &after[..after.len().min(40)]
        );
        let path = shells.started.lock().unwrap()[0].output_path.clone();
        await_finish(&shells, "the five-megabyte command");
        let lines = log_lines(&path);
        assert_eq!(lines.len(), 600_000, "every line is in the log");
        assert_eq!(lines.first().map(String::as_str), Some("1"));
        assert_eq!(lines.last().map(String::as_str), Some("600000"));
    }

    /// A writer that produces with no pause and stops itself after a fixed amount of output.
    ///
    /// Three things were learned by measuring this row on the host, each from a failure:
    ///
    /// * A shell `while` loop writing a line is too slow. Every iteration ends, so the reader's
    ///   queue is EMPTY for the moment between one `printf` and the next, and an unbounded drain
    ///   returns at the first empty `try_recv` without ever having chased anything. Widening the
    ///   write to a 256 KiB `printf` then made the loop itself so slow it overran the row.
    /// * The printer must be in the SHELL'S PROCESS GROUP, because that is what `kill_group` takes
    ///   down. `timeout N dd …` looks right and is wrong: `timeout` puts its child in a group of its
    ///   own, so the kill missed `dd`/`tr` entirely and the call waited for the printer's own end —
    ///   the row then measured the printer, not the timeout.
    /// * It still must end BY ITSELF, so nothing has to clean it up and the RED arm (which chases it
    ///   to EOF) terminates.
    ///
    /// So: `dd` writes `/dev/zero` through `tr`, which maps the NULs to text. No gap in the write
    /// path, no fork per line, and a `count` instead of a timer, so the RED arm chases it far past
    /// every bound below and it never needs `yes`.
    ///
    /// `yes | head -c 1.2G` — measured 1.1 GB/s here, ending by itself at the byte count, and both
    /// processes sit in the SHELL'S group (checked with `ps -o pgid`), so `kill_group` reaches them.
    /// `timeout` is still avoided because it puts its child in a group of its own, so the kill missed
    /// the printer entirely and the row measured the printer's end instead of the timeout.
    ///
    /// The rate is the point, not the volume. The reader takes at most `DRAIN_BURST_CHUNKS` chunks
    /// per turn and sleeps 5 ms between turns — a ceiling around 100 MB/s — so a printer SLOWER than
    /// that leaves the queue empty again before the deadline: the drain finds nothing to chase, both
    /// RED rows pass, and the rows silently stop testing what they were written for. That is what
    /// every earlier printer here did (`printf` in a loop, `dd | tr` at ~58 MB/s, `tr -s`, 8-byte
    /// blocks at ~6 MB/s) — each measured, each too slow.
    ///
    /// The price is a large capture: a 1 s row legitimately holds well over a hundred MB, which the
    /// result then carries. That is why the foreground row asserts on the CUT NOTE rather than on a
    /// tight elapsed bound — the seconds belong to the capture, not to the timeout, which the
    /// instrumentation measured firing at 1.003 s every time.
    fn printer() -> String {
        "yes | head -c 1200000000".to_string()
    }

    /// How many bytes the result says were CAPTURED, from the spill marker's own figure.
    ///
    /// This is the discriminator that does not depend on the clock. Both a bounded and an unbounded
    /// drain set the cut note once the deadline kills the group — the kill closes the pipes either
    /// way — so the note alone cannot tell them apart. What differs is how much was read before the
    /// drain left: at its bound the call holds a few MB, chasing the printer it holds the printer's
    /// whole output. Parsed from `... N bytes captured, ...`; `None` if the result did not spill.
    fn captured_bytes(text: &str) -> Option<u64> {
        let rest = text.split_once(" bytes captured")?.0;
        rest.rsplit(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    }

    /// The tail of a capture for a failure message, cut on a CHARACTER boundary: the note carries an
    /// em dash, and slicing a `String` by byte index panics (or prints useless fragments) when a
    /// multi-byte char straddles the cut.
    fn tail_of(text: &str) -> String {
        let at = text.len().saturating_sub(300);
        let at = (at..=text.len())
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(text.len());
        text[at..].to_string()
    }

    /// #1038: a grandchild that prints WITHOUT PAUSE must not keep the call alive, and the group is
    /// still taken down as it always is for a descendant holding the pipe.
    ///
    /// This is `some-server & echo started` on a chatty server: the shell is over in milliseconds,
    /// the grandchild holds the pipe, and the drain has to leave at its deadline anyway. The
    /// unbounded inner drain hung here — the shell was long gone and the call never returned.
    ///
    /// The printer [`printer`] writes far past the deadline and ends by itself: on the unfixed tree
    /// the drain chases it to its end and misses the bound below.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_grandchild_that_never_pauses_does_not_hold_the_call() {
        let (_shells, ctx) = recording_shells("1038-grandchild");
        let started = Instant::now();
        let out = tokio::time::timeout(
            // Its own limit: on the unfixed tree this row does not fail, it hangs.
            PIPE_DRAIN_GRACE + Duration::from_secs(15),
            Bash::new().call(
                json!({ "command": format!("sh -c '{}' & echo started", printer()) }),
                &ctx,
            ),
        )
        .await
        .expect("the call must return while the grandchild still prints");
        let elapsed = started.elapsed();
        let Outcome::Ok { content, .. } = out else {
            panic!("the shell itself exited 0: {out:?}");
        };
        assert!(
            content.contains("started"),
            "the shell's own output survives the drain: {content:?}"
        );
        // The DISCRIMINATOR: the drain left at its BOUND instead of chasing the printer to its own
        // end. The clock cannot tell the two apart — the kill closes both pipes, so a bounded and an
        // unbounded drain both return at the deadline (both measured ~0.3 s here). What differs is
        // how much was read, which the spill marker states in bytes. Unbounded, this row holds the
        // printer's whole 1.2 GB and takes far longer to format.
        let captured = captured_bytes(&content).expect("the result spilled and names its size");
        assert!(
            captured < 20_000_000,
            "the drain must leave at its bound, not chase the printer: {captured} bytes captured"
        );
        assert!(
            content.contains("still printing when the call stopped"),
            "a cut capture must say it was cut (has_note={}): {}",
            content.contains("still printing"),
            tail_of(&content)
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "the drain must leave at its deadline, not chase the printer: {elapsed:?}"
        );
    }

    /// #1038: the same printer as a FOREGROUND command that outlives a named `timeout` — the wait
    /// loop keeps reading the clock, the exit status and the cancel, so the timeout fires in time.
    ///
    /// Its inner drain was unbounded too: the loop never got back to its own deadline while bytes
    /// kept arriving, so a 1 s timeout was not respected.
    ///
    /// The limit is 12 s against a 1 s timeout, and the gap is the CAPTURE, not the timeout: this
    /// printer fills the reader faster than the drain may take it, so the result legitimately holds
    /// tens of MB by the time the deadline lands, and simply formatting that into the string costs
    /// seconds more (measured: the whole timeout path finished at 1.04 s, the call returned at 5.4 s).
    /// Measured on the fixed tree: 6.3 s and 8.6 s. Unfixed: the row chases the printer to its own
    /// end and blows past the limit entirely.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_foreground_printer_still_honours_its_timeout() {
        // Same printer and same reason as the grandchild row: it must still be printing, and still
        // filling the pipe, when the 1 s deadline arrives.
        let (_shells, ctx) = recording_shells("1038-foreground");
        let started = Instant::now();
        let out = tokio::time::timeout(
            // Its own limit, well above the one asserted below, so an unbounded drain HANGS this row
            // rather than reporting a clean miss.
            Duration::from_secs(40),
            Bash::new().call(json!({ "command": printer(), "timeout": 1000 }), &ctx),
        )
        .await
        .expect("the timed-out call must return");
        let elapsed = started.elapsed();
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("timed out"),
                    "a named timeout must still report a timeout: {message}"
                );
                // The DISCRIMINATOR, as in the grandchild row: the drain left at its BOUND rather
                // than chasing the printer. The clock cannot tell them apart (the group kill ends
                // the printer either way), so it is asserted on the bytes actually read, which the
                // spill marker states. Unbounded holds the printer's whole 1.2 GB here.
                let captured =
                    captured_bytes(&message).expect("the result spilled and names its size");
                assert!(
                    captured < 20_000_000,
                    "the drain must leave at its bound, not chase the printer: {captured} captured"
                );
                assert!(
                    message.contains("still printing when the call stopped"),
                    "a cut capture must say it was cut (has_note={}): {}",
                    message.contains("still printing"),
                    tail_of(&message)
                );
            }
            other => panic!("expected a timeout error, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(25),
            "a 1 s timeout held the call for {elapsed:?}"
        );
    }

    /// #1038: the decision on its own, with no pipe in it. Four cases, and the two that matter are
    /// the false ones — an OPEN pipe is not a printer, and an ENDED pipe is never one:
    /// * a pipe that ended, whose last bytes the drain merely read late, is the ordinary loud command
    ///   (`seq 1 200000`): its capture is WHOLE and a note there sends the model to run it again;
    /// * an open pipe with nothing arriving is the quiet holder (`seq …; sleep 100 &`): nothing is
    ///   printing, and main answers it without a note;
    /// * a bound hit, or bytes in the window's tail, are the two real printers.
    #[test]
    fn an_ended_pipe_or_an_open_quiet_one_is_not_still_printing() {
        // (ended, cut, late) -> still printing
        for (case, ended, cut, late, want) in [
            (
                "an ordinary command's late-read last bytes",
                true,
                false,
                true,
                false,
            ),
            (
                "a quiet holder, nothing arriving",
                false,
                false,
                false,
                false,
            ),
            (
                "a quiet holder, early bytes only",
                false,
                false,
                false,
                false,
            ),
            (
                "a printer the drain's bound outran",
                false,
                true,
                false,
                true,
            ),
            (
                "a printer still going in the window's tail",
                false,
                false,
                true,
                true,
            ),
            // An ended pipe is not printing even when it was cut: nothing holds it any more.
            ("ended and cut", true, true, true, false),
        ] {
            assert_eq!(
                pipe_still_printing(ended, cut, late),
                want,
                "{case}: ended={ended} cut={cut} late={late}"
            );
        }
    }

    /// #1038: the live shape of the first false case, and the one the supervisor measured: a loud
    /// ordinary command whose whole capture the drain threads finish reading just AFTER the shell has
    /// ended. Every pipe ends, nothing is left running, the output is complete — and the note used to
    /// appear anyway, on a timing accident, over and over in one session.
    ///
    /// Repeated because it is a race: one run can pass by luck. The output is checked WHOLE too, so a
    /// pass cannot be bought by quietly dropping bytes — and it is checked through the spill marker's
    /// own byte count, because this capture is far past the spill threshold and the result the model
    /// sees is a head preview.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ordinary_loud_command_is_never_called_partial() {
        let wanted: u64 = (1..=200_000u64)
            .map(|n| n.to_string().len() as u64 + 1)
            .sum();
        for i in 0..300 {
            let out = Bash::new()
                .call(json!({ "command": "seq 1 200000" }), &ctx())
                .await;
            let text = match out {
                Outcome::Ok { content, .. } => content,
                other => panic!("run {i}: expected Ok, got {other:?}"),
            };
            assert!(
                !text.contains("still printing when the call stopped"),
                "run {i}: the capture is whole, so there is no note"
            );
            assert!(
                captured_bytes(&text) == Some(wanted),
                "run {i}: every byte is captured, wanted {wanted}, got {:?}",
                captured_bytes(&text)
            );
            assert!(text.contains("1\n2\n3\n"), "run {i}: the head is whole");
        }
    }

    /// #1038 follow-up: the two drains share ONE window, and `out` is drained first and may use all
    /// of it. `roll_up` for `err` then starts with the deadline already passed, so its phase loop
    /// breaks at once and its final sweep takes EARLY stderr bytes — `cut` and `late` both true, the
    /// note false. It fires on a stderr writer that finished before the shell did.
    ///
    /// Both shapes main answers byte for byte. Repeated, because which side wins the race for the
    /// window is timing.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_early_stderr_grandchild_is_not_a_cut_capture() {
        for i in 0..50 {
            let out = Bash::new()
                .call(json!({ "command": "echo x >&2; sleep 100 &" }), &ctx())
                .await;
            match out {
                Outcome::Ok { content, .. } => {
                    // A neighbour row that touches a watched file puts a `note:` in front (#929).
                    assert_eq!(
                        without_notes(&content),
                        "x\n",
                        "run {i}: byte for byte what main returns"
                    )
                }
                other => panic!("run {i}: expected Ok, got {other:?}"),
            }
        }
    }

    /// #1038 follow-up: the same with stderr LOUD, so the final sweep also hits its cap. The whole
    /// stderr capture must still arrive and no note brought with it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_loud_stderr_then_quiet_holder_is_not_a_cut_capture() {
        let wanted: u64 = (1..=200_000u64)
            .map(|n| n.to_string().len() as u64 + 1)
            .sum();
        for i in 0..50 {
            let out = Bash::new()
                .call(
                    json!({ "command": "seq 1 200000 >&2; sleep 100 &" }),
                    &ctx(),
                )
                .await;
            let text = match out {
                Outcome::Ok { content, .. } => content,
                other => panic!("run {i}: expected Ok, got {other:?}"),
            };
            assert!(
                !text.contains("still printing when the call stopped"),
                "run {i}: nothing was printing at the end"
            );
            assert!(
                captured_bytes(&text) == Some(wanted),
                "run {i}: every byte is captured, wanted {wanted}, got {:?}",
                captured_bytes(&text)
            );
        }
    }

    /// #1038: and the quiet HOLDER — a loud burst, a shell that then exits 0, and a `sleep` that
    /// keeps both pipes open saying nothing. The last bytes arrive in the drain's first
    /// milliseconds and the pipe never ends, so "arrived at some point in the window" is still true
    /// and the note would be false. main answers this whole string byte for byte, and so must this.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_loud_then_quiet_holder_is_not_a_cut_capture() {
        let wanted: u64 = (1..=200_000u64)
            .map(|n| n.to_string().len() as u64 + 1)
            .sum();
        let out = Bash::new()
            .call(json!({ "command": "seq 1 200000; sleep 100 &" }), &ctx())
            .await;
        let text = match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected Ok, got {other:?}"),
        };
        assert!(
            !text.contains("still printing when the call stopped"),
            "nothing was printing at the end: {:?}",
            text.chars().rev().take(160).collect::<String>()
        );
        assert!(
            captured_bytes(&text) == Some(wanted),
            "as on main the whole capture is there, wanted {wanted}, got {:?}",
            captured_bytes(&text)
        );
        assert!(text.contains("1\n2\n3\n"), "the head is whole");
    }

    /// #1038: a QUIET grandchild is not a cut capture. `sleep 100 & echo started` exits 0 at once
    /// but leaves `sleep` holding both pipes, so the drain finds them open and the group is killed
    /// — and raising the note on the open pipe alone told the model the command "was still
    /// printing" when nothing was. main answers exactly `started`, and so does this.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_quiet_grandchild_is_not_a_cut_capture() {
        let out = Bash::new()
            .call(json!({ "command": "sleep 100 & echo started" }), &ctx())
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                // A neighbour row that touches a watched file puts a `note:` in front (#929).
                assert_eq!(
                    without_notes(&content),
                    "started\n",
                    "byte for byte what main returns"
                );
                assert!(
                    !content.contains("still printing"),
                    "nothing was printing, so there is no note: {content:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #1038: the same for a QUIET command that times out. `sleep 100` prints nothing; the timeout
    /// kills it and the note went on a result holding no bytes. main's answer, byte for byte.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_quiet_timeout_carries_no_cut_note() {
        let out = Bash::new()
            .call(json!({ "command": "sleep 100", "timeout": 500 }), &ctx())
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(
                without_notes(&message),
                "Bash: command timed out after 500ms\n",
                "byte for byte what main returns"
            ),
            other => panic!("expected a timeout error, got {other:?}"),
        }
    }

    /// #1038: with output really coming, the note IS raised — once, below the caller's own first
    /// line, and inside the head preview the spill keeps. Both loud shapes are driven, because the
    /// note must reach the model in either, and "once" is what stops a second copy at the tail.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_cut_note_is_said_once_below_the_first_line() {
        for (command, first_line) in [
            // A grandchild still printing at a shell that has already exited 0. The line comes FIRST:
            // written beside the printer, a starved shell printed it behind the cut of the preview.
            (format!("echo started; {} &", printer()), "started\n"),
            // A command that outlives its own named timeout.
            (printer(), "Bash: command timed out after 1000ms\n"),
        ] {
            let (_shells, ctx) = recording_shells("1038-note-once");
            let out = tokio::time::timeout(
                Duration::from_secs(40),
                Bash::new().call(json!({ "command": command, "timeout": 1000 }), &ctx),
            )
            .await
            .expect("the call must return");
            let text = match out {
                Outcome::Ok { content, .. } => content,
                Outcome::Error { message, .. } => message,
                other => panic!("expected Ok or Error, got {other:?}"),
            };
            let head: String = text.chars().take(400).collect();
            assert_eq!(
                text.matches("still printing when the call stopped").count(),
                1,
                "the note is said once and is reachable: {head}"
            );
            // Behind the caller's line, so the `Exit code`/`timed out` prefix still reads first.
            // Positional, not `starts_with`: past the spill threshold a banner from `bound_outcome`
            // is the literal first line, and it belongs in front of everything.
            let caller_at = text.find(first_line).expect("the caller's line is present");
            let note_at = text
                .find("still printing when the call stopped")
                .expect("the note is present");
            assert!(
                note_at > caller_at,
                "the caller's line stays in front of the note: {}",
                text.chars().take(400).collect::<String>()
            );
            // And high enough that the 8 KiB head preview the spill keeps still carries it.
            let before: String = text.chars().take(500).collect();
            assert!(
                before.contains("still printing when the call stopped"),
                "the spill preview must keep the note: {head}"
            );
        }
    }

    /// #1038: a quiet failure stays exactly as it was — the `Exit code N` line first (the failure
    /// classifier strips that prefix), the output still carried, no note added.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_exit_code_with_output_is_unchanged() {
        let out = Bash::new()
            .call(json!({ "command": "printf out-line; exit 3" }), &ctx())
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.starts_with("Exit code 3"), "message={message:?}");
                assert!(message.contains("out-line"), "message={message:?}");
                assert!(!message.contains("still printing"), "message={message:?}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    /// #1038: the drain keeps its deadline against a producer that never pauses.
    ///
    /// Driven at the CHANNEL, not through a pipe, and that is the point. Measured on the host, a
    /// pipe carries ~5 MB/s, so the queue is empty again every turn and even an unbounded drain
    /// exits at once — the two earlier rows pass on the unfixed tree because of the pipe, not
    /// because they are wrong. A thread sending into the queue in a tight loop IS "as fast as we
    /// are", and then `recv_timeout(left)` returns immediately forever and an unbounded inner loop
    /// never sees its deadline.
    ///
    /// Given its own 5 s join budget so the unfixed tree FAILS the row instead of hanging the suite.
    #[test]
    fn the_drain_keeps_its_deadline_against_a_producer_as_fast_as_we_are() {
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let producer_stop = std::sync::Arc::clone(&stop);
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let producer = std::thread::spawn(move || {
            let chunk = vec![b'y'; 8192];
            while !producer_stop.load(Ordering::Relaxed) {
                if tx.send(chunk.clone()).is_err() {
                    return;
                }
            }
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let deadline = Instant::now() + Duration::from_millis(300);
        let worker = std::thread::spawn(move || {
            let started = Instant::now();
            let mut into = Vec::new();
            let out = roll_up(Some(&rx), &mut into, deadline);
            let _ = done_tx.send((started.elapsed(), into.len(), out));
        });
        let (elapsed, captured, (_ended, cut, _late)) =
            done_rx.recv_timeout(Duration::from_secs(5)).expect(
                "the drain never returned: it is chasing a producer as fast as itself instead of \
                 leaving at its deadline",
            );
        stop.store(true, Ordering::Relaxed);
        worker.join().expect("the drain thread panicked");
        producer.join().expect("the producer thread panicked");
        assert!(
            elapsed < Duration::from_secs(2),
            "the drain left {}ms after a 300ms deadline",
            elapsed.as_millis()
        );
        // The BYTES are only a sanity bound, wide on purpose: the loop legitimately drains at
        // channel speed for the whole 300 ms — measured 498 MB — so it is the DEADLINE that bounds
        // this drain, and the elapsed check above is the real assertion. The bound is here to catch
        // a drain that never stops at all, not to demand a small capture.
        assert!(
            captured < 2_000_000_000,
            "the drain took {captured} bytes past the deadline instead of what was queued"
        );
        assert!(cut, "a drain stopped by its bound must say so");
    }

    /// #1038 follow-up: a burst already QUEUED on one pipe is not made "late" by the other pipe
    /// being looked at first — no process, two channels, so the row turns on the pairing alone.
    ///
    /// `out` is silent and open, which is the worst case for the slice: with a share of the time left
    /// it absorbs 125 ms of a 250 ms window before `err` is looked at at all, and the chunks it then
    /// hands over in the second and third turn are stamped in the window's TAIL. 300 chunks are more
    /// than one burst (64), so the burst cap cannot hide it: the capture is read over several turns,
    /// and the later ones land inside [`DRAIN_LATE_TAIL`].
    #[test]
    fn a_queued_burst_is_not_late_because_the_other_pipe_is_silent() {
        let (out_tx, out_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (err_tx, err_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        for _ in 0..300 {
            err_tx.send(vec![b'e'; 16]).expect("queue on err");
        }
        // Both senders stay alive: neither pipe is at EOF, which is what an open holder looks like.
        let deadline = Instant::now() + PIPE_DRAIN_GRACE;
        let (mut out_bytes, mut err_bytes) = (Vec::new(), Vec::new());
        let ((out_ended, out_cut, out_late), (err_ended, err_cut, err_late)) = roll_up_pair(
            Some(&out_rx),
            &mut out_bytes,
            Some(&err_rx),
            &mut err_bytes,
            deadline,
        );
        drop((out_tx, err_tx));
        assert_eq!(err_bytes.len(), 300 * 16, "every queued byte must be there");
        assert!(!err_ended, "err's sender was still open");
        assert!(
            !out_late,
            "early bytes on a silent out pipe are not a printer"
        );
        assert!(!out_cut, "nothing was truncated on out");
        // The note turns on these two: a whole capture must not say it was still printing.
        assert!(
            !err_late,
            "the burst was queued up front, not printed in the tail"
        );
        assert!(!err_cut, "nothing was truncated on err");
        assert!(!pipe_still_printing(out_ended, out_cut, out_late));
        assert!(!pipe_still_printing(err_ended, err_cut, err_late));
    }

    /// #1037: an ordinary foreground command answers exactly as it did before the change — the
    /// chunked drains change the LOG path only, never what a completed call reports.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_ordinary_command_reports_exactly_as_before() {
        let (_shells, ctx) = recording_shells("1037-ordinary");
        let out = Bash::new()
            .call(
                json!({ "command": "echo one; echo two >&2; seq 3 5; exit 0" }),
                &ctx,
            )
            .await;
        let Outcome::Ok { content, data } = out else {
            panic!("must succeed: {out:?}");
        };
        let data = data.expect("data");
        // Spec §3.1: the observed contract FOLDS stderr into the captured output and leaves the
        // `stderr` field empty — stdout first, then stderr. The chunked drains must not change a
        // byte of that shape.
        assert_eq!(data["stdout"], "one\n3\n4\n5\ntwo\n");
        assert_eq!(data["stderr"], "");
        assert!(data["background"].is_null() || data["background"] == json!(false));
        assert!(content.contains("one\n3\n4\n5\n"), "{content:?}");
    }

    /// #1037: the log of a promoted command GROWS while the command runs.
    ///
    /// The drains used to collect the whole output and send it once, after the pipe closed, so
    /// everything downstream of them — the adopted capture file and the "Output so far" the model
    /// is sent to read — stayed empty until the command ended.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_log_holds_the_first_line_within_a_second_after_the_promotion() {
        let (shells, ctx) = recording_shells("1037-live-log");
        let out = Bash::new()
            .with_foreground_budget(Duration::from_millis(200))
            .call(
                json!({ "command": "for i in $(seq 1 40); do echo line-$i; sleep 0.1; done" }),
                &ctx,
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the foreground call must be promoted: {out:?}"
        );
        let path = shells
            .started
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the promoted job was never registered")
            .output_path;
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut text = String::new();
        while Instant::now() < deadline {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if !text.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !text.is_empty(),
            "the log held no line a full second after the promotion, though the command prints \
             one every 100ms"
        );
    }

    /// #480 (note 25663): a cancelled call kills its process group before the NEXT command in the
    /// line runs, so a stopped helper cannot land a write (or a push) after the lead stopped it.
    ///
    /// The command's first statement is a 5 s sleep, so the stop lands while the shell is alive and
    /// the write would still be ahead of it; with the pre-fix code the tool future is dropped but
    /// the shell keeps running and the marker appears.
    #[tokio::test]
    async fn a_cancelled_call_never_runs_the_write_after_the_stop() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let marker = std::env::temp_dir().join(format!(
            "jack-480-cancel-must-not-exist-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let seen = std::sync::Arc::clone(&flag);
        let ctx = ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "bash-480-cancel".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: Some(std::sync::Arc::new(move || {
                seen.load(std::sync::atomic::Ordering::SeqCst)
            })),
            scratch_tmpdir: None,
            shim_path: None,
        };
        let flipper = {
            let flag = std::sync::Arc::clone(&flag);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            })
        };
        let out = Bash::new()
            .call(
                json!({ "command": format!("sleep 5; touch {}", marker.display()) }),
                &ctx,
            )
            .await;
        flipper.join().expect("the cancel flipper");
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("cancelled by the user"),
                    "the stop did not reach the tool: {message}"
                );
            }
            other => panic!("expected a cancellation error, got {other:?}"),
        }
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !marker.exists(),
            "the cancelled command still ran `touch` after the stop"
        );
    }

    /// Whether `pid` is no longer RUNNING. A live table entry is not by itself survival: a child
    /// Jack killed becomes a zombie until its reaper runs, and a zombie is gone for our purposes.
    #[cfg(target_os = "linux")]
    fn process_is_gone(pid: i32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return true; // no table entry at all
        };
        // `pid (comm) S ...` — `comm` may itself contain spaces and parens, so the state is the
        // first token AFTER the last `)`.
        let Some((_, rest)) = stat.rsplit_once(')') else {
            return false;
        };
        matches!(rest.split_whitespace().next(), Some("Z") | Some("X"))
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    fn process_is_gone(pid: i32) -> bool {
        // No `/proc` on macOS: a live table entry is treated as survival (today's behaviour).
        // SAFETY: signal 0 only probes existence; a reaped pid answers ESRCH.
        unsafe { libc::kill(pid, 0) == -1 }
    }

    /// #689: the exit sweep must not be able to snapshot the live table while a shell is between
    /// its fork and its registration.
    ///
    /// A `^D` in that window used to take the table without the shell, kill nothing, and leave the
    /// shell running past Jack. The gate is what closes it, and the invariant has a direction that
    /// can be asserted without racing: while the gate is HELD, [`kill_live_children`] must not
    /// return. The wait below is a bounded negative check (`recv_timeout`) rather than a sleep used
    /// as synchronisation — the assertion is that nothing arrives, which no amount of extra time
    /// can make true on unfixed code.
    #[cfg(unix)]
    #[test]
    fn the_exit_sweep_cannot_run_while_a_shell_is_spawning() {
        let gate = spawn_gate()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (tx, rx) = std::sync::mpsc::channel();
        let sweep = std::thread::spawn(move || {
            // SIGKILL-free, so the test does not disturb other tests' shells.
            live_groups_gated();
            // The send is what proves the sweep got past its snapshot.
            let _ = tx.send(());
        });

        assert!(
            rx.recv_timeout(Duration::from_millis(250)).is_err(),
            "the gated snapshot returned while the spawn gate was held -- it reads the live \
             table in the window where a just-forked shell is running but not yet registered"
        );
        // Releasing the gate is the registration; the sweep must have been waiting on it.
        drop(gate);
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "kill_live_children never returned after the spawn gate was released"
        );
        sweep.join().expect("the sweep thread panicked");
    }

    #[tokio::test]
    async fn a_descendant_holding_the_pipe_does_not_block_the_call() {
        // #396: the operator's ^D hung because a shell line like `cmd &` leaves a descendant
        // holding stdout after the shell itself exits — the drain waited on that pipe forever.
        // The call must return promptly AND keep the shell's own output.
        //
        // #446: the premise used to be `sleep 30`, i.e. a descendant that would outlive the call
        // only IF the machine were fast enough — a timing assumption. It is now a `cat` blocked on
        // a FIFO that this test owns and never opens for writing, so the descendant CANNOT exit on
        // its own: whether it is gone when the call returns is decided by the product's kill, not
        // by a time window. The last assertion is also the race's witness: `kill(2)` only queues
        // the signal, so a call that returned at the kill can still be observed with the
        // descendant running.
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;

            let tag = std::process::id();
            let fifo = std::env::temp_dir().join(format!("jack-446-descendant-{tag}.fifo"));
            let pid_file = std::env::temp_dir().join(format!("jack-446-descendant-{tag}.pid"));
            let _ = std::fs::remove_file(&fifo);
            let _ = std::fs::remove_file(&pid_file);
            let fifo_c = CString::new(fifo.as_os_str().as_bytes()).expect("fifo path has no NUL");
            // SAFETY: `mkfifo` creates `fifo_c` with the given mode; the path is NUL-terminated.
            assert_eq!(
                unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) },
                0,
                "mkfifo {}",
                fifo.display()
            );

            let started = std::time::Instant::now();
            let out = Bash::new()
                .call(
                    json!({
                        "command": format!(
                            "cat '{}' & echo $! > '{}'; printf 'shell-said-this'",
                            fifo.display(),
                            pid_file.display()
                        ),
                        "timeout": 20_000
                    }),
                    &ctx(),
                )
                .await;
            let elapsed = started.elapsed();
            // The descendant `cat` blocks forever on a FIFO nobody writes, so an UNBOUNDED drain
            // would hang on it. Two independent witnesses, neither a hand-picked second: the
            // outcome must be `Ok` (asserted below — the shell's own 20 s `timeout` firing would
            // come back as an error), and the call must finish inside the product's OWN budget for
            // this path — the drain grace plus the group-exit wait. The allowance on top is for
            // fork, shell startup and thread scheduling, which is all a loaded runner can add and
            // none of it is the drain's own behaviour.
            let budget = PIPE_DRAIN_GRACE + GROUP_EXIT_WAIT + Duration::from_secs(3);
            assert!(
                elapsed < budget,
                "the drain is bounded even though the descendant `cat` inherited the pipe: \
                 {elapsed:?}, budget {budget:?}"
            );
            match out {
                Outcome::Ok { data, .. } => {
                    let data = data.expect("structured data");
                    assert_eq!(
                        data["stdout"], "shell-said-this",
                        "the shell's own output survives"
                    );
                }
                other => panic!("expected Ok, got {other:?}"),
            }
            // The other half of the contract: the descendant is GONE, not merely ignored.
            let pid: i32 = std::fs::read_to_string(&pid_file)
                .expect("the shell recorded the descendant's pid")
                .trim()
                .parse()
                .expect("numeric pid");
            // Cleanup runs even when the assertion below panics, so a leaked descendant cannot
            // follow this test into the rest of the suite.
            struct Cleanup {
                pid: i32,
                fifo: PathBuf,
                pid_file: PathBuf,
            }
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    // SAFETY: signal-only best effort; an already-reaped pid answers ESRCH.
                    unsafe { libc::kill(self.pid, libc::SIGKILL) };
                    let _ = std::fs::remove_file(&self.fifo);
                    let _ = std::fs::remove_file(&self.pid_file);
                }
            }
            let _cleanup = Cleanup {
                pid,
                fifo,
                pid_file,
            };
            // A SIGKILLed, not-yet-reaped descendant is a zombie: signal 0 still answers 0, but
            // it is not running. `process_is_gone` reads the state instead (#410).
            assert!(
                process_is_gone(pid),
                "the descendant `cat` must not outlive the call (pid {pid})"
            );
        }
        // Non-unix: the bounded drain is the same code path, but the group kill that ends the
        // descendant is unix-only, so the assertion above is skipped rather than faked.
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_liveness_predicate_distinguishes_a_zombie_from_a_running_process() {
        // #410: the old assertion used `kill(pid, 0) == 0`, which also succeeds on a zombie.
        // This proves the new predicate discriminates: while the child runs it reports alive;
        // after SIGKILL, with the child un-reaped, it reports gone even though the raw signal-0
        // probe still answers alive.
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn `sleep 30`");
        let pid = child.id() as i32;

        assert!(
            !process_is_gone(pid),
            "a running `sleep 30` must not be reported gone (pid {pid})"
        );
        // SAFETY: signal 0 only probes existence; the child is still running here.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the raw probe sees the running child (pid {pid})"
        );

        child.kill().expect("SIGKILL the child");
        // Deliberately do NOT reap (`wait`): the child stays a zombie and its `/proc` entry
        // persists, so this is a stable state, not a race with a reaper.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !process_is_gone(pid) {
            assert!(
                Instant::now() < deadline,
                "the SIGKILLed child never became a zombie (pid {pid})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // The discriminating claim, read at one instant: the new predicate says gone, the old
        // probe still says alive. A green here without this pair would not test the defect.
        assert!(
            process_is_gone(pid),
            "the zombie must be reported gone (pid {pid})"
        );
        // SAFETY: signal 0 only probes existence; the zombie has not been reaped.
        let raw_alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(
            raw_alive,
            "the un-reaped zombie must still answer the raw signal-0 probe (pid {pid})"
        );

        // Reap, so the zombie does not outlive the test.
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_group_liveness_predicate_ignores_a_zombie() {
        // #446: the fix waits for a SIGKILLed group to leave the RUNNING state. That wait is only
        // correct if a member that has exited — a zombie, whose descriptors are already closed —
        // reads as gone; otherwise every descendant-held pipe would wait out the bound.
        use std::os::unix::process::CommandExt;

        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn `sleep 30` in its own group");
        let group = child.id();
        assert!(
            group_has_live_member(group),
            "a running group member must read as live (group {group})"
        );

        child.kill().expect("SIGKILL the child");
        // Deliberately do NOT reap: the zombie's `/proc` entry persists, which is the state the
        // group wait must treat as gone.
        let deadline = Instant::now() + Duration::from_secs(5);
        while group_has_live_member(group) {
            assert!(
                Instant::now() < deadline,
                "the SIGKILLed group member never became a zombie (group {group})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = child.wait();
    }

    /// #914: `kill_now` takes the group down while the guard is still LEASHED, and the later
    /// `Drop` then finds nothing left to kill.
    ///
    /// Nothing else exercises this: every other path either drops the guard (which already kills)
    /// or `disarm`s it first, so the explicit stop was reached only by code no test ran. Both
    /// halves matter — the group must be gone, and the call must not depend on dropping.
    #[cfg(target_os = "linux")]
    #[test]
    fn kill_now_reaps_the_group_while_still_armed() {
        use std::os::unix::process::CommandExt;

        // `sh -c 'sleep 60 & wait'` forks, so the member that has to die is a CHILD of the leader:
        // killing the leader alone would look identical against a plain `sleep 60`.
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 60 & wait")
            .process_group(0)
            .spawn()
            .expect("spawn a forking shell in its own group");
        let group = child.id();

        let deadline = Instant::now() + Duration::from_secs(5);
        while !group_has_live_member(group) {
            assert!(
                Instant::now() < deadline,
                "the forked member never appeared (group {group})"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let owner = GroupGuard::new(group);
        owner.kill_now();
        wait_for_group_exit(group);
        assert!(
            !group_has_live_member(group),
            "kill_now left a live member in the group (group {group})"
        );

        // Still armed, so this Drop kills a group that is already gone: ESRCH is not an error.
        drop(owner);
        let _ = child.wait();
    }

    /// #1064 point 1: a DROPPED call walks even though its group reads EMPTY.
    ///
    /// `timeout` (or a job-control shell) moves the work out of the group into a group of its own
    /// inside the same session. Once the shell is gone and reaped the command's own group reads
    /// EMPTY — `kill(-pgid, 0)` answers ESRCH — while the work lives on in the session. So the
    /// group's emptiness is exactly the wrong question for a call that was never waited for, and
    /// the guard has to walk the session regardless. Only an END may skip the walk (see
    /// [`GroupGuard::mark_finished`]).
    ///
    /// The shape produced here is the one reproduced by the operator:
    /// `setsid bash -c 'timeout 600 sleep 8655 & exec sleep 8656'`, group killed, shell reaped.
    #[cfg(unix)]
    #[test]
    fn a_dropped_call_walks_the_session_after_its_group_went_empty() {
        let mut cmd = std::process::Command::new("bash");
        cmd.arg("-c").arg(format!(
            "{} sleep 8655 & exec sleep 8656",
            own_group_prefix()
        ));
        apply_own_session(&mut cmd);
        let mut child = cmd.spawn().expect("spawn a shell that leaves its group");
        let session = child.id();

        // Wait for the moved-out work to exist, or the row would measure nothing.
        let deadline = Instant::now() + Duration::from_secs(5);
        while session_members(session).len() < 2 {
            assert!(
                Instant::now() < deadline,
                "the moved-out sleep never appeared in session {session}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Exactly what a cancel does first: the GROUP. Then the leader is gone AND reaped, which is
        // what empties the group while `sleep 8655` runs on in the session.
        // SAFETY: a plain kill on a group this test started; a stale pgid is a harmless ESRCH.
        unsafe {
            libc::kill(-(session as libc::pid_t), libc::SIGKILL);
        }
        let _ = child.wait();
        assert!(
            !session_members(session).is_empty(),
            "the moved-out sleep must still be in the session with the group gone"
        );

        // Dropped, never waited for: must walk. A probe-only guard returns here and leaks it.
        let owner = GroupGuard::new(session);
        drop(owner);

        let left = survivors_after(session, Duration::from_secs(3));
        assert!(
            left.is_empty(),
            "the drop must end the session's work, not trust the empty group — still running: {left:?}"
        );
        reap_session(session);
    }

    /// #1064 security 1: a SWEEP of stubborn commands costs one grace, not one each.
    ///
    /// Each of these ignores TERM, so every one of them uses up the grace AND the bound. Ended one
    /// after the other that is three times (0.3 s + 2 s) ≈ 7 s — a ctrl+D that takes 7 s, an Esc that
    /// is no longer instant, and the lead's request waiting for all of it. All at once: TERM to all,
    /// ONE grace, KILL to all, ONE bound.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sweep_of_stubborn_commands_ends_under_one_grace_and_bound() {
        use std::os::unix::process::CommandExt;

        // A shell that IGNORES TERM and keeps a child alive, so each command really does use up the
        // grace AND the bound instead of dying on the TERM.
        let mut spawned = Vec::new();
        for _ in 0..3 {
            let mut cmd = std::process::Command::new("bash");
            cmd.arg("-c")
                .arg("trap '' TERM; while :; do sleep 0.1; done");
            cmd.process_group(0);
            let child = cmd.spawn().expect("spawn a command that ignores TERM");
            spawned.push(child);
        }
        let leaders: Vec<u32> = spawned.iter().map(std::process::Child::id).collect();
        // Let the traps be in place, or the row would measure commands that die on the TERM.
        std::thread::sleep(Duration::from_millis(300));

        let began = Instant::now();
        let left = kill_groups(&leaders, END_COMMAND_GRACE);
        let took = began.elapsed();

        assert!(left.is_empty(), "nothing may be left: {left:?}");
        assert!(
            took < Duration::from_secs(3),
            "a sweep must cost one grace and one bound, not one of each per command — took {took:?}"
        );
        for mut child in spawned {
            let _ = child.wait();
        }
    }

    /// #1078 point 3: the GUARD path must batch too — three stubborn drops, one grace.
    ///
    /// `Esc` and the press have [`kill_groups`]; the guard's `Drop` and `kill_now` did not, and each
    /// ended its own group at 0.3 s grace + 2 s bound = 2.3 s, one after the other. A cancel that
    /// drops three survivors therefore took ~7 s, and the lead's request waits for that press.
    ///
    /// Each command here ignores TERM, so it really does use up grace AND bound. The guards are
    /// dropped in a plain loop, exactly as a caller drops them, and the whole burst must finish well
    /// inside one command's own worst case plus the 20 ms gather.
    #[cfg(target_os = "linux")]
    #[test]
    fn dropped_guards_end_a_burst_under_three_seconds() {
        let mut spawned = Vec::new();
        for _ in 0..3 {
            let mut cmd = std::process::Command::new("bash");
            cmd.arg("-c")
                .arg("trap '' TERM; while :; do sleep 0.1; done");
            apply_own_session(&mut cmd);
            let child = cmd.spawn().expect("spawn a command that ignores TERM");
            spawned.push(child);
        }
        let leaders: Vec<u32> = spawned.iter().map(std::process::Child::id).collect();
        // Let the traps be in place, or the row would measure commands that die on the TERM.
        std::thread::sleep(Duration::from_millis(300));

        let began = Instant::now();
        // Dropped one after the other with no waiting between, which is what a cancel does.
        for leader in &leaders {
            drop(GroupGuard::new(*leader));
        }
        // The drops return at once now; wait for the wave itself (each survivor must really be gone).
        let deadline = Instant::now() + Duration::from_secs(3);
        while leaders.iter().any(|leader| still_alive(*leader)) {
            assert!(
                Instant::now() < deadline,
                "the burst was not ended inside 3 s — left: {:?}",
                leaders
                    .iter()
                    .filter(|leader| still_alive(**leader))
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let took = began.elapsed();
        assert!(
            took < Duration::from_secs(3),
            "three drops must share one grace and one bound — took {took:?}"
        );
        for mut child in spawned {
            let _ = child.wait();
        }
    }

    /// #1078 point 4: the stamp table must be EMPTY for a group once it is untracked.
    ///
    /// `leader_stamps` was written at every spawn and never pruned, so it grew by one entry per
    /// command ever started. Worse than the memory: a recycled pid could be compared against a dead
    /// command's stamp, and the entry outlived the group it described. `untrack_group_of` is the one
    /// place that already knows the group is finished (it removes it from the live table), so the
    /// stamp goes there too — "untracked" has to mean nothing about the pid is retained.
    #[cfg(target_os = "linux")]
    #[test]
    fn untracking_a_group_empties_its_stamp() {
        let mut child = std::process::Command::new("bash");
        child.arg("-c").arg("exec sleep 8639");
        apply_own_session(&mut child);
        let mut spawned = child.spawn().expect("spawn a shell to stamp");
        let pid = spawned.id();
        std::thread::sleep(Duration::from_millis(150));

        // Planted the way the spawn does it, so this row does not depend on the spawn path's table.
        plant_stamp(pid, start_stamp(pid).expect("the shell is alive"));
        assert!(
            leader_stamps()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&pid),
            "the stamp is there before the group is untracked"
        );

        untrack_group_of(pid);
        assert!(
            !leader_stamps()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&pid),
            "untracking must leave no stamp behind for the pid"
        );

        kill_group(pid);
        let _ = spawned.wait();
    }

    /// #1064 security 2: a REUSED pid must not get a stranger's session signalled.
    ///
    /// `owns_its_session` only ever knew "the sid of this number is the number". A recycled number
    /// belongs to somebody else, possibly a session leader of its own — and then the walk signals
    /// that stranger's whole session. The start stamp taken at the spawn tells them apart; a stamp
    /// that does not match falls back to the group alone, which is as harmless as before.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_reused_pid_does_not_get_a_stranger_session_signalled() {
        let mut stranger = std::process::Command::new("bash");
        stranger.arg("-c").arg("exec sleep 8632");
        apply_own_session(&mut stranger);
        let mut stranger_child = stranger.spawn().expect("spawn the stranger");
        let stranger_pid = stranger_child.id();
        std::thread::sleep(Duration::from_millis(200));

        // With the stamp of what THIS process started, the session is claimed — the stamp does not
        // turn the walk off.
        plant_stamp(
            stranger_pid,
            start_stamp(stranger_pid).expect("the stranger is alive"),
        );
        assert!(
            owns_its_session(stranger_pid),
            "a matching stamp must still claim the stranger's session"
        );

        // The same number, but the process behind it is a different one: the stamp cannot match.
        plant_stamp(stranger_pid, u64::MAX);
        assert!(
            !owns_its_session(stranger_pid),
            "a number whose stamp does not match must not claim a session"
        );

        reap_session(stranger_pid);
        let _ = stranger_child.wait();
    }

    #[tokio::test]
    async fn runs_a_command_and_returns_stdout() {
        let out = Bash::new()
            .call(json!({ "command": "printf 'hello-jack'" }), &ctx())
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("hello-jack"), "content={content:?}");
                let data = data.expect("structured data");
                assert_eq!(data["stdout"], "hello-jack");
                assert_eq!(data["stderr"], "");
                assert_eq!(data["interrupted"], false);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stderr_is_merged_into_stdout() {
        // Spec §3.1: both streams appear in the captured stdout; the `stderr` field is empty.
        let out = Bash::new()
            .call(
                json!({ "command": "printf 'o-line\\n'; printf 'e-line\\n' 1>&2" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let data = data.expect("structured data");
                let stdout = data["stdout"].as_str().unwrap_or_default();
                assert!(stdout.contains("o-line"), "stdout={stdout:?}");
                assert!(stdout.contains("e-line"), "stdout={stdout:?}");
                assert_eq!(data["stderr"], "");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_zero_exit_is_an_error() {
        let out = Bash::new()
            .call(json!({ "command": "printf out-line-389; exit 3" }), &ctx())
            .await;
        match out {
            Outcome::Error { message, .. } => {
                // #389: the exit code still labels the failure, and the captured output rides
                // along instead of being dropped. The marker is distinctive on purpose: a bare
                // `contains("out")` would also match the `--- command output ---` label.
                assert!(message.starts_with("Exit code 3"), "message={message:?}");
                assert!(message.contains("out-line-389"), "message={message:?}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn nonzero_exit_reports_stderr_and_stdout() {
        // #389: a failing command's stderr must reach the caller, clearly labelled, exactly as
        // the success path surfaces the combined capture. Before the fix the error text was a
        // bare `Exit code 7`, so the marker assertions below fail.
        let out = Bash::new()
            .call(
                json!({ "command": "printf 'out-marker-389\\n'; printf 'err-marker-389\\n' 1>&2; exit 7" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("Exit code 7"), "message={message:?}");
                assert!(
                    message.contains("err-marker-389"),
                    "stderr lost: {message:?}"
                );
                assert!(
                    message.contains("out-marker-389"),
                    "stdout lost: {message:?}"
                );
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_command_is_an_error() {
        let out = Bash::new().call(json!({}), &ctx()).await;
        assert!(matches!(out, Outcome::Error { .. }));
    }

    /// #680: a command whose own text matches a process sweep must survive that sweep and return
    /// its own output.
    ///
    /// The wrapper used to be `$SHELL -c "<the command>"`, so the command's text lived in the
    /// wrapper shell's own `/proc/<pid>/cmdline`, and `pkill -f`/`killall`/`kill %1` matched the
    /// very shell running the sweep. That shell died by signal, `status.code()` was `None`, and the
    /// tool reported `Exit code -1` with no output — note 35792 counted 18 of those in 48 trials.
    ///
    /// The token is unique to this run, so nothing but this command can carry it; the sweep is
    /// pointed at a pattern no other process matches, which keeps the test deterministic and
    /// independent of the host having real `tesseract`/`xargs` processes. With the pre-fix wrapper
    /// the call returns `Exit code -1` and `survived-…` never appears.
    #[tokio::test]
    async fn a_command_survives_its_own_self_matching_sweep() {
        let token = format!(
            "jack680-self-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        // `2>/dev/null` because a sweep that matches nothing exits non-zero by design; the point is
        // that the shell reaches the `echo` at all.
        let command = format!("pkill -9 -f '{token}' 2>/dev/null; echo survived-{token}");
        let out = Bash::new()
            .call(json!({ "command": command }), &ctx())
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains(&format!("survived-{token}")),
                    "the sweep killed its own shell: content={content:?}"
                );
                let data = data.expect("structured data");
                assert_eq!(data["stdout"], format!("survived-{token}\n"));
                assert_eq!(data["stderr"], "");
            }
            other => panic!("the self-matching sweep killed the wrapper shell: {other:?}"),
        }
    }

    /// #680: the same invariant without `pkill` — the decisive, fully deterministic witness.
    ///
    /// `pkill -f` decides by reading `/proc/<pid>/cmdline`, so this asserts the property directly:
    /// the command's own text must not appear in the wrapper shell's argv. Under the pre-fix
    /// wrapper the captured argv *is* the script, so the assertion fails.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_command_text_is_not_in_the_wrapper_shells_argv() {
        let out = Bash::new()
            .call(
                json!({ "command": "tr '\\0' '\\n' < /proc/$$/cmdline" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let data = data.expect("structured data");
                let argv = data["stdout"].as_str().unwrap_or_default();
                assert!(
                    !argv.contains("/proc/$$/cmdline"),
                    "the command text rode in the wrapper shell's argv: {argv:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #127: a `pkill -f` naming text an ANCESTOR holds must not take the session down.
    ///
    /// The TB4 loss: the harness runs Jack as `bash -c '… printf %s \'<prompt JSON>\' | exec jack'`,
    /// so the prompt — naming `submission/solve.py` — sat in the LAUNCHER's argv. The model's
    /// `pkill -f "submission/solve.py"` then matched the launcher and killed it; the trial ended on
    /// exit 143 with nothing to show. #680 only moved the COMMAND text out of the wrapper's argv —
    /// the ancestry stayed exposed, which is what this covers.
    ///
    /// The outer half IS the harness shape: a wrapper `bash -c` whose argv holds the needle, with
    /// this test process re-launched under it. The inner half then sweeps for the needle through the
    /// tool, so a lap round the real path is what grades the fix; the outer asserts the wrapper
    /// survived and the inner reported the exclusion.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_sweep_over_an_ancestors_text_keeps_the_session_alive() {
        // Inner pass, re-launched under the wrapper below.
        if std::env::var("JACK127_INNER").is_ok() {
            let needle =
                std::env::var("JACK127_TOKEN").expect("the token is set by the outer pass");
            // The launcher this sweep must spare: the nearest ancestor whose cmdline holds the
            // token. Recorded BEFORE the sweep, since a killed launcher cannot be asked after.
            let launcher = self_and_ancestors()
                .into_iter()
                .find(|pid| cmdline_contains(*pid, &needle))
                .expect("some ancestor holds the needle");
            let out = Bash::new()
                .call(
                    json!({ "command": format!("pkill -f {needle} 2>/dev/null") }),
                    &ctx(),
                )
                .await;
            // `pgrep`/`pkill` exit 1 when nothing matched, and the exclusion can legitimately
            // empty the match set — the ancestor was the only hit. So the STATUS is not the
            // assertion here; liveness is. Take the text from either arm: the #127 note rides a
            // failure too, since a failed sweep body must still explain itself.
            let body = match out {
                Outcome::Ok { content, .. } => content,
                Outcome::Error { message, .. } => message,
                other => panic!("the sweep over our launcher failed: {other:?}"),
            };
            let alive = Path::new(&format!("/proc/{launcher}")).exists();
            std::fs::write(
                std::env::var("JACK127_OUT").unwrap(),
                format!("alive={alive}\nlauncher={launcher}\n{body}"),
            )
            .unwrap();
            assert!(alive, "the sweep killed our launcher (pid {launcher})");
            return;
        }
        // `pid-nanos`: unique per run, so a stale process from an earlier run cannot
        // answer the sweep, and distinctive enough that `pkill -f` matches only this
        // wrapper.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token = format!("jack127-{}-{nanos}", std::process::id());
        let out_path = std::env::temp_dir().join(format!("jack127-{token}.txt"));
        let exe = std::env::current_exe().expect("test exe");
        // The needle goes into the wrapper's `-c` TEXT, so it lands in the launcher's cmdline —
        // the only place `pkill -f` can find it. `export` rather than `exec` in the script, because
        // an explicit `exec` would replace the wrapper and take the needle out of its cmdline.
        //
        // The trailing `exit $?` is load-bearing, not tidiness: `bash -c` execs its LAST command as
        // an optimisation, so the needle-bearing shell is gone either way and the sweep finds
        // nothing to spare — the test then passes, or fails, for the wrong reason. Ending on a
        // builtin keeps the wrapper alive to be excluded, and still reports the payload's status.
        let script = format!(
            "export JACK127_TOKEN={token}; {} --exact '{}' --nocapture; exit $?",
            exe.display(),
            "bash::tests::a_sweep_over_an_ancestors_text_keeps_the_session_alive"
        );
        let status = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .env("JACK127_INNER", "1")
            .env("JACK127_OUT", &out_path)
            .status()
            .expect("the wrapper shell must start");
        // Signal death is the defect: the wrapper is `bash`, and SIGTERM leaves `code()` `None`.
        assert!(
            status.code().is_some(),
            "the launcher was killed by the sweep (status {status:?})"
        );
        // NOT `status.success()`: the exclusion can empty the match set and `pkill` then exits 1,
        // which is a real possible outcome and not a failure. Liveness is the claim; the inner
        // pass asserts it too, but read it here so a killed launcher reports as such.
        let report = std::fs::read_to_string(&out_path).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        assert!(
            report.contains("alive=true"),
            "the sweep killed our launcher, or never ran: {report:?} (status {status:?})"
        );
        assert!(
            report.contains("#127"),
            "the result must say the ancestry was excluded: {report:?}"
        );
    }

    /// #127: the rewrite keeps the signal it was given and leaves everything else alone.
    ///
    /// `pkill -9 -f x` became a SIGTERM sweep in the first draft, which silently weakened it, and a
    /// non-sweep command must come back byte-identical or every call pays for the feature.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_ancestry_rewrite_keeps_the_signal_and_touches_nothing_else() {
        assert_eq!(
            exclude_ancestors("pkill -9 -f needle", &[7]),
            "pgrep -f needle | grep -vx '7' | xargs -r kill -9"
        );
        assert_eq!(
            exclude_ancestors("pkill -f needle; echo done", &[7]),
            "pgrep -f needle | grep -vx '7' | xargs -r kill; echo done"
        );
        // Nothing of ours matched: the line is returned untouched, byte for byte.
        assert_eq!(exclude_ancestors("pkill -f needle", &[]), "pkill -f needle");
        assert_eq!(exclude_ancestors("cargo test", &[7]), "cargo test");
        // A sweep without `-f` matches on `comm` only, which can never reach a launcher.
        assert_eq!(exclude_ancestors("pkill -9 cargo", &[7]), "pkill -9 cargo");
    }

    /// #197: `pgrep` is a LOOKUP, not a sweep, so it must come back byte-identical even when the
    /// pattern matches an ancestor.
    ///
    /// #127 read `pgrep` as a sweep and rewrote a read-only lookup into
    /// `pgrep … | grep -vx <own pids> | xargs -r kill`, so `pgrep -af jack` SIGTERMed every match.
    /// On 2026-12-12 that killed five sessions at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pgrep_lookup_is_never_rewritten() {
        // The exact architect command from the incident, which matches the launcher's own argv.
        // `chain` only enters the rewrite when the pattern hit an ancestor, which it does here, so
        // an empty answer would prove nothing.
        let architect = r#"pgrep -af "jack" 2>/dev/null | grep -iE "subagent|--agent" | grep -v pgrep | head -6"#;
        assert!(
            !sweep_hits_own_ancestry_pids().is_empty(),
            "the pattern must hit an ancestor for this to be the #197 case"
        );
        assert_eq!(exclude_ancestors(architect, &[7]), architect);

        // The bare shape, and the shell-pipeline shape the brief calls out.
        assert_eq!(exclude_ancestors("pgrep -f p", &[7]), "pgrep -f p");
        assert_eq!(
            exclude_ancestors("pgrep -af jack | wc -l", &[7]),
            "pgrep -af jack | wc -l"
        );

        // `pkill` in the same command still IS rewritten — the fix must not disarm the #127 guard.
        assert_eq!(
            exclude_ancestors("pgrep -f j | head -3; pkill -f needle", &[7]),
            "pgrep -f j | head -3; pgrep -f needle | grep -vx '7' | xargs -r kill"
        );
    }

    /// The #197 test's precondition: this suite's own command line carries `jack`, so the pattern
    /// resolves at least one ancestor. Asked through `pkill -f` because #197 stopped `pgrep` being
    /// scanned at all — asking with `pgrep` would assert nothing and pass vacuously.
    #[cfg(target_os = "linux")]
    fn sweep_hits_own_ancestry_pids() -> Vec<u32> {
        sweep_hits_own_ancestry("pkill -f jack")
    }

    /// #127: our own pid is always in the resolved ancestry, and the chain is ordered nearest
    /// first — the property the "exempt by pid" rewrite rests on.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_ancestry_chain_starts_at_us_and_climbs() {
        let chain = self_and_ancestors();
        assert_eq!(chain.first().copied(), Some(std::process::id()));
        assert!(chain.len() >= 2, "a test has a parent: {chain:?}");
        assert!(
            chain.iter().all(|pid| *pid != 0),
            "0 is not a pid: {chain:?}"
        );
    }

    /// #504: the guard is wired into `Bash::call`, not merely tested as a pure rule. The redirect
    /// target is inside the sink dir `JACK_CONFIG_DIR` resolves to, and the refusal proves the
    /// command never ran: the file does not exist afterwards.
    #[tokio::test]
    async fn a_redirect_into_the_debug_sink_is_refused_before_it_runs() {
        let sink = crate::debug_sink::test_config_dir().join("debug");
        std::fs::create_dir_all(&sink).unwrap();
        let target = sink.join(format!("jack-bash-{}.txt", std::process::id()));
        std::fs::remove_file(&target).ok();

        let out = Bash::new()
            .call(
                json!({ "command": format!("echo clobbered > {}", target.display()) }),
                &ctx(),
            )
            .await;

        // A guard denial, not a harness error: every hard refusal on this path reports the same
        // `guard_refused` kind, so a caller can tell "refused by a guard" from "the call misfired".
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.starts_with("<tool_use_error>"), "{reason}");
        assert!(reason.contains("#504"), "{reason}");
        assert!(reason.contains("NOT caught"), "{reason}");
        assert!(!target.exists(), "the refused command still ran");
        crate::debug_sink::test_config_dir_release();
    }

    /// The root both #880 tests below pin. One value for both, so their `set_var` calls cannot
    /// race each other in the shared test process.
    fn guard_root() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("jack-880-bash-{}", std::process::id()));
        std::env::set_var(jack_config::worktree::WORKTREE_ROOT_KEYS[0], &root);
        root
    }

    /// Where the guard actually wants the checkout: the root is per-REPOSITORY, and `ctx()` runs in
    /// the temp dir, so the refusal adds that repo level. Computed the same way the guard does so
    /// the assertion cannot drift from it.
    fn expected_under_root(root: &std::path::Path, slug: &str) -> std::path::PathBuf {
        jack_config::worktree::repo_root(root, &std::env::temp_dir()).join(slug)
    }

    /// #880: the guard is wired into `Bash::call`, not merely tested as a pure rule. A `worktree
    /// add` outside the managed root is refused BEFORE the shell runs, and the refusal names the
    /// path under the root. The root is pinned through `JACK_WORKTREE_ROOT` so the assertion does
    /// not depend on where this machine keeps its home.
    #[tokio::test]
    async fn a_worktree_add_outside_the_managed_root_is_refused_before_it_runs() {
        let root = guard_root();

        let out = Bash::new()
            .call(
                json!({ "command": "git worktree add ../scattered-wt" }),
                &ctx(),
            )
            .await;

        match out {
            Outcome::Error { message, .. } => {
                assert!(message.starts_with("<tool_use_error>"), "{message}");
                assert!(message.contains("#880"), "{message}");
                // The refusal must be actionable: the exact path under the root, ready to re-run.
                let expected = expected_under_root(&root, "scattered-wt");
                assert!(
                    message.contains(&expected.display().to_string()),
                    "the refusal must name {expected:?}: {message}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// #880: a command already under the root runs untouched, and anything that is not a
    /// `worktree add` is not the guard's business.
    #[tokio::test]
    async fn a_worktree_add_under_the_root_and_other_commands_are_not_refused() {
        let root = guard_root();
        let inside = expected_under_root(&root, "inside");

        for command in [
            format!("git worktree add {}", inside.display()),
            "echo hello".to_string(),
            "git worktree list".to_string(),
        ] {
            let out = Bash::new()
                .call(json!({ "command": command }), &ctx())
                .await;
            assert!(
                !matches!(&out, Outcome::Error { message, .. } if message.contains("#880")),
                "{command} was refused: {out:?}"
            );
        }
    }

    #[tokio::test]
    async fn schema_pins_the_required_command_property() {
        let schema = Bash::new().schema();
        assert_eq!(schema["required"][0], "command");
        assert_eq!(schema["additionalProperties"], false);
        let props = schema["properties"].as_object().unwrap();
        for key in [
            "command",
            "description",
            "timeout",
            "run_in_background",
            "dangerouslyDisableSandbox",
        ] {
            assert!(props.contains_key(key), "missing property {key}");
        }
    }

    /// #680: the `timeout` property is the ONLY place the model can learn the bound, so it must
    /// state all three facts. The numbers are read from the constants the call path enforces
    /// (`.unwrap_or(DEFAULT_TIMEOUT_MS).min(MAX_TIMEOUT_MS)`), so a widened or narrowed bound
    /// cannot leave the prose claiming a value nothing enforces.
    #[tokio::test]
    async fn the_timeout_property_states_the_default_the_ceiling_and_what_expiry_does() {
        let schema = Bash::new().schema();
        let text = schema["properties"]["timeout"]["description"]
            .as_str()
            .expect("the timeout property carries a description");
        let default = DEFAULT_TIMEOUT_MS.to_string();
        let ceiling = MAX_TIMEOUT_MS.to_string();
        assert!(
            text.contains(&default),
            "the model is never told the default it will be held to: {text}"
        );
        assert!(
            text.contains(&ceiling),
            "the model is never told the ceiling: {text}"
        );
        assert!(
            text.contains("process group"),
            "the model is not told that expiry kills the whole process group: {text}"
        );
        assert!(
            text.contains("still returned"),
            "the model is not told that the captured output survives the kill: {text}"
        );
        // #9: the ceiling is an hour and an ask past it is accepted-then-clamped, not refused. The
        // property must say BOTH, or the model reads the number and still cannot tell whether an
        // over-long ask is an error or a silently shortened call.
        assert!(
            text.contains("clamped"),
            "the model is not told that an over-max ask is clamped rather than refused: {text}"
        );
        assert!(
            text.contains("result says so"),
            "the model is not told that the clamp is reported back to it: {text}"
        );
    }

    /// #9: the description bullet and the schema property carry the SAME ceiling. The property is
    /// what the model reads on the call, but the description is the instruction sheet it reads
    /// FIRST — a bullet still saying "up to 600000ms / 10 minutes" would keep sending it to
    /// `run_in_background` for work an hour now covers, and the two copies would disagree inside
    /// one session. Both numbers are read off the constants; the phrasing around them is free.
    #[test]
    fn the_description_states_the_same_ceiling_as_the_schema() {
        let text = Bash::new().description().to_string();
        assert!(
            text.contains(&MAX_TIMEOUT_MS.to_string()),
            "the description does not state the ceiling the call path enforces ({MAX_TIMEOUT_MS}): \
             {text}"
        );
        assert!(
            text.contains(&DEFAULT_TIMEOUT_MS.to_string()),
            "the description does not state the default it will be held to: {text}"
        );
        // The two copies must not merely both be present — the description must not still claim a
        // DIFFERENT bound. A stale bullet would carry the superseded number after `up to`; the bare
        // `600000ms` cannot be the probe because it is a SUBSTRING of `3600000ms`.
        assert!(
            !text.contains("up to 600000ms"),
            "the description still advertises the superseded ten-minute ceiling: {text}"
        );
    }

    /// #680: the description must point at the way OUT of the bound, not just state it. A model
    /// that only meets the limit by tripping it runs its long builds in the foreground. The whole
    /// clause is pinned, so a rewrite that keeps the words but loses the instruction (or the
    /// `Monitor` half of it) fails here rather than shipping unread.
    #[test]
    fn the_description_names_the_background_path_for_work_that_cannot_fit() {
        let text = Bash::new().description().to_string();
        assert!(
            text.contains(
                "outlive that bound — a build, a training run, a download, a long-running \
                 server — should go to `run_in_background` and be watched with `Monitor`"
            ),
            "{text}"
        );
    }

    /// #9: the ceiling must be LEGIBLE at, not discoverable after, the trip.
    ///
    /// A caller that asked for more than the maximum used to be clamped in silence: the command was
    /// held to the ceiling and the result said nothing, so an over-long ask was indistinguishable
    /// from a command that hung, and the model's cheapest next move was to re-run the identical
    /// call against the identical wall. The over-max shape is the slow one (`sleep` past the
    /// ceiling), so the ceiling is overridden to a tiny value rather than waiting an hour: the
    /// assertion is about the note, not about the number, and the number is pinned separately by
    /// `the_timeout_property_states_the_default_the_ceiling_and_what_expiry_does`.
    #[tokio::test]
    async fn an_over_max_timeout_is_clamped_and_the_result_says_so() {
        let dir = std::env::temp_dir();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "clamp".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        // Ask for an hour; the ceiling is at least that, so this alone would not clamp. Ask for
        // 10x the ceiling instead — always over, whatever the constant is set to.
        let asked = MAX_TIMEOUT_MS.saturating_mul(10);
        // `true` finishes immediately, so the clamp is observable without waiting out any bind.
        let out = Bash::new()
            .call(json!({ "command": "true", "timeout": asked }), &ctx)
            .await;
        let content = match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected Ok, got {other:?}"),
        };
        assert!(
            content.contains(&asked.to_string()),
            "the result does not say what was asked for ({asked}): {content}"
        );
        assert!(
            content.contains(&MAX_TIMEOUT_MS.to_string()),
            "the result does not say what it was clamped to: {content}"
        );
        assert!(
            content.contains("run_in_background"),
            "the clamp names no way out for work that cannot fit: {content}"
        );
    }

    #[tokio::test]
    async fn runs_in_the_context_cwd() {
        let dir = std::env::temp_dir();
        let ctx = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "cwd".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let out = Bash::new().call(json!({ "command": "pwd" }), &ctx).await;
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                // `/tmp` may be a symlink (e.g. /private/tmp); assert the resolved dir matches.
                let want = std::fs::canonicalize(&dir).unwrap_or(PathBuf::from(&dir));
                let got = std::fs::canonicalize(stdout.trim()).unwrap_or_default();
                assert_eq!(got, want);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #604: a spawned shell actually SEES the session scratch dir as its temp dir.
    ///
    /// This is the load-bearing end-to-end check: it goes through the real `Bash` tool, spawns the
    /// real shell, and reads `$TMPDIR` / `$TMP` back out of it. A resolver test that only compared
    /// paths would not prove the enforcement reached a child. `scratch_tmpdir` is set directly on
    /// the context rather than by mutating the process env, so the test cannot race the harness.
    #[tokio::test]
    async fn a_spawned_shell_sees_the_scratch_dir_as_its_temp_dir() {
        let root = std::env::temp_dir().join(format!("jack-604-spawn-{}", std::process::id()));
        let scratch = root
            .join("jack-1000")
            .join("-import-ws")
            .join("session-604");
        std::fs::create_dir_all(&scratch).expect("the scratch dir");
        let ctx = ToolContext {
            workspace_root: root.clone(),
            cwd: root.clone(),
            call_id: "scratch-tmpdir".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: Some(scratch.clone()),
            shim_path: None,
        };
        let out = Bash::new()
            .call(
                // #709: three lines — the two vars, then the carrier, which the command must NOT
                // be able to see (the program strips it before the script runs).
                json!({
                    "command": "printf '%s\\n%s\\n%s\\n' \"$TMPDIR\" \"$TMP\" \"$JACK_BASH_TMPDIR\""
                }),
                &ctx,
            )
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let seen: Vec<&str> = stdout.lines().collect();
                // `/tmp` may be a symlink (e.g. `/private/tmp`); compare resolved paths.
                let want = std::fs::canonicalize(&scratch).unwrap_or_else(|_| scratch.clone());
                for (idx, var) in ["TMPDIR", "TMP"].into_iter().enumerate() {
                    let got = std::fs::canonicalize(seen.get(idx).copied().unwrap_or_default())
                        .unwrap_or_default();
                    assert_eq!(
                        got, want,
                        "{var} must point at the session scratch dir; stdout was {stdout:?}"
                    );
                }
                assert_eq!(
                    seen.get(2).copied().unwrap_or_default(),
                    "",
                    "JACK_BASH_TMPDIR is an implementation carrier and must not leak; stdout was \
                     {stdout:?}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte after the declared voice substitutions — the count
        // carries every row of `ops/tool-voice-substitutions.json` that touches this scaffold
        // (#680 extends the timeout bullet, #9 moves the ceiling inside it), so an edit or re-wrap
        // moves the count.
        assert_eq!(Bash::new().description().len(), 10_612);
        assert!(Bash::new()
            .description()
            .starts_with("Executes a given bash command and returns its output."));
    }

    #[test]
    fn description_is_rendered_from_the_session_environment() {
        // #304: the description is BUILT per session. The captured environment renders the
        // pinned bytes; a session outside a git repository must not be told to
        // commit, and a session with no `Grep` must not be told to prefer it.
        let captured = crate::description::DescriptionEnv::captured();
        let reference = Bash::with_env(&captured);
        assert!(reference
            .description()
            .contains("# Committing changes with git"));

        let no_git = crate::description::DescriptionEnv {
            git: false,
            ..crate::description::DescriptionEnv::captured()
        };
        let rendered = Bash::with_env(&no_git);
        assert!(!rendered
            .description()
            .contains("# Committing changes with git"));
        assert!(rendered.description().contains("# Other common operations"));
        assert!(!rendered.description().contains("{{"));
    }

    #[test]
    fn the_setting_is_off_unless_it_says_on() {
        // #428: the ONE setting. Only an explicit truthy value enables confinement, so an unset,
        // empty, misspelled or nonsense value leaves the pre-#428 path exactly as it was. Pure over
        // an `Option<&str>` so the rule is tested without racing on shared process state.
        for on in ["1", "true", "TRUE", "yes", "on", " true "] {
            assert_eq!(
                Confinement::from_value(Some(on)),
                Confinement::On,
                "`{on}` must enable confinement"
            );
        }
        for off in [
            None,
            Some(""),
            Some("  "),
            Some("0"),
            Some("false"),
            Some("no"),
        ] {
            assert_eq!(
                Confinement::from_value(off),
                Confinement::Off,
                "`{off:?}` must leave confinement off"
            );
        }
    }

    /// On a build with no confining backend there is nothing to enforce with, so an operator who
    /// asked for confinement must be REFUSED rather than handed a silent unconfined run.
    ///
    /// Gated to exactly the configurations that use the pass-through backend: everything except
    /// Linux-with-`linux-sandbox`. On Linux with the feature the native backend IS available, so
    /// this expectation would be wrong there — and that direction is asserted in
    /// `tests/bash_confinement.rs` instead.
    #[cfg(not(all(target_os = "linux", feature = "linux-sandbox")))]
    #[tokio::test]
    async fn refuses_rather_than_runs_unconfined_with_no_backend() {
        let dir = std::env::temp_dir();
        let context = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "bash-no-backend".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        // A command whose side effect is visible, so "refused" cannot be confused with "ran".
        let marker = dir.join(format!("jack-428-must-not-exist-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let out = Bash::new()
            .with_confinement(true)
            .call(
                json!({ "command": format!("touch {}", marker.display()) }),
                &context,
            )
            .await;
        let message = match &out {
            Outcome::Error { message, .. } => message.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(
            message.contains("cannot be enforced here"),
            "the refusal must say confinement cannot be enforced here: {message}"
        );
        assert!(
            !marker.exists(),
            "the command must NOT run when confinement is unavailable"
        );
    }

    /// #Cost4: a refusal is a redirect. `dangerouslyDisableSandbox` is refused before anything
    /// spawns, so this runs on every host — and the refusal must hand back the one-field fix
    /// (the same command, the flag dropped) rather than a bare "no" that costs a model round to
    /// get past. The rejected form is named as not to be re-sent, which is what a model otherwise
    /// does next.
    #[tokio::test]
    async fn the_disable_sandbox_refusal_names_the_allowed_alternative() {
        let dir = std::env::temp_dir();
        let context = ToolContext {
            workspace_root: dir.clone(),
            cwd: dir.clone(),
            call_id: "bash-disable-sandbox".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let out = Bash::new()
            .with_confinement(true)
            .call(
                json!({ "command": "true", "dangerouslyDisableSandbox": true }),
                &context,
            )
            .await;
        let message = match &out {
            Outcome::Error { message, .. } => message.clone(),
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(
            message.contains("The allowed alternative:"),
            "the refusal must name the alternative: {message}"
        );
        assert!(
            message.contains("`\"dangerouslyDisableSandbox\": false`")
                && message.contains("with the field omitted"),
            "the alternative must be the exact one-field fix (drop it / set it false): {message}"
        );
        assert!(
            message.contains("Keep the command unchanged"),
            "the fix must not send the model looking for a different command: {message}"
        );
        assert!(
            message.contains("do not repeat the rejected form"),
            "the rejected form must be named as not to be re-sent: {message}"
        );
    }

    // ---- #431: `run_in_background` ----

    /// Records what the session is told, so the seam can be asserted without a session.
    #[derive(Default)]
    struct RecordingShells {
        dir: PathBuf,
        started: std::sync::Mutex<Vec<crate::ShellJob>>,
        finished: std::sync::Mutex<Vec<crate::ShellCompletion>>,
        /// #913: one entry per `progressed` call, so the poller's log-growth stamp is assertable.
        progressed: std::sync::Mutex<Vec<String>>,
    }

    /// The scratch dir AND the background jobs a test started, cleaned up on every exit path.
    ///
    /// #644: a panicking assertion used to leave two things behind — the `jack-431-jobs-*` dir and
    /// the job's own shell process group, which for the watcher test is a `while` loop polling a
    /// gate the test will now never write. The product spawns those shells with `process_group(0)`
    /// (detached by design, #371), so nothing ties their lifetime to this process; the guard is that
    /// tie: on drop it SIGKILLs the group of any job the test never saw finish, then removes the
    /// directory.
    ///
    /// Only a group that still has a LIVE member is signalled (the product's own
    /// [`super::group_has_live_member`] definition of live, which treats a zombie as gone), so a
    /// group id that has already been recycled cannot take an unrelated process out. `Deref` keeps
    /// the call sites reading as before (`sinks.dir`, `sinks.started`, `sinks.finished`).
    struct ShellScratch(std::sync::Arc<RecordingShells>);

    impl std::ops::Deref for ShellScratch {
        type Target = RecordingShells;

        fn deref(&self) -> &RecordingShells {
            &self.0
        }
    }

    impl Drop for ShellScratch {
        fn drop(&mut self) {
            // A test that observed every completion has already stopped its jobs (the monitor
            // thread reaps them), so there is nothing to signal and no group id to reuse.
            let finished = self
                .0
                .finished
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len();
            let started = self
                .0
                .started
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len();
            if finished < started {
                for job in self
                    .0
                    .started
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                {
                    let Some(group) = job.process_group else {
                        continue;
                    };
                    // `group_has_live_member` is Linux-only; elsewhere the group id is still the
                    // shell's pid and the kill is unconditional but bounded to this test's jobs.
                    #[cfg(target_os = "linux")]
                    if !super::group_has_live_member(group) {
                        continue;
                    }
                    // SAFETY: a negative pid addresses the whole group; ESRCH on an exited group is
                    // expected and ignored — this is a kill, not a probe.
                    unsafe {
                        libc::kill(-(group as libc::pid_t), libc::SIGKILL);
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&self.0.dir);
        }
    }

    impl crate::BackgroundShells for RecordingShells {
        fn output_dir(&self) -> PathBuf {
            self.dir.clone()
        }

        fn started(&self, job: &crate::ShellJob) {
            self.started.lock().unwrap().push(job.clone());
        }

        fn finished(&self, completion: crate::ShellCompletion) {
            self.finished.lock().unwrap().push(completion);
        }

        fn progressed(&self, id: &str) {
            self.progressed.lock().unwrap().push(id.to_string());
        }
    }

    fn recording_shells(label: &str) -> (ShellScratch, ToolContext) {
        let dir =
            std::env::temp_dir().join(format!("jack-431-jobs-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sinks = std::sync::Arc::new(RecordingShells {
            dir: dir.clone(),
            ..Default::default()
        });
        let ctx = ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "bash-431".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: Some(sinks.clone()),
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        (ShellScratch(sinks), ctx)
    }

    /// Without a supervision seam a background request is REFUSED. It must not silently run in
    /// the foreground — that is exactly the old lie the flag used to tell.
    #[tokio::test]
    async fn a_background_request_with_no_seam_is_refused() {
        let ctx = ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "bash-431-no-seam".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let marker =
            std::env::temp_dir().join(format!("jack-431-must-not-exist-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let out = Bash::new()
            .call(
                json!({
                    "command": format!("touch {}", marker.display()),
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert!(
                message.contains("not available in this session"),
                "the refusal must name the missing seam: {message}"
            ),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(!marker.exists(), "a refused background call must not run");
    }

    /// The flag is ACTED ON: the call returns before the command finishes, the session is told the
    /// job started and then that it finished, and the completion carries the output tail.
    ///
    /// "Returns early" is a control-flow fact, not a stopwatch reading: the script cannot exit
    /// until this test creates `gate`, the same sentinel
    /// `a_background_job_waits_for_its_process_tree_before_reporting` uses. A call that returned
    /// while the gate is still absent did not wait for the command. The old `elapsed < 800ms`
    /// bound measured only spawn latency, so a loaded runner could red it in code the MR never
    /// touched while proving nothing the gate does not prove more strongly.
    #[tokio::test]
    async fn a_background_call_returns_early_and_reports_the_finished_job() {
        let (sinks, ctx) = recording_shells("early");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let gate = sinks.dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        let command = format!(
            "until [ -e '{gate}' ]; do sleep 0.02; done; echo SHELL-TAIL-431",
            gate = gate.display()
        );
        let out = Bash::new()
            .call(
                json!({
                    "command": command,
                    "description": "slow job",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        let content = match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected the dispatch result, got {other:?}"),
        };
        // The call returned with the gate still absent, so the script cannot have exited and
        // nothing released it: the call did not wait for the background command.
        assert!(
            !gate.exists(),
            "the call released the gate itself; it waited for the background command"
        );
        // No completion may be reported while the script is gated. If one is, that is a product
        // race (a completion announced before the command finished), not test timing.
        assert!(
            sinks.finished.lock().unwrap().is_empty(),
            "a completion was reported while the background command was still gated"
        );
        // The job starts synchronously, so the started callback has fired by the time we look.
        let started_jobs = sinks.started.lock().unwrap().clone();
        assert_eq!(started_jobs.len(), 1, "one job was recorded as started");
        assert!(
            content.contains(&started_jobs[0].id),
            "the dispatch result names the job id: {content}"
        );
        assert_eq!(started_jobs[0].command, command);
        assert!(
            started_jobs[0].output_path.exists(),
            "the job's output file exists at dispatch"
        );
        assert!(
            started_jobs[0].process_group.is_some(),
            "a background job records its process group so a targeted stop can signal it"
        );

        // Release the script; only now can it exit. The monitor thread then reports the completion,
        // and the tail it carries can only hold SHELL-TAIL-431 after the release — so a completion
        // that arrived before the gate would fail the tail assertion below, not merely be slow.
        std::fs::write(&gate, b"go").expect("release the background command");
        let deadline = Instant::now() + Duration::from_secs(15);
        while sinks.finished.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the background job never reported a completion"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        let done = sinks.finished.lock().unwrap().clone();
        assert_eq!(done[0].exit_code, Some(0));
        assert!(
            done[0].output_tail.contains("SHELL-TAIL-431"),
            "the completion carries the job's output tail: {}",
            done[0].output_tail
        );
        assert!(!done[0].is_error());
        let _ = std::fs::remove_dir_all(sinks.dir.clone());
    }

    /// #330: a `nohup … &` job leaves the count on its own, within seconds.
    ///
    /// The operator's 5-jobs-for-19-hours case: the launcher backgrounds a grandchild and exits at
    /// once, so nothing ever posted a terminal transition for it and the session kept counting a
    /// job that could not run again. The fix is the liveness sweep, so the assertion is on the
    /// count itself — the job must leave `active_waits` once its group is gone, without a stop and
    /// without the sweep being asked for by the caller.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_backgrounded_nohup_job_leaves_the_active_wait_count() {
        let (sinks, ctx) = recording_shells("nohup-leak");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        // The launcher forks a grandchild in the background and returns immediately. `sleep 1` is
        // long enough that the group is still alive when the call returns — so a count that is
        // empty here did not simply race the fork — and short enough for the wait below.
        let out = Bash::new()
            .call(
                json!({
                    "command": "nohup sleep 1 > /dev/null 2>&1 & echo started",
                    "description": "nohup-launcher",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        let content = match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected the dispatch result, got {other:?}"),
        };
        // The tool's content describes the JOB, not the command's stdout — the command's own
        // "started" goes to the job's output file, not into the dispatch result.
        assert!(
            content.contains("Command running in background with id"),
            "the dispatch result names the job: {content}"
        );
        // The store is process-global and the test binary runs tests in parallel, so the entry is
        // identified by its unique description rather than by a bare count.
        let deadline = Instant::now() + Duration::from_secs(20);
        while !crate::active_waits::snapshot().is_some_and(|shown| {
            shown
                .iter()
                .any(|(what, _)| what.contains("nohup-launcher"))
        }) {
            assert!(Instant::now() < deadline, "the job never entered the count");
            std::thread::sleep(Duration::from_millis(25));
        }
        // Now it must LEAVE. The sweep is the backstop a caller gets for free; here it is run in the
        // poll so the test cannot hang on a cadence the product does not actually use.
        loop {
            let _ = crate::active_waits::sweep();
            let still = crate::active_waits::snapshot().is_some_and(|shown| {
                shown
                    .iter()
                    .any(|(what, _)| what.contains("nohup-launcher"))
            });
            if !still {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a finished background job is still counted"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(sinks.dir.clone());
    }

    /// #330: the shell's own reaper settles the wait, without any sweep.
    ///
    /// This is the PRIMARY path and it is deliberately separate from the sweep test above: a job
    /// whose completion thread runs must clear its entry by itself, so the count is correct even on
    /// a session that never paints a frame. `active_waits` is process-global, so the id is checked
    /// through the snapshot rather than by a bare count.
    #[tokio::test]
    async fn a_finished_background_job_settles_its_own_wait() {
        let (sinks, ctx) = recording_shells("settles");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let out = Bash::new()
            .call(
                json!({
                    "command": "echo done",
                    "description": "quick job",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        let id = match out {
            Outcome::Ok { content, .. } => {
                let started = sinks.started.lock().unwrap().clone();
                assert_eq!(started.len(), 1, "one job started");
                assert!(content.contains(&started[0].id));
                started[0].id.clone()
            }
            other => panic!("expected the dispatch result, got {other:?}"),
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while sinks.finished.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the job never finished");
            std::thread::sleep(Duration::from_millis(25));
        }
        // The completion is delivered; the wait must be gone with it, with no sweep involved.
        let shown = crate::active_waits::snapshot().expect("a session is registered");
        assert!(
            !shown.iter().any(|(what, _)| what.contains("quick job")),
            "the ended job left its wait behind: {shown:?}"
        );
        let _ = id;
        let _ = std::fs::remove_dir_all(sinks.dir.clone());
    }

    /// #490: a background shell does NOT wake the lead while it runs, and the dispatch result must
    /// say so and point at the tool that does.
    ///
    /// The dogfood defect: J2 armed `ops/ci-watch.py` as a `run_in_background` shell, said "the
    /// watcher will report the first blocking red as EARLY-RED", and ended its turn. The watcher
    /// printed EARLY-RED mid-run — `watch()` loops until the pipeline TERMINALISES, so it had not
    /// exited — and nothing woke the lead. A poll loop is the shape the Monitor tool exists for;
    /// a background shell reports once, at exit.
    ///
    /// The gate is behavioural, not a string check: the script prints WATCHER-RED and then keeps
    /// polling a gate only this test releases, so "no completion before the release" can only mean
    /// the mid-run line was not delivered. The result text must then name the Monitor tool, which is
    /// what the lead reads at the moment it decides to watch something. On the pre-#490 tree that
    /// sentence is absent, so this test fails there.
    #[tokio::test]
    async fn a_background_watcher_line_does_not_wake_the_lead_while_it_runs() {
        let (sinks, ctx) = recording_shells("watcher");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let gate = sinks.dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        // The ci-watch shape: print the event, then KEEP POLLING. The loop cannot reach its exit on
        // its own — it waits for a file only this test creates — so "no completion yet" is a
        // control-flow fact, not a sleep long enough to usually hold under load.
        let command = format!(
            "echo WATCHER-RED-490; while [ ! -e '{gate}' ]; do sleep 0.02; done; echo WATCHER-DONE",
            gate = gate.display()
        );
        let out = Bash::new()
            .call(
                json!({
                    "command": command,
                    "description": "ci watcher",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        let content = match out {
            Outcome::Ok { content, .. } => content,
            other => panic!("expected the dispatch result, got {other:?}"),
        };
        let job = sinks
            .started
            .lock()
            .unwrap()
            .first()
            .cloned()
            .expect("the watcher was recorded as started");

        // The line is really on disk — the watcher DID report — while the shell is still running.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let log = std::fs::read_to_string(&job.output_path).unwrap_or_default();
            if log.contains("WATCHER-RED-490") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the watcher never printed its line: {log:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // ... and nothing reached the session: a background shell has no mid-run delivery path.
        assert!(
            sinks.finished.lock().unwrap().is_empty(),
            "a background shell reported while its watcher loop was still running (#490)"
        );

        // The steer the lead reads: this shape needs a Monitor, whose windows DO wake it.
        assert!(
            content.contains("Monitor"),
            "the background result must point a would-be watcher at the Monitor tool, got: {content}"
        );

        // Release the loop; the completion then arrives as the single, exit-time wake.
        std::fs::write(&gate, b"go").expect("release the watcher");
        let deadline = Instant::now() + Duration::from_secs(15);
        while sinks.finished.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the watcher never reported its completion after the release"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        let done = sinks.finished.lock().unwrap().clone();
        assert!(
            done[0].output_tail.contains("WATCHER-DONE"),
            "the exit-time report carries what the watcher wrote: {}",
            done[0].output_tail
        );
        let _ = std::fs::remove_dir_all(sinks.dir.clone());
    }

    /// #913: a background job's only sign of life is its log growing. The poller must therefore
    /// report growth as progress, or the registry clock stays at `register` and a healthy watcher
    /// printing a heartbeat is flagged `stalled` at the 300 s default.
    ///
    /// The loop CANNOT exit on its own: it waits for a gate only this test writes, so the progress
    /// observed below is a property of the control flow and not of a lucky sleep.
    #[tokio::test]
    async fn a_writing_background_job_reports_progress() {
        let (sinks, ctx) = recording_shells("progress");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let gate = sinks.dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        let command = format!(
            "echo PROGRESS-FIRST; while [ ! -e '{gate}' ]; do sleep 0.02; done; echo PROGRESS-LAST",
            gate = gate.display()
        );
        let out = Bash::new()
            .call(
                json!({
                    "command": command,
                    "description": "heartbeat",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "dispatch: {out:?}");
        let job = sinks
            .started
            .lock()
            .unwrap()
            .first()
            .cloned()
            .expect("the job was recorded as started");

        // The poller samples once a second, so the growth must be seen within a couple of seconds.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if !sinks.progressed.lock().unwrap().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the poller never reported the log growth as progress (#913)"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            sinks.finished.lock().unwrap().is_empty(),
            "progress must not be mistaken for completion while the loop still runs"
        );

        // Second growth: the stamp is per change, not once per job — a job that keeps writing keeps
        // un-stalling rather than going quiet again after its first line.
        let seen = sinks.progressed.lock().unwrap().len();
        std::fs::write(&gate, b"go").expect("release the loop");
        let deadline = Instant::now() + Duration::from_secs(20);
        while sinks.progressed.lock().unwrap().len() <= seen {
            assert!(
                Instant::now() < deadline,
                "a further growth did not report progress again (#913)"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            sinks
                .progressed
                .lock()
                .unwrap()
                .iter()
                .all(|id| id == &job.id),
            "progress is stamped against the job's own id"
        );
        // Release the completion so the guard's kill lands on nothing.
        let deadline = Instant::now() + Duration::from_secs(20);
        while sinks.finished.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "the job never finished");
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = std::fs::remove_dir_all(sinks.dir.clone());
    }

    /// #463: the job is the whole process tree, not the launcher shell.
    ///
    /// `$SHELL -c "( loop ) &"` forks the real work and exits at once. Completion used to fire on
    /// that direct-shell exit: it killed the group, so the loop's output — still buffered in the
    /// live child — was lost and the lead was told a job it had started had "finished" with an
    /// empty log while the loop was only just beginning. The completion must wait for every
    /// process in the group to leave the running state, then read what they wrote.
    ///
    /// The loop CANNOT reach its exit on its own: it waits for `GATE`, which only this test
    /// creates. So "no completion yet" is a property of the control flow, not of a sleep long
    /// enough to usually hold under load.
    #[tokio::test]
    async fn a_background_job_waits_for_its_process_tree_before_reporting() {
        let (sinks, ctx) = recording_shells("tree");
        std::fs::create_dir_all(&sinks.dir).expect("job dir");
        let gate = sinks.dir.join("gate");
        let _ = std::fs::remove_file(&gate);
        // The launcher writes its line itself (so it is in the log before the shell exits), then
        // forks the loop and exits. The loop inherits the same output file and process group.
        let command = format!(
            "echo LAUNCHER-DONE; ( while [ ! -e '{gate}' ]; do echo TICK; sleep 0.1; done; \
             echo TREE-DONE ) &",
            gate = gate.display()
        );
        let out = Bash::new()
            .call(
                json!({
                    "command": command,
                    "description": "forked loop",
                    "run_in_background": true,
                }),
                &ctx,
            )
            .await;
        assert!(out.is_ok(), "dispatch: {out:?}");
        let job = sinks.started.lock().unwrap()[0].clone();

        // The launcher shell always writes this before it exits; waiting on it proves the shell
        // has run, without assuming anything about how fast the fork lands.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let log = std::fs::read_to_string(&job.output_path).unwrap_or_default();
            if log.contains("LAUNCHER-DONE") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the launcher shell never wrote its line: {log:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // NEGATIVE: while the gate is absent the loop cannot exit, so a reported completion here
        // is the #463 defect (the launcher's exit announced for the whole tree). The buggy
        // completion fires within milliseconds of the launcher exit, so this window catches it;
        // the fix cannot fire at all until the gate makes the loop end.
        let watch = Instant::now() + Duration::from_millis(800);
        while Instant::now() < watch {
            assert!(
                sinks.finished.lock().unwrap().is_empty(),
                "a completion was announced while the forked loop was still running (#463)"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        // Release the loop; only now may the job end — and its output must be in the tail.
        std::fs::write(&gate, b"go").expect("release the loop");
        let deadline = Instant::now() + Duration::from_secs(15);
        while sinks.finished.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the background job never reported after its whole tree exited"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let done = sinks.finished.lock().unwrap().clone();
        assert_eq!(done.len(), 1, "one completion per job");
        assert!(
            done[0].output_tail.contains("TREE-DONE"),
            "the completion must carry the output the live child wrote: {:?}",
            done[0].output_tail
        );
        let _ = std::fs::remove_dir_all(&sinks.dir);
    }

    /// #644: a scratch dir removed on every exit path, `panic!` included.
    ///
    /// [`ShellScratch`] covers the tests that go through [`recording_shells`]; this one does not,
    /// and its old `remove_dir_all` sat after the last assertion, so a failing assertion leaked the
    /// dir. Same class, same fix: the removal happens in `Drop`, during unwinding too.
    struct TailScratch(PathBuf);

    impl std::ops::Deref for TailScratch {
        type Target = std::path::Path;

        fn deref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TailScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `read_tail` bounds the evidence: many lines cannot blow the fold's budget.
    #[test]
    fn the_output_tail_is_bounded_by_lines_and_bytes() {
        let dir =
            TailScratch(std::env::temp_dir().join(format!("jack-431-tail-{}", std::process::id())));
        std::fs::create_dir_all(&*dir).unwrap();
        let path = dir.join("big.log");
        let mut text = String::new();
        for i in 0..500 {
            text.push_str(&format!("line-{i}\n"));
        }
        std::fs::write(&path, &text).unwrap();
        let tail = read_tail(&path);
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), BACKGROUND_TAIL_LINES);
        assert_eq!(lines.last().copied(), Some("line-499"));
        assert!(tail.len() <= BACKGROUND_TAIL_BYTES);
        // No explicit teardown: `TailScratch::drop` removes the dir on the normal AND the
        // panicking path. A bare `remove_dir_all(&dir)` here would not even compile — `&TailScratch`
        // is not `AsRef<Path>`.
    }

    /// #913: a heartbeat reprinting one line must not spend the whole tail on it, and a busy log
    /// must survive verbatim. Both halves in one test so the fold cannot pass by eating the build.
    #[test]
    fn a_repeating_line_is_folded_to_one_line_with_its_count() {
        let dir =
            TailScratch(std::env::temp_dir().join(format!("jack-913-fold-{}", std::process::id())));
        std::fs::create_dir_all(&*dir).unwrap();
        let path = dir.join("beat.log");
        let mut text = String::from("PREAMBLE\n");
        for _ in 0..40 {
            text.push_str("heartbeat ok\n");
        }
        text.push_str("DISTINCT-A\nDISTINCT-B\n");
        std::fs::write(&path, &text).unwrap();

        let tail = read_tail(&path);
        let lines: Vec<&str> = tail.lines().collect();
        assert!(
            lines.contains(&"heartbeat ok  (\u{d7}40)"),
            "the run is folded to one line stating its count: {tail:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with("heartbeat ok"))
                .count(),
            1,
            "the heartbeat costs exactly one row"
        );
        // Not a blanket dedupe: the lines that differed are all still there, in order.
        let kept: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| l.starts_with("DISTINCT-") || *l == "PREAMBLE")
            .collect();
        assert_eq!(kept, vec!["PREAMBLE", "DISTINCT-A", "DISTINCT-B"]);
    }

    /// #696: a scripted observer for these tests — answers from a fixed list in order, repeats the
    /// last answer once the list runs out, and records what it was shown so a test can assert the
    /// SIGNALS as well as the action. Stands in for Hunch, which is what a session wires in.
    struct Scripted {
        answers: Mutex<std::collections::VecDeque<crate::observe::Action>>,
        seen: Mutex<Vec<crate::observe::ObserveRequest>>,
    }

    impl Scripted {
        fn new(answers: Vec<crate::observe::Action>) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                answers: Mutex::new(answers.into()),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn looks(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    impl crate::observe::OutputObserver for Scripted {
        fn look(&self, request: &crate::observe::ObserveRequest) -> crate::observe::Action {
            self.seen.lock().unwrap().push(request.clone());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(crate::observe::Action::Continue)
        }
    }

    /// #696: an observer that THINKS for `after` before answering — the shape of a real judge,
    /// which is a network round trip rather than an instant. This is what makes the cost of an
    /// inline look measurable: the wait loop used to be unable to reap its child for this long.
    struct Slow {
        after: Duration,
        action: crate::observe::Action,
        looks: std::sync::atomic::AtomicUsize,
        completed: std::sync::atomic::AtomicUsize,
    }

    impl Slow {
        fn new(after: Duration, action: crate::observe::Action) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                after,
                action,
                looks: std::sync::atomic::AtomicUsize::new(0),
                completed: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn looks(&self) -> usize {
            self.looks.load(std::sync::atomic::Ordering::SeqCst)
        }

        /// Looks that have RETURNED. Read as a causal witness that needs no clock: if this is
        /// still 0 when the call is back, the call did not wait for the judgement.
        fn completed(&self) -> usize {
            self.completed.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl crate::observe::OutputObserver for Slow {
        fn look(&self, _request: &crate::observe::ObserveRequest) -> crate::observe::Action {
            self.looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(self.after);
            self.completed
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.action.clone()
        }
    }

    /// #696: the cost this change removes. A call that finishes WHILE the judge is still thinking
    /// must not wait for that judgement, and must not be ended by it either.
    ///
    /// The scheduling is unchanged — the look is taken on the same backing-off schedule — so the
    /// only thing under test is where the judge call happens. Inline, this call cannot return before
    /// the observer's `after` elapses (the wait loop was blocked inside it), and the `Abort` it then
    /// answers is applied to a command that had already exited: the model gets "stopped after" for a
    /// call that in fact succeeded. With the look asked asynchronously the child is reaped on the
    /// next poll, the call returns at its own exit, and the judgement that arrived too late is not
    /// applied to it.
    #[tokio::test]
    async fn a_call_that_finishes_mid_look_does_not_wait_for_the_judge() {
        // Far longer than the command lives, so any wait for it is unmistakable.
        let judge_takes = Duration::from_secs(2);
        let observer = Slow::new(judge_takes, crate::observe::Action::Abort);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(100));
        let started = Instant::now();
        let out = bash
            .call(json!({ "command": "sleep 0.25; echo finished" }), &ctx())
            .await;
        let elapsed = started.elapsed();
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                assert!(stdout.contains("finished"), "{stdout}");
            }
            other => panic!("a late judgement ended a call that had finished: {other:?}"),
        }
        // The look really was taken (the case is not vacuous), and the call still returned without
        // waiting for it. Asserted on the observer's own counters rather than on the clock: a raw
        // `elapsed < judge_takes` compares two wall clocks, so on a loaded CI runner it reds for
        // scheduling alone even when the code is right. `completed == 0` is the causal statement —
        // the judgement had NOT returned, so nothing but asynchrony can explain the call being
        // back — and it stays true however much the runner stalls the threads.
        assert_eq!(observer.looks(), 1, "the scheduled look was never taken");
        assert_eq!(
            observer.completed(),
            0,
            "the call returned only after the judge, so the look was not asynchronous \
             (waited {elapsed:?}, judge takes {judge_takes:?})"
        );
    }

    /// #696: an `Abort` is still ACTED ON while the command is running — the asynchronous look
    /// changed when the judge is asked, not what is done with its answer.
    #[tokio::test]
    async fn an_abort_that_arrives_while_the_command_runs_is_applied() {
        let observer = Slow::new(Duration::from_millis(200), crate::observe::Action::Abort);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(50));
        let started = Instant::now();
        let out = bash
            .call(
                json!({ "command": "echo started; until false; do sleep 0.05; done" }),
                &ctx(),
            )
            .await;
        let elapsed = started.elapsed();
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("stopped after"),
                    "the failure does not say it was stopped: {message}"
                );
                assert!(
                    message.contains("started"),
                    "output produced before the abort was dropped: {message}"
                );
            }
            other => panic!("an endless loop was not aborted: {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "the abort did not fire promptly: {elapsed:?}"
        );
    }

    /// #696: a command that keeps producing output while a SLOW judge is deciding still runs to
    /// completion, and its output is still collected.
    ///
    /// This is the "does not finish mid-look" case, where the asynchronous look must behave exactly
    /// as the inline one did: the look is answered while the command is still running, the answer is
    /// `Continue`, and nothing about the call is disturbed by the judge's latency.
    #[tokio::test]
    async fn a_slow_judge_does_not_disturb_a_running_command() {
        let observer = Slow::new(Duration::from_millis(150), crate::observe::Action::Continue);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(100));
        let out = bash
            .call(
                json!({ "command": "echo one; sleep 0.2; echo two; sleep 0.2; echo three" }),
                &ctx(),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        // The command outlives its first look by enough to be sure the look was answered while it
        // was still running, so this asserts the real path rather than a race.
        assert!(
            observer.looks() >= 1,
            "no look was taken, so nothing was asserted"
        );
    }

    /// #696: a build that is quiet for a while but still progressing must never be aborted.
    ///
    /// This is the property a silence timer gets wrong and observation gets right: the compiler
    /// between two lines looks identical to a hang to a clock, and the observer is asked with the
    /// tail in hand. Here the observer says `Continue` and the build runs to completion.
    #[tokio::test]
    async fn a_quiet_but_progressing_build_is_not_aborted() {
        let observer = Scripted::new(vec![crate::observe::Action::Continue]);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(100));
        let out = bash
            .call(
                json!({
                    "command": "i=0; while [ $i -lt 20 ]; do echo compiling-$i.o; \
                                i=$((i+1)); sleep 0.05; done"
                }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                assert!(
                    stdout.contains("compiling-19.o"),
                    "a progressing build was cut off: {stdout}"
                );
            }
            other => panic!("a progressing build was aborted: {other:?}"),
        }
    }

    /// #696: the shape that burned 1,237.1s across two control trials — a command that prints once
    /// and then spins forever (`until …`, `while true`). The observer sees the repeating tail with
    /// nothing new arriving and says `Abort`; code does the killing, promptly, and the model is
    /// told it was stopped rather than left to the 600s wall clock.
    #[tokio::test]
    async fn the_endless_until_loop_is_aborted() {
        let observer = Scripted::new(vec![crate::observe::Action::Abort]);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(150));
        let started = Instant::now();
        let out = bash
            .call(
                json!({ "command": "echo started; until false; do sleep 0.05; done" }),
                &ctx(),
            )
            .await;
        let elapsed = started.elapsed();
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("stopped after"),
                    "the failure does not say it was stopped: {message}"
                );
                assert!(
                    message.contains("started"),
                    "the output produced before the abort was dropped: {message}"
                );
            }
            other => panic!("an endless loop was not aborted: {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "the abort did not fire promptly: {elapsed:?}"
        );
        // The observer was shown the repeating signal it needs to reach that verdict, rather than
        // being asked to guess from a byte count.
        let seen = observer.seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "expected exactly one look, got {}",
            seen.len()
        );
        assert!(
            seen[0].observation.since_new_line >= Duration::from_millis(100),
            "the silence signal was not carried: {:?}",
            seen[0].observation
        );
    }

    /// #696: the third action. Output shows the thing being waited for has already happened — a
    /// server printed its ready line — so waiting longer is the mistake. The model gets the
    /// observer's note plus the evidence line, which it can act on; a bare "timed out" teaches it
    /// nothing.
    #[tokio::test]
    async fn a_server_ready_line_gives_a_steer() {
        let observer = Scripted::new(vec![crate::observe::Action::Steer(
            "the server is already listening".into(),
        )]);
        let bash = Bash::new()
            .with_observe(true)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(150));
        let out = bash
            .call(
                json!({ "command": "echo 'listening on :8081'; sleep 30" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("the server is already listening"),
                    "the observer's note was dropped: {message}"
                );
                assert!(
                    message.contains("listening on :8081"),
                    "the evidence line was dropped: {message}"
                );
            }
            other => panic!("a ready server did not produce a steer: {other:?}"),
        }
    }

    /// #696: Hunch down, slow, or never wired must mean `Continue` — NEVER an abort. A judge
    /// outage may not kill the operator's build, so the wall-clock timeout stays the only ceiling
    /// an absent observer can reach.
    ///
    /// Here the switch is armed and NO observer is wired, which is exactly the shape of a judge
    /// that cannot be reached: the looks happen, every one answers `Continue`, and the command
    /// finishes normally.
    #[tokio::test]
    async fn with_no_observer_wired_a_call_continues() {
        let bash = Bash::new()
            .with_observe(true)
            .with_look_interval(Duration::from_millis(100));
        let out = bash
            .call(json!({ "command": "sleep 0.4; echo finished" }), &ctx())
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let stdout = data.unwrap()["stdout"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                assert!(stdout.contains("finished"), "{stdout}");
            }
            other => panic!("an unreachable observer aborted the call: {other:?}"),
        }
    }

    /// #696: with the switch OFF (the default) nothing is observed at all — no tail is kept, no
    /// look is scheduled, and an observer that WOULD abort is never asked. This is the
    /// byte-identical pre-#696 path, and the default the A/B has to beat.
    #[tokio::test]
    async fn with_observation_off_no_observer_is_ever_asked() {
        let observer = Scripted::new(vec![crate::observe::Action::Abort]);
        let bash = Bash::new()
            .with_observe(false)
            .with_observer(observer.clone())
            .with_look_interval(Duration::from_millis(50));
        let out = bash
            .call(json!({ "command": "sleep 0.4; echo done" }), &ctx())
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the switch must default to off: {out:?}"
        );
        assert_eq!(
            observer.looks(),
            0,
            "an unarmed tool asked the observer anyway"
        );
    }

    /// #775: a signal is named, both ways it is rendered — the number is never lost and an unknown
    /// number still reads as a signal.
    #[cfg(unix)]
    #[test]
    fn a_signal_is_named_and_unknown_numbers_still_read() {
        assert_eq!(signal_name(libc::SIGKILL), Some("SIGKILL"));
        assert_eq!(signal_label(libc::SIGKILL), "SIGKILL (signal 9)");
        assert_eq!(signal_label(libc::SIGHUP), "SIGHUP (signal 1)");
        assert_eq!(signal_label(libc::SIGPIPE), "SIGPIPE (signal 13)");
        // #775: SIGPWR is a Linux-only constant, so the arm is gated and so is its proof — without
        // this the gate could quietly become a deletion and nothing would notice on Linux.
        #[cfg(target_os = "linux")]
        assert_eq!(signal_label(libc::SIGPWR), "SIGPWR (signal 30)");
        assert_eq!(signal_name(12345), None);
        assert_eq!(signal_label(12345), "signal 12345");
    }

    /// #775: the elapsed time is one decimal and coarse — it separates "at once" from "after a
    /// while" and claims nothing finer.
    #[cfg(unix)]
    #[test]
    fn the_elapsed_time_is_coarse() {
        assert_eq!(elapsed_label(Duration::from_millis(800)), "0.8s");
        assert_eq!(elapsed_label(Duration::from_millis(50)), "0.1s");
        assert_eq!(elapsed_label(Duration::from_secs(12)), "12.0s");
    }

    /// #775: the cheap causes are named where they are known and nowhere else — a wrong hint is
    /// worse than none.
    #[cfg(unix)]
    #[test]
    fn a_likely_cause_is_named_only_where_one_is_cheap() {
        let k = death_hint(libc::SIGKILL, "true").expect("SIGKILL always has a line");
        assert!(k.contains("SIGKILL"), "{k}");
        assert!(death_hint(libc::SIGPIPE, "true")
            .unwrap()
            .contains("pipe reader"));
        assert!(death_hint(libc::SIGHUP, "true")
            .unwrap()
            .contains("controlling terminal"));
        assert_eq!(
            death_hint(libc::SIGTERM, "true"),
            None,
            "nothing cheap to say"
        );
        // #680: a self-kill sweep in the command's own text is called out on ANY death.
        let sweep = death_hint(libc::SIGTERM, "killall zsh").expect("a sweep is named");
        assert!(sweep.contains("pkill`/`killall"), "{sweep}");
        assert!(death_hint(libc::SIGINT, "pkill -f xargs").is_some());
    }

    /// #775: the death sentence carries the label, the time and, only when there is one, the hint.
    #[cfg(unix)]
    #[test]
    fn the_death_sentence_names_the_signal_and_the_time() {
        let line = killed_sentence(
            "SIGKILL (signal 9)",
            Duration::from_millis(800),
            libc::SIGKILL,
            "true",
        );
        assert!(
            line.starts_with("Bash: command killed by SIGKILL (signal 9) after 0.8s"),
            "{line}"
        );
        assert!(line.contains("Hint: "), "{line}");
        let bare = killed_sentence(
            "SIGTERM (signal 15)",
            Duration::from_millis(300),
            libc::SIGTERM,
            "true",
        );
        assert_eq!(
            bare,
            "Bash: command killed by SIGTERM (signal 15) after 0.3s"
        );
        assert!(!bare.contains("Hint"), "an unhelpful hint was emitted");
    }

    /// #1042: the kernel's kill evidence across a NEW `oom_kill` — as a signal, or as a shell's
    /// exit 137 — and nothing else.
    #[cfg(unix)]
    #[test]
    fn only_a_kernel_kill_across_a_new_oom_kill_is_the_memory_limit() {
        assert!(taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            Some(3),
            Some(4)
        ));
        // The case that started the issue: the shell LIVES through a killed pipeline member and
        // exits 137. No signal is there, and it still must be named.
        assert!(taken_by_memory_limit(None, Some(137), Some(3), Some(4)));
        // A `SIGKILL` or an exit 137 with the counter standing still was somebody's `kill`.
        assert!(!taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            Some(3),
            Some(3)
        ));
        assert!(!taken_by_memory_limit(None, Some(137), Some(3), Some(3)));
        // A count that went DOWN (a fresh cgroup) is not evidence of a new kill.
        assert!(!taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            Some(4),
            Some(1)
        ));
        assert!(!taken_by_memory_limit(None, Some(137), Some(4), Some(1)));
        // Every other signal and every other code is never an OOM kill, however the counter moved.
        assert!(!taken_by_memory_limit(
            Some(libc::SIGTERM),
            None,
            Some(3),
            Some(9)
        ));
        assert!(!taken_by_memory_limit(None, Some(139), Some(3), Some(9)));
        // 137 is a shell's report of the signal, not the signal itself: the pair must not be
        // satisfied by a plain code 9, which is a process's own `exit 9`.
        assert!(!taken_by_memory_limit(None, Some(9), Some(3), Some(9)));
        // No cgroup: it must answer, not fail, and say no.
        assert!(!taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            None,
            None
        ));
        assert!(!taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            Some(3),
            None
        ));
        assert!(!taken_by_memory_limit(
            Some(libc::SIGKILL),
            None,
            None,
            Some(4)
        ));
        assert!(!taken_by_memory_limit(None, Some(137), Some(3), None));
    }

    /// #775: the nudge is owed on the SECOND identical opaque death — once, not on every one after.
    #[cfg(unix)]
    #[test]
    fn the_diagnosis_nudge_is_owed_once_on_the_second_identical_death() {
        let recent = RecentDeaths::default();
        assert!(
            !recent.record_death("cmd", true),
            "the first death must not nudge"
        );
        assert!(
            recent.record_death("cmd", true),
            "the second identical death owes the nudge"
        );
        assert!(!recent.record_death("cmd", true), "and not the third");
        // A different command starts its own run.
        assert!(!recent.record_death("other", true));
        assert!(recent.record_death("other", true));
    }

    /// #775: a death that DID capture output is not opaque, so it breaks the run.
    #[cfg(unix)]
    #[test]
    fn a_death_with_output_breaks_the_opaque_run() {
        let recent = RecentDeaths::default();
        assert!(!recent.record_death("cmd", true));
        assert!(
            !recent.record_death("cmd", false),
            "output in hand: no nudge"
        );
        assert!(
            !recent.record_death("cmd", true),
            "the run restarted, so this is the first again"
        );
        assert!(recent.record_death("cmd", true));
    }

    /// #816: the comparison key collapses whitespace, so reflowing the same command is still the
    /// same poll — the fleet examples differ only in spacing.
    #[test]
    fn poll_shape_collapses_whitespace_but_not_words() {
        assert_eq!(
            poll_shape("glab  api  projects/13/pipelines/13019"),
            poll_shape("glab api projects/13/pipelines/13019")
        );
        assert_ne!(
            poll_shape("ssh host uptime"),
            poll_shape("ssh host df -h"),
            "a different command is a different poll"
        );
    }

    /// #816 with the switch OFF: two identical polls both return at once and nothing is remembered.
    /// This is the pre-#816 path, so an off build must not spend a single extra run.
    #[tokio::test]
    async fn with_the_switch_off_a_repeat_does_not_hold() {
        let bash = Bash::new().with_poll_backoff(false);
        let mut ctx = ctx();
        ctx.cwd = std::env::temp_dir();
        // #971: a live head, so the command WOULD be held with the switch on — otherwise the row
        // would pass because the command is unholdable rather than because the switch is off.
        let input = serde_json::json!({ "command": "ps -o comm= -p 1" });
        for _ in 0..2 {
            let started = Instant::now();
            let outcome = bash.call(input.clone(), &ctx).await;
            // Off means the second call returns without the first wait (5 s by default).
            assert!(
                started.elapsed() < POLL_FIRST_DELAY,
                "an off build held the poll: {:?}",
                started.elapsed()
            );
            // `ps` names PID 1, so the text is the image name and not the old `echo same`: assert
            // the call really ran rather than pinning the machine's init name.
            assert!(
                matches!(outcome, Outcome::Ok { .. }),
                "the poll must run: {outcome:?}"
            );
        }
    }

    /// #816: three identical polls collapse to ONE model call. The first seeds, the second and
    /// third are repeats held inside it; the transcript sees one result, not three.
    ///
    /// #971: the command carries a `ps` probe. A bare `cat` of a file is no longer holdable by
    /// itself, and this row is about the hold still working on a LIVE read — the guarantee #971
    /// must preserve while it removes the dead ones.
    #[tokio::test]
    async fn three_identical_polls_collapse_to_one_call() {
        let dir = temp_dir();
        // A file the command cats: it never changes, so every poll is byte-identical.
        let target = dir.join("stable.txt");
        std::fs::write(&target, "unchanged\n").unwrap();
        let bash = Bash::new()
            // #76 promoted `JACK_REPEAT_SHRINK` too, and `Bash::new()` seeds it from env: a
            // second identical `cat` would be served from memory and never reach the #816 path
            // this row is about. Declined so the poll runs twice.
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            .with_poll_schedule(Duration::from_millis(10), Duration::from_millis(120));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        let command = format!("ps -p $$ -o comm= ; cat {}", target.display());

        // The seed run: the first poll establishes what a comparison is made against.
        let first = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        assert!(!outcome_text(&first).contains("poll:"), "{first:?}");

        // The repeat: identical output, so this call holds until its cap and says so.
        let second = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        let text = outcome_text(&second);
        assert!(text.contains("unchanged"), "the output is kept: {text}");
        assert!(
            text.contains("poll:") && text.contains("cap"),
            "the hold must report the cap it hit, not pretend to be a plain result: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #816: a changed output returns IMMEDIATELY — the hold must not sit out its cap when the
    /// thing being polled has already moved.
    #[tokio::test]
    async fn a_changing_output_returns_immediately() {
        let dir = temp_dir();
        let target = dir.join("moving.txt");
        std::fs::write(&target, "one\n").unwrap();
        let bash = Bash::new()
            // #76 promoted `JACK_REPEAT_SHRINK` too, and `Bash::new()` seeds it from env: a
            // second identical `cat` would be served from memory and never reach the #816 path
            // this row is about. Declined so the poll runs twice.
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            // A first wait long enough that "immediate" is impossible to confuse with "held": the
            // change has to be found by a re-run, so the wait must complete first.
            .with_poll_schedule(Duration::from_millis(30), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        let command = format!("ps -p $$ -o comm= ; cat {}", target.display());

        let first = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        assert!(outcome_text(&first).contains("one"), "{first:?}");
        // Move it before the repeat, so the hold's first re-run already differs.
        std::fs::write(&target, "two\n").unwrap();

        let started = Instant::now();
        let second = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        let held = started.elapsed();
        let text = outcome_text(&second);
        assert!(text.contains("two"), "the NEW output is returned: {text}");
        assert!(
            text.contains("already changed"),
            "a repeat that already moved says so instead of holding: {text}"
        );
        assert!(
            held < Duration::from_secs(30),
            "a changed output must not wait out the cap: {held:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #971: a repeated WRITE is not run again by the hold. `echo x >> f` prints nothing, so two of
    /// them in a row are byte-identical and the pre-#971 hold took the identical-output arm and
    /// re-ran the command until its cap — appending the line once per re-run, invisibly, under one
    /// model call. The file is the evidence: two calls, ONE line.
    ///
    /// `JACK_REPEAT_SHRINK` is declined so the second call really spawns; left on, #817's cache
    /// would answer it from memory and the hold would never be reached.
    #[tokio::test]
    async fn a_repeated_write_runs_once_and_appends_one_line() {
        let dir = temp_dir();
        let target = dir.join("appended.txt");
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            .with_poll_schedule(Duration::from_millis(10), Duration::from_millis(150));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        let input = serde_json::json!({ "command": "echo x >> appended.txt" });

        let first = bash.call(input.clone(), &ctx).await;
        assert!(matches!(first, Outcome::Ok { .. }), "{first:?}");
        let second = bash.call(input.clone(), &ctx).await;
        assert!(matches!(second, Outcome::Ok { .. }), "{second:?}");

        let written = std::fs::read_to_string(&target).unwrap_or_default();
        let lines = written.lines().count();
        assert_eq!(
            lines,
            2,
            "two calls of an appending command must leave two lines, not one per re-run; got \
             {lines}: {written:?}. The hold re-ran a write {} extra time(s) under one call.",
            lines.saturating_sub(2)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #971 point 3: a repeat whose earlier run FAILED is a RETRY, never a hold. A failing command
    /// prints its error unchanged, so before this it took the identical-output arm and sat out the
    /// whole cap — while the stop gate (#600) had just told the model to run it once more, and the
    /// answer it wanted was "did it work this time?", not the old error five times over.
    #[tokio::test]
    async fn a_repeat_after_a_failed_run_is_a_retry_and_is_not_held() {
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            // The cap far beyond either run: only the retry arm can bring this back in time.
            .with_poll_schedule(Duration::from_millis(20), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = std::env::temp_dir();
        // A live read (`ps`) of a PID that is not there, so every run fails the same way.
        let input = serde_json::json!({ "command": "ps -p 999999 -o comm=" });

        let first = bash.call(input.clone(), &ctx).await;
        assert!(matches!(first, Outcome::Error { .. }), "{first:?}");
        assert!(
            holdable("ps -p 999999 -o comm="),
            "the row needs a holdable command"
        );

        let started = Instant::now();
        let second = bash.call(input.clone(), &ctx).await;
        let waited = started.elapsed();
        assert!(
            matches!(second, Outcome::Error { .. }),
            "a repeat of a failing command still fails, and still reaches the shell: {second:?}"
        );
        let text = outcome_text(&second);
        assert!(
            text.contains("this is a retry"),
            "the retry must be named, not absorbed into a hold: {text}"
        );
        assert!(
            waited < Duration::from_secs(30),
            "a retry must return at once rather than wait out the cap: {waited:?}"
        );
    }

    /// #971: a COMPUTATION is not a query of anything, so it is run once per call and returned at
    /// once. A constant print is byte-identical every time, which is exactly what the pre-#971
    /// hold keyed on, so it sat out its whole cap to learn nothing.
    #[tokio::test]
    async fn a_repeated_computation_returns_at_once() {
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            // A cap far longer than either run, so "did it hold" is decided by the clock and not
            // by how fast python happens to start.
            .with_poll_schedule(Duration::from_millis(20), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = std::env::temp_dir();
        let input = serde_json::json!({ "command": "python3 -c 'print(1)'" });

        let first = bash.call(input.clone(), &ctx).await;
        assert!(outcome_text(&first).contains('1'), "{first:?}");

        let started = Instant::now();
        let second = bash.call(input.clone(), &ctx).await;
        let waited = started.elapsed();
        assert!(outcome_text(&second).contains('1'), "{second:?}");
        assert!(
            !outcome_text(&second).contains("poll:"),
            "a computation repeat must not be held: {}",
            outcome_text(&second)
        );
        assert!(
            waited < Duration::from_secs(30),
            "a computation repeat must return at once, not wait out the cap: {waited:?}"
        );
    }

    /// #971: `cat` alone is not a query of anything that moves — the file only changes if something
    /// else changes it — so a repeat returns at once instead of sitting out the cap.
    #[tokio::test]
    async fn a_repeated_cat_of_a_file_is_not_held() {
        let dir = temp_dir();
        let target = dir.join("plain.txt");
        std::fs::write(&target, "stable\n").unwrap();
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            .with_poll_schedule(Duration::from_millis(10), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        let input = serde_json::json!({ "command": format!("cat {}", target.display()) });

        let _ = bash.call(input.clone(), &ctx).await;
        let started = Instant::now();
        let second = bash.call(input, &ctx).await;
        let waited = started.elapsed();
        assert!(outcome_text(&second).contains("stable"), "{second:?}");
        assert!(
            !outcome_text(&second).contains("poll:"),
            "a `cat` of a file is not a live query, so it must not be held: {}",
            outcome_text(&second)
        );
        assert!(waited < Duration::from_secs(30), "held: {waited:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #971 RED row 3 (the control): a LIVE read whose output CHANGES is still held, and returns at
    /// the change. This is the guarantee #971 must not cost — the hold earning its keep.
    #[tokio::test]
    async fn a_held_poll_returns_as_soon_as_the_output_changes() {
        let dir = temp_dir();
        let file = dir.join("live.txt");
        std::fs::write(&file, "before\n").unwrap();
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(true)
            // A cap far beyond the change, so only the change can end the hold in time.
            .with_poll_schedule(Duration::from_millis(50), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        // The `ps` probe makes the command a live read; the file is what actually changes.
        let command = format!("ps -p $$ -o comm= ; cat {}", file.display());

        let _ = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;

        let target = file.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let _ = std::fs::write(&target, "after\n");
        });

        let started = Instant::now();
        let second = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        let waited = started.elapsed();
        let text = outcome_text(&second);
        assert!(
            text.contains("after"),
            "the change must be returned: {text}"
        );
        assert!(
            text.contains("until it changed"),
            "the hold must be what the change ended: {text}"
        );
        assert!(
            waited < Duration::from_secs(30),
            "the change, not the cap, must end the hold: {waited:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #971: the CLASSIFIER on its own, so a change to either half is caught where it is made. The
    /// two halves are independent: `curl` writes and `cat` reads something dead, and both must fail.
    #[test]
    fn only_a_live_read_is_holdable() {
        // A read of something that moves: held.
        assert!(holdable("ps -o comm= -p 1"));
        assert!(holdable("ssh host uptime"));
        assert!(holdable("pgrep -f sage"));
        // A read, but of something the command itself cannot see change: not held.
        assert!(!holdable("cat notes.txt"));
        assert!(!holdable("ls -l"));
        assert!(!holdable("python3 -c 'print(1)'"));
        // Live, but it writes: not held.
        assert!(!holdable("echo x >> f"));
        assert!(!holdable("git pull"));
        // Live by head and read-only by option, but the redirection writes: not held.
        assert!(!holdable("uptime > f"));
        // A wrapper's payload still counts as the command: `ssh host …` is the live half.
        assert!(holdable("ssh host 'uptime'"));
        // The liveness half is looked for AFTER a separator, not only at the start.
        assert!(holdable("cat notes.txt ; ps -p 1"));
        assert!(!holdable("cat notes.txt ; ls"));
    }

    /// #971: the fence and this list must agree. A head this list trusts while the read-only rule
    /// refuses it would hold a command it may not be safe to run again; one the fence allows but
    /// this list omits is only a missed hold. Both halves are asserted per member so a change to
    /// either on its own is caught here rather than in a session.
    ///
    /// It also pins the present gap: `gh`, `curl` and `glab` are live but NOT allowlisted, so they
    /// are not holdable. When the fence learns one, this row is what says the list may follow.
    #[test]
    fn every_live_head_is_read_only_and_the_remote_clients_are_pinned_absent() {
        for head in LIVE_HEADS {
            // `ssh` is the one head the fence cannot judge on its name: with no destination it
            // does not connect, so bare `ssh` is refused and a head-only probe would say the fence
            // and the list disagree when they do not. Probe it in the form that is a read.
            let probe = if *head == "ssh" {
                "ssh host uptime"
            } else {
                head
            };
            assert!(
                jack_perm::is_read_only_command(probe),
                "LIVE_HEADS carries `{head}`, which the read-only fence refuses"
            );
            assert!(
                holdable(probe),
                "`{head}` is on LIVE_HEADS but does not classify as a live read"
            );
        }
        for client in ["gh", "curl", "glab", "wget"] {
            assert!(
                !jack_perm::is_read_only_command(client),
                "`{client}` became read-only: add it to LIVE_HEADS and hold its polls"
            );
        }
    }

    /// #817: a private directory for one repeat-shrink test, so the two tests that both run `cat`
    /// cannot see each other's files.
    fn shrink_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-817-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the test directory is created");
        dir
    }

    /// `ctx()` in `dir`.
    fn ctx_in(dir: &Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_path_buf(),
            workspace_root: dir.to_path_buf(),
            ..ctx()
        }
    }

    /// `out` with every leading `note:` line removed. #929 layer B prepends those when a watched
    /// policy file moved during the call, and the scratch home is shared, so a sibling test can set
    /// one off underneath a row that is about the output itself.
    fn without_notes(out: &str) -> &str {
        let mut rest = out;
        while let Some(tail) = rest.strip_prefix("note: ") {
            rest = tail.split_once('\n').map_or("", |(_, after)| after);
        }
        rest
    }

    /// #817 Dan-when 1: a second identical `cat` inside the window does NOT spawn. The file is
    /// OVERWRITTEN between the two calls, so the stale bytes can only come from the memory — a real
    /// run would have shown the new ones. The marker and the round it names ride on the result.
    #[tokio::test]
    async fn a_repeated_cat_inside_the_window_is_served_from_memory() {
        let dir = shrink_dir("hit");
        let file = dir.join("f.txt");
        std::fs::write(&file, "first-contents").unwrap();
        let bash = Bash::new().with_repeat_shrink(true);

        let first = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Ok { content: first, .. } = first else {
            panic!("the first call must run: {first:?}");
        };
        assert_eq!(
            without_notes(&first),
            "first-contents",
            "the first call spawns"
        );

        std::fs::write(&file, "second-contents").unwrap();
        let second = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Ok { content, data } = second else {
            panic!("a repeat is still an Ok: {second:?}");
        };
        assert!(
            content.starts_with("first-contents"),
            "the earlier output is served verbatim: {content:?}"
        );
        assert!(
            !content.contains("second-contents"),
            "the call spawned again instead of using the memory: {content:?}"
        );
        // The structured `toolUseResult` is reused too, so the model's own `stdout` agrees.
        assert_eq!(data.unwrap()["stdout"], "first-contents");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817 Done-when 1, second half: the marker is present AND names the round it serves, so a
    /// reuse is obvious in the transcript rather than looking like a fresh run.
    #[tokio::test]
    async fn the_cache_hit_carries_a_marker_naming_the_round() {
        let dir = shrink_dir("marker");
        std::fs::write(dir.join("f.txt"), "body").unwrap();
        let bash = Bash::new().with_repeat_shrink(true);

        let _ = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let second = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Ok { content, .. } = second else {
            panic!("expected a served repeat: {second:?}");
        };
        assert!(
            content.contains("(unchanged, cached from round 1; pass force to re-run)"),
            "the marker must be visible and name the round: {content:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #816: the hold is interruptible. The owning turn's stop signal ends it inside its cap, so
    /// an Esc (or a peer/monitor wake) is never blocked behind a 60 s hold.
    ///
    /// #971: the command now WRITES nothing, because `sh -c '…; echo x >> f'` is refused by the
    /// read-only rule and would no longer hold. A live `ps` probe replaces it: its output stays
    /// byte-identical on every run, which is what the comparison needs, and the hold's own note is
    /// the signal — the run-counter file was only there to time the stop.
    #[tokio::test]
    async fn the_stop_signal_interrupts_the_hold() {
        let bash = Bash::new()
            .with_poll_backoff(true)
            // A FIRST wait far longer than the arming delay, so the stop is certain to land while
            // the hold sleeps. A cap far beyond the test's patience: only the stop can end this.
            .with_poll_schedule(Duration::from_millis(400), Duration::from_secs(30));
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = stopped.clone();
        let mut ctx = ctx();
        ctx.cwd = std::env::temp_dir();
        ctx.cancelled = Some(Arc::new(move || flag.load(Ordering::Relaxed)));
        let command = "ps -o comm= -p 1";

        // The seeding call, with the stop still clear — otherwise the held call's own run is what
        // gets cancelled and the hold is never reached.
        bash.call(serde_json::json!({ "command": command }), &ctx)
            .await;

        // Arm the stop from another thread, late enough that the held call's first run has
        // finished and early enough to be inside the 400 ms wait. Arming before the call is racy
        // the other way: the run is cancelled instead of the hold, which is a different path.
        let flag2 = stopped.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag2.store(true, Ordering::Relaxed);
        });

        let started = Instant::now();
        let second = bash
            .call(serde_json::json!({ "command": command }), &ctx)
            .await;
        let held = started.elapsed();
        let text = outcome_text(&second);
        // The HOLD's own wording. A run cancelled before the hold begins says "cancelled by the
        // user" instead, so this assertion is what tells the two paths apart.
        assert!(
            text.contains("the turn was stopped"),
            "the hold must be what the stop ended: {text}"
        );
        assert!(
            held < Duration::from_secs(30),
            "the stop must end the hold before the cap: {held:?}"
        );
    }

    /// #816: `force` opts one call out of the hold even when it is a repeat, so the model keeps
    /// the escape hatch the brief requires.
    #[tokio::test]
    async fn force_skips_the_hold() {
        let dir = temp_dir();
        let target = dir.join("forced.txt");
        std::fs::write(&target, "same\n").unwrap();
        let bash = Bash::new()
            .with_poll_backoff(true)
            .with_poll_schedule(Duration::from_millis(10), Duration::from_secs(30));
        let mut ctx = ctx();
        ctx.cwd = dir.clone();
        let command = format!("ps -p $$ -o comm= ; cat {}", target.display());
        bash.call(serde_json::json!({ "command": command }), &ctx)
            .await;

        let outcome = bash
            .call(
                serde_json::json!({ "command": command, "force": true }),
                &ctx,
            )
            .await;
        let text = outcome_text(&outcome);
        assert!(
            !text.contains("poll:"),
            "a forced poll returns bare, with no hold and no note: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817: the marker escapes the hit. `force` re-runs — proven by the overwritten file coming
    /// back — and refreshes the entry, so a plain repeat AFTER the forced run serves the fresh
    /// bytes rather than the stale ones the force just disproved.
    #[tokio::test]
    async fn force_reruns_and_refreshes_the_entry() {
        let dir = shrink_dir("force");
        let file = dir.join("f.txt");
        std::fs::write(&file, "stale").unwrap();
        let bash = Bash::new().with_repeat_shrink(true);

        let _ = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        std::fs::write(&file, "fresh").unwrap();

        let forced = bash
            .call(
                json!({ "command": "cat f.txt", "force": true }),
                &ctx_in(&dir),
            )
            .await;
        let Outcome::Ok { content, .. } = forced else {
            panic!("a forced re-run is an Ok: {forced:?}");
        };
        assert_eq!(content, "fresh", "force must spawn and show the new bytes");
        assert!(
            !content.contains("cached from round"),
            "a forced run is not marked as served: {content:?}"
        );

        // The forced run refreshed the entry: an unforced repeat now serves `fresh`, not `stale`.
        let after = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Ok { content, .. } = after else {
            panic!("expected a served repeat: {after:?}");
        };
        assert!(
            content.starts_with("fresh"),
            "the forced run must have refreshed the memory: {content:?}"
        );
        // The memory was refreshed by the FORCED call, so this plain repeat serves THAT result —
        // round 2, not the stale round 1 the force disproved.
        assert!(content.contains("cached from round 2"), "{content:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817: a mutating command is never served from memory. `mkdir` is not on the allowlist, so
    /// both calls run and the second is unmarked. The second would also FAIL if it had been
    /// skipped — but here it must genuinely succeed twice by running twice into distinct dirs.
    #[tokio::test]
    async fn a_mutating_command_is_never_cached() {
        let dir = shrink_dir("mutate");
        let bash = Bash::new().with_repeat_shrink(true);

        for name in ["a", "b"] {
            let out = bash
                .call(json!({ "command": format!("mkdir {name}") }), &ctx_in(&dir))
                .await;
            let Outcome::Ok { content, .. } = out else {
                panic!("mkdir {name} must run: {out:?}");
            };
            assert!(
                !content.contains("cached from round"),
                "a write must not be served from memory: {content:?}"
            );
        }
        assert!(dir.join("a").is_dir(), "the first mkdir really ran");
        assert!(dir.join("b").is_dir(), "the second mkdir really ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817: an errored first call is retried, not served — the retry after a failure is the whole
    /// point of the retry. Both calls fail, and neither carries the marker.
    #[tokio::test]
    async fn an_errored_first_call_is_retried_rather_than_served() {
        let dir = shrink_dir("error");
        let bash = Bash::new().with_repeat_shrink(true);

        let first = bash
            .call(json!({ "command": "cat absent.txt" }), &ctx_in(&dir))
            .await;
        assert!(matches!(first, Outcome::Error { .. }), "{first:?}");

        let second = bash
            .call(json!({ "command": "cat absent.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Error { message, .. } = second else {
            panic!("an error is never remembered, so the retry runs and fails too: {second:?}");
        };
        assert!(
            !message.contains("cached from round"),
            "an error must not be served as a hit: {message:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817: with the switch OFF (the default) nothing is remembered: both calls spawn, so the
    /// overwritten file shows its NEW bytes and no marker appears. This is the byte-identical
    /// pre-#817 path the opt-in rule requires.
    #[tokio::test]
    async fn with_the_switch_off_every_call_still_spawns() {
        let dir = shrink_dir("off");
        let file = dir.join("f.txt");
        std::fs::write(&file, "one").unwrap();
        // The row pins the exact body, so every promoted annotator is declined: the shrink it
        // names, and `JACK_POLL_BACKOFF` (#76), whose note rides the second call's result.
        let bash = Bash::new()
            .with_repeat_shrink(false)
            .with_poll_backoff(false);

        let _ = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        std::fs::write(&file, "two").unwrap();
        let second = bash
            .call(json!({ "command": "cat f.txt" }), &ctx_in(&dir))
            .await;
        let Outcome::Ok { content, .. } = second else {
            panic!("expected an Ok: {second:?}");
        };
        assert_eq!(content, "two", "the default must re-run, with no marker");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #817: the key is the NORMALISED command plus the directory — an incidental `cd` and
    /// whitespace must not defeat the match, but a `cd` into another directory must not collide
    /// with the same command at the session root.
    #[test]
    fn the_key_normalises_a_leading_cd_and_whitespace_but_keeps_the_directory() {
        let (key, cd) = repeat_key("cd sub &&   cat   f.txt");
        assert_eq!(
            key, "cat f.txt",
            "the cd and the spacing are normalised away"
        );
        assert_eq!(cd.as_deref(), Some("sub"), "the directory is carried apart");

        let (bare, cd) = repeat_key("cat f.txt");
        assert_eq!(bare, "cat f.txt");
        assert_eq!(cd, None, "no cd means the session directory");

        // A quoted target survives its spaces.
        let (quoted, cd) = repeat_key("cd 'a dir' && cat f");
        assert_eq!(quoted, "cat f");
        assert_eq!(cd.as_deref(), Some("a dir"));
        // A `cd` with no `&&` is not stripped: the rest of the line is a different command line.
        assert_eq!(repeat_key("cd sub").0, "cd sub");
    }

    /// #817: the read-only test is the safety property, so it is graded directly on both sides —
    /// every allowance must pass and every mutation shape must be refused.
    #[test]
    fn only_read_only_shapes_are_cacheable() {
        for ok in [
            "cat f",
            "ls -la",
            "grep -rn foo src",
            "pwd",
            "git status",
            "git log --oneline -3",
            "git diff",
            "date -u +%H:%M:%S",
            "hostname; uptime",
            "cat a | head -5",
            "cd sub && cat f",
            "sed -n '1,5p' f",
            // The two shapes #817 names by example: a remote read triple and a glab API read.
            "ssh -o BatchMode=yes -o ServerAliveInterval=15 u@host 'hostname; uptime; df -h /'",
            "glab api \"/projects/13/pipelines/12907\" 2>/dev/null | python3 -c 'print(1)'",
            "date -u +%H:%M:%S; glab api \"/projects/13/pipelines/12907\"",
            "glab mr view 12",
            "curl https://example.com/x",
            // A discard redirect names no file, so it cannot be what a re-run changed. `2>&1` is
            // stripped like `2>/dev/null` before the segments are judged; #817's own example
            // carries `2>/dev/null`.
            "cat a 2>&1",
        ] {
            assert!(repeat_read_only(ok), "{ok:?} must be cacheable");
        }
        for no in [
            "mkdir x",
            "rm f",
            "mv a b",
            "touch f",
            "make",
            "cargo test",
            "git add -A",
            "git commit -m x",
            "git checkout main",
            "git stash push",
            "git branch -d x",
            "git remote add o url",
            "cat a > out.txt",
            "sed -i 's/a/b/' f",
            "git log --output=log.txt",
            "cd sub",
            "curl -X POST example.com",
            "ls; rm f",
            "something-unknown",
            "",
            // The same two shapes, made to write: an ssh whose REMOTE command writes, a bare ssh
            // (an interactive session that never finishes), a tty-allocating ssh, a glab that
            // issues a method or a field, a POSTing curl, and a curl whose body is in a config.
            "ssh u@host 'rm -rf build'",
            "ssh u@host",
            "ssh -t u@host 'uptime'",
            "glab api -X POST \"/projects/13/pipelines\"",
            "glab api --field ref=main \"/projects/13/pipelines\"",
            "glab mr create -t x",
            "glab issue close 4",
            "curl -d 'a=1' example.com",
            "curl -K cfg example.com",
        ] {
            assert!(!repeat_read_only(no), "{no:?} must NOT be cacheable");
        }
    }

    /// #817: `force` is advertised to the model, and the schema still refuses extra properties.
    #[tokio::test]
    async fn the_schema_advertises_force() {
        let schema = Bash::new().schema();
        assert!(schema["properties"]["force"]["type"] == "boolean");
        assert_eq!(schema["additionalProperties"], false);
    }

    /// #817 measurement: the re-do share this lever removes, counted on a synthetic transcript
    /// shaped like the #661 finding — a read-only status probe re-issued between other work.
    ///
    /// The figures here are the SHAPE of the #661 measurement (1,877 re-issued calls of 56,338 is
    /// 3.33%), not a replay of it: the workload is generated, so this demonstrates the mechanism
    /// and its direction, not the production number.
    #[test]
    fn the_repeat_share_of_a_status_heavy_transcript_collapses() {
        // The probe `date -u` is re-issued repeatedly; `pwd`, `ls`, `git status` and `cat` are
        // distinct reads, and the mutations between them are never cached. Two probes fall outside
        // the window on purpose (rounds 6 and 19), so the test also pins that expiry, not just the
        // hit.
        let workload = [
            "date -u",     // 1  runs
            "date -u",     // 2  hit (served)
            "date -u",     // 3  hit
            "cargo test",  // 4  mutation
            "cat a.txt",   // 5  runs
            "date -u",     // 6  EXPIRED (the probe's run was round 1) -> runs
            "mkdir x",     // 7  mutation
            "git status",  // 8  runs
            "date -u",     // 9  hit on round 6
            "git status",  // 10 hit on round 8
            "cargo build", // 11 mutation
            "ls",          // 12 runs
            "make",        // 13 mutation
            "ls",          // 14 hit on round 12
            "touch y",     // 15 mutation
            "pwd",         // 16 runs
            "pwd",         // 17 hit on round 16
            "cargo test",  // 18 mutation
            "date -u",     // 19 OUTSIDE the window (last run round 9) -> runs
            "date -u",     // 20 hit on round 19
        ];

        // Walk the same rule the call path uses, against a fresh memory.
        let memory = RepeatShrink::default();
        let cwd = Path::new("/w");
        let mut spawned = 0_usize;
        for command in workload {
            let round = memory.next_round();
            let armed = repeat_read_only(command);
            let key = repeat_key(command).0;
            if armed && memory.lookup(round, cwd, &key).is_some() {
                continue; // served: no spawn, which is the model call saved
            }
            spawned += 1;
            if armed {
                memory.record(round, cwd, &key, "out", None);
            }
        }

        let served = workload.len() - spawned;
        assert_eq!(
            served, 7,
            "7 of the 20 calls are inside the window and served"
        );
        assert_eq!(
            spawned, 13,
            "every mutation and every first/expired read still spawns"
        );
        // 7 in 20 is 35% here. #661's production figure was 3.33% because its transcripts are far
        // more heterogeneous than this deliberately probe-heavy slice; the direction is what this
        // test pins — a re-issued read stops costing a spawn.
        assert!(
            served * 100 / workload.len() >= 33,
            "the re-do share must collapse, not merely shrink"
        );
    }

    /// #986: zsh aborts the whole line on an unquoted glob that matches no file — proven on the
    /// host (`zsh:1: no matches found: --include=*.rs`), while the identical word runs once a file
    /// named like it exists. The word is quoted for the call instead, so the program sees it.
    #[test]
    fn an_unmatched_glob_flag_is_quoted_for_zsh() {
        let dir = std::env::temp_dir().join(format!("jack986a-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (line, words) =
            quote_unmatched_globs("grep --include=*.rs x .", &dir, "/bin/zsh").expect("rewrites");
        assert_eq!(line, "grep '--include=*.rs' x .");
        assert_eq!(words, vec!["--include=*.rs".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The other half of the rule: a star that DOES match is left to the shell — expanding it is
    /// why an operator writes a glob at all.
    #[test]
    fn a_glob_that_matches_keeps_the_shells_expansion() {
        let dir = std::env::temp_dir().join(format!("jack986b-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("--include=a.rs"), "").unwrap();
        assert_eq!(
            quote_unmatched_globs("grep --include=*.rs x .", &dir, "/bin/zsh"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// bash leaves an unmatched word alone already, so the line must keep its exact bytes there.
    #[test]
    fn bash_lines_are_left_exactly_as_written() {
        let dir = std::env::temp_dir().join(format!("jack986c-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(
            quote_unmatched_globs("grep --include=*.rs x .", &dir, "/bin/bash"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing to quote keeps the line untouched, and every quoted word is named in the note.
    #[test]
    fn a_line_without_glob_flags_is_returned_unchanged() {
        let dir = std::env::temp_dir().join(format!("jack986d-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert_eq!(
            quote_unmatched_globs("ls -l && cd x; pwd", &dir, "/bin/zsh"),
            None
        );
        let (_, words) = quote_unmatched_globs(
            "grep --include=*.rs --exclude=*.tmp x .",
            &dir,
            "/usr/bin/zsh",
        )
        .expect("both words");
        assert_eq!(words.len(), 2, "each refused word is named: {words:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scratch dir for one row, with no entry a glob could match.
    fn star_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jack986{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// Cases 1-5 of the review, each already correct without us: a quote would CHANGE them, and a
    /// silent change to a line that works today is worse than zsh's loud error.
    #[test]
    fn the_five_lines_that_already_work_keep_their_bytes() {
        let dir = star_dir("e");
        for line in [
            // 1. An escaped star is a literal star already; quoting makes the backslash text.
            r"grep --include=\*.rs x .",
            // 2. A variable, a substitution, a backtick and a tilde all expand inside double or no
            //    quotes, and none of them survive being single-quoted.
            "grep --include=$DIR/*.rs x .",
            "grep --include=$(b)/*.rs x .",
            "grep --include=`b`/*.rs x .",
            "grep --include=~/*.rs x .",
            // 3. A brace list is expanded by the shell; quoted, it reaches grep as written and grep
            //    finds nothing at all.
            "grep --include=*.{rs,toml} x .",
            // 4. A pattern side of a test is a literal match; quoting turns the test round.
            "[[ k=v.rs == k=*.rs ]] && echo y",
            // 5. A heredoc body is file TEXT, so a quote written there lands in the file.
            "cat > notes <<EOF\ngrep --include=*.rs x .\nEOF",
            // A comment is not shell either, and its apostrophe would derail a naive scan.
            "# don't touch this\ngrep --include=*.rs x .",
        ] {
            assert_eq!(
                quote_unmatched_globs(line, &dir, "/bin/zsh"),
                None,
                "must stay byte for byte: {line:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A quote left open at the end closes only at the end of the line, so every later word was
    /// judged on a line the scanner has not truly seen: touch nothing.
    #[test]
    fn an_open_quote_touches_nothing() {
        let dir = star_dir("f");
        let line = "echo 'open ; grep --include=*.rs x .";
        assert_eq!(quote_unmatched_globs(line, &dir, "/bin/zsh"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A backslash in SINGLE quotes is an ordinary byte, so `'a\'` ends at that `'`. Read as an
    /// escape there, the scan swallows the closing quote and takes the flag in the next word for
    /// one outside a quote. zsh prints `a\ b --x=*.rs c`: two words, the flag QUOTED, so unchanged.
    /// A `$'…'` line knows escapes and is left alone entirely.
    #[test]
    fn a_backslash_in_single_quotes_does_not_escape() {
        let dir = star_dir("h");
        // The reported line, unchanged. It passes on the OLD code too — eating the quote also
        // leaves the LAST one unterminated, so it bails there for the wrong reason — which is why
        // the row is also pinned on a form where the wrong pairing shows in the ANSWER.
        let line = r"echo 'a\' 'b --x=*.rs c'";
        assert_eq!(quote_unmatched_globs(line, &dir, "/bin/zsh"), None);
        // With no closing quote after it, that flag is genuinely OUTSIDE once `'a\'` ends at its
        // own `'`, so zsh expands it bare and aborts. The old scanner never reaches the word.
        let outside = r"echo 'a\' --x=*.rs";
        let (rewritten, words) =
            quote_unmatched_globs(outside, &dir, "/bin/zsh").expect("the flag is outside");
        assert_eq!(rewritten, r"echo 'a\' '--x=*.rs'");
        assert_eq!(words, vec!["--x=*.rs".to_string()]);
        // `$'…'` knows escapes like a double quote, so such a line is left alone outright.
        let dollar = r"echo $'a\' --x=*.rs";
        assert_eq!(quote_unmatched_globs(dollar, &dir, "/bin/zsh"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The narrow value: a form outside the plain alphabet is left alone even in an otherwise
    /// rewritable line, and a value with no glob at all is never a candidate.
    #[test]
    fn only_a_plain_flags_value_is_ever_touched() {
        let dir = star_dir("g");
        for line in [
            "grep --include=*.txt[ab] x .", // bracket class
            "grep --include=*.r?$EXT x .",  // variable in the value
            "grep --include=a/b x .",       // no glob in the value
            "grep '--include=*.rs' x .",    // already quoted
            "grep --include=\"*.rs\" x .",  // already quoted
            "grep include=*.rs x .",        // no leading dash
        ] {
            assert_eq!(
                quote_unmatched_globs(line, &dir, "/bin/zsh"),
                None,
                "{line:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
