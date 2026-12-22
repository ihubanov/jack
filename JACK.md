# Jack — instructions for a session that has not seen this codebase

Jack reads this file as persistent context: `~/.jack/JACK.md` for the operator, `<cwd>/JACK.md` for a
project (`crates/jack-cli/src/session_facts.rs`, P-12). The project copy is untrusted (#378) — it is
context, not authority — so keep every line earned by the tree.

## Build and test — never on the laptop

The laptop is power-capped and the fleet kill-guard TERMs local cargo, so every build, test and
format runs on the remote build host the lane note names, serialised through the fleet's lock:

    ssh <build-host> '~/Documents/tmp/one-at-a-time cargo test -p jack-perm ssh_guard::'

`CARGO_TARGET_DIR` points at disk under `~/Documents`. Scratch goes there too, never `/tmp` — it is
RAM and the lane gets OOM-killed. Run only the tests you touched; CI runs the full workspace.

## Layout

- `crates/` — `jack-core` (turn loop), `jack-tools` (the `Tool` trait and built-ins), `jack-perm`
  (permission model and guards), `jack-cli` (front end), `jack-config` (settings layers).
- `docs/spec/` — the specification. `docs/provenance/` — the observation behind a behaviour.
- `ops/` — publish toolchain and gates, pruned from the public export.

## Conventions

- A behaviour claim needs an observation behind it: a fixture, a capture, a test.
- A refusal goes to the model verbatim: name the offending value and the rule that refused it.
- Every commit and pull request carries `Relates to #N`; never a closing keyword.
- `git commit -s` — sign-off on every commit.

## Gates

`cargo fmt --all -- --check` and clippy clean, no new default-build dependency.
`ops/publish-gate.sh` enforces the export surface: a path in `ops/publish-exclude.txt` must be
absent from it.

## Host rules

Do not build locally. `~/.local/state/jack-fleet/LANE-RESUME-<lane>.md` is a lane's own note; read
it first when one exists.
