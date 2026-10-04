//! # jack — command-line entry point
//!
//! Parses argv and wires the pieces together into a running agent (plan §5: `jack-cli`
//! owns "arg parsing, wiring, entrypoint -> `jack`").
//!
//! ## Skeleton scope (issue #16)
//!
//! This is the contract-first skeleton: it stands up the binary and the argument
//! *surface* the rest of the workspace is wired against, and stops there. It performs
//! **no** turn — the agent loop lands at M1, at which point `main` will build an
//! [`jack_core::Agent`] over a [`jack_provider::Provider`] adapter and drive it through
//! the chosen renderer.
//!
//! The full flag grammar and its byte-exact `--help`/`--version`/diagnostic output are
//! pinned separately by `docs/spec/core/cli-surface.md` (issue #1) and are reproduced
//! verbatim there — this skeleton deliberately declares only the subset needed to prove
//! the workspace links, so it invents no behavior.
//!
//! ## Clean-room note
//!
//! Nothing here reproduces a reference behavior; the *surface* it will match is captured
//! as fixtures against the running reference CLI (see `conformance/fixtures/core/`), not
//! read from its source.

use clap::Parser;
use std::process::ExitCode;

/// Jack — a clean-room, provider-agnostic agentic CLI.
#[derive(Debug, Parser)]
#[command(name = "jack", version, about = "Jack, a fork of Claude Code")]
struct Cli {
    /// Print the response and exit, rather than starting an interactive session.
    #[arg(short = 'p', long)]
    print: bool,

    /// The prompt to run. A leading non-option token is treated as a prompt, not a
    /// subcommand (see `docs/spec/core/cli-surface.md` §2).
    prompt: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    // Skeleton: the parsed surface is accepted but not yet acted on. The M1 walking
    // skeleton replaces this with the agent loop wired through jack-core.
    let _ = (&cli.print, &cli.prompt);

    ExitCode::SUCCESS
}
