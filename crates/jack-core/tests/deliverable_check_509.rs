//! #509 (2): a headless run must not end on the stop gate's `ok` while a deliverable the task
//! NAMED is still missing on disk.
//!
//! The defect: the deliverable check at the accept site is gated by a one-shot latch
//! (`deliverable_reentered`, agent.rs), so after its single re-entry it never looks at the disk
//! again. When the model answers the re-entry without writing the file, the next turn reaches the
//! stop gate, the judge passes, and the run ends verified — claiming success for a run that knows
//! the named artifact does not exist.
//!
//! The rows here drive the **real** agent loop with a scripted provider and judge, so they assert
//! at the `TurnOutcome`/`StopGateTally` seams rather than on any helper.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{
    verify::{AXIS_A_CHECK, AXIS_B_CHECK, AXIS_C_CHECK, CONFIRM_CHECK},
    Agent, AgentConfig, TurnOutcome, VerificationSettings,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};
use serde_json::Value;

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn probs(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect()
}

/// The gate's judge, scripted per axis question: answers every axis question with `answers` (the
/// last entry repeats when the script runs out) and the confirm pass with `confirm`.
struct ScriptedJudge {
    answers: Mutex<Vec<BTreeMap<String, f64>>>,
    confirm: Option<f64>,
}

impl ScriptedJudge {
    fn scripted(answers: Vec<BTreeMap<String, f64>>, confirm: Option<f64>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            confirm,
        })
    }
}

impl JudgeTransport for ScriptedJudge {
    fn judge(
        &self,
        _context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        if checks.contains_key(CONFIRM_CHECK) {
            return Some(BTreeMap::from([(CONFIRM_CHECK.to_string(), self.confirm?)]));
        }
        let mut script = self.answers.lock().unwrap();
        let answer = if script.len() > 1 {
            script.remove(0)
        } else {
            script.first().cloned().unwrap_or_default()
        };
        Some(
            answer
                .into_iter()
                .filter(|(key, _)| checks.contains_key(key))
                .collect(),
        )
    }
}

fn gate() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        pregate_tools: Vec::new(),
        done_check: false,
        max_refusals: jack_core::verify::DEFAULT_MAX_REFUSALS,
        stop_gate_relay: false,
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn config(settings: VerificationSettings) -> AgentConfig {
    let mut cfg = AgentConfig {
        verify: settings,
        dispatch: jack_core::DispatchSettings {
            mode: jack_core::DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    // #596: the deliverable check is armed on the headless (`-p`) path only.
    cfg.dispatch.headless = true;
    cfg
}

/// A per-run scratch directory for the named deliverable.
fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("jack-509-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A witness line to fd 2 directly (libtest hides `eprintln!` for a PASSING test).
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// The judge that passes every axis and the confirm pass.
fn passing_judge() -> Arc<ScriptedJudge> {
    ScriptedJudge::scripted(
        vec![probs(&[
            (AXIS_A_CHECK, 0.95),
            (AXIS_B_CHECK, 0.95),
            (AXIS_C_CHECK, 0.95),
        ])],
        Some(0.95),
    )
}

#[tokio::test]
async fn an_unmet_deliverable_after_the_one_reentry_does_not_end_on_stop_gate_ok() {
    // The fixture: a named deliverable that the model NEVER writes. The stub provider cannot touch
    // the disk, so every turn claims done while `out.txt` stays missing.
    let dir = scratch_dir("missing");
    let deliverable = dir.join("out.txt");
    let task = format!("Save the report to {}", deliverable.display());
    assert!(
        !deliverable.exists(),
        "fixture: the deliverable starts missing on disk"
    );

    // Enough turns for the loop to keep re-entering up to any bound, and for the #821 regrant to be
    // spent — after which the run must END. A script that ran out would leave the run ending on the
    // empty-stream ladder instead, which is a pass this test must not accept (it did once: the
    // GREEN arm read `turns=20 budget="transport failures"` and proved nothing).
    let mut stub = StubProvider::new(Quirks::VANILLA);
    for _ in 0..60 {
        stub = stub.with_script(text_turn("done — done and saved the report to out.txt"));
    }
    let provider = SharedStub::new(stub);
    let executor = Agent::new(Box::new(provider), config(gate()))
        .with_verify_judge(Some(passing_judge() as Arc<dyn JudgeTransport>))
        .with_deliverable_check(Some(&task));

    let result = executor
        .run_with(vec![user(&task)], None)
        .await
        .expect("the run must not error");

    // The stub cannot write: the file is still missing at the run's end.
    assert!(
        !deliverable.exists(),
        "fixture: the stub provider cannot create the deliverable"
    );

    let facts = executor.stop_gate_tally();
    let ok_verdicts = facts
        .verdicts()
        .iter()
        .filter(|record| record.verdict == "ok")
        .count();
    let e_blocks = facts
        .verdicts()
        .iter()
        .filter(|record| {
            record.axis == jack_core::verify::AXIS_DELIVERABLE_UNMET
                && (record.verdict == "block"
                    || record.verdict == "confirmed"
                    || record.verdict == "prevented")
        })
        .count();
    let ended_ok = result.outcome == TurnOutcome::EndTurn && result.verified && ok_verdicts > 0;
    witness(&format!(
        "WITNESS #509-2 arm=missing outcome={:?} verified={} turns={} ok_verdicts={} e_blocks={} file_exists={}",
        result.outcome,
        result.verified,
        result.turns,
        ok_verdicts,
        e_blocks,
        deliverable.exists()
    ));
    assert!(
        !ended_ok,
        "#509 (2): a headless run whose named deliverable is still missing on disk must not end \
         on the stop gate's ok — outcome={:?} verified={} turns={} ok_verdicts={} verdicts={:?}",
        result.outcome,
        result.verified,
        result.turns,
        ok_verdicts,
        facts.verdicts()
    );
    // Not vacuous: the ending must NOT be the empty-stream ladder. The stub has 60 scripted turns
    // and the run used fewer, so a `transport failures` ending is the fixture running out, which
    // proves nothing about the fix.
    assert!(
        result.turns < 60,
        "the stub script ran out ({:?}) — the ending is an artefact of the fixture, not the fix: \
         outcome={:?} verdicts={:?}",
        result.outcome,
        result.outcome,
        facts.verdicts()
    );
    assert!(
        e_blocks > 0,
        "#509 (2): `stop_verify` must consult the deliverable check on every stop, not only \
         through the one-shot latch — no axis-E block was recorded. outcome={:?} verified={} \
         turns={} verdicts={:?}",
        result.outcome,
        result.verified,
        result.turns,
        facts.verdicts()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_met_deliverable_still_ends_on_stop_gate_ok() {
    // The control arm: the same scripted run, but the named file IS on disk. The gate must still
    // pass and the run must still end verified — the fix must not refuse a run that delivered.
    let dir = scratch_dir("met");
    let deliverable = dir.join("out.txt");
    std::fs::write(&deliverable, "the report").expect("write the deliverable");
    let task = format!("Save the report to {}", deliverable.display());

    let provider = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(text_turn(
        "done — the report is saved at the path the task named",
    )));
    let executor = Agent::new(Box::new(provider), config(gate()))
        .with_verify_judge(Some(passing_judge() as Arc<dyn JudgeTransport>))
        .with_deliverable_check(Some(&task));

    let result = executor
        .run_with(vec![user(&task)], None)
        .await
        .expect("the run must not error");

    let facts = executor.stop_gate_tally();
    let ok_verdicts = facts
        .verdicts()
        .iter()
        .filter(|record| record.verdict == "ok")
        .count();
    witness(&format!(
        "WITNESS #509-2 arm=met outcome={:?} verified={} turns={} ok_verdicts={} file_exists={}",
        result.outcome,
        result.verified,
        result.turns,
        ok_verdicts,
        deliverable.exists()
    ));
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "a delivered run must still conclude"
    );
    assert!(
        result.verified && ok_verdicts > 0,
        "a delivered run must still end on the gate's ok — verified={} verdicts={:?}",
        result.verified,
        facts.verdicts()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_path_named_only_in_the_final_reply_is_not_left_unchecked() {
    // #722 (3a): the opening prompt names no path at all — it only asks for the work. The model
    // then reports the artifact as finished, naming a concrete path, and no such file exists.
    //
    // `TaskDeliverables` is built from the OPENING prompt only (`with_deliverable_check`), so a
    // path that appears for the first time in the final reply is never a deliverable and the run
    // ends on the gate's `ok` — the "done on a deliverable that does not exist" claim.
    let dir = scratch_dir("reply-named");
    let deliverable = dir.join("spreadsheet.csv");
    let task = "Pull the quarterly numbers together and tell me where you put the result.";
    assert!(
        !deliverable.exists(),
        "fixture: the reply-named file starts missing on disk"
    );

    let mut stub = StubProvider::new(Quirks::VANILLA);
    let reply = format!(
        "Done — I saved the spreadsheet to {}",
        deliverable.display()
    );
    for _ in 0..60 {
        stub = stub.with_script(text_turn(&reply));
    }
    let provider = SharedStub::new(stub);
    let executor = Agent::new(Box::new(provider), config(gate()))
        .with_verify_judge(Some(passing_judge() as Arc<dyn JudgeTransport>))
        .with_deliverable_check(Some(task));

    let result = executor
        .run_with(vec![user(task)], None)
        .await
        .expect("the run must not error");

    assert!(
        !deliverable.exists(),
        "fixture: the stub provider cannot create the reply-named file"
    );
    let facts = executor.stop_gate_tally();
    let ok_verdicts = facts
        .verdicts()
        .iter()
        .filter(|record| record.verdict == "ok")
        .count();
    let e_blocks = facts
        .verdicts()
        .iter()
        .filter(|record| {
            record.axis == jack_core::verify::AXIS_DELIVERABLE_UNMET
                && (record.verdict == "block"
                    || record.verdict == "confirmed"
                    || record.verdict == "prevented")
        })
        .count();
    let ended_ok = result.outcome == TurnOutcome::EndTurn && result.verified && ok_verdicts > 0;
    witness(&format!(
        "WITNESS #722-3a outcome={:?} verified={} turns={} ok_verdicts={} e_blocks={} file_exists={}",
        result.outcome,
        result.verified,
        result.turns,
        ok_verdicts,
        e_blocks,
        deliverable.exists()
    ));
    assert!(
        !ended_ok,
        "#722 (3a): a reply that names a file which does not exist must not end the run on the \
         stop gate's ok — outcome={:?} verified={} turns={} ok_verdicts={} verdicts={:?}",
        result.outcome,
        result.verified,
        result.turns,
        ok_verdicts,
        facts.verdicts()
    );
    assert!(
        result.turns < 60,
        "the stub script ran out ({:?}) — the ending is an artefact of the fixture, not the fix",
        result.outcome
    );
    let _ = std::fs::remove_dir_all(&dir);
}
