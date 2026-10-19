# conformance/fixtures/sage

Evidence for issue **#148** (`docs/spec/sage/sage-first-run-observed.md`) — the **observed** half of
SAGE setup and governance (the design half is `docs/spec/sage/sage-setup.md`). Every file is a
capture from a **controlled run** of the running oracle (`claude-local`), not from its source.

These are **opaque payloads** (no `*.meta.json`): the oracle's SAGE setup has no replay driver yet,
so the case is recorded as evidence, matching `fixtures/beast/`. When Jack reproduces the behavior a
manifest can be added.

| File | What it is |
|---|---|
| `first-run-banner.txt` | The verbatim `[beast-sage]` launcher banner (stderr) of a fresh-`HOME` first run |
| `first-run-session-log.txt` | The full launcher stderr — banner + the `[recipe-wire]` recall lines (domains + counts) |
| `distinct-identity-worker-1.md` | The `beast-sage-worker-1` agent definition the setup wrote — its own `SAGE_IDENTITY_PATH` (`team/worker-1.key`) and `w1sage` connection |
| `sage-data-root.txt` | The `~/.sage-beast/` data-root layout (identities, node markers, `team/worker-*.key`) |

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
