# Provenance — sage — #104 a session that finds its node gone starts one

**The observation.** #920 (see `920-node-outlives-spawner.md`) removed the *teardown* half of this
issue — a node is no longer stopped while sessions are attached — and added the respawn half to
`try_reattach`. But the respawn arm had **no test**: `node_reattach_733.rs` covered only the two
adopt-side arms, so the line that actually starts a node could have been deleted with every test
still green.

The gap was visible in the file's own shape. Both existing arms let the test spawn the stand-in
(`start_node` passes the port as `argv[1]`) and then hand the session an address through
`JACK_SAGE_URL`. A respawned node is spawned by the **product**, which passes `serve` and puts the
port in `REST_ADDR` and the data root in `SAGE_HOME` — none of which the argv-driven stub reads, so
neither existing arm could reach the arm.

Established on the Jetson, from `origin/main` (no local build):

- Before the new arm, `cargo test -p jack-cli --features live-transport --test node_reattach_733`
  ran **two** bin-level tests, both adoption-only.
- The respawn arm is reached not by `JACK_SAGE_URL` but by `ensure()`
  (`crates/jack-cli/src/sage.rs:2087`), which is `cfg!(test)`-disabled, so only a bin-level test can
  drive it; `attach_plan` (`sage_node.rs:2842`) sends a dead recorded pid to `Respawn { stale: None }`
  and then to the start path.

**What the new arm does.** `a_lost_node_is_respawned_by_the_session_that_finds_it_gone` points
`JACK_SAGE_BIN` at a stand-in that binds from `REST_ADDR` and answers `sage-gui version` (a stand-in
that answered only `serve` hangs the start path — the #695 lesson already recorded in the sibling
harness). It also writes the 32-byte `agent.key` the live transport requires, which the existing
arms did not need. The killed node's sentinel is deliberately left in place with its dead pid, so
the ownership re-probe answers `None` rather than adopting something, and the assertion set is
three-deep in the order that makes each one mean anything: the `started a new one at http://` line
names an address; the respawned node's **own** request log shows it was asked to recall; and the
model request carries that node's distinct content, so the wire really moved onto it rather than the
test inferring the outcome from a string.

**The evidence.** On the Jetson, `cargo test -p jack-cli --features live-transport --test
node_reattach_733` → `test result: ok. 5 passed; 0 failed` (the new arm plus both pre-existing
adoption arms and the two `common` guards), `rustfmt --edition 2021 --check` clean. The first draft
of the arm **failed for the right reason** — the feature worked and round 1 already returned the
respawned node's memory, while the marker assertion compared the long constant against the
stand-in's short default — which is what showed the arm was driving the real path rather than a
formality.

**Not changed.** The lease/attacher logic, `try_reattach`'s backoff and its `ensure()` fallback, and
the `#603` watchdog are untouched; this adds coverage only.
