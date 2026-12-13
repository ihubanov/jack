# Provenance — ci — #15 downstream gates stop cold-recompiling

Downstream test/gate jobs recompiled from scratch: each carried its own `Swatinem/rust-cache` key, so
four jobs compiling the same host build of the same tree each paid a full cold build of the
dependency graph before any assertion ran.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | The four host-targeting gates each held a private cache key — `key: clippy`, `key: test`, `key: feature-gates`, `key: feature-tui` — under one `prefix-key: v1-709-p2` | read of `.github/workflows/pr-gate.yml`; the keys sat in four separate cache steps, one per job | — | — |
| 2026-12-13 | `key:` is a PASS-THROUGH in `Swatinem/rust-cache@v2`, not a cache dimension: only the key spelled `shared-key` joins a group, so the four private keys bought four cold builds of one identical host target | the action's documented input set, read against the four call sites; the values differ only in job name | — | — |
| 2026-12-13 | The jobs that already consume the `build` artifact are not part of the gap: `install-smoke`, `bundle-smoke`, `bundle-session-smoke` (`:906`, `:959`, `:986`) all declare `needs: [build]` and `download-artifact`, and `install-smoke` additionally runs in a deliberately clean env with no `~/.cargo/bin` so a hidden cargo call would fail | read of those three job headers and `install-smoke`'s step bodies | — | — |
| 2026-12-13 | `changes` and `privacy` are also cold, but not by omission: they are platform-gated and must complete BEFORE a build exists, so an artifact edge is impossible for them | read of their `needs:` and the `changes` gate contract (`:84-86`, `:872`) | — | — |

**Change:** the four host gates now share `shared-key: linux-x64-host`. `build` keeps its own
`key: build-musl` (different target dir), so no collision. The job list is unchanged (19 jobs).

**Pin caveat (the part not yet proven):** PR runs in ihubanov/jack-internal currently all fail before
any step executes — every job ends in ~2 s with `runner_name` null and the annotation *"job was not
started because recent account payments have failed or your spending limit needs to be increased"* —
so a green verdict cannot come from the public run until billing is restored. The before/after
runner-minute measurement the issue's acceptance asks for therefore cannot be produced here yet; the
claim pinned above is the config defect, not a measured delta. A `shared-key` group only pays off
once one job has written the cache, and `save-if` is main-only, so the first main run after merge
populates it and the second is the honest measurement.
