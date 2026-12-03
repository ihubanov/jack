# Changelog

Notable, **user-visible** changes to Jack. Newest first. Jack is `0.x`: the minor bump carries
user-visible change, the patch carries fixes, and a **tag** cuts the release
(`docs/release/versioning.md`).

This file starts at `0.2.0` rather than backfilling the ~947 commits behind it — a changelog
reconstructed after the fact is fiction; this one is written at the moment of change.

## Unreleased

### Changed

- **`JACK_MAX_OUTPUT_TOKENS` declares the output token cap (#680).** Jack's `max_tokens` used to
  be the fixed `32000` the pinned gateway capture records, which is right for that model and wrong
  for any model that needs more room to think or less room to spend. A deployment can now declare
  its own cap. Unset keeps `32000`, so nothing changes for a deployment that says nothing, and an
  empty, unparsable or zero value also keeps the default rather than quietly becoming zero. The
  value is the cap Jack sends on every request **and** the reservation its fold's engagement ruler
  is computed against, so the two can no longer disagree. One related fix: a cap declared above
  the retry ceiling (`64000`) is no longer *lowered* on the one cap retry — the ceiling bounds the
  raise, and retrying with less room than the call that just failed was never the intent.

  **The measured recommendation is `28672`.** On b2-control (1005 calls, 41 trials) the calls that
  produced usable output have a p99.9 of 24,622 tokens and a maximum of 27,188, so 28,672 leaves
  every productive call untouched — 0 of 1002 exceed it — while clipping the first call of each of
  the three runaways (0.30% of calls, 8.3% of all output tokens, each spending exactly 32,000 on
  hidden reasoning and returning no text) by 3,328 tokens. That is 9,984 tokens, 0.87% of corpus
  output: smaller than the runaways' share because each was retried, and every retry finished
  under the old cap (11,481 / 14,455 / 21,654), so a lower cap bounds the first call and cannot
  starve the retry.
- **A per-round thinking policy can switch hidden reasoning off on the rounds that cannot justify
  it (`JACK_THINK_POLICY=adaptive`, #680).** Unset, nothing changes. `adaptive` leaves the session's
  thinking mode alone on every round *except* a plain continuation — one that follows exactly one
  successful tool result and nothing else — where it sends `enable_thinking: false`. Reasoning stays
  on for the first round, after a user or meta message, after any failed tool call, and after a round
  that issued more than one call (a plan still unfolding). Over the 37 passing trials of
  `b2-control`, that OFF class is **69.1% of rounds and 70.2% of output tokens** — but that is a
  bound on exposure, not on savings: on the pinned gateway, thinking-off **relocates** tokens into
  visible text (a probe spent 0 reasoning and 2,768 completion tokens) rather than deleting them, so
  the saving is the reasoning share of those rounds, and only the bench can say what survives the
  pass-rate check. An unrecognised value is ignored with a warning rather than silently switching
  reasoning off across a run.
- **A per-step reasoning budget caps the rounds that do not need to think hard
  (`JACK_THINK_POLICY=budget`, #661).** A second mode on the same switch, using the same round
  classifier as `adaptive`: the first round, a round after a failed tool call, a round after a plan
  and a round after a user or meta message all keep the session's full budget, while a plain
  continuation — one successful tool result and nothing else — is sent with a lower per-call effort
  hint instead of reasoning being switched off. Unset, nothing changes; an unrecognised value is
  warned about and ignored. The cap is `low` by default, the one rung measured (496 → 355 completion
  tokens on a rewrite-shaped prompt) and the same vocabulary `--effort` uses; a deployment that wants
  a different rung declares `JACK_THINK_BUDGET_EFFORT` (`low`, `medium`, `high`, `max`, with the
  wire's `xhigh` accepted as `max`). An unrecognised cap warns and keeps `low` rather than sending a
  level nobody measured. A wire that cannot honour a per-call effort is sent today's request
  unchanged, so on such a provider `budget` states nothing rather than inventing a field.

- **`jack --version` now names the build, not just the version (#687).** It prints
  `jack 0.2.0 (<sha> <date>)` — the short commit sha and the commit date of the build, taken from
  the build environment — and the same value rides in the `stream-json` init frame's
  `jack_code_version`. A working-tree build says `-dirty`. A build that recorded neither prints
  `jack 0.2.0 (unknown)` rather than guessing: a value that looks like a sha but names another
  commit is worse than no value, since telling builds apart is the whole point. Before this, every
  main build printed the same `jack 0.2.0` as the `v0.2.0` tag, so nobody pinning Jack could tell
  which one they were running. `ops/release.sh` populates the fields for shipped artifacts; a plain
  `cargo build` reports `unknown`, which is the honest answer for it.

### Fixed

- **The linux-x64 bundle no longer needs the host's `python3` (#516).** `hunch.pyz` now runs under
  a pinned `python-build-standalone` CPython that ships inside the tarball
  (`<prefix>/lib/jack/python`); the host interpreter is only a fallback for legacy artifacts. This
  is what lets the M8 clean-container install complete a turn on `debian:bookworm-slim`, which has
  no `python3` at all. The #272 fail-closed rule is unchanged: no interpreter means a loud failure,
  never a silently-absent judge. macOS is unchanged (it ships `--no-hunch`).

## [0.2.0] — 2026-10-12

**Release cut 2026-11-07: tag `v0.2.0`** — the first tagged release; ships main at the `v0.2.0` tag.

The release line that carries the **interactive TUI** work, and the first with a single source of
truth for the version.

### Changed

- **The version is now one source of truth (#139).** All 15 crates inherit
  `[workspace.package].version` — ten of them previously hardcoded `0.1.0` — and `ops/release.sh`
  derives the artifact name from the workspace instead of the literal `v0.1.0-g<sha>`. A version
  bump now moves every crate *and* the shipped tarball name; enforced by `ops/version-gate.sh`.
- **The memory/learning layer is documented as CORE (#137).** It is presented in the README
  opening and the plan of record, and is explicitly exempt from the clean-room rule (it is
  original work, not derived) — not deferred.

### Known limitations

- The interactive TUI is **not yet usable**: #132 (no keystroke echo; the renderer never erases
  before writing) and #128 (a frame painted before the provider resolves) are open. `0.2.x` is the
  line that will carry their fixes; do not read this entry as "the TUI works".
- Tool-output parity is asserted with `contains`, never byte-equality (#135), and the CLI
  help/version text is intentionally not byte-identical (#134, class **c**).
