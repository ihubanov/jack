# `hunch/` — the pinned judge's wire, observed (#457)

Fixtures here are **wire observations of the bundled Hunch judge**, not replays of `jack`. They
exist so a claim about what Hunch v2.1.0 answers is backed by bytes rather than by release notes.

| capture | produced by | answers |
|---|---|---|
| `extract-v210-not-a-kind.txt` | `capture-extract.py` | `extract` is refused on the `--config` stdio child — as a method (`-32601`) and as a `judge` check kind (`kind must be one of yesno, pick, scale, tags, sort`). Pass B drives the five accepted kinds as the control. |
| `extract-over-mcp-v210.txt` | `capture-extract-mcp.py` | `extract` DOES answer on the archive's `mcp` stdio server, as an MCP **tool**: per-field `{value, text, start, end, probability, status}`, `status` in `found\|absent\|unsure\|ungrounded\|unparsed`. Run B is a poisoning backend whose invented value comes back `status":"ungrounded"`. |

Both captures are `status: pending` manifests: the payloads are evidence a spec quotes, and no
`jack` invocation reproduces them, so marking them `active` would make the runner replay something
it cannot reproduce.

## Reproduce

The archive must be the real pin (`HUNCH_TAG=v2.1.0`, `HUNCH_SHA=ebf19740…` in `bundle.lock`).
There is no prebuilt pyz upstream; take CI's `hunch-zipapp` artifact (or build it on the Jetson
with `scripts/build-hunch-zipapp.sh` — never on the laptop).

```sh
# CI: hunch-zipapp job artifact -> hunch.pyz, then from the repo root:
python3 conformance/fixtures/hunch/capture-extract.py      /path/to/hunch.pyz /tmp/extract.txt
python3 conformance/fixtures/hunch/capture-extract-mcp.py  /path/to/hunch.pyz /tmp/extract-mcp.txt
```

Both scripts start their own in-process OpenAI-compatible stub backend and record every request
body the child sent, so the capture shows the prompt Hunch builds as well as its answer. No
network, no model weights, no upstream source tree.
