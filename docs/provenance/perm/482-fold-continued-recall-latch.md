# Provenance — perm / a CONTINUED fold re-sent the recalled prefix without latching its named paths (#482)

**Jack's own design, not a reference observation.** The defect and the fix are both in Jack's own fold
latch; there is no reference counterpart.

## Where it went wrong, from the code

The #469 recall latch (`Agent::note_untrusted_recall`) sits in the arm of `request_messages` that
**builds** a stable prefix — the `else` arm of
`let (prefix, counts, prefix_ids) = if cached && !refold { … } else { … }`
(`crates/jack-core/src/agent.rs`). A CONTINUED fold — `cached == true && plan.engage == false` — takes
the first arm and returns `(None, None, None)`: no recall is rebuilt, the cached prefix is re-sent
verbatim, and nothing latches the paths that prefix names.

Two facts make that reachable across a turn boundary:

1. `fold_history` returns `FoldOutcome::Continued { prefix: chosen, … }` where `chosen` is
   `cache.stable_prefix(thread)` — the byte-identical prefix built on an earlier turn, which can carry
   a `<recalled-memory>` block.
2. `fold_cache` is an `Agent` field (`Mutex<jack_dynmem::FoldCache<Message>>`) keyed by `ThreadKey`
   and is **not** cleared on a turn boundary, while `run_with_inner` resets the per-turn
   `untrusted_origin` to the inherited value (`None` on an operator turn). The anchor `(cut,
   history_len)` still satisfies `len <= n && cut <= n` on the next turn's longer history, so the
   continued arm is taken and the planted path survives the reset.

## The fix

- A new `Agent` field beside `fold_cache` records, per `ThreadKey`, the RAW untrusted text the cached
  prefix was built from (`prefix_recall_latch`).
- It is rewritten exactly where the prefix is built or replaced (the `else` arm beside
  `note_untrusted_recall`, and therefore the `refold` arm that replaces the cached prefix), and
  removed when the freshly recalled items name no path.
- The continued arm calls `relatch_prefix_recall(thread, &latest_user_task(messages))` before
  returning `(None, None, None)`.
- The #575 shape-1 subtraction (`UntrustedText::without_paths_named_by(operator_brief)`) is applied
  to the re-latched text against THIS turn's operator brief, through the same
  `recall_untrusted_text` helper the build arm uses, so a continued fold latches exactly what a
  refold would have latched for the same brief. Only the raw named paths are stored.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **RED — a CONTINUED (cached, non-refold) fold re-sent a `<recalled-memory>` prefix naming a path while latching no untrusted-recall origin, so a tool call on that path was allowed (#482, high).** Turn 1 folds on a recall naming `/etc/hosts` and caches the prefix; turn 2 is a fresh turn (the per-turn origin latch resets) whose first request takes the continued arm and re-sends the cached prefix byte-for-byte (`prefix2 == prefix1`), then issues `read_file` on `/etc/hosts`. `jack_perm::peer_origin::refusal` returned `None`. The positive control (`the_same_call_is_refused_when_the_recall_origin_is_installed`) installs the origin directly and asserts the same guard DOES refuse, so a `None` in the gate is a missing latch and not a guard that cannot fire in this fixture. | **Measured on the Jetson (`jetson-agx-orin`), worktree `482-fold-recall-latch` at `origin/main` 40c064338, `cargo test -p jack-core --test fold_continued_recall_latch_482 -- --test-threads=1 --nocapture` = rc 101, `test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s`.** Witness line: `WITNESS #482 continued_prefix_carries_recall=true tool=read_file path=/etc/hosts refusal=None`. Panic: `RED #482: the continued (cached, non-refold) request re-sent a recall naming /etc/hosts but latched no untrusted-recall origin for the turn, so the tool call on that path was NOT denied.` `the_same_call_is_refused_when_the_recall_origin_is_installed ... ok` (the positive control passed RED). | `docs/spec/perm/permission-model.md` §3 | `crates/jack-core/tests/fold_continued_recall_latch_482.rs` |
| 2026-12-19 | **GREEN — the continued arm now re-latches what the cached prefix names.** `relatch_prefix_recall` reads the stored raw named paths for the thread, applies the #575 shape-1 subtraction against this turn's `latest_user_task(messages)`, and calls `note_untrusted(TurnOrigin::UntrustedRecall, text)`. The build arm records the raw named paths beside the existing `note_untrusted_recall` call and removes the entry when the recalled set names nothing; the #575 subtraction is spelled once (`recall_untrusted_text`) so the build arm and the continued arm cannot disagree. A continued fold now latches exactly what a refold would have latched for the same brief. | **Measured on the Jetson (`jetson-agx-orin`), same worktree, fix in place.** `cargo test -p jack-core --test fold_continued_recall_latch_482 -- --test-threads=1` = rc 0, `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s`, witness `WITNESS #482 continued_prefix_carries_recall=true tool=read_file path=/etc/hosts refusal=Some("Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot authorise touching \`/etc/hosts\` (the untrusted input named this path). Ask the operator to confirm.")`; `cargo test -p jack-core --lib -- recall_origin_latch_469 --test-threads=1` = rc 0, `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 1983 filtered out`; `cargo clippy --all-targets -p jack-core -- -D warnings` rc 0 (only the pre-existing `jack-graph` unused-workspace-dependency and version-tag warnings); `cargo fmt --all -- --check` rc 0. Re-run of all three on the formatted final tree: gate test `test result: ok. 2 passed; 0 failed`, clippy rc 0, fmt rc 0. | `docs/spec/perm/permission-model.md` §3 | `crates/jack-core/tests/fold_continued_recall_latch_482.rs` |
