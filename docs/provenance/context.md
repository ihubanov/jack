# Provenance — context — H-02 token estimation + H-03 thresholds

**Derived from the harness specification, not from a running reference.** This is the *floor* of the
context pipeline (`crates/jack-context`), described in `docs/AGENTIC_HARNESS_SPEC.md` §5.1 and
§15.6 and pinned by no reference behaviour. The numbers are the spec's own; where the spec names a
quirk it is reproduced as specified and named here rather than silently corrected.

**Why this is load-bearing:** the incoming virtualization port is **fail-open** — on an empty recall
or any error it returns the full history untouched, so history is never dropped without a
replacement. Correct, and it must survive — but it means that **without a floor beneath it, a recall
miss hands the gateway a full growing transcript with no ceiling check and the turn dies at the
prompt limit**. This is that floor. The port's manifest lists `tokenCountWithEstimation` as a
vendor-interface import Jack must supply itself — that is H-02.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | **Token-estimation fallback (§15.6).** When the endpoint returns no `usage` and the count probe is unavailable, cost is estimated locally: default ~4 bytes/token (rounded **up**, conservative — it drives compaction timing), dense structured text ~2 bytes/token, images/documents a flat **2000** each (the constant deliberately matches the micro-compaction image cap). Structured blocks sum **per block**: text by length, tool calls by name + stringified input, tool results **recurse** into their content. The probe this stands in for returns `null` and never throws; this estimator is pure and never touches the network. | Implemented to `docs/AGENTIC_HARNESS_SPEC.md` §15.6; graded by hand-computed unit tests (`estimate::tests::*`, incl. a recursed tool result and an image block). No reference source read; no reference launch. | `docs/AGENTIC_HARNESS_SPEC.md` §15.6 | — (unit fixtures in the test module) |
| 2026-10-14 | **Token accounting and thresholds (§5.1).** Effective window = `context_window − min(model_max_output, SUMMARY_RESERVE(20_000))`, **clamped non-negative** (load-bearing: an unclamped negative makes the threshold trip forever). Auto-compaction threshold = `effective − 13_000`. Warning and error both `threshold − 20_000`; the buffers are **equal**, so the error band never fires independently — **reproduced, not fixed**. Hard blocking limit = `effective − 3_000`. Percent remaining = `round((threshold − usage)/threshold × 100)`, **floored at 0**. Window ceiling, threshold (as a % of the effective window), and blocking limit are each overridable. | Implemented to `docs/AGENTIC_HARNESS_SPEC.md` §5.1; graded by boundary tests at/one-below/one-above for every threshold, an explicit negative-clamp test, a test that the warning/error bands coincide, the percent floor, and the three overrides (`thresholds::tests::*`). | `docs/AGENTIC_HARNESS_SPEC.md` §5.1 | — (unit fixtures in the test module) |
| 2026-10-14 | **The hard-blocking refusal is Jack's own voice and names an action** (`Thresholds::blocking_refusal`). At or above the blocking limit Jack refuses the request — **not** a panic, **not** a silent truncation, **not** a bare provider error — and says what the user can do (`Start a new conversation to keep working`). This is the only thing between a user and an unexplained dead session once the fail-open virtualization is on. | Written deliberately and **gated**: `thresholds::tests::blocking_refusal_is_jacks_own_voice_and_names_an_action` asserts it names the limit and the number, names an action, does not panic, is not a bare `error:` string, and does not surface the provider's wording. | `docs/AGENTIC_HARNESS_SPEC.md` §5.1 | — (unit fixture in the test module) |

**Not reproduced / out of scope:** compaction itself (the four modes, §5.2–5.7), collapse, and
request virtualization — the port sits *on top of* this floor. There is **no call site**: this is the
ruler and the floor, not the thing that cuts.

