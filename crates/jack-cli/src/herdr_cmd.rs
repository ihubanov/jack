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
use jack_herdr::registration::{
    Outcome, PaneRegistration, Registrar, StreamAdvert, DEFAULT_REFRESH_SECS, DEFAULT_TTL_MS,
};
use std::path::PathBuf;
use std::process::ExitCode;

/// `jack herdr` subcommands.
#[derive(Debug, Subcommand)]
pub enum HerdrCommand {
    /// Advertise this pane's tokens to herdr, refreshing before the TTL expires.
    Register(RegisterArgs),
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

    /// Token TTL in milliseconds (spec ceiling 86 400 000).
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
    }
}

fn register(args: &RegisterArgs) -> ExitCode {
    let pane = args.pane.clone().or_else(|| {
        std::env::var("HERDR_PANE_ID")
            .ok()
            .filter(|v| !v.is_empty())
    });
    let Some(pane) = pane else {
        eprintln!("jack: `herdr register` needs a pane id: set HERDR_PANE_ID or pass --pane");
        return ExitCode::from(1);
    };

    if args.interval_secs == 0 || args.interval_secs.saturating_mul(1000) >= args.ttl_ms {
        eprintln!(
            "jack: `--interval-secs` must be at least 1 and shorter than `--ttl-ms` \
             (got {}s against {}ms); a refresh that does not beat the TTL lets the \
             advertisement lapse",
            args.interval_secs, args.ttl_ms
        );
        return ExitCode::from(1);
    }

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

    let bin = args.bin.clone().or_else(|| {
        std::env::var("HERDR_BIN_PATH")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });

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

    let registrar = Registrar::new(bin, registration);
    let pane = registrar.registration().pane_id.clone();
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
                if reported_once {
                    eprintln!("jack: pane {pane} is gone; registration stopped");
                    return ExitCode::SUCCESS;
                }
                eprintln!("jack: herdr did not find pane {pane}; nothing was registered");
                return ExitCode::from(1);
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
