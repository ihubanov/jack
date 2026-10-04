# conformance/fixtures/beast

Evidence for issue **#11** (`docs/spec/beast/beast-sage-bridges.md`). All of it is **observed** by
running the reference (launcher banner on stderr; entrypoint turns through the capture/forward
gateways) — no reference source was read.

| File | What it is |
|---|---|
| `startup-banner.txt` | The verbatim `[beast-sage]` / `[peering]` startup banner (launcher stderr) — the feature toggles + their disable flags |
| `beast-sage-flags.json` | The banner lines as structured feature flags |
| `remember-fact.json` | The `remember_fact` tool: staging semantics, `grounding` status, verify-gated commit |
| `vision-bridge.json` | The vision bridge: `BEAST_SAGE_VISION_OFF` gating, images-as-is default, and the hunch provisioning engaged when enabled |
| `document-bridge.json` | The **PDF document bridge**: extracted text injected at the send site for a text-only model |

## Controlled runs (for reproduction)

```
# banner (launcher stderr)
CLAUDE_CONFIG_DIR=… HOME=… <reference>/run.sh --version 2> banner.txt

# remember_fact
node <reference>/dist/cli.mjs -p "Use the remember_fact tool to store …" --permission-mode bypassPermissions

# document bridge (real gateway via forward-proxy)
python3 conformance/tools/wire_capture_proxy.py 8792 172.30.40.9 9510 /tmp/wire &
ANTHROPIC_BASE_URL=http://127.0.0.1:8792 node <reference>/dist/cli.mjs -p "Read ./doc.pdf and quote its text" --permission-mode bypassPermissions

# vision bridge (default off vs unset)
env -u BEAST_SAGE_VISION_OFF … node <reference>/dist/cli.mjs -p "Read ./blue.png …"
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
