# Provenance — core — #383(b) "do this one yourself" names Jack; the phrase table missed the `one`

**Provenance class: `own design` (no reference source).** The claim is about Jack's own
dispatch guard, so there is no reference capture to cite. Every cite below is written
`path:line @ dcb15938` — the fix commit on this MR's branch, based on `main` at `62ddd895`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **An explicit "do this one yourself" instruction now beats auto-dispatch; before it could not, by construction.** `explicit_self_doing` (`crates/jack-core/src/dispatch.rs:466 @ dcb15938`) matched the plain demonstratives only — `"do this yourself"`, `"do it yourself"` and the handle/implement/fix/take/work-on family (`:469`–`:480`), plus the bare `you do it`/`you handle it`/… forms (`:485`–`:489`). Neither table contains the inserted `one`, so the operator's live wording **"Do this one yourself, no workers"** (`f1b2e1dd`, lane J2, 14:45Z) matched **no phrase at all** and the guard returned `false`; the turn dispatched with the harness directive in place. The same sentence also missed the soft matcher `do_it_here` (`:435`–`:450`), whose stay-local list has `no subagents`/`no teammates`/`without a team` but **not** `no workers` — so the clause bought neither the hard override nor a judge call. This change adds the demonstrative `one` forms for do/handle/implement/fix to both tables (`:484`–`:491`, `:503`–`:510`); the existing `NOT_AN_ORDER` clause/3-word veto still turns the question forms off. | Measured by replaying the two tables and the same clause + 3-word veto window in python over both trees (no Rust compile on this host): at `62ddd895` all three positive wordings miss; at `dcb15938` they hit and the five question/plain-work controls stay `false`. Pinned in-crate by `the_live_do_this_one_yourself_turn_no_longer_dispatches` (`:959`), which asserts the exact live sentence yields `DispatchReason::SelfDoing` in `DispatchMode::Always`, and by the additions to `explicit_self_doing_is_narrow` (`:947`–`:955`) — `"can you do this one for me"` and `"could you fix this one yourself"` must still hand off. The behavioural arms run in CI only. | — | none — Jack's own turn loop, no reference behavior reproduced |

**Scope, stated as a limit.** This closes only the phrase-coverage half of #383(b); it does not
close #383, which stays open on (3) — a finished sub-agent report surviving a restart. The soft
matcher gap is **reported, not fixed** in this MR: `do_it_here` still misses both
"do this one yourself" and "no workers", a separate one-line slice. The guard remains a phrase
list, so a wording outside these forms (e.g. "handle the whole thing yourself") still misses; the
tables are deliberately explicit and each entry is reviewable against the veto rules.
