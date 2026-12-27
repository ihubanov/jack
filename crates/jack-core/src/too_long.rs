//! #548: prompt-too-long recovery — classify the rejection, size the gap, narrow, retry once.
//!
//! Before this module a context-limit rejection was indistinguishable from any other provider
//! error: it fell through the generic arm and the turn died on the provider's own wording. The
//! spec page (`docs/spec/core/prompt-too-long-recovery.md`) pins four things, and this module is
//! all four plus the arithmetic that connects them:
//!
//! 1. **A distinct classification** ([`is_prompt_too_long`]), beside `is_overload_error` and not
//!    an extension of it — overload and too-long need *opposite* responses, so conflating them
//!    would either retry a doomed oversized request or shed context to fix a busy gateway.
//! 2. **A gap parse** ([`parse_stated_limit`], [`gap`]), because a blind narrow-and-retry is the
//!    "retry blindly" the contract forbids: shed too little and the retry fails identically,
//!    shed far too much and the turn loses context it never needed to.
//! 3. **Narrowing through the ladder** ([`narrow`]), which reuses #544/#515's spill-and-marker
//!    mechanism rather than adding a fifth truncation inline. Every shed item keeps its marker,
//!    so the model can tell what it lost — recovery is not an exemption from the marking rule.
//! 4. **A fail-loud message in Jack's own voice** ([`refusal`]), carrying the parsed gap or the
//!    fact that the gap was unparseable — two different operator problems, and one message for
//!    both would hide the one Jack can fix.
//!
//! **No compaction, collapse or snip appears here, and none may be added.** The operator ruled
//! H-04 `WONT`; a rung that resolves to "one reactive compaction" has no implementation behind it.
//!
//! ## What the ladder can actually reach at this head
//!
//! The spec page pins four rungs in order. This module ships **rungs 1 and 2**:
//!
//! - **Rung 1 — spill big tool results (#544).** At the source, `crates/jack-tools/src/spill.rs`
//!   bounds `Bash`, `Read`, `Grep` and `Glob` at 64 KiB, so a fresh oversized result is written to
//!   disk and arrives with a path marker. `narrow` is the **second** application of that shape, for
//!   what the source bound cannot reach: a transcript recorded before it landed, and any tool that
//!   does not spill. It uses [`crate::elide`] (#515), the same spill-and-mark mechanism.
//! - **Rung 2 — stub older in-turn results (#545).** Implemented on the **resolvable** half of that
//!   page, which is the one it recommends: mechanism (a), *"a path the existing `Read`/`Bash` can
//!   open … no new tool needed — only that the stub carry the path."* The stub therefore names a
//!   real file that `Read` returns verbatim, so the model can redeem it. What this module does
//!   **not** do is #545's own scope (resident eviction, `trim_tail_to_cap`); it reuses the same
//!   resolver shape for the narrowing case. A stub whose path could not be written says so in its
//!   marker — never an id that resolves to nothing, which that page calls decoration.
//! - **Rungs 3 (#546 image budget) and 4 (#547 memory preflight). Not implemented:** no image
//!   budget and no overhead preflight exists in the tree to call.
//!
//! So this module implements spec §8's honest position: *narrowed partially, and says so.*
//! [`Shed`] names the rungs that ran and [`Shed::skipped`] names the ones with no mechanism behind
//! them, so a failure message can neither claim a rung it did not run nor hide which ones it could
//! not attempt.

use std::path::Path;

use jack_provider::{ContentBlock, Message, ProviderError};

/// The safety margin applied to a parsed shortfall, as a percentage of it.
///
/// The estimate is a length heuristic, not a tokenizer (spec §2's "honest limit"), so a request
/// re-sent *exactly* at the stated limit would invite a second rejection with the single retry
/// already spent. Ten percent covers the byte/token approximation error at the sizes that reach a
/// context limit, without shedding meaningfully more than the gap demands.
pub(crate) const GAP_MARGIN_PERCENT: u64 = 10;

/// The words that are **positive evidence that size is the cause** of a rejection.
///
/// §1 is emphatic that a status code alone is not enough: a generic 400 (bad JSON, an unknown
/// parameter) shares its status with a context-limit 400, so classifying by status would make Jack
/// shed the operator's history to "fix" a syntax error. These strings are the positive half of the
/// test — they name size as the cause.
///
/// **Not claimed:** that this list covers every provider's wording. Jack's providers are
/// configurable and their error text is not pinned anywhere in this repo, so the spec requires the
/// *property* (size is named as the cause) and leaves the strings to the implementation. A
/// rejection in wording absent from this list is classified as a generic error — the safe
/// direction, because it fails loud instead of shedding context on a guess.
const SIZE_IS_THE_CAUSE: &[&str] = &[
    "prompt is too long",
    "prompt too long",
    "context length",
    "context window",
    "too many tokens",
    "maximum context",
    "max context",
    "input is too long",
    "input too long",
    "request too large",
    "exceeds the maximum",
    "reduce the length",
    "token limit",
    "maximum number of tokens",
];

/// Split a transport failure into its HTTP status and its body.
///
/// The live transport reports a non-2xx as `ProviderError::Transport("HTTP <status>: <body>")`
/// (`crates/jack-provider/src/live.rs`), which is the identical shape `is_overload_error` reads.
/// A message that does not carry that shape names no status, so nothing here can be classified by
/// size — it returns `None` rather than guessing.
fn status_and_body(err: &ProviderError) -> Option<(u16, &str)> {
    let ProviderError::Transport(msg) = err else {
        return None;
    };
    let rest = msg.trim_start().strip_prefix("HTTP ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let status: u16 = digits.parse().ok()?;
    let body = rest[digits.len()..].trim_start_matches(':').trim();
    Some((status, body))
}

/// Whether a rejection body names **request size** as the cause (§1's positive half).
fn names_size_as_cause(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    SIZE_IS_THE_CAUSE
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Whether a provider error is a **context-limit rejection** (#548) — the request was too big.
///
/// Deliberately *not* an arm inside [`is_overload_error`]: overload means "the provider is busy,
/// the request was fine" and the correct answer is to re-send the same bytes; too-long means "the
/// request is too big" and re-sending the same bytes can **never** work. The two must be told
/// apart before either response is chosen.
///
/// # What matches
///
/// A client error (`400` or `413`) whose body names size as the cause.
///
/// # What must not match, and why
///
/// - **529 / 503** — overload; handled in place by `is_overload_error`.
/// - **401 / 403** — auth. Narrowing cannot fix credentials, and shedding context would disguise
///   the real cause behind a plausible-looking recovery.
/// - **429** — rate limit. The correct response is to wait, not to narrow.
/// - **A generic 400** — the dangerous confusion. It shares the status code with a context-limit
///   400, so it is excluded by the **cause** test, not the status test. This is the discriminating
///   case: without it Jack would narrow history to "fix" a malformed request.
pub(crate) fn is_prompt_too_long(err: &ProviderError) -> bool {
    let Some((status, body)) = status_and_body(err) else {
        return false;
    };
    matches!(status, 400 | 413) && names_size_as_cause(body)
}

/// The unit a provider's stated limit is denominated in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    /// A token count — usable as-is.
    Tokens,
    /// A byte (or character) count — must be converted before it is compared to an estimate.
    Bytes,
}

/// A limit as the provider stated it, unit included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StatedLimit {
    /// The number the provider named.
    pub amount: u64,
    /// What that number counts.
    pub unit: Unit,
}

/// Parse the limit out of a rejection body (§2).
///
/// The unit is carried explicitly because of §2's hazard: a limit read as tokens when it is bytes
/// **under-sizes the narrowing by 4×**, which is worse than no parse at all — it spends the one
/// retry on a cut that was arithmetically doomed.
///
/// Returns `None` when the body names no number with a recognisable unit. That is deliberate: §2
/// forbids fabricating a limit from the configured window, and a guess wearing a parse's clothes
/// is wrong exactly when the provider's real limit differs from Jack's assumption — the case worth
/// recovering from.
pub(crate) fn parse_stated_limit(err: &ProviderError) -> Option<StatedLimit> {
    let (_, body) = status_and_body(err)?;
    parse_limit_from_text(body)
}

/// Words that mark a nearby number as **the limit** rather than the offending size.
const LIMIT_CUES: &[&str] = &["maximum", "max", "limit", "allowed", "capacity"];

/// [`parse_stated_limit`] against a bare body, so the parse is testable without a `ProviderError`.
///
/// A context-limit body usually names **two** numbers: the size of the request that was refused and
/// the limit it exceeded (`prompt is too long: 210000 tokens > 200000 maximum`). Taking the first
/// would read the offending size as the limit, and the gap arithmetic would then conclude the
/// request was *within* it — so the most common wording would never narrow at all.
///
/// Three deterministic rules, none of which invents a number:
///
/// 1. **A number belongs to the body's one unit.** The first `token(s)`/`byte(s)` word it states
///    names the denominator for the whole body; a number carrying no unit word of its own (`200000
///    maximum`) still counts, because the body is talking about tokens throughout.
/// 2. **A candidate is a number anchored by a unit word, or sitting within two words of a limit
///    cue** ([`LIMIT_CUES`]). Anything else in the prose is ignored.
/// 3. **Prefer a cued number; among equals take the smallest.** Rule 3b is what makes the
///    two-number wording resolve: the request exceeded the limit, so when neither number is cued
///    the smaller one is the limit.
///
/// If the body states no unit word at all the parse fails to `None` — the unparsed path, never a
/// fabrication (§2).
fn parse_limit_from_text(text: &str) -> Option<StatedLimit> {
    // Commas are thousands separators, not word breaks: `100,000 tokens` must read as one number.
    let flat = text.replace(',', "");
    let words: Vec<String> = flat
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let unit_at = |i: usize| match words.get(i).map(String::as_str) {
        Some("token" | "tokens") => Some(Unit::Tokens),
        Some("byte" | "bytes") => Some(Unit::Bytes),
        _ => None,
    };
    // Rule 1: the body's denominator is the first unit word it states.
    let body_unit = (0..words.len()).find_map(unit_at)?;
    // Rule 2: is this number either unit-anchored or near a limit cue?
    let near_cue = |i: usize| {
        let start = i.saturating_sub(2);
        let end = (i + 3).min(words.len());
        words[start..end]
            .iter()
            .any(|w| LIMIT_CUES.contains(&w.as_str()))
    };
    let mut candidates: Vec<(u64, bool)> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let Ok(amount) = word.parse::<u64>() else {
            continue;
        };
        if amount == 0 {
            continue;
        }
        let anchored = unit_at(i + 1).is_some();
        let cued = near_cue(i);
        if anchored || cued {
            candidates.push((amount, cued));
        }
    }
    // Rule 3: cued first, then smallest.
    let chosen = candidates
        .iter()
        .filter(|(_, cued)| *cued)
        .map(|(amount, _)| *amount)
        .min()
        .or_else(|| candidates.iter().map(|(amount, _)| *amount).min())?;
    Some(StatedLimit {
        amount: chosen,
        unit: body_unit,
    })
}

/// The arithmetic of the gap (§2), with the margin that makes the retry worth taking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Gap {
    /// The provider's limit, converted to tokens.
    pub limit_tokens: u64,
    /// Jack's estimate for the request it just sent.
    pub current_tokens: u64,
    /// `current − limit`: how far over the request was.
    pub shortfall: u64,
    /// The size the request must come down **to** — the stated limit less the margin.
    ///
    /// This is a ceiling, not an amount to remove, because the ladder's stop condition (§3) is
    /// "the request now fits", which is a comparison against a size. The margin is subtracted
    /// rather than added so the narrowing aims strictly under the limit: a request cut to land
    /// exactly on it invites a second rejection with the one retry already spent.
    pub ceiling_tokens: u64,
}

/// Derive the gap from Jack's own estimate and the provider's stated limit.
///
/// The unit conversion uses [`jack_context::DEFAULT_BYTES_PER_TOKEN`] — the named ruler the
/// estimator itself uses — and never a literal, so the two cannot drift (§2).
///
/// Returns `None` when the limit is zero, or when the estimate says the request was **within** the
/// limit. The second case is not "recovered": it means the parse and the estimate disagree, so the
/// honest reading is that the gap could not be sized, and the caller must not narrow on it.
pub(crate) fn gap(current_tokens: u64, limit: StatedLimit) -> Option<Gap> {
    let limit_tokens = match limit.unit {
        Unit::Tokens => limit.amount,
        // Bytes → tokens, rounded DOWN. Rounding the assumed limit down makes the shortfall larger
        // and therefore the shed larger — the conservative direction §2 requires, because an
        // over-large withdrawal is recoverable and a fabricated number is not.
        Unit::Bytes => limit.amount / jack_context::DEFAULT_BYTES_PER_TOKEN,
    };
    if limit_tokens == 0 || current_tokens <= limit_tokens {
        return None;
    }
    let shortfall = current_tokens - limit_tokens;
    let margin = (shortfall.saturating_mul(GAP_MARGIN_PERCENT) / 100).max(1);
    Some(Gap {
        limit_tokens,
        current_tokens,
        shortfall,
        ceiling_tokens: limit_tokens.saturating_sub(margin),
    })
}

/// A rung of the §3 ladder, and — for the ones that did not run — the measured reason why.
///
/// The rung is an enum rather than a comment so §4's "what was shed" is a thing the code can be
/// asked about. A failure message built from a `&str` would let a later edit quietly claim a rung
/// that no code behind it runs; a message built from these variants cannot name a rung unless the
/// variant was constructed, and each "not run" variant carries the reason the module measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rung {
    /// Rung 1 (#544): the item is spilled to disk and replaced by a marked, bounded head.
    SpillToolResult,
    /// Rung 2 (#545): an older in-turn result is stubbed with a shorter head, behind a path the
    /// existing `Read` returns verbatim.
    ///
    /// That resolver is mechanism (a) on `recall-by-id-handle.md` §2, which is the option that page
    /// **recommends** — "no new tool needed — only that the stub carry the path". It deliberately
    /// does not claim an id-based handle: no shipped tool takes an id and returns stored content,
    /// and that page forbids faking one with `sage_recall`. The variant is named for what it does.
    StubOlderResult,
    /// Rung 3 (#546): would strip or budget an image/paste payload.
    ///
    /// **Never constructed today** — no image budget exists in the tree.
    BudgetImage,
    /// Rung 4 (#547): would shed memories via the fixed-overhead preflight.
    ///
    /// **Never constructed today** — no overhead preflight exists in the tree.
    ShedMemory,
}

/// What one pass of the ladder removed, and what it could not attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shed {
    /// Rung 1: results spilled, each replaced by a marked head at the generous budget.
    pub spilled: usize,
    /// Rung 2: older results stubbed, each replaced by a shorter marked head that still names a
    /// path `Read` returns verbatim.
    pub stubbed: usize,
    /// The request's estimated size before the pass.
    pub tokens_before: u64,
    /// The request's estimated size after it.
    pub tokens_after: u64,
}

/// A short human label for a rung, for use inside a refusal message.
///
/// Kept beside the enum so a rung cannot be added without a way to name it in the one message that
/// reports what the ladder did.
///
/// **Present-participle form** (`spilling`, `stubbing`), deliberately: the caller interpolates these
/// into "…not available to Jack: X (reason)", so a past-tense label would produce the ungrammatical
/// "no … stubbed" — which is how the first draft of this message read.
impl Rung {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::SpillToolResult => "spilling oversized tool results",
            Self::StubOlderResult => "stubbing older results behind a readable path",
            Self::BudgetImage => "budgeting images and pastes",
            Self::ShedMemory => "shedding memories",
        }
    }
}

impl Shed {
    /// How many results were replaced in total, across every rung that ran.
    pub(crate) const fn total(&self) -> usize {
        self.spilled + self.stubbed
    }

    /// The rungs that actually ran on this pass — the ones that may be reported as shed.
    ///
    /// Derived from the counts rather than hardcoded, so a rung cannot be reported as run unless
    /// the pass actually replaced something through it. That is the property the failure message
    /// depends on: §4 requires it to carry "which rungs ran", and a constant would let the message
    /// and the code drift apart silently.
    pub(crate) fn ran(&self) -> Vec<Rung> {
        let mut ran = Vec::new();
        if self.spilled > 0 {
            ran.push(Rung::SpillToolResult);
        }
        if self.stubbed > 0 {
            ran.push(Rung::StubOlderResult);
        }
        ran
    }

    /// The rungs this pass could **not** run, each with the reason the module measured.
    ///
    /// Reported alongside the ones that ran so the operator is never left to assume a four-rung
    /// ladder was tried. The reasons are short because they appear inside a refusal message.
    ///
    /// Rungs 1 and 2 are absent from this list because they now run. Rungs 3 and 4 remain, but for
    /// **different** reasons, and the difference matters to an operator reading the refusal: rung 3
    /// has no mechanism anywhere in the tree, while rung 4's mechanism (#547's fixed-overhead
    /// preflight) exists and runs *earlier* — before the request, so a rejection has no memory left
    /// to shed. Reporting both as "no mechanism" would be the comment-shaped claim this type
    /// exists to prevent.
    pub(crate) const fn skipped(&self) -> &'static [(Rung, &'static str)] {
        &[
            (Rung::BudgetImage, "no image/paste budget exists to invoke"),
            (
                Rung::ShedMemory,
                "the fixed-overhead preflight (#547) narrows memory before the request, so a \
                 rejection has none left to shed",
            ),
        ]
    }
}

/// The request's estimated size — the number §2's "Jack's current size" is.
pub(crate) fn total_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum()
}

/// Where a narrowing pass spills the full payload it replaces.
///
/// One helper for both rungs so the model never has to guess which file belongs to which shape: the
/// marker names the file, and `Read` on that path returns the whole payload verbatim.
fn spill_path(dir: Option<&Path>, sess: &str, serial: usize) -> std::path::PathBuf {
    dir.map_or_else(
        || std::path::PathBuf::from("<no config home — not saved>"),
        |d| d.join(format!("narrow-{sess}-{serial}.txt")),
    )
}

/// The §3 ladder, applied against a **copy** of the request.
///
/// **Rung 1 (spill, #544)** replaces each oversized tool result with a generous head plus a marker
/// naming the file that holds the whole payload — the same spill-and-mark mechanism #544 applies at
/// the source and #515 applies to a folded item, not a fifth copy of the truncation.
///
/// **Rung 2 (stub, #545)** runs only when a *known* target is still exceeded after rung 1, and takes
/// the results rung 1 left alone — those too small for a spill but older than anything the turn
/// still needs — down to a minimal head. The stub still names a path `Read` returns verbatim, which
/// is `recall-by-id-handle.md` §2's recommended resolver ("no new tool needed — only that the stub
/// carry the path"). It never re-marks a result rung 1 already marked: stacking markers would bury
/// the one the model needs, and re-eliding an already-bounded head would lose the original path.
///
/// **It narrows only the request.** The live transcript is never mutated: the caller passes a copy,
/// so the session cannot be damaged by a recovery that was supposed to save it.
///
/// `ceiling_tokens` is how much must be left (§2's parsed gap, converted to a limit). It drives the
/// per-result head budget and §3's **stop-as-soon-as-closed** — each rung stops replacing results
/// the moment the estimate is under the target instead of applying the rung to every result.
///
/// `None` is the **unparsed** path. §2 forbids fabricating a limit, so only rung 1 runs: a spill is
/// a fixed-head move that can be taken on its own terms, while rung 2 is defined by the *remaining*
/// gap and cannot be aimed without one.
///
/// Returns `None` when the ladder can shed nothing — every tool result is already marked, or none is
/// large enough to be worth replacing, or the pass did not reduce the estimate. That `None` is the
/// signal **not to retry**: re-sending the same bytes would be the blind retry §2 forbids.
pub(crate) fn narrow(
    messages: &[Message],
    ceiling_tokens: Option<u64>,
    dir: Option<&Path>,
    sess: &str,
) -> Option<(Vec<Message>, Shed)> {
    let tokens_before = total_tokens(messages);
    // Already under a known target: nothing to do. With no target (unparsed) the rung still runs,
    // because the fact that the provider refused is itself evidence the estimate is too low.
    if ceiling_tokens.is_some_and(|target| tokens_before <= target) {
        return None;
    }
    // A per-result cap that still leaves room for many results: an eighth of the target each, so a
    // request built from several large results is narrowed by all of them rather than by the first.
    // With no target, the module's own fixed head budget is the cap — a spill, not a guess.
    let head_max = ceiling_tokens.map_or(crate::elide::ELIDE_HEAD_BYTES, |target| {
        crate::elide::head_budget((target / 8).max(256) as usize)
    });
    // Rung 2's head is a quarter of rung 1's: a stub is the *pointer*, where rung 1's head remains
    // identifiable content. Floored so a tiny window still leaves something to recognise.
    let stub_head = (head_max / 4).max(128);
    if let Some(d) = dir {
        let _ = std::fs::create_dir_all(d);
    }
    let mut out = messages.to_vec();
    let mut spilled = 0usize;
    let mut stubbed = 0usize;
    let mut serial = 0usize;

    // ---- Rung 1: spill every oversized result, oldest first, until the target is met. ----
    // Indexed, not `for message in &mut out`: the stop condition measures the WHOLE request with
    // `total_tokens(&out)`, which cannot be called while `out` is mutably borrowed by an iterator.
    'spill: for mi in 0..out.len() {
        for bi in 0..out[mi].content.len() {
            // The borrow of `out` ends with this block, so the measurement below may read it.
            let replaced = {
                let ContentBlock::ToolResult { content, .. } = &mut out[mi].content[bi] else {
                    continue;
                };
                let Some(text) = content.as_str() else {
                    continue;
                };
                // Never re-elide an already-marked result: the marker is the model's only record
                // of what the earlier cut lost, and stacking markers would bury it.
                if text.contains(crate::elide::ELIDED_TAG) || text.len() <= head_max {
                    continue;
                }
                serial += 1;
                let path = spill_path(dir, sess, serial);
                let bounded = crate::elide::elide(text, "tool result", &path, head_max);
                *content = serde_json::Value::String(bounded);
                true
            };
            if !replaced {
                continue;
            }
            spilled += 1;
            // §3: stop as soon as the gap is closed — the ladder does not apply every rung, and
            // within a rung it does not narrow one result more than the target requires.
            if ceiling_tokens.is_some_and(|target| total_tokens(&out) <= target) {
                break 'spill;
            }
        }
    }

    // ---- Rung 2: only against a known remaining gap, and only for what rung 1 left behind. ----
    //
    // "Older" is load-bearing: the stub takes results from the *older* part of the request and
    // leaves the tail alone, because the tail is what the turn is actively working from and a
    // pointer there spends a `Read` to recover something the model was about to use. The boundary
    // is the tree's own — `DEFAULT_RESIDENT_KEEP_RECENT` (jack-dynmem/src/resident.rs:75), the same
    // 16-message pin resident eviction has used since it shipped, so a reader finds one number for
    // "recent" rather than a second one invented here.
    let stub_target = ceiling_tokens.filter(|target| total_tokens(&out) > *target);
    if let Some(target) = stub_target {
        let keep_from = out
            .len()
            .saturating_sub(jack_dynmem::DEFAULT_RESIDENT_KEEP_RECENT);
        'stub: for mi in 0..keep_from {
            for bi in 0..out[mi].content.len() {
                let replaced = {
                    let ContentBlock::ToolResult { content, .. } = &mut out[mi].content[bi] else {
                        continue;
                    };
                    let Some(text) = content.as_str() else {
                        continue;
                    };
                    // Rung 1's marks are left exactly as they are. What rung 2 takes is the
                    // unmarked middle: results too small for a spill, but old enough that a
                    // minimal head plus a readable path loses less than failing the turn.
                    if text.contains(crate::elide::ELIDED_TAG) || text.len() <= stub_head {
                        continue;
                    }
                    serial += 1;
                    let path = spill_path(dir, sess, serial);
                    let bounded = crate::elide::elide(
                        text,
                        "older tool result, stubbed — read the path for the whole payload",
                        &path,
                        stub_head,
                    );
                    *content = serde_json::Value::String(bounded);
                    true
                };
                if !replaced {
                    continue;
                }
                stubbed += 1;
                if total_tokens(&out) <= target {
                    break 'stub;
                }
            }
        }
    }

    let tokens_after = total_tokens(&out);
    if spilled + stubbed == 0 || tokens_after >= tokens_before {
        return None;
    }
    Some((
        out,
        Shed {
            spilled,
            stubbed,
            tokens_before,
            tokens_after,
        },
    ))
}

/// Jack's own-voice message for a turn that could not be fitted into the model's limit (§4).
///
/// Borrows the voice `Thresholds::blocking_refusal` established and its rules: name the situation,
/// name the number, name an action; never a panic, never a bare `error:` prefix, and **never the
/// provider's own wording**. The two shapes of failure are kept distinct on purpose — `gap: None`
/// means Jack could not *size* the problem (its own parse failed), while a `Gap` with no `Shed`
/// means it sized it and found nothing safe to remove.
pub(crate) fn refusal(gap: Option<&Gap>, shed: Option<&Shed>) -> String {
    let mut out = String::new();
    match gap {
        None => out.push_str(
            "This turn was too large for the model, but the refusal did not state a limit Jack \
             could read, so Jack could not size what to remove. It did not guess a limit and did \
             not resend the same request, because that would fail the same way.",
        ),
        Some(g) => out.push_str(&format!(
            "This turn was too large for the model: the request carried about {} tokens against a \
             stated limit of {}, over by about {} tokens.",
            g.current_tokens, g.limit_tokens, g.shortfall
        )),
    }
    if let Some(s) = shed {
        // Name the rungs that ran from [`Shed::ran`], never from prose: a message that listed a
        // rung by hand would keep claiming it after the code behind it changed.
        let ran: Vec<&str> = s.ran().iter().map(|rung| rung.label()).collect();
        out.push_str(&format!(
            " Jack retried once after {} — {} result(s) replaced with a marked, bounded copy — \
             and the model still refused. The request went from about {} tokens to about {}.",
            ran.join(" and "),
            s.total(),
            s.tokens_before,
            s.tokens_after
        ));
        // §3/§4: name the rungs that were NOT available, with the reason. Without this the
        // operator reads "Jack replaced N results" and reasonably assumes the rest of the ladder
        // ran too.
        let skipped = s.skipped();
        if !skipped.is_empty() {
            let reasons: Vec<String> = skipped
                .iter()
                .map(|(rung, why)| format!("{} ({why})", rung.label()))
                .collect();
            out.push_str(&format!(
                " The rest of the narrowing ladder was not available to Jack: {}.",
                reasons.join("; ")
            ));
        }
    } else {
        out.push_str(
            " Jack found nothing it could remove without destroying information this session \
             needs, so it did not retry.",
        );
    }
    out.push_str(
        " Nothing was removed from this session — your history is kept. Start a new conversation \
         to keep working, or narrow the ask to a smaller slice of the work.",
    );
    out
}

/// The string payload of a `ToolResult`, if it is one. A free function, not an inherent `impl`:
/// `ContentBlock` is defined in `jack-provider`, and an inherent impl outside its own crate is a
/// compile error.
#[cfg(test)]
fn tool_result_text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::ToolResult { content, .. } => content.as_str(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::Origin;

    /// A transport rejection in the shape the live transport really produces.
    fn transport(status: u16, body: &str) -> ProviderError {
        ProviderError::Transport(format!("HTTP {status}: {body}"))
    }

    /// #548 gate 1, the match arm: a context-limit 400 is classified as too-long, and it is
    /// disjoint from the overload class by STATUS (overload is 529/503, too-long is 400/413), so
    /// the two classifiers can never claim the same error.
    #[test]
    fn a_context_limit_rejection_is_classified_as_too_long() {
        let err = transport(400, "prompt is too long: 210000 tokens > 200000 maximum");
        assert!(is_prompt_too_long(&err), "must classify: {err}");
        // The bodies the overload classifier reads are 529/503 — neither status is 400/413, so a
        // too-long classification and an overload classification are mutually exclusive.
        assert!(
            !is_prompt_too_long(&transport(529, "prompt is too long")),
            "a 529 is overload even when its body mentions size — the status decides"
        );
    }

    /// Several phrasings must all match: a classifier that recognises only one provider's sentence
    /// is not a classifier. This is the arm that keeps the list honest.
    #[test]
    fn every_phrasing_that_names_size_is_recognised() {
        for body in [
            "prompt is too long",
            "This model's maximum context length is 200000 tokens",
            "context window exceeded",
            "input is too long for this model",
            "request too large",
            "too many tokens",
            "the maximum number of tokens allowed is 8192",
        ] {
            let err = transport(400, body);
            assert!(is_prompt_too_long(&err), "must classify: {body}");
        }
    }

    /// #548 gate 1, the must-not-match arm. Overload, auth, rate limit and a **generic malformed
    /// 400** must none of them trigger narrowing.
    #[test]
    fn overload_auth_rate_limit_and_a_generic_400_are_not_too_long() {
        // Overload: the provider is busy and the request was fine — retrying it works.
        for status in [529, 503] {
            let err = transport(status, "overloaded_error");
            assert!(
                !is_prompt_too_long(&err),
                "{status} is overload, not too-long"
            );
        }
        // Auth: narrowing cannot fix credentials, and shedding context would disguise the cause.
        for status in [401, 403] {
            let err = transport(status, "invalid api key");
            assert!(!is_prompt_too_long(&err), "{status} is auth, not too-long");
        }
        // Rate limit: the correct response is to wait, never to narrow.
        assert!(!is_prompt_too_long(&transport(
            429,
            "rate limit exceeded, too many requests"
        )));
        // THE DISCRIMINATING CASE: a 400 for a malformed request. Same status as a context-limit
        // 400, and it must not narrow — that would shed history to "fix" a syntax error.
        for body in [
            "invalid_request_error: unknown parameter 'foo'",
            "malformed JSON in request body",
            "unsupported field 'stream_options'",
            // Mentions a count but names no size cause: still not a too-long.
            "invalid value for max_tokens",
        ] {
            let err = transport(400, body);
            assert!(
                !is_prompt_too_long(&err),
                "generic 400 must not narrow: {body}"
            );
        }
    }

    /// A rejection with no HTTP status at all (a transport failure) names nothing to classify by.
    #[test]
    fn a_status_less_failure_is_not_too_long() {
        assert!(!is_prompt_too_long(&ProviderError::Transport(
            "connection reset by peer".to_string()
        )));
        assert!(!is_prompt_too_long(&ProviderError::Timeout(
            "the model call exceeded its deadline".to_string()
        )));
    }

    /// #548 gate 2: the limit is parsed, with its unit.
    #[test]
    fn a_token_limit_is_parsed_as_tokens() {
        let limit = parse_limit_from_text("prompt is too long: 200000 tokens maximum")
            .expect("a limit is stated");
        assert_eq!(
            limit,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens
            }
        );
    }

    /// #548 gate 2, the unit hazard: a **byte**-denominated limit must not be read as tokens,
    /// and a thousands separator must not split the number.
    #[test]
    fn a_byte_limit_is_parsed_as_bytes_and_a_comma_does_not_split_the_number() {
        let limit =
            parse_limit_from_text("request too large: 100,000 bytes").expect("a limit is stated");
        assert_eq!(
            limit,
            StatedLimit {
                amount: 100_000,
                unit: Unit::Bytes
            },
            "a byte limit must keep its unit"
        );
    }

    /// #548 gate 7: a body that names no usable limit parses to `None` — the unparsed path, never
    /// a fabricated number.
    #[test]
    fn a_body_with_no_limit_is_unparsed() {
        assert!(parse_limit_from_text("prompt is too long").is_none());
        assert!(parse_limit_from_text("context window exceeded").is_none());
    }

    /// #548 gate 2, the two-number hazard: the most common wording names **both** the offending
    /// size and the limit, and the limit is the one that was exceeded. Taking the first number
    /// would read the request size as the limit, so `gap` would conclude the request fits and the
    /// recovery would never run — on precisely the wording it exists for.
    #[test]
    fn the_two_number_wording_reads_the_limit_not_the_request_size() {
        let limit = parse_limit_from_text("prompt is too long: 210000 tokens > 200000 maximum")
            .expect("a limit is stated");
        assert_eq!(
            limit,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens
            },
            "the limit is the capped number, not the size that exceeded it"
        );
        // And the un-cued spelling resolves the same way: the request exceeded the limit, so the
        // smaller of the two numbers is the limit.
        let uncued = parse_limit_from_text("too many tokens: 210000 tokens against 8192 tokens")
            .expect("a limit is stated");
        assert_eq!(
            uncued.amount, 8192,
            "with no cue word the smaller number is the limit"
        );
    }

    /// #548 gate 2, the arithmetic: the gap is current − limit, and the ceiling is the limit less
    /// a margin so the narrowed request aims strictly under it.
    #[test]
    fn the_gap_is_the_shortfall_plus_a_margin() {
        let limit = StatedLimit {
            amount: 200_000,
            unit: Unit::Tokens,
        };
        let g = gap(210_000, limit).expect("the request is over the limit");
        assert_eq!(g.limit_tokens, 200_000);
        assert_eq!(g.current_tokens, 210_000);
        assert_eq!(g.shortfall, 10_000);
        assert_eq!(
            g.ceiling_tokens, 199_000,
            "the stated limit less a {}% margin of the shortfall",
            GAP_MARGIN_PERCENT
        );
        assert!(
            g.ceiling_tokens < g.limit_tokens,
            "the ceiling must sit strictly under the stated limit: a request cut to land exactly \
             on it invites a second rejection with the one retry already spent"
        );
    }

    /// A byte limit is converted with the named ruler, so 400,000 bytes is 100,000 tokens — not
    /// 400,000, which would under-size the shed by 4×.
    #[test]
    fn a_byte_limit_is_converted_with_the_named_constant() {
        let limit = StatedLimit {
            amount: 400_000,
            unit: Unit::Bytes,
        };
        let g = gap(150_000, limit).expect("over the converted limit");
        assert_eq!(
            g.limit_tokens,
            400_000 / jack_context::DEFAULT_BYTES_PER_TOKEN,
            "the conversion uses the estimator's own ruler"
        );
    }

    /// A request the estimate says is *within* the limit must not produce a gap: the parse and the
    /// estimate disagree, and narrowing on a disagreement is a guess.
    #[test]
    fn no_gap_when_the_estimate_is_within_the_stated_limit() {
        let limit = StatedLimit {
            amount: 200_000,
            unit: Unit::Tokens,
        };
        assert!(gap(150_000, limit).is_none());
        assert!(gap(200_000, limit).is_none());
    }

    /// #548 gate 6, and the whole point of the issue: no compaction, collapse or snip is reachable
    /// from this path. The exclusions are names, so a later edit that reintroduces one trips this.
    #[test]
    fn no_compaction_collapse_or_snip_is_reachable_from_this_path() {
        let src = include_str!("too_long.rs");
        // Only the non-test half is checked: this test's own name and assertions necessarily
        // contain the words they forbid, so scanning them would make the test fail itself.
        let head = src.split("#[cfg(test)]").next().unwrap_or_default();
        for forbidden in ["compact", "collapse", "snip", "summariz"] {
            let hits: Vec<&str> = head
                .lines()
                // The module doc names them only to forbid them.
                .filter(|line| !line.trim_start().starts_with("//"))
                .filter(|line| line.to_ascii_lowercase().contains(forbidden))
                .collect();
            assert!(
                hits.is_empty(),
                "no `{forbidden}` may appear in code on this path: {hits:?}"
            );
        }
    }

    /// #548 gate 3: a request carrying an oversized tool result is narrowed, the result keeps its
    /// marker, and the estimate actually drops.
    #[test]
    fn narrow_replaces_an_oversized_result_and_marks_it() {
        let dir = std::env::temp_dir().join(format!("jack-548-narrow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let big = "HEAD-MARKER\n".to_string() + &"x".repeat(200 * 1024);
        let messages = vec![Message {
            role: jack_provider::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".to_string(),
                content: serde_json::Value::String(big),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::ToolRound,
        }];

        let (out, shed) = narrow(&messages, Some(1_000), Some(&dir), "test")
            .expect("the ladder sheds the result");

        assert_eq!(shed.spilled, 1, "one result was spilled by rung 1");
        assert_eq!(
            shed.stubbed, 0,
            "the spill closed the gap, so §3's stop condition kept rung 2 from running"
        );
        assert!(
            shed.tokens_after < shed.tokens_before,
            "the estimate must drop: {} → {}",
            shed.tokens_before,
            shed.tokens_after
        );
        let text = tool_result_text(&out[0].content[0]).expect("still a text result");
        assert!(
            text.contains(crate::elide::ELIDED_TAG),
            "the model is told it was cut: {text}"
        );
        assert!(
            text.contains("HEAD-MARKER"),
            "the head survives so the model can identify it"
        );
        // The caller's transcript copy is untouched — narrowing must never damage the session.
        assert!(
            matches!(&messages[0].content[0], ContentBlock::ToolResult { content, .. }
                if content.as_str().is_some_and(|s| s.len() > 200 * 1024)),
            "the input messages are not mutated"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When nothing can be shed the ladder says so by returning `None` — the caller must then fail
    /// loud instead of retrying blind.
    #[test]
    fn narrow_reports_nothing_shed_when_the_request_is_already_small() {
        let messages = vec![Message {
            role: jack_provider::Role::User,
            content: vec![ContentBlock::Text {
                text: "a small ask".to_string(),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        }];
        assert!(
            narrow(&messages, Some(1_000), None, "test").is_none(),
            "an already-fitting request has nothing to shed"
        );
    }

    /// Rung 2 (§3, #545): when rung 1's spill does not close the gap, older results are stubbed to a
    /// shorter head — and every stub still names a path `Read` returns **verbatim**, which is
    /// `recall-by-id-handle.md` §2's recommended resolver. The recent tail is never touched.
    #[test]
    fn rung_two_stubs_older_results_behind_a_readable_path_and_spares_the_tail() {
        let dir = std::env::temp_dir().join(format!("jack-548-stub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        // Rung 2 only ever sees what rung 1 left: a result at or below rung 1's spill head but above
        // rung 2's shorter stub head. Those heads are derived from the target, so the target is
        // pinned at a value that makes rung 1's head the module's fixed `ELIDE_HEAD_BYTES`
        // (`head_budget` returns it unchanged once `target/8 >= ELIDE_HEAD_BYTES`, i.e. target >=
        // 32_768). `body` then sits inside the (stub_head, head_max] window by construction below.
        let target = 40_000u64;
        let head_max = crate::elide::head_budget((target / 8) as usize);
        let stub_head = (head_max / 4).max(128);
        let body = "OLD-RESULT\n".to_string() + &"y".repeat(3_000);
        assert!(
            body.len() <= head_max,
            "the fixture must be under rung 1's head ({head_max}) so rung 1 leaves it: {}",
            body.len()
        );
        assert!(
            body.len() > stub_head,
            "the fixture must be over rung 2's head ({stub_head}) so the stub is worth taking"
        );

        // Enough messages that the request is well over the target, with an "old" half outside the
        // keep-recent pin for rung 2 to work on. `count` is deliberately generous: `estimate_tokens`
        // is an approximation, so the fixture is sized to exceed the target under any plausible
        // ruler rather than just barely.
        let count = jack_dynmem::DEFAULT_RESIDENT_KEEP_RECENT * 6;
        let mut messages = Vec::new();
        for i in 0..count {
            messages.push(Message {
                role: jack_provider::Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: format!("call-{i}"),
                    content: serde_json::Value::String(body.clone()),
                    tool_use_result: None,
                    is_error: false,
                }],
                is_meta: false,
                origin: Origin::ToolRound,
            });
        }
        let keep_from = messages
            .len()
            .saturating_sub(jack_dynmem::DEFAULT_RESIDENT_KEEP_RECENT);

        // Stated rather than assumed: if the fixture stops being large enough for the pinned target,
        // this fails here with a clear reason instead of surfacing as a confusing rung-1 assertion.
        let tokens_before = total_tokens(&messages);
        assert!(
            tokens_before > target,
            "the fixture must exceed the target ({target}), got {tokens_before} — enlarge it"
        );

        let (out, shed) =
            narrow(&messages, Some(target), Some(&dir), "test").expect("rung 2 sheds old results");

        assert_eq!(shed.spilled, 0, "nothing was over rung 1's spill head");
        assert!(
            shed.stubbed > 0,
            "rung 2 replaced at least one older result, got {}",
            shed.stubbed
        );
        assert_eq!(
            shed.ran(),
            vec![Rung::StubOlderResult],
            "the shed record reports exactly the rung that ran"
        );

        // The recent tail is untouched: rung 2 is "older results", not "any results".
        for (mi, message) in out.iter().enumerate().skip(keep_from) {
            let text = tool_result_text(&message.content[0]).expect("still a text result");
            assert_eq!(
                text, body,
                "message {mi} is inside the keep-recent pin and must not be stubbed"
            );
        }

        // Every stub names a file that exists and holds the original bytes verbatim — requirement 1
        // of §2's resolver contract ("return the original bytes verbatim", not a summary).
        let mut checked = 0;
        for message in out.iter().take(keep_from) {
            let text = tool_result_text(&message.content[0]).expect("still a text result");
            if !text.contains(crate::elide::ELIDED_TAG) {
                continue;
            }
            let path = text
                .split("the full text is at ")
                .nth(1)
                .and_then(|rest| rest.split(" (use Read on that path)").next())
                .expect("the stub names a path the model can read");
            let on_disk = std::fs::read_to_string(path).expect("the named path exists");
            assert_eq!(
                on_disk, body,
                "redeeming the path returns the original bytes verbatim"
            );
            checked += 1;
        }
        assert_eq!(
            checked, shed.stubbed,
            "every stub the record claims is redeemable — none is decoration"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #548 gate 5: the failure is Jack's own voice — it names the number and an action, and it
    /// neither echoes the provider's wording nor reads as a bare `error:`.
    #[test]
    fn the_refusal_names_the_number_and_an_action_without_the_providers_wording() {
        let g = gap(
            210_000,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens,
            },
        )
        .expect("over the limit");
        let msg = refusal(Some(&g), None);

        assert!(msg.contains("200000"), "names the stated limit: {msg}");
        assert!(msg.contains("210000"), "names Jack's size: {msg}");
        assert!(msg.contains("10000"), "names the shortfall: {msg}");
        assert!(
            msg.to_lowercase().contains("new conversation"),
            "names an action: {msg}"
        );
        let lower = msg.to_lowercase();
        assert!(
            !lower.starts_with("error:"),
            "not a bare provider error: {msg}"
        );
        assert!(!lower.contains("panic"), "must not panic: {msg}");
        assert!(
            !lower.contains("prompt is too long") && !lower.contains("request too large"),
            "must not surface the provider's wording: {msg}"
        );
        // Built from parts so this test's own literal holds no contiguous host string for the
        // published-text gates to match.
        let banned_host = concat!("api.an", "thropic.com");
        assert!(
            !msg.contains(banned_host),
            "must not name the blocked host: {msg}"
        );
    }

    /// The unparsed case must read as a **different** operator problem from "narrowed and still
    /// too large" — §2 requires the distinction, because only one of them is Jack's to fix.
    #[test]
    fn the_unparsed_refusal_is_distinct_from_a_sized_failure() {
        let unparsed = refusal(None, None);
        assert!(unparsed.contains("did not state a limit"), "{unparsed}");
        assert!(
            unparsed.contains("did not guess a limit"),
            "says it did not fabricate one: {unparsed}"
        );

        let g = gap(
            210_000,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens,
            },
        )
        .expect("over the limit");
        let sized = refusal(Some(&g), None);
        assert_ne!(unparsed, sized, "the two problems must not share a message");
    }

    /// A shed report names what was removed, so the operator can see what the model lost.
    #[test]
    fn a_shed_refusal_names_what_was_removed() {
        let g = gap(
            210_000,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens,
            },
        )
        .expect("over the limit");
        let shed = Shed {
            spilled: 3,
            stubbed: 0,
            tokens_before: 210_000,
            tokens_after: 120_000,
        };
        let msg = refusal(Some(&g), Some(&shed));
        assert!(msg.contains('3'), "names how many results: {msg}");
        assert!(msg.contains("210000"), "names the size before: {msg}");
        assert!(msg.contains("120000"), "names the size after: {msg}");
    }

    /// §3/§4: the shed record may claim **only** the rungs that ran, and a refusal built from it
    /// must say which rungs were unavailable rather than letting the operator assume four.
    ///
    /// This is the gate against the failure mode spec §8 names: a ladder reported as complete when
    /// its rungs have no implementation behind them. `ran()` is derived from the counts, so a rung
    /// cannot be claimed unless a pass actually replaced something through it — and rungs 3-4, which
    /// have no mechanism in the tree, can never appear in that list.
    #[test]
    fn the_shed_record_claims_only_the_rungs_that_ran_and_names_the_ones_that_did_not() {
        // Rung 1 only: rung 2 did not need to run because the target was met.
        let spill_only = Shed {
            spilled: 2,
            stubbed: 0,
            tokens_before: 210_000,
            tokens_after: 120_000,
        };
        assert_eq!(
            spill_only.ran(),
            vec![Rung::SpillToolResult],
            "only the rung that replaced something may be reported as run"
        );

        // Both rungs: a pass that spilled and then still needed to stub.
        let both = Shed {
            spilled: 1,
            stubbed: 3,
            tokens_before: 210_000,
            tokens_after: 120_000,
        };
        assert_eq!(
            both.ran(),
            vec![Rung::SpillToolResult, Rung::StubOlderResult],
            "a pass that used both rungs reports both, in ladder order"
        );
        assert_eq!(both.total(), 4, "the total counts every replaced result");

        // Every skipped rung must carry a reason — an empty string would be the comment-shaped
        // claim this type exists to prevent.
        for (rung, why) in both.skipped() {
            assert!(
                !why.trim().is_empty(),
                "rung {rung:?} must say why it did not run"
            );
        }
        // And no rung may appear in BOTH lists: "ran" and "skipped" are exclusive.
        for (skipped, _) in both.skipped() {
            assert!(
                !both.ran().contains(skipped),
                "rung {skipped:?} cannot both have run and have been skipped"
            );
        }
        // Rungs 3-4 are the only ones that may be reported absent now that 1 and 2 ship.
        assert_eq!(
            both.skipped().len(),
            2,
            "only the image budget and the memory preflight may be reported absent"
        );

        let g = gap(
            210_000,
            StatedLimit {
                amount: 200_000,
                unit: Unit::Tokens,
            },
        )
        .expect("over the limit");
        let msg = refusal(Some(&g), Some(&both));
        assert!(
            msg.contains("4"),
            "the refusal names how many results were replaced: {msg}"
        );
        assert!(
            msg.contains("not available"),
            "the refusal tells the operator the ladder was partial: {msg}"
        );
        assert!(
            msg.contains("no image/paste budget"),
            "it names rung 3's absence: {msg}"
        );
        assert!(
            msg.contains("fixed-overhead preflight"),
            "it names rung 4's absence, and says why rather than inventing one: {msg}"
        );
        // The two rungs that DO ship must never be named as unavailable.
        assert!(
            !msg.contains("no shipped tool resolves an id"),
            "rung 2 now has a resolver, so it must not be reported absent: {msg}"
        );
        // The wording rules of §4 still hold for the longer message.
        let lower = msg.to_lowercase();
        assert!(
            !lower.starts_with("error:"),
            "never a bare provider error: {msg}"
        );
        assert!(!lower.contains("panic"), "never a panic: {msg}");
    }

    /// The one shape of stub this module must never emit: a handle that resolves to nothing.
    ///
    /// `recall-by-id-handle.md` §2 measures that no shipped tool takes an id and returns stored
    /// content, so a stub naming a handle would be decoration — and its absence is assertable
    /// statically, which is why this gate is here rather than waiting on a live turn.
    #[test]
    fn no_handle_shaped_stub_is_emitted_at_this_head() {
        let dir = std::env::temp_dir().join(format!("jack-548-nostub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let big = "HEAD\n".to_string() + &"x".repeat(200 * 1024);
        let messages = vec![Message {
            role: jack_provider::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call-1".to_string(),
                content: serde_json::Value::String(big),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::ToolRound,
        }];

        let (out, _) = narrow(&messages, Some(1_000), Some(&dir), "test")
            .expect("the ladder sheds the result");
        let text = tool_result_text(&out[0].content[0]).expect("still a text result");

        // The replacement is a PATH the model can open, never an id it would have to cite.
        assert!(
            text.contains("use Read on that path"),
            "the survivor must be readable, naming a real file: {text}"
        );
        assert!(
            !text.to_lowercase().contains("handle"),
            "no handle may be announced while no resolver exists: {text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
