//! The transport seam and the typed SAGE client (spec `docs/spec/sage/sage-client.md` §1–§5).
//!
//! ## Why the wire is a trait, not an HTTP call
//!
//! Spec §7 pins the *observed* client surface — the `sage_*` tool **request/response** — but
//! explicitly does **not** pin the wire to the node: `SAGE_API_URL` answers `/health` + `/ui/`,
//! flat `/v1/recall` is 404, and "the exact RPC [is] not captured". Inventing a REST path here
//! would be inventing unobserved behavior, so the node call is the [`SageTransport`] seam. A
//! caller supplies the real transport once the RPC is observed; every test supplies a scripted
//! one.

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::request::{BacklogRequest, RecallRequest, ReflectRequest, RememberRequest, TurnRequest};
use crate::response::{BacklogResponse, RecallEnvelope, RecallOutcome, StagedRecord};

/// A failure asking SAGE. Crucially, a recall that returns **nothing** is *not* an error — it
/// is `Ok(RecallOutcome::Empty)`; only a call that could not be completed is [`SageError`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SageError {
    /// The node could not be reached / the transport failed. **This is the "BROKEN" signal.**
    #[error("SAGE transport error: {0}")]
    Transport(String),
    /// The node answered, but the response did not match the observed shape.
    #[error("SAGE response for `{tool}` was malformed: {detail}")]
    Malformed {
        /// The tool whose response failed to parse.
        tool: String,
        /// What went wrong.
        detail: String,
    },
    /// The node answered with an explicit rejection/error.
    #[error("SAGE node rejected `{tool}`: {detail}")]
    Rejected {
        /// The tool that was rejected.
        tool: String,
        /// The node's error detail.
        detail: String,
    },
    /// #382: the node is **below app-v23**, so it refuses a task submit that carries an
    /// `idempotency_key` (409 `app-v23-required`). Nothing was signed and nothing committed, so
    /// the same body without the key is a safe second attempt — and a task create is the only
    /// caller that has a key to drop.
    #[error("SAGE node below app-v23 for `{tool}`: {detail}")]
    AppV23Required {
        /// The tool that was refused.
        tool: String,
        /// The node's error detail.
        detail: String,
    },
    /// #909: the node refused the write because this companion does **not own** the memory base
    /// domain it targeted (`403 reason_code=domain_claim_restricted`).
    ///
    /// The refusal is permanent for the session: ownership is a governance fact, so neither a
    /// retry nor a later turn changes it — an entire overnight session wrote nothing and each
    /// attempt refunded as a bare [`SageError::Rejected`] whose domain the model never saw.
    ///
    /// The message therefore carries the refused domain AND the two remedies, so a caller that
    /// adds nothing still tells the operator what to change. It stays an `Err` (and the CLI lifts
    /// exactly one session notice out of it), so the write is never reported as landed.
    #[error(
        "SAGE node refused `{tool}`: the companion does not own the domain {domain}, so this \
         write was NOT stored and every further write to it will be refused. Fix: set \
         JACK_SAGE_DOMAIN to a domain this companion owns, or have a local administrator \
         assign/reassign the domain to the companion. Permanent for this session until restart. \
         The node said: {detail}"
    )]
    DomainClaimRestricted {
        /// The tool that was refused.
        tool: String,
        /// The exact domain the refused write targeted.
        domain: String,
        /// The node's own refusal body, verbatim.
        detail: String,
    },
    /// The **embedding service** the recall depends on (issue #109) is unreachable or answered
    /// with an error. This is distinct from [`SageError::Transport`] on purpose: recall cannot
    /// run without the client-side `POST /v1/embed` (gte-Qwen2, 1536-dim), so a missing embedding
    /// provider must NOT be reported as "SAGE is down" or a generic recall failure.
    #[error("SAGE embedding service unavailable at {endpoint} (configure {env}): {detail}")]
    EmbeddingUnavailable {
        /// The embed endpoint that failed.
        endpoint: String,
        /// The env var(s) that name/configure the embedding endpoint.
        env: String,
        /// What went wrong.
        detail: String,
    },
    /// Jack is misconfigured (e.g. the node is set but no agent key is readable). Failing loudly
    /// here is the #106 rule: never fall back to a placeholder the code actually uses.
    #[error("SAGE configuration error: {0}")]
    Config(String),
    /// #436: Jack's **local task store** (`jack-tasks`) could not be read or written. This is
    /// deliberately distinct from a node transport error — a task never needs the node.
    #[error("Jack's local task store: {0}")]
    Store(String),
}

impl SageError {
    /// Whether this is the **unreachable/broken** signal (as opposed to a shape error).
    #[must_use]
    pub fn is_transport(&self) -> bool {
        matches!(self, Self::Transport(_))
    }

    /// #556: the node was **alive but slow** — it took the connection and did not answer inside
    /// the deadline. Distinct from an unreachable node on purpose: a slow node still has the
    /// write, so a deadline must DELAY the commit, never drop it. A transport error that is not a
    /// timeout (connection refused, no such host) is the node being gone, and that keeps the
    /// old unreachable wording.
    #[must_use]
    pub fn is_slow_timeout(&self) -> bool {
        match self {
            Self::Transport(detail) => crate::http::is_timeout(detail),
            _ => false,
        }
    }

    /// Whether this is specifically the **embedding dependency** failing (#109), as opposed to
    /// the SAGE node or the request shape.
    #[must_use]
    pub fn is_embedding_unavailable(&self) -> bool {
        matches!(self, Self::EmbeddingUnavailable { .. })
    }

    /// The refused domain when this is the #909 ownership refusal, `None` otherwise.
    ///
    /// The CLI raises its one session notice off this, so the once-per-process guard can be
    /// driven without re-parsing the message, and a caller that only wants the cause is not
    /// left string-matching the prose.
    #[must_use]
    pub fn domain_claim_restricted(&self) -> Option<&str> {
        match self {
            Self::DomainClaimRestricted { domain, .. } => Some(domain),
            _ => None,
        }
    }
}

/// What a verified turn-end commit actually did, split by the **read-back** (#494).
///
/// #487 gave every write a read-back; this is the turn-end count derived from it. A submit's 2xx
/// is not an input to either field: a record the node accepted but its memory gate is holding
/// `proposed` is [`held`](Self::held), never [`committed`](Self::committed). Counting it as
/// committed tells the model its facts are durable when they are only pending review.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StagedCommit {
    /// Records the read-back observed `committed`: durable knowledge this turn.
    pub committed: usize,
    /// Records the read-back observed held `proposed`: in the store and recallable, but the
    /// memory gate has not settled them into durable knowledge.
    pub held: usize,
    /// #919: staged records a **non-verifying** turn discarded because the model grounded them in
    /// nothing — it cited neither the check that passed nor a source it had read. A grounded
    /// record is committed even here; only these are dropped.
    pub ungrounded_dropped: usize,
    /// #485: records the node **accepted**, but this turn could not verify: the embedder was
    /// unavailable and no accepted id could be looked up (or the lookup failed too). They are NOT
    /// failures and they are NOT durable-proven: the receipt must say "accepted by the node, not
    /// verified" and never "not stored" or "re-send".
    pub unverified: usize,
    /// #556: records whose commit hit a node that was **alive but slow** (a read timeout) and were
    /// therefore queued in the durable outbox to be retried until the node accepts them. They are
    /// NOT lost and NOT stored yet: the receipt says queued and never asks for a re-state.
    pub queued: usize,
}

impl StagedCommit {
    /// How many staged records landed at all — durable plus held. A held record did land (it is
    /// recallable); it is simply not settled.
    #[must_use]
    pub fn landed(&self) -> usize {
        self.committed + self.held
    }
}

/// The node RPC seam: `call(tool, input) → output`, keyed by the observed `sage_*` tool name.
///
/// The tool name and input JSON are the observed client request shape (spec §1); the wire below
/// it is the caller's. A transport that cannot reach the node returns [`SageError::Transport`],
/// which is what makes "broken" distinguishable from "empty".
pub trait SageTransport {
    /// Perform one round-trip. `tool` is one of the observed `sage_*` names; `input` is the
    /// serialized request; the return value is the node's response object.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] if the node cannot be reached; [`SageError::Rejected`] if the
    /// node answers with an error.
    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError>;

    /// §13.8 commit: write one record **now**. The harness calls this at verified turn end; the
    /// model's `sage_remember` tool call never reaches it.
    ///
    /// A staging-only transport has nothing to commit, so the default refuses loudly rather than
    /// pretending a write landed.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when this transport has no commit route.
    fn commit_remember(&self, _request: &RememberRequest) -> Result<(), SageError> {
        Err(SageError::Transport(
            "this SAGE transport stages records only; it has no commit route".into(),
        ))
    }

    /// §13.8 commit: write **everything staged this turn**, counted by the read-back (#494).
    ///
    /// # Errors
    ///
    /// The first submit failure, after the buffer has been drained (a retry must not double-write
    /// a record that already landed).
    fn commit_staged(&self) -> Result<StagedCommit, SageError> {
        Ok(StagedCommit::default())
    }

    /// #497: hand everything staged this turn to the **durable outbox** and return AT ONCE.
    ///
    /// This is the turn-end commit the CLI uses: [`Self::commit_staged`] blocks the turn thread
    /// for as long as the node takes (a slow or fencing node is seconds per record, and the
    /// operator's next message sat behind that — #497). The queue is the SAME #556 outbox the
    /// slow-node path already spools to, delivered by the same backoff retrier, so nothing is
    /// invented: the turn only stops doing the waiting.
    ///
    /// The counts say what is true at this instant: `queued` records are on disk waiting for the
    /// retrier, and are never reported as stored; a record the outbox could not take is submitted
    /// synchronously instead, so its count comes from the read-back exactly as
    /// [`Self::commit_staged`] counts it and nothing is silently dropped.
    ///
    /// The default is the synchronous [`Self::commit_staged`]: a transport with no durable queue
    /// has nowhere to keep a record it did not submit, so the only honest answer is to submit it
    /// here rather than report nothing stored.
    ///
    /// # Errors
    ///
    /// The first submit failure, for the records the transport had to submit synchronously.
    fn queue_staged(&self) -> Result<StagedCommit, SageError> {
        self.commit_staged()
    }

    /// **#871**: take this turn's staged records — pure memory, no network.
    ///
    /// A transport with no staging buffer takes nothing.
    fn take_staged(&self) -> Vec<RememberRequest> {
        Vec::new()
    }

    /// **#871**: spool records already taken, returning what reached the outbox and what did not.
    fn spool_taken_staged(&self, pending: &[RememberRequest]) -> (usize, Vec<RememberRequest>) {
        (0, pending.to_vec())
    }

    /// **#871**: submit what the outbox could not carry.
    fn submit_unspooled(&self, _unspooled: &[RememberRequest]) -> crate::wire::DrainTally {
        crate::wire::DrainTally::default()
    }

    /// §13.8 drop: discard everything staged this turn, returning how many records were dropped.
    fn drop_staged(&self) -> usize {
        0
    }

    /// #919: the **unverified** turn end — commit only what the model grounded and drop the rest.
    ///
    /// A turn that failed to verify used to discard its whole staging buffer, so facts the model
    /// had actually established (a path it read, a check that passed) died with it. Grounding is
    /// independent of the turn's own verdict: the check ran whether or not the goal proved out.
    /// Returns how many ungrounded records were dropped.
    fn commit_grounded_staged(&self) -> Result<StagedCommit, SageError> {
        Ok(StagedCommit::default())
    }
}

/// A typed SAGE client over a [`SageTransport`].
#[derive(Debug, Clone)]
pub struct SageClient<T> {
    transport: T,
}

impl<T: SageTransport> SageClient<T> {
    /// Wrap a transport.
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// The underlying transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn call_typed<I, O>(&self, tool: &str, input: &I) -> Result<O, SageError>
    where
        I: Serialize,
        O: DeserializeOwned,
    {
        let input = serde_json::to_value(input).map_err(|e| SageError::Malformed {
            tool: tool.to_string(),
            detail: format!("could not serialize request: {e}"),
        })?;
        let out = self.transport.call(tool, &input)?;
        serde_json::from_value(out).map_err(|e| SageError::Malformed {
            tool: tool.to_string(),
            detail: e.to_string(),
        })
    }

    /// `sage_recall` (spec §2): the raw envelope.
    ///
    /// # Errors
    ///
    /// [`SageError`] if the node is unreachable or the envelope is malformed.
    pub fn recall(&self, request: &RecallRequest) -> Result<RecallEnvelope, SageError> {
        self.call_typed("sage_recall", request)
    }

    /// `sage_recall`, classified for the empty-vs-broken contract — see [`RecallOutcome`].
    ///
    /// A **failed query** does not reach the error arm: it degrades to an empty outcome whose
    /// envelope carries `semantic_degraded` and the node's reason (#345).
    ///
    /// # Errors
    ///
    /// [`SageError`] iff the recall is **broken** (unreachable node or embedding step); an empty
    /// store is **not** an error.
    pub fn recall_outcome(&self, request: &RecallRequest) -> Result<RecallOutcome, SageError> {
        Ok(RecallOutcome::from_envelope(self.recall(request)?))
    }

    /// `sage_remember` (spec §3): stage a fact. Returns the observed **staging** result; the
    /// committed shape is OPEN (§3.2).
    ///
    /// # Errors
    ///
    /// [`SageError`] if the node is unreachable or the response is malformed.
    pub fn remember(&self, request: &RememberRequest) -> Result<StagedRecord, SageError> {
        self.call_typed("sage_remember", request)
    }

    /// §13.8 commit of one record at verified turn end (the harness path; not the tool path).
    ///
    /// # Errors
    ///
    /// [`SageError`] if the node is unreachable or refuses the write.
    pub fn commit_remember(&self, request: &RememberRequest) -> Result<(), SageError> {
        self.transport.commit_remember(request)
    }

    /// §13.8 commit of every fact the model staged this turn, counted by the read-back (#494).
    ///
    /// # Errors
    ///
    /// The first submit failure; the buffer is drained either way.
    pub fn commit_staged(&self) -> Result<StagedCommit, SageError> {
        self.transport.commit_staged()
    }

    /// #497: queue every staged fact in the durable outbox and return immediately, so the turn
    /// end does not wait on the node. The counts are **queued** or read back — never assumed.
    ///
    /// # Errors
    ///
    /// [`SageError`] when a record the outbox could not take also failed to submit.
    pub fn queue_staged(&self) -> Result<StagedCommit, SageError> {
        self.transport.queue_staged()
    }

    /// **#871**: take the staged records (pure memory).
    pub fn take_staged(&self) -> Vec<RememberRequest> {
        self.transport.take_staged()
    }

    /// **#871**: spool records already taken (disk first, on the turn thread).
    pub fn spool_taken_staged(&self, pending: &[RememberRequest]) -> (usize, Vec<RememberRequest>) {
        self.transport.spool_taken_staged(pending)
    }

    /// **#871**: submit what the outbox could not carry (network, detached).
    pub fn submit_unspooled(&self, unspooled: &[RememberRequest]) -> crate::wire::DrainTally {
        self.transport.submit_unspooled(unspooled)
    }

    /// §13.8 drop of every staged fact (an unverified turn commits nothing).
    pub fn drop_staged(&self) -> usize {
        self.transport.drop_staged()
    }

    /// #919: the unverified turn end — commit the grounded staged facts, drop the rest, and
    /// report the counts.
    ///
    /// # Errors
    ///
    /// The first submit failure; the buffer is drained either way.
    pub fn commit_grounded_staged(&self) -> Result<StagedCommit, SageError> {
        self.transport.commit_grounded_staged()
    }

    /// `sage_reflect` (spec §4): submit a per-task fitness reflection.
    ///
    /// # Errors
    ///
    /// [`SageError`] if the node is unreachable. The response shape is OPEN, so the raw value
    /// is returned.
    pub fn reflect(&self, request: &ReflectRequest) -> Result<Value, SageError> {
        self.call_typed("sage_reflect", request)
    }

    /// `sage_turn` (spec §1/§6): the mid-turn recall+store cycle.
    ///
    /// # Errors
    ///
    /// [`SageError`] if the node is unreachable. The response shape is OPEN.
    pub fn turn(&self, request: &TurnRequest) -> Result<Value, SageError> {
        self.call_typed("sage_turn", request)
    }

    /// `sage_backlog` (spec §5): open tasks. Since #436 the CLI's transport serves this from
    /// Jack's local task store; the per-task shape is OPEN, so the raw values are returned.
    ///
    /// # Errors
    ///
    /// [`SageError`] if the store cannot be read.
    pub fn backlog(&self, request: &BacklogRequest) -> Result<BacklogResponse, SageError> {
        self.call_typed("sage_backlog", request)
    }
}
