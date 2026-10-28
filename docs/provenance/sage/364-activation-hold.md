# Provenance — sage — #364 first-time setup: hold the node to app-v24 and report it by height

**Reproduced** in the issue: on the Mac mini (macOS bundle, main `2e43bb9`), a fresh home used only
through short `jack -p` turns ended each turn in seconds, the chain sat at height 8 after three
turns, and the store held 0 memories — every `remember_fact` was staged and then dropped with no
message saying why. Not macOS-specific: the teardown rule is the attacher lease (#218), which stops
the node when the last `-p` turn exits.

**Root cause, read from the pinned node's own source** (`sage-version.lock`: `v11.23.23`,
`96c29752…`): a first-party companion is admitted only once app-v24 is active
(`cmd/sage-gui/vendored_appv24_readiness.go:9`, wired at `cmd/sage-gui/node.go:938`); the upgrade
plan's activation height is `propose + 200` (`internal/abci/app.go`, `defaultUpgradeDelayBlocks`),
and a quiescent chain only advances because the in-process pending-plan pump heartbeats one block
every 5 s (`cmd/sage-gui/upgrade_pump.go`, `defaultPumpInterval`) — so the climb needs the node
RUNNING, which a short `-p` turn never allows. Before activation the node rejects a companion write
at execution (`internal/abci/appv24_memory_lifecycle.go:152`), and the old grace fence was a
15-minute wall clock that died with the sentinel the teardown removed.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **The observed state is the node's `/ready`, not a clock.** Jack reads two routes the pinned node serves: `GET /ready` on the REST listener (unauthenticated — `api/rest/server.go:731`, allowlist `api/rest/middleware/auth.go:88`), whose `vendored_agent.state` is `waiting_for_app_v24` until activation and `ready` after; and `GET /status` on the CometBFT RPC listener for `result.sync_info.latest_block_height` (a string). Both are read from the pinned source, not invented; the unit shapes are pinned by `sage_node::tests::parse_ready_reads_the_pinned_nodes_vendored_states` and `parse_height_reads_the_cometbft_status_shape`. | Read at `96c29752…` (the pin in `sage-version.lock`): `cmd/sage-gui/vendored_appv24_readiness.go`, `cmd/sage-gui/node.go:900-970`, `internal/metrics/health.go:279-400`, `internal/abci/appv24_memory_lifecycle.go:23-152`; graded locally by the two unit tests above and a real socket round-trip in `http_get_json_reads_a_loopback_json_body` | — | — (unit) |
| 2026-10-28 | **The last attacher no longer stops a node that is still in first-time setup.** `detach_on_exit` drops this process's claim and rewrites `attachers` to `[]`, keeping the node and sentinel alive; the node's own pending-plan pump reaches activation with no client attached. Normal teardown resumes as soon as the node reports the companion admitted. The hold is bounded by `SETUP_CAP_SECS` (30 min; the measured climb is ~200 blocks at 5 s ≈ 17 min), pinned by `sage_node::tests::the_first_setup_window_is_bounded_and_names_the_wait`. | Read at `96c29752…`: `cmd/sage-gui/upgrade_pump.go:33-37`, `internal/abci/app.go` (`defaultUpgradeDelayBlocks = 200`); the hold predicate is ONE function (`first_setup_pending`) shared by the message and the teardown so they cannot disagree | — | — (unit) |
| 2026-10-28 | **A not-yet-active turn says so with the real height, and a dropped fact is never silent.** `-p` and the TUI print `SAGE first-time setup: block N` before the turn; `remember_fact`'s note says the fact will NOT be queued; a turn-end commit failure carries the node's reason and the live height, and `-p` prints the receipt to stderr (`HookTurnObserver::notice`). | Implemented in `crates/jack-cli/src/{sage_node,sage,turn,interactive}.rs` and `crates/jack-core/src/{hooks,agent}.rs`; the wording assertion is `the_first_setup_window_is_bounded_and_names_the_wait` ("NOT stored" must be present) | — | — (unit) |
| 2026-10-28 | **NOT measured here:** the end-to-end acceptance — a fresh home, a sequence of short `-p` turns, and a remembered fact stored and recalled after ~17 min of node time — needs a real node run for that long. It is a CI acceptance row, not a unit test; this fragment claims only the state parsing, the hold predicate and the message/teardown coupling. | Declared gap; the acceptance row is proposed to the architect | — | — |
