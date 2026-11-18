# conformance/ — golden fixtures + the replay harness

This directory is the clean-room evidence trail (§6.4 / §2 of `JACK_REWRITE_PLAN.md`):
behaviour is captured from the **running reference CLI** into fixtures, and the Rust build is
graded by replaying them. `bash conformance/run.sh` is the CI gate.

## Run it

```sh
bash conformance/run.sh            # validate + replay; exit 0 iff green
bash conformance/run.sh --list     # validate + list discovered cases; exit 1 if any is invalid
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
| `kind` | `cli` \| `cli-cases` \| `http` \| `socket` \| `tool` \| `wire` (drivers exist for `cli`, `cli-cases`, `tool` and `wire`; `http`/`socket` are **reserved names in `KINDS` with no driver** — no fixture uses them, and an `active` case of either kind is not dispatched as http/socket) |
| `status` | `active` (executed + compared) \| `pending` (listed, not failed) |
| `source` | `reference` (clean-room oracle capture) \| `jack-internal` (Jack-surface smoke) |
| `captured_against_commit` | the reference identity, required always. For `source: reference` TWO forms are accepted and enforced: **legacy** — a hex commit sha on its own (7-40 lowercase hex), still valid for every fixture captured while the oracle's `--version` carried a `+g<sha>` stamp; or **bundle** — the version string exactly as `--version` prints it, which REQUIRES the companion `captured_against_bundle_sha256`. A reference manifest with neither form, or with only half the bundle pair, is rejected. Free-form (e.g. `n/a (jack-internal)`) for `jack-internal` |
| `captured_against_bundle_sha256` | 64 lowercase hex; the sha256 of the reference bundle FILE (`sha256sum <bundle>`). Second half of the bundle identity form, and rejected on its own — see `reference.lock` |
| `runner` | `{ args, stdin?, env? }` — how to invoke the binary (required when `active`, not used by `wire`) |
| `expect` | `{ exit_code?, stdout?, stderr? }`; each stream is a `match` (required when `active`). `kind: "wire"` also reads `current_ask_in_last_request` and `recalled_past_literal` |
| `wire` | `{ prompt, seed_prompt?, tool_rounds, tool_name?, tool_args?, read_bytes?, context_window?, final_text?, timeout_s? }` — `kind: "wire"` runs one `-p` turn against a recording stub gateway and asserts on the captured request bodies (see `fixtures/core/337-current-ask-on-last-request.meta.json`) |
| `reason` | why a `pending` case is not yet reproducible (required when `pending`) |
| `payload` / `notes` / `provenance` / `spec` / `workspace` / `setup` | optional, for humans or for the driver named in the table above |

A `match` is `{ "compare": "exact"|"contains"|"regex"|"nonempty"|"json_subset", "value"?: str, "file"?: str }`.

### Multi-case manifests — `kind: "cli-cases"` (issue #37)

Some captures are a **multi-case** payload — a JSON object with a `cases` array (e.g.
`fixtures/core/cli-exit-codes.json`, argv → exit/stdout/stderr). A `cli-cases` manifest replays
each case **individually**, so the ones Jack reproduces are `active` and the rest stay `pending`:

```json
{
  "name": "cli-exit-codes",
  "kind": "cli-cases",
  "status": "active",
  "source": "reference",
  "captured_against_commit": "77c0428…",
  "payload": "cli-exit-codes.json",
  "cases": {
    "unknown-flag": { "status": "active" },
    "version-long": { "status": "pending", "reason": "Jack prints `jack <version>`" },
    "help-long": { "status": "pending", "reason": "Usage: jack vs Usage: claude", "stdout_file": "cli-help.txt" }
  }
}
```

* The manifest is `active`; each **case** has its own `status`. A case **absent** from `cases`
  is treated as pending.
* `active` cases run the built `jack` with the payload case's `args` and compare **byte-exact**
  stdout/stderr + the exit code (independent of the single-case `expect` block).
* `expected_exit_code` overrides the captured exit; `stdout_file`/`stderr_file` resolve the
  payload's documented `<see file>` indirection to a named file in the fixture directory.
* A diverging active case is a **hard failure** with a unified diff (proved by the stub runs in
  #37).
* A `cli-cases` manifest may carry the same `setup` scratch tree as a single-case `cli` manifest
  (#251): it is materialized **once** and shared by every activated case — each runs with
  `JACK_CONFIG_DIR`/`HOME` pointing at the scratch `cfg`/`home` and (when a `cwd` entry is present)
  that `cwd`. Without it a config-dependent case cannot be activated. File content is written
  verbatim except for `$CONFIG_HOME`, which `materialize_setup` replaces with the scratch config
  home actually created — so a fixture pins a config-home-relative path (e.g. a plugin's
  `installPath`) as `$CONFIG_HOME/...` and replay anchors it to the tree written alongside it,
  rather than to a bare relative string resolved against an unknown base.

### Tool cases — `kind: "tool"` (issue #46)

A built-in tool is gated by invoking it through the binary's single-tool surface:

```json
{
  "name": "invoke-bash",
  "kind": "tool",
  "status": "active",
  "source": "reference",
  "captured_against_commit": "77c0428…",
  "invoke": { "tool": "Bash", "input": { "command": "echo jack-tool-check" } },
  "expect": { "status": "ok", "content": { "compare": "contains", "value": "jack-tool-check" } }
}
```

* The runner runs `jack --invoke-tool <tool> --input <json>`, which prints **one JSON object**
  `{tool,status,content,data}` and exits **0 for any completed call** (`ok`/`error`/`denied`),
  **2 for a harness error** (bad `--input`, unknown tool).
* `expect.status` is exact; `expect.content` compares the **model-facing** `tool_result` string (any
  `match`); `expect.data` compares the record-level `toolUseResult` (use `json_subset` to ignore
  nondeterministic fields like Glob's `durationMs`).
* This is Jack's **own test surface** (not reference behavior); the expectations come from
  `docs/spec/tools/*.md` + `fixtures/tools/*.json`.

**A mutating case declares a `workspace`** (`invoke-write-new.meta.json` is the example). Without
it a success-path `Write`/`Edit` would write into whatever tree the runner was invoked from: the
case would pass once and then fail on the next run, and it would dirty a developer's checkout.
The tree is materialized in a `mkdtemp`, `$WORKSPACE` in `invoke.input` resolves to it, the binary
runs with that directory as cwd, and the runner deletes it afterwards.

```json
"workspace": { "files": { "seed.txt": "seed\n" } },
"invoke": { "tool": "Write", "input": { "file_path": "$WORKSPACE/notes.md", "content": "hello" } },
"expect": { "content": { "compare": "exact",
                          "value": "File created successfully at: <WORKSPACE>/notes.md",
                          "normalise": ["workspace"] } }
```

* `workspace.files` maps a **relative** path to its content (a string, or a JSON value that is
  serialized). Directories are created as needed; the tree starts empty otherwise.
* `$WORKSPACE` is substituted only in `invoke.input`, and only for a case that declares a
  `workspace` — the runner rejects the token otherwise, so a typo cannot silently compare against
  a literal `$WORKSPACE`. A relative `file_path` also resolves **inside** the workspace.
* The `workspace` normaliser maps the scratch root to `<WORKSPACE>` on **both** sides of a
  comparison (including `json_subset`), so an expectation can name the path without pinning a
  machine-specific temp directory. Like every normaliser, a fixture must list it explicitly.
* A tool that needs **no** file system state should not declare one; keeping the tree minimal is
  what makes the case's cwd-dependence visible.

## Active vs pending — the honesty rule

Reference-side captures cannot replay against Jack until Jack reproduces the behaviour, so
they are marked **`status: "pending"`** with a `reason`. The runner **lists and counts**
pending cases and prints them in the summary — it never silently drops them, so a green gate
means "every active case matched", not "nothing was checked". A malformed manifest is a
**hard failure**: the suite cannot be trusted if its own index is broken.

## Divergence

The one intentional divergence is the program name: the reference prints `claude`, Jack prints
`jack`. Cases that assert the `Usage:` banner allow for that (see `docs/spec/core/cli-surface.md` §1).
