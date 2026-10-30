//! The SAGE memory-**write** result classifier (#210, H-57) — a direct port of the operator's
//! `memory-orchestration/sageSubmitClassify.ts`, which is the authority for how the write path must
//! treat the signing-key fence.
//!
//! Two cases matter, both from the node's tx/nonce layer, and **conflating them is a silent
//! double-write**:
//!
//! * **`Indeterminate`** (HTTP 202, or a body `status:"indeterminate"`): the tx MAY already have
//!   committed. There is **no idempotency key** for non-task memory, so it must **NOT be resubmitted
//!   and must NOT fall back** to a second (shared/MCP) write — either would double-write. The node
//!   reconciles by `tx_hash`. It is checked **first** because 202 is itself a 2xx and must never ride
//!   that coincidence.
//! * **`Held`** (HTTP 503 — or a 409 carrying the same fence body — whose body actually names the
//!   fence): the fence is checked **before anything is signed or sent**, so retrying the
//!   **identical** submit is safe — no double-write. Bounded retry, ~150 ms apart. A *generic*
//!   503/409 is NOT retryable (it falls through to `Fail`).
//!
//! And the invariant that outranks both: **a memory is never lost — attribution degrades, not the
//! write.** `Fail` / `GrantMissing` fall back to the shared write path rather than dropping content.

use serde_json::Value;

/// How a `/v1/memory/submit` response is classified (port of `SubmitClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitClass {
    /// 2xx and not indeterminate — the write committed.
    Ok,
    /// The signing-key fence: retryable **identically** (the fence is checked before signing).
    Held,
    /// The tx MAY have committed; NO idempotency key exists. Never retry, never fall back.
    Indeterminate,
    /// 409 `app-v23-required` — the node is **below app-v23**, so it refuses any submit that
    /// carries an `idempotency_key`. Unlike `Held`, nothing was signed and nothing committed, so
    /// the identical body **without** the key is a safe second attempt (#382).
    AppV23Required,
    /// 403 `missing_write_grant` — this identity may not write the domain.
    GrantMissing,
    /// Anything else — the caller does its normal fallback.
    Fail,
}

/// What the write path must DO about a class. Separate from the class so the two traps are asserted
/// independently of the matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitAction {
    /// Stop. The write is done (committed) — or, for `Indeterminate`, reconciled by the node.
    Done,
    /// Retry the **identical** submit: `attempts` times, `delay_ms` apart.
    Retry {
        /// How many attempts in total (the fence gets 3).
        attempts: u8,
        /// Milliseconds between attempts (~150).
        delay_ms: u64,
    },
    /// Fall back to the shared write path — the content is never dropped.
    FallbackToSharedWrite,
}

/// The bounded retry the fence gets: how many attempts (spec §13.2).
pub const HELD_ATTEMPTS: u8 = 3;
/// The bounded retry the fence gets: the gap between attempts, in milliseconds (spec §13.2).
pub const HELD_DELAY_MS: u64 = 150;

/// Classify a `/v1/memory/submit` response. Port of `classifySubmitResult(status, json)` — the order
/// of the checks is load-bearing (`Indeterminate` first; a generic 503 is not `Held`).
pub fn classify_submit(status: u16, body: &Value) -> SubmitClass {
    let get = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("");

    // Indeterminate FIRST — it is a 2xx (202) but must never be treated as a retryable success.
    if status == 202 || get("status") == "indeterminate" {
        return SubmitClass::Indeterminate;
    }

    if (200..300).contains(&status) {
        return SubmitClass::Ok;
    }

    // The signing-key fence. Retryable ONLY when the body actually names it — a generic 503/409
    // falls through to `Fail` rather than being retried blindly. The status is a TOLERANCE SET,
    // not the discriminator (#345): the node's own submit path answers the fence with 503
    // ("Signing key temporarily held", `api/rest/nonce_submission.go`), but the same fenced body
    // has been observed arriving as a 409 through a transport in front of it. The body is the
    // evidence that nothing was signed or sent, so an identical retry is safe either way.
    if status == 503 || status == 409 {
        // Normalise `_` -> space before matching: a node may send `reason_code: "awaiting_proof"`
        // while the authority's needle is the SPACE form. Without this a fence would classify as
        // `Fail`, whose action is a FALLBACK -> a second write -> the double-write the fence exists
        // to prevent. Normalising can only turn `Fail` into `Held` (a retry of the IDENTICAL submit,
        // which is safe), never the reverse.
        let text = format!("{} {} {}", get("title"), get("detail"), get("reason_code"))
            .to_lowercase()
            .replace('_', " ");
        if ["held", "temporarily", "fenced", "awaiting proof"]
            .iter()
            .any(|needle| text.contains(needle))
        {
            return SubmitClass::Held;
        }
    }

    if status == 403 && get("reason_code") == "missing_write_grant" {
        return SubmitClass::GrantMissing;
    }

    // #382: a node BELOW app-v23 refuses a task submit that carries an idempotency key, and it
    // says so structurally (`type: https://sage.dev/errors/app-v23-required`, `title: "App-v23
    // required"`). Detected on that field, not on prose: the body is what a caller must be able to
    // match, and the same words appear in a plain 409 nobody should act on.
    if status == 409 && get("type") == "https://sage.dev/errors/app-v23-required" {
        return SubmitClass::AppV23Required;
    }

    SubmitClass::Fail
}

/// The action for a class. **`Indeterminate` maps to `Done`, deliberately** — not `Retry` and not
/// `FallbackToSharedWrite`: a resubmit double-writes, and there is no idempotency key to make it safe.
pub fn action_for(class: SubmitClass) -> SubmitAction {
    match class {
        SubmitClass::Ok | SubmitClass::Indeterminate => SubmitAction::Done,
        SubmitClass::Held => SubmitAction::Retry {
            attempts: HELD_ATTEMPTS,
            delay_ms: HELD_DELAY_MS,
        },
        // `AppV23Required` is a REJECTION, not an indeterminate write: nothing was signed, so the
        // task submit retries the same body minus the key. It must never reach the shared-write
        // fallback, which would write the task a second time on a node that just refused it.
        SubmitClass::Fail | SubmitClass::GrantMissing | SubmitClass::AppV23Required => {
            SubmitAction::FallbackToSharedWrite
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn indeterminate_wins_over_the_202_it_is() {
        // 202 is a 2xx; the check must come first or this would read as Ok.
        assert_eq!(classify_submit(202, &json!({})), SubmitClass::Indeterminate);
        assert_eq!(
            classify_submit(200, &json!({"status": "indeterminate"})),
            SubmitClass::Indeterminate
        );
    }

    #[test]
    fn indeterminate_never_retries_and_never_falls_back() {
        // THE trap: a resubmit double-writes (no idempotency key); a fallback double-writes too.
        let a = action_for(classify_submit(202, &json!({})));
        assert_eq!(a, SubmitAction::Done, "indeterminate must stop, not retry");
        assert_ne!(a, SubmitAction::FallbackToSharedWrite, "must not fall back");
    }

    #[test]
    fn a_fence_503_is_held_and_retries_exactly_three() {
        for body in [
            json!({"title": "Signing key temporarily held"}),
            json!({"detail": "signer fenced"}),
            json!({"reason_code": "awaiting proof"}),
            // The underscore spelling: the authority's needle is the space form, so this MUST be
            // normalised (else it is `Fail` -> a fallback -> a second write).
            json!({"reason_code": "awaiting_proof"}),
        ] {
            let c = classify_submit(503, &body);
            assert_eq!(c, SubmitClass::Held, "{body}");
            assert_eq!(
                action_for(c),
                SubmitAction::Retry {
                    attempts: 3,
                    delay_ms: 150
                },
                "{body}"
            );
        }
    }

    /// #345: the node's fenced body delivered as a 409. The title and detail are the node's own
    /// strings (`signerFencedPublicMessage` in `api/rest/nonce_submission.go`); the node's submit
    /// path currently pairs them with 503, but a transport in front of it has been observed
    /// re-mapping the status to 409. Discriminating on the status alone dropped the write.
    #[test]
    fn a_fenced_409_is_held_and_retries_identically() {
        let body = json!({
            "status": 409,
            "title": "Signing key temporarily held",
            "detail": "An earlier transaction from this signing key is still waiting to be \
                       confirmed. Nothing was signed or sent for this request, and nothing needs \
                       undoing. Retry shortly: the node lifts the hold itself once that \
                       transaction's fate is proven."
        });
        let c = classify_submit(409, &body);
        assert_eq!(c, SubmitClass::Held, "{body}");
        assert_eq!(
            action_for(c),
            SubmitAction::Retry {
                attempts: 3,
                delay_ms: 150
            }
        );
    }

    /// The other half of #345: a 409 that does NOT name the fence (a gate/claim conflict) is a
    /// verdict, and retrying it identically would be wrong.
    #[test]
    fn a_generic_409_is_fail_not_held() {
        assert_eq!(
            classify_submit(
                409,
                &json!({"title": "Conflict", "detail": "the gate changed"})
            ),
            SubmitClass::Fail
        );
    }

    /// #382: a node BELOW app-v23 answers a task submit that carries an idempotency key with 409
    /// `app-v23-required`. Observed verbatim (job 124908, kanban-e2e):
    /// `{"detail":"Durable task idempotency requires app-v23. Upgrade the node before retrying with
    /// idempotency_key.","status":409,"title":"App-v23 required","type":"https://sage.dev/errors/app-v23-required"}`.
    #[test]
    fn an_app_v23_required_409_is_its_own_class() {
        let body = json!({
            "detail": "Durable task idempotency requires app-v23. Upgrade the node before retrying \
                       with idempotency_key.",
            "status": 409,
            "title": "App-v23 required",
            "type": "https://sage.dev/errors/app-v23-required"
        });
        assert_eq!(classify_submit(409, &body), SubmitClass::AppV23Required);
    }

    /// The discriminator is the STRUCTURED `type`, not the prose: the same words in a body with no
    /// `type` are an ordinary conflict and must stay `Fail` (no key-stripping retry for them).
    #[test]
    fn app_v23_wording_without_the_type_field_is_not_the_class() {
        assert_eq!(
            classify_submit(
                409,
                &json!({"title": "App-v23 required", "detail": "requires app-v23"})
            ),
            SubmitClass::Fail
        );
    }

    #[test]
    fn a_generic_503_is_fail_not_held() {
        // A blind retry here is the wrong answer; only a body that NAMES the fence is retryable.
        assert_eq!(
            classify_submit(503, &json!({"detail": "upstream down"})),
            SubmitClass::Fail
        );
        assert_eq!(
            action_for(SubmitClass::Fail),
            SubmitAction::FallbackToSharedWrite
        );
    }

    #[test]
    fn ok_is_ok() {
        assert_eq!(
            classify_submit(200, &json!({"memory_id": "x"})),
            SubmitClass::Ok
        );
        assert_eq!(action_for(SubmitClass::Ok), SubmitAction::Done);
    }

    #[test]
    fn grant_missing_falls_back_so_the_memory_is_never_lost() {
        let c = classify_submit(403, &json!({"reason_code": "missing_write_grant"}));
        assert_eq!(c, SubmitClass::GrantMissing);
        assert_eq!(action_for(c), SubmitAction::FallbackToSharedWrite);
        // A 403 with a DIFFERENT reason is a plain fail — also a fallback, never a drop.
        assert_eq!(
            classify_submit(403, &json!({"reason_code": "nope"})),
            SubmitClass::Fail
        );
    }
}
