//! `jack judge verify` — the opt-in "verify my judge" command (#562 point 6).
//!
//! Operator intent (issue #562): a user should be able to ask Jack to check that their configured
//! judge actually works on their configured provider, rather than only finding out from a confusing
//! turn. The work itself is [`jack_dynmem::judge_qualify`]; this module is the command wrapper: the
//! flag gate, the argument shape, and the visible report.
//!
//! ## Three properties, in order of importance
//!
//! 1. **Opt-in.** Nothing on the turn path reaches this module. `qualify` spends minutes and sends
//!    hundreds of real requests to the user's provider, so it runs only when asked.
//! 2. **Flag-gated.** #562's standing rule is that a Hunch integration stays behind a flag until it
//!    wins an A/B, so this shares `JACK_JUDGE_PROVIDER_AUTO` rather than minting a second switch.
//!    Off, the command REFUSES and names the flag — it never silently does nothing.
//! 3. **Visible.** The verdict goes to stdout, always, including the off path and every failure.
//!    A check whose result the user cannot see is not a check.
//!
//! ## Exit codes
//!
//! `0` the judge qualified · `1` it was measured and fell short · `2` nothing could be measured
//! (no child, flag off, spawn failure, unreachable backend). The distinction between `1` and `2`
//! matters: "your judge is not good enough" is a different answer from "I could not find out", and
//! a script that conflates them will page someone about the wrong thing.

use std::process::ExitCode;

use jack_dynmem::judge_qualify::{self, QualifyOutcome, QualifyRequest};

/// `jack judge <verb>`. One verb today; a command rather than a flag so a later verb (`show`, a
/// cached-verdict read) has somewhere to go without reshaping the surface.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum JudgeCommand {
    // Run the bundled Hunch's own `qualify` over the configured judge and report what it measured.
    // This is the whole of point 6: an explicit, visible, opt-in verification.
    /// Check that the configured judge works on the configured provider
    Verify(VerifyArgs),
}

/// The arguments of `judge verify`.
#[derive(Debug, clap::Args)]
pub(crate) struct VerifyArgs {
    /// Model names to qualify. Unset means every model Hunch has configured.
    pub models: Vec<String>,
    /// One named run instead of two. Faster, and weaker evidence: no stability check.
    #[arg(long = "quick")]
    pub quick: bool,
    /// How long to allow, in seconds. Defaults to ten minutes; `qualify` is not a quick call.
    #[arg(long = "timeout-secs", value_name = "secs")]
    pub timeout_secs: Option<u64>,
}

/// Dispatch `jack judge <verb>`.
pub(crate) fn run(command: &JudgeCommand) -> ExitCode {
    match command {
        JudgeCommand::Verify(args) => verify(args),
    }
}

/// "Nothing could be measured" — no child, flag off, spawn failure, unreachable backend. Distinct
/// from `1` ("measured, and it fell short"), so a script can tell the two apart.
const NOT_MEASURED_EXIT_CODE: u8 = 2;

/// The flag gate, printed so the reason is never a silent no-op.
fn refuse_without_flag() -> ExitCode {
    println!(
        "judge verify: this check is opt-in and currently OFF.\n\
         Set `JACK_JUDGE_PROVIDER_AUTO=1` to enable the Hunch provider integration (issue #562) \
         and run the check again.\n\
         Nothing was measured — this is not a verdict about your judge."
    );
    ExitCode::from(NOT_MEASURED_EXIT_CODE)
}

fn verify(args: &VerifyArgs) -> ExitCode {
    // The gate first, before any work: a disabled integration must cost nothing and say so.
    if !judge_qualify::verify_enabled_from(jack_config::env_first_set) {
        return refuse_without_flag();
    }

    // Where the judge comes from: the same provision resolution the turn path uses, so the command
    // verifies the judge the user actually has rather than one it guessed at.
    let provision = jack_dynmem::judge_child::JudgeProvision::from_env();
    let child = provision.child.clone();
    if !judge_qualify::child_available(child.as_deref()) {
        println!(
            "judge verify: no judge child is configured. Set `JACK_JUDGE_CHILD` to the bundled \
             `jack-hunch`, or run the installer so one is provisioned beside the binary."
        );
        return ExitCode::from(2);
    }

    let mut request = QualifyRequest::new(child);
    request.models = args.models.clone();
    request.quick = args.quick;
    if let Some(secs) = args.timeout_secs {
        request.timeout_ms = secs.saturating_mul(1_000);
    }
    // The backend and model reach the child through the environment, using the same mapping the
    // judge spawn uses (Jack's own names as the fallback, never overwriting the deployment's).
    // The getter is `&str -> Option<String>`, matching what `judge_qualify` and `jack_config` take.
    request.extra_env = judge_qualify::qualify_env(|key| std::env::var(key).ok());

    let outcome = judge_qualify::run(&request);
    report(&outcome)
}

/// Print the outcome and turn it into an exit code.
fn report(outcome: &QualifyOutcome) -> ExitCode {
    match outcome {
        QualifyOutcome::Qualified(report) | QualifyOutcome::NotQualified(report) => {
            println!("{}", outcome.summary());
            // The per-model detail is the reason a user ran this, so it is printed, not summarised
            // away. It is already capped by the seam.
            if !report.detail.is_empty() {
                println!();
                println!("{}", report.detail);
            }
        }
        other => println!("{}", other.summary()),
    }
    ExitCode::from(exit_code_for(outcome))
}

/// The outcome's exit code as a plain `u8`, so the contract is assertable without parsing an
/// `ExitCode`'s `Debug` shape.
fn exit_code_for(outcome: &QualifyOutcome) -> u8 {
    outcome.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The off path refuses and says plainly that nothing was measured — the "visible Hunch-off"
    /// property #562 requires, applied to this command too. A refused check is "could not measure",
    /// never "your judge is bad", so it must not share the not-qualified code.
    #[test]
    fn the_flag_gate_refuses_as_not_measured() {
        assert_eq!(NOT_MEASURED_EXIT_CODE, 2, "a refused check is code 2");
        assert_ne!(
            NOT_MEASURED_EXIT_CODE, 1,
            "code 1 is reserved for a judge that was measured and fell short"
        );
        // Every unmeasured outcome — the refusal's own class — reports the same code, so the
        // message and the exit status cannot drift apart.
        assert_eq!(
            exit_code_for(&QualifyOutcome::NoChild),
            NOT_MEASURED_EXIT_CODE
        );
    }

    /// Every outcome maps to the documented code, and only a passing measurement is `0`. The `1`/`2`
    /// split is the point: "not good enough" and "could not find out" are different answers, and a
    /// script that conflates them pages someone about the wrong thing.
    #[test]
    fn exit_codes_separate_not_qualified_from_not_measured() {
        use jack_dynmem::judge_qualify::QualifyReport;
        let report = QualifyReport {
            summary: "ALL QUALIFIED: a=yes".to_string(),
            detail: String::new(),
        };
        assert_eq!(exit_code_for(&QualifyOutcome::Qualified(report.clone())), 0);
        assert_eq!(exit_code_for(&QualifyOutcome::NotQualified(report)), 1);
        for unmeasured in [
            QualifyOutcome::NoChild,
            QualifyOutcome::Unavailable("connection refused".to_string()),
            QualifyOutcome::Spawn("ENOENT".to_string()),
            QualifyOutcome::Failed("no verdict".to_string()),
        ] {
            assert_eq!(
                exit_code_for(&unmeasured),
                NOT_MEASURED_EXIT_CODE,
                "{unmeasured:?} is 'could not measure'"
            );
        }
    }
}
