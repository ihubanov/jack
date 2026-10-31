# Provenance — core — #364 the last attacher holds the node until its voter drains

**Provenance class: `measured` (the target is Jack's own node lifecycle; no reference CLI is
involved).** The claim is about Jack's teardown, and every number below is the node's own output or
the bundle's own bytes, never an inference from a comment. Cites are `path:line @ 679c1ec9` — the
fix commit on this MR's branch, based on `main` at `963e83ac`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-31 | **The last attacher leaves the node running while the node's OWN voter reports a proposed backlog, so the memory a turn just stored can be voted through.** Job 141023 (pipeline 7953) reached `vendored_agent.state=ready` at block 208, committed the fact (`turn_end: {"committed": 1, "status": "ok"}`), and 62 s later its own SQLite showed `row=(…, 'proposed', …)` with `votes=(0, '')` and `memories_fts` already containing the phrase — a record present, indexed and still invisible to recall's `status='committed'` filter. The cause is Jack's lifetime, not the node's: `first_setup_pending` ends the setup hold the moment the node reports ready (`crates/jack-cli/src/sage_node.rs:1457 @ 679c1ec9`), so the storing process was the last attacher and stopped the node; the node's auto-voter polls every 2 s (`internal/voter/voter.go`, `PollInterval`) and never got a live chain to vote in. The teardown now also holds while `pending_votes` (`crates/jack-cli/src/sage_node.rs:852 @ 679c1ec9`) reads `running && checked && pending_proposed > 0` from `/ready`'s `voter` block, bounded by `VOTE_HOLD_CAP_SECS` (`:625 @ 679c1ec9`) from the FIRST hold so a backlog that can never drain cannot pin the node's ports. `pending_proposed` and `checked` are the bundled binary's own fields — `strings` on the vendored `sage-gui v11.23.23` finds `pending_proposed`, `oldest_proposed_age_seconds` and `last_vote_unix`, so this is not a missing-voter build. **Measured from the job trace and the bundled binary's bytes; this host never compiles.** | `the_vote_hold_requires_a_running_ticked_voter_with_a_backlog` (`crates/jack-cli/src/sage_node.rs:2450 @ 679c1ec9`) and `the_vote_hold_is_bounded_from_the_first_hold` (`:2471 @ 679c1ec9`): every failing conjunct (no block, voter not running, zero pending, an unticked block) must fall back to the ordinary stop, so a config-disabled voter cannot hold a node open; the cap is red on the day the first hold ages past it. `the_voter_block_is_read_from_ready_and_never_invented` (`:2411 @ 679c1ec9`) pins the block to the pinned node's own `VoterStatus` JSON and makes a body WITHOUT the block read as UNOBSERVABLE, never as "voter idle". | `docs/spec/core/fresh-node.md` | — |

**Scope, stated as a limit — the inference this line used to invite.** Job 141023's
`node.ready: status=none voter=absent` was read as "the fresh node's auto-voter is absent". It is
not: `/ready` always carries a `voter` object when anything answers (`internal/metrics/health.go`,
`voterStatus()`), and the probe got no answer at all — the node was not running at that instant,
because the recall process before it had already torn it down. The gate now prints
`node.ready: UNOBSERVABLE — no /ready answer (the node was not running; says NOTHING about its
voter)` in exactly that case (`ops/fresh-node-activation-gate.sh:813 @ 679c1ec9`), keyed on the new
`answered` field (`:118 @ 679c1ec9`), so the wrong diagnosis cannot be re-derived from the line.

**Not claimed.** This does not prove the gate goes green: the vote needs the chain to include its
tx, and the recall bound is the gate's own 60 s. It removes the lifetime the job measured.
