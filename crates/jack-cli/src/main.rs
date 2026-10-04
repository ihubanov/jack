//! # jack — command-line entry point
//!
//! Parses argv and wires the pieces together into a running agent (plan §5: `jack-cli`
//! owns "arg parsing, wiring, entrypoint -> `jack`").
//!
//! The argument surface is pinned by `docs/spec/core/cli-surface.md` and graded against
//! `conformance/fixtures/core/`. Jack uses `clap`, but the *observable* strings are the
//! contract (§6), so `clap`'s error kinds are mapped to the reference's wording.
//!
//! `jack -p "<prompt>"` drives one turn end to end (M1) — see [`turn`], compiled under the
//! `live-transport` feature (it needs `reqwest`; the fleet's rustc-1.87 default build stays
//! green without it).
//!
//! ## Clean-room note
//!
//! The grammar and the turn's behavior are reproduced from the captured fixtures and spec
//! pages, never from the reference source tree.

use std::process::ExitCode;

use clap::error::{ContextKind, ErrorKind};
use clap::{ArgAction, Parser};

#[cfg(feature = "live-transport")]
mod turn;

/// Jack — a clean-room, provider-agnostic agentic CLI.
#[derive(Debug, Parser)]
#[command(
    name = "jack",
    about = "Jack, a fork of Claude Code",
    disable_version_flag = true
)]
struct Cli {
    /// Print the response and exit (non-interactive).
    #[arg(short = 'p', long)]
    print: bool,

    /// Output format: `text` (default), `json`, or `stream-json`.
    #[arg(long = "output-format", value_name = "format")]
    output_format: Option<String>,

    /// Model alias (`sonnet`, `opus`) or full name.
    #[arg(long, value_name = "model")]
    model: Option<String>,

    /// Output the version number. Accepts `-v`, `-V`, and `--version` (§3.1).
    #[arg(short = 'V', long, visible_short_alias = 'v', action = ArgAction::SetTrue)]
    version: bool,

    /// The prompt to run. A leading non-option token is a prompt, not a subcommand (§2).
    prompt: Option<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    match Cli::try_parse() {
        Ok(cli) => run(cli).await,
        Err(err) => report(err),
    }
}

/// Carry out a parsed invocation.
async fn run(cli: Cli) -> ExitCode {
    if cli.version {
        // Jack stamps its own version; byte-exact build-stamp parity is M8 (fixture pending).
        println!("jack {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Some(format) = &cli.output_format {
        if !matches!(format.as_str(), "text" | "json" | "stream-json") {
            eprintln!(
                "error: option '--output-format <format>' argument '{format}' is invalid. \
                 Allowed choices are text, json, stream-json."
            );
            return ExitCode::from(1);
        }
    }

    let Some(prompt) = cli.prompt else {
        // No prompt: the interactive (no-`-p`) path is the TUI's, not yet built at M1.
        return ExitCode::SUCCESS;
    };
    let format = cli.output_format.clone().unwrap_or_else(|| "text".into());
    let model = cli.model.clone();

    #[cfg(feature = "live-transport")]
    {
        let _ = cli.print;
        turn::run_turn(&prompt, &format, model.as_deref()).await
    }

    #[cfg(not(feature = "live-transport"))]
    {
        let _ = (prompt, format, model, cli.print);
        eprintln!(
            "error: this build was compiled without the live provider transport; \
             rebuild with `--features live-transport`"
        );
        ExitCode::from(1)
    }
}

/// Translate a `clap` parse failure into the reference's observable diagnostic (§6).
fn report(err: clap::Error) -> ExitCode {
    match err.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            let _ = err.print();
            ExitCode::SUCCESS
        }
        ErrorKind::UnknownArgument => {
            let arg = err
                .get(ContextKind::InvalidArg)
                .map(ToString::to_string)
                .unwrap_or_default();
            eprintln!("error: unknown option '{arg}'");
            ExitCode::from(1)
        }
        ErrorKind::InvalidValue | ErrorKind::WrongNumberOfValues => {
            let arg = err
                .get(ContextKind::InvalidArg)
                .map(ToString::to_string)
                .unwrap_or_default();
            let rendered = render_option(&arg);
            eprintln!("error: option '{rendered}' argument missing");
            ExitCode::from(1)
        }
        _ => {
            eprint!("{err}");
            ExitCode::from(1)
        }
    }
}

/// Render `--model` as `--model <model>` for the diagnostic, using the known value names.
fn render_option(flag: &str) -> String {
    match flag {
        "--model" => "--model <model>".into(),
        "--output-format" => "--output-format <format>".into(),
        other => other.to_string(),
    }
}
