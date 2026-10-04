# conformance/ — golden fixtures + the replay harness

This directory is the clean-room evidence trail (§6.4 / §2 of `JACK_REWRITE_PLAN.md`):
behaviour is captured from the **running reference CLI** into fixtures, and the Rust build is
graded by replaying them. `bash conformance/run.sh` is the CI gate.

## Run it

```sh
bash conformance/run.sh            # validate + replay; exit 0 iff green
bash conformance/run.sh --list     # list discovered cases and their status
bash conformance/run.sh --self-test# prove the runner catches a mismatch
JACK_BIN=target/debug/jack bash conformance/run.sh   # pin the binary
```

The runner locates the `jack` binary from `JACK_BIN`, else `target/{debug,release}/jack`,
else builds it (`cargo build -p jack-cli`). Logic lives in [`runner.py`](runner.py); the
`run.sh` shell script is the entrypoint the CI job calls.

## Fixture layout convention

```
conformance/
  run.sh                      # CI entrypoint -> runner.py
  runner.py                   # validate manifests + replay active cases
  meta.schema.json            # the *.meta.json shape (JSON Schema)
  fixtures/
    <category>/               # e.g. core/, provider/, tools/, session/, harness/
      <name>.<ext>            # a PAYLOAD — any bytes: .txt .json .jsonl .sse .log
      <name>.meta.json        # the MANIFEST for that payload (this is the fixture's case)
      README.md               # optional human index for the category
```

* **A case is a `*.meta.json` manifest.** The runner discovers exactly those (recursively).
* **Everything else is an opaque payload** — arrays, JSONL, SSE, logs. Payloads are *never*
  validated and are *never* required to carry a commit key. This deliberately replaces the
  old rule that demanded `captured_against_commit` on every `*.json` (which wrongly flagged
  payload arrays).
* A manifest may reference its payload via the optional `payload` field (for humans); the
  runner compares only what `expect` declares.

## The `*.meta.json` shape

Full schema: [`meta.schema.json`](meta.schema.json). A minimal **active** case:

```json
{
  "name": "jack-version",
  "kind": "cli",
  "status": "active",
  "source": "jack-internal",
  "captured_against_commit": "n/a (jack-internal)",
  "runner": { "args": ["--version"] },
  "expect": { "exit_code": 0, "stdout": { "compare": "contains", "value": "jack" } }
}
```

| Field | Meaning |
|---|---|
| `name` | case name, unique within the category |
| `kind` | `cli` \| `http` \| `socket` \| `tool` (only `cli` driver is implemented today) |
| `status` | `active` (executed + compared) \| `pending` (listed, not failed) |
| `source` | `reference` (clean-room oracle capture) \| `jack-internal` (Jack-surface smoke) |
| `captured_against_commit` | reference revision (hex sha) for `reference`; required always |
| `runner` | `{ args, stdin?, env? }` — how to invoke the binary (required when `active`) |
| `expect` | `{ exit_code?, stdout?, stderr? }`; each stream is a `match` (required when `active`) |
| `reason` | why a `pending` case is not yet reproducible (required when `pending`) |
| `payload` / `notes` | optional, for humans |

A `match` is `{ "compare": "exact"|"contains"|"regex"|"nonempty"|"json_subset", "value"?: str, "file"?: str }`.

## Active vs pending — the honesty rule

Reference-side captures cannot replay against Jack until Jack reproduces the behaviour, so
they are marked **`status: "pending"`** with a `reason`. The runner **lists and counts**
pending cases and prints them in the summary — it never silently drops them, so a green gate
means "every active case matched", not "nothing was checked". A malformed manifest is a
**hard failure**: the suite cannot be trusted if its own index is broken.

## Divergence

The one intentional divergence is the program name: the reference prints `claude`, Jack prints
`jack`. Cases that assert the `Usage:` banner allow for that (see `docs/spec/core/cli-surface.md` §1).
