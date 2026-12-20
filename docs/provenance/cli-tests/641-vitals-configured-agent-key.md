# #641: vitals never published the SAGE agent key on the Configured node arm

## Observed

`jack vitals` reported `node-reachable` and `recall-path` FAIL with
`node configured but unusable: SAGE configuration error: no SAGE agent key: set SAGE_AGENT_KEY to
the 32-byte Ed25519 seed file` in any shell that exported `JACK_SAGE_URL` (the local managed node,
e.g. `http://127.0.0.1:39205`) and did not export `SAGE_AGENT_KEY`.

The key was present on disk at `<sage home>/agents/jack/agent.key` (32 bytes, mode 0600), and the
lanes' recall worked — so this was a vitals probe bug, not a missing key.

Cause, in `crates/jack-cli/src/vitals.rs`:

* `node_target` resolves the `Configured` arm whenever `JACK_SAGE_URL` is set, and `Managed` only
  for the locally managed node config.
* `transport_for` called `publish_managed_agent_key(home)` **only** inside
  `if let NodeTarget::Managed { home, .. } = target`, so the `Configured` arm never filled
  `SAGE_AGENT_KEY` from the companion key.
* `read_agent_seed` (`crates/jack-sage/src/wire.rs`) reads only `SAGE_AGENT_KEY` — no key-location
  guessing — and fails with "no SAGE agent key".

Measured on one machine: `jack vitals --json` with the ambient env (JACK_SAGE_URL set,
SAGE_AGENT_KEY unset) → "no SAGE agent key" FAIL; with `JACK_SAGE_URL` unset the `Managed` arm
published the key and the probe reached the node; with `SAGE_AGENT_KEY` set to the key path the key
was accepted. The env alone, not the key, decided the outcome.

## Fix

`transport_for` now publishes the companion key for the `Configured` arm too, resolving the same
sage home from the config home, and still respects an already-set `SAGE_AGENT_KEY`.

## Verified

CI on the PR (`crates/jack-cli/tests/vitals.rs`): a new integration test seeds the companion key,
exports `JACK_SAGE_URL` at a stub node with `SAGE_AGENT_KEY` cleared, and asserts `node-reachable`
PASS — RED before the fix (the Configured arm left `SAGE_AGENT_KEY` unset) and GREEN after.
