//! #562 point 6 — the **opt-in "verify my judge"** command: run the bundled Hunch's own
//! `qualify` over the configured judge model and provider, and report what it measured.
//!
//! Why this exists: #562 auto-selects a Hunch judging mode per provider from a probe. When the
//! selection and the judge disagree, the user currently finds out from a confusing turn. `qualify`
//! is Hunch's own answer to "does this model actually work as a judge on this endpoint" — it runs
//! the labelled look-alike pairs, reports accuracy / ECE / flip rate, and exits non-zero when the
//! model does not qualify. This module is the seam that runs it from Jack.
//!
//! # Opt-in, and gated
//!
//! Two independent gates, both required:
//!
//! 1. **It is a command.** Nothing on the turn path calls this: `qualify` sends hundreds of real
//!    requests to the user's provider and takes minutes. It runs only when the user asks.
//! 2. **It is behind `JACK_JUDGE_PROVIDER_AUTO`** ([`crate::judge_provider`]). #562's standing rule
//!    is that a Hunch integration stays behind a flag until it wins an A/B, so this shares the
//!    provider-auto flag rather than minting a second switch for one feature. Off, the command
//!    refuses and names the flag; it never silently does nothing.
//!
//! # Why `qualify` and not `probe`
//!
//! They answer different questions and are not substitutes. `probe` asks **what the endpoint can
//! do** (logprobs? constraint honoured? which mode?) and is cheap; [`crate::hunch_probe`] caches
//! that answer for the turn path. `qualify` asks **whether this model is accurate enough to judge**
//! by actually judging, and is expensive. Substituting one for the other would either hide a
//! quality failure behind a capability yes, or spend minutes answering a question the probe already
//! answered.
//!
//! # The spawn is not re-implemented here
//!
//! The child is spawned through [`crate::hunch_probe::run_child`] — the same discipline
//! `CommandProbe` uses: direct `Command::new(<jack-hunch>)`, the `HUNCH_MODE` scrub, the `ETXTBSY`
//! retry, and a bounded wait with concurrently drained pipes. A second spawn implementation here
//! would drift from that one, and the drift would show up as a wedged turn.
//!
//! # Read from the child's own verdict, not from a guess
//!
//! [`classify_qualify`] reads the markers Hunch prints and the exit code it returns, and
//! distinguishes four things that are easy to conflate:
//!
//! * **qualified** — every model passed (exit 0, `ALL QUALIFIED`);
//! * **not qualified** — Hunch measured the model and it fell short (exit 1, `NOT ALL QUALIFIED`);
//! * **unavailable** — the backend could not be reached, or no model was configured (exit 2). This
//!   is *not* a judge failure: nothing was measured, so reporting "qualifies: no" would be a
//!   verdict Jack has no evidence for;
//! * **failed** — the child claimed success (or some other failure) without either marker, which is
//!   a broken child rather than a broken judge.

use std::path::Path;

use crate::hunch_probe::{run_child, ChildRun};

/// The upstream verb. Present in the bundled v2.3.0 (`hunch/qualify.py`, dispatched by
/// `scripts/hunch-zipapp-main.py`), and in v2.1.0/v2.2.0 before it — so this does **not** depend on the
/// v2.3.0 bump the way `probe` does.
pub const QUALIFY_VERB: &str = "qualify";

/// How long `qualify` may run before the child is killed.
///
/// Deliberately much larger than [`crate::hunch_probe::DEFAULT_PROBE_TIMEOUT_MS`]: `probe` asks the
/// endpoint one question, whereas `qualify` runs the labelled pairs (two runs plus a vague run)
/// against every configured model. Minutes are normal, and this is an explicit user command, so
/// killing it at the probe's 30 s would make it useless. [`QualifyRequest::timeout_ms`] overrides.
pub const DEFAULT_QUALIFY_TIMEOUT_MS: u64 = 600_000;

/// What the caller asks for. Every field defaults to "whatever the environment says", so a bare
/// `judge verify` verifies the judge the session would actually use.
#[derive(Debug, Clone, Default)]
pub struct QualifyRequest {
    /// The `jack-hunch` executable or zipapp to spawn. `None` is [`QualifyOutcome::NoChild`].
    pub child: Option<std::path::PathBuf>,
    /// Models to qualify. Empty means Hunch's own default (every configured model).
    pub models: Vec<String>,
    /// One named run instead of two (no stability check). Faster, and weaker evidence.
    pub quick: bool,
    /// How long the child may take before it is killed. `0` falls back to the default.
    pub timeout_ms: u64,
    /// Environment set on the child above the inherited environment.
    pub extra_env: Vec<(String, String)>,
}

impl QualifyRequest {
    /// A request for `child` with the default timeout, no explicit models, and no extra env.
    #[must_use]
    pub fn new(child: Option<std::path::PathBuf>) -> Self {
        Self {
            child,
            models: Vec::new(),
            quick: false,
            timeout_ms: DEFAULT_QUALIFY_TIMEOUT_MS,
            extra_env: Vec::new(),
        }
    }

    /// The child's argument vector: the verb, the models, then `--quick` when asked.
    ///
    /// Built here rather than at the spawn so the shape is assertable without running anything —
    /// and so a test can pin that the verb is `qualify` and never `probe`.
    #[must_use]
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![QUALIFY_VERB.to_string()];
        args.extend(self.models.iter().cloned());
        if self.quick {
            args.push("--quick".to_string());
        }
        args
    }
}

/// What one `qualify` run established.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QualifyOutcome {
    /// Every model qualified: Hunch measured it and it cleared the criteria.
    Qualified(QualifyReport),
    /// Hunch measured at least one model and it fell short. The report carries its summary.
    NotQualified(QualifyReport),
    /// Nothing was measured — the backend was unreachable or no model was configured (exit 2).
    /// **Not** a judgement failure; the distinction matters, so it is its own variant.
    Unavailable(String),
    /// No child path was configured, so there was nothing to ask.
    NoChild,
    /// The child exists but could not be started.
    Spawn(String),
    /// The child ran and produced a verdict Jack could not read, or the wait failed.
    Failed(String),
}

impl QualifyOutcome {
    /// Whether the judge was measured and passed.
    #[must_use]
    pub fn qualified(&self) -> bool {
        matches!(self, Self::Qualified(_))
    }

    /// The report, when the run produced one. An unavailable backend and a broken child are both
    /// `None`.
    #[must_use]
    pub fn report(&self) -> Option<&QualifyReport> {
        match self {
            Self::Qualified(report) | Self::NotQualified(report) => Some(report),
            _ => None,
        }
    }

    /// A one-line verdict, for the command's own output and for a debug sink.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Qualified(report) => format!("judge qualifies — {}", report.summary),
            Self::NotQualified(report) => format!("judge does NOT qualify — {}", report.summary),
            Self::Unavailable(detail) => {
                format!("could not verify the judge: the backend was unavailable: {detail}")
            }
            Self::NoChild => {
                "could not verify the judge: no judge child is configured (JACK_JUDGE_CHILD)"
                    .to_string()
            }
            Self::Spawn(err) => {
                format!("could not verify the judge: the child failed to start: {err}")
            }
            Self::Failed(err) => format!("could not verify the judge: {err}"),
        }
    }

    /// The process exit code this outcome implies: `0` only for a qualified judge.
    ///
    /// A non-qualified *measurement* and an *unmeasurable* judge are both non-zero but not the
    /// same number, so a script can tell "your judge is not good enough" (`1`) from "I could not
    /// find out" (`2`).
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Qualified(_) => 0,
            Self::NotQualified(_) => 1,
            _ => 2,
        }
    }
}

/// The parsed shape of a completed `qualify` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualifyReport {
    /// Hunch's own trailing verdict line (`ALL QUALIFIED: …` / `NOT ALL QUALIFIED: …`), which names
    /// each model and its result. This is the readable summary, kept verbatim rather than
    /// re-derived so Jack cannot disagree with the tool it asked.
    pub summary: String,
    /// The child's full stdout, trimmed and capped, for a reader who wants the per-model detail.
    pub detail: String,
}

/// Markers Hunch prints. Note their nesting: `NOT ALL QUALIFIED` **contains** `ALL QUALIFIED`, so
/// the negative must be tested first or every failing run would read as a pass.
const ALL_QUALIFIED: &str = "ALL QUALIFIED";
const NOT_ALL_QUALIFIED: &str = "NOT ALL QUALIFIED";

/// Turn one finished `qualify` child into an outcome.
///
/// The exit code and the marker must agree, and neither alone is trusted:
///
/// * exit **0** with `ALL QUALIFIED` ⇒ [`QualifyOutcome::Qualified`];
/// * exit **1** with `NOT ALL QUALIFIED` ⇒ [`QualifyOutcome::NotQualified`];
/// * exit **2** ⇒ [`QualifyOutcome::Unavailable`] — Hunch's own exit for "cannot reach the backend"
///   and "no models configured", which is an absence of evidence, not a failing judge;
/// * anything else ⇒ [`QualifyOutcome::Failed`]. Exit 0 with no marker is the case worth naming: a
///   child that claims success and says nothing usable is broken, and reading that as "qualified"
///   would report a check that never happened.
#[must_use]
pub fn classify_qualify(output: &std::process::Output) -> QualifyOutcome {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code();
    // The verdict line is the LAST line Hunch prints; scan from the end so a per-model report that
    // happens to contain the same words earlier cannot be picked up instead.
    let summary = stdout
        .lines()
        .rev()
        .find(|line| line.contains(ALL_QUALIFIED))
        .map(|line| line.trim().to_string())
        .unwrap_or_default();
    // `NOT ALL QUALIFIED` CONTAINS `ALL QUALIFIED`, so the negative test must come first or every
    // failing run would read as a pass.
    if code == Some(2) {
        // Hunch writes the cause ("cannot reach the backend: …", "no models configured: …") to
        // stdout in this case; fall back to stderr so an unexpected shape still says something.
        let cause = if stdout.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        return QualifyOutcome::Unavailable(truncate(cause, 400));
    }
    if summary.contains(NOT_ALL_QUALIFIED) {
        return QualifyOutcome::NotQualified(QualifyReport {
            summary,
            detail: truncate(stdout.trim(), 2_000),
        });
    }
    if summary.contains(ALL_QUALIFIED) {
        return QualifyOutcome::Qualified(QualifyReport {
            summary,
            detail: truncate(stdout.trim(), 2_000),
        });
    }
    // No verdict line: nothing was established, so this is a broken run rather than a verdict.
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    QualifyOutcome::Failed(format!(
        "`{QUALIFY_VERB}` produced no verdict (status {}){}",
        code.map_or_else(|| "signal".to_string(), |code| code.to_string()),
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {}", truncate(detail, 400))
        }
    ))
}

/// Run `qualify` and classify it. Never panics; every failure is an outcome the caller can print.
#[must_use]
pub fn run(request: &QualifyRequest) -> QualifyOutcome {
    let args = request.args();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let timeout_ms = if request.timeout_ms == 0 {
        DEFAULT_QUALIFY_TIMEOUT_MS
    } else {
        request.timeout_ms
    };
    match run_child(
        request.child.as_deref(),
        &args,
        &request.extra_env,
        timeout_ms,
    ) {
        ChildRun::NoChild => QualifyOutcome::NoChild,
        ChildRun::Spawn(err) => QualifyOutcome::Spawn(err),
        ChildRun::Wait(err) => QualifyOutcome::Failed(format!("qualify child: {err}")),
        ChildRun::Output(output) => classify_qualify(&output),
    }
}

/// The gate for this command: `JACK_JUDGE_PROVIDER_AUTO` ([`crate::judge_provider`]).
///
/// #562's rule is that a Hunch integration stays behind a flag until it wins an A/B. This shares
/// the provider-auto flag rather than minting a second switch, because the thing being verified is
/// exactly that integration — and one flag keeps the whole surface behind one decision. The truthy
/// set is the shared one (`{1,true,yes,on}`, case-insensitive), so `provider_auto_enabled_from` is
/// the single implementation and this is only its name for this call site.
#[must_use]
pub fn verify_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    crate::judge_provider::provider_auto_enabled_from(get)
}

/// The gate, read from the process environment.
#[must_use]
pub fn verify_enabled() -> bool {
    verify_enabled_from(jack_config::env_first_set)
}

/// The environment `qualify` needs, built from Jack's own names with Hunch's own taking precedence.
///
/// `qualify` reads its endpoint through its ordinary settings loader (`HUNCH_BACKEND_URL` /
/// `HUNCH_BACKEND_KEY` / `HUNCH_BACKEND_MODEL`, else a `hunch.toml`), and it is invoked **without**
/// `--config` — that flag is the judge-child protocol on this zipapp, not a settings path for
/// subcommands. So the backend reaches it exactly as it reaches the judge spawn:
///
/// 1. an explicit `HUNCH_BACKEND_*` in the inherited environment is never overwritten;
/// 2. otherwise Jack's `JACK_BASE_URL` / `JACK_API_KEY` fill the URL and key
///    ([`crate::judge_child`]'s mapping, reused rather than copied);
/// 3. the model comes from `JACK_JUDGE_MODEL`, then `JACK_MODEL`, and only when the deployment has
///    not named its own.
///
/// Only missing names are returned, so applying this over the inherited environment cannot change a
/// value the deployment set deliberately.
#[must_use]
pub fn qualify_env(get: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let named = |key: &str| get(key).filter(|value| !value.trim().is_empty());
    let mut env: Vec<(String, String)> = crate::judge_child::inherited_backend_env(&get)
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    if named(crate::judge_child::HUNCH_BACKEND_MODEL_ENV).is_none() {
        if let Some(model) = jack_config::first_set(&get, jack_config::JUDGE_MODEL_KEYS)
            .or_else(|| jack_config::first_set(&get, jack_config::MODEL_KEYS))
        {
            env.push((
                crate::judge_child::HUNCH_BACKEND_MODEL_ENV.to_string(),
                model,
            ));
        }
    }
    env
}

/// The first `max` chars of `text`, marked when cut.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

/// Whether `path` names a child that exists — used by the command to keep its own message precise
/// rather than reporting a spawn error for a path that was never there.
#[must_use]
pub fn child_available(child: Option<&Path>) -> bool {
    child.is_some_and(Path::is_file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Output;

    /// A scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jack-judge-qualify-{tag}-{}-{}",
                std::process::id(),
                next_seq()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn next_seq() -> usize {
        SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    /// A scratch executable that runs `script` under `/bin/sh`.
    #[cfg(unix)]
    fn scratch_child(scratch: &Scratch, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch.0.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write child");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod child");
        path
    }

    /// A synthetic `Output`, so classification is testable with no child at all.
    #[cfg(unix)]
    fn output(code: i32, stdout: &str, stderr: &str) -> Output {
        use std::os::unix::process::ExitStatusExt;
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// The flag discipline, copied from
    /// `judge_provider::the_flag_is_off_by_default_and_needs_an_explicit_truthy_value` (#562): the
    /// command is inert until an explicit truthy value turns it on.
    #[test]
    fn the_command_is_off_by_default_and_needs_an_explicit_truthy_value() {
        assert!(
            !verify_enabled_from(|_| None),
            "absent ⇒ the command refuses"
        );
        assert!(
            !verify_enabled_from(|_| Some(String::new())),
            "empty ⇒ the command refuses"
        );
        for on in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(
                verify_enabled_from(|_| Some(on.into())),
                "{on:?} must turn the command on"
            );
        }
        for off in ["0", "false", "no", "off", "maybe", "verify"] {
            assert!(
                !verify_enabled_from(|_| Some(off.into())),
                "{off:?} must leave the command refusing"
            );
        }
    }

    /// The verb is `qualify`. Pinning it here is what stops a later edit from quietly swapping in
    /// `probe`, which answers a different question (see the module docs).
    #[test]
    fn the_request_asks_for_qualify_and_never_probe() {
        let request = QualifyRequest::new(None);
        assert_eq!(request.args(), vec!["qualify".to_string()]);
        assert_ne!(request.args()[0], "probe");
        let mut with_models = request.clone();
        with_models.models = vec!["gemma-3-27b".to_string()];
        with_models.quick = true;
        assert_eq!(
            with_models.args(),
            vec!["qualify", "gemma-3-27b", "--quick"],
            "models precede the flag"
        );
    }

    #[test]
    fn an_all_qualified_run_is_measured_and_passing() {
        let outcome = classify_qualify(&output(0, "model a …\n\nALL QUALIFIED: a=yes\n", ""));
        assert!(outcome.qualified(), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 0);
        let report = outcome.report().expect("a measured run carries a report");
        assert_eq!(report.summary, "ALL QUALIFIED: a=yes");
        assert!(outcome.summary().contains("qualifies"));
    }

    /// The negative marker CONTAINS the positive one. A failing run must not read as a pass.
    #[test]
    fn a_partial_run_is_measured_and_failing() {
        let outcome = classify_qualify(&output(
            1,
            "model a …\nNOT ALL QUALIFIED: a=yes, b=no\n",
            "",
        ));
        assert!(!outcome.qualified(), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 1, "not-qualified is its own code");
        assert_eq!(
            outcome.report().expect("report").summary,
            "NOT ALL QUALIFIED: a=yes, b=no"
        );
        assert!(outcome.summary().contains("does NOT qualify"));
    }

    /// Exit 2 is "nothing was measured", which is not the same claim as "the judge is bad".
    #[test]
    fn an_unreachable_backend_is_unavailable_rather_than_a_failing_judge() {
        let outcome = classify_qualify(&output(
            2,
            "cannot reach the backend: connection refused\n",
            "",
        ));
        assert!(!outcome.qualified(), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 2, "unmeasurable is not code 1");
        assert!(outcome.report().is_none(), "nothing was measured");
        match &outcome {
            QualifyOutcome::Unavailable(detail) => {
                assert!(detail.contains("connection refused"), "{detail:?}");
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
    }

    /// A child that claims success and says nothing usable is broken — never "qualified".
    #[test]
    fn a_successful_exit_with_no_verdict_is_failed_not_qualified() {
        let outcome = classify_qualify(&output(0, "starting\n", ""));
        assert!(!outcome.qualified(), "{outcome:?}");
        assert!(matches!(outcome, QualifyOutcome::Failed(_)), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 2);
    }

    #[test]
    fn no_child_is_reported_as_no_child() {
        let outcome = run(&QualifyRequest::new(None));
        assert_eq!(outcome, QualifyOutcome::NoChild);
        assert!(
            outcome.summary().contains("JACK_JUDGE_CHILD"),
            "{outcome:?}"
        );
        assert_eq!(outcome.exit_code(), 2);
    }

    /// End to end through the real spawn seam: the child receives the verb, then the model, and a
    /// passing verdict comes back. This is what makes the classifier's tests more than string
    /// matching on a fixture — and it pins the argv order, which is the contract the zipapp's own
    /// `qualify [models…] [--quick]` parser depends on.
    #[test]
    #[cfg(unix)]
    fn a_pass_comes_back_from_a_real_child_process() {
        let scratch = Scratch::new("pass");
        // Echoes its whole argv into the verdict line, so the assertion below reads the argument
        // vector the child actually received rather than what the caller believed it sent.
        let child = scratch_child(
            &scratch,
            "hunch-qualify-ok",
            r#"printf 'argv: %s\n' "$*"; printf 'ALL QUALIFIED: %s=yes\n' "$2""#,
        );
        let mut request = QualifyRequest::new(Some(child));
        request.models = vec!["stub-model".to_string()];
        let outcome = run(&request);
        assert!(outcome.qualified(), "{outcome:?}");
        let report = outcome.report().expect("report");
        assert_eq!(
            report.summary, "ALL QUALIFIED: stub-model=yes",
            "the model must arrive SECOND — the verb occupies $1"
        );
        assert!(
            report.detail.contains("argv: qualify stub-model"),
            "the child must be invoked as `qualify <model>`: {:?}",
            report.detail
        );
    }

    /// A failing measurement is a real verdict: exit 1, and the failure text is carried through.
    #[test]
    #[cfg(unix)]
    fn a_failing_measurement_comes_back_from_a_real_child_process() {
        let scratch = Scratch::new("fail");
        let child = scratch_child(
            &scratch,
            "hunch-qualify-no",
            "printf 'accuracy 84.0 (min 90.0)\\nNOT ALL QUALIFIED: stub-model=no\\nexit 1'",
        );
        let outcome = run(&QualifyRequest::new(Some(child)));
        assert!(!outcome.qualified(), "{outcome:?}");
        assert_eq!(outcome.exit_code(), 1);
        assert!(outcome
            .report()
            .expect("report")
            .summary
            .contains("stub-model=no"));
    }

    /// The endpoint reaches the child through the environment, and the deployment's own explicit
    /// value is never overwritten.
    #[test]
    #[cfg(unix)]
    fn the_child_sees_the_backend_the_configuration_names() {
        let scratch = Scratch::new("env");
        // Echoes the endpoint it was handed, then still prints a verdict so the outcome parses.
        let child = scratch_child(
            &scratch,
            "hunch-qualify-env",
            r#"printf 'url=%s model=%s\nALL QUALIFIED: x=yes\n' "${HUNCH_BACKEND_URL:-unset}" "${HUNCH_BACKEND_MODEL:-unset}""#,
        );
        let get = |key: &str| match key {
            "JACK_BASE_URL" => Some("https://openrouter.ai/api/v1".to_string()),
            "JACK_JUDGE_MODEL" => Some("stub-model".to_string()),
            _ => None,
        };
        let mut request = QualifyRequest::new(Some(child));
        request.extra_env = qualify_env(get);
        let outcome = run(&request);
        let detail = outcome.report().expect("report").detail.clone();
        assert!(
            detail.contains("url=https://openrouter.ai/api/v1"),
            "the backend URL must reach the child: {detail:?}"
        );
        assert!(
            detail.contains("model=stub-model"),
            "the judge model must reach the child: {detail:?}"
        );

        // An explicit HUNCH_BACKEND_* in the deployment's environment wins over Jack's fallbacks.
        let explicit = |key: &str| match key {
            "HUNCH_BACKEND_URL" => Some("https://my.own/v1".to_string()),
            "JACK_BASE_URL" => Some("https://openrouter.ai/api/v1".to_string()),
            _ => None,
        };
        let env = qualify_env(explicit);
        assert_eq!(
            env.iter()
                .find(|(name, _)| name == "HUNCH_BACKEND_URL")
                .map(|(_, value)| value.as_str()),
            None,
            "a deployment's own HUNCH_BACKEND_URL must not be added/overwritten: {env:?}"
        );
    }

    #[test]
    fn a_child_path_that_is_not_there_is_not_reported_as_available() {
        assert!(!child_available(None));
        assert!(!child_available(Some(Path::new("/nonexistent/jack-hunch"))));
    }
}
