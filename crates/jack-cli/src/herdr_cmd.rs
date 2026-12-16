//! `jack herdr register` — advertise this pane in herdr's metadata (#178, site 1 of 6).
//!
//! The envelope itself lives in `jack_herdr::registration`; this module is the CLI surface that
//! fills it from the environment and drives the refresh loop. The launch path is
//! `$HERDR_BIN_PATH pane report-metadata <pane> --source … --token k=v … --ttl-ms …`
//! (`docs/spec/herdr/pane-protocol.md:37-44`), issued **once per refresh** with the merged
//! scheme-A + scheme-B token set (`pane-registration.md:22`).
//!
//! ## Why a CLI verb
//!
//! Jack has no herdr launch path yet, so nothing else in the binary can register a pane. The verb
//! is the reachable surface for a launcher (or a session wrapper) today; when a session launch
//! path lands, it calls the same `jack_herdr::registration` API rather than re-deriving the
//! envelope. Hidden like `sage` — an internal control surface, not user-facing CLI.
//!
//! ## Refresh
//!
//! The TTL is the liveness signal and there is no unregister step
//! (`pane-protocol.md:53-54`): the default cadence is 45 s under a 120 s TTL. Each refresh
//! re-checks the pane still exists first (`pane-protocol.md:54-55`) and stops when it does not.
//! A kill leaves the advertisement to expire, which is the spec's own teardown.

use clap::{Args, Subcommand};
use jack_herdr::live_pane;
use jack_herdr::registration::{
    Outcome, PaneRegistration, Registrar, StreamAdvert, DEFAULT_REFRESH_SECS, DEFAULT_TTL_MS,
};
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::ExitCode;

/// `jack herdr` subcommands.
#[derive(Debug, Subcommand)]
pub enum HerdrCommand {
    /// Advertise this pane's tokens to herdr, refreshing before the TTL expires.
    Register(RegisterArgs),
    /// Run a chat pane: a held `stream-json` session herdr-web can attach to.
    Chat(ChatArgs),
    /// Install Jack's agent-kind file so herdr detects Jack panes.
    InstallKind(InstallKindArgs),
}

/// Arguments for `jack herdr install-kind`.
#[derive(Debug, Args)]
pub struct InstallKindArgs {
    /// The label to install under. Defaults to herdr's `claude` label (see the verb's own doc).
    #[arg(long, value_name = "label", default_value = KIND_LABEL)]
    label: String,

    /// Print the destination and contents, then exit.
    #[arg(long)]
    dry_run: bool,

    /// Overwrite an existing file at the destination.
    #[arg(long)]
    force: bool,
}

/// Arguments for `jack herdr chat`.
#[derive(Debug, Args)]
pub struct ChatArgs {
    /// Jack arguments, passed through after `--`.
    ///
    /// The two format flags are supplied by the verb itself, so a launcher does not hand-roll
    /// them; anything else (a model, a permission mode, a session id) is forwarded untouched.
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "ARGS"
    )]
    args: Vec<String>,

    /// Print the command that would run, then exit.
    #[arg(long)]
    dry_run: bool,
}

/// Arguments for `jack herdr register`.
#[derive(Debug, Args)]
pub struct RegisterArgs {
    /// The herdr pane id. Defaults to `$HERDR_PANE_ID`.
    #[arg(long, value_name = "pane-id")]
    pane: Option<String>,

    /// The agent id sent as `--source`.
    #[arg(long, value_name = "agent-id", default_value = "jack")]
    source: String,

    /// The pane's stated session id (`pane_session`).
    #[arg(long, value_name = "session-id")]
    session: Option<String>,

    /// The agent build string (`stream_build`). Defaults to this binary's version.
    #[arg(long, value_name = "build")]
    build: Option<String>,

    /// Absolute path to a listening `AF_UNIX` socket to advertise (`stream_sock`).
    /// Without it, only the scheme-B pane-attribute tokens are advertised.
    #[arg(long, value_name = "path")]
    sock: Option<PathBuf>,

    /// The agent's session id for the stream (`stream_session`); requires `--sock`.
    #[arg(long, value_name = "session-id", requires = "sock")]
    stream_session: Option<String>,

    /// Token expiry in milliseconds (86400000 at most).
    #[arg(long, value_name = "ms", default_value_t = DEFAULT_TTL_MS)]
    ttl_ms: u64,

    /// Seconds between refreshes; must be shorter than the TTL.
    #[arg(long, value_name = "secs", default_value_t = DEFAULT_REFRESH_SECS)]
    interval_secs: u64,

    /// The herdr binary. Defaults to `$HERDR_BIN_PATH`.
    #[arg(long, value_name = "path")]
    bin: Option<PathBuf>,

    /// Register once and exit instead of refreshing.
    #[arg(long)]
    once: bool,

    /// Print the single call's argv and token map as JSON; run nothing.
    #[arg(long)]
    dry_run: bool,
}

/// Run `jack herdr <cmd>`.
pub fn run(cmd: &HerdrCommand) -> ExitCode {
    match cmd {
        HerdrCommand::Register(args) => register(args),
        HerdrCommand::Chat(args) => chat(args),
        HerdrCommand::InstallKind(args) => install_kind(args),
    }
}

/// The label the agent-kind file is installed under by default.
///
/// Not `jack`: herdr looks an override file up by its own label for an agent it ALREADY knows
/// (`manifest.rs` `override_path` → `{label}.toml`, gated by `bundled_manifest(agent)?`), and its
/// `lookup_agent` has no `jack` arm — so a file at `jack.toml` would never be read. `claude` is
/// the label its `Agent` enum has, whose screen shape Jack shares most closely; the file therefore
/// declares `aliases = ["claude"]` and lands as `claude.toml`. `--label` overrides this.
const KIND_LABEL: &str = "claude";

/// Jack's agent-kind file, compiled in so the installer works from any binary.
const KIND_FILE: &str = include_str!("../assets/herdr/agent-detection/jack.toml");

/// `jack herdr install-kind` — put the agent-kind file where herdr reads overrides from.
///
/// The write is the whole job: herdr reloads local overrides itself, so there is no registration
/// step to follow it. The path mirrors herdr's own `config_dir()/agent-detection/{label}.toml`
/// (`manifest.rs` `override_path`), from the SAME inputs its `config_dir()` reads — `XDG_CONFIG_HOME`
/// first, then the platform config dir (`$HOME/.config/herdr` on unix, `%APPDATA%` on Windows). It is
/// re-derived here rather than called because herdr is not a dependency of this crate.
///
/// Refuses an existing file unless `--force`, because the destination may already be a hand-tuned
/// override the operator would rather see than silently replace.
fn install_kind(args: &InstallKindArgs) -> ExitCode {
    let Some(dir) = agent_detection_dir() else {
        eprintln!("jack: cannot resolve herdr's config directory (set HOME or XDG_CONFIG_HOME)");
        return ExitCode::from(1);
    };
    let path = dir.join(format!("{}.toml", args.label));

    if args.dry_run {
        println!(
            "{}",
            serde_json::json!({ "path": path.to_string_lossy(), "contents": KIND_FILE })
        );
        return ExitCode::SUCCESS;
    }

    if path.exists() && !args.force {
        eprintln!(
            "jack: {} already exists; pass --force to overwrite it",
            path.display()
        );
        return ExitCode::from(1);
    }

    if let Err(err) = std::fs::create_dir_all(&dir) {
        eprintln!("jack: cannot create {}: {err}", dir.display());
        return ExitCode::from(1);
    }
    if let Err(err) = std::fs::write(&path, KIND_FILE) {
        eprintln!("jack: cannot write {}: {err}", path.display());
        return ExitCode::from(1);
    }
    println!("wrote {} for label `{}`", path.display(), args.label);
    ExitCode::SUCCESS
}

/// herdr's `agent-detection` override directory, or `None` when no config home is resolvable.
///
/// Resolution order and the `herdr` directory name are herdr's own (`config/io.rs` `config_dir`),
/// including its fallback to the temp dir when neither variable is set — installing somewhere herdr
/// does not read would report success and change nothing.
fn agent_detection_dir() -> Option<PathBuf> {
    let dir = if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(dir).join("herdr")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config").join("herdr")
    } else {
        std::env::temp_dir().join("herdr")
    };
    Some(dir.join("agent-detection"))
}

/// `jack herdr chat` — the chat-pane launcher (#853 note; site beside `register`).
///
/// ## Why a verb rather than a documented bare invocation
///
/// herdr-web switches a pane to message-level chat only when it finds scheme-A stream tokens
/// (`pane-registration.md` §2A). Jack advertises those only when it will actually publish the
/// `stream-json` messages, and that needs BOTH `--input-format stream-json` and
/// `--output-format stream-json` (main.rs — the `serve_stream` decision, #350). Two coupled flags
/// a deployment must remember to pair, and a pane that omits either is silently a terminal pane
/// instead of a chat one. The verb supplies the pair, so the launcher cannot get it wrong, and the
/// rest of the invocation stays an ordinary `jack` command line.
///
/// ## What it deliberately does NOT do
///
/// It does not enter a mode of its own and does not touch a token the caller passed: the pair is
/// prepended and everything after `--` follows verbatim, so `--model`, `--permission-mode`,
/// `--session-id` and friends are the same arguments they would be with a bare invocation. Nor does
/// it register the pane — the session's own `herdr_launch::attach` does that once it knows a stream
/// will be served, so there is one registrar rather than two.
///
/// The formats are only prepended when the caller did not supply them, so an explicit
/// `--output-format text` is honoured (and then correctly advertises no stream).
///
/// On unix `exec` REPLACES this process rather than spawning a child, so signals, the exit code and
/// the TTY are the session's own — a wrapper that forked would need to forward all three. Windows
/// has no `exec`, so there it spawns and waits, returning the child's own exit code: the session is
/// still the only thing on the console, only this verb stays alive as its parent.
fn chat(args: &ChatArgs) -> ExitCode {
    // Both spellings clap accepts (`--flag value` and `--flag=value`), since the caller's own
    // args are opaque here.
    let has = |name: &str| {
        args.args
            .iter()
            .any(|a| a == name || a.starts_with(&format!("{name}=")))
    };
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    if !has("--input-format") {
        argv.push("--input-format".into());
        argv.push("stream-json".into());
    }
    if !has("--output-format") {
        argv.push("--output-format".into());
        argv.push("stream-json".into());
    }
    argv.extend(args.args.iter().map(std::ffi::OsString::from));

    let Ok(exe) = std::env::current_exe() else {
        eprintln!("jack: cannot resolve the running binary to start a chat pane");
        return ExitCode::from(1);
    };
    if args.dry_run {
        let rendered: Vec<String> = argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        println!(
            "{}",
            serde_json::json!({ "exe": exe.to_string_lossy(), "argv": rendered })
        );
        return ExitCode::SUCCESS;
    }

    let mut command = std::process::Command::new(&exe);
    command.args(&argv);
    // herdr identifies the agent in a pane from the foreground process name first, and falls back
    // to this environment hint (`platform/mod.rs` `parse_agent_env_hint`, Linux/macOS) only when
    // that fails. `jack` fails it: herdr's `lookup_agent` has no `jack` arm, so its `Agent` enum
    // never matches, and the pane would be detected as nothing at all.
    //
    // The label set here is therefore the one herdr CAN resolve. It is also the label the bundled
    // agent-kind file lists as its alias and installs under, so the two meet: the pane is
    // recognised, and the screen rules that then apply are Jack's own.
    command.env("HERDR_AGENT", "claude");

    // On unix this only returns on failure — a successful `exec` does not come back.
    #[cfg(unix)]
    {
        let err = command.exec();
        eprintln!("jack: could not start the chat session: {err}");
        ExitCode::from(1)
    }

    #[cfg(not(unix))]
    match command.status() {
        Ok(status) => match status.code() {
            Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
            None => ExitCode::from(1),
        },
        Err(err) => {
            eprintln!("jack: could not start the chat session: {err}");
            ExitCode::from(1)
        }
    }
}

/// `$HERDR_PANE_ID`, when it is set and non-empty — the first guess, never the truth.
fn env_pane() -> Option<String> {
    std::env::var("HERDR_PANE_ID")
        .ok()
        .filter(|v| !v.is_empty())
}

fn register(args: &RegisterArgs) -> ExitCode {
    // `--pane` is an explicit instruction and is obeyed as given. The env is only a FIRST GUESS:
    // `herdr pane move` relocates a pane without restarting the process inside it, so
    // `$HERDR_PANE_ID` goes stale and registering into it puts the session on a pane nobody is
    // looking at — status, cards and notifications included (#295).
    let explicit = args.pane.clone();
    let guess = explicit.clone().or_else(env_pane);

    if args.interval_secs == 0 || args.interval_secs.saturating_mul(1000) >= args.ttl_ms {
        eprintln!(
            "jack: `--interval-secs` must be at least 1 and shorter than `--ttl-ms` \
             (got {}s against {}ms); a refresh that does not beat the TTL lets the \
             advertisement lapse",
            args.interval_secs, args.ttl_ms
        );
        return ExitCode::from(1);
    }

    let bin = args.bin.clone().or_else(|| {
        std::env::var("HERDR_BIN_PATH")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });

    // An explicit `--pane` is obeyed as given. Otherwise ask herdr which pane holds this process,
    // and treat the env as nothing more than a first guess (#295). `--dry-run` stays offline: it
    // renders the envelope without touching herdr, so the guess is all it can use.
    let pane = match explicit {
        Some(pane) => Some(pane),
        None if args.dry_run => guess.clone(),
        None => match bin
            .as_deref()
            .map(|bin| live_pane::resolve(bin, guess.as_deref()))
        {
            // A binary that cannot be run at all is reported rather than silently degrading to a
            // stale guess — the resolve arms below only cover a herdr that RAN.
            Some(Err(e)) => {
                eprintln!("jack: {e}");
                return ExitCode::from(1);
            }
            Some(Ok(live)) => live,
            None => guess.clone(),
        },
    };
    let Some(pane) = pane else {
        eprintln!("jack: `herdr register` needs a pane id: set HERDR_PANE_ID or pass --pane");
        return ExitCode::from(1);
    };

    let mut registration = PaneRegistration::new(pane, args.source.clone());
    registration.session = args.session.clone();
    registration.build = Some(
        args.build
            .clone()
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
    );
    registration.ttl_ms = args.ttl_ms;
    if let Some(sock) = &args.sock {
        registration.stream = Some(StreamAdvert {
            sock: sock.clone(),
            session: args.stream_session.clone(),
        });
    }

    if args.dry_run {
        // The envelope exactly as it would be sent, without touching herdr. `argv` also runs the
        // socket checks, so a dead `--sock` is refused here rather than at the wire.
        let argv = match bin.as_deref() {
            Some(bin) => registration.argv(bin),
            // No binary configured: render against a placeholder, the envelope is unchanged.
            None => registration.argv(std::path::Path::new("herdr")),
        };
        let argv = match argv {
            Ok(argv) => argv,
            Err(e) => {
                eprintln!("jack: {e}");
                return ExitCode::from(1);
            }
        };
        let rendered: Vec<String> = argv
            .iter()
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        let doc = serde_json::json!({
            "calls": 1,
            "argv": rendered,
            "tokens": registration.tokens(),
            "ttl_ms": registration.ttl_ms,
        });
        println!("{doc}");
        return ExitCode::SUCCESS;
    }

    let Some(bin) = bin else {
        eprintln!(
            "jack: `herdr register` needs the herdr binary: set HERDR_BIN_PATH or pass --bin"
        );
        return ExitCode::from(1);
    };

    let mut registrar = Registrar::new(bin.clone(), registration.clone());
    let mut pane = registrar.registration().pane_id.clone();
    let interval = std::time::Duration::from_secs(args.interval_secs);
    let mut reported_once = false;

    loop {
        match registrar.refresh_once() {
            Ok(Outcome::Reported) => {
                if !reported_once {
                    let tokens = registrar.registration().tokens().len();
                    println!(
                        "jack: registered pane {pane} ({tokens} tokens, ttl {}ms, refresh {}s)",
                        registrar.registration().ttl_ms,
                        args.interval_secs
                    );
                    reported_once = true;
                }
            }
            Ok(Outcome::PaneGone) => {
                // `pane move` makes the old id unknown without ending the session, so a gone
                // pane is the FIRST thing a move looks like. Re-resolve before giving up: only a
                // pane that holds no process of ours is genuinely gone (#295).
                let relocated = match live_pane::resolve(&bin, Some(&pane)) {
                    Ok(Some(live)) if live != pane => Some(live),
                    Ok(_) => None,
                    // A herdr that cannot be run is not a gone pane; it is this refresh's error.
                    Err(e) => {
                        eprintln!("jack: {e}");
                        return ExitCode::from(1);
                    }
                };
                let Some(live) = relocated else {
                    if reported_once {
                        eprintln!("jack: pane {pane} is gone; registration stopped");
                        return ExitCode::SUCCESS;
                    }
                    eprintln!("jack: herdr did not find pane {pane}; nothing was registered");
                    return ExitCode::from(1);
                };
                eprintln!("jack: pane moved {pane} -> {live}; re-registering there");
                let mut moved = registrar.registration().clone();
                moved.pane_id = live.clone();
                registrar = Registrar::new(bin.clone(), moved);
                pane = live;
                // `reported_once` stays set: the session is already registered, just elsewhere,
                // so the first success on the new pane is not re-announced as a fresh one.
                continue;
            }
            Err(e) => {
                eprintln!("jack: {e}");
                return ExitCode::from(1);
            }
        }
        if args.once {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(interval);
    }
}
