//! #129 — every turn carries a non-null `system` block naming Jack.
//!
//! Jack previously sent **no** system block, so a model answered from its own priors and
//! introduced itself with its own default identity (not a string in Jack). This exercises the
//! real encode path (`jack_provider::encode_request`) and pins the
//! assertion, together with the **negative control** that proves it is load-bearing: the same
//! predicate must FAIL on a request with no system (today's pre-fix capture).

use jack_core::{AgentConfig, JACK_SYSTEM_PROMPT};
use jack_provider::{encode_request, ContentBlock, Message, Origin, Request, Role};

/// The predicate the gate asserts: the encoded body carries a non-null `system` block whose
/// text names Jack.
fn body_names_jack(body: &str) -> bool {
    let v: serde_json::Value = serde_json::from_str(body).expect("body is JSON");
    match v.get("system") {
        Some(serde_json::Value::Array(blocks)) if !blocks.is_empty() => blocks.iter().any(|b| {
            b.get("text")
                .and_then(|t| t.as_str())
                .map(|t| t.contains("Jack"))
                .unwrap_or(false)
        }),
        _ => false,
    }
}

fn request_with(system: Option<String>) -> Request {
    Request {
        model: "test-model".into(),
        system,
        messages: vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "who are you?".into(),
            }],
            is_meta: false,
            origin: Origin::Operator,
        }],
        tools: vec![],
        max_tokens: 16,
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    }
}

#[test]
fn default_agent_config_carries_jacks_identity() {
    let cfg = AgentConfig::default();
    assert_eq!(cfg.system.as_deref(), Some(JACK_SYSTEM_PROMPT));
    assert!(JACK_SYSTEM_PROMPT.contains("Jack"));
}

/// #312: the default prompt says **positively** what Jack is and how it works — its own design,
/// the built-in SAGE brain, dynamic memory, the hunch judge, the user's own models — so a model
/// asked "what are you?" has an answer that comes from Jack. No vendor names, no negations (#146).
/// The CLI's assembled prompt carries the same paragraph as its `self_description` section.
#[test]
fn the_default_prompt_describes_jack_positively() {
    for expected in [
        "local-first coding agent with your own design",
        "long-term memory is your built-in SAGE brain",
        "dynamic memory",
        "hunch judge",
        "the user's own models",
        "authoritative description",
    ] {
        assert!(
            JACK_SYSTEM_PROMPT.contains(expected),
            "JACK_SYSTEM_PROMPT is missing `{expected}`:\n{JACK_SYSTEM_PROMPT}"
        );
    }
}

#[test]
fn wire_body_carries_a_system_block_naming_jack() {
    let req = request_with(AgentConfig::default().system);
    let wire = encode_request("http://127.0.0.1:1", &req);
    assert!(
        body_names_jack(&wire.body),
        "expected a non-null system naming Jack, got: {}",
        wire.body
    );
    // The block is a text block — the wire `system` shape is a list of text blocks.
    let v: serde_json::Value = serde_json::from_str(&wire.body).unwrap();
    assert_eq!(v["system"][0]["type"], "text");
}

/// Negative control (#129 GATE): the SAME predicate must FAIL on a system-less request — the
/// pre-fix behaviour, kept as the fixture the assertion is proven against. If this ever
/// PASSES the predicate, the assertion no longer distinguishes, and the gate is a claim.
#[test]
fn predicate_rejects_the_systemless_request_negative_control() {
    let wire = encode_request("http://127.0.0.1:1", &request_with(None));
    assert!(
        !body_names_jack(&wire.body),
        "negative control must NOT satisfy the predicate: {}",
        wire.body
    );
    assert!(
        !wire.body.contains("\"system\""),
        "no system key should be emitted when unset: {}",
        wire.body
    );
}
