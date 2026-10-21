# conformance/fixtures/sage

Evidence for issue **#148** (`docs/spec/sage/sage-first-run-observed.md`) — the **observed** half of
SAGE setup and governance (the design half is `docs/spec/sage/sage-setup.md`). Every file is a
capture from a **controlled run** of the running oracle (`claude-local`), not from its source.

The four payloads below are **opaque captures** (no `*.meta.json`): the oracle's SAGE setup has no
replay driver yet, so they are recorded as evidence, matching `fixtures/beast/`. The **design** half
(`docs/spec/sage/sage-setup.md` §5 — "the gate") additionally carries **tracked `pending`
manifests** (see below): §5 is Jack's own design, not reference behavior, so its assertions are
pinned as cases the runner lists and counts today and activates when Jack's own brain lands.

| File | What it is |
|---|---|
| `first-run-banner.txt` | The verbatim `[beast-sage]` launcher banner (stderr) of a fresh-`HOME` first run |
| `first-run-session-log.txt` | The full launcher stderr — banner + the `[recipe-wire]` recall lines (domains + counts) |
| `distinct-identity-worker-1.md` | The `beast-sage-worker-1` agent definition the setup wrote — its own `SAGE_IDENTITY_PATH` (`team/worker-1.key`) and `w1sage` connection |
| `sage-data-root.txt` | The `~/.sage-beast/` data-root layout (identities, node markers, `team/worker-*.key`) |

## The §5 gate — tracked cases (pending)

`docs/spec/sage/sage-setup.md` §5 names **four** assertions and titles them "measured, not
described". Each is pinned as one `pending` case (source `jack-internal`: the gate is Jack's design,
not a reference replay, so it cannot be graded against the oracle's bytes). None is implemented or
exercised on main as of `3433aa1b` (2026-10-20): #147, which every case named, closed on 2026-10-20
(its node lifecycle landed; its per-session identity requirement was superseded by #238). They stay
listed and counted by the runner, never dropped, and flip from counted to verified only when a test
runs the behaviour — not by asserting a false PASS. The first three are owed by jack-core; the
identity case was re-ruled on 2026-10-21 to **one key per user**, which confirms the shipped design,
so Jack-side exercise of it is **non-coverage**, not owed work.

| Case manifest | §5 assertion |
|---|---|
| `sage-setup-zero-questions.meta.json` | zero questions — a fresh state reaches a working brain with no input beyond `jack` (payload: `first-run-session-log.txt`, the observed no-prompt reference run) |
| `sage-setup-later-agent-joins.meta.json` | later agent joins — a second agent added afterwards is addressable without re-running setup (no reference observation exists — provenance "Not observed") |
| `sage-setup-wipe-empties.meta.json` | wipe empties — a recall returns nothing where it previously returned something (no reference observation — wipe never exercised) |
| `sage-setup-distinct-identities.meta.json` | one key per user — the user has one signing key, minted once and never overwritten; concurrent sessions contend on its fence (ruled 2026-10-21; case name kept for the runner's expected list. Payload is reference evidence only — a declared divergence from the observed reference's distinct `team/worker-N.key`: `distinct-identity-worker-1.md`, `sage-data-root.txt`) |

## Reproduction

```
SP=<scratch>
env HOME="$SP/homeA" CLAUDE_CONFIG_DIR="$SP/cfgA" \
    CLAUDE_LOCAL_NO_AUTO_UPDATE=1 BEAST_SAGE_VISION_OFF=1 CLAUDE_CODE_UDS_INBOX=0 \
  /tmp/jack-fleet/probe-run <jack-dev>/tasks/probe-reference.sh \
      --beast-sage -p "Reply with exactly the word: ok" --output-format json
```

The oracle run is gated by the fleet interlock (`probe-run`), which serialises oracle executions.

## Redaction

The oracle's real user home is written as `~`, and the `w1sage` launcher path is `<path>/sage-gui`.
Ports (`127.0.0.1:8099`) and the node pid are otherwise shown as observed. No signature/seed bytes are
committed.

Captured 2026-10-19 against the running oracle (`--version` = `1.0.0-local (Claude Code)`);
`reference.lock` pins `77c0428` (2026-10-04).
