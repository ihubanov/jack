//! #808: `--debug` proves what sampling was actually sent.
//!
//! A benchmark trial has to be able to show, from its own log, which numbers reached the wire —
//! otherwise "the arm ran at the model card's sampling" is an assertion rather than a record.
//!
//! This lives in its OWN test binary because `debug::install` is process-wide and **first-wins**:
//! installed from the `debug` module's own `#[cfg(test)]` tests it would be refused, since that
//! binary's recorder already holds the sink. Nothing else in this file installs one, so the single
//! `install` here is deterministic.

use std::sync::{Arc, Mutex};

use jack_provider::debug::{self, DebugSink};
use jack_provider::Sampling;

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);

impl DebugSink for Recorder {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

fn probe_request() -> jack_provider::Request {
    jack_provider::Request {
        model: "m".into(),
        system: None,
        messages: vec![],
        tools: vec![],
        max_tokens: 16,
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    }
}

/// The set arm logs every value it sends, so a trial can read back exactly what the model got.
#[test]
fn the_debug_line_prints_the_effective_sampling() {
    let recorder = Arc::new(Recorder::default());
    assert!(
        debug::install(recorder.clone()),
        "this binary installs first"
    );

    let sampling = Sampling {
        temperature: Some(1.0),
        top_p: Some(0.95),
        top_k: Some(20),
        min_p: Some(0.0),
        presence_penalty: Some(0.0),
        reasoning_effort: Some("high".into()),
    };
    // The Messages wire is enough: both adapters log through the same `debug_line`.
    let _ = jack_provider::encode_request_knobs_pinned(
        "http://localhost",
        &probe_request(),
        None,
        &sampling,
    );

    let lines = recorder.0.lock().unwrap().clone();
    let line = lines
        .iter()
        .find(|line| line.starts_with("sampling:"))
        .unwrap_or_else(|| panic!("no sampling line was logged; got {lines:?}"));
    for expected in [
        "temperature=1",
        "top_p=0.95",
        "top_k=20",
        "min_p=0",
        "presence_penalty=0",
        "reasoning_effort=high",
    ] {
        assert!(line.contains(expected), "`{expected}` missing from: {line}");
    }

    // An unset arm logs NOTHING: the line is evidence of overrides, not a per-turn decoration, so
    // its absence is what tells a trial "this run used the gateway defaults".
    let before = recorder.0.lock().unwrap().len();
    let _ = jack_provider::encode_request_knobs_pinned(
        "http://localhost",
        &probe_request(),
        None,
        &Sampling::NONE,
    );
    assert_eq!(
        recorder.0.lock().unwrap().len(),
        before,
        "Sampling::NONE must log nothing"
    );
}

/// `Sampling::NONE` is the unset value every field defaults to.
#[test]
fn none_is_the_unset_value() {
    let sampling = Sampling {
        temperature: Some(0.5),
        ..Sampling::NONE
    };
    assert_eq!(sampling.temperature, Some(0.5));
    assert_eq!(Sampling::NONE.temperature, None);
    assert!(Sampling::NONE.is_none());
}
