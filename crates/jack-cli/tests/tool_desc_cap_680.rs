//! #680 step 2 — `JACK_TOOL_DESC_CAP`, witnessed through the SHIPPED binary.
//!
//! The measurement on #680 put the fixed per-request prefix at **34.5%** of a median request, and
//! the tool block at **19,508 tokens** of that prefix. Split by field, the schemas are cheap and the
//! *prose* is not: on this launch surface the advertised tools carry **60,173 bytes** of
//! description — `Bash` alone 10,244, `TodoWrite` 9,114 (both since: `TodoWrite` is trimmed at
//! source to ~1.6 kB by #9, and the ratio assertions below are scoped to what each still owes) —
//! and 73–77% of the whole block is
//! description. Every one of those bytes is re-sent on every request of every turn, and a cached
//! prefix is only free while it stays a prefix, so trimming it helps whether or not it is cached.
//!
//! The switch caps each description at a byte budget, keeping the opening (what the tool does, its
//! argument guidance, its load-bearing warnings) and cutting the remainder at a sentence boundary.
//!
//! `--dump-tools --json` is the witness because it reports the **same** list the live turn
//! advertises: `surface::advertised_tool_definitions` is the ONE builder both paths call (#216), and
//! the cap is applied inside it, so what this test measures is what a model would be handed.
//!
//! ## The gate is the only difference between the arms
//!
//! * **Control** (`JACK_TOOL_DESC_CAP` unset): every description is byte-identical to the tool's own
//!   text. Off must be indistinguishable from pre-#680, so the assertion is the ABSENCE of the
//!   truncation marker across the whole surface.
//! * **Treatment** (`JACK_TOOL_DESC_CAP=800`): no description carries more than the budget before
//!   its marker, every description long enough to be cut carries the marker, and the surface shrinks
//!   by more than half.
//!
//! Both arms advertise the **same names**: the cap changes what a tool says about itself, never
//! which tools exist — a switch that quietly dropped a tool would be the #680 stop-gate defect in a
//! new form.

use std::collections::BTreeMap;
use std::process::Command;

mod common;

/// The marker the cap appends to a shortened description; its presence is "this was cut".
const MARKER: &str = "[description truncated at";

/// The budget the treatment arm sets. Above the smallest real descriptions, so a tool that fits
/// keeps its exact text, and far below `Bash`'s 10,244 bytes.
const CAP: usize = 800;

/// `jack --dump-tools --json` under `cap`, parsed into name → description.
fn surface(cap: Option<usize>) -> BTreeMap<String, String> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(["--dump-tools", "--json"]);
    // A scratch config home and HOME so the run resolves nothing from the operator's own tree: the
    // surface must be the build's, not this machine's. `ScratchDir` removes it after `output()`.
    let scratch = common::ScratchDir::new(std::env::temp_dir().join(format!(
        "jack-680desc-{}-{}",
        std::process::id(),
        match cap {
            Some(c) => c.to_string(),
            None => "off".to_string(),
        }
    )));
    cmd.env("JACK_CONFIG_DIR", scratch.path())
        .env("HOME", scratch.path());
    match cap {
        Some(cap) => cmd.env("JACK_TOOL_DESC_CAP", cap.to_string()),
        // Explicitly unset, so an operator's own export cannot leak into the control arm.
        None => cmd.env_remove("JACK_TOOL_DESC_CAP"),
    };
    let out = cmd.output().expect("run jack --dump-tools");
    assert!(
        out.status.success(),
        "--dump-tools failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let parsed: serde_json::Value =
        serde_json::from_str(&text).expect("--dump-tools --json must emit a JSON array");
    let arr = parsed.as_array().expect("a JSON array of tool definitions");
    let mut map = BTreeMap::new();
    for def in arr {
        let name = def["name"].as_str().expect("every definition has a name");
        // A tool may legitimately advertise no description; treat that as empty rather than absent.
        let desc = def["description"].as_str().unwrap_or_default();
        map.insert(name.to_string(), desc.to_string());
    }
    map
}

/// **Control arm**: with the switch unset, no description is touched.
///
/// Nothing in the shipped surface may carry the marker, so the off path is byte-identical to the
/// text each tool's module renders. This is the property the switch is graded on: a default-off
/// switch that still rewrote a description would change every session, not an opted-in one.
#[test]
fn with_the_switch_unset_every_description_is_untouched() {
    let defs = surface(None);
    assert!(
        !defs.is_empty(),
        "--dump-tools reported no tools; the witness is not measuring a surface"
    );
    let capped: Vec<&String> = defs
        .iter()
        .filter(|(_, d)| d.contains(MARKER))
        .map(|(n, _)| n)
        .collect();
    assert!(
        capped.is_empty(),
        "JACK_TOOL_DESC_CAP was unset, but {} description(s) were truncated: {capped:?}",
        capped.len()
    );
    // And the big ones are genuinely big — otherwise the treatment arm would have nothing to cut
    // and this pair of tests would pass without proving anything.
    let total: usize = defs.values().map(String::len).sum();
    assert!(
        total > 20_000,
        "the shipped surface is only {total} bytes of description; the treatment arm's saving \
         would be unmeasurable"
    );
}

/// **Treatment arm**: with a budget set, every description fits and the surface shrinks.
///
/// Also pins the two properties that make the cap honest rather than merely smaller: a description
/// short enough to fit is returned **byte-identical** (the opening is not reformatted), and the
/// advertised NAMES are unchanged (the cap never removes a tool).
#[test]
fn with_the_switch_set_descriptions_are_capped_and_the_surface_shrinks() {
    let control = surface(None);
    let capped = surface(Some(CAP));

    assert_eq!(
        control.keys().collect::<Vec<_>>(),
        capped.keys().collect::<Vec<_>>(),
        "the cap changed which tools are advertised; it must only change their text"
    );

    for (name, desc) in &capped {
        let original = &control[name];
        // Parallel to the implementation's own test: the budget is compared against the text with
        // its trailing whitespace removed, so a description that only exceeds `CAP` in trailing
        // blanks is honestly "fits" and must come back byte-identical.
        if original.trim_end().len() <= CAP {
            assert_eq!(
                desc, original,
                "{name} fits inside the {CAP}-byte budget but was rewritten"
            );
            continue;
        }
        assert!(
            desc.contains(MARKER),
            "{name} is {} bytes (over {CAP}) but carries no truncation marker, so a model would \
             read a clipped description as the whole description",
            original.trim_end().len()
        );
        // The capped text is the kept opening plus the blank-line lead-in before the marker
        // (`"{kept}\n\n[description truncated at …"`), so the honest bound is the budget plus
        // that two-byte separator.
        let kept = desc.split(MARKER).next().unwrap_or_default().len();
        assert!(
            kept <= CAP + 2,
            "{name} kept {kept} bytes, over the {CAP}-byte budget (+2 for the blank_line)"
        );
    }

    let before: usize = control.values().map(String::len).sum();
    let after: usize = capped.values().map(String::len).sum();
    assert!(
        after * 2 < before,
        "the cap saved only {} of {before} bytes; it is not doing the work it exists for",
        before - after
    );
    // The measured fat must actually have been cut, not merely some small tools.
    //
    // `Bash` is the fat one and must more than halve. `TodoWrite` was 9,114 bytes when this test
    // was written but is now trimmed at source to ~1.6 kB (#9), so the ratio is the wrong contract
    // for it: at that size the kept text plus marker is already most of the original, and holding
    // it to a halving would push the shipped description longer again for the sake of a ratio.
    // What the cap still owes an over-budget tool is compliance — kept text inside the budget,
    // under the marker that says it was cut — and this asserts that rather than a ratio.
    assert!(
        capped["Bash"].len() < control["Bash"].len() / 2,
        "Bash was not materially shortened: {} -> {} bytes",
        control["Bash"].len(),
        capped["Bash"].len()
    );
    let todo = &control["TodoWrite"];
    assert!(
        todo.trim_end().len() > CAP,
        "TodoWrite is already under the {CAP}-byte budget, so the cap cannot be what shortens it"
    );
    let todo_kept = capped["TodoWrite"]
        .split(MARKER)
        .next()
        .unwrap_or_default()
        .len();
    assert!(
        todo_kept <= CAP + 2,
        "TodoWrite kept {todo_kept} bytes, over the {CAP}-byte budget (+2 for the blank_line)"
    );
}
