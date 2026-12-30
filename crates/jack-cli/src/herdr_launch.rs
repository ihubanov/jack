//! The **launch** path for the pane registration (#178, site 1 of 6).
//!
//! `jack herdr register` can advertise a pane, but until now nothing called it: a wrapper had to
//! run the verb. This module makes a SESSION advertise itself. When Jack starts inside a herdr
//! pane — `$HERDR_PANE_ID` set — and the herdr binary is known (`$HERDR_BIN_PATH`), the session:
//!
//! 1. **binds its producer** — one `AF_UNIX` `SOCK_STREAM` socket (`jack_herdr::server`), mode
//!    `0600`, under `$XDG_RUNTIME_DIR` (else the temp dir), named for the pid;
//! 2. advertises it with **one** `pane report-metadata` call carrying every token — scheme A
//!    (`stream_proto`/`stream_sock`/`stream_fmt`/`stream_session`) and scheme B (`attr_fmt`/
//!    `pane_tui`/`pane_session`/`stream_build`) — via [`Registrar::refresh_once`];
//! 3. **refreshes before the TTL** (`DEFAULT_REFRESH_SECS` under `DEFAULT_TTL_MS`), and each
//!    refresh re-checks the pane still exists first (`pane-protocol.md:54-55`) — the check lives
//!    in [`Registrar::refresh_once`], so there is exactly one code path.
//!
//! Failure is **never fatal to the session**: absent env, an unbindable socket, or a herdr that
//! cannot be run leaves Jack running exactly as it would outside a herdr pane. The socket is
//! removed when the returned [`Advertisement`] drops (process exit); a killed process leaves the
//! advertisement to expire by its TTL, which is the spec's own teardown.

use jack_herdr::live_pane;
use jack_herdr::registration::{
    Error as HerdrError, Outcome, PaneRegistration, Registrar, StreamAdvert, DEFAULT_REFRESH_SECS,
    DEFAULT_TTL_MS,
};
#[cfg(feature = "live-transport")]
use jack_herdr::server::InboundFrame;
#[cfg(feature = "live-transport")]
use jack_herdr::server::InterruptOutcome;
use jack_herdr::server::Server;
use jack_herdr::state::{Reporter, StateHandle};
#[cfg(feature = "live-transport")]
use jack_herdr::AgentFrame;
#[cfg(feature = "live-transport")]
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
#[cfg(feature = "live-transport")]
use std::sync::atomic::AtomicU64;
#[cfg(feature = "live-transport")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "live-transport")]
use std::sync::Mutex;
use std::time::Duration;

/// A live pane advertisement. Dropping it stops nothing already spawned, but removes the socket
/// and reports the agent's final `unknown` state (#531).
pub struct Advertisement {
    /// #531: the lifecycle reporter. Dropped first so its final `unknown` is queued before the
    /// socket disappears.
    state: StateHandle,
    /// Whether scheme A was advertised — i.e. whether `server`'s producer is actually served
    /// (#350). `false` for a launch that cannot publish, which advertises scheme B only.
    stream: bool,
    /// Kept for its `Drop`: removing the advertised socket file at process exit. Also the bind a
    /// publishing session reaches through [`Self::publisher`].
    server: Server,
}

impl Advertisement {
    /// The lifecycle handle a session reports its turns and dialogs through (#531).
    #[must_use]
    pub fn state(&self) -> &StateHandle {
        &self.state
    }

    /// The publish handle for the advertised stream (#350). `None` when this launch did not
    /// advertise one, so a caller never holds a producer it cannot serve.
    #[must_use]
    pub fn publisher(&self) -> Option<StreamPublisher> {
        self.stream
            .then(|| StreamPublisher::new(self.server.producer()))
    }
}

/// Publishes this session's `stream-json` messages as herdr `frame`s (#350).
///
/// `pane-protocol.md` §5/§10.1: `frame.msg` is **one whole `stream-json` message, verbatim** — so
/// this publishes the very line the CLI already emits, with no re-shaping. That is what makes the
/// advertised stream real: before this, the launch promoted a socket that nothing ever wrote to,
/// and a client that followed §4–§6 exactly got `ready` and then waited for the session's lifetime.
// The only caller is `turn`, which is `#[cfg(feature = "live-transport")]`. In a build without
// that feature nothing reads `producer` or calls `publish_line`, and `-D warnings` (CI's clippy)
// makes that an error rather than a note. This is not "unused code": the type is inert but kept
// whole so the emit path and the advertise decision live in one place. The allow is scoped to
// exactly that build, so genuine dead code is still caught wherever a stream CAN be served.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub struct StreamPublisher {
    producer: jack_herdr::server::Producer,
}

// #621: `Producer` is `Arc`-backed and documented cloneable, so the publisher is too. The signal
// threads that must publish a terminal frame need their OWN handle (they outlive the borrow the
// driver's stack frame gives), and cloning the `Arc` is what that costs.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
impl Clone for StreamPublisher {
    fn clone(&self) -> Self {
        Self {
            producer: self.producer.clone(),
        }
    }
}

#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
impl StreamPublisher {
    pub(crate) fn new(producer: jack_herdr::server::Producer) -> Self {
        Self { producer }
    }

    /// Publish one emitted `stream-json` line as a `frame`. A line that does not parse is not a
    /// message and is skipped rather than published as garbage.
    pub fn publish_line(&self, line: &str) {
        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(line) {
            self.producer.publish(msg, None);
        }
    }

    /// Route inbound frames to `responder` (#855). Lives here because the publisher is the only
    /// handle a driver holds: a session that can write the stream is exactly one that can be
    /// driven by it.
    pub fn route_inbound(&self, responder: jack_herdr::server::InboundSender) {
        self.producer.route_inbound(responder);
    }

    /// Run `f` when the only connection of a `--bridge-fd` stream has ended. Never for a stream
    /// served on the pane's socket, where a viewer can always connect again.
    #[cfg(unix)]
    pub fn on_disconnect(&self, f: impl FnOnce() + Send + 'static) {
        self.producer.on_disconnect(f);
    }

    /// Publish one already-built **seq'd** frame (§7). The §7 prompts and their `*_resolved`
    /// pairs are variants of their own rather than a `frame` message, so [`Self::publish_line`]
    /// cannot carry them.
    pub fn publish_frame(&self, build: impl FnOnce(u64) -> jack_herdr::AgentFrame) {
        self.producer.publish_frame(build);
    }
}

/// Routes inbound `say`/`interrupt` from the stream into the session (#855).
///
/// The split with [`StreamPublisher`] is deliberate and is the whole shape of the fix: the session
/// **reads** a plain prompt here and **writes** `stream-json` lines there, so an inbound frame takes
/// the same path a typed stdin line does and the reply comes back over the socket as an ordinary
/// `frame`. Nothing re-shapes a message, and there is no second way to drive a session.
///
/// `busy` is tracked here rather than in the socket because only this side knows whether a model
/// run is happening; the flag is raised by [`Self::turn_started`] and cleared by
/// [`Self::turn_finished`]. A `say` landing while it is set is answered `busy` and NOT queued —
/// §5's code means "not now", and silently queueing would make a client's next turn start at an
/// unpredictable time, long after it was told nothing.
#[cfg(feature = "live-transport")]
#[derive(Clone)]
pub struct Inbound {
    /// The session's queue; the held loop is the only receiver.
    say: std::sync::mpsc::Sender<jack_herdr::server::SayRequest>,
    /// Whether a turn is in flight — the one fact the socket cannot see.
    busy: std::sync::Arc<AtomicBool>,
    /// The run's cancellation token. An `interrupt` trips it, so a stop takes the SAME path Ctrl-C
    /// does instead of inventing a second one.
    ///
    /// A CELL, not a value: the responder thread holds its own copy of this `Inbound`, so a token
    /// stored by value would be re-pointed on the loop's copy only and the thread would keep
    /// tripping the first turn's dead one.
    cancel: std::sync::Arc<Mutex<jack_core::CancelToken>>,
    /// #855 §7: the prompts asked and not yet answered, by request id, each with the slot the
    /// asking thread is parked on. Shared with [`Hitl`], which populates it and publishes the
    /// requests; [`Self::handle`] drains it when the answer arrives.
    hitl: std::sync::Arc<Mutex<HitlWaiters>>,
    /// #855 §7: where a prompt and its `*_resolved` dismissal are published. `None` when the
    /// launch advertised no stream — then an ask still parks, it just has no viewer to reach.
    stream: Option<StreamPublisher>,
}

/// The unanswered §7 prompts (#855).
///
/// Two maps rather than one enum-keyed map: a permission answer and a question answer are different
/// shapes, and a mixed map would hand every caller a `match` for no gain.
#[cfg(feature = "live-transport")]
#[derive(Default)]
struct HitlWaiters {
    /// request id → the parked permission ask.
    perms: HashMap<String, tokio::sync::oneshot::Sender<HitlAnswer>>,
    /// request id → the parked question ask.
    questions: HashMap<String, tokio::sync::oneshot::Sender<HitlQuestions>>,
    /// Set once nobody can answer any more. It lives beside the maps so that one lock covers both:
    /// an ask either registers before the mark, and is drained, or sees it and never waits.
    closed: bool,
}

/// A human's answer to a `permission_request` (§7).
#[cfg(feature = "live-transport")]
pub struct HitlAnswer {
    /// Whether the call may run.
    pub allow: bool,
    /// Who answered (advisory).
    pub by: String,
}

/// A human's answer to a `question_request` (§7).
#[cfg(feature = "live-transport")]
pub struct HitlQuestions {
    /// Whether the human declined (`Esc`).
    pub declined: bool,
    /// Answers keyed by the question id (`q0`, `q1`, …).
    pub answers: BTreeMap<String, Vec<String>>,
}

#[cfg(feature = "live-transport")]
impl Inbound {
    /// Bind a queue and the run's cancellation token.
    pub fn new(
        say: std::sync::mpsc::Sender<jack_herdr::server::SayRequest>,
        cancel: jack_core::CancelToken,
    ) -> Self {
        Self {
            say,
            busy: std::sync::Arc::new(AtomicBool::new(false)),
            cancel: std::sync::Arc::new(Mutex::new(cancel)),
            hitl: std::sync::Arc::new(Mutex::new(HitlWaiters::default())),
            stream: None,
        }
    }

    /// Attach the stream the §7 prompts are published on.
    #[must_use]
    pub fn with_stream(mut self, stream: Option<StreamPublisher>) -> Self {
        self.stream = stream;
        self
    }

    /// The §7 emitter over this inbound: a permission engine and an asker that put the prompt to
    /// the stream instead of to a terminal.
    #[must_use]
    pub fn hitl(&self, inner: std::sync::Arc<dyn jack_perm::PermissionEngine>) -> Hitl {
        Hitl {
            inbound: self.clone(),
            inner,
        }
    }

    /// Publish one §7 frame, if this launch has a stream to publish on.
    fn publish_frame(&self, build: impl FnOnce(u64) -> AgentFrame) {
        if let Some(stream) = &self.stream {
            stream.publish_frame(build);
        }
    }

    /// Re-point the `interrupt` token at a new turn's token.
    ///
    /// The inbound outlives any one turn (it is built before the driver and the driver's token is
    /// replaced per turn), so without this an `interrupt` during the second turn and later would
    /// trip a token nothing is running on — reported as `stopped`, and doing nothing.
    pub fn retarget(&self, cancel: &jack_core::CancelToken) {
        *self.cancel.lock().unwrap() = cancel.clone();
    }

    /// The channel the server binds with [`jack_herdr::server::Producer::route_inbound`].
    ///
    /// Replies are produced by [`Self::handle`], not by the server: the server owns the socket and
    /// the session owns the meaning, so the direction of every answer is decided here.
    pub fn responder(&self) -> jack_herdr::server::InboundSender {
        let (tx, rx) = std::sync::mpsc::channel::<InboundFrame>();
        let me = self.clone();
        std::thread::spawn(move || {
            for frame in rx {
                me.handle(frame);
            }
        });
        tx
    }

    /// Mark the start of a turn. Called before the model run and cleared in every exit arm, so a
    /// failed turn cannot leave the session looking busy forever.
    pub fn turn_started(&self) {
        self.busy.store(true, Ordering::SeqCst);
    }

    /// Mark the end of a turn (success or failure).
    pub fn turn_finished(&self) {
        // #855 review: a turn that ended with a prompt still parked — stopped from outside, the
        // tool abandoned, the run failing — would leave every viewer showing a dialog for a turn
        // nothing can resume, because an ask parks on a bare `rx.await` with no timeout. Drained
        // here, so "the turn is over" is the one condition that always dismisses them.
        self.cancel_pending();
        self.busy.store(false, Ordering::SeqCst);
    }

    /// Nobody can answer from here on: deny what is parked, and every later ask without waiting.
    #[cfg(unix)]
    pub fn close(&self) {
        self.hitl.lock().unwrap().closed = true;
        self.cancel_pending();
    }

    /// Park a permission ask, or `None` when nobody can answer it any more.
    fn park_permission(
        &self,
        request_id: &str,
    ) -> Option<tokio::sync::oneshot::Receiver<HitlAnswer>> {
        let mut waiters = self.hitl.lock().unwrap();
        if waiters.closed {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        waiters.perms.insert(request_id.to_string(), tx);
        Some(rx)
    }

    /// [`Self::park_permission`] for a question.
    fn park_question(
        &self,
        request_id: &str,
    ) -> Option<tokio::sync::oneshot::Receiver<HitlQuestions>> {
        let mut waiters = self.hitl.lock().unwrap();
        if waiters.closed {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        waiters.questions.insert(request_id.to_string(), tx);
        Some(rx)
    }

    /// Resolve every prompt still parked by DISMISSING it (#855 review).
    ///
    /// Published, never merely dropped: dropping the senders alone resumes each tool on its own
    /// "no answer" arm, which is right, but the VIEWER would keep a dialog on screen that can no
    /// longer be answered. §7 makes `*_resolved` the agent-side resolution, and a client already
    /// treats an unknown `decision` as a deny, so `cancelled` needs no client change.
    ///
    /// Both maps are taken out under one lock and published outside it: a `*_resolved` build only
    /// reads the id it is given, and holding the map lock across `publish_frame` would nest the
    /// hub lock inside it for no gain.
    fn cancel_pending(&self) {
        let (perms, questions) = {
            let mut waiters = self.hitl.lock().unwrap();
            (
                std::mem::take(&mut waiters.perms),
                std::mem::take(&mut waiters.questions),
            )
        };
        for request_id in perms.keys() {
            self.publish_frame(|seq| AgentFrame::PermissionResolved {
                request_id: request_id.clone(),
                decision: "cancelled".into(),
                by: "cancelled".into(),
                seq,
            });
        }
        for request_id in questions.keys() {
            self.publish_frame(|seq| AgentFrame::QuestionResolved {
                request_id: request_id.clone(),
                by: "cancelled".into(),
                declined: true,
                seq,
            });
        }
        // The senders drop at the end of this block: each parked tool resumes on its "no answer"
        // arm, which is the honest outcome for a prompt nobody answered.
    }

    /// Answer one inbound frame. Public so the mapping is testable on its own: the socket is only
    /// a carrier, and every decision here (busy, cancel, queue, refuse) is this side's.
    pub fn handle(&self, InboundFrame { frame, reply }: InboundFrame) -> InterruptOutcome {
        use jack_herdr::ClientFrame;
        match frame {
            // An answer, not a turn: claimed and stopped, exactly like Ctrl-C. Tripping the
            // token is the whole action — the run's own cancellation path writes the terminal
            // `interrupted` result, so no frame is synthesized here.
            ClientFrame::Interrupt { .. } => {
                if self.busy.load(Ordering::SeqCst) {
                    self.cancel.lock().unwrap().cancel();
                    // #855 review: the prompt this turn parked is dismissed with it. `busy` alone
                    // cannot wait for `turn_finished`, because a turn blocked ON the prompt is
                    // only released once the prompt is resolved — so the order matters.
                    self.cancel_pending();
                    return InterruptOutcome::Stopped;
                }
                let _ = reply.send(AgentFrame::Error {
                    code: "busy".into(),
                    reference: None,
                    message: "no turn in flight to interrupt".into(),
                });
                InterruptOutcome::Idle
            }
            ClientFrame::Say { text, author, .. } => {
                if self.busy.load(Ordering::SeqCst) {
                    let _ = reply.send(AgentFrame::Error {
                        code: "busy".into(),
                        reference: None,
                        message: "a turn is already in flight".into(),
                    });
                    return InterruptOutcome::Idle;
                }
                if self
                    .say
                    .send(jack_herdr::server::SayRequest { text, author })
                    .is_err()
                {
                    let _ = reply.send(AgentFrame::Error {
                        code: "not_routed".into(),
                        reference: None,
                        message: "the session is no longer reading its queue".into(),
                    });
                }
                // A say is not an interrupt, so there is no turn state to report.
                InterruptOutcome::Idle
            }
            // #855 review: the §7 round-trips. The server now ROUTES them here, so the refusal is
            // the session's own answer rather than the connection layer's. Refusing by name (never
            // dropping) is what stops a web client wedging on a prompt the session parked on: it
            // learns the answer did not land instead of waiting for a turn that never starts.
            //
            // #855 §7: an answer to a prompt this session is parked on. The request is dismissed
            // (so a redraw drops the dialog) and the waiting tool call resumes on the answer.
            jack_herdr::ClientFrame::PermissionReply {
                request_id,
                decision,
                author,
                ..
            } => {
                let waiter = self.hitl.lock().unwrap().perms.remove(&request_id);
                let allow = decision.eq_ignore_ascii_case("allow")
                    || decision.eq_ignore_ascii_case("always");
                match waiter {
                    Some(waiter) => {
                        // Published rather than replied: `*_resolved` dismisses the prompt for
                        // EVERY viewer, including one that did not answer (§7).
                        let by = author.clone();
                        self.publish_frame(|seq| AgentFrame::PermissionResolved {
                            request_id: request_id.clone(),
                            decision: decision.clone(),
                            by,
                            seq,
                        });
                        let _ = waiter.send(HitlAnswer { allow, by: author });
                    }
                    // #855 review: the prompt is no longer pending — the turn ended, or an
                    // interrupt drained it. `not_routed` would blame the transport for what was
                    // an ordinary end-of-turn, so this says what actually happened.
                    None => {
                        let _ = reply.send(AgentFrame::Error {
                            code: "not_pending".into(),
                            reference: None,
                            message: "the permission prompt is no longer pending".into(),
                        });
                    }
                }
                InterruptOutcome::Idle
            }
            jack_herdr::ClientFrame::QuestionReply {
                request_id,
                declined,
                author,
                answers,
                ..
            } => {
                let waiter = self.hitl.lock().unwrap().questions.remove(&request_id);
                match waiter {
                    Some(waiter) => {
                        let by = author.clone();
                        self.publish_frame(|seq| AgentFrame::QuestionResolved {
                            request_id: request_id.clone(),
                            by,
                            declined,
                            seq,
                        });
                        let _ = waiter.send(HitlQuestions { declined, answers });
                    }
                    None => {
                        let _ = reply.send(AgentFrame::Error {
                            code: "not_pending".into(),
                            reference: None,
                            message: "the question prompt is no longer pending".into(),
                        });
                    }
                }
                InterruptOutcome::Idle
            }
            // Anything else is a caller bug rather than a protocol state. Answered rather than
            // dropped, so it is never a silent hang.
            other => {
                let _ = reply.send(AgentFrame::Error {
                    code: "not_routed".into(),
                    reference: None,
                    message: format!("{other:?} is not an inbound-routed frame"),
                });
                InterruptOutcome::Idle
            }
        }
    }
}

/// The §7 **emitter** — how a herdr viewer, which has no terminal, answers a prompt (#855).
///
/// It is both halves of the same seam: a [`jack_perm::PermissionEngine`] wrapper that turns a policy
/// `Decision::Ask` into a `permission_request` frame, and a [`jack_tools::Asker`] that turns
/// `AskUserQuestion` into a `question_request`. Each publishes the prompt, parks the calling tool on
/// a oneshot, and resumes on whatever [`Inbound::handle`] delivers.
///
/// The wrapped engine is behaviourally identical everywhere except the ask: `Allow` and `Deny` pass
/// straight through, and the inner engine still owns every rule and every effect. A failed channel
/// fails CLOSED, the same posture the interactive bridge takes.
///
/// Timeouts are the agent's, not the human's: [`PERMISSION_TIMEOUT_MS`] only sets the `timeout_ms`
/// field a viewer uses to size a countdown, and an unanswered ask is left parked exactly as the
/// interactive dialog would leave it. A parked ask therefore costs nothing while it waits.
#[cfg(feature = "live-transport")]
pub struct Hitl {
    inbound: Inbound,
    inner: std::sync::Arc<dyn jack_perm::PermissionEngine>,
}

/// The advisory `timeout_ms` sent with a `permission_request` (§7).
#[cfg(feature = "live-transport")]
const PERMISSION_TIMEOUT_MS: u64 = 120_000;

/// Next request id, `p<n>` / `q<n>` per process. Unique within a session, which is all a
/// correlation id has to be: two asks are matched to their own answers by it and by nothing else.
#[cfg(feature = "live-transport")]
static HITL_NEXT_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(feature = "live-transport")]
fn next_request_id(prefix: &str) -> String {
    let n = HITL_NEXT_ID.fetch_add(1, Ordering::SeqCst);
    format!("{prefix}{n}")
}

#[cfg(feature = "live-transport")]
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(feature = "live-transport")]
#[async_trait::async_trait]
impl jack_perm::PermissionEngine for Hitl {
    async fn evaluate(
        &self,
        request: &jack_perm::PermissionRequest,
        ctx: &jack_perm::PermissionContext,
    ) -> jack_perm::Decision {
        let reason = match self.inner.evaluate(request, ctx).await {
            jack_perm::Decision::Ask { reason } => reason,
            // `Allow`/`Deny` are the inner engine's whole answer: nothing to put to a human, and
            // no viewer to bother.
            other => return other,
        };
        if self.inbound.stream.is_none() {
            // No viewer: deny, exactly as a launch with no approver does. Reporting `Ask` upward
            // would only be turned into a denial further down with a worse reason.
            return jack_perm::Decision::Deny {
                reason: format!("{reason} (no viewer attached; denied)"),
            };
        }
        let request_id = next_request_id("p");
        // The prompt goes out BEFORE the park is registered, so a viewer that answers instantly
        // still finds its waiter.
        let Some(rx) = self.inbound.park_permission(&request_id) else {
            return jack_perm::Decision::Deny {
                reason: format!("{reason} (the client is gone; denied)"),
            };
        };
        self.inbound
            .publish_frame(|seq| AgentFrame::PermissionRequest {
                request_id: request_id.clone(),
                tool: request.tool.clone(),
                input: request.input.clone(),
                reason: reason.clone(),
                timeout_ms: PERMISSION_TIMEOUT_MS,
                seq,
                ts: now_ms(),
            });
        match rx.await {
            Ok(answer) if answer.allow => {
                // T-43: the human approved, so the inner engine records the effect keyed on the
                // REQUEST identity (the plan-exit call), not on how the ask was produced.
                self.inner.note_permission_answer(request, true);
                // #876 M1: and the APPROVER is recorded on the call, by the name the viewer
                // answered under — an auto-approval never reaches this arm.
                jack_perm::peer_origin::note_approval(&request.call_id, &answer.by);
                jack_perm::Decision::Allow
            }
            Ok(answer) => jack_perm::Decision::Deny {
                reason: format!("denied by {}", answer.by),
            },
            // The waiter was dropped: the stream went away, or the turn was stopped.
            Err(_) => jack_perm::Decision::Deny {
                reason: "the permission prompt went unanswered".into(),
            },
        }
    }

    fn dangerous_patterns(&self) -> &[jack_perm::DangerousPattern] {
        self.inner.dangerous_patterns()
    }

    fn note_permission_answer(&self, request: &jack_perm::PermissionRequest, approved: bool) {
        self.inner.note_permission_answer(request, approved);
    }
}

#[cfg(feature = "live-transport")]
#[async_trait::async_trait]
impl jack_tools::Asker for Hitl {
    async fn ask(&self, questions: Vec<jack_tools::Question>) -> Option<jack_tools::Answer> {
        self.inbound.stream.as_ref()?;
        let request_id = next_request_id("q");
        let rx = self.inbound.park_question(&request_id)?;
        // Asked by `q<n>` on the wire, but answered by TEXT below — that is the model-facing
        // contract `Answer` carries, and `Question` has no id of its own.
        let wire: Vec<serde_json::Value> = questions
            .iter()
            .enumerate()
            .map(|(i, question)| {
                serde_json::json!({
                    "id": format!("q{i}"),
                    "header": question.header,
                    "question": question.question,
                    "multiSelect": question.multi_select,
                    "options": question
                        .options
                        .iter()
                        .map(|choice| serde_json::json!({
                            "label": choice.label,
                            "description": choice.description,
                            "preview": choice.preview,
                        }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        self.inbound
            .publish_frame(|seq| AgentFrame::QuestionRequest {
                request_id: request_id.clone(),
                timeout_ms: PERMISSION_TIMEOUT_MS,
                seq,
                questions: wire,
            });
        let answer = rx.await.ok()?;
        if answer.declined {
            return None;
        }
        // Map the wire's `q<i>` keys back to the question TEXT, in the order asked — the shape
        // `Answer::selections` and its wire rendering both require.
        let mut selections = Vec::new();
        for (i, question) in questions.iter().enumerate() {
            if let Some(labels) = answer.answers.get(&format!("q{i}")) {
                if !labels.is_empty() {
                    selections.push((question.question.clone(), labels.clone()));
                }
            }
        }
        Some(jack_tools::Answer {
            selections,
            discuss: false,
        })
    }
}

/// The inbound queue for a held session, when this launch has a herdr viewer (#855) or a
/// `--bridge-fd`.
///
/// `None` for every other launch: a non-herdr `-p` run, or a plain interactive one. Returning
/// `None` there is what keeps those paths byte-identical — no emitter, no asker, no extra thread.
#[cfg(feature = "live-transport")]
pub fn inbound_for(
    cancel: &jack_core::CancelToken,
    stream: Option<&StreamPublisher>,
) -> Option<(
    Inbound,
    std::sync::mpsc::Receiver<jack_herdr::server::SayRequest>,
)> {
    let stream = stream.cloned()?;
    let (say_tx, say_rx) = std::sync::mpsc::channel::<jack_herdr::server::SayRequest>();
    let inbound = Inbound::new(say_tx, cancel.clone()).with_stream(Some(stream.clone()));
    stream.route_inbound(inbound.responder());
    #[cfg(unix)]
    {
        let closing = inbound.clone();
        stream.on_disconnect(move || closing.close());
    }
    Some((inbound, say_rx))
}

/// Why a launch did not advertise. Every variant is ALSO written to stderr (one line) when herdr is
/// plausibly in play, so a post-mortem can tell "never launched" from "degraded after launch": in
/// the artifact record an absent advertisement is otherwise indistinguishable from a quiet one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// `$HERDR_PANE_ID` is absent or empty.
    NoPane,
    /// `$HERDR_BIN_PATH` is absent or empty.
    NoBin,
    /// The producer socket could not be bound — including a path already in use.
    Bind(String),
    /// herdr could not be **spawned** — a missing or non-executable file, or `ETXTBSY` from a
    /// write handle on its inode. Its own class since #299: folding it into `Advertise` made a
    /// spawn failure and a refusal indistinguishable in the trace.
    Spawn(String),
    /// herdr ran but refused the registration.
    Advertise(String),
    /// herdr no longer knows the pane.
    PaneGone,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPane => write!(f, "no HERDR_PANE_ID"),
            Self::NoBin => write!(f, "no HERDR_BIN_PATH"),
            Self::Bind(msg) => write!(f, "bind: {msg}"),
            Self::Spawn(msg) => write!(f, "spawn: {msg}"),
            Self::Advertise(msg) => write!(f, "advertise: {msg}"),
            Self::PaneGone => write!(f, "pane-gone"),
        }
    }
}

/// Advertise this pane on launch, if we are inside one.
///
/// `serve_stream` says whether this session will actually publish the `stream-json` messages the
/// stream carries (#350). Only then is scheme A advertised: the transport is served, not promised.
///
/// Outside herdr — neither variable set — this is a silent `None`: a plain launch must not grow a
/// stderr line, whose byte-exact shape is part of the shipped contract. When EITHER variable is
/// present the failure is named on stderr, because that launch was supposed to advertise.
#[must_use]
pub fn attach(session: &str, serve_stream: bool) -> Option<Advertisement> {
    let guess = env_nonempty("HERDR_PANE_ID");
    let bin = env_nonempty("HERDR_BIN_PATH");
    // The env is a first guess only: `herdr pane move` leaves it naming the old pane, and an
    // advertisement written there is served to a pane this session has left (#295). Resolve the
    // live pane before deciding. A bin that cannot be run keeps the guess — the arms below
    // already have a failure for that, and a broken install must not become a silent plain launch.
    let pane = match bin.as_deref() {
        Some(bin) => match live_pane::resolve(std::path::Path::new(bin), guess.as_deref()) {
            Ok(live) => live.or(guess),
            Err(_) => guess,
        },
        None => guess,
    };
    match attach_with(pane, bin, session, socket_path(), serve_stream) {
        Ok(ad) => ad,
        Err(failure) => {
            // The ONLY write to stderr on this path, so "one line" is one call.
            eprint!("{}", announce(&failure));
            None
        }
    }
}

/// The decision, with the environment already read: `Ok(None)` is a plain launch (silent),
/// `Err` is a launch that meant to advertise and did not (announced).
///
/// Split out from [`attach`] so the arms can be driven without mutating the process environment —
/// `std::env::set_var` is process-global and racy under the parallel test harness.
fn attach_with(
    pane: Option<String>,
    bin: Option<String>,
    session: &str,
    sock: PathBuf,
    serve_stream: bool,
) -> Result<Option<Advertisement>, Failure> {
    match (pane, bin) {
        (None, None) => Ok(None),
        (None, Some(_)) => Err(Failure::NoPane),
        (Some(_), None) => Err(Failure::NoBin),
        (Some(pane), Some(bin)) => {
            launch(pane, PathBuf::from(bin), session, sock, serve_stream).map(Some)
        }
    }
}

/// The exact bytes a failed launch writes to stderr — ONE line, always, so a plain launch's
/// byte-exact stderr is untouched and a degraded one is still greppable.
fn announce(failure: &Failure) -> String {
    format!("jack: herdr: {failure}; not advertising this pane\n")
}

/// The ONE place the launch reads its environment: an absent or empty value is `None`.
fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// The producer socket path for `pid` under an already-resolved runtime base, else the temp dir
/// (#384). Pure in its inputs so the choice is the same on a host with a private runtime dir and
/// one without.
fn producer_socket_path(
    pid: u32,
    runtime_base: Option<&std::path::Path>,
    temp: &std::path::Path,
) -> PathBuf {
    runtime_base
        .unwrap_or(temp)
        .join(format!("jack-herdr-{pid}.sock"))
}

/// The user's private runtime directory when the host has one: `$XDG_RUNTIME_DIR` when it is set
/// and is a directory, else `/run/user/<uid>` when that exists (#384).
fn runtime_base() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let path = PathBuf::from(xdg);
        if path.is_dir() {
            return Some(path);
        }
    }
    let run_user = PathBuf::from(format!(
        "/run/user/{}",
        crate::peer_locations::current_uid()
    ));
    run_user.is_dir().then_some(run_user)
}

/// The producer's socket path. The path is producer-internal (`pane-protocol.md` §11); consumers
/// only ever read the absolute path advertised in `stream_sock`, never reconstruct one.
///
/// #384: the socket goes under the private runtime directory when the host has one, and only
/// falls back to the temp directory when it does not.
fn socket_path() -> PathBuf {
    producer_socket_path(
        std::process::id(),
        runtime_base().as_deref(),
        &std::env::temp_dir(),
    )
}

/// #384: the producer socket may not be bound inside a directory another local user owns or can
/// write to — the same rule `PeerInbox::bind` enforces before it binds. A missing parent is left
/// to `Server::bind` to report (it creates its own staging dir and fails there). Unix only:
/// there is no uid to compare on Windows.
#[cfg(unix)]
fn check_socket_parent(sock: &std::path::Path) -> Result<(), Failure> {
    let Some(parent) = sock.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) => {
            jack_peer::parent_is_acceptable(&meta, crate::peer_locations::current_uid(), parent)
                .map_err(|reason| Failure::Bind(format!("refusing to bind: {reason}")))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Failure::Bind(err.to_string())),
    }
}

/// Bind the producer, advertise once, and spawn the refresh loop. Every failure is named so the
/// caller can log it; the bound socket is removed by `Server`'s `Drop` either way.
fn launch(
    pane: String,
    bin: PathBuf,
    session: &str,
    sock: PathBuf,
    serve_stream: bool,
) -> Result<Advertisement, Failure> {
    #[cfg(unix)]
    check_socket_parent(&sock)?;
    let server = Server::bind(&sock, "jack", session).map_err(|e| Failure::Bind(e.to_string()))?;

    let pane_id = pane.clone();
    let mut registration = PaneRegistration::new(pane, "jack");
    registration.session = Some(session.to_string());
    registration.build = Some(env!("CARGO_PKG_VERSION").to_string());
    // #350: scheme A is advertised ONLY when this session will actually publish a frame on the
    // producer. Advertising it from a session that never calls `publish` is the defect — the
    // client follows §2/§6 exactly (connect, `hello`, `ready`) and then waits forever for a
    // `frame` that is never sent. The spec makes serving mandatory (`pane-protocol.md` §1) and
    // the three stream tokens Required: yes (§2), so the fix is to SERVE, and to stay silent
    // about the stream only in the modes that emit no `stream-json` to serve.
    if serve_stream {
        registration.stream = Some(StreamAdvert {
            sock,
            session: Some(session.to_string()),
        });
    }
    registration.ttl_ms = DEFAULT_TTL_MS;

    let registrar = Registrar::new(bin.clone(), registration);
    // First refresh synchronously: a refusal (a gone pane, an unrunnable herdr, a rejected socket)
    // stops here, before the session starts, and leaves no half-advertisement behind.
    match registrar.refresh_once() {
        Ok(Outcome::Reported) => {}
        Ok(Outcome::PaneGone) => return Err(Failure::PaneGone),
        Err(e) => {
            // #299: classify on the typed cause, never on the message. `Spawn` means herdr never
            // started (missing binary, `ETXTBSY`); every other variant means it ran and the
            // registration was refused. The match is exhaustive with no `_` arm on purpose: a
            // future spawn-class variant must decide its class here, rather than silently
            // rendering as a refusal the way both classes did before this change.
            return Err(match &e {
                HerdrError::Spawn(_) => Failure::Spawn(e.to_string()),
                HerdrError::EmptyPane
                | HerdrError::EmptySource
                | HerdrError::EmptyAgent
                | HerdrError::TtlZero
                | HerdrError::TtlTooLarge { .. }
                | HerdrError::SocketNotAbsolute(_)
                | HerdrError::SocketNotUtf8(_)
                | HerdrError::SocketNotListening(_)
                | HerdrError::Herdr(_) => Failure::Advertise(e.to_string()),
            });
        }
    }
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(DEFAULT_REFRESH_SECS));
        // A gone pane or an unrunnable herdr ends the advertisement; the TTL then expires it.
        match registrar.refresh_once() {
            Ok(Outcome::Reported) => {}
            Ok(Outcome::PaneGone) | Err(_) => break,
        }
    });

    // #531: identity once, then lifecycle transitions through the worker. Both are best effort:
    // a herdr that accepted the metadata but refuses the state report must not refuse the launch.
    let reporter = Reporter::new(bin, pane_id, session);
    let _ = reporter.report_identity();
    let state = StateHandle::spawn(reporter);

    Ok(Advertisement {
        state,
        stream: serve_stream,
        server,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `evaluate` is a trait method on `Hitl` with three call sites in this module, so the import
    // is scoped here. `Asker` is NOT: its one `hitl.ask(..)` site imports it locally and the other
    // calls `Asker::ask` by path, so a module-level import would be dead.
    #[cfg(feature = "live-transport")]
    use jack_perm::PermissionEngine as _;
    use std::path::Path;

    /// A per-test scratch dir, deliberately SHORT-named: the producer socket sits at
    /// `{dir}/stream.sock`, and `socket2` rejects a Unix path of `sun_path.len()` bytes or longer
    /// (104 on macOS), so `Server::bind` fails before any of this module's logic runs. macOS's
    /// per-user `TMPDIR` (`/var/folders/…`) is ~48 bytes on its own, so the old
    /// `jack-herdr-launch-{tag}-{pid}-{ThreadId}` name pushed a 7-byte tag over the limit while
    /// 4–6-byte tags still fitted — `test-macos-census` red with `path must be shorter than
    /// SUN_LEN`. Tags are already unique per test and the pid separates processes, so the thread
    /// id bought nothing but bytes.
    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(scratch_name(tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // #384/#570: the producer socket now refuses a group/world-writable parent, and
        // `create_dir_all` takes the umask (0775 on a umask-002 host). A private 0700 scratch is
        // what a real producer socket parent is, so the tests bind what production binds.
        #[cfg(unix)]
        std::fs::set_permissions(
            &dir,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        dir
    }

    /// The scratch DIRECTORY name, split out so the budget test measures the real string rather
    /// than a copy of it. Keep it short — see [`the_test_socket_path_fits_the_sun_path_budget`].
    fn scratch_name(tag: &str, pid: u32) -> String {
        format!("jack-hl-{tag}-{pid}")
    }

    /// The regression guard for the name above. Measured against a synthetic macOS `TMPDIR`, not
    /// this host's: a Linux run has a ~5-byte `/tmp`, so pinning the real `temp_dir()` would pass
    /// trivially and catch nothing — which is exactly how the census went red on macOS while
    /// every Linux job stayed green. The budget is the whole reason the name is short, so this
    /// asserts the WORST tag against the LONGEST plausible TMPDIR rather than today's value.
    #[test]
    fn the_test_socket_path_fits_the_sun_path_budget() {
        // `socket2` rejects `len >= sun_path.len()`; macOS sun_path is 104.
        const SUN_PATH: usize = 104;
        // The per-user macOS `TMPDIR` shape: /var/folders/<2>/<32>/T. This one is 48 bytes, close
        // to the runner that caught the red; the check below is length-driven, so an exact match
        // is not required — a longer TMPDIR is simply the stricter case.
        let macos_tmpdir = "/var/folders/2k/9x1q3z8d5mw7c4vbn6rt0yhq0000gn/T";
        assert!(
            macos_tmpdir.len() >= 46,
            "the budget below is only meaningful with a realistic macOS TMPDIR"
        );
        for tag in [
            "both", "gone", "spawn", "stderr", "publish", "noserve", "busy",
        ] {
            let sock = Path::new(macos_tmpdir)
                .join(scratch_name(tag, 1_234_567))
                .join("stream.sock");
            let len = sock.to_string_lossy().len();
            assert!(
                len < SUN_PATH,
                "the producer socket path must stay under the {SUN_PATH}-byte sun_path limit, \
                 but `{tag}` makes it {len} bytes: {}",
                sock.display()
            );
        }
    }

    /// Install `body` at `path` as an executable without ever holding a write fd for the inode
    /// this process execs (#300 / #166). Writing `path` in place leaves a window where a
    /// concurrent `fork()` inherits the write fd, and the child's `execve` then fails with
    /// ETXTBSY ("Text file busy"). The write runs in a short-lived `sh` child (stage, chmod,
    /// rename) that has exited before this returns; see `sage_wipe_empties.rs::write_executable`
    /// for the measurements behind this shape.
    fn write_executable(path: &Path, body: &str) -> PathBuf {
        let staging = path.with_extension("tmp-install");
        // Paths and body travel as positional args, never interpolated into the script.
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
            .arg("sh")
            .arg(&staging)
            .arg(body)
            .arg(path)
            .status()
            .expect("install fake herdr");
        assert!(
            status.success(),
            "the fake-herdr installer failed: {status}"
        );
        path.to_path_buf()
    }

    /// A fake herdr: `pane get` succeeds while `alive` exists; every invocation's full argv is
    /// appended to `calls.log` (one line per call), so the test can count tokens per call.
    fn fake_herdr(dir: &Path, alive: bool) -> PathBuf {
        let bin = dir.join("herdr");
        let log = dir.join("calls.log");
        let marker = dir.join("alive");
        if alive {
            std::fs::write(&marker, b"").unwrap();
        }
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
             if [ \"$1\" = pane ] && [ \"$2\" = get ]; then\n\
               [ -f '{}' ] && exit 0 || exit 1\n\
             fi\n\
             exit 0\n",
            log.display(),
            marker.display()
        );
        write_executable(&bin, &script)
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_launch_binds_a_producer_and_advertises_both_schemes_in_one_call() {
        let dir = tmp_dir("both");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        let ad = launch("w1:p2H".into(), bin, "sess-1", sock.clone(), true)
            .expect("a live pane with a runnable herdr must advertise");
        let log = calls(&dir);
        assert_eq!(
            log.len(),
            3,
            "the first refresh is two calls, then the #531 identity: {log:?}"
        );
        assert_eq!(log[0], "pane get w1:p2H");
        assert!(
            log[1].starts_with("pane report-metadata"),
            "the report follows the existence check: {log:?}"
        );
        assert!(
            log[2].starts_with("pane report-agent-session w1:p2H")
                && log[2].contains("--source jack")
                && log[2].contains("--agent jack")
                && log[2].contains("--agent-session-id sess-1"),
            "the launch reports the session identity once, sourced as jack: {log:?}"
        );
        let report = &log[1];
        assert_eq!(
            report.matches("--token").count(),
            8,
            "one report-metadata call carries all eight tokens: {report}"
        );
        for token in [
            "stream_proto",
            "stream_sock",
            "stream_fmt",
            "attr_fmt",
            "pane_tui",
        ] {
            assert!(report.contains(token), "missing {token} in: {report}");
        }
        assert_eq!(
            report.matches(sock.to_str().unwrap()).count(),
            1,
            "the advertised stream_sock is the socket this session bound"
        );
        assert!(sock.exists(), "the producer socket is listening");
        drop(ad);
        assert!(
            !sock.exists(),
            "dropping the advertisement removes the socket"
        );
    }

    #[test]
    fn a_launch_in_a_gone_pane_reports_pane_gone_and_leaves_no_socket() {
        let dir = tmp_dir("gone");
        let bin = fake_herdr(&dir, false);
        let sock = dir.join("stream.sock");
        // `matches!`, not `assert_eq!`: the `Ok` arm carries an `Advertisement` (a live `Server`),
        // so comparing the whole `Result` does not compile. The value is bound and mapped to `()`
        // first so the failure message can PRINT it — without that, a non-`PaneGone` cause (a
        // spawn error arrives as `Spawn`, a refusal as `Advertise`) is swallowed and the red cannot
        // self-classify.
        let got = launch("w1:p2H".into(), bin, "sess-1", sock.clone(), true).map(|_advertised| ());
        assert!(
            matches!(got, Err(Failure::PaneGone)),
            "a launch in a gone pane names the pane: {got:?}"
        );
        assert_eq!(calls(&dir), vec!["pane get w1:p2H".to_string()]);
        assert!(
            !sock.exists(),
            "the bound socket is removed when the launch refuses"
        );
    }

    /// #299: the next red must name its class. An unrunnable herdr is a SPAWN failure; it must not
    /// arrive as `Advertise`, or the gone-pane assert above cannot tell a broken install from a
    /// refusal. The socket bound before the first refresh must still be removed.
    #[test]
    fn an_unrunnable_herdr_is_a_spawn_failure_not_an_advertisement_refusal() {
        let dir = tmp_dir("spawn");
        let missing = dir.join("no-such-herdr");
        let sock = dir.join("stream.sock");
        let got =
            launch("w1:p2H".into(), missing, "sess-1", sock.clone(), true).map(|_advertised| ());
        assert!(
            matches!(got, Err(Failure::Spawn(_))),
            "an unrunnable herdr is a spawn failure, not a refusal: {got:?}"
        );
        assert!(
            !sock.exists(),
            "the bound socket is removed when herdr cannot be spawned"
        );
    }

    /// A failed launch says WHY, in exactly one line — the line is the whole announcement, not a
    /// substring of it, and it carries no embedded newline that would make it count as two.
    #[test]
    fn a_failed_launch_announces_exactly_one_line_naming_the_reason() {
        assert_eq!(
            announce(&Failure::NoBin),
            "jack: herdr: no HERDR_BIN_PATH; not advertising this pane\n"
        );
        assert_eq!(
            announce(&Failure::NoPane),
            "jack: herdr: no HERDR_PANE_ID; not advertising this pane\n"
        );
        for failure in [
            Failure::NoBin,
            Failure::PaneGone,
            Failure::Bind("x".into()),
            Failure::Spawn("x".into()),
            Failure::Advertise("x".into()),
        ] {
            let line = announce(&failure);
            assert_eq!(
                line.lines().count(),
                1,
                "one announcement is one line: {line:?}"
            );
            assert!(line.ends_with('\n'), "the line is newline-terminated");
        }
    }

    /// The two env arms that decide whether ANY line is written: pane without bin is a failure to
    /// announce (herdr was plausibly in play), neither variable is silence (a plain launch must
    /// not grow a stderr line). Also pins the precedence when only the bin is set.
    #[test]
    fn only_the_pane_var_set_is_announced_and_neither_var_is_silent() {
        let dir = tmp_dir("stderr");
        let sock = dir.join("stream.sock");
        // `matches!`, not `assert_eq!`: the Ok type carries `Advertisement`, which is not `PartialEq`
        // (it owns a live `Server`), so comparing the whole `Result` would not compile.
        assert!(
            matches!(
                attach_with(Some("w1:p2H".into()), None, "sess-1", sock.clone(), true),
                Err(Failure::NoBin)
            ),
            "a pane with no herdr binary is announced, and names the binary"
        );
        assert!(
            matches!(
                attach_with(None, Some("/bin/true".into()), "sess-1", sock.clone(), true),
                Err(Failure::NoPane)
            ),
            "a binary with no pane names the pane"
        );
        assert!(
            attach_with(None, None, "sess-1", sock.clone(), true)
                .unwrap()
                .is_none(),
            "neither variable set: nothing is announced"
        );
        assert!(
            !sock.exists(),
            "a refused launch binds no socket and leaves nothing behind"
        );
    }

    /// #350: the advertised stream is actually SERVED. A client that follows §§3–6 exactly —
    /// connect, `hello`, `ready` — receives a `frame` when the session emits a `stream-json`
    /// message. Before the publish wiring this test was unsatisfiable: the launch promoted the
    /// socket, the client completed the handshake, and then it waited for the session's lifetime.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn a_connected_client_receives_a_published_stream_json_message() {
        use jack_herdr::{encode, AgentFrame, ClientFrame, PROTO};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let dir = tmp_dir("publish");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        let ad = launch("w1:p2H".into(), bin, "sess-1", sock.clone(), true)
            .expect("a live pane with a runnable herdr must advertise");
        let publisher = ad
            .publisher()
            .expect("a launch that advertises scheme A must hand back a publisher");

        let client = UnixStream::connect(&sock).expect("connect to the advertised socket");
        // Bounded: a blocking read against a producer that never writes must FAIL in seconds, not
        // hang the job until the runner reclaims it. That is the whole defect this test covers.
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let mut writer = client.try_clone().expect("clone the client");
        writer
            .write_all(
                encode(&ClientFrame::Hello {
                    proto: PROTO,
                    client: "herdr-web".into(),
                    from_seq: None,
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(client);

        let mut line = String::new();
        reader.read_line(&mut line).expect("read the ready frame");
        let ready: AgentFrame = serde_json::from_str(line.trim_end()).expect("parse ready");
        assert!(
            matches!(ready, AgentFrame::Ready { .. }),
            "ready leads the stream: {ready:?}"
        );

        // THE discriminator. One emitted `stream-json` line must reach the client as a `frame`
        // whose `msg` is that message VERBATIM (§10.1) — no re-shaping, no summary.
        let message = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"OK"}]}}"#;
        publisher.publish_line(message);

        let mut line = String::new();
        reader.read_line(&mut line).expect(
            "read the published frame — the stream advertised a socket that nothing served",
        );
        match serde_json::from_str::<AgentFrame>(line.trim_end()).expect("parse frame") {
            AgentFrame::Frame { msg, .. } => assert_eq!(
                msg,
                serde_json::from_str::<serde_json::Value>(message).unwrap(),
                "frame.msg is the stream-json message verbatim (pane-protocol §10.1)"
            ),
            other => panic!("expected a frame carrying the emitted message, got {other:?}"),
        }
    }

    /// The other half of #350: a launch that will NOT publish must not advertise scheme A at all.
    /// Withdrawing the tokens is the alternative to serving them, and a launch that advertises
    /// neither a served stream nor nothing would be the original defect under a new name.
    #[test]
    fn a_launch_that_will_not_publish_advertises_no_stream_tokens() {
        let dir = tmp_dir("noserve");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        let ad = launch("w1:p2H".into(), bin, "sess-1", sock.clone(), false)
            .expect("the pane is still advertised — only the stream is withheld");
        let log = calls(&dir);
        let report = &log[1];
        assert!(
            report.starts_with("pane report-metadata"),
            "the report still runs: {log:?}"
        );
        for token in ["stream_proto", "stream_sock", "stream_fmt"] {
            assert!(
                !report.contains(token),
                "an unserved stream must not be advertised: {token} is in {report}"
            );
        }
        assert!(
            ad.publisher().is_none(),
            "no publisher is handed out when no stream was advertised"
        );
    }

    /// The negative arm for the socket: a path that is already a file must refuse, and must refuse
    /// BEFORE herdr is executed — a bind failure that still ran `pane get` would leave the pane
    /// believing it was checked.
    #[test]
    fn a_launch_on_a_socket_path_already_in_use_refuses_before_calling_herdr() {
        let dir = tmp_dir("busy");
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        std::fs::write(&sock, b"not-a-socket").unwrap();
        let err = match launch("w1:p2H".into(), bin, "sess-1", sock.clone(), true) {
            Err(e) => e,
            Ok(_) => panic!("a socket path already in use must refuse"),
        };
        assert!(
            matches!(err, Failure::Bind(_)),
            "the refusal names the bind: {err:?}"
        );
        assert!(
            calls(&dir).is_empty(),
            "herdr is not run when the producer cannot bind: {:?}",
            calls(&dir)
        );
        assert_eq!(
            std::fs::read(&sock).unwrap(),
            b"not-a-socket",
            "a refused bind leaves the pre-existing file untouched"
        );
    }

    /// #384/#570: the producer socket path prefers the private runtime directory and falls back
    /// to the temp dir only when the host has none.
    #[test]
    fn the_producer_socket_path_prefers_the_runtime_dir() {
        assert_eq!(
            producer_socket_path(42, Some(Path::new("/run/user/1000")), Path::new("/tmp")),
            PathBuf::from("/run/user/1000/jack-herdr-42.sock")
        );
        assert_eq!(
            producer_socket_path(42, None, Path::new("/tmp")),
            PathBuf::from("/tmp/jack-herdr-42.sock")
        );
    }

    /// #384/#570: a producer socket parent any other local user can write to is refused before
    /// `Server::bind` or herdr runs — the same rule `PeerInbox::bind` enforces. Before this the
    /// launch bound into a `0777` directory and advertised `stream_sock` there.
    #[cfg(unix)]
    #[test]
    fn a_launch_under_a_group_or_world_writable_parent_refuses_before_calling_herdr() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp_dir("shared-parent");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let bin = fake_herdr(&dir, true);
        let sock = dir.join("stream.sock");
        let err = match launch("w1:p2H".into(), bin, "sess-1", sock.clone(), true) {
            Err(e) => e,
            Ok(_) => panic!("a group/world-writable parent must be refused"),
        };
        assert!(
            matches!(&err, Failure::Bind(msg) if msg.contains("refusing to bind")),
            "the refusal names the bind: {err:?}"
        );
        assert!(
            calls(&dir).is_empty(),
            "herdr is not run when the parent is refused: {:?}",
            calls(&dir)
        );
        assert!(
            !sock.exists(),
            "nothing may be bound under a refused parent"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// #384/#570: the root-owned sticky parent (the shape `/tmp` has) stays acceptable, so the
    /// temp-dir fallback launch is not refused by the new parent check.
    #[cfg(unix)]
    #[test]
    fn check_socket_parent_accepts_a_root_owned_sticky_dir() {
        use std::os::unix::fs::MetadataExt;
        let tmp = Path::new("/tmp");
        let Ok(meta) = std::fs::symlink_metadata(tmp) else {
            return;
        };
        if !(meta.is_dir() && meta.mode() & 0o1000 != 0 && meta.uid() == 0) {
            return;
        }
        check_socket_parent(&tmp.join("jack-herdr-test.sock"))
            .expect("a root-owned sticky parent must be accepted");
    }

    /// #855 review: a policy engine that always escalates, so the wrapper has something to ask
    /// about. `Allow`/`Deny` would never reach a viewer.
    #[cfg(feature = "live-transport")]
    struct AskEngine;

    #[async_trait::async_trait]
    #[cfg(feature = "live-transport")]
    impl jack_perm::PermissionEngine for AskEngine {
        async fn evaluate(
            &self,
            _request: &jack_perm::PermissionRequest,
            _ctx: &jack_perm::PermissionContext,
        ) -> jack_perm::Decision {
            jack_perm::Decision::Ask {
                reason: "writes outside the sandbox".into(),
            }
        }

        fn dangerous_patterns(&self) -> &[jack_perm::DangerousPattern] {
            &[]
        }
    }

    #[cfg(feature = "live-transport")]
    fn perm_request() -> jack_perm::PermissionRequest {
        jack_perm::PermissionRequest {
            call_id: "call-1".into(),
            tool: "Bash".into(),
            input: serde_json::json!({ "command": "rm -rf build/" }),
        }
    }

    #[cfg(feature = "live-transport")]
    fn perm_ctx() -> jack_perm::PermissionContext {
        jack_perm::PermissionContext {
            workspace_root: PathBuf::from("/tmp"),
            trust: jack_perm::WorkspaceTrust::Untrusted,
        }
    }

    #[cfg(feature = "live-transport")]
    fn a_question(text: &str) -> jack_tools::Question {
        jack_tools::Question {
            question: text.into(),
            header: "Storage".into(),
            options: vec![
                jack_tools::Choice {
                    label: "Postgres".into(),
                    description: "a server".into(),
                    preview: None,
                },
                jack_tools::Choice {
                    label: "SQLite".into(),
                    description: "a file".into(),
                    preview: None,
                },
            ],
            multi_select: false,
        }
    }

    /// One connected viewer: `hello`, consume `ready`, hand back the reader and the writer. A
    /// bounded read timeout on every test socket, so a producer that never writes fails in seconds
    /// instead of holding the job.
    #[cfg(feature = "live-transport")]
    fn viewer(
        sock: &Path,
    ) -> (
        std::io::BufReader<std::os::unix::net::UnixStream>,
        std::os::unix::net::UnixStream,
    ) {
        use jack_herdr::{encode, AgentFrame, ClientFrame, PROTO};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let client = UnixStream::connect(sock).expect("connect to the advertised socket");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let mut writer = client.try_clone().expect("clone the client");
        writer
            .write_all(
                encode(&ClientFrame::Hello {
                    proto: PROTO,
                    client: "herdr-web".into(),
                    from_seq: None,
                    id: None,
                })
                .unwrap()
                .as_bytes(),
            )
            .unwrap();
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read the ready frame");
        match serde_json::from_str::<AgentFrame>(line.trim_end()).expect("parse ready") {
            AgentFrame::Ready { .. } => {}
            other => panic!("ready leads the stream, got {other:?}"),
        }
        (reader, writer)
    }

    #[cfg(feature = "live-transport")]
    fn read_frame(reader: &mut std::io::BufReader<std::os::unix::net::UnixStream>) -> AgentFrame {
        use std::io::BufRead;
        let mut line = String::new();
        reader.read_line(&mut line).expect("read a frame");
        serde_json::from_str(line.trim_end()).expect("parse a frame")
    }

    #[cfg(feature = "live-transport")]
    fn send_reply(writer: &mut std::os::unix::net::UnixStream, frame: &jack_herdr::ClientFrame) {
        use std::io::Write;
        writer
            .write_all(jack_herdr::encode(frame).unwrap().as_bytes())
            .unwrap();
    }

    /// A bound producer plus a routed `Inbound`, and the two viewer ends of it. Returns the
    /// inbound, the socket, and the drain witness: `_say` must stay alive or the queue's sends
    /// start failing.
    #[cfg(feature = "live-transport")]
    fn hitl_rig(tag: &str) -> (Inbound, PathBuf) {
        let dir = tmp_dir(tag);
        let sock = dir.join("stream.sock");
        let server = Server::bind(&sock, "jack", "sess-h1").expect("bind the producer");
        let stream = StreamPublisher::new(server.producer());
        let cancel = jack_core::CancelToken::default();
        let (inbound, say_rx) =
            inbound_for(&cancel, Some(&stream)).expect("a stream routes inbound");
        // Leaked on purpose: the rig owns no loop, and a dropped receiver would turn every `say`
        // into `not_routed`.
        std::mem::forget(say_rx);
        std::mem::forget(server);
        (inbound, sock)
    }

    /// Park one `evaluate` on a thread of its own and hand back the join handle's channel. Waiting
    /// on a dedicated thread (not an async test body) is what lets the test read the socket
    /// synchronously while the call is genuinely in flight.
    #[cfg(feature = "live-transport")]
    fn park_evaluate(inbound: &Inbound) -> std::sync::mpsc::Receiver<jack_perm::Decision> {
        let inner: std::sync::Arc<dyn jack_perm::PermissionEngine> = std::sync::Arc::new(AskEngine);
        let hitl = inbound.hitl(inner);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build a runtime");
            let decision = rt.block_on(hitl.evaluate(&perm_request(), &perm_ctx()));
            let _ = tx.send(decision);
        });
        rx
    }

    /// The §7 permission round trip, end to end, over the real socket. The discriminator is not
    /// that a frame appears — it is that the ALLOW resumes exactly the parked call (the evaluation
    /// returns `Allow`), that `permission_resolved` reaches the viewer that did NOT answer, and
    /// that answering twice is reported rather than silently accepted.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn a_permission_request_round_trips_and_resolves_for_every_viewer() {
        use jack_herdr::ClientFrame;

        let (inbound, sock) = hitl_rig("hitlperm");
        // TWO viewers: the dismissal is for EVERY viewer (§7), including a passive one.
        let (mut asker, mut asker_w) = viewer(&sock);
        let (mut passive, _passive_w) = viewer(&sock);

        let decision = park_evaluate(&inbound);

        // The PROMPT is broadcast too, so both viewers see it — that is what makes a passive one
        // able to answer at all. Consume it from each, and pin that it is one request.
        let mut seen_ids = Vec::new();
        for (who, reader) in [("asker", &mut asker), ("passive", &mut passive)] {
            match read_frame(reader) {
                AgentFrame::PermissionRequest {
                    request_id, tool, ..
                } => {
                    assert_eq!(
                        tool, "Bash",
                        "the request names the tool it is asking about"
                    );
                    seen_ids.push((who, request_id));
                }
                other => panic!("expected a permission_request for the {who}, got {other:?}"),
            }
        }
        assert_eq!(
            seen_ids[0].1, seen_ids[1].1,
            "one ask is the same id for every viewer"
        );
        let request_id = seen_ids[0].1.clone();

        send_reply(
            &mut asker_w,
            &ClientFrame::PermissionReply {
                request_id: request_id.clone(),
                decision: "allow".into(),
                author: "alice".into(),
                id: None,
            },
        );

        // THE discriminator: the parked call resumed, allowed.
        let got = decision
            .recv_timeout(Duration::from_secs(5))
            .expect("the answer must resume the parked call");
        assert_eq!(got, jack_perm::Decision::Allow);

        for (who, reader) in [("asker", &mut asker), ("passive", &mut passive)] {
            match read_frame(reader) {
                AgentFrame::PermissionResolved {
                    request_id: id,
                    decision,
                    by,
                    ..
                } => {
                    assert_eq!(id, request_id, "{who} is dismissed for the same request");
                    assert_eq!(decision, "allow");
                    assert_eq!(by, "alice", "the dismissal names the answerer");
                }
                other => panic!("the {who} viewer must see the dismissal, got {other:?}"),
            }
        }

        // A second answer to the same id is claimed exactly once: it says so rather than hanging.
        send_reply(
            &mut asker_w,
            &ClientFrame::PermissionReply {
                request_id,
                decision: "deny".into(),
                author: "bob".into(),
                id: None,
            },
        );
        match read_frame(&mut asker) {
            AgentFrame::Error { code, .. } => assert_eq!(code, "not_pending"),
            other => panic!("a repeat answer is reported, got {other:?}"),
        }
    }

    /// The §7 question round trip: the parked asker resumes on the human's answer, keyed back to
    /// the question TEXT (the model-facing shape), and its `question_resolved` is published.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    #[cfg(feature = "live-transport")]
    fn a_question_request_round_trips_to_the_parked_asker() {
        use jack_herdr::ClientFrame;
        use jack_tools::Asker as _;

        let (inbound, sock) = hitl_rig("hitlques");
        let (mut human, mut human_w) = viewer(&sock);

        let inner: std::sync::Arc<dyn jack_perm::PermissionEngine> = std::sync::Arc::new(AskEngine);
        let hitl = inbound.hitl(inner);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build a runtime");
            let answer = rt.block_on(hitl.ask(vec![a_question("Which store?")]));
            let _ = tx.send(answer);
        });

        let request_id = match read_frame(&mut human) {
            AgentFrame::QuestionRequest {
                request_id,
                questions,
                ..
            } => {
                assert_eq!(questions[0]["question"], "Which store?");
                assert_eq!(questions[0]["id"], "q0", "each question carries its own id");
                request_id
            }
            other => panic!("expected a question_request, got {other:?}"),
        };

        let mut answers = BTreeMap::new();
        answers.insert("q0".to_string(), vec!["Postgres".to_string()]);
        send_reply(
            &mut human_w,
            &ClientFrame::QuestionReply {
                request_id: request_id.clone(),
                declined: false,
                author: "alice".into(),
                answers,
                id: None,
            },
        );

        let answer = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the answer resumes the parked ask")
            .expect("a real answer is not a decline");
        assert_eq!(
            answer.selections,
            vec![("Which store?".to_string(), vec!["Postgres".to_string()])],
            "answers are keyed back to the question text, not the wire id"
        );

        match read_frame(&mut human) {
            AgentFrame::QuestionResolved {
                request_id: id,
                declined,
                by,
                ..
            } => {
                assert_eq!(id, request_id);
                assert!(!declined);
                assert_eq!(by, "alice");
            }
            other => panic!("expected question_resolved, got {other:?}"),
        }
    }

    /// THE bug this review found: nothing may park forever. A turn that ends with a prompt still
    /// open leaves no turn to answer for, so the prompt is DISMISSED as `cancelled` — published,
    /// so every viewer drops the dialog — and the parked call is released.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn ending_a_turn_dismisses_a_parked_prompt_as_cancelled() {
        let (inbound, sock) = hitl_rig("hitlend");
        let (mut viewer_a, _w) = viewer(&sock);

        let decision = park_evaluate(&inbound);
        let request_id = match read_frame(&mut viewer_a) {
            AgentFrame::PermissionRequest { request_id, .. } => request_id,
            other => panic!("expected a permission_request, got {other:?}"),
        };

        inbound.turn_finished();

        match read_frame(&mut viewer_a) {
            AgentFrame::PermissionResolved {
                request_id: id,
                decision,
                by,
                ..
            } => {
                assert_eq!(id, request_id);
                assert_eq!(decision, "cancelled");
                assert_eq!(by, "cancelled", "nobody answered, and the frame says so");
            }
            other => panic!("the viewer must be dismissed, got {other:?}"),
        }
        // Released, not merely published: the call resumes on its "no answer" denial.
        match decision
            .recv_timeout(Duration::from_secs(5))
            .expect("a drained prompt must release the parked call")
        {
            jack_perm::Decision::Deny { reason } => {
                assert!(
                    reason.contains("unanswered"),
                    "reason names the outcome: {reason}"
                )
            }
            other => panic!("a cancelled prompt denies, got {other:?}"),
        }

        assert!(
            inbound.hitl.lock().unwrap().perms.is_empty(),
            "the drained map is empty: nothing is left parked"
        );
    }

    /// A session on an inherited descriptor, and the supervisor's end of it.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    fn bridge_rig() -> (Inbound, std::os::unix::net::UnixStream) {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let producer = jack_herdr::server::Producer::serve_inherited(theirs, "jack", "sess-fd")
            .expect("serve the descriptor");
        let stream = StreamPublisher::new(producer);
        let (inbound, say_rx) = inbound_for(&jack_core::CancelToken::default(), Some(&stream))
            .expect("a stream routes inbound");
        std::mem::forget(say_rx);
        (inbound, ours)
    }

    /// Park one question the way [`park_evaluate`] parks one permission ask.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    fn park_ask(inbound: &Inbound) -> std::sync::mpsc::Receiver<Option<jack_tools::Answer>> {
        let hitl = inbound.hitl(std::sync::Arc::new(AskEngine));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build a runtime");
            let questions = vec![a_question("Which?")];
            let _ = tx.send(rt.block_on(jack_tools::Asker::ask(&hitl, questions)));
        });
        rx
    }

    /// The supervisor hangs up: what is pending is denied, and what comes later is denied without
    /// waiting for anybody.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn a_closed_bridge_denies_pending_and_later_asks() {
        let (inbound, supervisor) = bridge_rig();
        let decision = park_evaluate(&inbound);
        let answer = park_ask(&inbound);
        let parked = || {
            let waiters = inbound.hitl.lock().unwrap();
            waiters.perms.len() + waiters.questions.len()
        };
        let give_up = std::time::Instant::now() + Duration::from_secs(5);
        while parked() < 2 {
            assert!(std::time::Instant::now() < give_up, "both asks must park");
            std::thread::sleep(Duration::from_millis(5));
        }

        drop(supervisor);

        for (when, decision, answer) in [
            ("pending", decision, answer),
            ("later", park_evaluate(&inbound), park_ask(&inbound)),
        ] {
            let decision = decision
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("the {when} ask waits for ever"));
            assert!(
                matches!(decision, jack_perm::Decision::Deny { .. }),
                "{when}: {decision:?}"
            );
            let answer = answer
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("the {when} question waits for ever"));
            assert!(answer.is_none(), "{when}: a question nobody answered");
        }
        assert_eq!(parked(), 0, "nothing is left parked");
    }

    /// An ask raised at the very moment of the close either registers first and is drained, or sees
    /// the mark. The rounds vary which side wins.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn an_ask_at_the_moment_of_the_close_is_denied() {
        for round in 0..200u64 {
            let (inbound, supervisor) = bridge_rig();
            let decision = park_evaluate(&inbound);
            std::thread::sleep(Duration::from_micros(round * 3));
            drop(supervisor);
            let decision = decision
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("round {round}: the ask slipped through"));
            assert!(
                matches!(decision, jack_perm::Decision::Deny { .. }),
                "round {round}: {decision:?}"
            );
        }
    }

    /// A viewer that leaves the pane's socket can come back, so its asks stay open.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn a_viewer_leaving_the_pane_leaves_the_ask_pending() {
        let (inbound, sock) = hitl_rig("hitlleave");
        drop(viewer(&sock));
        let decision = park_evaluate(&inbound);
        assert!(decision.recv_timeout(Duration::from_millis(200)).is_err());
        inbound.turn_finished();
        assert!(decision.recv_timeout(Duration::from_secs(5)).is_ok());
    }

    /// An `interrupt` drains too. `busy` alone cannot be waited on here — a turn blocked ON the
    /// prompt is only released once the prompt is resolved — so the drain must be part of the
    /// interrupt itself.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn an_interrupt_dismisses_the_prompt_it_stops() {
        let (inbound, sock) = hitl_rig("hitlint");
        let (mut viewer_a, _w) = viewer(&sock);

        inbound.turn_started();
        let decision = park_evaluate(&inbound);
        let request_id = match read_frame(&mut viewer_a) {
            AgentFrame::PermissionRequest { request_id, .. } => request_id,
            other => panic!("expected a permission_request, got {other:?}"),
        };

        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let outcome = inbound.handle(InboundFrame {
            frame: jack_herdr::ClientFrame::Interrupt {
                author: "alice".into(),
                id: None,
            },
            reply: reply_tx,
        });
        assert!(matches!(outcome, InterruptOutcome::Stopped));

        match read_frame(&mut viewer_a) {
            AgentFrame::PermissionResolved {
                request_id: id,
                decision,
                ..
            } => {
                assert_eq!(id, request_id);
                assert_eq!(decision, "cancelled");
            }
            other => panic!("the stopped prompt is dismissed, got {other:?}"),
        }
        assert!(
            decision
                .recv_timeout(Duration::from_secs(5))
                .expect("the stopped prompt must release the parked call")
                .eq(&jack_perm::Decision::Deny {
                    reason: "the permission prompt went unanswered".into()
                }),
            "the parked call resumes on its denial arm"
        );
        // The interrupt itself never answers the socket on the stopped arm, so the channel is
        // simply empty rather than quoting a turn that is not running.
        assert!(reply_rx.recv_timeout(Duration::from_millis(50)).is_err());
    }

    /// A late answer — the turn already ended — is `not_pending`, not `not_routed`: the transport
    /// worked, the prompt is simply gone. A question drained the same way resolves declined.
    #[cfg(feature = "live-transport")]
    #[cfg(unix)]
    #[test]
    fn a_late_answer_says_the_prompt_is_no_longer_pending() {
        use jack_herdr::ClientFrame;

        let (inbound, sock) = hitl_rig("hitllate");
        let (mut human, mut human_w) = viewer(&sock);

        // A parked QUESTION, drained by the turn ending.
        let inner: std::sync::Arc<dyn jack_perm::PermissionEngine> = std::sync::Arc::new(AskEngine);
        let hitl = inbound.hitl(inner);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build a runtime");
            let answer = rt.block_on(jack_tools::Asker::ask(&hitl, vec![a_question("Which?")]));
            let _ = tx.send(answer);
        });
        let request_id = match read_frame(&mut human) {
            AgentFrame::QuestionRequest { request_id, .. } => request_id,
            other => panic!("expected a question_request, got {other:?}"),
        };
        inbound.turn_finished();
        match read_frame(&mut human) {
            AgentFrame::QuestionResolved { declined, .. } => {
                assert!(declined, "a drained question reads as declined")
            }
            other => panic!("expected question_resolved, got {other:?}"),
        }
        assert!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("the drained ask returns")
                .is_none(),
            "a drained question is a decline, not a hang"
        );

        // Now answer the id that no longer exists.
        let mut answers = BTreeMap::new();
        answers.insert("q0".to_string(), vec!["Postgres".to_string()]);
        send_reply(
            &mut human_w,
            &ClientFrame::QuestionReply {
                request_id,
                declined: false,
                author: "alice".into(),
                answers,
                id: None,
            },
        );
        match read_frame(&mut human) {
            AgentFrame::Error { code, .. } => assert_eq!(
                code, "not_pending",
                "a late answer names the real condition, not the transport"
            ),
            other => panic!("expected not_pending, got {other:?}"),
        }
    }
}
