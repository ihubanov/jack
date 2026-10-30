# Provenance — core — #383 the SINGULAR "no worker" reaches the soft matcher

**Provenance class: `own design` (no reference source).** The claim is about Jack's own dispatch
guard, so there is no reference capture to cite. Every cite below is written
`path:line @ 816c1cbd` — the fix commit on this MR's branch, rebased onto `main` at `8558f915`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A turn worded "no worker should be spawned" now buys one judge call; before it armed with no classification at all.** The PLURAL is already on `main` (`#409`, `"no workers"` at `crates/jack-core/src/dispatch.rs:449`); what this branch adds is the SINGULAR entry `"no worker"` (`:454`). It is needed because the match is `lower.contains(phrase)` (`:469`): "no worker should be spawned" contains no "no workers", so `#409`'s needle misses it. Neither form is caught earlier — `asks_for_team` (`:406`) gates on a `WORDS` list (`:407`–`:422`) carrying `team`, `swarm`, `delegate`, `teammate`, `subagent` and inflections but **not** `worker`/`workers`, so the turn clears `:282`; it carries no reflexive, so `explicit_self_doing` (`:483`) at `:288` does not fire either. It reaches the soft `do_it_here` matcher at `:297` (the only `decide` site that consults it, inside `DispatchMode::Always`); with no entry it matched nothing and `Always` armed directly at `:310`. With the entry the turn falls through to `ask_judge` (`:300`–`:306`): a sub-bar score skips with `JudgeNo` (`:302`), a null verdict arms with `JudgeUnavailable` (`:306`). | Measured by replaying `asks_for_team`'s `WORDS` and `do_it_here`'s `PHRASES` in python over both trees (no Rust compile on this host): `"no worker should be spawned, fix the flaky pty test"` misses `do_it_here` on the pre-fix tree and hits it after, while `"no workers, fix the flaky pty test"` (34 chars, above `MIN_REQUEST_CHARS = 25` at `:29`) hits on both — the plural half is `#409`'s and is not re-claimed here. Pinned in-crate by `singular_no_worker_is_a_do_it_here_phrase` (`:964`), which asserts the **`Always` arm** — the one site that consults the matcher, so a `Judged` assertion could not fail — with `FakeJudge(Some(0.1))` → `!dispatch`/`JudgeNo` and `FakeJudge(None)` → `dispatch`/`JudgeUnavailable` (the pre-change arm was `Always`, so the reason word, not `dispatch`, is the discriminator). The negative control asserts on `do_it_here()` directly, because `"the workers reported back"` is exactly `MIN_REQUEST_CHARS` and through `decide` would sit on the `Short` boundary. The behavioural arms run in CI only. | — | none — Jack's own turn loop, no reference behavior reproduced |

**Scope, stated as a limit.** This is the soft-matcher half only. `do_it_here` is a soft signal:
a false positive buys one judge call and never outranks the harness, which is why `"no worker"`
belongs in this table and not in the hard `explicit_self_doing` family. The plural case and its
assertions belong to `#409` (see `soft_matcher_covers_the_one_insertion_and_no_workers` at
`:944`); this branch adds the singular and does not restate `#409`'s witness. #383 stays open on
(3) — a finished sub-agent report surviving a restart; expectation (3) is untouched by this MR.
The table remains a phrase list, so wording outside these forms (e.g. "don't rope anyone else
in") still buys no judge call; each entry stays reviewable against the veto rules.
