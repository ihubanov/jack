//! # jack — command-line entry point
//!
//! Parses argv and wires the pieces together into a running agent (plan §5: `jack-cli`
//! owns "arg parsing, wiring, entrypoint -> `jack`").
//!
//! The argument surface is pinned by `docs/spec/core/cli-surface.md` (issue #1) and graded
//! against `conformance/fixtures/core/`. Jack uses `clap`, but the *observable* strings are
//! the contract (§6): the reference's diagnostics (`error: unknown option '…'`,
//! `error: option '…' argument missing`, `… Allowed choices are …`) are reproduced here by
//! mapping `clap`'s error kinds, not by accepting `clap`'s own wording.
//!
//! ## Clean-room note
//!
//! The grammar is reproduced from the captured fixtures and spec page, never from the
//! reference source tree.

use std::process::ExitCode;

use clap::error::{ContextKind, ErrorKind};
use clap::{ArgAction, Parser};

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

fn main() -> ExitCode {
    match Cli::try_parse() {
        Ok(cli) => run(cli),
        Err(err) => report(err),
    }
}

/// Carry out a parsed invocation.
fn run(cli: Cli) -> ExitCode {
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

    // The turn itself is wired in with the live streamed path (M1 #29/#33).
    let _ = (cli.print, cli.model, cli.prompt);
    ExitCode::SUCCESS
}

/// Translate a `clap` parse failure into the reference's observable diagnostic (§6).
fn report(err: clap::Error) -> ExitCode {
    match err.kind() {
        // `--help` / `-h` (and help-on-missing) are not failures: print and exit 0.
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
        // An option that needs a value and got none (`--model` with nothing after it).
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
