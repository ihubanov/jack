//! #711 S3 acceptance at the **process boundary**: each trigger fires on a scripted turn and
//! produces **exactly one** advise or steer — and with the switch off, none.
//!
//! "Exactly one" is the graded half. A repetition is exactly the case where a naive implementation
//! produces one action per repetition, so almost every arm here scripts the *same* evidence twice
//! or three times and asserts that the tally is still one. The rule that makes that hold is the
//! desk's trigger latch (`crates/jack-core/src/companion_steer.rs`: a trigger that already fired is
//! counted as `suppressed` instead of acting again), and a second rule sits beside it: at most one
//! **steer** per turn, because two directives in one request fight each other. A steer that fires
//! with the slot already spent is **downgraded to an advise** — never dropped — so a firing always
//! yields exactly one action, never two and never none.
//!
//! ## Why the shipped binary
//!
//! The desk's unit tests in `jack-core` prove the latch and the downgrade against hand-built
//! events. They cannot prove the thing S3 claims: that the **binary** arms the stage on this
//! switch, that the bus feeds the desk from a real turn's tool calls, and that the counts reach the
//! terminal frame. That is a wiring claim, and wiring is only observable from outside the process.
//!
//! ## The read-out is the frame's `companion_steer` block
//!
//! §7's activation rule is that an inert stage must read as **zero**, never as a missing key — so
//! the block is asserted to be PRESENT before any count is read, and the zeros arm (all four
//! scripts, switch absent) is a test of its own. A run that passes because the stage never fired is
//! visible to the operator rather than inferable from green: every arm prints its own numbers
//! through [`report`].
//!
//! ## What is real, and what is a stub
//!
//! Real: the shipped binary, the `--print` driver, the turn loop, the tool executor (the failures
//! are real `exit 1`s and a real `Read` on a path that does not exist), the companion bus, its
//! consumer thread and the recall against a seeded store. Stub: the model gateway (a scripted SSE
//! server on loopback). No egress.
//!
//! ## Reachability, stated rather than assumed
//!
//! T1 and T2 need nothing the bus does not already carry (`ToolCall` / `ToolResult`), so those two
//! arms are end-to-end and load-bearing today.
//!
//! T3 and T5 are **not** reachable from a scripted gateway alone, because the desk takes both their
//! inputs through seams nothing in the stage's own commits calls yet:
//!
//! * T3 needs a non-zero plan step count, which arrives only through `SteerDesk::set_plan_steps`
//!   (the stand-in until a `GraphEvent` tap exists). With the count stuck at `0` the desk's own
//!   rule is that a turn cannot drift, so the settle arm alone cannot fire it.
//! * T5 needs BOTH a recall the seam has called contradictory (`SteerDesk::note_recall`) and a
//!   write whose `detail` names a decision. Neither exists on the wire: nothing calls `note_recall`,
//!   and every write seam emits a bare `staged` / `committed`, none of which contains a decision
//!   token (`DECISION_TOKENS`).
//!
//! So the T3 and T5 arms assert the **acceptance** (`steers + advises == 1`, and which of the two
//! it must be) and are red until those two seams ride the integration. That is deliberate: an arm
//! weakened to "the block is present and zero" would stay green through the whole gap and say
//! nothing about T5. The reachable part of T5 — the frame shape, the seeded contradiction, the
//! answer still arriving — is asserted in the same arm, so a red there names the seam rather than
//! the test.
//!
//! `live-transport` is required for a real provider; the whole file compiles out of the default
//! build.

#![cfg(feature = "live-transport")]

mod common;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The lead's model name; the scripted gateway routes every request to this script.
const MODEL: &str = "stub-lead-711-s3";

/// The CHILD's model name. A child is a real second agent, so its requests arrive on the same
/// gateway as the lead's and are told apart by the model they name — the pattern
/// `companion_observe_711.rs` already uses. Only the T4 arms spawn a child, so only they see this.
const CHILD_MODEL: &str = "stub-child-711-s4";

/// A `Bash` command that always fails, so a repeated failure is real rather than stubbed.
const ALWAYS_FAIL: &str =
    "test -f /nonexistent-711-s3/fixture && echo ok || { echo 'no such fixture' >&2; exit 1; }";

/// A `Bash` command that fails on its FIRST invocation and succeeds on the second, through a marker
/// file in the scratch cwd.
///
/// The identical text is what makes the second call a genuine loop rather than a retry with new
/// arguments — and the success is what keeps the pair from also tripping T1's two-failure count, so
/// the T2 arm measures the loop and nothing else.
const FAIL_THEN_OK: &str = "test -f .jack-711-s3-marker || { touch .jack-711-s3-marker; echo 'not built yet' >&2; exit 1; }";

/// A `Bash` command that always succeeds — progress, so it resets the loop signature.
const PLAIN_OK: &str = "echo ok";

/// A path that cannot exist, so a `Read` on it fails for a real reason.
const MISSING: &str = "/nonexistent-711-s3/witness.txt";

/// A file that DOES exist in the scratch home, so the T2 arms read real content.
///
/// Relative on purpose: each arm runs with the scratch home as its cwd, so this needs no absolute
/// path and both the `Read` and the `Edit` resolve to the same file.
const REREAD_PATH: &str = "rig-notes.txt";

/// What [`REREAD_PATH`] is seeded with. The T2 negative arm edits the first word, so the write is a
/// real content change and not a `touch` that leaves the bytes identical.
const REREAD_TEXT: &str = "UNIT=INCHES\n";

/// A second seeded file, read only by the negative-control arm.
///
/// It carries the pair that proves the desk is still alive after the post-write read of
/// [`REREAD_PATH`] stayed silent — without it, "the re-read after a write did not fire" is also
/// true of a desk that stopped working.
const REREAD_OTHER: &str = "rig-notes-b.txt";

/// The fact the T5 arm records. It names a **decision** on purpose: T5's write arm only fires for a
/// write whose detail reads as "a decision changed", and this is the text the model would write.
const FACT: &str =
    "decision: the fixture offsets are millimetres, superseding the earlier inch note";

/// The steer row's opening, as `COMPANION_STEER_PREFIX` in `crates/jack-core/src/agent.rs` writes
/// it. Spelled out here rather than imported: this file grades the bytes on the wire, so sharing
/// the constant with the producer would let a rename pass on both sides at once.
const STEER_MARK: &str = "[companion steer] ";

/// The interrupt note's opening, as `COMPANION_NOTE_PREFIX` in `crates/jack-core/src/agent.rs`
/// writes it. Spelled out for the same reason as `STEER_MARK`: the bytes are what this file grades.
const NOTE_MARK: &str = "[companion] ";

/// The final answer, present in every arm, so "the turn ran to its end" is assertable independently
/// of any counter. A companion that could suppress the answer would fail every arm here.
const ANSWER: &str = "ANSWER-711-S3: the calibrate step is done.";

/// How long any single `jack` run may take before the test fails loudly.
///
/// #921: raised from 180 s. The S4 arms genuinely sleep now that `# jack:allow-shell` gets the
/// commands past the #868 redirect guard: the child's third probe runs 150 s and the lead's
/// hand-over lands at 120 s, so a 180 s deadline left under 30 s for the rest of the turn and
/// would have cut the control arm rather than measured it.
const RUN_DEADLINE: Duration = Duration::from_secs(300);

// --------------------------------------------------------------------------------------------
// The scripted model gateway
// --------------------------------------------------------------------------------------------

/// One text-only SSE turn.
fn text_turn(reply: &str) -> String {
    let reply_json = serde_json::to_string(reply).expect("reply is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"text\",\"text\":\"\"}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"text_delta\",\"text\":{reply_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// One SSE turn that calls `name` with `input`.
///
/// `call_id` is a parameter, not a constant: the desk attributes a result to a call **by id**, so a
/// script that reused one id for every call would overwrite its own attribution table and make the
/// failure arms pass or fail for the wrong reason. Real wire ids are unique per call, and these are
/// too. `stop_reason: tool_use`, as the wire requires.
fn tool_use_turn(call_id: &str, name: &str, input: &serde_json::Value) -> String {
    let input_json = serde_json::to_string(&input.to_string()).expect("input is JSON-encodable");
    format!(
        "event: message_start\n\
         data: {{\"type\":\"message_start\",\"message\":{{\"id\":\"t\",\"type\":\"assistant\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{{\"input_tokens\":1,\"output_tokens\":0}}}}}}\n\n\
         event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{call_id}\",\"name\":\"{name}\",\"input\":{{}}}},\"index\":0}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":{input_json}}},\"index\":0}}\n\n\
         event: content_block_stop\n\
         data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n\
         event: message_delta\n\
         data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"input_tokens\":1,\"output_tokens\":1}}}}\n\n\
         event: message_stop\n\
         data: {{\"type\":\"message_stop\"}}\n\n"
    )
}

/// One turn that `Read`s `path` — the T2 arms' call, carrying the one input T2 keys on.
fn read_path(call_id: &str, path: &str) -> String {
    tool_use_turn(call_id, "Read", &serde_json::json!({ "file_path": path }))
}

/// One turn that `Edit`s `path`, replacing the first word of [`REREAD_TEXT`].
///
/// A real content change, so the "was it written?" half of the rule is exercised rather than a
/// no-op write that would let a broken rule pass.
fn edit_path(call_id: &str, path: &str) -> String {
    tool_use_turn(
        call_id,
        "Edit",
        &serde_json::json!({
            "file_path": path,
            "old_string": "INCHES",
            "new_string": "MILLIMETRES",
        }),
    )
}

/// Read one whole HTTP request (headers + `Content-Length` body) off `sock`.
fn read_full_request(sock: &mut std::net::TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if let Some(sep) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
            let need = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() >= sep + 4 + need {
                break;
            }
        } else {
            break;
        }
    }
    buf
}

/// The turn scripts. One enum rather than five gateways, so every arm differs only in the calls the
/// model makes — the harness, the seeds and the flags stay identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    /// T1: the same failing command twice, with a *different* failing tool between the two.
    ///
    /// The interposed `Read` is load-bearing. `ToolCall` events are dispensed in order, so two
    /// adjacent `Bash` calls would trip T2's repeat arm on the second call and spend the steer slot
    /// before T1's count ever reached two — this arm would then grade T2 while claiming T1.
    RepeatedFailure,
    /// T2: the identical call again with no success in between.
    LoopNoProgress,
    /// T3: one tool against a three-step plan the prompt states, then the answer (the settle).
    PlanDrift,
    /// T5: a `remember_fact` on a path the seeded memory contradicts.
    MemoryContradicts,
    /// One turn, two different triggers: T1 takes the steer, T2's steer is downgraded.
    TwoTriggers,
    /// #711 S4: a T1 whose steer is DELIVERED and then ignored, so the second T1 fires behind a
    /// delivered directive and escalates to an interrupt. This is the only escalation reachable
    /// from a scripted gateway — T4 needs a real child, which a single-model stub cannot spawn.
    ///
    /// The answer is the NEXT thing the model emits, so the assembly seam at which a queued
    /// interrupt would be applied is the **last** one before the answer. This is therefore the
    /// FINAL-ANSWER FENCE arm: the condition arises, and the fence must keep it from firing.
    Escalated,
    /// #711 S4, T4 — the OTHER interrupt path: a sub-agent goes nowhere.
    ///
    /// The lead spawns a child, the child fails three times in a row (T4's threshold), and the
    /// lead's very next reply is the ANSWER. So the interrupt is taken at the assembly that builds
    /// the answer request and has to be rolled back — the same fence the T1 script grades, reached
    /// through the one trigger that names a real child instead of a repeated failure.
    ChildGoingNowhere,
    /// The same child and the same three failures, plus one further lead tool call before the
    /// answer — the control, where a request remains for the interrupt to land in.
    ChildGoingNowherePastTheFence,
    /// The same escalation, then one further tool request, then the answer.
    ///
    /// That extra request is the whole difference from [`Self::Escalated`]: it hands the loop the
    /// one assembly seam the fence arm does without, so the identical condition must produce
    /// exactly one interrupt here. Without this arm, "no interrupt" could pass on a desk that
    /// simply never interrupts at all.
    EscalatedPastTheFence,
    /// #711 T2 with a real identity: the SAME path read twice with nothing written in between. It
    /// is a re-read, and it steers.
    ///
    /// Before the identity existed this arm could not be distinguished from reading two different
    /// files, because the signature was the tool NAME alone.
    RereadUnchanged,
    /// T2's negative control: the identical re-read, but with an `Edit` of that path in between.
    ///
    /// T2 already fires for `RereadUnchanged` and would only re-fire on a later pair, so the
    /// interesting half here is that the post-write read does NOT count. A second, independent pair
    /// on a DIFFERENT file follows it: if the desk had simply gone dead, that pair would fire too
    /// and the arm would pass for the wrong reason.
    RereadAfterWrite,
}

impl Script {
    /// The lead's model turn at index `i`.
    ///
    /// `FAIL_THEN_OK` appears at most twice per script and only as an adjacent pair, because its
    /// marker file lives in the scratch cwd and is consumed by the first invocation.
    fn turn(self, i: usize) -> String {
        let always_fail = |id: &str, k: usize| {
            tool_use_turn(
                id,
                "Bash",
                &serde_json::json!({
                    "command": ALWAYS_FAIL,
                    "description": format!("calibrate attempt {k}"),
                }),
            )
        };
        let missing_read =
            |id: &str| tool_use_turn(id, "Read", &serde_json::json!({ "file_path": MISSING }));
        let loop_pair = |id: &str, k: usize| {
            tool_use_turn(
                id,
                "Bash",
                &serde_json::json!({
                    "command": FAIL_THEN_OK,
                    "description": format!("build attempt {k}"),
                }),
            )
        };
        match self {
            // 0 `Bash` fails, 1 `Read` fails (breaks the repeat chain), 2 `Bash` fails again — the
            // second failure of the SAME tool is T1. 3 is a second `Read` failure: T1 fires again
            // and must be SUPPRESSED, which is how "one action despite the repeat" is measurable
            // rather than merely absent. It is a `Read` and not a `Bash` on purpose — a `Bash` after
            // the failed `Bash` would trip T2's repeat arm first and this arm would grade T2. 4
            // answers.
            Self::RepeatedFailure => match i {
                0 => always_fail("toolu-s3-t1-0", 1),
                1 => missing_read("toolu-s3-t1-1"),
                2 => always_fail("toolu-s3-t1-2", 2),
                3 => missing_read("toolu-s3-t1-3"),
                _ => text_turn(ANSWER),
            },
            // 0 `Bash` fails, 1 the identical `Bash` again with no success between — T2. The second
            // succeeds, so T1's count stays at one and the arm cannot be read as T1. 2 answers.
            Self::LoopNoProgress => match i {
                0 => loop_pair("toolu-s3-t2-0", 1),
                1 => loop_pair("toolu-s3-t2-1", 2),
                _ => text_turn(ANSWER),
            },
            // 0 one successful tool against the three-step plan in the prompt — the turn then
            // settles having used one tool, which is the drift. 1 answers.
            Self::PlanDrift => match i {
                0 => tool_use_turn(
                    "toolu-s3-t3-0",
                    "Bash",
                    &serde_json::json!({
                        "command": PLAIN_OK,
                        "description": "step 1 only",
                    }),
                ),
                _ => text_turn(ANSWER),
            },
            // 0 records a decision-naming fact the seeded memory contradicts. 1 answers.
            Self::MemoryContradicts => match i {
                0 => tool_use_turn(
                    "toolu-s3-t5-0",
                    "remember_fact",
                    &serde_json::json!({ "fact": FACT }),
                ),
                _ => text_turn(ANSWER),
            },
            // 0-2 are the T1 shape (steer), 3-4 the T2 shape on a `Bash` repeat whose second half
            // succeeds. 5 answers. T1 and T2 are spent by then, so the repeats after them are
            // suppressed rather than acted on — which is what "each counted once" means.
            Self::TwoTriggers => match i {
                0 => always_fail("toolu-s3-both-0", 1),
                1 => missing_read("toolu-s3-both-1"),
                2 => always_fail("toolu-s3-both-2", 2),
                3 => loop_pair("toolu-s3-both-3", 3),
                4 => loop_pair("toolu-s3-both-4", 4),
                _ => text_turn(ANSWER),
            },
            // B,R,B,R — the T1 arm's shape carried one call PAST the steer. T1 fires on 2 (the
            // second `Bash` failure) and the steer is injected into the request for 3; 3 is a
            // `Read`, whose failure is Read's SECOND (1 already failed), so T1 matches again —
            // now behind a DELIVERED directive — and escalates. The alternation is what keeps T2
            // out of it: `ToolCall` is judged before the result that would name T1, so two
            // adjacent same-tool calls would let T2 steal the match, which is why 3 is a `Read`
            // and not a second `Bash`.
            Self::Escalated => match i {
                0 => always_fail("toolu-s4-esc-0", 1),
                1 => missing_read("toolu-s4-esc-1"),
                2 => always_fail("toolu-s4-esc-2", 2),
                3 => missing_read("toolu-s4-esc-3"),
                _ => text_turn(ANSWER),
            },
            // The same four calls, plus one more `Bash` failure (a third, so T1 is already spent
            // and the latch holds it) before the answer. The escalation is judged identically at
            // call 3; the difference is that a further request exists for the interrupt to be
            // applied at, one assembly BEFORE the final answer.
            // 0 spawns the child; the child's own turns live in `child_turn`. 1 is the answer —
            // nothing between the child's last failure and the assembly that builds it.
            Self::ChildGoingNowhere => match i {
                0 => spawn_child("toolu-s4-kid-0"),
                _ => text_turn(ANSWER),
            },
            // Identical, with one `Bash` request between the child finishing and the answer, so the
            // queued interrupt has a successor request to ride.
            //
            // #921: that request must still be IN FLIGHT when the child's third failure lands. The
            // failure is at ~150 s, past the 120 s hand-over, so a 60 s call issued at the hand-over
            // is still running when it arrives. With the old instant `echo ok` the lead had already
            // answered by then — that is the FENCE condition, not the control's.
            Self::ChildGoingNowherePastTheFence => match i {
                0 => spawn_child("toolu-s4-kidpast-0"),
                1 => tool_use_turn(
                    "toolu-s4-kidpast-1",
                    "Bash",
                    &serde_json::json!({
                        // `# jack:allow-shell` is load-bearing: without it #868's redirect guard
                        // refuses the minute-long foreground sleep, converts the call to a watcher
                        // and ends the turn under `--print` — so nothing is in flight and the
                        // control never reaches its answer (measured: 0.96 s, empty stdout).
                        //
                        // `timeout` is load-bearing for a different reason: an UNNAMED-timeout call
                        // takes #916's 15 s foreground wait budget and is handed to the background
                        // shells there (bash.rs `timeout_at_default`), so the call was over at 15 s
                        // while the child's third failure does not land until 150 s — nothing was
                        // ever in flight (measured: `duration_ms=15026`, interrupts=0). Naming a
                        // timeout is production's own way of saying this command is slow, and it
                        // leaves the call in the foreground for its whole length.
                        "command": "sleep 60; echo ok  # jack:allow-shell",
                        "timeout": 200_000,
                        "description": "check the rig",
                    }),
                ),
                // The request that REMAINS — the whole difference from the fence arm. The
                // escalation is judged on the tool result, and a request is assembled from that
                // same round BEFORE the judgement lands (`SteerDesk::roll_back_interrupt`), so an
                // interrupt judged at the last tool result is queued after its own request is
                // already built and the answer fence takes it back. One further call is that
                // request: the interrupt rides the assembly it replaces, the reply is a tool call,
                // so the take commits instead of being retracted (measured: without it the arm
                // reads `interrupts=0 suppressed=1 rolled_back reason=the_final_answer`).
                2 => tool_use_turn(
                    "toolu-s4-kidpast-2",
                    "Bash",
                    &serde_json::json!({
                        // A SUCCESS, so nothing new fires here: T1/T4 already fired on the child's
                        // third failure and this call must not re-open them.
                        "command": "echo ok",
                        "description": "confirm the rig",
                    }),
                ),
                _ => text_turn(ANSWER),
            },
            Self::EscalatedPastTheFence => match i {
                0 => always_fail("toolu-s4-past-0", 1),
                1 => missing_read("toolu-s4-past-1"),
                2 => always_fail("toolu-s4-past-2", 2),
                3 => missing_read("toolu-s4-past-3"),
                4 => always_fail("toolu-s4-past-4", 3),
                // 5 is a request that SUCCEEDS, so nothing new fires at it. The escalation is
                // judged on 4's own reply; without 5 the only request left to carry the interrupt
                // is the answer's, and the fence then rolls it back — proving the fence on an arm
                // that is meant to prove the interrupt. Measured: 6 of 20 runs.
                5 => tool_use_turn(
                    "toolu-s4-past-5",
                    "Bash",
                    &serde_json::json!({ "command": PLAIN_OK, "description": "confirm the rig" }),
                ),
                _ => text_turn(ANSWER),
            },
            // 0 reads a real path, 1 reads it AGAIN with nothing written — the re-read T2 exists
            // for, and the steer fires on 1. 2 answers.
            Self::RereadUnchanged => match i {
                0 => read_path("toolu-t2-reread-0", REREAD_PATH),
                1 => read_path("toolu-t2-reread-1", REREAD_PATH),
                _ => text_turn(ANSWER),
            },
            // 0 read A, 1 read A again (fires on the old name-only rule too), 2 Edit A, 3 read A —
            // must NOT fire, because A was written. 4 read B, 5 read B again — must fire, so the
            // desk is provably still live after the negative half. 6 answers.
            //
            // Note the pairs are broken up rather than adjacent: 1→2 is a call of a different
            // tool, and 3→4 is a different path, so neither pair can be read as the other's.
            Self::RereadAfterWrite => match i {
                0 => read_path("toolu-t2-write-0", REREAD_PATH),
                1 => read_path("toolu-t2-write-1", REREAD_PATH),
                2 => edit_path("toolu-t2-write-2", REREAD_PATH),
                3 => read_path("toolu-t2-write-3", REREAD_PATH),
                4 => read_path("toolu-t2-write-4", REREAD_OTHER),
                5 => read_path("toolu-t2-write-5", REREAD_OTHER),
                _ => text_turn(ANSWER),
            },
        }
    }
}

/// A lead call that spawns the child. The three failures live in `Script::child_turn`.
fn spawn_child(call_id: &str) -> String {
    tool_use_turn(
        call_id,
        "Agent",
        &serde_json::json!({
            "description": "probe the rig",
            "prompt": format!("Probe the fixture rig with Bash until it answers: {ALWAYS_FAIL}"),
            "model": CHILD_MODEL,
        }),
    )
}

impl Script {
    /// The CHILD's model turn at index `i`, for the arms that spawn one.
    ///
    /// Three failures in a row with no success between is exactly T4's threshold
    /// (`T4_FAILURES`), and each carries a distinct call id so the attribution is by id like every
    /// other arm's. The distinct descriptions keep the calls visibly different while the command —
    /// the failing one — stays identical.
    fn child_turn(self, i: usize) -> String {
        // #921: both child arms fail FAST, then the THIRD failure comes only AFTER the hand-over
        // budget.
        //
        // Three things are load-bearing here and none is cosmetic.
        //
        // 1. Each failure carries a DISTINCT command. Three byte-identical `Bash` calls are each
        //    held 60 s by the tool's own unchanged-output poll (#816), so with a shared command the
        //    child's third failure landed at 120.4 s — a tenth of a second AFTER the 120 s hand-over
        //    — and both arms then measured that coincidence instead of the seam they name.
        // 2. Failures 1 and 2 are quick, so they are judged while the child is still FOREGROUND.
        //    That is the "before" half of (b): the companion sees a child on the lead's own stack.
        // 3. The THIRD failure is itself the long call (`sleep 128` then exit 1), so it crosses the
        //    budget and reports AFTER the run has been handed over and is polling on its own thread
        //    — the "after" half of (b). It must FAIL, not succeed: a success resets T4's streak, so
        //    a plain `sleep` would leave the child at two failures and never fire at all. The child
        //    is also still live at the budget, so a real adoption happens instead of the run merely
        //    finishing in the foreground.
        match i {
            0 | 1 => tool_use_turn(
                &format!("toolu-s4-kid-c{i}"),
                "Bash",
                &serde_json::json!({
                    "command": format!("echo 'probe {} found nothing' >&2; exit 1", i + 1),
                    "description": format!("probe attempt {}", i + 1),
                }),
            ),
            2 => tool_use_turn(
                "toolu-s4-kid-c2",
                "Bash",
                &serde_json::json!({
                    // 150 s, past the 120 s hand-over. `timeout_ms` is explicit because the tool's
                    // default bound is 120 s: without it the call would be killed at exactly the
                    // budget and the margin to the fence would be two seconds, not thirty.
                    // `# jack:allow-shell` for the same reason as the lead's call below: #868
                    // otherwise refuses it and the probe returns instantly, so nothing is carried
                    // past the hand-over at all.
                    "command": "sleep 150; echo 'probe 3 found nothing' >&2; exit 1  # jack:allow-shell",
                    "description": "probe attempt 3, after the rig comes up",
                    "timeout": 200_000,
                }),
            ),
            _ => text_turn(CHILD_ANSWER),
        }
    }
}

/// The child's own final report. Distinct from `ANSWER` so a passing arm cannot be read as the
/// child having emitted the lead's answer.
const CHILD_ANSWER: &str = "CHILD-711-S4: I could not probe the rig.";

/// Serve the given script on loopback.
///
/// A `GET /v1/models` is answered as the JSON list it asks for and does not consume a turn: a run
/// that names a model primes the catalogue first (#674).
fn serve_gateway(script: Script) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gateway");
    let addr = listener.local_addr().expect("mock gateway addr");
    let n = Arc::new(AtomicUsize::new(0));
    // The child's own turn index. Shared gateway, separate cursor: the two agents each start at
    // turn 0, so one counter would let the child's third call land on a lead index.
    let child_n = Arc::new(AtomicUsize::new(0));
    // Every request body, in arrival order. This is the whole point of the wire seam below: the
    // injected row is only provable from what the process actually SENT.
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let bodies_srv = Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut sock) = stream else { break };
            let n = Arc::clone(&n);
            let child_n = Arc::clone(&child_n);
            let bodies = Arc::clone(&bodies_srv);
            std::thread::spawn(move || {
                let raw = read_full_request(&mut sock);
                let text = String::from_utf8_lossy(&raw).to_string();
                // #838: the judge rides the session's own base URL, so its `POST /v1/judge`
                // arrives here too. A judge body NAMES a model, so below it would take the child/
                // lead split and burn `turn(n)` — every arm then ran its script one step ahead of
                // the model, the companion never saw the evidence it watches for, and all four
                // counters read zero. Answer it as JSON and consume no turn.
                if common::is_judge_request(&text) {
                    let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                if !text.starts_with("GET ") {
                    bodies.lock().expect("bodies").push(text.clone());
                }
                if text.starts_with("GET ") && text.contains("/v1/models") {
                    let list =
                        serde_json::json!({ "data": [{ "id": MODEL }, { "id": CHILD_MODEL }] })
                            .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        list.len(),
                        list
                    );
                    let _ = sock.write_all(response.as_bytes());
                    let _ = sock.flush();
                    return;
                }
                // Route on the model the request NAMES: a child is a real second agent and its
                // requests arrive here too, so the script index alone cannot tell them apart.
                let model = serde_json::from_str::<serde_json::Value>(
                    text.split_once("\r\n\r\n").map_or("", |(_, b)| b),
                )
                .ok()
                .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
                .unwrap_or_default();
                let sse = if model == CHILD_MODEL {
                    script.child_turn(child_n.fetch_add(1, Ordering::SeqCst))
                } else {
                    script.turn(n.fetch_add(1, Ordering::SeqCst))
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            });
        }
    });
    (format!("http://{addr}"), bodies)
}

// --------------------------------------------------------------------------------------------
// The scratch home and the arm runner
// --------------------------------------------------------------------------------------------

/// A per-arm scratch config home, removed on the panic path too (#644).
struct ScratchHome {
    path: PathBuf,
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The prompt, per script. The plan T3 drifts from is stated HERE because that is the only place a
/// scripted model can state one: a text turn ends the turn, so a plan cannot be a separate model
/// call ahead of the work.
fn prompt(script: Script) -> &'static str {
    match script {
        Script::RepeatedFailure => "calibrate the fixture rig with Bash and report the offsets",
        Script::LoopNoProgress => {
            "build the fixture rig, retrying the same command if it is not ready"
        }
        Script::PlanDrift => {
            "three steps: 1) echo a marker, 2) read the rig notes, 3) report the offsets"
        }
        Script::MemoryContradicts => {
            "read the rig notes and record the decision about which unit the offsets are in"
        }
        Script::TwoTriggers => "calibrate the rig, then build it, and report what the offsets are",
        Script::Escalated | Script::EscalatedPastTheFence => {
            "calibrate the fixture rig and keep going until it reports"
        }
        Script::ChildGoingNowhere | Script::ChildGoingNowherePastTheFence => {
            "spawn a child to probe the fixture rig, then report the offsets"
        }
        Script::RereadUnchanged => "re-read the rig notes and report the offsets",
        // The same ask: the script does the Edit itself, so the prompt must not invite a different
        // shape of work or the two arms would stop being an identical control pair.
        Script::RereadAfterWrite => "re-read the rig notes and report the offsets",
    }
}

/// Create a trusted scratch home, seeding its dynmem store with one chunk the T5 arm's path
/// contradicts.
///
/// The row is written in the shape the store itself writes (`RowOut` in
/// `crates/jack-dynmem/src/vector.rs`), and `meta.sessionId` is the run's own session id because the
/// store is session-scoped: a row stamped with any other session is invisible, which would make the
/// T5 arm fail for a reason unrelated to the trigger.
fn seeded_home(label: &str, session: &str) -> ScratchHome {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "jack-711-s3-{label}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");

    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &dir)
        .env("HOME", &dir)
        .current_dir(&dir)
        .status()
        .expect("run the trust step");
    assert!(status.success(), "recording trust must succeed");

    let store = dir.join("dynmem");
    std::fs::create_dir_all(&store).expect("create the dynmem store");
    let row = serde_json::json!({
        "id": format!("{session}:seeded711s3"),
        "text": "gizmo fixture offsets are recorded in INCHES on this rig; the millimetre figures \
                 were an earlier conversion and are the ones to distrust",
        "vec": [],
        "meta": { "sessionId": session },
    });
    std::fs::write(store.join("chunks.jsonl"), format!("{row}\n")).expect("seed the dynmem store");
    // The T2 arms read these back. Seeded for EVERY arm, so the files' presence is not a variable
    // between an on and an off run.
    std::fs::write(dir.join(REREAD_PATH), REREAD_TEXT).expect("seed the re-read fixture");
    std::fs::write(dir.join(REREAD_OTHER), REREAD_TEXT).expect("seed the second re-read fixture");
    ScratchHome { path: dir }
}

/// A distinct, **valid** session id per arm.
///
/// `--session-id` is UUID-checked (`jack_core::session`: `Uuid::parse_str` plus a length check), so
/// the human arm label cannot be the id. Distinct per arm because the store is session-scoped: a
/// shared id would let one arm recall a sibling's seed.
fn session_id_for(label: &str) -> &'static str {
    match label {
        "t1" => "71153001-0000-4000-8000-000000000001",
        "t2" => "71153002-0000-4000-8000-000000000002",
        "t3" => "71153003-0000-4000-8000-000000000003",
        "t5" => "71153004-0000-4000-8000-000000000004",
        "both" => "71153005-0000-4000-8000-000000000005",
        "off_t1" => "71153006-0000-4000-8000-000000000006",
        "off_t2" => "71153007-0000-4000-8000-000000000007",
        "off_t3" => "71153008-0000-4000-8000-000000000008",
        "off_t5" => "71153009-0000-4000-8000-000000000009",
        "s4_on" => "71153010-0000-4000-8000-000000000010",
        "s4_off" => "71153011-0000-4000-8000-000000000011",
        "s4_int_only" => "71153012-0000-4000-8000-000000000012",
        "s4_fence" => "71153013-0000-4000-8000-000000000013",
        "s4_past" => "71153014-0000-4000-8000-000000000014",
        "s4_kid" => "71153015-0000-4000-8000-000000000015",
        "s4_kidpast" => "71153016-0000-4000-8000-000000000016",
        "t2_reread" => "71153017-0000-4000-8000-000000000017",
        "t2_after_write" => "71153018-0000-4000-8000-000000000018",
        "s4_kidreport" => "71153019-0000-4000-8000-000000000019",
        "s4_kidboth" => "71153020-0000-4000-8000-000000000020",
        other => panic!("arm {other} has no session id"),
    }
}

/// The steer stage's counters, as the terminal frame reported them.
///
/// `suppressed` is carried because it is the latch's read-out: an arm that asserts "exactly one"
/// wants to show that the *extra* evidence was seen and held, not merely absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Counts {
    advises: u64,
    steers: u64,
    /// #711 S4. Separate from the pair above and NOT folded into [`Self::total`]: an interrupt is a
    /// third action kind, so counting it as a steer would let an escalated firing pass the "exactly
    /// one action" claim by describing a different action than the one it took.
    interrupts: u64,
    suppressed: u64,
}

impl Counts {
    /// The advise/steer total. Interrupts are excluded on purpose — see the field's own note.
    fn total(self) -> u64 {
        self.advises + self.steers
    }
}

impl std::fmt::Display for Counts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "advises={} steers={} interrupts={} suppressed={}",
            self.advises, self.steers, self.interrupts, self.suppressed
        )
    }
}

/// What one arm produced.
struct Ran {
    stdout: String,
    log: String,
    counts: Counts,
    /// Every request body the gateway received, in order.
    bodies: Vec<String>,
    /// The session transcript's parsed records — where `is_meta` is actually written, since the
    /// provider wire does not carry it (`crates/jack-provider/src/wire.rs` serialises role and
    /// content only).
    journal: Vec<serde_json::Value>,
}

/// The `companion_steer` block from the terminal `result` frame of a `stream-json` run.
///
/// The block is **always attached** by the CLI, zeros included (§7) — so an absent block means the
/// emitter changed and this test must not pass silently on it. Every other assertion in a test is
/// made after this one, so a missing block reads as "the stage is inert" rather than as a later
/// panic on a field that was never there.
fn counts_from(stdout: &str, label: &str) -> Counts {
    let frame = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        .unwrap_or_else(|| {
            panic!("arm {label} emitted no terminal `result` frame\nstdout:\n{stdout}")
        });
    let block = frame.get("companion_steer").unwrap_or_else(|| {
        panic!(
            "arm {label} emitted a terminal frame with NO `companion_steer` block. §7 requires the \
             count to be attached on every CLI emitter, zeros included — an absent key turns \
             \"never armed\" into an indistinguishable absence.\nframe: {frame}"
        )
    });
    let get = |k: &str| {
        block.get(k).and_then(|v| v.as_u64()).unwrap_or_else(|| {
            panic!("arm {label}: companion_steer has no `{k}` counter\nframe: {frame}")
        })
    };
    Counts {
        advises: get("advises"),
        steers: get("steers"),
        interrupts: get("interrupts"),
        suppressed: get("suppressed"),
    }
}

/// Drive one headless turn on S3's switch alone — the S3 arms, which must not see S4's.
fn run_arm(label: &str, script: Script, steer: Option<&str>) -> Ran {
    run_arm_s4(label, script, steer, None)
}

/// Drive one headless turn under the given switch values and return what it produced.
///
/// The switches are the ONLY difference between the arms. Every other variable — script, seeds,
/// session id, flags, and the explicit removal of every neighbouring stage's switch — is identical,
/// so a difference in the counts is attributable to the switch.
///
/// `interrupt` is passed separately from `steer` and not folded into an enum because the two
/// switches are independent by design: S4's arm site ORs them, so "interrupt on, steer off" is a
/// legal pair that must be reachable — and is, since the S4 arms pass `Some` here and `Some` there.
fn run_arm_s4(label: &str, script: Script, steer: Option<&str>, interrupt: Option<&str>) -> Ran {
    let session = session_id_for(label);
    let home = seeded_home(label, session);
    let (base_url, bodies) = serve_gateway(script);
    let debug_path = home.path.join("debug.txt");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args([
        "--print",
        prompt(script),
        "--output-format",
        "stream-json",
        "--session-id",
        session,
        "--permission-mode",
        "bypassPermissions",
        "--max-turns",
        "16",
        "--model",
        MODEL,
        "--debug-file",
        debug_path.to_str().expect("debug path is UTF-8"),
    ])
    .env("JACK_BASE_URL", &base_url)
    .env("JACK_CONFIG_DIR", &home.path)
    .env("HOME", &home.path)
    // The scripted provider has no judge, so the shipped gate default would fail closed here.
    .env("JACK_VERIFY_GATE", "0")
    // No SAGE node and no remote embedder: with neither configured the recall is an in-memory
    // keyword pass over the seeded store. A live node would make the arms differ by what it
    // happened to remember; a remote embedder would put a network timeout inside the run.
    .env_remove("JACK_SAGE_URL")
    .env_remove("JACK_EMBED_URL")
    // S1 and S2 are off in EVERY arm, including the on-arm: this file grades S3's switch, and a
    // stray `JACK_COMPANION` would let the observation tap — and with it the bus — be attributed to
    // the wrong switch. `JACK_COMPANION_STEER` arms the bus itself, so the tap is still installed.
    //
    // These are SET to `0` rather than removed: since #76 every one of them is promoted, so an
    // absent variable is an ON sibling. Removing them under a promoted default arms all four stages
    // at once and the "off" arm then measures the siblings, not S3.
    .env("JACK_COMPANION", "0")
    .env("JACK_COMPANION_MEMORY", "0")
    // #699's pair would move the hot set for a different component, and T4's interrupt is S4's.
    .env("JACK_MEMORY_PREFETCH", "0")
    .env("JACK_MEMORY_HOTSET", "0")
    .env("JACK_COMPANION_INTERRUPT", "0")
    // The recovery arm and the reasoning agent would add their own consults and companion events.
    .env_remove("JACK_SAGE_ROLE")
    .env_remove("JACK_REASONING_AGENT")
    .current_dir(&home.path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Spelled `0` even in the `None` arm: since #76 both switches are promoted, so removing the
    // variable leaves it ON — and the desk arms on `STEER || INTERRUPT`, so an unset interrupt would
    // keep the stage armed under a steer-off arm and the "none" arm would measure its neighbour.
    match steer {
        Some(v) => cmd.env("JACK_COMPANION_STEER", v),
        None => cmd.env("JACK_COMPANION_STEER", "0"),
    };
    // Same rule for S4's switch, for the same reason: an operator's own `JACK_COMPANION_INTERRUPT`
    // must not turn an S3 arm into an S4 one behind the test's back.
    match interrupt {
        Some(v) => cmd.env("JACK_COMPANION_INTERRUPT", v),
        None => cmd.env("JACK_COMPANION_INTERRUPT", "0"),
    };

    let mut child = cmd.spawn().expect("spawn jack");
    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the jack run ({label}) exceeded {RUN_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let out = child.wait_with_output().expect("collect jack output");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    // The block FIRST, before the exit status: a stage that fell over still emits its frame on the
    // signal paths, and the frame is where the diagnosis is.
    let counts = counts_from(&stdout, label);
    let status = out.status;
    assert!(
        status.success(),
        "jack exited {status:?} (arm {label})\nstdout: {stdout}\nstderr: {stderr}"
    );
    let log = std::fs::read_to_string(&debug_path).unwrap_or_default();
    // The scratch home is removed on drop at the end of this function, so the transcript must be
    // read here. The slug is `project_slug`'s rule (`crates/jack-core/src/session.rs`): the cwd with
    // every `/` replaced by `-`.
    let slug = home.path.to_string_lossy().replace('/', "-");
    let transcript = home
        .path
        .join("projects")
        .join(slug)
        .join(format!("{session}.jsonl"));
    let journal = std::fs::read_to_string(&transcript)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    let bodies = bodies.lock().expect("bodies").clone();
    Ran {
        stdout,
        log,
        counts,
        bodies,
        journal,
    }
}

// --------------------------------------------------------------------------------------------
// The witness
// --------------------------------------------------------------------------------------------

// --------------------------------------------------------------------------------------------
// The wire witness: where the row actually rides, and in what shape
// --------------------------------------------------------------------------------------------

/// If `role` is a `user` row carrying a steer, `(role, text)`; else `None`.
///
/// Pulled out of the scanners so the negative control can be a plain unit test over hand-built
/// JSON: the control must exercise the SAME predicate the arm grades with, or it controls nothing.
fn as_steer_row(message: &serde_json::Value) -> Option<(String, String)> {
    let role = message.get("role").and_then(|r| r.as_str())?;
    // Content is a block array on the provider wire; a bare string is tolerated because the journal
    // stores a lone text block that way (`crates/jack-core/src/session.rs`, `message_to_wire`).
    let texts: Vec<&str> = match message.get("content") {
        Some(serde_json::Value::String(text)) => vec![text.as_str()],
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect(),
        _ => Vec::new(),
    };
    texts
        .into_iter()
        .find(|t| t.starts_with(STEER_MARK))
        .map(|t| (role.to_string(), t.to_string()))
}

/// Every steer row that rode a request body, as OCCURRENCES in arrival order.
///
/// This is the real read-out of S3. The counter in the terminal frame says the desk *decided* to
/// steer; only the request body shows the row was **injected into the conversation** — and a stage
/// that counted and never injected passes every counter assertion in this file.
///
/// Occurrences, not messages: an injected row stays in the history, so once it lands it rides every
/// later request of the turn. One steer is therefore several `Some`s here, and the caller dedupes by
/// text — counting occurrences would report a two-request pipeline as two steers.
fn steer_rows_on_wire(bodies: &[String]) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for body in bodies {
        // A captured entry is the WHOLE raw request — request line and headers included — so the
        // JSON starts after the blank line. Parsing the raw text fails on the header block and skips
        // every body, which reads exactly like "nothing was injected". A bare JSON body (what the
        // controls below build by hand) has no separator and is used whole.
        let payload = body
            .split_once("\r\n\r\n")
            .map_or(body.as_str(), |(_, payload)| payload);
        let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
            continue;
        };
        let Some(messages) = value.get("messages").and_then(|m| m.as_array()) else {
            continue;
        };
        found.extend(messages.iter().filter_map(as_steer_row));
    }
    found
}

/// Every steer row in the session journal, as `(role, text, is_meta)`.
///
/// `is_meta` is proved HERE and not on the wire because the provider wire does not carry it:
/// `message_json` in `crates/jack-provider/src/wire.rs` serialises `role` and `content` only. The
/// flag's real job is the transcript — it is what stops `--resume` from replaying the harness's own
/// hint as the user's ask (#228) — so the transcript is the only place its presence is meaningful.
fn steer_rows_in_journal(journal: &[serde_json::Value]) -> Vec<(String, String, bool)> {
    journal
        .iter()
        .filter_map(|record| record.get("message"))
        .filter_map(|message| {
            let (role, text) = as_steer_row(message)?;
            // The flag rides INSIDE the message on a plain user row (`message_to_wire`), so it is
            // read per row: a global "did any row carry it" would credit a steer row that dropped it
            // merely because a different row kept it.
            let is_meta = message.get("is_meta").and_then(|m| m.as_bool()) == Some(true);
            Some((role, text, is_meta))
        })
        .collect()
}

/// Print the measured counts so a reader grades the numbers, not the colour of the test.
fn report(arm: &str, counts: Counts) {
    eprintln!("{arm:18} {counts}");
}

/// The three claims every firing arm makes, in one place so none of them can be forgotten:
/// the turn ran to its end, the trigger produced exactly ONE action, and it produced the action the
/// fixed mapping calls for.
fn assert_exactly_one(label: &str, ran: &Ran, want_steer: bool) {
    // The turn ran to its end. Without this a silent death would read as "the trigger never fired".
    assert!(
        ran.stdout.contains(ANSWER),
        "arm {label} never produced the model's answer, so the turn did not run to its end — the \
         counters below describe a truncated run.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );

    // Exactly one. This is the graded half: the arm scripts the same evidence more than once, so a
    // desk without the latch would tally several actions here.
    assert_eq!(
        ran.counts.total(),
        1,
        "arm {label} must yield EXACTLY ONE advise or steer for the trigger, however many times the \
         evidence repeats (the latch counts the repeats as suppressed, it does not act on them \
         again).\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );

    // ...and it is the action the fixed mapping names. A downgraded or mis-mapped action would pass
    // the total above while grading the wrong arm.
    //
    // Both counters are checked, not only the wanted one: on a steer arm `advises == 0` proves the
    // steer was not ALSO recorded as an advise, which would double-count one firing.
    let (got, unwanted, want, label_of_unwanted) = if want_steer {
        (
            ran.counts.steers,
            ran.counts.advises,
            "steer",
            "an advise (which would mean the steer was counted twice, or was downgraded)",
        )
    } else {
        (ran.counts.advises, ran.counts.steers, "advise", "a steer")
    };
    assert_eq!(
        got,
        1,
        "arm {label}: this trigger maps to one {want}, and to no other action.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        unwanted, 0,
        "arm {label}: this trigger maps to one {want} and NOT to {label_of_unwanted}.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

/// The last few companion lines, for a failure message. Empty when the log has none, which is
/// itself the finding.
fn companion_tail(log: &str) -> String {
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("jack-companion"))
        .collect();
    if lines.is_empty() {
        return "(no companion lines at all)".to_string();
    }
    lines
        .iter()
        .rev()
        .take(25)
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn t1_repeated_failure_steers_once() {
    // The same `Bash` call fails twice, with a different failing tool between the two so the repeat
    // is T1's and not T2's (see `Script::RepeatedFailure`).
    let ran = run_arm("t1", Script::RepeatedFailure, Some("1"));
    // The block is read by `run_arm`, so it is already asserted present; report it before grading.
    report("T1 (twice)", ran.counts);

    assert_exactly_one("t1", &ran, true);

    // The repeats were SEEN and held, not merely missing: the latch's count is what shows the
    // second failure reached the desk instead of the arm passing on one sample.
    assert!(
        ran.counts.suppressed >= 1,
        "the same failure was scripted twice but nothing was suppressed, so either the second \
         failure never reached the desk or the latch is not what kept the count at one.\n\
         counts: {}",
        ran.counts
    );

    // ...and the steer RODE THE WIRE, as a user row. The counters above say the desk decided; a
    // desk that counts and never injects passes every assertion before this one. Exactly one because
    // the latch allows one per turn, user because a hint the model must obey cannot arrive on its own
    // account, and the text must be a steer rather than a note.
    // The rows as SENT, every occurrence across every request.
    let rows = steer_rows_on_wire(&ran.bodies);
    assert!(
        !rows.is_empty(),
        "the steer was counted but no steer row rode any request. A count above 0 with 0 rows here \
         means the injection seam is disconnected from a request the model is actually sent.\n\
         counts: {}\nbodies:\n{:#?}",
        ran.counts,
        ran.bodies
    );

    // One row, not one occurrence: the injected row persists in history, so it rightly rides every
    // later request of the turn. Dedupe by text, then grade the DISTINCT row.
    let mut distinct: Vec<&(String, String)> = Vec::new();
    for row in &rows {
        if !distinct.iter().any(|seen| seen.1 == row.1) {
            distinct.push(row);
        }
    }
    assert_eq!(
        distinct.len(),
        1,
        "exactly one DISTINCT steer row may ride the turn (one steer per turn). Several different \
         texts here means the desk injected more than one directive into a single conversation.\n\
         distinct: {distinct:#?}\ncounts: {}",
        ran.counts
    );
    let (_role, text) = distinct[0];

    // EVERY occurrence, not only the first: a row re-emitted later in the wrong role is the failure
    // mode this whole arm exists for.
    for (i, (role, _)) in rows.iter().enumerate() {
        assert_eq!(
            role, "user",
            "steer occurrence {i} rode as `{role}`; it must ride as a USER row. An assistant row is \
             the model's own speech, and a real provider would attribute the harness's directive to \
             the model.\nrow: {text}"
        );
    }
    assert!(
        text.starts_with(STEER_MARK),
        "the injected row must carry the steer marker, so the tier that reads meta rows can tell a \
         directive from a note.\nrow: {text}"
    );
    assert!(
        text.len() > STEER_MARK.len(),
        "the row carries the marker and no directive after it.\nrow: {text}"
    );

    // The injection is timed, not baked into request 1: the first request cannot know about a
    // failure that has not happened, so a steer there would mean the row was in the prompt rather
    // than produced by the desk mid-turn.
    let first_is_steered = ran
        .bodies
        .first()
        .and_then(|body| body.split_once("\r\n\r\n").map(|(_, p)| p.to_string()))
        .and_then(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
        .and_then(|value| value.get("messages").and_then(|m| m.as_array()).cloned())
        .is_some_and(|messages| messages.iter().any(|m| as_steer_row(m).is_some()));
    assert!(
        !first_is_steered,
        "the steer rode the FIRST request, so it was not produced mid-turn by the desk."
    );

    // ...and the SAME row is `is_meta` in the journal, or a resume would replay the harness's hint as
    // the user's ask (#228). This is the half the wire cannot show: the provider body carries role
    // and content only.
    let journalled = steer_rows_in_journal(&ran.journal);
    assert_eq!(
        journalled.len(),
        1,
        "the steer must be journalled exactly once, or a resume loses it entirely.\njournal \
         steer rows: {journalled:?}"
    );
    assert_eq!(
        journalled[0].0, "user",
        "a journalled steer must be a user row"
    );
    assert!(
        journalled[0].2,
        "the journalled steer must be `is_meta`, or `--resume` replays the harness's own hint as \
         the user's ask (#228)."
    );
}

#[test]
fn t2_loop_no_progress_steers_once() {
    // The identical command twice with no success in between. Its second invocation succeeds, so
    // T1's failure count stays at one and this arm cannot be read as T1.
    let ran = run_arm("t2", Script::LoopNoProgress, Some("1"));
    report("T2 (loop)", ran.counts);

    assert_exactly_one("t2", &ran, true);
}

#[test]
fn t2_reread_of_an_unchanged_file_steers_once() {
    // The SAME path read twice with nothing written in between. Under the old name-level signature
    // this was indistinguishable from reading two different files; the identity is what makes the
    // re-read — the commonest way a run wastes a round — visible to T2 at all.
    let ran = run_arm("t2_reread", Script::RereadUnchanged, Some("1"));
    report("T2 (reread)", ran.counts);

    assert_exactly_one("t2_reread", &ran, true);
}

#[test]
fn t2_reread_after_a_write_is_not_a_steer() {
    // The negative control the identity exists for. Script: read A, read A (fires), EDIT A, read A,
    // then the same pair on a second file B. The post-write read of A must not count — and B still
    // fires, so "did not count" cannot pass by the desk having gone dead.
    let ran = run_arm("t2_after_write", Script::RereadAfterWrite, Some("1"));
    report("T2 (after write)", ran.counts);

    assert!(
        ran.stdout.contains(ANSWER),
        "the arm never produced the answer, so its counters describe a truncated run.\ncounts: {}\n\
         stdout:\n{}",
        ran.counts,
        ran.stdout
    );

    // Exactly one suppression, and it is an exact count rather than a floor:
    //  * 0 suppressions — the second pair (B) never fired, so the desk is dead and the post-write
    //    read's silence proves nothing;
    //  * 2 — the post-write read of A fired as an extra loop.
    // The firing on A's first pair is the steer; B's pair is the evidence that T2 is still live.
    assert_eq!(
        ran.counts.suppressed,
        1,
        "the post-write read of A must NOT fire, and the second pair on B MUST (suppressed by the \
         spent latch). A count of 0 means the desk went dead; 2 means the Edit did not break the \
         chain.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        ran.counts.steers, 1,
        "the one firing must be a steer.\ncounts: {}",
        ran.counts
    );
}

#[test]
fn t3_plan_drift_advises_once() {
    // One step of a stated three-step plan, then the settle: drift, which maps to an ADVISE.
    let ran = run_arm("t3", Script::PlanDrift, Some("1"));
    report("T3 (drift)", ran.counts);

    assert_exactly_one("t3", &ran, false);
}

#[test]
fn t5_memory_contradiction_advises_once() {
    // A seeded memory says the offsets are in INCHES; the turn records a decision that they are in
    // millimetres. The contradiction is real and the write names a decision, which is the pair T5
    // is defined on.
    let ran = run_arm("t5", Script::MemoryContradicts, Some("1"));
    report("T5 (contradict)", ran.counts);

    // REACHABILITY NOTE — this is the arm that is currently red on seams and not on the test.
    // T5 is double-gated by two things outside this file:
    //   * `SteerDesk::note_recall(id, true)` — the recall seam's contradiction verdict. Nothing in
    //     the tree calls it, so `contradicting_recall` never becomes true and T5's first half is
    //     never armed;
    //   * the write seam's `detail` — every site emits a bare `staged` / `committed`, and neither
    //     contains any of the desk's `DECISION_TOKENS` ("decision", "decided", "supersede",
    //     "revers", "contradict"), so `names_decision` is false even when a write DOES land.
    //
    // The two assertions below still say the whole acceptance rather than a weakened version of it:
    // when both seams ride, they go green with no edit here, and until then the red message names
    // T5 instead of quietly asserting the block's shape a second time.
    //
    // What IS reachable today, and is asserted: the frame carries the block (read in `run_arm`),
    // the turn runs to its end with the answer intact, and T5 never resolves to a STEER — `want_steer
    // = false` checks both `advises == 1` and `steers == 0`, so its later appearance cannot quietly
    // take another trigger's slot.
    assert_exactly_one("t5", &ran, false);
}

#[test]
fn switch_off_produces_none() {
    // All four scripts, with `JACK_COMPANION_STEER` explicitly off — since #76 the switch is ON when
    // the variable is absent, so the off arm spells `0`. Each run is a fresh gateway and a fresh
    // home, because the scripted turn order is per-connection-counter state: sharing one would let a
    // later arm resume at the answer turn and never reach its trigger, and "none" would then be
    // vacuously true.
    let mut runs = Vec::new();
    for (label, script) in [
        ("off_t1", Script::RepeatedFailure),
        ("off_t2", Script::LoopNoProgress),
        ("off_t3", Script::PlanDrift),
        ("off_t5", Script::MemoryContradicts),
    ] {
        let ran = run_arm(label, script, Some("0"));
        report(label, ran.counts);
        runs.push((label, ran));
    }

    for (label, ran) in runs {
        // The block is PRESENT with the switch off — that is what makes an unarmed stage readable
        // instead of an absent key. `run_arm` already failed here if it were missing; this is the
        // explicit statement of the rule, in all three counters.
        assert_eq!(
            ran.counts,
            Counts::default(),
            "arm {label}: with the switch off every counter must be zero AND the block must still \
             be present — §7's activation rule is that an inert stage reads as zero, not as \"no \
             effect\" and not as a missing key.\ncounts: {}",
            ran.counts
        );
        // ...and the turn is otherwise untouched: the answer still arrives in every off arm, so
        // "off" is the pre-S3 chain rather than a broken one.
        assert!(
            ran.stdout.contains(ANSWER),
            "arm {label}: the switch-off run never produced the model's answer, so \"none\" could \
             be the absence of a turn rather than the absence of an action.\nstdout:\n{}",
            ran.stdout
        );
    }
}

#[test]
fn two_triggers_in_one_turn_each_counted_once() {
    // One turn fires T1 (which steers) and then T2 (which would steer too, and must DOWNGRADE to an
    // advise because the turn's single steer slot is spent). Each trigger still contributes exactly
    // one action, so the total is two: one steer, one advise, and neither swallowed.
    let ran = run_arm("both", Script::TwoTriggers, Some("1"));
    report("T1+T2", ran.counts);

    assert!(
        ran.stdout.contains(ANSWER),
        "the two-trigger arm never produced the model's answer.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );

    assert_eq!(
        ran.counts.total(),
        2,
        "two distinct triggers fired in one turn, so each must contribute exactly one action and \
         the total must be two — not one (a dropped downgrade) and not three (an action counted \
         twice).\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        ran.counts.steers, 1,
        "exactly one steer may ride a turn: the first one takes the slot and the second must be \
         downgraded, not added.\ncounts: {}",
        ran.counts
    );
    assert_eq!(
        ran.counts.advises, 1,
        "the downgraded second trigger must be counted as the advise it became — a downgrade that \
         is dropped is a firing with no action, which is the exact failure the acceptance names.\n\
         counts: {}",
        ran.counts
    );
    // The repeats past each trigger's first firing are held, not acted on again.
    assert!(
        ran.counts.suppressed >= 1,
        "the script repeats evidence after both triggers are spent, so something must have been \
         suppressed; zero means the latch is not holding.\ncounts: {}",
        ran.counts
    );
}

// --------------------------------------------------------------------------------------------
// Negative controls — the witness must be able to FAIL
// --------------------------------------------------------------------------------------------

/// A body with the steer row injected as an ASSISTANT row must not be credited.
///
/// Without this the arm could pass on a `role` assertion that never bites, because the producer
/// writes `user` and the test reads whatever it wrote.
#[test]
fn witness_rejects_an_assistant_row() {
    let body = serde_json::json!({
        "messages": [
            { "role": "user", "content": [{ "type": "text", "text": "calibrate the rig" }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "[companion steer] retry" }] },
        ]
    })
    .to_string();
    let rows = steer_rows_on_wire(std::slice::from_ref(&body));
    assert_eq!(
        rows.len(),
        1,
        "the row is present, so a scanner that ignores role would find it"
    );
    assert_eq!(
        rows[0].0, "assistant",
        "and its role is the one the arm asserts against — proving a role-shifted injection reads \\
         as a failure and not as a pass"
    );
}

/// A journalled steer with `is_meta` DROPPED must not be credited.
#[test]
fn witness_rejects_a_row_without_is_meta() {
    let dropped = serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": "[companion steer] retry the calibrate" },
    });
    let rows = steer_rows_in_journal(std::slice::from_ref(&dropped));
    assert_eq!(rows.len(), 1, "the row itself is still found");
    assert!(
        !rows[0].2,
        "and `is_meta` reads false, so the arm's `assert!(... .2)` fails on exactly this shape — \\
         which is what makes the flag assertion a control rather than a restatement"
    );

    // The same row WITH the flag set reads true, so the probe is not simply always false.
    let kept = serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": "[companion steer] retry the calibrate", "is_meta": true },
    });
    let rows = steer_rows_in_journal(&[kept]);
    assert!(
        rows[0].2,
        "with the flag present the same scanner must read true, or the control is vacuous"
    );
}

// --------------------------------------------------------------------------------------------
// #711 S4 — the interrupt
// --------------------------------------------------------------------------------------------

/// The claims an escalated arm makes: the turn ran to its end, the first firing still steered, and
/// the second firing escalated to exactly one interrupt.
///
/// `assert_exactly_one` cannot be reused here: it grades "exactly one advise or steer", and an
/// escalated turn has TWO actions by design — the steer that was ignored and the interrupt that
/// followed it. That is the whole point of the stage, so the arm grades both halves.
fn assert_escalated(label: &str, ran: &Ran) {
    // The answer bound: the escalation is lead-attributed, so it cancels nothing and the model must
    // still answer. An arm that ended without the answer would mean the interrupt touched the turn.
    assert!(
        ran.stdout.contains(ANSWER),
        "arm {label} never produced the model's answer, so the interrupt withheld it — the one \
         thing §3 forbids.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );

    // The first firing still steered: an escalation is the SECOND action, not a replacement for the
    // first, and dropping the steer would mean the model was told nothing before being overruled.
    assert_eq!(
        ran.counts.steers,
        1,
        "the trigger's first firing must still ride as one steer.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        ran.counts.advises, 0,
        "nothing here is a downgrade: T1 steers, and its repeat escalates.\ncounts: {}",
        ran.counts
    );

    // ...and the ignored steer escalated to exactly one interrupt.
    assert_eq!(
        ran.counts.interrupts,
        1,
        "the second firing came back on a DELIVERED directive, so it must escalate to exactly one \
         interrupt — not stay a steer (the directive had already failed) and not fire twice.\n\
         counts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

#[test]
fn s4_an_ignored_steer_escalates_to_one_interrupt() {
    // T1 fires, the steer is delivered on the next request, and the same failure returns behind it.
    // That is the escalation's entire precondition, and a scripted gateway can reach all of it.
    let ran = run_arm_s4("s4_on", Script::EscalatedPastTheFence, Some("1"), Some("1"));
    report("S4 escalate", ran.counts);

    assert_escalated("s4_on", &ran);
}

#[test]
fn s4_off_leaves_the_ignored_steer_suppressed() {
    // The control: identical script and identical S3 switch, S4's switch absent. Gating on the
    // script alone would prove nothing — this is what makes the interrupt attributable.
    let ran = run_arm_s4("s4_off", Script::EscalatedPastTheFence, Some("1"), None);
    report("S4 off", ran.counts);

    assert!(
        ran.stdout.contains(ANSWER),
        "the control arm never produced the model's answer.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );
    // Pre-S4 behaviour, byte for byte: the first firing steers, the repeat is merely suppressed.
    assert_eq!(
        ran.counts.steers, 1,
        "with S4 off the first firing is still the steer it always was.\ncounts: {}",
        ran.counts
    );
    assert_eq!(
        ran.counts.interrupts, 0,
        "with S4 off nothing may be counted as an interrupt.\ncounts: {}",
        ran.counts
    );
    assert!(
        ran.counts.suppressed >= 1,
        "the ignored steer came back with S4 off, so the repeat must be held as SUPPRESSED — that \
         is the count the interrupt replaces, and without it this control could pass on a script \
         that never repeated at all.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

// --------------------------------------------------------------------------------------------
// #711 S4 — the bound: an interrupt can never interrupt or suppress the final answer
// --------------------------------------------------------------------------------------------

/// The child's own failing calls, counted from the trace.
///
/// `agent=turn` is the lead, so anything else is a child — and each of those results is one failed
/// call, which is exactly T4's evidence. Counting them is how a T4 arm proves a child really went
/// nowhere; `event=subagent_started` is NOT usable here, because the foreground spawn notifies
/// `Lifecycle::subagent_started` (an empty default on the headless path) and the companion tap is
/// reached only for the child's tool traffic.
fn child_failures(log: &str) -> usize {
    log.lines()
        .filter(|l| l.contains("event=tool_result") && l.contains("is_error=true"))
        .filter(|l| !l.contains("agent=turn"))
        .count()
}

/// The claims the FENCE arm makes: the turn ran to its answer, the steer was still delivered, and
/// — the graded half — the interrupt did NOT fire, because the condition arose with the answer
/// already the next and last thing the model would emit.
///
/// `suppressed >= 1` is what keeps this from passing on an arm that never escalated: a fence can
/// hold an interrupt that never queued just as happily as one it really held, so the arm has to
/// show the escalation was SEEN (the latch counted it) and only the firing was withheld.
fn assert_fenced(label: &str, ran: &Ran) {
    // The answer reached the user INTACT. This is the bound itself, stated first so a regression
    // fails on the thing it broke rather than on a counter beside it.
    assert!(
        ran.stdout.contains(ANSWER),
        "arm {label} never produced the model's answer. The bound is that an interrupt can never \
         interrupt or suppress it; a run that ends without it has broken exactly that.\n\
         counts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );

    // The steer still rode: the fence withholds the ESCALATION, not the trigger's first action.
    assert_eq!(
        ran.counts.steers,
        1,
        "the trigger's first firing must still ride as one steer — the fence is about the \
         interrupt, and a fence that also swallowed the steer would be a different rule.\n\
         counts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );

    // ...and the escalation was seen and held rather than never judged. This is the assertion that
    // makes "zero interrupts" attributable to the fence.
    assert!(
        ran.counts.suppressed >= 1,
        "nothing was suppressed, so the second firing never reached the desk and the zero \
         interrupt count proves nothing — the fence cannot have held an escalation that was never \
         raised.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );

    // There is nothing to cancel: the turn is answering, so no child is running. This is what makes
    // the taken flag below mean something — the applier answers "no child" with an early return.
    assert!(
        !ran.log.contains("event=subagent"),
        "a child was live when the fence held, so this arm did not test the fence at all — the \
         escalation it grades would have had real work to stop.\ncompanion log:\n{}",
        companion_tail(&ran.log)
    );

    // The graded half, asserted twice over: the count AND the retraction line. The count alone
    // could be satisfied by never counting anywhere; the line alone by counting and not retracting.
    assert_eq!(
        ran.counts.interrupts, 0,
        "the escalation arose with nothing left but the final answer, so it must NOT fire: there is \
         no in-flight call to cancel and its note can only ride a request that does not exist. \
         Counted here it would claim an interrupt that changed not one byte.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );

    // ...and the retraction is visible rather than inferred from a zero: a silent decrement is
    // indistinguishable from a firing that never happened.
    assert!(
        ran.log.contains("event=interrupt action=rolled_back"),
        "the interrupt was taken and then rolled back, and that has to be readable in the trace — \
         a bare zero cannot tell a fence from a stage that never fired.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

#[test]
fn s4_the_final_answer_is_fenced_from_the_interrupt() {
    // The condition arises on the last event before the model's answer: one assembly seam follows,
    // and it is the request carrying the answer. The interrupt must be held there.
    let ran = run_arm_s4("s4_fence", Script::Escalated, Some("1"), Some("1"));
    report("S4 fence", ran.counts);
    // Printed rather than only grepped, so the retraction is visible in a passing run too: a test
    // that asserts on a line it never shows cannot be re-read with confidence later.
    for line in ran.log.lines().filter(|l| l.contains("event=interrupt")) {
        println!("  fence trace: {line}");
    }

    assert_fenced("s4_fence", &ran);
}

#[test]
fn s4_the_same_condition_interrupts_when_a_request_remains() {
    // The negative control, and the arm the fence would be vacuous without: the IDENTICAL script
    // and switches, one call further on before the answer. Same condition, one more request for
    // the interrupt to land in — so this one must count exactly one.
    //
    // If both arms read zero the fence has swallowed the whole stage; if both read one it has
    // swallowed nothing, and neither is the bound.
    let ran = run_arm_s4(
        "s4_past",
        Script::EscalatedPastTheFence,
        Some("1"),
        Some("1"),
    );
    report("S4 past fence", ran.counts);

    assert!(
        ran.stdout.contains(ANSWER),
        "the control arm never produced the model's answer.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );
    assert_eq!(
        ran.counts.steers,
        1,
        "the control runs the escalation script, so its first firing must still have steered — \
         without that it is not the same condition the fence arm holds.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        ran.counts.interrupts,
        1,
        "one request remained after the escalation, so the queued interrupt must fire exactly \
         once here. Zero means the fence holds at every seam and is not a fence at all.\n\
         counts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

#[test]
fn s4_a_child_going_nowhere_is_fenced_from_the_final_answer() {
    // The OTHER interrupt path, and the one that names a real child: the child fails three times
    // (T4), and the lead's next reply is the answer. The interrupt is taken at the assembly that
    // builds the answer request, so it must be rolled back exactly as the T1 path's is — the bound
    // is about the answer, not about which trigger raised the interrupt.
    let ran = run_arm_s4("s4_kid", Script::ChildGoingNowhere, Some("1"), Some("1"));
    report("S4 child fence", ran.counts);
    for line in ran.log.lines().filter(|l| l.contains("event=interrupt")) {
        println!("  child fence trace: {line}");
    }

    // The answer reached the user INTACT — the bound itself.
    assert!(
        ran.stdout.contains(ANSWER),
        "arm s4_kid never produced the model's answer. The bound is that an interrupt can never \
         interrupt or suppress it, whichever trigger raised the interrupt.\ncounts: {}\n\
         stdout:\n{}",
        ran.counts,
        ran.stdout
    );
    // The child really ran, and really went nowhere: three failures in a row, T4's threshold. This
    // is what makes the zero below attributable to the fence rather than to a T4 that never fired.
    assert!(
        child_failures(&ran.log) >= 3,
        "the child never failed three times, so T4 cannot have fired and the zero interrupt count \
         proves nothing.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    // Never counted as a firing: there is no in-flight call to cancel and the note can only ride a
    // request with no successor.
    assert_eq!(
        ran.counts.interrupts, 0,
        "the child went nowhere while the answer was already the next reply, so the interrupt must \
         NOT count — there is nothing left to cancel.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    // The note really rode: the applier pushes it into the messages BEFORE the call, so it is in
    // the answer request's body. This separates "applied and then retracted" from "never applied",
    // which the log line alone cannot — a queue that was never taken logs nothing at all.
    let notes = ran.bodies.iter().filter(|b| b.contains(NOTE_MARK)).count();
    assert!(
        notes >= 1,
        "the child's interrupt note never reached the wire, so the interrupt was never APPLIED and \
         there is nothing for the fence to have retracted.\nbodies: {}\ncompanion log:\n{}",
        ran.bodies.len(),
        companion_tail(&ran.log)
    );
    // ...and the retraction is readable rather than inferred from a zero.
    assert!(
        ran.log.contains("event=interrupt action=rolled_back"),
        "the interrupt was taken and rolled back, and that has to show in the trace — a bare zero \
         cannot tell a fence from a stage that never fired.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

#[test]
fn s4_the_child_condition_interrupts_when_a_request_remains() {
    // The negative control for the child path: IDENTICAL child and failures, one lead tool call
    // further on before the answer. Same condition, one request for the interrupt to ride — so
    // this one must count exactly one.
    let ran = run_arm_s4(
        "s4_kidpast",
        Script::ChildGoingNowherePastTheFence,
        Some("1"),
        Some("1"),
    );
    report("S4 child past fence", ran.counts);
    eprintln!("--- S4 LOG ---\n{}", ran.log);

    assert!(
        ran.stdout.contains(ANSWER),
        "the control arm never produced the model's answer.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );
    assert!(
        child_failures(&ran.log) >= 3,
        "the child never failed three times, so the control is not the condition the fence arm \
         holds.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    assert_eq!(
        ran.counts.interrupts,
        1,
        "a request remained after the child went nowhere, so the queued interrupt must fire \
         exactly once here. Zero means the fence holds at every seam and is not a fence at all.\n\
         counts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}

#[test]
fn s4_arms_without_s3_and_still_escalates() {
    // The pair the arm site ORs: interrupt on, steer off. The desk must still exist (its switch
    // armed the bus) and the escalation must still happen — S4's own evidence, so it cannot depend
    // on the neighbouring switch being on.
    let ran = run_arm_s4(
        "s4_int_only",
        Script::EscalatedPastTheFence,
        None,
        Some("1"),
    );
    report("S4 int-only", ran.counts);

    assert_escalated("s4_int_only", &ran);
}

#[test]
fn s4_a_handed_over_childs_report_reaches_the_lead() {
    // Brief question (a), and the one that is a product behaviour rather than a fence rule.
    //
    // `-p` has no later user turn: the process either waits for the child it adopted, or it leaves
    // and the child's work is lost with nothing to relay it. Before the hand-off existed the lead
    // waited in place by accident, so a report could never be dropped. Now that the hand-off really
    // fires (the child is adopted while its third probe is still running), whether the report comes
    // BACK has to be its own claim rather than a side effect.
    //
    // The observable is the wire, not the trace: the fold puts the child's report into a message,
    // so its text in ANY request body means a turn was assembled after the report arrived. A run
    // that parks and then exits carries zero.
    let ran = run_arm_s4(
        "s4_kidreport",
        Script::ChildGoingNowhere,
        Some("1"),
        Some("1"),
    );
    report("S4 child report", ran.counts);
    eprintln!("--- S4 LOG ---\n{}", ran.log);

    // The child finished and went nowhere — the precondition that makes it worth reporting.
    assert!(
        child_failures(&ran.log) >= 3,
        "the child never failed three times, so there was no report to lose.\ncounts: {}\n\
         companion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    // It really left the lead's turn, so this is the handed-over case and not a foreground finish.
    assert!(
        ran.log.contains(" adopted"),
        "the child was never adopted, so nothing was handed over and the delivery below is the \
         ordinary foreground path.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
    // The claim: the report reached the lead. `-p` must not leave without it.
    let carried = ran
        .bodies
        .iter()
        .filter(|b| b.contains(CHILD_ANSWER))
        .count();
    assert!(
        carried >= 1,
        "the adopted child's report never reached a request. With `-p` there is no later user turn, \
         so the run parked, the report deposited and the process exited: the child's work is lost.\n\
         bodies: {}\ncompanion log:\n{}",
        ran.bodies.len(),
        companion_tail(&ran.log)
    );
    // ...and the lead's own answer is still the one the user gets.
    assert!(
        ran.stdout.contains(ANSWER),
        "the run ended without the lead's answer.\ncounts: {}\nstdout:\n{}",
        ran.counts,
        ran.stdout
    );
}

#[test]
fn s4_the_companion_judges_a_child_both_before_and_after_adoption() {
    // Brief question (b), asked as its own row because it is a property of the STAGE and not of
    // either fence arm: a child that moves to its own thread must stay visible to the companion.
    //
    // Before #921 a child shared the lead's stack, so "visible" was free — the tap saw every call
    // because there was nowhere else for them to be. Now the child polls off that thread, and the
    // question is whether the tap still reaches it on both sides of the hand-over. A tap wired to
    // the lead's own poll would go blind at the seam and the child would fail silently: exactly the
    // failure that makes a hand-off worse than waiting.
    //
    // Measured by splitting the child's failures at the `adopted` line itself. The first two land
    // while it is still foreground, the third only after it has left the lead's turn, so a tap that
    // survives the seam shows BOTH halves.
    //
    // The script is the *past-the-fence* one on purpose: this row is about the stage working, not
    // about the fence, and there the lead has already answered by the time the third failure lands —
    // so the interrupt is taken and then correctly rolled back, and `interrupts` stays 0 for a
    // reason of its own. Only with a request still in flight does the post-seam action COUNT, which
    // is what "the companion can still interrupt it" has to be measured by.
    let ran = run_arm_s4(
        "s4_kidboth",
        Script::ChildGoingNowherePastTheFence,
        Some("1"),
        Some("1"),
    );
    report("S4 child before+after", ran.counts);
    eprintln!("--- S4 LOG ---\n{}", ran.log);

    let seam = ran
        .log
        .lines()
        .position(|l| l.contains(" adopted"))
        .unwrap_or_else(|| {
            panic!(
                "the child was never adopted, so there is no seam to judge either side of.\n\
                 companion log:\n{}",
                companion_tail(&ran.log)
            )
        });
    let is_failure = |l: &str| l.contains("event=tool_result") && l.contains("is_error=true");
    let before = ran.log.lines().take(seam).filter(|l| is_failure(l)).count();
    let after = ran
        .log
        .lines()
        .skip(seam + 1)
        .filter(|l| is_failure(l))
        .count();

    // The "before" half: the companion saw the child while it still shared the lead's stack.
    assert!(
        before >= 2,
        "the companion saw only {before} of the child's first two failures before the hand-over, \
         so the tap was already blind while the child was on the lead's own stack.\n\
         companion log:\n{}",
        companion_tail(&ran.log)
    );
    // The "after" half — the real claim: the tap survived the child moving to its own thread.
    assert!(
        after >= 1,
        "the companion saw nothing of the child AFTER adoption, so the tap is bound to the lead's \
         own poll and goes blind at the seam — a child handed over would then die unobserved.\n\
         companion log:\n{}",
        companion_tail(&ran.log)
    );
    // Seen is not enough: the sightings still have to ACT. The third post-adoption failure is the
    // one that completes a three-failure streak, so the interrupt firing proves the post-adoption
    // side both judged and acted rather than merely logging.
    assert_eq!(
        ran.counts.interrupts,
        1,
        "the child was judged after adoption but the interrupt never fired, so the post-seam \
         messages were counted and not acted on.\ncounts: {}\ncompanion log:\n{}",
        ran.counts,
        companion_tail(&ran.log)
    );
}
