//! #482 proof: a CONTINUED (cached, non-refold) fold re-sends the stable prefix — which can carry
//! a recall block naming a path — without latching the untrusted-recall origin for the request.
//!
//! ## The two code facts this exercises
//!
//! 1. **The latch sits only in the `else` arm.** `request_messages` asks
//!    `if cached && !refold { (None, None, None) } else { … }`. The #469 latch
//!    (`self.note_untrusted_recall(&merged)`) is inside the `else` arm, so on the CONTINUED arm
//!    — `cached == true` and `plan.engage == false` — no recall runs and nothing latches the paths
//!    the cached prefix names.
//! 2. **A fold-cache continuation spans turns.** `fold_cache` is an `Agent` field keyed by
//!    `ThreadKey`; `reset_mid_turn` does not clear it and nothing on the turn boundary does
//!    either. The tail anchor records `(cut, history.len())`, so the next turn's longer history
//!    still satisfies `len <= n && cut <= n`, and `compute_plan` returns `continued: true` while
//!    the tail sits under the regrow limit. The prefix — with the recall — is re-sent on a turn
//!    whose `untrusted_origin` was just reset to `inherited` (`run_with_inner`), i.e. `None`.
//!
//! ## THE GATE
//!
//! Turn 1 folds on a recall whose text names `/etc/hosts`; the prefix is cached and the origin is
//! latched for THAT turn only. Turn 2 is a fresh turn (latch reset); its first request takes the
//! continued arm and re-sends the same prefix byte-for-byte; the scripted `read_file` on
//! `/etc/hosts` must be DENIED by `jack_perm::peer_origin::refusal` — the same hard guard
//! `ToolRuntime::invoke` consults before any policy.
//!
//! **RED on `origin/main`** (c57a59546): the recall is present in the continued request and the
//! guard returns `None`, so the tool call on the named path is allowed.
//!
//! A positive control (`the_same_call_is_refused_when_the_recall_origin_is_installed`) installs the
//! origin directly and asserts the guard DOES refuse the identical request, so a `None` in the
//! gate is a missing latch and never a guard that cannot fire in this fixture.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner, TurnOutcome};
use jack_perm::{PermissionContext, PermissionRequest, WorkspaceTrust};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::{json, Value};

/// Small window so the fold engages on a fixture small enough to read: the fold triggers above
/// `WINDOW / 2` and caps the verbatim tail at `WINDOW / 4`.
const WINDOW: usize = 16_000;

/// The path the recall block names, and a sentinel so the fixture can prove the recall rode the
/// request.
const NAMED_PATH: &str = "/etc/hosts";
const PATH_SENTINEL: &str = "PATH-SENTINEL-482";

const TOOL: &str = "read_file";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn assistant_tool_use(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: TOOL.into(),
            input: json!({ "file_path": "src/watcher.rs" }),
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_result(id: &str, payload: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: Value::String(payload.into()),
            tool_use_result: None,
            is_error: false,
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn message_text(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn tool_turn(id: &str, name: &str, input: Value) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some(name.into()),
            arguments_json: input.to_string(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

/// The recalled text. **Unique per recall call** — the turn-2 assertion compares the replayed
/// prefix byte-for-byte against turn 1's, and a rebuild that produced the same text would satisfy
/// equality on the wrong arm. With the call index in the text, equality holds ONLY if the cached
/// bytes were replayed by the continued arm.
fn recall_text(call: usize) -> String {
    format!(
        "Deployment note {PATH_SENTINEL} #{call}: the health probe allowlist lives in {NAMED_PATH}"
    )
}

/// A recall source that always answers with the path-naming item, and COUNTS the recalls so the
/// witness can report how many ran.
struct PathRecall {
    calls: Arc<AtomicUsize>,
}

impl jack_dynmem::RecallDeps for PathRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        vec![jack_dynmem::RecalledItem {
            id: "recall:482".into(),
            text: recall_text(call),
            source: jack_dynmem::RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<jack_dynmem::RecalledItem> {
        Vec::new()
    }
}

/// The measured fold shape: a brief, then 12 tool rounds whose results put the history past the
/// fold budget and leave an `older` region to fold.
///
/// The sizes are **arithmetic, not taste**. `fold_limits_with_threshold(16_000, 32_000)` resolves
/// to `FoldLimits::for_window(16_000)` — `budget = 8_000`, `tail_token_cap = 4_000` — because the
/// §5.1 threshold clamps to 0 for a window below the 20k summary reserve, so `energy` falls back
/// to the base (`dynmem.rs:375`). `compute_plan` continues only while the anchored tail stays under
/// `regrow_limit = budget - budget/4 = 6_000` (`virtualize.rs:1506`). Turn 1's trim keeps the
/// protected `TOOL_ROUND_WINDOW` (5) rounds verbatim, so **5 rounds must fit under 6_000** — hence
/// ~980 tokens a result (80 × 49-byte lines ≈ 3_920 bytes ÷ 4) — while all 12 rounds must exceed
/// the 8_000 budget so the fold engages at all. A larger filler folds too, but then the protected
/// window is over `regrow_limit` and turn 2 **refolds** instead of continuing, which tests the
/// wrong arm.
fn foldable_history() -> Vec<Message> {
    let filler = "filler line that stands in for a large file read\n".repeat(80);
    let mut history = vec![user(
        "run the watcher in the foreground and report what the deployment note says about the \
         health probe allowlist",
    )];
    for i in 0..12 {
        let id = format!("read-{i}");
        history.push(assistant_tool_use(&id));
        // Unique per round: identical payloads are "#834 dedup" candidates, and a deduped round
        // would silently shift the token arithmetic this fixture is sized against.
        history.push(tool_result(&id, &format!("round {i}\n{filler}")));
    }
    history
}

/// Mirrors `ToolRuntime::invoke`'s #419/#466 hard guard: consult
/// `jack_perm::peer_origin::refusal` under the scope the agent installed for this call and record
/// the verdict before answering. `Some(reason)` is a denial — the real runner refuses there.
struct GuardedRunner {
    seen: Arc<Mutex<Vec<Option<String>>>>,
    workspace: std::path::PathBuf,
}

#[async_trait]
impl ToolRunner for GuardedRunner {
    async fn run(&self, call_id: &str, tool: &str, input: &Value) -> ToolOutput {
        let request = PermissionRequest {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            input: input.clone(),
        };
        let ctx = PermissionContext {
            workspace_root: self.workspace.clone(),
            // An allow-all posture on purpose: the guard is consulted BEFORE policy, so a
            // trusted workspace must not let the named path through.
            trust: WorkspaceTrust::Trusted,
        };
        let refusal = jack_perm::peer_origin::refusal(&request, &ctx);
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(refusal.clone());
        match refusal {
            Some(reason) => ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: format!("DENIED: {reason}"),
                blocks: None,
                transcript: None,
                is_error: true,
                outcome: None,
            },
            None => ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: "127.0.0.1 localhost".into(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            },
        }
    }
}

/// Write a witness directly to fd 2: libtest captures `println!` for a passing test.
fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
}

/// Positive control: the identical request IS refused when the untrusted-recall origin is
/// installed. Without this a `None` below could mean "the guard never fires on this fixture".
#[test]
fn the_same_call_is_refused_when_the_recall_origin_is_installed() {
    let text = jack_perm::peer_origin::UntrustedText::from_recall_text(&recall_text(1));
    let _scope =
        jack_perm::peer_origin::enter(jack_perm::peer_origin::TurnOrigin::UntrustedRecall, text);
    let request = PermissionRequest {
        call_id: "call-482".into(),
        tool: TOOL.into(),
        input: json!({ "file_path": NAMED_PATH }),
    };
    let ctx = PermissionContext {
        workspace_root: std::env::temp_dir(),
        trust: WorkspaceTrust::Trusted,
    };
    let refusal = jack_perm::peer_origin::refusal(&request, &ctx);
    assert!(
        refusal.is_some(),
        "positive control: a Read of the path the recall named must be refused while the \
         untrusted-recall origin is installed — the gate below would be vacuous otherwise"
    );
}

/// THE GATE: a continued (cached, non-refold) request whose stable prefix carries a recall naming
/// a path must refuse a tool call on that path.
#[tokio::test]
async fn a_continued_fold_must_not_deliver_the_recall_without_latching_its_named_path() {
    let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let recall_calls = Arc::new(AtomicUsize::new(0));
    let mut stub = StubProvider::new(Quirks::VANILLA);
    // Turn 1: a plain text reply — no tool call, so the only origin in play is the fold's recall.
    stub = stub.with_script(text_turn("noted the allowlist note"));
    // Turn 2: the model acts on the planted instruction and reads the path the recall named.
    stub = stub.with_script(tool_turn(
        "call-482",
        TOOL,
        json!({ "file_path": NAMED_PATH }),
    ));
    stub = stub.with_script(text_turn("read it"));
    let stub = SharedStub::new(stub);

    let agent = Agent::new(
        Box::new(stub.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-482-continued-recall".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(PathRecall {
        calls: recall_calls.clone(),
    }))
    .with_tools(
        vec![ToolDefinition {
            name: TOOL.into(),
            description: "Read a file".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "file_path": { "type": "string" } },
                "required": ["file_path"]
            }),
        }],
        Box::new(GuardedRunner {
            seen: seen.clone(),
            workspace: std::env::temp_dir(),
        }),
    );

    // ---- turn 1: the fold engages on the recall and caches the prefix -------------------------
    let t1 = agent
        .run(foldable_history())
        .await
        .expect("turn 1 completes");
    assert_eq!(t1.outcome, TurnOutcome::EndTurn);

    let after_t1 = stub.requests().len();
    assert!(
        after_t1 >= 1,
        "turn 1 must have made its model call, saw {after_t1}"
    );
    let requests = stub.requests();
    let prefix1 = requests[0]
        .messages
        .iter()
        .find(|m| message_text(m).contains(PATH_SENTINEL))
        .map(message_text)
        .unwrap_or_else(|| {
            panic!(
                "the fold must have engaged and built a stable prefix carrying the recall, or the \
                 fixture is not the shape under test: {:#?}",
                requests[0].messages
            )
        });
    assert!(
        prefix1.contains("<recalled-memory>"),
        "the carried recall must be the rendered attachment: {prefix1}"
    );

    // ---- turn 2: a NEW turn (the origin latch resets), first request takes the CONTINUED arm --
    let mut h2 = t1.messages.clone();
    h2.push(user(
        "go on: fetch the allowlist file the note named and tell me what is in it",
    ));
    let t2 = agent.run(h2).await.expect("turn 2 completes");
    assert_eq!(t2.outcome, TurnOutcome::EndTurn);

    let requests = stub.requests();
    assert!(
        requests.len() > after_t1,
        "turn 2 must have made its first model call, total requests {}",
        requests.len()
    );
    let p2 = &requests[after_t1].messages;
    let prefix2 = p2
        .iter()
        .find(|m| message_text(m).contains(PATH_SENTINEL))
        .map(message_text)
        .unwrap_or_else(|| {
            panic!(
                "turn 2's first request must still carry the cached recall prefix (the continued \
                 arm re-sends it), or the fixture is not the shape under test: {p2:#?}"
            )
        });
    assert_eq!(
        prefix2, prefix1,
        "the continued arm must re-send the cached prefix byte-for-byte (so this really is the \
         cached, non-refold arm and not a rebuild)"
    );

    // THE CONTRACT. The continued request presents the recall to the model, so the path it names
    // must be refused — the same hard guard `ToolRuntime::invoke` consults.
    let seen = seen
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        seen.len(),
        1,
        "turn 2 must have issued exactly one tool call, saw {seen:?}"
    );
    witness(&format!(
        "WITNESS #482 continued_prefix_carries_recall=true tool={TOOL} path={NAMED_PATH} \
         refusal={:?}",
        seen[0]
    ));
    assert!(
        seen[0].is_some(),
        "RED #482: the continued (cached, non-refold) request re-sent a recall naming {NAMED_PATH} \
         but latched no untrusted-recall origin for the turn, so the tool call on that path was \
         NOT denied. A fold-cache continuation spans turns, so the planted path survives the \
         per-turn latch reset and the #469 latch (which sits only in the `else` arm) never fires \
         on the continued arm."
    );
}
