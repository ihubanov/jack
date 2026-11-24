# Spec: `--output-format stream-json` payload shape

**Area:** `area::tui` · **Issue:** #20 · **Status:** M0 observation
**Observed build:** the CLI @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the sanctioned probe `tasks/probe-reference.sh` — it **executes** the observed CLI
`run.sh` (the clean-room behavioral oracle). Parser diagnostics are additionally captured by
executing the entrypoint directly (`node dist/cli.mjs …`), per `core/cli-surface.md` §7.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/tui/`. This page pins the shape of
> the stream a renderer (`HeadlessUi` today) must be able to emit; it reproduces no Jack behaviour
> by itself.

---

## 1. Invocation and the `--verbose` gate

The stream-json mode is selected by `--output-format stream-json`, which (per
`core/cli-surface.md` §3) is only valid together with `--print`. **A third requirement is not
documented in `--help`: `--verbose` is mandatory.**

**Observation (entrypoint, exact stderr + exit):**

```
$ node dist/cli.mjs --print --output-format stream-json "hi"   # stdin closed
Error: When using --print, --output-format=stream-json requires --verbose
$ echo $?
1
```

(With stdin left open the process prints the diagnostic but does not exit promptly — closing
stdin, as a non-interactive caller does, yields a clean `exit 1`.)

**Observation (via the launcher):** `probe-reference.sh --print --output-format stream-json "hi"`
exits **non-zero with empty stdout** — the launcher suppresses the CLI's stderr
(`core/cli-surface.md` §7), so the `Error: …` line above never reaches the caller. Adding
`--verbose` makes the same command succeed. This is why a naive `-p` capture looks like a silent
failure: the diagnostic is on a suppressed stream.

| Invocation (via launcher) | stdout | exit |
|---|---|---|
| `--print --output-format stream-json "hi"` | *(empty)* | 1 (stderr suppressed) |
| `--print --verbose --output-format stream-json "hi"` | 3 JSONL lines (§2) | 0 |

Fixtures: `stream-json-requires-verbose.meta.json`, `stream-json.meta.json`.

---

## 2. Framing — JSON Lines

Output is **one JSON object per line**, terminated by `\n`; there is **no wrapping array** and no
leading/trailing envelope. A consumer reads the stream line-by-line and `JSON.parse`s each line
independently. (Same framing as the general “stream-json” convention; established here, not
inferred, by the capture.)

**Observation:** `conformance/fixtures/tui/stream-json.jsonl` is exactly 3 newline-terminated JSON
objects.

---

## 3. Event vocabulary

Each object carries a top-level `type`. Types observed in a single `--print` turn:

| `type` | `subtype` | Role |
|---|---|---|
| `system` | `init` | session preamble (once, first in `--bare`) |
| `system` | `hook_started` | a hook began (only when session hooks are configured — §5) |
| `system` | `hook_response` | a hook finished (idem) |
| `assistant` | — | one assistant message for the turn |
| `result` | `success` | terminal summary for the run (last line) |

**Observation:** type/subtype sequence of the `--bare` capture is `system/init → assistant →
result/success`. The same command **without** `--bare` (project SessionStart hooks active)
prepends three `system/hook_started` and three `system/hook_response` events — see §5.

---

## 4. Observed key shapes

Field sets below are the **observed** keys, not a schema. Values that vary per run (ids, timings,
cost, counts, `cwd`) are shown as `<…>`.

### 4.1 `system` / `init`

```
{"type":"system","subtype":"init",
 "cwd":"<abs path>",
 "session_id":"<uuid>",
 "tools":["<tool name>", …],
 "mcp_servers":[{"name":"<server>","status":"connected"|…}, …],
 "model":"<model id>",
 "permissionMode":"<mode>",
 "slash_commands":["<name>", …],
 "apiKeySource":"none",
 "jack_code_version":"jack <version>",
 "output_style":"default",
 "agents":["<agent>", …],
 "skills":["<skill>", …],
 "plugins":[{"name":"<p>","path":"<path>","source":"<src>"}, …],
 "uuid":"<uuid>",
 "messaging_socket_path":"<path>"|null,
 "fast_mode_state":"off"}
```

Notes: `tools` lists **both** built-ins and every connected MCP tool (the `mcp__<server>__<tool>`
form). `plugins` entries carry `name`/`path`/`source`. `messaging_socket_path` was a path in the
non-`--bare` run and `null` in `--bare`.

**INTENTIONAL DIVERGENCE — the version key (#153 class 5, operator ruling 2026-10-13).** The
the observed CLI's OBSERVED key is `claude_code_version` (value `1.0.0-local+g77c04285d.20261004`); Jack
emits the key **`jack_code_version`** (value `jack <version> (<sha> <date>)` — Jack-stamped, and since
#687 naming the BUILD, not just the version; the same string `jack --version` prints). The observed
reference key/value is retained in the capture
`conformance/fixtures/tui/stream-json.jsonl` (evidence); this page pins Jack's emitted spelling.
A consumer still parsing the observed CLI's `claude_code_version` field will see **no such key** in
Jack's stream-JSON and must read `jack_code_version`.

**Absent vs empty — Jack's deliberate divergence (#155.2).** The observed CLI always emits arrays.
Jack emits **`null`** for a capability that is **absent / not implemented**, and **`[]`** for one
that is **present but empty** (configured, nothing in it). The six capability lists (`tools`,
`mcp_servers`, `slash_commands`, `agents`, `skills`, `plugins`) are `Option` in `SessionInit`:
`Some([…])` = present (may be empty); `null` = not implemented here. This exists because a hardcoded
`[]` made *"nothing configured"* indistinguishable from *"not implemented"* — a shipped product
**under-reporting a feature it had** (`tools`), which is how the whole surface gap (#155) stayed
invisible through green milestones. **A client MUST read `null` as "this build does not implement
the subsystem", never as "empty".** Key names and order are unchanged (a `null` value keeps its key).

### 4.2 `assistant`

```
{"type":"assistant",
 "message":{"id":"<id>","type":"message","role":"assistant",
            "content":[{"type":"text","text":"<…>"}, …],
            "model":"<model id>","stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":<n>,"output_tokens":<n>},
            "context_management":null},
 "parent_tool_use_id":null,
 "session_id":"<uuid>",
 "uuid":"<uuid>"}
```

The assistant content is a provider-style **content-block array** (`{"type":"text","text":…}`).
`stop_reason` inside `message` was `null` while the enclosing `result.stop_reason` was `"end_turn"`.

### 4.3 `result` (subtype `success`)

```
{"type":"result","subtype":"success","is_error":false,
 "duration_ms":<n>,"duration_api_ms":<n>,"num_turns":<n>,
 "result":"<final assistant text>",
 "stop_reason":"end_turn",
 "session_id":"<uuid>",
 "total_cost_usd":<float>,
 "usage":{"input_tokens":<n>,"cache_creation_input_tokens":<n>,"cache_read_input_tokens":<n>,
          "output_tokens":<n>,"server_tool_use":{"web_search_requests":<n>,"web_fetch_requests":<n>},
          "service_tier":"standard","cache_creation":{…},"inference_geo":"","iterations":[],
          "speed":"standard"},
 "modelUsage":{"<model>":{"inputTokens":<n>,"outputTokens":<n>,…,"costUSD":<float>,
                           "contextWindow":<n>,"maxOutputTokens":<n>}},
 "permission_denials":[],
 "fast_mode_state":"off",
 "uuid":"<uuid>"}
```

`result` repeats the final assistant text; the `result` line is the terminal event of the stream.

**What `usage` counts (#598).** `input_tokens` and `output_tokens` are the **run total** — the sum
of what the provider reported for *every* model call the run made, not just the final round. A turn
is multi-round whenever the model calls a tool (each round is a separate billed request), so a
last-round figure would under-report by the earlier rounds' entire prompts. A cancelled or capped
run still reports the calls it did make. A count is only ever an **observation**: `null` means **no
call reported a count**, `0` means the provider said zero, and the two never collapse — cost fields
stay `null`/omitted for the same reason.

**The cache counts are a breakdown, never an addition (#661).** `cache_read_input_tokens` and
`cache_creation_input_tokens` report how much of `input_tokens` the provider served from its prefix
cache and how much it wrote back to it. In the OpenAI `usage` shape the cached tokens are counted
INSIDE `prompt_tokens`, so adding the breakdown again would roughly double a warm-prefix turn's
prompt cost; `input_tokens` therefore stays the reported prompt total, with the cache figures beside
it. Only the `timings` arm of that wire reconstructs the total by adding (`input = cache_n +
prompt_n`), because there `prompt_n` genuinely EXCLUDES the cache — that addition is the mapping,
not a second count. On the same terms as every other count here, `null` means **the provider did not
say** and `0` means **it said zero**: a server silent about its cache has not told us it served none.
See `docs/provenance/provider/661-prompt-cache.md`.

**A partial total is not a complete one (#657).** "Did anything report?" cannot distinguish a full
measurement from a run whose first round reported and tenth did not. The run therefore carries how
many calls it made and how many of those reported no count, and a run with any silent call is an
**under-report**: its numbers are still emitted, because `null` would discard the counts that *were*
seen, and the silent-call count is what says the sum is not the run's cost.

The `openai-compat` provider asks a **streamed** request for its counts
(`stream_options: {"include_usage": true}`), because on the benchmark gateway such a reply carries
neither `usage` nor `timings` unless asked (#657). When a server states the counts **twice** — both
`usage` and a llama.cpp `timings` object — `usage` wins and the call is counted **once**: it is the
schema's own field and it carries the reasoning breakdown. A server that reports only `timings` is
still read (`input_tokens = cache_n + prompt_n`, `output_tokens = predicted_n`). See
`docs/provenance/provider/598-streamed-usage.md` for the captures and the arithmetic.

---

## 5. Environment-dependence of the header

The **frame vocabulary is stable**, but the number/type of *prelude* events depends on the
session's configuration: with SessionStart hooks registered (this repo installs a beast-sage
SessionStart hook), three `system/hook_started` + three `system/hook_response` events appear
**before** `system/init`. `hook_response` objects carry `hook_id`, `hook_name`, `hook_event`,
`output`, `stdout`, `stderr`, `exit_code`, `outcome`, `uuid`, `session_id`.

**Observation:** `stream-json.jsonl` (`--bare`, no hooks) vs `stream-json-session-hooks.jsonl`
(same command, hooks active). Both end `assistant → result/success`.

**Consequence for Jack:** a `stream-json` consumer must tolerate `system` events of unknown
`subtype` (forward-compatible), and Jack's own default run should emit *no* `hook_*` prelude
unless a hook event is actually included (`--include-hook-events` exists for that, per
`core/cli-surface.md` §3). Status: **pending** (Jack does not emit stream-json yet).

---

## 6. Realization in Jack (`HeadlessUi`) — M1 (#32)

`HeadlessUi::stream_json(init)` (`crates/jack-tui/src/headless.rs` + `stream_json.rs`) now emits the
vocabulary pinned here: a `system/init` preamble (from a `SessionInit` the `-p` path supplies, so it
owns cwd/model/tools/session id), one `assistant` message per turn (deltas buffered until
`AssistantTextDone`), and a terminal `result` driven by the **run-level** `UiEvent::RunResult`.
`OutputFormat::Text` is unchanged; the `Ui` trait is unchanged (additive ctor + event variant).

**M1 gaps (documented, not fabricated):** the `result` frame carries what the assembled turn knows
(`duration_ms`, `num_turns`, `stop_reason`, `result`, `session_id`, token `usage`); `total_cost_usd`
is emitted **`null`** and `modelUsage` is **omitted**, because Jack has no pricing table yet
(plan §7 M1). Tool-lifecycle frames were not pinned by M0 (§7 below) and are folded into the
assistant/result frames rather than invented.

**Conformance status:** the observed CLI fixtures here remain `pending` until the `-p` CLI path
(#28/#29/#33, jack-core) drives this renderer end-to-end; the emit shape is covered meanwhile by
`crates/jack-tui` unit tests (`stream_json_emits_vocabulary`).

**#529 — the plain `-p` path now emits the group.** Before, `jack -p --output-format
stream-json --verbose …` printed ONE line, the `result` record (identical to `--output-format
json`); the two earlier frames were emitted only by the held-session loop. The plain path now runs
the same `emit_turn` (`crates/jack-cli/src/turn.rs`), so it emits `system`/`init` → `assistant` →
`result` in that order. Pinned by `crates/jack-cli/tests/print_stream_json_529.rs` against §2/§3
and `conformance/fixtures/tui/stream-json.jsonl`.

**#605 — frames are written AND flushed AS THEY HAPPEN, not at turn end.**

Before this, the plain `-p` path wired **no** `TurnObserver` and printed the whole frame group from
a single `emit_turn` call after the turn loop returned, through `println!` — which block-buffers
when stdout is a pipe. A benchmark harness that runs `jack … | tee /logs/agent/jack.txt` and kills
the trial at its timeout therefore captured **no frames at all**: in `jack-flash-full` all 13
timed-out trials held a byte-identical 2,317-byte file containing only the startup warnings, while
all 17 completed trials held the full group. The trials that most needed a diagnosis were exactly
the ones that left no record.

Two changes, both additive to the pinned shape:

1. **`system`/`init` leads the RUN, not the turn end.** It is written before the turn loop starts, so
   even an immediately-killed run names its session, model and tool table.
2. **Per-event frames are emitted during the turn** by a `stream-json` observer: one `assistant`
   frame per completed model call's text (`text_early`), and one `assistant` frame per tool call
   carrying a single `tool_use` content block (`tool_use`). Tool calls are therefore visible while
   they run — previously no `tool_use` block was ever emitted on this path, even in a run that
   completed.

Every line is flushed with an explicit `flush()` per frame (`emit_line`,
`crates/jack-cli/src/turn.rs`), so a SIGTERM/SIGKILL mid-run loses at most the line in flight.

**A turn that calls no tools still emits exactly the pinned 3-frame group** — `system/init`,
`assistant`, `result` — so the `stream-json.jsonl` capture and the key-for-key assertions in
`crates/jack-cli/tests/print_stream_json_529.rs` remain valid. The added frames appear only when
there is work to show. The terminal `result` frame is still emitted once per turn, by
`emit_result`; it is the only frame the end-of-turn path writes.

**It is written at the end of EACH COMPLETED TURN, before the driver parks** — in the held driver
before the loop blocks on the next stdin frame, and in `-p` before it waits on background work. A
harness that kills a parked run at its limit therefore still captures the answer and its usage,
rather than losing the frame to the window between "the turn answered" and "the process exits".
The frame's `num_turns` and `usage` are the **run-level** totals (§ #669's mirror), not the last
relay turn's: a run that relayed a background report reports what the whole run spent. Because the
frame now precedes the park, a stop that arrives after a completed turn writes **no second**
`result` frame — the kill is carried by the exit status (143 for SIGTERM, 130 for SIGINT) and a
`--debug` line, so a consumer that reads the last frame scores the answer, not a synthesized stop.

**New content-block type: `tool_use`.** It is an additive block inside the existing `assistant`
`message.content` array (§4.2), never a new top-level frame kind, so a consumer that dispatches on
`content[].type` keeps working:

```
{"type":"assistant",
 "message":{"id":"","type":"message","role":"assistant",
            "content":[{"type":"tool_use","id":"<call_id>","name":"Bash","input":{…}}],
            "model":"<model id>","stop_reason":null,"stop_sequence":null,
            "usage":{"input_tokens":0,"output_tokens":0},
            "context_management":null},
 "parent_tool_use_id":null,"session_id":"<uuid>","uuid":"<uuid>"}
```

**New top-level frame kind: `tool_result` (#660).** The answer to a `tool_use` block the same stream
already carried, written next to the call it answers:

```
{"type":"tool_result","tool_use_id":"<call_id>","is_error":<bool>,
 "exit_code":<n>|null,"timed_out":<bool>|null,
 "output":"<bounded head+tail>","output_bytes":<true byte count>,"output_truncated":<bool>,
 "session_id":"<uuid>","uuid":"<uuid>"}
```

`tool_use_id` is the join key back to the call. `is_error` is the tool's own failure flag and is what
a failed-command count is taken from. `exit_code` and `timed_out` are `null` unless the tool reported
them as **structured** values: Bash's observed outcome object carries neither, and its failure form
states the code in prose (`Exit code 3`), so a number is never parsed back out of that text — an
unreported value stays absent rather than being reconstructed. `output` is bounded head+tail to
2 KiB each (`RESULT_FRAME_HEAD_BYTES` / `RESULT_FRAME_TAIL_BYTES`) with
`\n… [jack: <n> bytes elided] …\n` between, and redacted upstream by `jack-cli` (the scrubber lives
in `jack-core`, which `jack-tui` does not depend on). `output_bytes` is the size **before** bounding,
so a cut result is visible as one.

This closes the §7 note that tool-lifecycle frames were unpinned: the observed vocabulary had no
result frame, so a capture recorded that a command was asked for and never what came back, which is
why a run's failed commands could not be counted at all. The frame is **additive** — the two pinned
`-p` captures make no tool call, so their key sets stay byte-identical.

**The terminal `result` frame carries `unanswered_calls` (#660).** Always attached, `0` included, by
the same "surface the zero" rule `graph_counts` follows: a run stopped between a call and its result
reports the shortfall instead of leaving a reader to infer it from a truncated transcript. It is the
one field that separates "the run was interrupted" from "the emitter dropped a result". Every
terminal emitter attaches it — `emit_result`, `emit_interrupted_result`, and the hook-refusal path.

Pinned by `crates/jack-cli/tests/print_stream_json_kill_605.rs` (a run piped through a reader, then
`SIGKILL`ed mid-run, must have received the `init` frame first),
`crates/jack-cli/tests/tool_results_660.rs` (failing+succeeding call, oversized result, interrupted
run), and
`crates/jack-tui/src/stream_json.rs::tool_use_frame_adds_a_block_without_changing_the_message_shape`.

**Not a Jack behaviour to invent at the seam:** per `docs/provenance.md`, the `Ui` *trait* is
Jack's own design and owes no fixture; this page pins the **observable output contract** the
headless renderer must satisfy, which is a different thing.

**#515 — an ADDITIVE `language_guard` key on `result` (Jack's own, no reference counterpart).**
The reply-language guard's counter rides the `result` frame as `language_guard: {checked,
judged, mismatches, redos, marked, unavailable, skipped, drift_rate}`. The observed CLI has no such
key, so this is a deliberate Jack extension in the same class as `jack_code_version` (§4.1), and it
is **omitted when unattached** (`skip_serializing_if`) so the pinned capture
`conformance/fixtures/tui/stream-json.jsonl` and the key-for-key test in
`crates/jack-tui/src/headless.rs` remain exactly as captured. Consumers that tolerate extra keys
(the reference's own contract, §2) read it; a consumer that pins the key set must allow for it on
Jack's `-p` output.

---

## 7. Not reproduced / open questions

- **Exit code without `--verbose` — RESOLVED: `1`.** The entrypoint exits **1** with the `Error: …`
  line on stderr and empty stdout (§1); the launcher path likewise exits `1` (stderr suppressed).
  (An earlier note here called it "undetermined": the first probe left stdin open, so the process
  did not exit promptly and a local `timeout` cut it — with stdin closed the exit is clean.)
- **Interactive TUI rendering (no `-p`).** Running the observed CLI with no args starts an
  interactive session (`core/cli-surface.md` §1) but renders to a **TTY**; without a terminal
  attached there is no observable frame output. Interactive rendering (streaming render, diffs,
  permission dialogs, status line, keybindings) is **not reproduced (undetermined by observation
  from this environment)** — it needs a PTY-driven capture harness, which is M5 scope.
- **`--include-partial-messages` / `--include-hook-events` payload deltas.** Flagged in
  `core/cli-surface.md` §3 as stream-json modifiers; their incremental frame additions were **not
  captured** here (a single `--print --verbose` turn without them). Not reproduced.
