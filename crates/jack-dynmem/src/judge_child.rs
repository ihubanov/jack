//! The warm **in-process library judge child** (#224) — the transport behind
//! [`JudgeMode::Library`](crate::judge::JudgeMode).
//!
//! One child per transport, spawned lazily on the first judgement and kept warm over stdin/stdout
//! newline-delimited JSON-RPC. There is **no daemon and no port**: the child dies with the session
//! (this transport's `Drop` kills it). Calls are serialized by a mutex, so there is one request in
//! flight and a response can never be matched to the wrong call.
//!
//! # The managed-config-file rule (the trap #224 already paid for)
//!
//! The child is spawned as `<child> --config <managed-config>`, and the model is written **into
//! that file** from [`JudgeConfig::model`], never passed through an environment variable: an
//! env-only spawn silently falls back to a low-accuracy single-token mode, and the judge then looks
//! like it works while being much worse. Env vars here carry **paths only**
//! ([`jack_config::JUDGE_CHILD_KEYS`], [`jack_config::JUDGE_MANAGED_CONFIG_KEYS`],
//! [`jack_config::JUDGE_MANIFEST_KEYS`]).
//!
//! # Release lock, with an offline fallback
//!
//! Provisioning records the child release `ref` it resolved and an offline `fallback_ref` in a
//! manifest ([`JudgeManifest`]). [`resolve_child_ref`] is the whole reader: the exact recorded ref
//! wins, and the fallback is used only when the recorded ref is the offline sentinel
//! ([`OFFLINE_REF_SENTINEL`]). Jack performs no network resolution and no provisioning side-door
//! (#202).
//!
//! # Fail-open
//!
//! Every failure — no provisioned child, an unwritable managed config, a child path no interpreter
//! can run (#681), a spawn error, a write or read error, a timeout, malformed JSON, an id mismatch,
//! or a JSON-RPC `error` — returns `None`.
//! The call sites already run the judge off the session runtime, and both the active-thread tier
//! and the report-back gate treat `None` as "don't act".
//!
//! # A timeout is not a desync (#514)
//!
//! A judgement timeout used to drop the child, so every later judge site paid a fresh cold start
//! (the zipapp's startup, measured at 3.4 s idle and longer under load) inside its own judgement
//! budget; the site that landed last lost its turn. Now a **timeout keeps the child**: replies are
//! matched by JSON-RPC id, so a late reply is discarded instead of mistaken for the next request's,
//! and only `MAX_CONSECUTIVE_TIMEOUTS` in a row drop a wedged child. A cold child's first answer
//! gets its **own** [`DEFAULT_SPAWN_TIMEOUT_MS`], capped by the caller's judgement budget so it can
//! never consume the judgement timeout (nor overrun the caller's ceiling); exceeding it is recorded
//! and reported as a cold-start failure, distinct from a slow judgement. `transport_mode` likewise
//! names the transport actually in effect, not the default `cfg.mode`.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::judge::{check_value, parse_yes_no_results, Effort, JudgeConfig, YesNoCheck};
use crate::thread_judge::{EndpointClass, JudgeTransport};

/// The provision manifest's marker for "the release source was unreachable at provision time"; the
/// reader then uses [`JudgeManifest::fallback_ref`] instead.
pub const OFFLINE_REF_SENTINEL: &str = "offline";

/// #815: how many of the child's last stderr lines a death diagnostic carries.
///
/// Hunch's failure messages are one to three lines (`no LLM endpoint`, a Python traceback tail), so
/// five covers the cause with context while keeping the ring, and the emitted record, bounded: a
/// warm child lives for a whole session and may chatter, and the ring is per-child rather than
/// per-failure.
pub const STDERR_TAIL_LINES: usize = 5;

/// #815: the cap on ONE stderr line in the death diagnostic, in characters. A traceback line is
/// normally well under this; a pathological one (a giant URL, a dumped body) is cut at a character
/// boundary and marked with an ellipsis so the record stays one bounded line.
pub const STDERR_LINE_CAP: usize = 400;

/// How many times the death diagnostic re-reads the stderr ring waiting for it to settle, and how
/// long it waits between reads (#815).
///
/// The stderr reader is its own thread, so a child that exited microseconds ago usually has not
/// been drained yet; reading once recorded `stderr=(none)` for a child that had screamed forty
/// lines. Ten polls at a millisecond apiece stop at two consecutive equal readings — a normal child
/// settles in one or two, and even a wedged reader costs only 10 ms inside the gate.
pub const DEATH_DRAIN_POLLS: usize = 10;

/// How long each of those re-reads waits before looking again (#815).
pub const DEATH_DRAIN_POLL: std::time::Duration = std::time::Duration::from_millis(1);

/// Upper bound on waiting for the stderr reader to reach EOF before a death is recorded (#857).
///
/// [`DEATH_DRAIN_POLLS`] of [`DEATH_DRAIN_POLL`] is only 10 ms, which is generous against a reader
/// that is already running and nothing like enough on a saturated CI runner, where the reader
/// thread may not be SCHEDULED for far longer — the record then said `stderr=(none)` for a child
/// that had screamed forty lines. This is still a bound, so a reader wedged on a pipe that never
/// closes cannot hold a verdict, and it is only paid on the desync path.
pub const DEATH_DRAIN_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);

/// How many times the death diagnostic re-tries `try_wait` waiting for the child to be REAPABLE,
/// and how long it waits between tries (#857).
///
/// The stderr settle and the exit are two different races, and sharing one budget conflated them.
/// A drained tail says the child has closed its descriptor, which is ordinarily a moment before it
/// is reapable — but under load the shell can be descheduled between the two for far longer than
/// the 10 ms the ring is allowed. Sharing that window recorded `exit=still-running` beside a FULLY
/// drained tail (the CI shape, job 361305) and dropped the exit cause the diagnostic exists to
/// keep. So the status gets its own, much longer window, and the loop does not break on a settled
/// tail while the status is still unknown.
///
/// Bounded, because this runs inside the gate and a genuinely live child must not hold a verdict:
/// a child that really is still running (a desync on write mid-request, the ordinary shape) costs
/// the full window and is then correctly reported `still-running`.
pub const DEATH_REAP_POLLS: usize = 500;

/// How long each of those re-tries waits before looking again (#857).
pub const DEATH_REAP_POLL: std::time::Duration = std::time::Duration::from_millis(1);

/// The provision manifest's **release lock** (#224).
///
/// Provisioning resolves the latest child release into `ref`; when it could not reach the release
/// source it records [`OFFLINE_REF_SENTINEL`] and relies on `fallback_ref` — the last known-good
/// release installed offline. Jack reads the pair with [`resolve_child_ref`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct JudgeManifest {
    /// The exact release resolved at provision time (`ref` on the wire; `ref` is a Rust keyword, so
    /// the field is renamed).
    #[serde(default, rename = "ref")]
    pub pinned_ref: Option<String>,
    /// The last known-good release for offline provisioning, used only when `pinned_ref` is absent
    /// or is [`OFFLINE_REF_SENTINEL`].
    #[serde(default)]
    pub fallback_ref: Option<String>,
}

/// The release ref a session is locked to: the exact provisioned `ref` wins; the offline
/// `fallback_ref` is used when the recorded ref is the sentinel or is blank. `None` means the
/// manifest names nothing usable — not a spawn failure, just no ref to record in the managed config.
#[must_use]
pub fn resolve_child_ref(manifest: &JudgeManifest) -> Option<String> {
    let usable = |candidate: Option<&String>| {
        candidate
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && *value != OFFLINE_REF_SENTINEL)
            .map(str::to_string)
    };
    usable(manifest.pinned_ref.as_ref()).or_else(|| usable(manifest.fallback_ref.as_ref()))
}

/// The **paths** provisioning supplies for the library child (#224). Behaviour is never here: the
/// model and the release lock go into the managed config file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JudgeProvision {
    /// The installed child executable ([`jack_config::JUDGE_CHILD_KEYS`]).
    pub child: Option<PathBuf>,
    /// The managed JSON config the child is launched with
    /// ([`jack_config::JUDGE_MANAGED_CONFIG_KEYS`]).
    pub managed_config: Option<PathBuf>,
    /// The provision manifest carrying the release lock
    /// ([`jack_config::JUDGE_MANIFEST_KEYS`]); optional.
    pub manifest: Option<PathBuf>,
}

impl JudgeProvision {
    /// Resolve the provision paths from the process environment, then fill whatever the environment
    /// did not name from the install layout ([`Self::with_exe_defaults`]). An explicit path always
    /// wins, so an embedding host can still point jack at its own child.
    #[must_use]
    pub fn from_env() -> Self {
        let provision = Self::from_getter(jack_config::env_first_set);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        match exe_dir {
            Some(dir) => provision.with_exe_defaults(&dir),
            None => provision,
        }
    }

    /// Fill the paths the environment left unset from the layout an install puts beside the binary
    /// (#272): the child at `<exe_dir>/jack-hunch`, the managed config at
    /// `<exe_dir>/../etc/jack/judge-managed.json`. A candidate is adopted only when it **exists**,
    /// so a tree with no bundled judge keeps the HTTP default instead of naming a phantom child;
    /// and a path the environment DID name is never replaced.
    #[must_use]
    pub fn with_exe_defaults(mut self, exe_dir: &Path) -> Self {
        if self.child.is_none() {
            let candidate = exe_dir.join("jack-hunch");
            if candidate.is_file() {
                self.child = Some(candidate);
            }
        }
        if self.managed_config.is_none() {
            let candidate = exe_dir.join("../etc/jack/judge-managed.json");
            if candidate.is_file() {
                self.managed_config = Some(candidate);
            }
        }
        self
    }

    /// Resolve the provision paths through a caller-supplied key getter — the pure, testable core
    /// of [`JudgeProvision::from_env`].
    #[must_use]
    pub fn from_getter(get: impl Fn(&[&str]) -> Option<String>) -> Self {
        let path = |keys: &[&str]| {
            get(keys)
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
        };
        Self {
            child: path(jack_config::JUDGE_CHILD_KEYS),
            managed_config: path(jack_config::JUDGE_MANAGED_CONFIG_KEYS),
            manifest: path(jack_config::JUDGE_MANIFEST_KEYS),
        }
    }

    /// Whether the two paths the child needs to launch are present **on disk**. A half-provisioned
    /// or dangling pair is treated as absent, so the library transport stays fail-open instead of
    /// dying inside a spawn on a path that was named but never installed (#272: a path in the
    /// environment is not a file in the prefix).
    #[must_use]
    pub fn is_available(&self) -> bool {
        let present = |path: &Option<PathBuf>| path.as_ref().is_some_and(|path| path.is_file());
        present(&self.child) && present(&self.managed_config)
    }
}

/// The child's Hunch judging mode Jack writes when the managed config names none — or names the
/// invalid transport word `library` (#454).
///
/// **Why an explicit mode, not just a model:** Hunch consults the inherited `HUNCH_MODE` when the
/// config declares no model, and `library` is not a judging mode at all — every call errors, while
/// the child's stderr is nulled, so the judge merely looks "unavailable" and fails open. The
/// config's own `mode` is mapped onto `HUNCH_MODE` by the zipapp, so a config that names a model
/// AND a valid mode never reaches the inherited value. `one_token` is the mode the bundled-child
/// contract test and `hunch_e2e` already validate; `auto` merely resolves to it after one extra
/// unconstrained probe, so it buys nothing here.
pub const JUDGE_CHILD_MODE: &str = "one_token";

/// Ensure the managed body carries an explicit, valid judging mode (#454). An absent, empty, or
/// `library` value is replaced with [`JUDGE_CHILD_MODE`]; a valid provisioning choice
/// (`one_token`, `deliberate`, `auto`, …) is preserved, because the #224 contract keeps behaviour
/// in the file.
fn ensure_judging_mode(body: &mut Map<String, Value>, mode: Option<&str>) {
    // #562: a mode the probe measured is written first, and wins over whatever provisioning put
    // there — it is the answer to "what can this endpoint actually do", which no static default can
    // know. `library` is still refused: it is Jack's transport word, not a judging mode, and writing
    // it made the child answer nothing at all (#443).
    if let Some(mode) = mode
        .map(str::trim)
        .filter(|mode| !mode.is_empty() && !mode.eq_ignore_ascii_case("library"))
    {
        body.insert("mode".to_string(), Value::String(mode.to_string()));
        return;
    }
    let valid = body
        .get("mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| {
            let mode = mode.trim();
            !mode.is_empty() && !mode.eq_ignore_ascii_case("library")
        });
    if !valid {
        body.insert(
            "mode".to_string(),
            Value::String(JUDGE_CHILD_MODE.to_string()),
        );
    }
}

/// The managed config body: the model **only when set** (unset lets the child apply its own/session
/// default), the locked release ref when the manifest named one, and an explicit **judging mode**
/// (#454). No model name is ever invented.
///
/// **The `mode` key is the *child's* Hunch judging mode**, not Jack's transport selection
/// (`http`/`library`). The zipapp maps it straight onto `HUNCH_MODE`; writing Jack's `library` here
/// made the child answer nothing at all (#443).
#[must_use]
pub fn managed_config_value(
    model: Option<&str>,
    child_ref: Option<&str>,
    mode: Option<&str>,
) -> Value {
    let mut body = Map::new();
    if let Some(model) = model.filter(|model| !model.trim().is_empty()) {
        body.insert("model".to_string(), Value::String(model.to_string()));
    }
    if let Some(child_ref) = child_ref {
        body.insert("ref".to_string(), Value::String(child_ref.to_string()));
    }
    ensure_judging_mode(&mut body, mode);
    Value::Object(body)
}

/// Write the managed config at `path`, preserving any other fields provisioning put there.
///
/// `model` is **written or removed**: `Some` sets it, `None` removes a stale value so the child's
/// own/session default applies. `child_ref` is written when present; when absent the file's
/// existing value is left alone, so a missing manifest never erases provisioning's lock.
///
/// Every other key is left alone **except `mode`**: it must always be an explicit, valid *judging*
/// mode (see [`JUDGE_CHILD_MODE`]), because Hunch otherwise reaches an inherited `HUNCH_MODE` and
/// the invalid `library` makes every call fail silently (#454). A valid mode provisioning wrote is
/// preserved; Jack's transport mode carries the same name but a different meaning (#443).
///
/// `mode` (#562) is the mode the **probe measured**, and it outranks both provisioning's value and
/// the `one_token` default. It travels through this file rather than the child's environment because
/// the zipapp assigns `HUNCH_MODE` from the config *after* applying the environment, so an env
/// fragment would be overwritten — see [`crate::hunch_probe::ProbeResult::env`].
fn write_managed_config(
    path: &Path,
    model: Option<&str>,
    child_ref: Option<&str>,
    mode: Option<&str>,
) -> std::io::Result<()> {
    let mut body = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    match model.filter(|model| !model.trim().is_empty()) {
        Some(model) => {
            body.insert("model".to_string(), Value::String(model.to_string()));
        }
        None => {
            body.remove("model");
        }
    }
    if let Some(child_ref) = child_ref {
        body.insert("ref".to_string(), Value::String(child_ref.to_string()));
    }
    ensure_judging_mode(&mut body, mode);
    let bytes = serde_json::to_vec_pretty(&Value::Object(body)).map_err(std::io::Error::other)?;
    std::fs::write(path, bytes)
}

/// #681: probe that the managed config `path` can be **written**, without altering one byte.
///
/// Jack rewrites the managed config on every spawn ([`write_managed_config`]) with a plain
/// `std::fs::write`, so a file the agent's UID cannot write fails the spawn with `EACCES`. Because
/// the child's stderr is discarded (`Stdio::null`) and the judge is fail-open, that failure used to
/// be invisible: the session simply never got a verdict, and the only trace was a lazy
/// `config-write` line on a `--debug` sink. This opens the path for write — no truncate, nothing
/// written — so the startup diagnostic can name the file and the OS error.
///
/// The target case is a file that is readable but not writable by the agent's UID, the classic
/// root-owned file baked into a container image under the install prefix. The probe never creates
/// the file: creation is provisioning's job, and a probe that wrote would make a wrong path look
/// right. A missing file is already handled by [`JudgeProvision::is_available`].
pub fn managed_config_writable(path: &Path) -> std::io::Result<()> {
    let _probe = std::fs::OpenOptions::new().write(true).open(path)?;
    Ok(())
}

/// #681: the loud, by-name startup reason for an unwritable managed config.
///
/// One line, carried both by the `--debug` sink and by the session's startup health
/// (`JudgeHealth::Unavailable`, printed as the pre-screen `Hunch judge UNAVAILABLE` notice), so what
/// the operator reads names the file, the OS error and the fix. The field report's `EACCES` was
/// found only by reading this spawn path in the source; this diagnostic exists so it is not found
/// that way again.
///
/// The knob's name comes from [`jack_config::JUDGE_MANAGED_CONFIG_KEYS`] rather than being spelled
/// again here: one source of truth for the variable, and a literal `JACK_…` in this file would add a
/// row to the generated self-map (see `ops/self-map-regen.sh`).
#[must_use]
pub fn managed_config_write_reason(path: &Path, err: &std::io::Error) -> String {
    let knob = jack_config::JUDGE_MANAGED_CONFIG_KEYS.join(" / ");
    format!(
        "the judge managed config {} is not writable ({err}); Jack rewrites it on every spawn, so \
         the library child cannot start — point {knob} at a file the agent's UID can write (for \
         example $JACK_CONFIG_DIR/judge-managed.json)",
        path.display()
    )
}

/// Hunch's own explicit backend names (#511). The bundled `--config` child reads these when the
/// managed config names no endpoint/key — after it removes the agent's own provider-discovery
/// names (#455), so Hunch's own names are the only environment surface left.
pub(crate) const HUNCH_BACKEND_URL_ENV: &str = "HUNCH_BACKEND_URL";
const HUNCH_BACKEND_KEY_ENV: &str = "HUNCH_BACKEND_KEY";

// ---------------------------------------------------------------------------------------------
// #681: launching the child — the install shim's three-way precedence, in Rust
// ---------------------------------------------------------------------------------------------

/// The bundled interpreter's path **relative to the install's `bin` directory** — byte for byte the
/// path `install.sh`'s `jack-hunch` shim resolves as `$DIR/../lib/jack/python/bin/python3`.
const BUNDLED_INTERPRETER_RELATIVE: &str = "../lib/jack/python/bin/python3";

/// The host interpreter the shim falls back to when the bundle carries no runtime of its own.
const HOST_PYTHON: &str = "python3";

/// Whether `path` is a file this OS will `exec` — the test the install shim's `[ -x "$BUNDLED" ]`
/// makes, and the one that decides whether a child path is run **directly** (#681).
///
/// Split by platform because the exec bit is a Unix notion. Windows has none, so any existing file
/// is "directly executable" there and the launch stays exactly what it was before this change: the
/// interpreter branch below is unreachable on that target by construction.
#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

/// Whether `path` names a **zipapp** — `hunch.pyz` and nothing else (#681).
///
/// The trade-off, stated: a `.pyz` **extension check** is cheap, needs no I/O, and is testable with
/// a zero-byte fixture, and it keys on the exact name the bundle installs. Reading the archive's
/// `PK` magic is more robust against a renamed file, but a zipapp is a zip *with a `__main__.py`*,
/// so the magic alone would accept plain archives that cannot run — the stronger test is a read of
/// the central directory, which is real work on every spawn for a case the bundle never produces.
/// "Not executable" is never used on its own: it is also what a `chmod` mistake looks like, and
/// guessing wrong there would turn a loud `EACCES` into a silent interpreter hunt. So a zipapp is
/// **recognized by name**, and the extension is only consulted after
/// [`is_executable_file`] has already declined to run the path directly.
fn is_zipapp(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pyz"))
}

/// The bundled interpreter beside `exe_dir`, or `None` when the bundle carries no runtime (#516).
///
/// This is why the interpreter is derived from the **running binary's** directory rather than from
/// the child path: the install puts `jack` and `jack-hunch` in `<prefix>/bin`, and the runtime in
/// `<prefix>/lib/jack/python`. A prefix-relative rule anchored on `exe_dir` is the one
/// [`JudgeProvision::with_exe_defaults`] already uses to find the child at all, so there is one
/// notion of "where the install is" and not two. Anchoring on the child path instead would break
/// exactly the case this change exists for: when the child **is** `<prefix>/lib/jack/hunch.pyz`,
/// its own parent is `<prefix>/lib/jack`, and `../lib/jack/...` from there names a directory that
/// does not exist — the "hunch.pyz does not work" failure, reintroduced one layer down.
fn bundled_interpreter(exe_dir: &Path) -> Option<PathBuf> {
    let candidate = exe_dir.join(BUNDLED_INTERPRETER_RELATIVE);
    is_executable_file(&candidate).then_some(candidate)
}

/// The first `python3` in `path_var`, or `None` — the shim's `command -v python3` (#681).
///
/// `which(1)` would be one more external command on the spawn path and one more thing that can be
/// missing; the standard library has no `PATH` lookup, so this walks it. An empty `PATH` entry
/// means the current directory, as it does to the shell the shim runs in.
///
/// The value is a **parameter** rather than a read of `std::env` so a test can describe a `PATH`
/// without mutating the process environment: the spawn tests run concurrently with children that
/// resolve `sed`/`sh` through `PATH`, so a global edit would be their flake, not this test's.
fn interpreter_in_paths(path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = path_var?;
    std::env::split_paths(path)
        .map(|dir| {
            if dir.as_os_str().is_empty() {
                PathBuf::from(HOST_PYTHON)
            } else {
                dir.join(HOST_PYTHON)
            }
        })
        .find(|candidate| is_executable_file(candidate))
}

/// Why a zipapp child could not be started — loud, by name, and with the fix (#681).
///
/// The shim's own last words are `no interpreter: the bundled Python runtime is missing and no
/// python3 is on PATH`; this is the same failure reported into the `--debug` sink and into
/// [`LibraryTransport::spawn_failure`], so an operator who pointed `JACK_JUDGE_CHILD` at the
/// archive learns why it did not run instead of watching a fail-open judge stay silent.
///
/// The knob's name comes from [`jack_config::JUDGE_CHILD_KEYS`] rather than being spelled again
/// here — one source of truth, and no new row in the generated self-map.
#[must_use]
fn no_interpreter_reason(child_path: &Path, exe_dir: Option<&Path>) -> String {
    let bundled = match exe_dir {
        Some(dir) => dir.join(BUNDLED_INTERPRETER_RELATIVE).display().to_string(),
        None => BUNDLED_INTERPRETER_RELATIVE.to_string(),
    };
    format!(
        "no-interpreter: the judge child {} is a zipapp, but nothing can run it — the bundled \
         interpreter {bundled} is missing and no {HOST_PYTHON} is on PATH (Hunch needs \
         {HOST_PYTHON} >= 3.10); install the bundle's Python runtime, or point {} at the \
         jack-hunch shim, which resolves both itself",
        child_path.display(),
        jack_config::JUDGE_CHILD_KEYS.join(" / ")
    )
}

/// The `Command` that starts the child, mirroring `install.sh`'s `jack-hunch` shim (#681).
///
/// Precedence, highest first — the shim's own three arms:
/// 1. **the child path is directly executable** → `Command::new(child_path)`, exactly as before
///    this change. This is the arm that must stay byte-identical: `jack-hunch` and every other
///    executable child produce the same program, the same argv, and the same stdio wiring the
///    caller adds;
/// 2. **the child path is a zipapp** → `<bundled interpreter> <zipapp>`, the shim's
///    `exec "$BUNDLED" "$ZIP" "$@"`;
/// 3. **a host `python3` on `PATH`** → the shim's fallback arm.
///
/// With neither interpreter, the spawn is refused with a cause naming the problem rather than
/// handed to `execve` to fail with an `EACCES` that describes a permission bit and not the actual
/// mistake. A path that is neither executable nor a zipapp is left to `Command::new` untouched, so
/// its failure is still the OS's own.
///
/// `exe_dir` is the running binary's directory and `path_var` its `PATH`, both passed in rather
/// than read here so the discovery rule is testable without planting files beside a test binary or
/// editing a process-global the concurrent spawn tests depend on.
fn child_command(
    exe_dir: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
    child_path: &Path,
) -> Result<Command, String> {
    if is_executable_file(child_path) || !is_zipapp(child_path) {
        return Ok(Command::new(child_path));
    }
    let interpreter = exe_dir
        .and_then(bundled_interpreter)
        .or_else(|| interpreter_in_paths(path_var))
        .ok_or_else(|| no_interpreter_reason(child_path, exe_dir))?;
    let mut command = Command::new(interpreter);
    command.arg(child_path);
    Ok(command)
}

/// Hunch's own model name (#562 point 6). Read by the bundled `qualify` subcommand's ordinary
/// settings loader, which is why [`crate::judge_qualify::qualify_env`] fills it rather than passing
/// `--config` — that flag is the judge-child protocol on this zipapp, not a settings path for
/// subcommands.
pub(crate) const HUNCH_BACKEND_MODEL_ENV: &str = "HUNCH_BACKEND_MODEL";

/// #562 piece B: the environment vector the spawn applies to the child, in the exact order it
/// applies it.
///
/// Pure and returned whole (rather than handed to a `Command` directly) so the **flag-off ⇒
/// byte-identical** property is a testable comparison and not an inference: unless the backend is
/// known to reason, a flag-off session's vector is exactly [`inherited_backend_env`] and nothing
/// else.
///
/// #802 narrows that property deliberately. The thinking-off fragment is no longer tied to the
/// provider-auto flag: on a backend known to reason, a verdict-shaped call spends its whole
/// `max_tokens` thinking and returns empty content whether or not the flag is on, so the switch has
/// to reach the child either way. The flag-off remainder is therefore "the #511 vector, plus the
/// off-switch on a reasoning backend, and nothing else".
///
/// `HUNCH_MODE` is scrubbed by the caller and is deliberately absent here: it is Hunch's own
/// judging mode, which the managed config governs (#454). The `HUNCH_*` fragments this adds are
/// Hunch's v2.3.0 provider keys, never a mode.
fn child_env(
    get: impl Fn(&str) -> Option<String>,
    choice: &crate::judge_provider::ProviderChoice,
    model: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut env = inherited_backend_env(&get);
    if let Some(plan) = choice.plan() {
        // A plan already carries its own decision's fragments, thinking-off included
        // ([`crate::judge_provider::plan_for`]), so the plan-less fallback below must not repeat it.
        env.extend(plan.env.iter().cloned());
        return env;
    }
    // No plan: the flag is off, nothing was measured, or row (e) turned Hunch off. The off-switch
    // is still owed to a reasoning backend in every one of those cases. The model is the one the
    // spawn is about to write into the managed config, so the gate reads the name the child runs.
    if let Some(fragment) = crate::judge_provider::thinking_off_fragment_from_env(&get, model) {
        // The deployment's own `HUNCH_EXTRA_BODY` is inherited, not in this vector, so ask for it
        // separately rather than shadowing a deliberate value with ours.
        if !env.iter().any(|(name, _)| *name == fragment.0) {
            env.push(fragment);
        }
    }
    env
}

/// The provider selection's one `[hunch]` line (#562 piece B), emitted where the transport has its
/// sink.
///
/// A flag-off environment emits **nothing**, so a flag-off session's debug file is byte-identical
/// too. Anything else is logged: a decision nobody can see is a decision nobody can check, and
/// row (e)'s off path must never be silent.
fn emit_provider_line(sink: Option<&Path>, choice: &crate::judge_provider::ProviderChoice) {
    match choice {
        crate::judge_provider::ProviderChoice::Disabled => {}
        crate::judge_provider::ProviderChoice::Unmeasured => crate::debug::emit(
            sink,
            "[hunch] provider-auto: on, but nothing measured for this backend/model — \
             Hunch's own default mode is left in place\n",
        ),
        crate::judge_provider::ProviderChoice::Run(plan) => {
            crate::debug::emit(sink, &format!("[hunch] {}\n", plan.debug_line()));
        }
        crate::judge_provider::ProviderChoice::Off(reason) => crate::debug::emit(
            sink,
            &format!("[hunch] provider-auto: HUNCH OFF — {}\n", reason.as_str()),
        ),
    }
}

/// Map **Jack's own** gateway onto the judge child's Hunch backend names (#511).
///
/// A fresh install writes a managed config with no `base_url` (`install.sh` writes `{}`), and the
/// bundled child does not discover the agent's provider on its own — so without this mapping a
/// fresh v0.2.0 turn's smoke answers `no LLM endpoint` and the gate blocks the turn. Hunch v2
/// *does* read its own explicit [`HUNCH_BACKEND_URL_ENV`] / [`HUNCH_BACKEND_KEY_ENV`], so the
/// spawn supplies them from the same variables Jack's own turns use.
///
/// Precedence, highest first:
/// 1. **the managed config file** — `base_url`/`url`/`api_key` (or `backend.*`). The zipapp reads
///    those and passes them into Hunch explicitly, so the file always wins over any env name;
/// 2. **an explicit `HUNCH_BACKEND_*` already in the inherited environment** — a deployment that
///    names its own Hunch backend is never overwritten; only a *missing* name is filled;
/// 3. **Jack's own `JACK_BASE_URL` / `JACK_API_KEY`** — the fallback added here, so a
///    fresh-install-shaped environment reaches the same gateway Jack's turns reach.
///
/// Only missing names are returned; the caller applies them with [`Command::env`], which leaves
/// every inherited value — including an explicit `HUNCH_BACKEND_*` — untouched.
#[must_use]
pub(crate) fn inherited_backend_env(
    get: impl Fn(&str) -> Option<String>,
) -> Vec<(&'static str, String)> {
    let named = |key: &str| get(key).filter(|value| !value.trim().is_empty());
    let mut mapped = Vec::new();
    if named(HUNCH_BACKEND_URL_ENV).is_none() {
        if let Some(url) = jack_config::first_set(&get, jack_config::BASE_URL_KEYS) {
            let url = url.trim_end_matches('/');
            if !url.is_empty() {
                mapped.push((HUNCH_BACKEND_URL_ENV, url.to_string()));
            }
        }
    }
    if named(HUNCH_BACKEND_KEY_ENV).is_none() {
        if let Some(key) = jack_config::first_set(&get, jack_config::API_KEY_KEYS) {
            mapped.push((HUNCH_BACKEND_KEY_ENV, key));
        }
    }
    mapped
}

/// The **one** cold-window constant (#735): the single source of truth both cold timers derive
/// from, so they can never drift apart again.
///
/// # Why one constant
///
/// The effective cold window is the `min(caller budget, cold budget)` that
/// [`LibraryTransport::judge`] evaluates. Before #735 the caller side was
/// [`crate::thread_judge::STARTUP_SMOKE_TIMEOUT_MS`] and the child side was
/// [`DEFAULT_SPAWN_TIMEOUT_MS`] — two **independent** 20 s literals. A cold start's real budget was
/// therefore the *smaller* of two numbers that had to be raised together, so raising one alone
/// changed nothing: `min(20_000, 20_000) == 20_000`. Both names now resolve to this constant, which
/// is what closes the defect structurally rather than by remembering to edit two places.
///
/// # Why 60 s
///
/// The in-tree measured cold tail is **18.6 s** (`COLD_TAIL_MEASURED_MS` below;
/// `docs/spec/sage/sage-memory-gate.md` §2.2, one judge call on a fresh create+load), with a
/// further **5.5-7.4 s** observed for a cold child over an unloaded model on the fleet host
/// (2026-11-14, the real `hunch.pyz`). #735 then measured cold starts of **26-118 s** on a
/// laptop-class CPU and on tonight's fleet host node — far past the 20 s the two timers used to grant.
/// A legitimate 25 s cold judge was therefore cut at 20 s and reported as `JudgeUnreachable`.
///
/// 60 s clears every measured cold number with headroom, including the upper end of the #735 range
/// for a machine that is merely slow rather than one that is 118 s cold (which the env knob,
/// [`cold_window_ms_from`], can still widen per session). It is **not** an unbounded wait: a judge
/// that never answers is still cut at this window, so the dead-judge guarantee is preserved — the
/// bound moved, it was not removed.
pub const JUDGE_COLD_WINDOW_MS: u64 = 60_000;

/// The **separate** budget for bringing a cold child to its first answer (#514).
///
/// The first exchange with a freshly spawned child includes the zipapp's own startup — measured at
/// 3.4 s idle and longer under load. That startup must not be spent out of the caller's judgement
/// budget, or one cold call loses the whole [`crate::judge::DEFAULT_JUDGE_TIMEOUT_MS`] and fails
/// open. So a **cold** child's exchange budget is this one, capped by the caller's judgement budget
/// so a call never runs past the caller's own ceiling; a warm child's is exactly the judgement
/// budget. Exceeding it is reported as a cold-start failure, not as a slow judgement (see
/// [`LibraryTransport::judge`]).
///
/// # Sized against the measured cold tail, not the idle startup (#569, #735)
///
/// This bound must cover the **whole** first answer of a cold child, not just the zipapp's own
/// startup: the child process starting *and* the model's first (possibly cold-loaded) reply. The
/// measured tail for that window is **18.6 s** — `docs/spec/sage/sage-memory-gate.md` §2.2, one
/// judge call on a fresh create+load — and it is **5.5-7.4 s** for a cold child over an unloaded
/// model on the fleet host (2026-11-14, the real `hunch.pyz`), against **1.0-1.7 s** warm.
///
/// The former 10 s was below every one of those cold numbers but the 3.4 s idle startup, so it cut
/// the first judgement of a session while the caller had already granted more: the session's first
/// judge call is the startup smoke, whose budget is
/// [`crate::thread_judge::STARTUP_SMOKE_TIMEOUT_MS`], and `min(smoke, 10 s) = 10 s` made this
/// constant — not the caller — the binding bound. It is now [`JUDGE_COLD_WINDOW_MS`], the same
/// constant the smoke raises, so the two sides can no longer disagree (#735).
///
/// It does not weaken the dead-judge case: a child that never answers is still cut at the window
/// (60 s by default, or the caller's tighter budget when it grants less).
pub const DEFAULT_SPAWN_TIMEOUT_MS: u64 = JUDGE_COLD_WINDOW_MS;

/// Read the cold window from **one** written value (#735), defaulting to [`JUDGE_COLD_WINDOW_MS`].
///
/// The truthiness rule is the one every Jack switch uses (trimmed, case-insensitive,
/// `1`/`true`/`yes`/`on`). Unlike the tightening-only `JACK_JUDGE_DEADLINE_MS` cap, this value
/// **replaces** the default in either direction: a deployment that measures a longer cold load
/// widens the window so a legitimate cold start still answers, and one that owes a shorter bound
/// narrows it. Everything that is not a positive number therefore keeps the default rather than
/// disarming the bound — a bare truthy word means "on" (not one millisecond), and every falsy
/// spelling, every malformed value, and every explicit `0` leave [`JUDGE_COLD_WINDOW_MS`] in place.
///
/// Pure, so the rule is tested without racing on process env — the shape
/// [`crate::judge_deadline::cap_ms_from`] established.
#[must_use]
pub fn cold_window_ms_from(value: Option<&str>) -> u64 {
    let Some(raw) = value else {
        return JUDGE_COLD_WINDOW_MS;
    };
    let value = raw.trim().to_ascii_lowercase();
    // Only a **positive integer** replaces the default. Everything else keeps [`JUDGE_COLD_WINDOW_MS`]
    // rather than disarming the bound: blank, a falsy spelling, malformed text, and an explicit `0`
    // all fail to yield a positive number, while a bare truthy word ("on") also fails to parse —
    // which is the safe answer, since "on" is not one millisecond.
    value
        .parse::<u64>()
        .ok()
        .filter(|ms| *ms > 0)
        .unwrap_or(JUDGE_COLD_WINDOW_MS)
}

/// Resolve the cold window from the process environment (#735), or [`JUDGE_COLD_WINDOW_MS`].
///
/// Read once at session resolution ([`crate::thread_judge::SessionJudge::resolve`]) and carried
/// into both timers, so the raised value reaches the startup smoke and the child's own spawn bound
/// together — the whole point of the one-constant fix. A canonical single-key env read through
/// [`jack_config::env_first_set`], so an exported-but-empty value is skipped rather than parsed.
#[must_use]
pub fn cold_window_ms_from_env() -> u64 {
    let raw = jack_config::env_first_set(jack_config::JUDGE_COLD_TIMEOUT_MS_KEYS);
    cold_window_ms_from(raw.as_deref())
}

/// How many **consecutive** timed-out exchanges a kept child may accumulate before it is treated as
/// wedged and dropped (#514). A timeout is not a desync: a slow model leaves the child usable, so
/// the child (and a possibly in-flight request) is kept. But keeping it forever would let requests
/// pile up until the child's stdin pipe fills, so the second consecutive timeout drops it and the
/// next call respawns from a clean state.
const MAX_CONSECUTIVE_TIMEOUTS: u32 = 2;

// **#278**: the `reason=` tokens the library arm reports through
// [`JudgeTransport::failure_reason`]. Each one is a distinct defect with a distinct fix, and a bare
// `outcome=unreachable ms=7` could not tell them apart — nor say whether a request ever left the
// process. None of these carries a path, a URL or a message, on #661's terms.
const REASON_ADMISSION_REFUSED: u8 = 1;
const REASON_LOCK_POISONED: u8 = 2;
const REASON_NO_CHILD: u8 = 3;
const REASON_TIMEOUT: u8 = 4;
const REASON_DESYNC: u8 = 5;
/// The call ran and the child answered with a well-correlated JSON-RPC `error`: reached, no verdict.
const REASON_CHILD_ERROR: u8 = 6;
/// The call **answered**. Recorded rather than reset to zero, because the field is read after the
/// call it describes: without this a line following a recovery would still name the earlier failure.
const REASON_ANSWERED: u8 = 7;

/// The transport's **shared** state: the warm child and the last spawn failure.
///
/// #443: this is the half that must exist **once per session**, not once per transport handle. The
/// transport is handed to every call site (thread judge, sufficiency judge, auto-dispatch, the
/// report-back gate, the deferred path) behind an `Arc`, and each of those sites used to build its
/// own transport — hence its own child, ~53 MB, five of them per session. Keeping the child in an
/// `Arc`-shared inner means the transport **handles** can be cloned freely while the child stays
/// singular: `Arc<LibraryTransport>` is a handle, and there is one child behind all of them.
struct Inner {
    child: Mutex<Option<ChildHandle>>,
    /// #279 follow-up: why the **last** [`LibraryTransport::spawn`] attempt returned `None`. A
    /// successful spawn clears it, so a cause never describes an earlier attempt than the failure
    /// being reported. A `OnceLock` would pin the first cause forever — the same misattribution this
    /// diagnostic exists to end.
    spawn_failure: Mutex<Option<String>>,
}

/// The warm in-process child transport (#224): one child, spawned on the first judgement, reused for
/// every later one, and killed when this value drops.
///
/// # One child per session (#443)
///
/// The transport is cheap to hold but **must not be built twice for one session**: each instance
/// owns a child process. Build it once with [`crate::live_judge_transport_with_model`] and share the
/// resulting `Arc` with every judge site — the [`Inner`] makes the child singular behind any number
/// of handles.
pub struct LibraryTransport {
    cfg: JudgeConfig,
    provision: JudgeProvision,
    /// #272: the session's own configured model, used **only** as the managed file's `model` when
    /// [`JudgeConfig::model`] named none (`JACK_JUDGE_MODEL` unset). It never reaches the HTTP
    /// body — the service's own default there is already the session model, so an explicit send
    /// would be a wire change with no measurement behind it.
    session_model: Option<String>,
    /// #443: the shared, singular child state — see [`Inner`].
    inner: Arc<Inner>,
    /// #443: where judge verdicts and failures are written, resolved once per transport. `None`
    /// keeps the transport silent (no `--debug`), and no I/O is ever done.
    debug_sink: Option<PathBuf>,
    /// #455: where each request is captured for the bundled-Hunch replay, resolved once per
    /// transport. `None` (capture off) does no I/O at all; see [`crate::judge_capture`].
    capture: Option<PathBuf>,
    /// #514: the bound for a **cold** child's first answer, capped by the caller's judgement
    /// budget. Defaults to [`DEFAULT_SPAWN_TIMEOUT_MS`]; a test (or an embedding host with a
    /// measured startup) may set it. Warm calls never use it.
    spawn_timeout_ms: u64,
    /// #562 piece B: the Hunch provider selection, resolved **on first use** rather than at
    /// construction.
    ///
    /// Resolution now runs the capability probe, so it must not happen on a transport that is never
    /// used: construction has to stay inert, the same promise the lazily-spawned child keeps. It
    /// also must not happen before the child is provisioned. `OnceLock` gives exactly one
    /// resolution per transport — the first judgement measures and caches, every later one reads
    /// the answer and never spawns again.
    ///
    /// `Disabled`/`Unmeasured` are inert, so a flag-off session is unchanged.
    selection: std::sync::OnceLock<crate::judge_provider::ProviderChoice>,
    /// #562 piece B: the admission bound that selection implies, **consumed** on every judgement.
    /// A hosted backend admits at most [`crate::judge_provider::DEFAULT_HOSTED_MAX_CONCURRENCY`]
    /// callers to wait for the one serialized child; a self-hosted one (or an inert selection) is
    /// unbounded. Without it, a burst of judge sites queues without limit — the request pile-up
    /// #514 describes (`stdin` pipe fill, then a wedged child).
    ///
    /// Resolved together with `selection` on first use, so the bound and the fragments it applies
    /// come from one decision.
    gate: std::sync::OnceLock<crate::judge_provider::AdmissionGate>,
    /// **#278**: which early return the last judgement took, as a reason index for the judge line's
    /// `reason=` field. Every `None` below is a different defect — an admission refusal, a poisoned
    /// lock, a child that would not spawn — and a bare `outcome=unreachable` could not tell them
    /// apart or say whether a request was ever sent.
    last_reason: std::sync::atomic::AtomicU8,
}

impl LibraryTransport {
    /// A transport over the provisioned paths. Construction is inert: the child is spawned lazily on
    /// the first judgement, so an unused judge costs nothing.
    #[must_use]
    pub fn new(cfg: JudgeConfig, provision: JudgeProvision) -> Self {
        // #562 piece B: the provider selection is a per-session decision, but resolving it now
        // would run the capability probe — a child spawn — on a transport that may never judge.
        // Construction stays inert (the same promise the lazily-spawned child keeps); the first
        // judgement resolves it exactly once, via `resolved()`.
        Self {
            cfg,
            provision,
            session_model: None,
            inner: Arc::new(Inner {
                child: Mutex::new(None),
                spawn_failure: Mutex::new(None),
            }),
            debug_sink: None,
            // #455: resolve the env activation now so a transport built without
            // `with_debug_sink` (a caller with no session) still honours JACK_JUDGE_CAPTURE.
            capture: crate::judge_capture::capture_path(false),
            spawn_timeout_ms: DEFAULT_SPAWN_TIMEOUT_MS,
            selection: std::sync::OnceLock::new(),
            gate: std::sync::OnceLock::new(),
            last_reason: std::sync::atomic::AtomicU8::new(0),
        }
    }

    /// **#278**: record which early return the last judgement took, for the judge line's `reason=`.
    /// A plain store: the field is per-transport and read straight after the call it describes.
    fn note_reason(&self, reason: u8) {
        self.last_reason
            .store(reason, std::sync::atomic::Ordering::SeqCst);
    }

    /// The provider selection, resolved on first use.
    ///
    /// #562: resolution **is** the measurement. With the flag on it runs the capability probe once
    /// per `(backend_url, model, hunch_version)` — through the cache, so a second session on the
    /// same key spawns nothing — and turns the answer into a mode decision. With the flag off it is
    /// `Disabled` without touching the network or the filesystem.
    fn resolved(&self) -> &crate::judge_provider::ProviderChoice {
        self.selection.get_or_init(|| self.resolve_selection())
    }

    /// The admission bound the resolved selection implies. Resolved with the selection so the two
    /// can never disagree — the env fragments and the gate both read this one decision.
    fn gate(&self) -> &crate::judge_provider::AdmissionGate {
        self.gate.get_or_init(|| {
            crate::judge_provider::AdmissionGate::new(self.resolved().max_concurrency())
        })
    }

    /// Measure (or read the cached measurement of) this backend, then decide.
    ///
    /// The probe is asked **once per key**: `cached_or_probe` returns a stored result without
    /// spawning when one exists, and writes a fresh one back. A probe that cannot run — no child,
    /// no `probe` subcommand, a failed run — leaves the selection `Unmeasured`, which injects
    /// nothing and keeps Hunch's own default. It never becomes an `Off`: absence of a measurement
    /// is not evidence the endpoint is unsupported, and turning Hunch off on no evidence would
    /// disable a judge that works.
    fn resolve_selection(&self) -> crate::judge_provider::ProviderChoice {
        use crate::hunch_probe;
        use crate::judge_provider;

        if !judge_provider::provider_auto_enabled() {
            return judge_provider::ProviderChoice::Disabled;
        }
        let getter = |key: &str| std::env::var(key).ok();
        let Some(url) = jack_config::first_set(getter, jack_config::BASE_URL_KEYS) else {
            return judge_provider::ProviderChoice::Unmeasured;
        };
        let model = self
            .cfg
            .model
            .clone()
            .or_else(|| self.session_model.clone())
            .or_else(|| jack_config::first_set(getter, jack_config::MODEL_KEYS))
            .unwrap_or_default();
        let provision = judge_provider::classify_provision(&url, &model);
        let Some(cache) = hunch_probe::ProbeCache::from_env() else {
            return judge_provider::ProviderChoice::Unmeasured;
        };
        // The `hunch_version` in the key is the release the session is locked to, so a bundle
        // upgrade re-measures instead of reusing an answer from the previous Hunch.
        let key = hunch_probe::ProbeKey::new(&url, &model, self.locked_ref());
        let request = hunch_probe::ProbeRequest::new(key, self.provision.child.clone());
        match hunch_probe::cached_or_probe(&cache, &hunch_probe::CommandProbe, &request) {
            hunch_probe::ProbeLookup::Cached(result) | hunch_probe::ProbeLookup::Probed(result) => {
                let measured = judge_provider::Measured::new(result, &model);
                judge_provider::choose_provider(provision, Some(&measured))
            }
            hunch_probe::ProbeLookup::Unsupported(why) => {
                self.emit(&format!(
                    "[hunch] provider-auto: on, but this child cannot be probed ({why:?}) — \
                     Hunch's own default mode is left in place"
                ));
                judge_provider::ProviderChoice::Unmeasured
            }
            hunch_probe::ProbeLookup::Failed(why) => {
                self.emit(&format!(
                    "[hunch] provider-auto: on, but the probe failed ({why}) — Hunch's own default \
                     mode is left in place"
                ));
                judge_provider::ProviderChoice::Unmeasured
            }
        }
    }

    /// Set the **cold-start** budget (#514). It is the cold child's own bound, capped by the
    /// caller's judgement budget (see [`LibraryTransport::judge`]), so a cold child's zipapp
    /// startup cannot consume the judgement timeout nor overrun the caller's ceiling.
    ///
    /// #735: production resolves this from `JACK_JUDGE_COLD_TIMEOUT_MS`
    /// ([`cold_window_ms_from_env`]) in [`crate::thread_judge::SessionJudge::resolve`], defaulting
    /// to [`JUDGE_COLD_WINDOW_MS`]; the same resolved value becomes the startup smoke's budget, so
    /// the two timers move together. This setter remains the seam for a measured deployment and for
    /// tests.
    #[must_use]
    pub fn with_spawn_timeout_ms(mut self, spawn_timeout_ms: u64) -> Self {
        self.spawn_timeout_ms = spawn_timeout_ms;
        self
    }

    /// The **resolved** cold-start bound this transport will apply (#735).
    ///
    /// Read the value the builder actually set rather than a wall clock: the effective cold window
    /// is `min(caller budget, this)`, so a test that asserts this number is asserting the
    /// configuration that produced the window, and it cannot flake on a loaded runner. Exposed so
    /// the `JACK_JUDGE_COLD_TIMEOUT_MS` path can be checked end-to-end at the seam it lands on.
    #[must_use]
    pub fn spawn_timeout_ms(&self) -> u64 {
        self.spawn_timeout_ms
    }

    /// Carry the session's configured model (#272). The record's decision is *"model from the
    /// session's own config"*, so when the judge override named nothing the managed file names the
    /// session's model instead of leaving the child model-less — which measurably produces no
    /// constrained call at all (`scripts/bundle-session-smoke.sh` arm 6 cells: child + managed config
    /// with no model ⇒ 0 `JUDGED`; the identical turn with the model ⇒ 3, in ~6s). A blank value is
    /// absent, and an explicit [`JudgeConfig::model`] always wins.
    #[must_use]
    pub fn with_session_model(mut self, model: Option<&str>) -> Self {
        self.session_model = model
            .filter(|model| !model.trim().is_empty())
            .map(str::to_string);
        self
    }

    /// #443: where this transport reports each verdict and each failure. `None` (the default) keeps
    /// it silent; the CLI passes the `--debug` sink so a judge that works and a judge that fails are
    /// both legible. The sink is a **file**, never stdout/stderr — the TUI owns the terminal.
    #[must_use]
    pub fn with_debug_sink(mut self, sink: Option<PathBuf>) -> Self {
        // #455: `--debug` activates the request capture too. `JACK_JUDGE_CAPTURE` still wins when
        // set; with it unset and debug on, the default is `~/.jack/debug/judge-capture.jsonl`.
        self.capture = crate::judge_capture::capture_path(sink.is_some());
        self.debug_sink = sink;
        self
    }

    /// The transport **actually in effect**, for diagnostics (#443, #514).
    ///
    /// `cfg.mode` is what was *configured*; it defaults to `http` when no knob named a mode. The
    /// transport this handle speaks to is selected by the same policy as
    /// `thread_judge::effective_mode`: an explicit mode wins, otherwise an available provision
    /// selects the in-process library child. Printing `cfg.mode` made the spawn line say
    /// `transport=http` for a process that is in fact the bundled child — which sent #514's
    /// investigation at the HTTP judge service first.
    ///
    /// It is NOT the child's Hunch judging mode: that lives in the managed config file as `mode`
    /// and is owned by provisioning (#443's naming collision).
    fn transport_mode(&self) -> &'static str {
        if !self.cfg.mode_explicit && self.provision.is_available() {
            crate::judge::JudgeMode::Library.as_str()
        } else {
            self.cfg.mode.as_str()
        }
    }

    /// Append one line to the debug sink, fail-open (#443). A diagnostic can never affect a turn.
    fn emit(&self, body: &str) {
        crate::debug::emit(self.debug_sink.as_deref(), &format!("[hunch] {body}\n"));
    }

    /// The locked release ref from the optional manifest. An absent or unreadable manifest is not a
    /// failure — it simply names no ref for the managed config.
    fn locked_ref(&self) -> Option<String> {
        let path = self.provision.manifest.as_deref()?;
        let text = std::fs::read_to_string(path).ok()?;
        let manifest: JudgeManifest = serde_json::from_str(&text).ok()?;
        resolve_child_ref(&manifest)
    }

    /// Record the outcome of a spawn **attempt**: `Some(cause)` on a failure path, `None` once the
    /// child is up. A fast `None` must be able to name its cause (`spawn: EAGAIN`,
    /// `config-write: ENOSPC`) instead of an elapsed-time inference — #279 separated a fast `None`
    /// from a ceiling expiry, not the fast-`None` causes from each other.
    fn record_spawn_attempt(&self, cause: Option<String>) {
        if let Ok(mut slot) = self.inner.spawn_failure.lock() {
            *slot = cause;
        }
    }

    /// Why the last spawn attempt returned `None`, read by the fail-open diagnostic.
    #[must_use]
    pub fn spawn_failure(&self) -> Option<String> {
        self.inner
            .spawn_failure
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    /// Spawn the child against the managed config file. Every failure is `None`; the caller stays
    /// fail-open.
    fn spawn(&self) -> Option<ChildHandle> {
        let child_path = self.provision.child.as_deref()?;
        let config_path = self.provision.managed_config.as_deref()?;
        let child_ref = self.locked_ref();
        // #272: the override wins; the session's own model is the fallback the record names.
        let model = self.cfg.model.as_deref().or(self.session_model.as_deref());
        // #443: the child's judging mode (`one_token`) is provisioning's key in this same file and
        // is deliberately left untouched. The transport writes only what IT owns.
        // #562: what the transport now owns is the *probe measured* mode — it goes in this file
        // rather than the environment because the zipapp assigns `HUNCH_MODE` from the config after
        // applying the environment. Flag-off or unmeasured leaves `mode_name` as `None`, so the
        // file is exactly as provisioning wrote it.
        //
        // Reading through `resolved()` here (rather than a field) is what makes the measurement
        // happen at all: the spawn is the first use, so this call is the probe.
        let measured_mode = self
            .resolved()
            .plan()
            .and_then(|plan| plan.mode_name.as_deref());
        if let Err(err) =
            write_managed_config(config_path, model, child_ref.as_deref(), measured_mode)
        {
            self.record_spawn_attempt(Some(format!("config-write: {err}")));
            self.emit(&format!("spawn: config-write failed: {err}"));
            return None;
        }
        // #454: `HUNCH_MODE` is Hunch's OWN judging mode, not a Jack knob. A deployment such as
        // `jack-local` may export it for its own Hunch use; that value must never leak into this
        // child. Provisioning's managed-config `mode`, when present, still governs — the zipapp
        // sets `HUNCH_MODE` from that file after this scrub.
        //
        // #681: a directly executable child (the install's `jack-hunch` shim, and every other
        // executable child) takes the same `Command::new(child_path)` as before; a zipapp child is
        // run through the bundled interpreter, then a host `python3`, exactly as the shim does.
        // The install anchor is the running binary's own directory — the same one
        // [`JudgeProvision::with_exe_defaults`] uses — rather than a second rule derived from the
        // child path, which for `<prefix>/lib/jack/hunch.pyz` would name the wrong prefix.
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let path_var = std::env::var_os("PATH");
        let mut command = match child_command(exe_dir.as_deref(), path_var.as_deref(), child_path) {
            Ok(command) => command,
            Err(cause) => {
                self.record_spawn_attempt(Some(cause.clone()));
                self.emit(&format!("spawn: {cause}"));
                return None;
            }
        };
        command
            .env_remove("HUNCH_MODE")
            .arg("--config")
            .arg(config_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // #363: the judge child must not hold Jack's controlling terminal. Piped stdio alone does
        // not stop a child opening `/dev/tty` and taking the alternate screen or the line
        // discipline away from the TUI, so start it in its own session (`setsid`).
        // Async-signal-safe, child-only.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: `setsid` touches only the calling (child) process and is async-signal-safe.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        // #511: a fresh install's managed config names no endpoint. Hunch never discovers the
        // agent's provider, but it DOES read its own `HUNCH_BACKEND_*`; supply them from Jack's
        // own gateway only where the deployment left them unset (see the precedence on
        // [`inherited_backend_env`]). `Command::env` leaves an inherited explicit value alone.
        //
        // #562 piece B: with `JACK_JUDGE_PROVIDER_AUTO` on, the same vector gains Hunch's provider
        // fragments (`HUNCH_CONSTRAINED` / `_MAX_TOP_LOGPROPS` / `_EXTRA_BODY` / `_CHAT_URL`).
        // #802: the thinking-off fragment is the exception — a backend known to reason gets it with
        // the flag on OR off, because a one-token verdict spends its whole budget thinking either
        // way. Everywhere else a flag-off vector is still exactly the #511 one — see [`child_env`].
        // #562 piece B: the selection is resolved once per transport and cached in a `OnceLock`, so
        // the spawn reads the same decision the gate was sized from — the env and the admission
        // bound can never disagree. A flag-off selection emits no line at all, so a flag-off
        // session's debug file is byte-identical too.
        let selection = self.resolved();
        emit_provider_line(self.debug_sink.as_deref(), selection);
        for (name, value) in child_env(|key| std::env::var(key).ok(), selection, model) {
            command.env(name, value);
        }
        // #562 row (e): the selection can turn Hunch OFF. That is a clean, visible failure of the
        // spawn — recorded as its cause and emitted — never a silent child that answers nothing.
        if let Some(reason) = selection.off_reason() {
            let cause = format!("provider-auto: Hunch is off: {}", reason.as_str());
            self.record_spawn_attempt(Some(cause.clone()));
            self.emit(&format!("spawn: {cause}"));
            return None;
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                self.record_spawn_attempt(Some(format!("spawn: {err}")));
                self.emit(&format!("spawn: failed: {err}"));
                return None;
            }
        };
        let (stdin, stdout, stderr) =
            match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
                (Some(stdin), Some(stdout), Some(stderr)) => (stdin, stdout, stderr),
                _ => {
                    self.record_spawn_attempt(Some(
                        "child-pipes: stdin/stdout/stderr take failed".to_string(),
                    ));
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            };
        let (tx, lines) = mpsc::channel();
        // #815: the child's stderr is drained into this bounded ring on its own thread. It used to
        // be `Stdio::null()`, so the ONE surface that says why a child died was thrown away — the
        // field report had `0` verdicts in 6/6 trials and no cause. The thread runs unconditionally
        // so a chatty child can never block on a full pipe buffer.
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let tail_sink = Arc::clone(&stderr_tail);
        // #857: signalled only once the loop below has drained to EOF, so a death can WAIT for the
        // drain to finish instead of guessing from a stable ring length. A dropped sender (EOF, or
        // the thread dying) reads as done.
        let (drained_tx, drained_rx) = mpsc::channel();
        let stderr_reader = std::thread::Builder::new()
            .name("jack-judge-child-stderr".to_string())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut ring) = tail_sink.lock() {
                        // Bounded: a long-lived warm child (or a chatty one) must not grow this
                        // without limit; only the last few lines before a death are useful.
                        if ring.len() == STDERR_TAIL_LINES {
                            ring.pop_front();
                        }
                        ring.push_back(line);
                    }
                }
                let _ = drained_tx.send(());
            });
        if let Err(err) = stderr_reader {
            self.record_spawn_attempt(Some(format!("stderr-thread: {err}")));
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        let reader = std::thread::Builder::new()
            .name("jack-judge-child-lines".to_string())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        if let Err(err) = reader {
            self.record_spawn_attempt(Some(format!("reader-thread: {err}")));
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        self.record_spawn_attempt(None);
        self.emit(&format!(
            "spawn: pid={} transport={} (one child per session, shared by every judge site)",
            child.id(),
            self.transport_mode()
        ));
        Some(ChildHandle {
            child,
            stdin,
            lines,
            stderr_tail,
            drained: drained_rx,
            next_id: 0,
            warm: false,
            consecutive_timeouts: 0,
        })
    }
}

impl JudgeTransport for LibraryTransport {
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        if checks.is_empty() {
            return Some(BTreeMap::new());
        }
        // #562 piece B: **consume** the provider selection's admission bound. The child is
        // serialized (one mutex, one request in flight), so this bounds how many callers may be
        // admitted to *wait* for it. A caller that cannot be admitted inside its own judgement
        // budget is refused and says so — the judge is fail-open, so a refusal is a quiet no-op
        // rather than the unbounded queue that fills `stdin` and wedges the child (#514).
        let gate = self.gate();
        let _admission = match gate.acquire(timeout_ms) {
            Some(slot) => slot,
            None => {
                let limit = gate.limit();
                self.note_reason(REASON_ADMISSION_REFUSED);
                self.emit(&format!(
                    "verdict: unavailable (admission refused: {limit} callers already waiting for \
                     the judge child, a hosted-backend bound from #562)"
                ));
                return None;
            }
        };
        // A poisoned lock would mean a panic we deliberately never take; fail open rather than
        // propagate it.
        let mut slot = match self.inner.child.lock() {
            Ok(slot) => slot,
            Err(_) => {
                self.note_reason(REASON_LOCK_POISONED);
                self.emit("verdict: unavailable (child lock poisoned)");
                return None;
            }
        };
        if slot.is_none() {
            *slot = self.spawn();
        }
        // Take the handle OUT for the exchange and put it back only when the protocol is still in
        // sync. `ChildHandle::drop` kills the child, so ownership — not a borrowed `&mut` — is what
        // keeps the child (or kills it) exactly once.
        let Some(mut handle) = slot.take() else {
            // #443: a failure to have a child at all is the one cause a `--debug` reader most needs
            // named — `spawn` recorded it.
            let cause = self
                .spawn_failure()
                .unwrap_or_else(|| "no provisioned judge child".to_string());
            drop(slot);
            self.note_reason(REASON_NO_CHILD);
            self.emit(&format!("verdict: FAILED to have a child: {cause}"));
            return None;
        };
        // #514: a cold child's first answer includes the zipapp's startup. Give that startup its
        // OWN bound (`spawn_timeout_ms`), capped by the caller's judgement budget so a call never
        // runs past the ceiling the caller asked for; a warm child gets exactly the judgement
        // budget. The cold start and the judgement are therefore never serialised into one window:
        // exceeding the cold bound is a loud cold-start failure, not a judgement timeout.
        let was_warm = handle.warm;
        let budget_ms = if was_warm {
            timeout_ms
        } else {
            timeout_ms.min(self.spawn_timeout_ms)
        };
        // The exchange runs under the lock on purpose: it serialises the protocol, and it is what
        // stops a second site spawning a second child through the empty-slot window.
        let outcome = handle.exchange(context, checks, effort, budget_ms, self.capture.as_deref());
        let mut failure: Option<String> = None;
        let verdict = match outcome {
            Ok(Some(verdict)) => {
                // A warm child goes back: the session keeps ONE child across every site.
                handle.mark_answered();
                // #278: a verdict is its own reason, so a line after a recovery is not still
                // naming the earlier failure.
                self.note_reason(REASON_ANSWERED);
                // The child answered, so any earlier cold-start cause no longer describes it.
                self.record_spawn_attempt(None);
                *slot = Some(handle);
                Some(verdict)
            }
            // A well-correlated JSON-RPC `error`: the child is still in sync, so it is kept.
            Ok(None) => {
                // #278: reached, answered, no verdict — the child's own error reply.
                self.note_reason(REASON_CHILD_ERROR);
                handle.mark_answered();
                self.record_spawn_attempt(None);
                *slot = Some(handle);
                None
            }
            // #514: a timeout is NOT a desync. A slow model leaves the child usable, so keep it and
            // let the next call send a fresh request; `exchange` matches replies by id, so the late
            // reply is discarded rather than mistaken for the next call's. Only after
            // `MAX_CONSECUTIVE_TIMEOUTS` in a row is the child treated as wedged.
            Err(ExchangeFailure::Timeout) => {
                self.note_reason(REASON_TIMEOUT);
                handle.consecutive_timeouts += 1;
                if handle.consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                    failure = Some(format!(
                        "verdict: FAILED (timeout after {budget_ms} ms, {} in a row; child is wedged \
                         and was dropped, respawns on the next call) checks={}",
                        handle.consecutive_timeouts,
                        check_ids(checks)
                    ));
                    None
                } else {
                    if was_warm {
                        failure = Some(format!(
                            "verdict: FAILED (timeout after {timeout_ms} ms; child kept for the next \
                             call, a late reply is matched away by its id) checks={}",
                            check_ids(checks)
                        ));
                    } else {
                        let cause = format!(
                            "cold start: no first answer within {budget_ms} ms (spawn budget {} ms, \
                             judgement {timeout_ms} ms)",
                            self.spawn_timeout_ms
                        );
                        self.record_spawn_attempt(Some(cause.clone()));
                        failure = Some(format!(
                            "verdict: FAILED ({cause}; child kept, a late reply is matched away by \
                             its id) checks={}",
                            check_ids(checks)
                        ));
                    }
                    *slot = Some(handle);
                    None
                }
            }
            // An IO error, a closed pipe, or a malformed/uncorrelated reply: the child is out of
            // sync. Drop it and respawn from a clean state on the next call.
            Err(ExchangeFailure::Desync(cause)) => {
                // #278: the child died mid-exchange — a request was sent and the pipe broke.
                self.note_reason(REASON_DESYNC);
                // #815: name WHY the child died. Without this the field report had `0` verdicts in
                // every trial and no cause at all — the death is otherwise only ever "desync".
                let death =
                    death_diagnostic(&mut handle.child, &handle.stderr_tail, &handle.drained);
                failure = Some(format!(
                    "verdict: FAILED (desync: {cause}; {death}; child dropped and respawns on the \
                     next call) checks={}",
                    check_ids(checks)
                ));
                None
            }
        };
        drop(slot);
        // Emitted after the lock is released, so a slow sink can never hold the judge.
        if let Some(verdict) = &verdict {
            self.emit_verdict(verdict);
        } else if let Some(line) = failure {
            self.emit(&line);
        }
        verdict
    }

    /// #661: the managed child is the LIBRARY class. Naming it here (rather than at the call site)
    /// is what keeps the per-call line's class honest across the three transports without any of
    /// them having to describe itself in a string.
    fn endpoint_class(&self) -> EndpointClass {
        EndpointClass::Library
    }

    /// **#278**: the branch the last call took, as the `reason=` token. `unknown` only if the call
    /// never set one, so a reader can trust a token when it appears.
    fn failure_reason(&self) -> &'static str {
        match self.last_reason.load(std::sync::atomic::Ordering::SeqCst) {
            REASON_ADMISSION_REFUSED => "admission_refused",
            REASON_LOCK_POISONED => "lock_poisoned",
            REASON_NO_CHILD => "no_child",
            REASON_TIMEOUT => "timeout",
            REASON_DESYNC => "desync",
            REASON_CHILD_ERROR => "child_error",
            REASON_ANSWERED => "answered",
            _ => "unknown",
        }
    }
}

impl LibraryTransport {
    /// #443: one line per **verdict**, so `--debug` answers "is the judge working?" from the log
    /// rather than from a guess. The shape names the mode, the checks that answered with their
    /// `p_yes`, and the ones that did not come back at all — an unanswered check is the near-miss a
    /// bare "verdict received" line would hide.
    fn emit_verdict(&self, verdict: &BTreeMap<String, f64>) {
        let answered = verdict
            .iter()
            .map(|(id, p)| format!("{id}={p:.2}"))
            .collect::<Vec<_>>()
            .join(" ");
        self.emit(&format!(
            "verdict: transport={} {answered}",
            self.transport_mode()
        ));
    }
}

/// The comma-joined check ids of a request, for a failure line that names what was asked.
fn check_ids(checks: &BTreeMap<String, YesNoCheck>) -> String {
    checks.keys().cloned().collect::<Vec<_>>().join(",")
}

/// The replacement written in place of a scrubbed credential (#815).
const REDACTED: &str = "[redacted]";

/// Redact the credential shapes a judge child's stderr can echo (#815): any `sk-…` token, any
/// `Bearer <token>`, and any `NAME=value` / `"key": "value"` whose NAME carries `key`/`token`/
/// `secret`/`password`.
///
/// This is deliberately a **local** rule rather than `jack_core::redact`: `jack-core` depends on
/// this crate, so reaching the other way would be a new edge. It follows the same bias as that
/// module's `redact_for_log` — over-redaction is cheap on a debug line, a leaked key is not.
///
/// The `sk-` and bearer rules are spelled out because the two real secrets in this deployment are a
/// gateway key (usually bearer-shaped, `sk-…`) and an API-key VALUE the child may echo bare in a
/// `no LLM endpoint` message, where no assignment surrounds it.
#[must_use]
fn redact_stderr(line: &str) -> String {
    let line = redact_assignments(line);
    redact_bearer(&line)
}

/// `sk-…` / `gsk-…` shaped tokens anywhere, and `Bearer <token>` after a case-insensitive `bearer`.
fn redact_bearer(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(rel) = lower.find("bearer ") else {
            out.push_str(&scrub_sk_tokens(rest));
            break;
        };
        out.push_str(&scrub_sk_tokens(&rest[..rel]));
        out.push_str(&rest[rel..rel + "bearer ".len()]);
        let after = &rest[rel + "bearer ".len()..];
        let end = after
            .find(|c: char| {
                !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '/' | '+' | '='))
            })
            .unwrap_or(after.len());
        if end > 0 {
            out.push_str(REDACTED);
        }
        rest = &after[end..];
    }
    out
}

/// Mask every `sk-`-prefixed token of 20+ body characters (the shape `jack_core::redact` uses for
/// the same prefix, so an `sk-short` name is not a false positive).
fn scrub_sk_tokens(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if at_boundary && line[i..].starts_with("sk-") {
            let mut j = i + 3;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_'))
            {
                j += 1;
            }
            if j - (i + 3) >= 20 {
                out.push_str("sk-");
                out.push_str(REDACTED);
                i = j;
                continue;
            }
        }
        let ch = line[i..].chars().next().expect("index is a char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Mask the value of a bare `NAME=value` / `NAME: value` / `"name": "value"` whose NAME ends in a
/// credential noun. Covers `HUNCH_BACKEND_KEY=`, `api_key:`, `"api_key": "…"`, `DB_PASSWORD=`.
fn redact_assignments(line: &str) -> String {
    const NOUNS: &[&str] = &["key", "token", "secret", "password", "passwd", "credential"];
    let bytes = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    let mut i = 0;
    while i < bytes.len() {
        if !matches!(bytes[i], b'=' | b':') {
            i += 1;
            continue;
        }
        // A bare key-ish word that ends at this separator.
        let mut start = i;
        let mut quoted = false;
        if start > 0 && bytes[start - 1] == b'"' {
            quoted = true;
            start -= 1;
        }
        while start > 0
            && (bytes[start - 1].is_ascii_alphanumeric()
                || bytes[start - 1] == b'_'
                || bytes[start - 1] == b'-')
        {
            start -= 1;
        }
        let word = &lower[start..if quoted { i - 1 } else { i }];
        if word.len() < 3
            || !NOUNS.iter().any(|noun| word.ends_with(noun))
            || (start > 0 && bytes[start - 1].is_ascii_alphanumeric())
        {
            i += 1;
            continue;
        }
        let mut p = i + 1;
        while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        let quote = match bytes.get(p) {
            Some(&b @ (b'"' | b'\'')) => Some(b),
            _ => None,
        };
        if quote.is_some() {
            p += 1;
        }
        let value_start = p;
        while p < bytes.len()
            && match quote {
                Some(q) => bytes[p] != q && bytes[p] != b'\n',
                None => !matches!(
                    bytes[p],
                    b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'&' | b',' | b';' | b')' | b'}'
                ),
            }
        {
            p += 1;
        }
        let value = &line[value_start..p];
        if p > value_start && !value.is_empty() && value != REDACTED {
            out.push_str(&line[cursor..value_start]);
            out.push_str(REDACTED);
            cursor = p;
        }
        i = p.max(i + 1);
    }
    out.push_str(&line[cursor..]);
    out
}

/// Cut `line` to [`STDERR_LINE_CAP`] characters, marking the cut; one record must stay ONE line.
fn cap_line(line: &str) -> String {
    let folded: String = line
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    match folded.char_indices().nth(STDERR_LINE_CAP) {
        Some((cut, _)) => format!("{}\u{2026}", &folded[..cut]),
        None => folded,
    }
}

/// #815: the one-line description of a child's death, for the `--debug` sink: its exit status and
/// the last [`STDERR_TAIL_LINES`] redacted stderr lines.
///
/// Built after the child is reaped so `try_wait` can name the code. A still-running child (dropped
/// on a desync, not exited) reports `still-running` — that shape is the desync cause, not an exit.
fn death_diagnostic(
    child: &mut Child,
    tail: &Mutex<VecDeque<String>>,
    drained: &mpsc::Receiver<()>,
) -> String {
    // Reap, then WAIT FOR THE DRAIN, then read both. The child is very often still RUNNING when the
    // desync is discovered — a `desync: write` is usually the write that failed because it was on
    // its way out — and its stderr reader has not drained yet. So neither the exit nor the tail can
    // be read at the top: gating on a first `try_wait` records `exit=still-running stderr=(none)`
    // for a child that had already screamed its reason.
    //
    // #857: waiting on the reader's OWN done-signal, not on the ring's length going quiet. A ring
    // that has not grown yet is not a ring that has finished: on a loaded runner the pause between
    // two reads (DEATH_DRAIN_POLL) was longer than every line of a 40-line burst arriving, so the
    // two-equal-readings test "settled" on an empty ring and recorded `stderr=(none)` — the exact
    // signature in the pipeline. The receive below is the reader saying it has drained to EOF; it
    // returns immediately when the child is already gone, and the timeout only bounds a reader
    // wedged on a pipe that never closes (which would otherwise hold a verdict indefinitely).
    //
    // #857 (the other half): the drain and the EXIT are two different races and must not share a
    // budget. A drained tail says the child closed its descriptor, ordinarily a moment before it is
    // reapable — but under load the shell can be descheduled between the two for far longer than
    // the ring's own window, which recorded `exit=still-running` beside a FULLY drained tail (the
    // CI shape, job 361305) and dropped the exit cause the diagnostic exists to keep. So the status
    // gets its own, much longer cap (`DEATH_REAP_POLLS`), and the tail settling is not on its own a
    // reason to stop while the status is still unknown. Both caps bound this, because it runs
    // inside the gate: a wedged reader or a genuinely live child must not hold a verdict.
    let mut status: Option<String> = None;
    let mut tail_done = false;
    let deadline = std::time::Instant::now() + DEATH_DRAIN_BUDGET;
    for _ in 0..DEATH_REAP_POLLS {
        if status.is_none() {
            if let Ok(Some(exited)) = child.try_wait() {
                status = Some(describe_status(exited));
            }
        }
        if !tail_done {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                // The reader's own cap is spent: stop waiting on it, keep the status window going.
                tail_done = true;
            } else {
                // `Ok` is the reader saying it reached EOF; `Disconnected` says it never will, so
                // both end the wait. Only a timeout means "still draining" and goes round again.
                match drained.recv_timeout(remaining.min(DEATH_DRAIN_POLL)) {
                    Ok(()) => tail_done = true,
                    Err(mpsc::RecvTimeoutError::Disconnected) => tail_done = true,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
        }
        // Only once BOTH are settled: the status known and the reader at EOF.
        if status.is_some() && tail_done {
            break;
        }
        std::thread::sleep(DEATH_REAP_POLL);
    }
    let status = status.unwrap_or_else(|| match child.try_wait() {
        Ok(Some(exited)) => describe_status(exited),
        Ok(None) => "still-running".to_string(),
        Err(err) => format!("status-unavailable ({err})"),
    });
    let lines: Vec<String> = tail
        .lock()
        .map(|ring| {
            ring.iter()
                .map(|line| cap_line(&redact_stderr(line)))
                .collect()
        })
        .unwrap_or_default();
    let stderr = if lines.is_empty() {
        "(none)".to_string()
    } else {
        lines.join(" | ")
    };
    format!("exit={status} stderr={stderr}")
}

/// Name an `ExitStatus` the way an operator reads it: a signal name where the OS reports one.
fn describe_status(status: std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return format!("signal {signal} ({})", signal_name(signal));
        }
    }
    match status.code() {
        Some(code) => format!("code {code}"),
        None => "unknown".to_string(),
    }
}

/// The few signal numbers a judge child realistically dies of, so the record does not need `kill -l`.
fn signal_name(signal: i32) -> &'static str {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        6 => "SIGABRT",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        _ => "unknown",
    }
}

/// #443: the child is killed when the **last** handle to it drops, not when any one handle does.
/// The transport is shared across the session's judge sites, so a per-handle `Drop` would kill the
/// child out from under the sites still using it. `Inner` is that last-handle owner.
impl Drop for Inner {
    fn drop(&mut self) {
        let slot = match self.child.get_mut() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        let _ = slot.take();
    }
}

/// One warm child: the process, its stdin, and the reader thread's line channel.
struct ChildHandle {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    /// #815: the child's last few stderr lines, kept so a death can say WHY. Drained from a piped
    /// stderr by its own reader thread; bounded by [`STDERR_TAIL_LINES`].
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    /// #857: fires when that reader has drained to EOF. A death waits on it after reaping rather
    /// than sampling the ring length, which settles a straggling drain far too early under load.
    drained: mpsc::Receiver<()>,
    next_id: u64,
    /// #514: whether this child has answered at least one request. A cold child's exchange gets the
    /// separate spawn budget on top of the judgement budget.
    warm: bool,
    /// #514: consecutive timed-out exchanges. One keeps the child; `MAX_CONSECUTIVE_TIMEOUTS`
    /// treats it as wedged and drops it.
    consecutive_timeouts: u32,
}

/// Why one exchange failed (#514). A **timeout** is a slow model — the child is still usable, so
/// the caller keeps it. A **desync** is an IO error, a closed pipe, or a malformed/uncorrelated
/// reply — the child is unusable, so the caller drops it and the next call respawns.
enum ExchangeFailure {
    /// No matching reply within the budget. The request may still be in flight.
    Timeout,
    /// The child cannot be trusted to answer the next request; the string names the step.
    Desync(&'static str),
}

impl ChildHandle {
    /// One request/response exchange. `Ok(None)` is a well-correlated JSON-RPC `error` (the child is
    /// still in sync, so it is kept). `Err(Timeout)` means the budget expired — the child may simply
    /// be slow. `Err(Desync)` means IO/EOF/malformed/uncorrelated output; the caller drops it.
    fn exchange(
        &mut self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        budget_ms: u64,
        capture: Option<&Path>,
    ) -> Result<Option<BTreeMap<String, f64>>, ExchangeFailure> {
        self.next_id += 1;
        let id = self.next_id;
        let request = request_value(id, context, checks, effort);
        // #455: record the request the child is about to receive — its id, context and checks are
        // taken verbatim from the same object that is written to stdin, so the capture cannot
        // drift from what the judge sees. `None` (capture off) does no I/O.
        if let Some(params) = request.get("params").and_then(Value::as_object) {
            let record = crate::judge_capture::request_record(Some(id), params);
            crate::judge_capture::append(capture, &record);
        }
        let mut line =
            serde_json::to_string(&request).map_err(|_| ExchangeFailure::Desync("serialize"))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|_| ExchangeFailure::Desync("write"))?;
        // #514: loop rather than a single receive. A reply to an *earlier* timed-out request can
        // still be in the channel; match by id and discard it instead of killing a warm child for
        // an out-of-order line (`response` ids are sequential, so the stale reply always arrives
        // first and the current one still follows within the budget).
        let deadline = Instant::now() + Duration::from_millis(budget_ms);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ExchangeFailure::Timeout);
            }
            let raw = match self.lines.recv_timeout(remaining) {
                Ok(raw) => raw,
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(ExchangeFailure::Timeout),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(ExchangeFailure::Desync(
                        "reader thread ended (child exited)",
                    ))
                }
            };
            let response: Value = serde_json::from_str(&raw)
                .map_err(|_| ExchangeFailure::Desync("malformed reply"))?;
            if response.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                return Err(ExchangeFailure::Desync("reply is not JSON-RPC 2.0"));
            }
            let Some(response_id) = response.get("id").and_then(Value::as_u64) else {
                return Err(ExchangeFailure::Desync("reply has no numeric id"));
            };
            if response_id != id {
                // A late reply to a request whose budget already expired. Not a desync: drop the
                // line and keep waiting for this request's own reply.
                continue;
            }
            if response.get("error").is_some() {
                return Ok(None);
            }
            let Some(result) = response.get("result") else {
                return Err(ExchangeFailure::Desync("reply has no result"));
            };
            return Ok(parse_yes_no_results(result));
        }
    }

    /// #514: the child answered, so it is warm and its timeout streak ends.
    fn mark_answered(&mut self) {
        self.warm = true;
        self.consecutive_timeouts = 0;
    }
}

impl Drop for ChildHandle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One JSON-RPC request object: `{"jsonrpc":"2.0","id":<n>,"method":"judge","params":{...}}`.
fn request_value(
    id: u64,
    context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    effort: Option<Effort>,
) -> Value {
    let mut check_map = Map::new();
    for (check_id, check) in checks {
        check_map.insert(check_id.clone(), check_value(check));
    }
    let mut params = Map::new();
    params.insert("context".to_string(), context.clone());
    params.insert("checks".to_string(), Value::Object(check_map));
    if let Some(effort) = effort {
        params.insert(
            "effort".to_string(),
            Value::String(effort.as_str().to_string()),
        );
    }
    let mut request = Map::new();
    request.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
    request.insert("id".to_string(), Value::from(id));
    request.insert("method".to_string(), Value::String("judge".to_string()));
    request.insert("params".to_string(), Value::Object(params));
    Value::Object(request)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::judge::{JudgeMode, DEFAULT_JUDGE_URL};
    use crate::thread::{ThreadState, ThreadUpdate};
    use crate::thread_judge::HttpThreadJudge;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

    /// #275: the fake child answers in milliseconds, so this is a CEILING, never a budget. A slow
    /// runner must DELAY the happy-path test rather than fail it; at the ceiling the transport
    /// fails open (`None`), and the assert names the ceiling so a genuine hang is not mistaken for
    /// a budget race.
    const ANSWER_CEILING_MS: u64 = 120_000;

    /// #532: fail-fast bound on a call that was given a 100 ms budget. This is NOT the budget: the
    /// cold-budget contract is asserted from the recorded cold-start cause, which names the 100 ms
    /// cold budget the call was given. The bound only stops a genuine hang from blocking the suite,
    /// so it is deliberately generous — a throttled runner may overshoot 100 ms by orders of
    /// magnitude and still be correct.
    ///
    /// #554: the idle-machine value. Pass it through [`scaled`] where it guards a wall-clock
    /// upper limit; a saturated runner overshoots a fixed ceiling for reasons that are the
    /// machine's, not the product's.
    const SLOW_CHILD_HANG_BOUND: Duration = Duration::from_secs(10);

    /// How much of this machine the product is actually getting — the factor every wall-clock
    /// upper bound in this module is inflated by (#554).
    ///
    /// These bounds began as a `Duration` picked on an idle laptop. That value is a statement
    /// about a product event, and it is only true for the machine it was measured on: the same
    /// 10 s ceiling is generous on an idle box and short on a runner running fifteen other jobs.
    /// Job 206492 red here twice for that reason — the semantic assertion (the recorded cold-start
    /// cause text) was correct both times; only the wall-clock guard fired.
    ///
    /// Two readings, both taken here rather than from config or the environment:
    ///
    /// * `available_parallelism` — the cores this process may actually run on (cgroup-aware, so a
    ///   container sees its real share, not the host's), and
    /// * the 1-minute load average from `/proc/loadavg` — how many threads are already competing.
    ///   Absent on a platform without it, where the factor correctly collapses to 1.0.
    ///
    /// The factor is `1 + load/cores`: ~1 on an idle box (the bounds stay what they were measured
    /// as), rising with oversubscription. It is clamped at 8 because both directions matter — a huge
    /// load average must never make a bound effectively unbounded (a wedged product still has to
    /// fail), and a quiet machine must never scale a bound BELOW its idle value, which is the value
    /// the baseline runs measured.
    fn saturation_factor() -> f64 {
        let cores = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1) as f64;
        let load = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|raw| raw.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0);
        (1.0 + load / cores).clamp(1.0, 8.0)
    }

    /// Inflate a wall-clock UPPER bound by this machine's [`saturation_factor`].
    ///
    /// Callers pass the IDLE-machine value — the one that passed on an unloaded runner — so this
    /// can only ever loosen a bound, never tighten it. That is deliberate: a tighter bound is how a
    /// correct build gets failed on a busy machine, which is the bug this helper fixes.
    ///
    /// Do NOT wrap a LOWER bound in this. Load only makes an elapsed time LARGER, so load cannot
    /// violate a floor; scaling one would demand more time and could itself false-red. The
    /// `elapsed >= 40 ms` band in the cold-start test is exactly that floor and stays unscaled.
    fn scaled(base: Duration) -> Duration {
        base.mul_f64(saturation_factor())
    }

    /// How the spawn log reads, so a failure can say whether the child ever started at all. A log
    /// that was never written is a different defect from one that was written and still failed to
    /// parse a reply.
    fn spawn_log_report(spawn_log: &Path) -> String {
        match std::fs::read_to_string(spawn_log) {
            Ok(text) => format!("{} spawn line(s)", text.lines().count()),
            Err(_) => "not written (child never spawned)".to_string(),
        }
    }

    /// #279: `LibraryTransport::judge` returns `None` on many FAST paths — a missing provision, a
    /// spawn error, a write/read error, malformed JSON, an id mismatch, or a JSON-RPC `error` — not
    /// only at the deadline. The message must separate them: only a genuine deadline expiry names
    /// the CEILING (the #275 contract); a fast `None` must never claim one, or a 6 s spawn/parse
    /// failure reads as a 120 s hang.
    fn failure_explanation(
        elapsed: Duration,
        ceiling_ms: u64,
        spawn_log: &Path,
        cause: Option<&str>,
    ) -> String {
        let spawns = spawn_log_report(spawn_log);
        // #279 follow-up: a `None` from the spawn path names the `io::Error` that produced it
        // instead of leaving the cause to be inferred from the elapsed time.
        let cause = cause
            .map(|cause| format!("; last spawn failure: {cause}"))
            .unwrap_or_default();
        let elapsed_ms = elapsed.as_millis();
        if elapsed >= Duration::from_millis(ceiling_ms) {
            format!(
                "the fake child did not answer within the {ceiling_ms} ms CEILING \
                 (elapsed {elapsed_ms} ms, spawn log: {spawns}{cause})"
            )
        } else {
            format!(
                "the fake child failed on the spawn/parse path after {elapsed_ms} ms \
                 (spawn log: {spawns}{cause}); a fast None is not a deadline expiry"
            )
        }
    }

    /// Assert a verdict arrived, panicking with [`failure_explanation`] when it did not.
    fn require_verdict(
        verdict: Option<BTreeMap<String, f64>>,
        elapsed: Duration,
        ceiling_ms: u64,
        spawn_log: &Path,
        cause: Option<&str>,
    ) -> BTreeMap<String, f64> {
        verdict.unwrap_or_else(|| {
            panic!(
                "{}",
                failure_explanation(elapsed, ceiling_ms, spawn_log, cause)
            )
        })
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jack-judge-child-{pid}-{tag}-{n}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Scratch under the **worktree**, never `/tmp` (#735 operational constraint).
    ///
    /// `env!("CARGO_TARGET_TMPDIR")` is only defined for `tests/` integration binaries, not for a
    /// unit test compiled into `src/`, so this anchors on the crate directory instead and uses a
    /// `target/`-named subdirectory — which the repo's `target/` ignore rule already covers
    /// (`git check-ignore crates/jack-dynmem/target/x` matches). Cargo's own target dir is the
    /// workspace-root `target/`, not this crate-level one, so nothing collides.
    fn scratch_dir(tag: &str) -> PathBuf {
        let pid = std::process::id();
        let n = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("jack-judge-scratch")
            .join(format!("{pid}-{tag}-{n}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// #681: the managed config is REWRITTEN on every spawn, so "readable but not writable" is a
    /// judge that never answers. The probe must detect that without writing a byte, and the reason
    /// must name the file — this is the field report's `EACCES`, which was found only by reading
    /// this spawn path in the source.
    #[cfg(unix)]
    #[test]
    fn an_unwritable_managed_config_is_detected_without_writing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("unwritable");
        let config = dir.join("managed.json");
        std::fs::write(&config, "{\"mode\":\"one_token\"}").unwrap();

        // Writable: the probe passes, and it leaves the file byte-identical.
        managed_config_writable(&config).expect("a writable managed config probes clean");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "{\"mode\":\"one_token\"}",
            "the probe must not alter a byte"
        );

        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o444)).unwrap();
        if managed_config_writable(&config).is_ok() {
            // CI's `test` job runs as root, where a mode bit denies nothing (the same guard
            // `orchestrate.rs` names). Assert the reason's shape rather than skipping silently.
            eprintln!("this process can write a 0444 file (root); asserting the reason only");
            let reason =
                managed_config_write_reason(&config, &std::io::Error::from_raw_os_error(13));
            assert!(reason.contains(&config.display().to_string()));
        } else {
            let err = managed_config_writable(&config).unwrap_err();
            let reason = managed_config_write_reason(&config, &err);
            assert!(
                reason.contains(&config.display().to_string()),
                "the reason names the FILE: {reason}"
            );
            assert!(
                reason.contains("not writable")
                    && reason.contains(jack_config::JUDGE_MANAGED_CONFIG_KEYS[0]),
                "the reason names the cause and the knob that fixes it: {reason}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            "{\"mode\":\"one_token\"}",
            "even a denied probe leaves the file intact"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Install `body` at `path` as an executable without ever holding a write fd for the inode
    /// this process execs (#300 / #166). Writing `path` in place leaves a window where a
    /// concurrent `fork()` inherits the write fd, and the child's `execve` then fails with
    /// ETXTBSY ("Text file busy"). The write runs in a short-lived `sh` child (stage, chmod,
    /// rename) that has exited before this returns; see `sage_wipe_empties.rs::write_executable`
    /// for the measurements behind this shape.
    fn write_executable(path: &Path, body: &str) -> PathBuf {
        let staging = path.with_extension("tmp-install");
        // Paths and body travel as positional args, never interpolated into the script.
        let status = Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(path)
            .status()
            .expect("install judge child");
        assert!(
            status.success(),
            "the judge-child installer failed: {status}"
        );
        path.to_path_buf()
    }

    fn child_script(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("judge-child.sh");
        write_executable(&path, &format!("#!/bin/sh\n{body}\n"))
    }

    /// A fake child that answers one verdict per request, echoing the request id. Responses go
    /// through `/bin/echo` (an external process flushes on exit) rather than a shell builtin, whose
    /// stdout buffer could hold a short line in a long-running loop.
    fn answering_child(dir: &Path, spawn_log: &Path) -> PathBuf {
        let body = r#"/bin/echo spawn >> '__SPAWNS__'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#
            .replace("__SPAWNS__", &spawn_log.display().to_string());
        child_script(dir, &body)
    }

    fn provision(dir: &Path, child: &Path, manifest: Option<&str>) -> JudgeProvision {
        let manifest = manifest.map(|body| {
            let path = dir.join("manifest.json");
            std::fs::write(&path, body).unwrap();
            path
        });
        JudgeProvision {
            child: Some(child.to_path_buf()),
            managed_config: Some(dir.join("managed.json")),
            manifest,
        }
    }

    /// #272: the install layout is `<prefix>/bin/jack-hunch` + `<prefix>/etc/jack/
    /// judge-managed.json`, beside the running binary. The defaults are adopted ONLY when the files
    /// exist — a tree with no bundled judge must keep the HTTP path rather than name a phantom.
    #[test]
    fn exe_relative_defaults_are_adopted_only_when_the_files_exist() {
        let dir = temp_dir("exe-defaults");
        let bin = dir.join("bin");
        let etc = dir.join("etc/jack");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&etc).unwrap();

        let bare = JudgeProvision::default().with_exe_defaults(&bin);
        assert_eq!(
            bare,
            JudgeProvision::default(),
            "nothing installed ⇒ nothing named"
        );
        assert!(!bare.is_available());

        std::fs::write(bin.join("jack-hunch"), "#!/bin/sh\n").unwrap();
        std::fs::write(etc.join("judge-managed.json"), "{}\n").unwrap();
        let installed = JudgeProvision::default().with_exe_defaults(&bin);
        assert_eq!(installed.child, Some(bin.join("jack-hunch")));
        let managed = installed
            .managed_config
            .clone()
            .expect("managed config adopted");
        assert!(managed.is_file(), "resolves through `..` to the etc path");
        assert!(installed.is_available());
    }

    #[test]
    fn an_explicit_path_wins_and_a_named_but_absent_path_is_not_available() {
        let dir = temp_dir("explicit-wins");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("jack-hunch"), "#!/bin/sh\n").unwrap();
        std::fs::write(bin.join("other-hunch"), "#!/bin/sh\n").unwrap();
        let explicit = JudgeProvision {
            child: Some(bin.join("other-hunch")),
            ..JudgeProvision::default()
        }
        .with_exe_defaults(&bin);
        assert_eq!(
            explicit.child,
            Some(bin.join("other-hunch")),
            "a path the environment named is never replaced by a default"
        );

        let dangling = JudgeProvision {
            child: Some(bin.join("absent-jack-hunch")),
            managed_config: Some(bin.join("absent.json")),
            manifest: None,
        };
        assert!(
            !dangling.is_available(),
            "a path string is not a file in the prefix"
        );
    }

    /// The tests that exercise the spawn's environment are serialized: the process environment is
    /// global, and two of them set/restore the same names.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Run `f` with exactly `vars` applied to the process environment, then restore every value.
    /// The whole window is under [`ENV_LOCK`], so a peer test never observes a half-set env.
    fn with_env<T>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let saved: Vec<(String, Option<String>)> = vars
            .iter()
            .map(|(key, _)| ((*key).to_string(), std::env::var(*key).ok()))
            .collect();
        for (key, value) in vars {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let result = f();
        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(&key, value),
                None => std::env::remove_var(&key),
            }
        }
        result
    }

    /// A pure lookup over a fixed pair list, so an environment can be described without touching
    /// the process environment.
    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|pair| pair.0 == key)
                .map(|pair| pair.1.to_string())
        }
    }

    fn cfg() -> JudgeConfig {
        JudgeConfig {
            url: DEFAULT_JUDGE_URL.to_string(),
            model: Some("session-main".to_string()),
            api_key: None,
            mode: JudgeMode::Library,
            mode_explicit: true,
            configured: true,
            main_route: false,
        }
    }

    fn checks() -> BTreeMap<String, YesNoCheck> {
        let mut checks = BTreeMap::new();
        checks.insert("pin".to_string(), YesNoCheck::new("pin?", "yes", "no"));
        checks.insert(
            "switch".to_string(),
            YesNoCheck::new("switch?", "yes", "no"),
        );
        checks
    }

    /// #455: the captured line IS the request the child is sent — its id, context, checks and
    /// effort come from `request_value`, the same object written to the child's stdin, so the
    /// recorded request cannot drift from what the judge sees. This is the shape the bundled-Hunch
    /// bump replay consumes.
    #[test]
    fn the_capture_record_is_the_json_rpc_request_payload() {
        let request = request_value(
            7,
            &json!({"turn": "build the table"}),
            &checks(),
            Some(Effort::High),
        );
        let params = request["params"].as_object().expect("judge params");
        let record = crate::judge_capture::request_record(Some(7), params);
        assert_eq!(record["id"], 7);
        assert_eq!(record["context"]["turn"], "build the table");
        assert_eq!(record["checks"]["pin"]["question"], "pin?");
        assert_eq!(record["effort"], "high", "only fields actually sent");

        let dir = temp_dir("capture-record");
        let path = dir.join("cap.jsonl");
        crate::judge_capture::append(Some(&path), &record);
        // `append` hands the record to the capture writer thread (#566), so wait for it to land
        // rather than racing it.
        crate::judge_capture::flush();
        let text = std::fs::read_to_string(&path).unwrap();
        let line: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(line["id"], 7, "one JSON object per line: {text:?}");
        assert_eq!(line["context"]["turn"], "build the table");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_child_stays_warm_and_reaches_the_live_judge() {
        let dir = temp_dir("happy");
        let spawn_log = dir.join("spawns");
        let child = answering_child(&dir, &spawn_log);
        let manifest = r#"{"ref":"judge-v9.9.9","fallback_ref":"judge-offline"}"#;
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, Some(manifest)));

        let context = json!({"turn": "build the table"});
        let started = std::time::Instant::now();
        let verdict = transport.judge(&context, &checks(), Some(Effort::High), ANSWER_CEILING_MS);
        let cause = transport.spawn_failure();
        let verdict = require_verdict(
            verdict,
            started.elapsed(),
            ANSWER_CEILING_MS,
            &spawn_log,
            cause.as_deref(),
        );
        assert_eq!(verdict["pin"], 0.9);
        assert_eq!(verdict["switch"], 0.1);
        // A second call reuses the warm child: one spawn, not two.
        let again = transport.judge(
            &json!({"turn": "again"}),
            &checks(),
            None,
            ANSWER_CEILING_MS,
        );
        assert!(again.is_some());
        let spawns = std::fs::read_to_string(&spawn_log).unwrap();
        assert_eq!(
            spawns.lines().count(),
            1,
            "one child per transport, kept warm"
        );

        // The managed config carries the session's model and the provisioned ref — never env-only.
        let managed = std::fs::read_to_string(dir.join("managed.json")).unwrap();
        let managed: Value = serde_json::from_str(&managed).unwrap();
        assert_eq!(managed["model"], "session-main");
        assert_eq!(managed["ref"], "judge-v9.9.9");

        // The same transport answers the tier's own checks through the live judge.
        let judge = HttpThreadJudge::new(transport);
        let mut state = ThreadState::new(true);
        let update = state.observe_turn("t1", "build the table", &judge);
        assert!(matches!(update, ThreadUpdate::Pinned { .. }), "{update:?}");
        assert_eq!(state.pins().len(), 1);

        drop(judge);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #443 — the issue's own acceptance test: **a session holds exactly one Hunch child**, however
    /// many judge sites hold a handle to it.
    ///
    /// The defect was one transport per call site, hence one child each (measured: up to three per
    /// session, seven on a three-lane laptop). The regression this guards is subtle: sharing the
    /// `Arc` is not enough if `LibraryTransport` keeps its child in an `Option` field owned by the
    /// handle — the clone would carry a *copy of the handle slot* and respawn. So the test drives
    /// the transport through the shapes the real session uses (a raw clone, a `SessionJudge`
    /// transport clone, and a `HttpThreadJudge` over the same) and counts the child's own spawn log.
    #[test]
    fn a_session_holds_exactly_one_child_across_every_judge_site() {
        let dir = temp_dir("one-child");
        let spawn_log = dir.join("spawns");
        let child = answering_child(&dir, &spawn_log);
        let shared: Arc<dyn JudgeTransport> = Arc::new(
            LibraryTransport::new(cfg(), provision(&dir, &child, None))
                .with_session_model(Some("session-main")),
        );

        // The five sites of #443 all take a cloned handle to the ONE transport: the sufficiency judge and
        // auto-dispatch take the raw transport, the report-back gate and the deferred path take the
        // same, and the thread judge wraps it.
        let sufficiency = Arc::clone(&shared);
        let dispatch = Arc::clone(&shared);
        let report_back = Arc::clone(&shared);
        let deferred = Arc::clone(&shared);
        let thread = HttpThreadJudge::over(Arc::clone(&shared));

        let context = json!({"turn": "build the table"});
        for site in [&sufficiency, &dispatch, &report_back, &deferred] {
            let verdict = site.judge(&context, &checks(), None, ANSWER_CEILING_MS);
            assert!(verdict.is_some(), "every site must reach the shared child");
        }
        // The thread judge speaks the same child through `HttpThreadJudge::over`.
        let mut state = ThreadState::new(true);
        let update = state.observe_turn("t1", "build the table", &thread);
        assert!(matches!(update, ThreadUpdate::Pinned { .. }), "{update:?}");

        // THE ASSERTION: six calls across five sites, ONE spawn.
        let spawns = std::fs::read_to_string(&spawn_log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(
            spawns, 1,
            "a session must hold exactly one Hunch child; {spawns} spawned across \
             sufficiency/dispatch/report-back/deferred/thread — each extra spawn is the #443 defect \
             (one child per call site)"
        );

        // Dropping ONE handle must not kill the child the others still use: the child is owned by
        // the shared inner, so a per-handle `Drop` would fail this.
        drop(dispatch);
        drop(deferred);
        let still = sufficiency.judge(
            &json!({"turn": "after a drop"}),
            &checks(),
            None,
            ANSWER_CEILING_MS,
        );
        assert!(
            still.is_some(),
            "a dropped handle must not take the session's child with it"
        );
        let spawns = std::fs::read_to_string(&spawn_log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(spawns, 1, "the surviving handles keep using the same child");

        drop((sufficiency, report_back, thread, shared, still));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #443 (regression, job 152120): a spawn never overwrites the child's judging mode with Jack's
    /// *transport* selection (`http`/`library`). The zipapp turns the managed file's `mode` into
    /// `HUNCH_MODE`, so writing `library` there makes the real bundled child answer nothing. #454
    /// makes the writer own a VALID judging mode: a valid provisioning choice is preserved, and the
    /// invalid `library` is repaired.
    #[test]
    fn a_spawn_never_clobbers_the_child_judging_mode() {
        let dir = temp_dir("mode-file");
        let child = answering_child(&dir, &dir.join("spawns"));
        // What provisioning leaves in this file: the ENDPOINT and the child's Hunch judging mode.
        // The zipapp maps `mode` straight onto `HUNCH_MODE`, so `one_token` here is load-bearing —
        // the real child answers nothing when it is replaced (#443, job 152120).
        std::fs::write(
            dir.join("managed.json"),
            r#"{"base_url":"http://127.0.0.1:1","mode":"one_token"}"#,
        )
        .unwrap();
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        // One judgement is enough to spawn, and the spawn rewrites the managed config.
        let verdict = transport.judge(&json!({"turn": "x"}), &checks(), None, ANSWER_CEILING_MS);
        assert!(
            verdict.is_some(),
            "the shared lesson: the child must answer"
        );
        let managed: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("managed.json")).unwrap())
                .unwrap();
        assert_eq!(
            managed["mode"], JUDGE_CHILD_MODE,
            "a valid judging mode survives the spawn; Jack's transport mode (`library`) shares the \
             name but not the meaning and never reaches this key"
        );
        assert_eq!(
            managed["base_url"], "http://127.0.0.1:1",
            "the endpoint provisioning wrote is likewise untouched"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454 primary fix: a managed config that names no mode still gets an EXPLICIT, VALID one, so
    /// Hunch never falls back to an inherited `HUNCH_MODE`. Proven on the file the spawn rewrote.
    #[test]
    fn a_managed_config_without_a_mode_gets_an_explicit_one() {
        let dir = temp_dir("mode-absent");
        let child = answering_child(&dir, &dir.join("spawns"));
        std::fs::write(
            dir.join("managed.json"),
            r#"{"base_url":"http://127.0.0.1:1"}"#,
        )
        .unwrap();
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        assert!(transport
            .judge(&json!({"turn": "x"}), &checks(), None, ANSWER_CEILING_MS)
            .is_some());
        let managed: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("managed.json")).unwrap())
                .unwrap();
        assert_eq!(
            managed["mode"], JUDGE_CHILD_MODE,
            "the config must name an explicit judging mode (#454)"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454 primary fix: the invalid transport word `library` in the managed file (the #443 trap)
    /// is repaired to a valid judging mode before the child ever reads it.
    #[test]
    fn the_invalid_library_mode_is_repaired() {
        let dir = temp_dir("mode-library");
        let child = answering_child(&dir, &dir.join("spawns"));
        std::fs::write(
            dir.join("managed.json"),
            r#"{"base_url":"http://127.0.0.1:1","mode":"library"}"#,
        )
        .unwrap();
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        assert!(transport
            .judge(&json!({"turn": "x"}), &checks(), None, ANSWER_CEILING_MS)
            .is_some());
        let managed: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("managed.json")).unwrap())
                .unwrap();
        assert_eq!(
            managed["mode"], JUDGE_CHILD_MODE,
            "`library` is not a judging mode: it must be replaced, not carried (#454)"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454 startup smoke, success arm: one real round-trip through the child reports Available and
    /// logs the verdict on Jack's sink.
    #[test]
    fn the_startup_smoke_reports_an_answering_child_as_available() {
        let dir = temp_dir("smoke-ok");
        let sink = dir.join("debug.log");
        // The smoke asks check id `smoke`; answer that id (the shared helper answers pin/switch).
        let child = child_script(
            &dir,
            r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"smoke\":{\"p_yes\":0.9}}}}"
done"#,
        );
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let health = crate::thread_judge::startup_smoke(&transport, Some(&sink), ANSWER_CEILING_MS);
        assert_eq!(
            health,
            crate::thread_judge::JudgeHealth::Available,
            "the smoke asks one known yes/no and the child answers it"
        );
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("startup smoke: judge AVAILABLE"),
            "a successful smoke is legible on Jack's sink: {log}"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454 startup smoke, failure arm: a dead child must be reported UNAVAILABLE **loudly** on
    /// Jack's own sink — never a silent fail-open. The child's own stderr is nulled, so the sink is
    /// the only witness the smoke can leave.
    #[test]
    fn the_startup_smoke_reports_a_dead_child_as_unavailable_and_loud() {
        let dir = temp_dir("smoke-dead");
        let sink = dir.join("debug.log");
        // It spawns, then exits without answering: the transport's read sees EOF.
        let child = child_script(&dir, "exit 0");
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let health = crate::thread_judge::startup_smoke(&transport, Some(&sink), ANSWER_CEILING_MS);
        match &health {
            crate::thread_judge::JudgeHealth::Unavailable(reason) => {
                assert!(!reason.is_empty(), "the verdict carries its reason")
            }
            other => panic!("a dead child must report Unavailable, got {other:?}"),
        }
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("STARTUP SMOKE FAILED"),
            "the failure must be LOUD, not silent: {log}"
        );
        assert!(
            log.contains("UNAVAILABLE"),
            "the line must name the judge unavailable: {log}"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454: a `jack-local` deployment exports `HUNCH_MODE=library` for its OWN Hunch use. The
    /// parent's value must not leak into Jack's judge child: the spawn scrubs it, and the child
    /// answers on its own (managed-config / default) mode. Asserted on what the CHILD observed,
    /// not on a constant.
    #[test]
    fn a_parent_hunch_mode_never_reaches_the_judge_child() {
        let dir = temp_dir("foreign-mode");
        let seen = dir.join("child-mode");
        let body = r#"printf '%s' "${HUNCH_MODE-unset}" > '__SEEN__'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#
            .replace("__SEEN__", &seen.display().to_string());
        let child = child_script(&dir, &body);

        // Export the foreign value the trap names for the duration of the spawn, then restore.
        // After #454 no Jack code reads `HUNCH_MODE`, so this write cannot steer a peer test.
        let previous = std::env::var_os("HUNCH_MODE");
        std::env::set_var("HUNCH_MODE", "library");
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let verdict = transport.judge(&json!({"turn": "x"}), &checks(), None, ANSWER_CEILING_MS);
        match previous {
            Some(value) => std::env::set_var("HUNCH_MODE", value),
            None => std::env::remove_var("HUNCH_MODE"),
        }
        let observed = std::fs::read_to_string(&seen).unwrap_or_default();
        drop(transport);

        assert!(verdict.is_some(), "the child must still answer");
        assert_eq!(
            observed, "unset",
            "a parent-exported HUNCH_MODE must not leak into the judge child (#454)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #511 precedence at its pure core: Jack's own gateway fills only the names the deployment
    /// left unset. A fresh-install shape (JACK_* only) reaches Hunch; an explicit HUNCH_BACKEND_*
    /// is never overwritten, and a mixed environment fills just the missing half.
    #[test]
    fn jack_backend_fills_only_names_the_deployment_left_unset() {
        // The A/B's before-shape: Jack's names only, no Hunch backend named.
        let fresh = [
            ("JACK_BASE_URL", "http://127.0.0.1:8100/"),
            ("JACK_API_KEY", "jack-key"),
        ];
        assert_eq!(
            inherited_backend_env(env_from(&fresh)),
            vec![
                (HUNCH_BACKEND_URL_ENV, "http://127.0.0.1:8100".to_string()),
                (HUNCH_BACKEND_KEY_ENV, "jack-key".to_string()),
            ],
            "a JACK_*-only environment must still name Hunch's backend (#511)"
        );

        // A deployment's explicit value wins: nothing is added over it.
        let explicit = [
            ("HUNCH_BACKEND_URL", "http://deployment:9000"),
            ("HUNCH_BACKEND_KEY", "deployment-key"),
            ("JACK_BASE_URL", "http://jack:8100"),
            ("JACK_API_KEY", "jack-key"),
        ];
        assert!(
            inherited_backend_env(env_from(&explicit)).is_empty(),
            "an explicit HUNCH_BACKEND_* must never be overwritten (#511)"
        );

        // Mixed: the missing half is filled, the named half is left alone.
        let mixed = [
            ("HUNCH_BACKEND_URL", "http://deployment:9000"),
            ("JACK_BASE_URL", "http://jack:8100"),
            ("JACK_API_KEY", "jack-key"),
        ];
        assert_eq!(
            inherited_backend_env(env_from(&mixed)),
            vec![(HUNCH_BACKEND_KEY_ENV, "jack-key".to_string())],
            "only the unset name is mapped"
        );

        // Blank is absent, the same rule every Jack env chain follows.
        let blank = [
            ("HUNCH_BACKEND_URL", "   "),
            ("JACK_BASE_URL", "http://jack:8100"),
        ];
        assert_eq!(
            inherited_backend_env(env_from(&blank)),
            vec![(HUNCH_BACKEND_URL_ENV, "http://jack:8100".to_string())],
            "a blank HUNCH_BACKEND_URL is not a deployment value"
        );
    }

    /// #562 piece B, the load-bearing property as #802 narrowed it: with `JACK_JUDGE_PROVIDER_AUTO`
    /// **off** on a backend that is not known to reason, the child's environment vector is exactly
    /// the #511 one — no fragment, nothing extra. With the flag on *and* a measured probe, the
    /// fragments appear; with the flag on and no measurement, the inert state still adds nothing.
    ///
    /// The exception #802 introduced is asserted separately
    /// ([`a_flag_off_reasoning_backend_still_gets_the_off_switch`]): a reasoning backend takes the
    /// off-switch whether or not the flag is on, so "flag off ⇒ nothing" alone would now be a lie.
    #[test]
    fn the_provider_selection_adds_nothing_when_the_flag_is_off() {
        use crate::judge_provider::{choose_provider, ChatUrlShape, ProviderProbe, Provision};

        /// The measured facts for the row this test exercises. Declared here (not borrowed from the
        /// provider module's private test helper) because the seam is a *trait*: any implementor is
        /// valid, and that is exactly what the probe cache will be.
        struct Probe {
            logprobs: bool,
            constraint_honoured: bool,
        }
        impl ProviderProbe for Probe {
            fn logprobs(&self) -> bool {
                self.logprobs
            }
            fn constraint_honoured(&self) -> bool {
                self.constraint_honoured
            }
            fn thinks_only(&self) -> bool {
                false
            }
            fn max_top_logprobs(&self) -> Option<u8> {
                None
            }
            fn chat_url_shape(&self) -> ChatUrlShape {
                ChatUrlShape::OpenAiCompatible
            }
        }

        // A fresh-install shape: Jack's own names only, so #511 fills both Hunch names.
        let fresh = [
            ("JACK_BASE_URL", "https://openrouter.ai/api/v1"),
            ("JACK_API_KEY", "sk-or-test"),
            ("JACK_MODEL", "google/gemma-4-31b"),
        ];
        let get = env_from(&fresh);

        // The baseline: the pre-#562 vector, and the flag-off vector must equal it exactly.
        let reference = inherited_backend_env(env_from(&fresh));
        let disabled = crate::judge_provider::ProviderChoice::Disabled;
        assert_eq!(
            child_env(env_from(&fresh), &disabled, None),
            reference,
            "flag off must leave the environment vector byte-identical (#562)"
        );

        // Nothing measured is likewise inert: a mode decided from ignorance would pick `sample`.
        let unmeasured = choose_provider(Provision::OpenRouter, None);
        assert_eq!(child_env(env_from(&fresh), &unmeasured, None), reference);

        // Flag on with a measured OpenRouter probe: row (c) — constraint ignored but logprobs
        // arrive — so the fragments (`constrained=false`, the require_parameters/reasoning-off body)
        // appear on top of the #511 names, which must all survive.
        let measured = choose_provider(
            Provision::OpenRouter,
            Some(&Probe {
                logprobs: true,
                constraint_honoured: false,
            }),
        );
        let with_fragments = child_env(get, &measured, None);
        assert!(
            with_fragments.len() > reference.len(),
            "row (c) must add its fragments: {with_fragments:?}"
        );
        for (name, value) in &reference {
            assert!(
                with_fragments.iter().any(|(n, v)| n == name && v == value),
                "the #511 mapping {name}={value} survives the provider fragments"
            );
        }
        // And the fragments themselves are Hunch's provider keys, never a mode.
        assert!(
            with_fragments
                .iter()
                .any(|(name, value)| *name == "HUNCH_CONSTRAINED" && value == "false"),
            "row (c) sets constrained=false: {with_fragments:?}"
        );
        assert!(
            with_fragments.iter().all(|(name, _)| *name != "HUNCH_MODE"),
            "the provider selection never sets Hunch's judging mode (#454)"
        );
    }

    /// #802: with the flag off, a reasoning backend still gets the off-switch — the defect this
    /// closes is a one-token verdict spending its whole budget thinking and returning EMPTY content,
    /// which is just as true with the flag off as on.
    #[test]
    fn a_flag_off_reasoning_backend_still_gets_the_off_switch() {
        let env_pairs = [
            ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
            ("JACK_API_KEY", "sk-local"),
            ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
        ];
        let disabled = crate::judge_provider::ProviderChoice::Disabled;
        let env = child_env(env_from(&env_pairs), &disabled, None);

        let body = env
            .iter()
            .find(|(name, _)| *name == "HUNCH_EXTRA_BODY")
            .map(|(_, value)| value.as_str());
        assert_eq!(
            body,
            Some(r#"{"chat_template_kwargs":{"enable_thinking":false}}"#),
            "the measured off-switch reaches the child on a reasoning backend: {env:?}"
        );
        // It is added, not swapped in: the #511 names must all still be there.
        for (name, value) in inherited_backend_env(env_from(&env_pairs)) {
            assert!(
                env.iter().any(|(n, v)| *n == name && *v == value),
                "the #511 mapping {name}={value} survives the off-switch"
            );
        }
        // And nothing else from the flag's own vocabulary appears.
        assert!(
            env.iter()
                .all(|(name, _)| *name != "HUNCH_CONSTRAINED" && *name != "HUNCH_CHAT_URL"),
            "the flag-off vector is the off-switch, not the decision table: {env:?}"
        );
    }

    /// #802: with the flag off and a backend that is NOT known to reason, the vector is exactly
    /// today's — the fallback must not touch an ordinary local model.
    #[test]
    fn an_unknown_flag_off_backend_is_unchanged() {
        let env_pairs = [
            ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
            ("JACK_API_KEY", "sk-local"),
            ("JACK_JUDGE_MODEL", "llama-3.3-70b"),
        ];
        let disabled = crate::judge_provider::ProviderChoice::Disabled;
        assert_eq!(
            child_env(env_from(&env_pairs), &disabled, None),
            inherited_backend_env(env_from(&env_pairs)),
            "an ordinary model keeps today's vector byte-for-byte"
        );
    }

    /// #802: the off-switch is inert for shapes with no chat template — Gemini and the Messages API
    /// carry an empty body, so a reasoning model there must not gain one.
    #[test]
    fn a_flag_off_gemini_or_messages_backend_gets_no_off_switch() {
        let disabled = crate::judge_provider::ProviderChoice::Disabled;
        for base in [
            "https://generativelanguage.googleapis.com/v1beta",
            "https://api.anthropic.com/v1",
        ] {
            let env_pairs = [
                ("JACK_BASE_URL", base),
                ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
            ];
            let env = child_env(env_from(&env_pairs), &disabled, None);
            assert!(
                env.iter().all(|(name, _)| *name != "HUNCH_EXTRA_BODY"),
                "{base} has no chat template, so no fragment: {env:?}"
            );
        }
    }

    /// #679: the deployment's own inherited `HUNCH_EXTRA_BODY` is never shadowed — the fallback
    /// adds one only when there is none.
    #[test]
    fn an_inherited_extra_body_survives_the_fallback() {
        let env_pairs = [
            ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
            ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
            ("HUNCH_EXTRA_BODY", r#"{"top_k":5}"#),
        ];
        let disabled = crate::judge_provider::ProviderChoice::Disabled;
        let env = child_env(env_from(&env_pairs), &disabled, None);
        assert!(
            env.iter().all(|(name, _)| *name != "HUNCH_EXTRA_BODY"),
            "the inherited value is applied by Command::env, so ours must not shadow it: {env:?}"
        );
    }

    /// #511 primary fix, at the spawn: a fresh-install-shaped environment (`JACK_*` only, no
    /// `HUNCH_BACKEND_*`, managed config with no endpoint) still yields a **smoke verdict**.
    /// The fake child is the A/B's discriminator: with no `HUNCH_BACKEND_URL` in its environment it
    /// answers the child's real v2.1.0 failure (`no LLM endpoint` -> no verdict); with the mapping
    /// it answers the smoke check. Before the spawn mapped the names, this was Unavailable.
    #[test]
    fn a_jack_only_environment_yields_a_smoke_verdict() {
        let dir = temp_dir("backend-inherit");
        let seen_url = dir.join("seen-url");
        let seen_key = dir.join("seen-key");
        let body = r#"printf '%s' "${HUNCH_BACKEND_URL-unset}" > '__URL__'
printf '%s' "${HUNCH_BACKEND_KEY-unset}" > '__KEY__'
if [ "${HUNCH_BACKEND_URL-unset}" = unset ]; then
  while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":\"invalid_request\",\"message\":\"no LLM endpoint\"}}"
  done
else
  while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"smoke\":{\"p_yes\":1.0}}}}"
  done
fi"#
            .replace("__URL__", &seen_url.display().to_string())
            .replace("__KEY__", &seen_key.display().to_string());
        let child = child_script(&dir, &body);
        let sink = dir.join("debug.log");

        // The fresh-install shape: the config test writes `{}` and the spawn adds model/mode only;
        // the ONLY endpoint information is Jack's own environment.
        std::fs::write(dir.join("managed.json"), "{}\n").unwrap();
        let health = with_env(
            &[
                ("JACK_BASE_URL", Some("http://127.0.0.1:8100")),
                ("JACK_API_KEY", Some("jack-key")),
                ("HUNCH_BACKEND_URL", None),
                ("HUNCH_BACKEND_KEY", None),
            ],
            || {
                let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
                let health =
                    crate::thread_judge::startup_smoke(&transport, Some(&sink), ANSWER_CEILING_MS);
                drop(transport);
                health
            },
        );

        assert_eq!(
            health,
            crate::thread_judge::JudgeHealth::Available,
            "a JACK_*-only environment must reach a smoke verdict (#511); the pre-fix child \
             answers `no LLM endpoint`"
        );
        assert_eq!(
            std::fs::read_to_string(&seen_url).unwrap_or_default(),
            "http://127.0.0.1:8100",
            "the child inherited Jack's endpoint as HUNCH_BACKEND_URL"
        );
        assert_eq!(
            std::fs::read_to_string(&seen_key).unwrap_or_default(),
            "jack-key",
            "the child inherited Jack's key as HUNCH_BACKEND_KEY"
        );
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("startup smoke: judge AVAILABLE"),
            "the smoke verdict must be legible on Jack's sink: {log}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #511 precedence at the spawn: an explicit deployment `HUNCH_BACKEND_*` is passed to the
    /// child unchanged, even though Jack's own `JACK_BASE_URL`/`JACK_API_KEY` are set differently.
    #[test]
    fn an_explicit_hunch_backend_is_not_overwritten_by_jacks_own() {
        let dir = temp_dir("backend-explicit");
        let seen_url = dir.join("seen-url");
        let seen_key = dir.join("seen-key");
        let body = r#"printf '%s' "${HUNCH_BACKEND_URL-unset}" > '__URL__'
printf '%s' "${HUNCH_BACKEND_KEY-unset}" > '__KEY__'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"smoke\":{\"p_yes\":0.9}}}}"
done"#
            .replace("__URL__", &seen_url.display().to_string())
            .replace("__KEY__", &seen_key.display().to_string());
        let child = child_script(&dir, &body);

        std::fs::write(dir.join("managed.json"), "{}\n").unwrap();
        let verdict = with_env(
            &[
                ("HUNCH_BACKEND_URL", Some("http://deployment:9000")),
                ("HUNCH_BACKEND_KEY", Some("deployment-key")),
                ("JACK_BASE_URL", Some("http://jack:8100")),
                ("JACK_API_KEY", Some("jack-key")),
            ],
            || {
                let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
                let verdict = transport.judge(
                    &json!({"turn": "precedence"}),
                    &checks(),
                    None,
                    ANSWER_CEILING_MS,
                );
                drop(transport);
                verdict
            },
        );
        assert!(verdict.is_some(), "the child must answer");
        assert_eq!(
            std::fs::read_to_string(&seen_url).unwrap_or_default(),
            "http://deployment:9000",
            "the deployment's HUNCH_BACKEND_URL wins over JACK_BASE_URL (#511)"
        );
        assert_eq!(
            std::fs::read_to_string(&seen_key).unwrap_or_default(),
            "deployment-key",
            "the deployment's HUNCH_BACKEND_KEY wins over JACK_API_KEY (#511)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #275 control: the defect was a fixed 5 s budget, so the control must exceed it and still
    /// answer. A revert of `ANSWER_CEILING_MS` to the old budget makes this case `None` and reds
    /// here, on the ceiling assertion — not somewhere downstream.
    #[test]
    fn a_stall_longer_than_the_old_budget_is_absorbed() {
        let dir = temp_dir("stall");
        let child = child_script(
            &dir,
            r#"while IFS= read -r line; do
  sleep 6
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#,
        );
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let started = std::time::Instant::now();
        let verdict = transport.judge(&json!({"turn": "slow"}), &checks(), None, ANSWER_CEILING_MS);
        assert!(
            verdict.is_some(),
            "a 6 s stall is inside the {ANSWER_CEILING_MS} ms CEILING, not a failure"
        );
        assert!(
            started.elapsed() >= Duration::from_secs(6),
            "the stall was actually taken, not skipped"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Spawns the child has recorded so far, **settled** — the same race [`DEATH_DRAIN_POLLS`]
    /// exists for, one layer out (#709).
    ///
    /// The child writes its spawn line with `/bin/echo` as its first statement, but the parent does
    /// not wait for the child to get that far: a cold-budget test can time the start out while the
    /// child is still between `execve` and `echo`, and a single read then counts 0 spawns for a
    /// child that was in fact spawned. `p7090` reddened both cold tests on `left: 0, right: 1`.
    ///
    /// Poll to two consecutive equal readings, as the drain does: a normal child settles in one or
    /// two polls and a child that never writes costs the full window rather than answering early.
    /// The cap is what keeps this a settling wait and not a "the assertion will come good" stretch:
    /// a child that genuinely never spawns still reports 0 after it.
    fn spawn_count(spawn_log: &Path) -> usize {
        let mut previous = usize::MAX;
        for _ in 0..DEATH_DRAIN_POLLS {
            let count = std::fs::read_to_string(spawn_log)
                .unwrap_or_default()
                .lines()
                .count();
            if count == previous {
                return count;
            }
            previous = count;
            std::thread::sleep(DEATH_DRAIN_POLL);
        }
        previous
    }

    #[test]
    fn a_timeout_is_fail_open_and_drops_the_child() {
        let dir = temp_dir("timeout");
        let spawn_log = dir.join("spawns");
        // First request answers immediately, so the child is WARM; later requests sleep past the
        // 100 ms judgement budget. This is the #514 shape: a warm judgement times out.
        let body = r#"/bin/echo spawn >> '__SPAWNS__'
first=1
while IFS= read -r line; do
  if [ "$first" = 1 ]; then
    first=0
  else
    sleep 2
  fi
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#
            .replace("__SPAWNS__", &spawn_log.display().to_string());
        let child = child_script(&dir, &body);
        let transport =
            LibraryTransport::new(cfg(), provision(&dir, &child, None)).with_spawn_timeout_ms(2000);
        // Warm the child: a generous budget and an immediate first answer.
        assert!(
            transport
                .judge(&json!({}), &checks(), None, 5_000)
                .is_some(),
            "the first request warms the child"
        );
        assert_eq!(spawn_count(&spawn_log), 1);

        // #514: a warm timeout KEEPS the child (a slow model is not a desync).
        let started = std::time::Instant::now();
        let verdict = transport.judge(&json!({}), &checks(), None, 100);
        let elapsed = started.elapsed();
        assert!(verdict.is_none());
        assert!(elapsed < Duration::from_millis(1_500));
        assert_eq!(
            spawn_count(&spawn_log),
            1,
            "one timeout must not evict the child (#514)"
        );
        // #279: a genuine deadline expiry still names the CEILING through the same helper.
        let cause = transport.spawn_failure();
        assert!(
            cause.is_none(),
            "a warm timeout is not a spawn failure: {cause:?}"
        );
        let message = failure_explanation(elapsed, 100, &spawn_log, cause.as_deref());
        assert!(
            message.contains("CEILING"),
            "a real timeout must name the ceiling: {message}"
        );

        // #514: the second consecutive timeout drops the wedged child, and the call after that
        // spawns a fresh one — the streak is bounded so a wedged child cannot accumulate requests.
        assert!(transport.judge(&json!({}), &checks(), None, 100).is_none());
        assert_eq!(
            spawn_count(&spawn_log),
            1,
            "the wedged child is dropped, not respawned inside the same call"
        );
        assert!(
            transport
                .judge(&json!({}), &checks(), None, 5_000)
                .is_some(),
            "the call after a wedged child spawns a fresh one, which answers"
        );
        assert_eq!(
            spawn_count(&spawn_log),
            2,
            "the call after a wedged child respawns once"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #514 primary: one slow judgement must not make every later call pay a cold child start.
    /// The child is slow ONLY on its first request; the call times out, but the child is kept, so
    /// the next call answers from the SAME child (one spawn) instead of spawning cold inside its
    /// judgement budget. The late first reply is matched away by its id, not mistaken for the
    /// second call's.
    ///
    /// #532: the first call's timeout is asserted by the EVENT it records — the cold-start cause
    /// naming the capped budget `min(judgement, spawn)` — not by a tight wall-clock bound. A
    /// throttled runner can overshoot the 100 ms deadline by hundreds of ms while still taking the
    /// cold budget; that is a slow host, not a regression. The elapsed bound is generous and only
    /// exists so a genuine hang fails instead of blocking the suite.
    #[test]
    fn a_slow_judgement_times_out_without_evicting_the_child() {
        let dir = temp_dir("slow-once");
        let spawn_log = dir.join("spawns");
        let body = r#"/bin/echo spawn >> '__SPAWNS__'
first=1
while IFS= read -r line; do
  if [ "$first" = 1 ]; then
    first=0
    sleep 1
  fi
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#
            .replace("__SPAWNS__", &spawn_log.display().to_string());
        let child = child_script(&dir, &body);
        // The cold budget is `min(judgement, spawn)`; 2 s of spawn budget comfortably covers this
        // child's 1 s first answer once the caller gives it room.
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_spawn_timeout_ms(2_000);

        // First call: a 100 ms judgement budget caps the cold window, so it times out before the
        // child's 1 s first answer. The recorded cold-start cause is the EVENT that proves the
        // budget taken was `min(judgement 100, spawn 2000)` — not the child's 1 s — and it is
        // immune to a loaded runner overshooting the deadline.
        let started = std::time::Instant::now();
        let first = transport.judge(&json!({"turn": "first"}), &checks(), None, 100);
        let elapsed = started.elapsed();
        assert!(first.is_none(), "the slow child times out, fail-open");
        let cause = transport
            .spawn_failure()
            .expect("a cold timeout must record the cold-start cause the caller reports");
        assert!(
            cause.contains("no first answer within 100 ms")
                && cause.contains("spawn budget 2000 ms")
                && cause.contains("judgement 100 ms"),
            "the timeout is bounded by the cold budget min(judgement, spawn), not the child's \
             1 s: {cause}"
        );
        assert!(
            elapsed < scaled(SLOW_CHILD_HANG_BOUND),
            "a genuine hang must fail here rather than block the suite; the semantic bound is the \
             recorded 100 ms cold budget asserted above: {elapsed:?}"
        );

        // Second call: SAME child. With a 5 s judgement budget its cold window is the 2 s spawn
        // budget; it catches the late first reply (discarded by id), then answers its own request.
        let second = transport.judge(&json!({"turn": "second"}), &checks(), None, 5_000);
        assert!(
            second.is_some(),
            "the child kept after a timeout must answer the next call"
        );
        assert_eq!(
            spawn_count(&spawn_log),
            1,
            "one slow judgement must not evict the warm child and force a cold start (#514)"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #514: a cold start gets its **own** explicit bound, smaller than (and separate from) the
    /// caller's judgement budget, and exceeding it fails LOUDLY. A child that never answers its
    /// first request is cut at the spawn budget even though the caller allowed 5 s of judgement;
    /// the cause names both numbers, and the child is kept (a slow start is not a desync).
    #[test]
    fn a_cold_start_is_bounded_separately_and_fails_loudly() {
        let dir = temp_dir("cold-budget");
        let spawn_log = dir.join("spawns");
        let sink = dir.join("debug.log");
        let body = format!(
            "/bin/echo spawn >> '{}'\nwhile IFS= read -r line; do sleep 60; done",
            spawn_log.display()
        );
        let child = child_script(&dir, &body);
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_spawn_timeout_ms(50)
            .with_debug_sink(Some(sink.clone()));

        let started = std::time::Instant::now();
        let verdict = transport.judge(&json!({}), &checks(), None, 5_000);
        let elapsed = started.elapsed();
        assert!(verdict.is_none());
        assert!(
            elapsed >= Duration::from_millis(40),
            "the cold budget (50 ms) was actually spent: {elapsed:?}"
        );
        // #554: this upper bound is a guard rail, not the discriminator — the `cause` assertions
        // below already prove the 50 ms spawn budget was the one taken, from recorded text that no
        // amount of load can change. So it inflates on a saturated runner, but it is CAPPED at
        // 4 s: the whole point of this bound is to be distinguishable from the 5 s judgement
        // budget the call was given, and an uncapped scaling (up to 8x) would push it past that
        // and let the test pass on the very mistake it exists to catch.
        assert!(
            elapsed < scaled(Duration::from_millis(1_000)).min(Duration::from_millis(4_000)),
            "the cold budget is the spawn bound (50 ms), not the 5 s judgement: {elapsed:?}"
        );

        let cause = transport
            .spawn_failure()
            .expect("a cold-start failure must be recorded, not inferred");
        assert!(cause.contains("cold start"), "{cause}");
        assert!(
            cause.contains("within 50 ms"),
            "names the cold budget: {cause}"
        );
        assert!(cause.contains("spawn budget 50 ms"), "{cause}");
        assert!(cause.contains("judgement 5000 ms"), "{cause}");

        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("cold start: no first answer within 50 ms"),
            "a cold-start failure must be LOUD on the sink: {log}"
        );
        assert!(
            log.contains("child kept"),
            "a slow start is not a desync: the child is kept: {log}"
        );
        assert_eq!(spawn_count(&spawn_log), 1);
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The **measured cold tail** a cold child's first answer must be allowed to finish in (#569).
    ///
    /// `docs/spec/sage/sage-memory-gate.md` §2.2 records 18.6 s for one judge call on a fresh
    /// create+load; the fleet host measured 5.5-7.4 s for a cold child over an unloaded model on
    /// 2026-11-14, against 1.0-1.7 s warm. The largest recorded number is the one that binds, so
    /// this constant is the 18.6 s tail rather than the journal's lower observations.
    const COLD_TAIL_MEASURED_MS: u64 = 18_600;

    /// #569: the **default** cold budget must cover the measured cold tail, and must not be the
    /// bound that cuts the session's first judgement.
    ///
    /// This is the regression the issue measured: the session's first judge call is the startup
    /// smoke ([`crate::STARTUP_SMOKE_TIMEOUT_MS`], 20 s) and the child is cold then, so the
    /// effective window is `min(20_000, DEFAULT_SPAWN_TIMEOUT_MS)`. With the former
    /// `DEFAULT_SPAWN_TIMEOUT_MS = 10_000` that window was 10 s — below the 18.6 s tail the spec
    /// records — so a cold first answer longer than 10 s was reported as a cold-start failure while
    /// the caller had already granted 20 s.
    ///
    /// Asserted from the **constants**, not from a wall clock, on purpose: an 18.6 s sleep in the
    /// suite is exactly the fixed-budget wall-clock race #532/#554 removed, and it would fail on a
    /// saturated runner for the runner's reasons. A constant comparison cannot flake, and it pins
    /// the property that actually broke (a budget smaller than the measured tail).
    ///
    /// Both sides are compile-time constants, so they are read through `black_box`: without it the
    /// assertion folds to a literal `true`/`false` and clippy rightly rejects it as a constant
    /// assertion. The point is to read the value this crate actually ships.
    #[test]
    fn the_default_cold_budget_covers_the_measured_cold_tail() {
        let budget = std::hint::black_box(DEFAULT_SPAWN_TIMEOUT_MS);
        let tail = std::hint::black_box(COLD_TAIL_MEASURED_MS);
        assert!(
            budget >= tail,
            "the cold budget ({budget} ms) is below the measured cold tail ({tail} ms): a cold \
             first answer in the tail is cut and reported as a cold-start failure while the caller \
             still had budget left (#569)"
        );
    }

    /// #569: under the startup-smoke budget the **caller's** budget is the bound, not the cold
    /// budget's default — i.e. `min(smoke, spawn) == smoke`. This is the same defect stated as the
    /// expression [`LibraryTransport::judge`] actually evaluates, so a future shrink of the default
    /// cannot silently become binding again.
    #[test]
    fn the_startup_smoke_budget_is_the_binding_cold_window() {
        let smoke = std::hint::black_box(crate::STARTUP_SMOKE_TIMEOUT_MS);
        let spawn = std::hint::black_box(DEFAULT_SPAWN_TIMEOUT_MS);
        let window = smoke.min(spawn);
        assert_eq!(
            window, smoke,
            "the cold budget ({spawn} ms) undercuts the startup smoke's own budget ({smoke} ms), \
             so the session's FIRST judgement is cut by the cold bound rather than by the caller \
             (#569)"
        );
    }

    /// #735: both cold timers derive from the **one** shared constant, so neither can be raised
    /// alone and leave the effective `min(...)` window behind.
    ///
    /// This is the structural half of the #735 fix. The bug was that
    /// [`crate::STARTUP_SMOKE_TIMEOUT_MS`] and [`DEFAULT_SPAWN_TIMEOUT_MS`] were two independent
    /// 20 s literals: raising one changed nothing because the window is their `min`. Asserting that
    /// each equals [`JUDGE_COLD_WINDOW_MS`] pins the *derivation*, not a number, so a future edit
    /// that reintroduces a literal on either side goes red here.
    ///
    /// Read through `black_box` for the same reason as the tests above: both sides are
    /// compile-time constants, so without it the comparisons fold and clippy rejects them.
    #[test]
    fn both_cold_timers_derive_from_the_one_shared_window() {
        let window = std::hint::black_box(JUDGE_COLD_WINDOW_MS);
        let smoke = std::hint::black_box(crate::STARTUP_SMOKE_TIMEOUT_MS);
        let spawn = std::hint::black_box(DEFAULT_SPAWN_TIMEOUT_MS);
        assert_eq!(
            smoke, window,
            "the startup smoke's budget ({smoke} ms) is not the shared cold window ({window} ms): \
             it has drifted back into a literal, and the effective min(...) window would be the \
             smaller of two numbers again (#735)"
        );
        assert_eq!(
            spawn, window,
            "the child's spawn bound ({spawn} ms) is not the shared cold window ({window} ms): \
             it has drifted back into a literal, and the effective min(...) window would be the \
             smaller of two numbers again (#735)"
        );
    }

    /// #735 regression: a stub judge that answers after **25 s** must pass a COLD start.
    ///
    /// Before the fix both timers were 20 s, so the effective cold window was 20 s and a legitimate
    /// 25 s cold first answer was cut and reported `JudgeUnreachable` — the exact defect #735 filed.
    /// With the shared 60 s window this child's first answer lands inside it and a verdict arrives.
    ///
    /// The 25 s sleep here is the ONE real sleep in these tests, and it is deliberately shorter
    /// than the window under test (25 s < 60 s) and longer than the old bound (25 s > 20 s). The
    /// happy-path budget passed to `judge` is a 120 s CEILING in the module's existing sense (see
    /// [`ANSWER_CEILING_MS`]): a loaded runner DELAYS the answer past 25 s rather than failing it,
    /// because the cold window is 60 s, and the assertion is "a verdict arrived", not an elapsed
    /// bound. That is what keeps it from being a fixed-budget wall-clock race.
    #[test]
    fn a_cold_start_answering_at_twenty_five_seconds_passes() {
        let dir = scratch_dir("cold-25s");
        let spawn_log = dir.join("spawns");
        // The child sleeps 25 s before its first reply, then answers every request normally.
        let body = r#"/bin/echo spawn >> '__SPAWNS__'
first=1
while IFS= read -r line; do
  if [ "$first" = 1 ]; then
    first=0
    sleep 25
  fi
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"results\":{\"pin\":{\"p_yes\":0.9},\"switch\":{\"p_yes\":0.1}}}}"
done"#
            .replace("__SPAWNS__", &spawn_log.display().to_string());
        let child = child_script(&dir, &body);
        // The default transport carries the shared 60 s window; the caller's 120 s ceiling is above
        // it, so the cold window is `min(120_000, 60_000) == 60_000` — past the stub's 25 s.
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let verdict = transport.judge(
            &json!({"turn": "cold-25s"}),
            &checks(),
            None,
            ANSWER_CEILING_MS,
        );
        assert!(
            verdict.is_some(),
            "#735: a cold first answer at 25 s must land inside the cold window; on the pre-fix \
             tree the window was min(20_000, 20_000) == 20_000 and this was None (JudgeUnreachable)"
        );
        // A cold-start timeout would have recorded a cause; a pass must not.
        assert!(
            transport.spawn_failure().is_none(),
            "a cold start that answered inside the window is not a cold-start failure: {:?}",
            transport.spawn_failure()
        );
        assert_eq!(spawn_count(&spawn_log), 1);
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #735: the environment knob **RAISES** the window — the property
    /// `JACK_JUDGE_DEADLINE_MS` deliberately does not have.
    ///
    /// Asserted from the **resolved configuration**, not a wall clock: the parser is pure, and the
    /// builder seam records exactly what it was handed, so the assertion is about the value that
    /// would become the cold window and cannot flake on a loaded runner. The default is the 60 s
    /// shared constant; a knob above it must produce a *larger* number (a raise), and a knob below
    /// it must still be honoured (a tighten) — this is raise-or-tighten, not cap-only.
    #[test]
    fn the_cold_timeout_knob_raises_the_window() {
        let default = std::hint::black_box(JUDGE_COLD_WINDOW_MS);

        // A raise: 120 s is ABOVE every measured cold tail (18.6 s in-tree, 26-118 s in #735) and
        // well above the 60 s default, so a deployment with a slower cold load can widen it.
        let raised = cold_window_ms_from(Some("120000"));
        assert_eq!(raised, 120_000, "a numeric knob must be taken verbatim");
        assert!(
            raised > default,
            "the knob must be able to RAISE the window ({raised} ms is not above the {default} ms \
             default); a cap-only knob could never cover #735's 118 s cold load"
        );

        // A tighten is still honoured — this knob narrows as well as widens.
        let tightened = cold_window_ms_from(Some("5000"));
        assert_eq!(
            tightened, 5_000,
            "a numeric knob below the default tightens"
        );
        assert!(tightened < default);

        // And the resolved value really reaches the seam the transport uses: a transport built with
        // the raised value reports the raised value, which is the number `judge` treats as the cold
        // bound (`min(judgement, spawn)`).
        let dir = scratch_dir("knob-raise");
        let child = child_script(&dir, r#"while IFS= read -r line; do :; done"#);
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_spawn_timeout_ms(raised);
        assert_eq!(
            transport.spawn_timeout_ms(),
            raised,
            "the raised window must reach the transport's cold bound, or the knob is inert"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #735 negative twin: raising the window did **not** remove the bound — a judge that never
    /// answers still FAILS inside it.
    ///
    /// The knob is raise-or-tighten, not "off", so the dead-judge guarantee must survive the raise.
    /// Driven through the parser at a small explicit value and through a real child that never
    /// answers: the call returns `None` (fail-open) and records the cold-start failure, and the
    /// recorded cause names the cold budget the call actually took. A raised default that had
    /// silently become unbounded would hang here rather than fail.
    #[test]
    fn a_judge_that_never_answers_still_fails_inside_the_window() {
        // Parser: an explicit small window is honoured, so the bound is a real number, never "off".
        let tiny = cold_window_ms_from(Some("30"));
        assert_eq!(
            tiny, 30,
            "a small explicit window is the bound, not disabled"
        );

        // Behaviour: a child that reads its request and never replies must fail, not hang. 100 ms is
        // the cold bound and the judgement budget is 5 s, so the cold bound is the binding one
        // (`min(5_000, 100) == 100`). 100 ms rather than 30 ms follows the proven
        // `a_slow_judgement_times_out_without_evicting_the_child` shape: the child never answers, so
        // the timeout is certain, and the wider window keeps a throttled runner from turning the
        // assertion into a spawn-error race.
        let window = 100;
        let dir = scratch_dir("never-answers");
        let spawn_log = dir.join("spawns");
        let body = format!(
            "/bin/echo spawn >> '{}'\nwhile IFS= read -r line; do sleep 60; done",
            spawn_log.display()
        );
        let child = child_script(&dir, &body);
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_spawn_timeout_ms(window);
        let verdict = transport.judge(&json!({"turn": "never"}), &checks(), None, 5_000);
        assert!(
            verdict.is_none(),
            "a judge that never answers must fail open, not answer — the raise must not have \
             removed the bound (#735)"
        );
        let cause = transport
            .spawn_failure()
            .expect("a cold-start failure must be recorded, not inferred");
        assert!(
            cause.contains("cold start") && cause.contains("no first answer within 100 ms"),
            "the failure names the cold window the call actually took (#735): {cause}"
        );
        assert_eq!(spawn_count(&spawn_log), 1);
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #514 second defect: the spawn line names the transport **actually in effect**, not
    /// `cfg.mode`. The installed case has no mode knob (`mode_explicit=false`), so `cfg.mode` is
    /// the default `http` while `effective_mode` selects the in-process library child. The log must
    /// say `library`; saying `http` sent #514's investigation at the HTTP judge service first.
    #[test]
    fn the_spawn_line_names_the_effective_transport() {
        let dir = temp_dir("transport-line");
        let spawn_log = dir.join("spawns");
        let sink = dir.join("debug.log");
        let child = answering_child(&dir, &spawn_log);
        let cfg = JudgeConfig {
            mode: JudgeMode::Http,
            mode_explicit: false,
            ..cfg()
        };
        let transport = LibraryTransport::new(cfg, provision(&dir, &child, None))
            .with_debug_sink(Some(sink.clone()));
        assert!(transport
            .judge(&json!({}), &checks(), None, ANSWER_CEILING_MS)
            .is_some());
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("transport=library"),
            "the spawn line must name the actual transport (#514): {log}"
        );
        assert!(
            !log.contains("transport=http"),
            "`cfg.mode` is not the transport in effect: {log}"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #279 control: a `None` that arrives in milliseconds is a spawn/parse failure, not the
    /// deadline. The SAME helper that words a genuine hang must word this one WITHOUT naming the
    /// ceiling, and must report the spawn log as written — otherwise a fast failure reads as a
    /// 120 s hang (the mislabel this lane was opened for).
    #[test]
    fn a_fast_none_is_not_mislabeled_as_a_ceiling_expiry() {
        let dir = temp_dir("fast-none");
        let spawn_log = dir.join("spawns");
        let body = r#"/bin/echo spawn >> '__SPAWNS__'
while IFS= read -r line; do
  /bin/echo 'not-json'
done"#
            .replace("__SPAWNS__", &spawn_log.display().to_string());
        let child = child_script(&dir, &body);
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));

        let started = std::time::Instant::now();
        let verdict = transport.judge(&json!({}), &checks(), None, ANSWER_CEILING_MS);
        let elapsed = started.elapsed();
        assert!(
            verdict.is_none(),
            "a `not-json` reply is fail-open, never a verdict"
        );
        assert!(
            elapsed < Duration::from_millis(ANSWER_CEILING_MS),
            "a malformed reply fails fast; elapsed {elapsed:?} must be under the ceiling"
        );
        assert!(
            elapsed < Duration::from_secs(30),
            "elapsed {elapsed:?} is nowhere near the {ANSWER_CEILING_MS} ms ceiling"
        );

        let cause = transport.spawn_failure();
        let message = failure_explanation(elapsed, ANSWER_CEILING_MS, &spawn_log, cause.as_deref());
        assert!(
            !message.to_ascii_lowercase().contains("ceiling"),
            "a fast None must not be reported as a ceiling expiry: {message}"
        );
        assert!(
            !message.contains(&ANSWER_CEILING_MS.to_string()),
            "a fast None must not name the ceiling value: {message}"
        );
        assert!(
            message.contains("1 spawn line(s)"),
            "the spawn log was written, so the message must say the child spawned: {message}"
        );
        assert!(
            message.contains(&format!("{} ms", elapsed.as_millis())),
            "the message must name the elapsed time: {message}"
        );

        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #279 follow-up control: a fast `None` produced by the **spawn** path must name the
    /// `io::Error` that caused it, not just its elapsed time. A child that exists but is not
    /// executable fails `execve` with `EACCES` for any uid, so the captured cause — and the
    /// message built from it — can be asserted to carry `spawn:`. This is the separation the
    /// first live occurrence (p5995 `test` 79303) could not make.
    #[test]
    fn a_fast_none_names_the_spawn_cause() {
        let dir = temp_dir("spawn-cause");
        let spawn_log = dir.join("spawns");
        let child = child_script(&dir, "exit 0");
        let mut perms = std::fs::metadata(&child).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&child, perms).unwrap();
        // #514: the spawn failure is also written LOUDLY to the debug sink, not merely recorded.
        let sink = dir.join("debug.log");
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_debug_sink(Some(sink.clone()));

        let started = std::time::Instant::now();
        let verdict = transport.judge(&json!({}), &checks(), None, ANSWER_CEILING_MS);
        let elapsed = started.elapsed();
        assert!(verdict.is_none(), "a failed exec is fail-open");
        assert!(
            elapsed < Duration::from_millis(ANSWER_CEILING_MS),
            "a failed exec fails fast; elapsed {elapsed:?} must be under the ceiling"
        );

        let cause = transport
            .spawn_failure()
            .expect("the spawn error must be captured, not discarded");
        assert!(
            cause.starts_with("spawn:"),
            "the captured cause names the spawn step: {cause}"
        );
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("spawn: failed:"),
            "a spawn failure must be LOUD on the sink, not silent: {log}"
        );
        let message =
            failure_explanation(elapsed, ANSWER_CEILING_MS, &spawn_log, Some(cause.as_str()));
        assert!(
            message.contains(&cause),
            "the failure message must print the captured cause: {message}"
        );
        assert!(
            !message.to_ascii_lowercase().contains("ceiling"),
            "a fast None must not be reported as a ceiling expiry: {message}"
        );

        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #681: a correctly provisioned deployment must be **byte-identical** — a directly executable
    /// child is `Command::new(child)` with nothing prepended, whether or not a zipapp interpreter
    /// is available. This is the additive property asserted rather than inferred, and it covers the
    /// install's own case: the `jack-hunch` shim and a name ending `.pyz` do not overlap, but the
    /// program must not gain an argv entry even when the path is named like an archive.
    #[test]
    fn a_directly_executable_child_is_executed_exactly_as_before() {
        let dir = temp_dir("direct-exec");
        let child = child_script(&dir, "exit 0");
        let path_var = std::env::var_os("PATH");

        let command = child_command(Some(dir.as_path()), path_var.as_deref(), &child)
            .expect("an executable child is always startable");
        assert_eq!(
            command.get_program(),
            child.as_os_str(),
            "the program is the child path itself, not an interpreter"
        );
        assert_eq!(
            command.get_args().count(),
            0,
            "no argv entry is added: the spawn adds `--config <path>` and nothing else"
        );

        // An executable child whose NAME ends `.pyz` still takes the direct arm: precedence is
        // "directly executable first", exactly the shim's `[ -x ... ]` test.
        let named = dir.join("already-executable.pyz");
        write_executable(&named, "#!/bin/sh\nexit 0\n");
        let command = child_command(None, path_var.as_deref(), &named).expect("executable first");
        assert_eq!(command.get_program(), named.as_os_str());
        assert_eq!(command.get_args().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #681: the bundled interpreter beside the running binary is the FIRST interpreter arm — the
    /// shim's `[ -x "$DIR/../lib/jack/python/bin/python3" ]`. The install anchor is the binary's
    /// directory, not the child's, so the `lib/jack/hunch.pyz` layout this change exists for
    /// resolves correctly; a zipapp path whose own parent cannot name a prefix still works.
    #[cfg(unix)]
    #[test]
    fn a_zipapp_child_runs_through_the_bundled_interpreter() {
        let dir = temp_dir("bundled-interp");
        // The install layout: <prefix>/bin (the binary), <prefix>/lib/jack (zipapp + python).
        let bin = dir.join("bin");
        std::fs::create_dir_all(bin.join("../lib/jack/python/bin")).unwrap();
        let interpreter = bin.join("../lib/jack/python/bin/python3");
        write_executable(&interpreter, "#!/bin/sh\nexit 0\n");
        let zipapp = dir.join("lib/jack/hunch.pyz");
        // The real member: mode 0644, no shebang, not executable.
        std::fs::write(&zipapp, "PK\u{3}\u{4}").unwrap();
        assert!(
            !is_executable_file(&zipapp),
            "the fixture is the shape install.sh ships: a zipapp is not executable"
        );

        let command =
            child_command(Some(bin.as_path()), None, &zipapp).expect("the bundled interpreter");
        assert_eq!(
            command.get_program(),
            interpreter.as_os_str(),
            "the bundled interpreter is the program"
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![zipapp.as_os_str()],
            "the zipapp is the FIRST argument, ahead of `--config`"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #681: with no bundled runtime, a host `python3` on `PATH` is the shim's second arm. `PATH`
    /// is passed in as a value on purpose — the concurrent spawn tests run children that resolve
    /// `sh`/`sed` through the process `PATH`, so editing it globally would be their flake.
    #[cfg(unix)]
    #[test]
    fn a_zipapp_child_falls_back_to_a_host_python3() {
        let dir = temp_dir("host-interp");
        let bin = dir.join("hostbin");
        std::fs::create_dir_all(&bin).unwrap();
        let host = bin.join("python3");
        write_executable(&host, "#!/bin/sh\nexit 0\n");
        let zipapp = dir.join("hunch.pyz");
        std::fs::write(&zipapp, "PK\u{3}\u{4}").unwrap();

        // A `bin` dir that holds no runtime: the bundled arm is absent, not merely shadowed.
        let no_bundle = dir.join("prefix-bin");
        std::fs::create_dir_all(&no_bundle).unwrap();
        let command = child_command(Some(no_bundle.as_path()), Some(bin.as_os_str()), &zipapp)
            .expect("a host python3 is the fallback arm");
        assert_eq!(command.get_program(), host.as_os_str());
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![zipapp.as_os_str()]
        );

        // The bundled arm still WINS when both exist — the shim's order, not "whichever is found".
        std::fs::create_dir_all(no_bundle.join("../lib/jack/python/bin")).unwrap();
        let bundled = no_bundle.join("../lib/jack/python/bin/python3");
        write_executable(&bundled, "#!/bin/sh\nexit 0\n");
        let command = child_command(Some(no_bundle.as_path()), Some(bin.as_os_str()), &zipapp)
            .expect("the bundled interpreter outranks the host one");
        assert_eq!(command.get_program(), bundled.as_os_str());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #681: with neither interpreter the spawn must be **refused with a cause**, not handed to
    /// `execve`. A deployment that pointed `JACK_JUDGE_CHILD` at the archive is told why it did not
    /// run — the fail-open floor of #679 still holds (the verdict is `None`), but it is a `None`
    /// that names its cause on both the recorded failure and the `--debug` sink.
    #[cfg(unix)]
    #[test]
    fn a_zipapp_with_no_interpreter_is_fail_open_and_names_the_cause() {
        let dir = temp_dir("no-interp");
        let zipapp = dir.join("hunch.pyz");
        std::fs::write(&zipapp, "PK\u{3}\u{4}").unwrap();
        std::fs::write(dir.join("managed.json"), "{}\n").unwrap();

        // The pure arm: no bundled runtime, no `PATH` at all.
        let reason = child_command(None, None, &zipapp)
            .expect_err("a zipapp with no interpreter is refused, never exec'd");
        assert!(
            reason.starts_with("no-interpreter:"),
            "the cause names the step so the failure is not mistaken for an errno: {reason}"
        );
        assert!(
            reason.contains(&zipapp.display().to_string())
                && reason.contains(HOST_PYTHON)
                && reason.contains(jack_config::JUDGE_CHILD_KEYS[0]),
            "the cause names the file, the interpreter and the knob: {reason}"
        );

        // The transport arm: the SAME `None`-plus-cause discipline every other spawn failure uses.
        // Whether the launch is REFUSED or merely fails to answer is decided by ground truth — the
        // runner's own `PATH` and this test binary's directory — not by luck: a CI image with a
        // host `python3` genuinely reaches the shim's fallback arm, and asserting a refusal there
        // would be asserting the runner.
        //
        // So the refusal is asserted where it is deterministic (the pure arm above, which reaches
        // the very `no_interpreter_reason` the transport would print), and here only when this
        // runner really has no interpreter. On a runner that has one, this arm asserts the fall-open
        // half alone and says which it took — it does NOT claim to have covered the refusal's
        // transport wiring, which is the same four-line `record`/`emit`/`return None` block as its
        // four sibling arms.
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let host_interpreter = interpreter_in_paths(std::env::var_os("PATH").as_deref());
        let bundled = exe_dir.as_deref().and_then(bundled_interpreter);

        let sink = dir.join("debug.log");
        let provision = JudgeProvision {
            child: Some(zipapp.clone()),
            managed_config: Some(dir.join("managed.json")),
            manifest: None,
        };
        let transport = LibraryTransport::new(cfg(), provision).with_debug_sink(Some(sink.clone()));
        assert!(
            transport
                .judge(&json!({}), &checks(), None, 5_000)
                .is_none(),
            "a zipapp the transport cannot run is fail-open, never a failed turn"
        );
        let cause = transport.spawn_failure().unwrap_or_default();
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        if bundled.is_none() && host_interpreter.is_none() {
            assert!(
                cause.starts_with("no-interpreter:"),
                "with no interpreter the spawn records the refusal as its cause: {cause:?}"
            );
            assert!(
                log.contains("spawn: no-interpreter:"),
                "the refusal must be LOUD on the sink, not silent: {log}"
            );
        } else {
            eprintln!(
                "this runner can start the zipapp (bundled: {bundled:?}, host: \
                 {host_interpreter:?}), so the spawn reached the exchange instead of refusing"
            );
        }
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_and_error_replies_are_fail_open() {
        let dir = temp_dir("malformed");
        let child = child_script(
            &dir,
            "while IFS= read -r line; do /bin/echo 'not-json'; done",
        );
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None));
        let verdict = transport.judge(&json!({}), &checks(), None, 5_000);
        assert!(verdict.is_none());
        drop(transport);

        let err_dir = temp_dir("error");
        let err_child = child_script(
            &err_dir,
            r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  /bin/echo "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":1,\"message\":\"no\"}}"
done"#,
        );
        let transport = LibraryTransport::new(cfg(), provision(&err_dir, &err_child, None));
        let verdict = transport.judge(&json!({}), &checks(), None, 5_000);
        assert!(verdict.is_none());
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&err_dir);
    }

    #[test]
    fn a_missing_provision_is_fail_open() {
        let transport = LibraryTransport::new(cfg(), JudgeProvision::default());
        let verdict = transport.judge(&json!({}), &checks(), None, 1_000);
        assert!(verdict.is_none());
        // A half-provisioned pair is absent too, not a spawn attempt.
        let half = JudgeProvision {
            child: Some(PathBuf::from("/nonexistent/judge")),
            ..JudgeProvision::default()
        };
        assert!(!half.is_available());
        let transport = LibraryTransport::new(cfg(), half);
        let verdict = transport.judge(&json!({}), &checks(), None, 1_000);
        assert!(verdict.is_none());
    }

    #[test]
    fn the_release_lock_prefers_the_exact_ref_and_falls_back_offline() {
        let manifest = |pinned: Option<&str>, fallback: Option<&str>| JudgeManifest {
            pinned_ref: pinned.map(str::to_string),
            fallback_ref: fallback.map(str::to_string),
        };
        let exact = resolve_child_ref(&manifest(Some("v2"), Some("v1")));
        assert_eq!(exact.as_deref(), Some("v2"));
        let offline = resolve_child_ref(&manifest(Some(OFFLINE_REF_SENTINEL), Some("v1")));
        assert_eq!(offline.as_deref(), Some("v1"));
        let absent = resolve_child_ref(&manifest(None, Some("v1")));
        assert_eq!(absent.as_deref(), Some("v1"));
        let blank = resolve_child_ref(&manifest(Some("  "), Some("v1")));
        assert_eq!(blank.as_deref(), Some("v1"));
        let none = resolve_child_ref(&manifest(Some(OFFLINE_REF_SENTINEL), None));
        assert_eq!(none, None);
        assert_eq!(resolve_child_ref(&manifest(None, None)), None);
    }

    #[test]
    fn the_managed_config_never_hardcodes_a_model() {
        let body = managed_config_value(None, Some("v1"), None);
        assert!(
            body.get("model").is_none(),
            "no model name is invented: {body}"
        );
        assert_eq!(body["ref"], "v1");
        let body = managed_config_value(Some("session-main"), None, None);
        assert_eq!(body["model"], "session-main");
        assert!(body.get("ref").is_none());
    }

    /// #562: the probe's own mode wins, and an unmeasured probe leaves the default in place.
    ///
    /// This is the link that makes a measured mode real. It is asserted through
    /// `managed_config_value` — the value actually written — so a regression in either the
    /// precedence or the `library` guard fails here.
    #[test]
    fn a_measured_mode_outranks_the_default_and_an_absent_one_does_not() {
        // A measured mode is written as the probe spelled it, even when the default differs.
        let body = managed_config_value(Some("m"), None, Some("deliberate"));
        assert_eq!(body["mode"], "deliberate");

        // `sample` is a real probe mode (bundle.lock: the candidates are one_token / deliberate /
        // sample / unsupported) and must survive untouched.
        let body = managed_config_value(Some("m"), None, Some("sample"));
        assert_eq!(body["mode"], "sample");

        // No measurement keeps the established default, so flag-off and unmeasured are unchanged.
        let body = managed_config_value(Some("m"), None, None);
        assert_eq!(body["mode"], JUDGE_CHILD_MODE);

        // `library` is Jack's transport word, never a judging mode (#443) — a bad probe answer must
        // not be able to silence the child, so it falls back to the default.
        let body = managed_config_value(Some("m"), None, Some("library"));
        assert_eq!(body["mode"], JUDGE_CHILD_MODE);

        // An empty or whitespace answer is likewise not a mode.
        let body = managed_config_value(Some("m"), None, Some("  "));
        assert_eq!(body["mode"], JUDGE_CHILD_MODE);
    }

    #[test]
    fn a_stale_managed_model_is_removed_when_jack_has_none() {
        let dir = temp_dir("stale-model");
        std::fs::write(dir.join("managed.json"), r#"{"model":"stale","other":1}"#).unwrap();
        let child = child_script(
            &dir,
            "while IFS= read -r line; do /bin/echo 'not-json'; done",
        );
        let cfg = JudgeConfig {
            model: None,
            ..cfg()
        };
        let transport = LibraryTransport::new(cfg, provision(&dir, &child, None));
        let verdict = transport.judge(&json!({}), &checks(), None, 2_000);
        assert!(verdict.is_none());
        let managed = std::fs::read_to_string(dir.join("managed.json")).unwrap();
        let managed: Value = serde_json::from_str(&managed).unwrap();
        assert!(
            managed.get("model").is_none(),
            "child default applies: {managed}"
        );
        assert_eq!(managed["other"], 1, "provisioning's other fields survive");
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_session_model_is_written_when_the_judge_override_is_unset() {
        // #272: the record's decision is "model from the session's own config". A managed file
        // with no model makes the child yield no constrained call at all (arm 6 measured 0
        // `JUDGED`), so the session model must fill it — no invented name, and only the file.
        let dir = temp_dir("session-model");
        std::fs::write(dir.join("managed.json"), "{}").unwrap();
        let child = child_script(
            &dir,
            "while IFS= read -r line; do /bin/echo 'not-json'; done",
        );
        let cfg = JudgeConfig {
            model: None,
            ..cfg()
        };
        let transport = LibraryTransport::new(cfg, provision(&dir, &child, None))
            .with_session_model(Some("session-main"));
        let verdict = transport.judge(&json!({}), &checks(), None, 2_000);
        assert!(verdict.is_none());
        let managed = std::fs::read_to_string(dir.join("managed.json")).unwrap();
        let managed: Value = serde_json::from_str(&managed).unwrap();
        assert_eq!(
            managed["model"], "session-main",
            "the session's own model fills an unset judge override: {managed}"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_judge_override_wins_over_the_session_model() {
        let dir = temp_dir("override-wins");
        std::fs::write(dir.join("managed.json"), "{}").unwrap();
        let child = child_script(
            &dir,
            "while IFS= read -r line; do /bin/echo 'not-json'; done",
        );
        let cfg = JudgeConfig {
            model: Some("judge-override".to_string()),
            ..cfg()
        };
        let transport = LibraryTransport::new(cfg, provision(&dir, &child, None))
            .with_session_model(Some("session-main"));
        let _ = transport.judge(&json!({}), &checks(), None, 2_000);
        let managed = std::fs::read_to_string(dir.join("managed.json")).unwrap();
        let managed: Value = serde_json::from_str(&managed).unwrap();
        assert_eq!(
            managed["model"], "judge-override",
            "an explicit JACK_JUDGE_MODEL is never replaced: {managed}"
        );
        drop(transport);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- #815: the child's stderr is kept, and the death diagnostic names it ----

    /// The three credential shapes the brief names all go through the scrubber: an `sk-…` token, a
    /// bearer value, and an assignment / JSON key carrying the key. The URL, the model and the
    /// ordinary prose are NOT secret, so they must survive — a redactor that masks everything is
    /// no more readable than one that masks nothing.
    #[test]
    fn the_stderr_redactor_masks_keys_and_keeps_the_diagnosis() {
        for (raw, secret) in [
            (
                "gateway key sk-live-0123456789abcdefghij rejected",
                "0123456789abcdefghij",
            ),
            ("Authorization: Bearer tok-9f3a2b1c0d", "tok-9f3a2b1c0d"),
            (
                "HUNCH_BACKEND_KEY=s3cr3t-gateway-value",
                "s3cr3t-gateway-value",
            ),
            ("{\"api_key\": \"abc123xyz\"}", "abc123xyz"),
            ("api_key: hunter2", "hunter2"),
        ] {
            let out = redact_stderr(raw);
            assert!(
                !out.contains(secret),
                "{secret} leaked from {raw:?}: {out:?}"
            );
            assert!(
                out.contains(REDACTED),
                "nothing was masked in {raw:?}: {out:?}"
            );
        }
        // The non-secret parts of a real Hunch failure survive verbatim.
        let raw = "no LLM endpoint at http://192.0.2.10:8080/v1 (model Qwen4-35B-A3B-uncensored) key sk-live-0123456789abcdefghij";
        let out = redact_stderr(raw);
        assert!(out.contains("no LLM endpoint"), "{out:?}");
        assert!(out.contains("192.0.2.10:8080/v1"), "{out:?}");
        assert!(!out.contains("0123456789abcdefghij"), "{out:?}");
    }

    /// A child that writes its reason to stderr and then EXITS: the verdict is fail-open, and the
    /// sink must say the exit status and the last stderr line with the key scrubbed. This is the
    /// reported shape (`0` verdicts, no cause); without the diagnostic the reason is discarded.
    ///
    /// The negative arm: with `.stderr(Stdio::null())` restored, the `stderr=` half is `(none)` and
    /// the `done` marker is missing, so the assertions fail.
    #[test]
    fn a_child_that_dies_on_stderr_is_reported_with_its_exit_and_reason() {
        let dir = temp_dir("stderr-death");
        std::fs::write(dir.join("managed.json"), "{}").unwrap();
        // Read is irrelevant here: the child dies on its own after writing the reason.
        let child = child_script(
            &dir,
            "echo 'fatal: no LLM endpoint' >&2\n\
             echo 'HUNCH_BACKEND_KEY=sk-live-0123456789abcdefghij' >&2\n\
             echo 'done' >&2\n\
             exit 3",
        );
        let sink = dir.join("debug.log");
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_debug_sink(Some(sink.clone()));
        let verdict = transport.judge(&json!({}), &checks(), None, ANSWER_CEILING_MS);
        assert!(verdict.is_none(), "a dead child is fail-open");
        drop(transport);

        let log = std::fs::read_to_string(&sink).unwrap();
        let line = log
            .lines()
            .find(|line| line.contains("desync"))
            .unwrap_or_else(|| panic!("no desync line in the sink: {log}"));
        assert!(line.starts_with("[hunch] "), "the established tag: {line}");
        assert!(
            line.contains("exit=code 3"),
            "the exit status must be named: {line}"
        );
        assert!(
            line.contains("stderr=fatal: no LLM endpoint"),
            "the child's own reason must be carried: {line}"
        );
        assert!(
            line.contains("| done"),
            "the LAST line, not the first: {line}"
        );
        assert!(
            !line.contains("0123456789abcdefghij"),
            "the key value must be scrubbed: {line}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The ring is BOUNDED: a child that screams more than [`STDERR_TAIL_LINES`] lines keeps only
    /// the tail, so a warm chatty child cannot grow the record without limit.
    #[test]
    fn only_the_last_stderr_lines_are_kept() {
        let dir = temp_dir("stderr-ring");
        std::fs::write(dir.join("managed.json"), "{}").unwrap();
        let child = child_script(
            &dir,
            "i=0\n\
             while [ $i -lt 40 ]; do echo \"line-$i\" >&2; i=$((i+1)); done\n\
             exit 1",
        );
        let sink = dir.join("debug.log");
        let transport = LibraryTransport::new(cfg(), provision(&dir, &child, None))
            .with_debug_sink(Some(sink.clone()));
        let _ = transport.judge(&json!({}), &checks(), None, ANSWER_CEILING_MS);
        drop(transport);

        let log = std::fs::read_to_string(&sink).unwrap();
        let line = log
            .lines()
            .find(|line| line.contains("desync"))
            .unwrap_or_else(|| panic!("no desync line in the sink: {log}"));
        assert!(line.contains("line-39"), "the tail is kept: {line}");
        assert!(
            !line.contains("line-0 "),
            "the head is dropped, so the record stays bounded: {line}"
        );
        let kept = line.matches("line-").count();
        assert_eq!(kept, STDERR_TAIL_LINES, "bounded to the ring size: {line}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Both halves of the four-line diagnostic, driven straight at `death_diagnostic` (#857).
    ///
    /// The exchange is racy for this: whether a live child yields `desync: write` or a satisfied
    /// reader thread depends on when the parent's write lands relative to the child's `exec 0<&-`.
    /// Calling the diagnostic directly makes the shape deterministic, and lets the test pin BOTH
    /// sides of it — the longer reaping window must still report a live child as live (it is
    /// bounded, not "wait for the child"), and must name a dead one's code.
    #[test]
    fn the_death_diagnostic_names_a_live_child_and_a_dead_ones_code() {
        let tail = Mutex::new(VecDeque::new());
        tail.lock()
            .unwrap()
            .push_back("waiting: no LLM endpoint".to_string());

        // #857: the reader's own done-signal. Dropping the sender makes the receiver read
        // `Disconnected` at once — this test drives the tail by hand, so the drain is already
        // "done" and only the reap window under test here is left.
        let (drain_tx, drain_rx) = mpsc::channel::<()>();
        drop(drain_tx);

        // Live: still running, so no exit to name — and it must not be waited out.
        let mut live = Command::new("sleep")
            .arg("30")
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = std::time::Instant::now();
        let described = death_diagnostic(&mut live, &tail, &drain_rx);
        let took = started.elapsed();
        assert!(
            described.contains("exit=still-running"),
            "a live child names the shape, not an exit: {described}"
        );
        assert!(
            described.contains("stderr=waiting: no LLM endpoint"),
            "its reason is still carried: {described}"
        );
        // A live child costs the FULL window, so the bound is the window plus scheduling slack —
        // this is what stops the longer reap from becoming "wait for the child".
        assert!(
            took < DEATH_REAP_POLL * 2 * DEATH_REAP_POLLS as u32,
            "the window stays bounded, took {took:?}"
        );
        let _ = live.kill();
        let _ = live.wait();

        // Dead: reaped here, so the status must be the code rather than `still-running`.
        let mut dead = Command::new("sh")
            .arg("-c")
            .arg("exit 3")
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let described = death_diagnostic(&mut dead, &tail, &drain_rx);
        assert!(
            described.contains("exit=code 3"),
            "a dead child names its code: {described}"
        );
    }
}
