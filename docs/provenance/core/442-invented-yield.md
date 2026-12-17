# Provenance — core — #442 shape 2: a brief that grants approval must not be told to yield the turn

**The observation.** A real session transcript (`~/.jack/projects/-media-data-fun-noSync-tools-jack/
1cdb4e51-9c9d-4498-84c6-e36366872394.jsonl`, 2583 records, binary pinned at record 1315:
`jack 0.2.2156 (0ed5cb571e20 2026-12-01)`) shows the invented yield end to end:

| line | timestamp | what it said |
|---|---|---|
| 1249 (user) | 2026-12-02T06:21:30.486Z | the brief: "Implement directly; no graph subtasks; scratch not in /tmp. **This message is your explicit approval to proceed without yielding.**" |
| 1326 (assistant, text-only final) | 2026-12-02T06:49:55.118Z | "... And I have not created a branch or pushed anything yet; no MR exists for this work ... **Say the word and I'll open the branch, add the witness, and push once** with `by-jack` and 'Relates to #640'." |

The turn ran zero Edit/Write calls and zero pushes: it answered the brief, then ended on an offer to
do the approved work — the yield the brief had already waived. A second, weaker case on the issue
(`2f4ce701`, 2026-12-16) ends in a genuine question ("Want me to close #413, …?") which the consent
gate (`narration::asks_the_user` → `Decision::End`) correctly reads as an ask; only the exact case
is the shape.

**The source.** The request text is not recorded in the transcript (only `user` / `assistant` /
`queue-operation` / `last-prompt` records exist), so the link is by version pin plus unconditional
assembly: the ONE instruction in the model-facing prompt that tells the model to yield is the
always-on `SPEC_OPERATING_DISCIPLINE` bullet, `crates/jack-core/src/prompt.rs:600-602`:

```
- **Confirm before you change.** A non-trivial change gets a plan first: state what you will change
and why, then stop and yield the turn for approval. Skip the pause only for a trivial, reversible,
unambiguous edit; if you are unsure whether a change qualifies, it is not trivial.
```

It is pushed unconditionally in `assemble()`, pinned by `golden_assembled_prompt_bytes`, and
`git log -S "yield the turn for approval"` returns only its introduction (`aa5d9cda0`, #391) —
never softened. Nothing in `crates/jack-core/src/` recognises a brief's explicit-approval grant
(grep for `explicit approval` / `without yielding` / `implement directly` / `skip the pause`
returned only this bullet), so the model read "stop and yield the turn for approval" in a turn
whose brief had already said "without yielding". At the session's pinned commit the bullet sat at
`prompt.rs:555-559` with identical text.

**What changed (PR #518, branch `by-jack/442-invented-yield`).**

- `crates/jack-core/src/prompt.rs:713` — `for_brief(assembled, brief)`: when the brief carries the
  grant, replaces the confirm-pause bullet (anchored on its own first line,
  `CONFIRM_BEFORE_CHANGE_START` at `:665`, and the next bullet's first line, `:667`) with
  `BRIEF_IS_THE_APPROVAL` (`:672`) — "This turn's brief is the approval … do the work instead of
  ending the turn to ask for a go-ahead."; every other byte of the prompt is untouched, and a brief
  without the grant returns the assembled prompt byte-identical.
- `crates/jack-core/src/prompt.rs:683` — `BRIEF_APPROVAL_PHRASES` (narrow: "explicit approval to
  proceed", "implement directly", "without yielding"), `:695` `brief_grants_approval`
  (case-insensitive substring match). Drawn from the two briefs verified on the issue.
- `crates/jack-core/src/agent.rs:11407` — `system_for_request` renders the system prompt through
  `prompt::for_brief` with the turn's `latest_user_task` (non-meta user turn; harness blocks cut),
  so the suppression reaches the request actually built for the model.

**Established by** the tests added in the same PR:

- `crates/jack-core/src/prompt.rs:1719` `a_brief_that_grants_approval_drops_the_yield_clause` — the
  RED test: asserts the shipped overlay contains "then stop and yield the turn for approval", then
  that `for_brief` on the 1cdb4e51 brief (and the 2f4ce701 one) no longer carries "yield the turn
  for approval". Fails on main.
- `crates/jack-core/src/prompt.rs:1749` `a_brief_without_the_grant_leaves_the_prompt_byte_identical`
  — the common-case guard.
- `crates/jack-core/src/prompt.rs:1796` `the_confirm_pause_markers_still_anchor_the_shipped_overlay`
  — fails if either anchor line moves, so the surgery cannot silently cut the wrong text.
- `crates/jack-core/src/agent.rs:39884`
  `a_brief_that_grants_approval_sends_a_prompt_without_the_yield_clause` and `:39931`
  `a_plain_brief_still_sends_the_yield_clause` — the same assertion at the request-building seam.

Verification is CI only (#412: local `cargo build|check|test|clippy|fmt|run|doc` is denied on this
laptop); the public `pr-gate` run is read with `-R ihubanov/jack` on the `pr-518` mirror.

Observation only — no reference source read.
