//! # Per-mode conformance for #562's judge-mode auto-select, against local stubs
//!
//! Each Hunch judging mode gets one test: the decision table must select it from a **stubbed
//! provider measurement**, and the `HUNCH_*` fragments handed to the child must be the exact ones
//! that mode needs. The stubs are canned `hunch.probe/1` payloads plus a hand-built
//! [`ProviderProbe`], so the whole binary runs with no network, no child, and no key.
//!
//! ## What this proves, and what it deliberately does not
//!
//! It proves Jack's own half: `classify_provision` → the (a)–(e) table → the selected mode, the
//! body/env fragments, the visible-off path, the separate-judge-model advice, and that the judge
//! model is the model the probe describes.
//!
//! It does **not** prove that a hosted vendor accepts what Jack shaped, nor anything about
//! judgement accuracy. Those need a paid key and are tracked separately on #562; a stub that
//! asserted them would be asserting its own fixture.
//!
//! The payloads mirror real `hunch probe --json` output, so a change to the fields the probe
//! actually emits breaks these tests rather than passing silently.

use jack_dynmem::{
    choose_mode, choose_provider, env_fragments, plan_for, provider_choice, ChatUrlShape,
    HunchMode, JudgeDecision, Measured, ProbeResult, ProviderChoice, ProviderProbe, Provision,
    HUNCH_CONSTRAINED_ENV, HUNCH_MAX_TOP_LOGPROPS_ENV,
};

/// A hand-built measurement, so a test can state one capability at a time instead of writing a
/// whole probe payload. The fields are exactly the facts [`ProviderProbe`] exposes.
struct Stub {
    logprobs: bool,
    constraint_honoured: bool,
    thinks_only: bool,
    max_top_logprobs: Option<u8>,
    sample_supported: bool,
    unsupported: bool,
}

impl Default for Stub {
    fn default() -> Self {
        Self {
            logprobs: true,
            constraint_honoured: true,
            thinks_only: false,
            max_top_logprobs: None,
            sample_supported: true,
            unsupported: false,
        }
    }
}

impl ProviderProbe for Stub {
    fn logprobs(&self) -> bool {
        self.logprobs
    }
    fn constraint_honoured(&self) -> bool {
        self.constraint_honoured
    }
    fn thinks_only(&self) -> bool {
        self.thinks_only
    }
    fn max_top_logprobs(&self) -> Option<u8> {
        self.max_top_logprobs
    }
    fn chat_url_shape(&self) -> ChatUrlShape {
        ChatUrlShape::OpenAiCompatible
    }
    fn sample_supported(&self) -> bool {
        self.sample_supported
    }
    fn is_unsupported(&self) -> bool {
        self.unsupported
    }
}

/// The env keys the auto-select path reads, taken from `jack-config` instead of written as
/// literals.
///
/// The self-map drift gate indexes every `JACK_*` literal in the tree, so a test that spelled the
/// keys itself would add rows to a generated artifact for no behavioural gain — and the artifact is
/// build-generated, so it cannot be regenerated on a lane with no toolchain. Reading the same
/// constants production reads also means this test breaks if a key is renamed.
fn auto_key() -> &'static str {
    jack_config::JUDGE_PROVIDER_AUTO_KEYS[0]
}

fn url_key() -> &'static str {
    jack_config::BASE_URL_KEYS[0]
}

fn session_model_key() -> &'static str {
    jack_config::MODEL_KEYS[0]
}

fn judge_model_key() -> &'static str {
    jack_config::JUDGE_MODEL_KEYS[0]
}

/// The `one_token` mode, read from a real probe payload shape: constraint enforced, logprobs
/// present, the model answers first. This is the self-hosted case measured on the fleet host.
#[test]
fn one_token_is_selected_from_a_constraint_enforcing_payload() {
    let payload = serde_json::json!({
        "schema": "hunch.probe/1",
        "hunch_version": "2.3.0",
        "chat_url": "http://127.0.0.1:8080/v1/chat/completions",
        "model": "local-model",
        "mode": "one_token",
        "max_top_logprobs": 20,
        "capabilities": { "constraint_enforced": true, "logprobs": true }
    });
    let result = ProbeResult::from_json_object(&payload).expect("a probe object parses");
    let measured = Measured::new(result, "local-model");

    let choice = choose_provider(Provision::SelfHosted, Some(&measured as &dyn ProviderProbe));
    let ProviderChoice::Run(plan) = &choice else {
        panic!("row (a) must run Hunch, got {choice:?}");
    };
    assert_eq!(plan.decision.mode(), Some(HunchMode::OneToken));
    let JudgeDecision::Run { constrained, .. } = &plan.decision else {
        panic!("row (a) is a run");
    };
    assert!(*constrained, "row (a) is the constrained one-token mode");
    assert_eq!(
        plan.mode_name.as_deref(),
        Some("one_token"),
        "the probe's own spelling travels to the managed config"
    );
    let fragments = env_fragments(&plan.decision);
    assert_eq!(
        fragments,
        vec![(HUNCH_MAX_TOP_LOGPROPS_ENV, "20".to_string())]
    );
}

/// Row (c): logprobs arrive but the constraint was ignored — the hosted-router case the feature
/// exists for. It must stay `one_token` with the constraint off, not fall back to the expensive
/// `sample` path.
#[test]
fn one_token_unconstrained_is_selected_when_the_constraint_is_ignored() {
    let payload = serde_json::json!({
        "mode": "one_token",
        "max_top_logprobs": 5,
        "capabilities": { "constraint_enforced": false, "logprobs": true }
    });
    let result = ProbeResult::from_json_object(&payload).expect("a probe object parses");
    let measured = Measured::new(result, "open-model");

    let choice = choose_provider(Provision::OpenRouter, Some(&measured as &dyn ProviderProbe));
    let ProviderChoice::Run(plan) = &choice else {
        panic!("row (c) must run Hunch, got {choice:?}");
    };
    assert_eq!(plan.decision.mode(), Some(HunchMode::OneToken));
    let JudgeDecision::Run { constrained, .. } = &plan.decision else {
        panic!("row (c) is a run");
    };
    assert!(!*constrained, "row (c) is the unconstrained one-token mode");
    let fragments = env_fragments(&plan.decision);
    assert!(fragments.contains(&(HUNCH_CONSTRAINED_ENV, "false".to_string())));
}

/// The `deliberate` mode is legal only on an endpoint the operator runs, so the same
/// thinking-first facts must select it self-hosted and must NOT select it on a hosted class.
#[test]
fn deliberate_is_selected_self_hosted_and_refused_hosted() {
    let thinking = Stub {
        logprobs: true,
        constraint_honoured: false,
        thinks_only: true,
        ..Stub::default()
    };

    let self_hosted = choose_mode(Provision::SelfHosted, &thinking);
    assert_eq!(
        self_hosted.mode(),
        Some(HunchMode::Deliberate),
        "row (b): a thinking model on the operator's own box"
    );

    let hosted = choose_mode(Provision::OpenRouter, &thinking);
    assert_ne!(
        hosted.mode(),
        Some(HunchMode::Deliberate),
        "deliberate is never selected on a hosted class"
    );
}

/// Row (d): no logprobs at all, so the seven-vote sample path is the only option.
#[test]
fn sample_is_selected_when_there_are_no_logprobs() {
    let no_logprobs = Stub {
        logprobs: false,
        constraint_honoured: false,
        sample_supported: true,
        ..Stub::default()
    };
    let decision = choose_mode(Provision::MessagesApi, &no_logprobs);
    assert_eq!(decision.mode(), Some(HunchMode::Sample));
    let fragments = env_fragments(&decision);
    assert_eq!(
        fragments,
        vec![(HUNCH_CONSTRAINED_ENV, "false".to_string())]
    );
}

/// Row (e): no logprobs and no working sample path. Hunch must go **off visibly** — with a
/// non-empty reason naming the class — never silently. The probe's own `unsupported` verdict takes
/// the same path.
#[test]
fn unsupported_turns_hunch_off_with_a_reason() {
    let dead = Stub {
        logprobs: false,
        constraint_honoured: false,
        sample_supported: false,
        ..Stub::default()
    };
    let choice = choose_provider(Provision::MessagesApi, Some(&dead as &dyn ProviderProbe));
    let ProviderChoice::Off(reason) = &choice else {
        panic!("row (e) must turn Hunch off, got {choice:?}");
    };
    assert!(
        reason.as_str().contains("messages-api"),
        "{}",
        reason.as_str()
    );

    // The probe's own `mode: "unsupported"` reaches the same visible-off path.
    let payload = serde_json::json!({ "mode": "unsupported", "capabilities": {} });
    let result = ProbeResult::from_json_object(&payload).expect("a probe object parses");
    let measured = Measured::new(result, "m");
    let choice = choose_provider(Provision::SelfHosted, Some(&measured as &dyn ProviderProbe));
    assert!(matches!(choice, ProviderChoice::Off(_)), "got {choice:?}");
}

/// A **separate judge model** is the model the probe must describe.
///
/// The judge child runs the judge-model knob in preference to the session model, so auto-select
/// has to classify and look up the same one. If it read the session model first, a configured
/// separate judge would be handed a mode measured for a model it never calls.
#[test]
fn a_separate_judge_model_is_the_one_that_is_measured() {
    let seen = std::cell::RefCell::new(String::new());
    let choice = provider_choice(
        |key| {
            if key == auto_key() {
                Some("1".to_string())
            } else if key == url_key() {
                Some("http://127.0.0.1:8080".to_string())
            } else if key == judge_model_key() {
                Some("judge-cheap".to_string())
            } else if key == session_model_key() {
                Some("session-main".to_string())
            } else {
                None
            }
        },
        |_provision, _url, model| {
            *seen.borrow_mut() = model.to_string();
            Some(Box::new(Stub::default()) as Box<dyn ProviderProbe>)
        },
    );
    assert_eq!(
        seen.borrow().as_str(),
        "judge-cheap",
        "the child's model wins"
    );
    assert!(matches!(choice, ProviderChoice::Run(_)), "got {choice:?}");
}

/// The **per-provider auto-select path**: the class is read from the backend URL, and the mode is
/// then chosen from that class's measurement. This is the path a real session takes with the flag
/// on, so it — not just the table — is what a hosted provider has to survive.
///
/// The Messages API class is absent here on purpose: this crate's publish gate forbids spelling its
/// hostname in new text, and the classifier tests already cover it from the one pinned line. Its
/// mode selection is covered by [`sample_is_selected_when_there_are_no_logprobs`], which passes the
/// class directly — the classifier is not what that test is about.
#[test]
fn each_hosted_class_auto_selects_a_mode_from_its_url() {
    assert_auto_selects(
        "https://openrouter.ai/api/v1",
        "open-model",
        Provision::OpenRouter,
    );
    assert_auto_selects("https://api.openai.com/v1", "gpt-4.1", Provision::OpenAi);
    assert_auto_selects(
        "https://api.openai.com/v1",
        "o3-mini",
        Provision::OpenAiReasoning,
    );
    assert_auto_selects(
        "https://api.together.ai/v1",
        "open-model",
        Provision::Together,
    );
    assert_auto_selects(
        "https://api.fireworks.ai/inference/v1",
        "open",
        Provision::Fireworks,
    );
    assert_auto_selects(
        "https://generativelanguage.googleapis.com/v1beta",
        "gemini",
        Provision::Gemini,
    );
    assert_auto_selects(
        "https://demo.openai.azure.com/openai/deployments/demo/chat/completions",
        "gpt-4.1",
        Provision::Azure,
    );
    assert_auto_selects(
        "http://127.0.0.1:8080",
        "local-model",
        Provision::SelfHosted,
    );
}

/// Assert that `url` + `model` classify to `expected` and auto-select the one-token row.
///
/// `plan.provision` is the classified class, so this is a classification assertion as well as a
/// mode one: if the URL were put in the wrong class, the plan would carry the wrong provision.
fn assert_auto_selects(url: &str, model: &str, expected: Provision) {
    let choice = provider_choice(
        |key| {
            if key == auto_key() {
                Some("1".to_string())
            } else if key == url_key() {
                Some(url.to_string())
            } else if key == session_model_key() {
                Some(model.to_string())
            } else {
                None
            }
        },
        |_provision, _url, _model| Some(Box::new(Stub::default()) as Box<dyn ProviderProbe>),
    );
    let ProviderChoice::Run(plan) = &choice else {
        panic!("{url} must auto-select a mode, got {choice:?}");
    };
    assert_eq!(
        plan.provision, expected,
        "{url} classified as the wrong class"
    );
    assert_eq!(
        plan.decision.mode(),
        Some(HunchMode::OneToken),
        "{url}: row (a)"
    );
}

/// The **separate judge model** recommendation appears only where it applies.
///
/// It exists to answer "which knob makes this cheaper", so it must be present on the expensive
/// `sample` path — and absent from `one_token`, where there is nothing to fix. An always-on
/// suggestion would be noise in every debug line.
#[test]
fn the_separate_judge_model_advice_targets_only_the_expensive_path() {
    let no_logprobs = Stub {
        logprobs: false,
        constraint_honoured: false,
        ..Stub::default()
    };
    let plan = plan_for(Provision::MessagesApi, &no_logprobs).expect("row (d) has a plan");
    assert_eq!(plan.decision.mode(), Some(HunchMode::Sample));
    let line = plan.debug_line();
    assert!(
        line.contains("judge_model="),
        "advice is on the plan line: {line}"
    );
    assert!(
        line.contains(judge_model_key()),
        "it names the knob: {line}"
    );

    let cheap = plan_for(Provision::OpenRouter, &Stub::default()).expect("row (a) has a plan");
    assert_eq!(cheap.decision.mode(), Some(HunchMode::OneToken));
    let cheap_line = cheap.debug_line();
    assert!(
        !cheap_line.contains("judge_model="),
        "no advice: {cheap_line}"
    );
}
