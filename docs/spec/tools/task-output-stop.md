# Spec: TaskOutput and TaskStop

**Area:** `area::tools` · **Issue:** #431 · **Status:** definition observed; behaviour implemented
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the captured `tools` array in `conformance/fixtures/tools/tools.json`. The reference's
**execution** bytes for these two tools were not captured (the capture returned a text-only turn);
the rows below therefore distinguish what is pinned by the fixture from what is Jack's own design.

> Clean-room reference material. Observed behaviour only; no reference source read.
> Fixture: `conformance/fixtures/tools/tools.json`.

---

## 1. Definitions (captured, byte for byte)

`TaskOutput` and `TaskStop` are entries in the captured tool array. Jack ships the captured
`name`, `description` and `input_schema` verbatim (`crates/jack-core/src/tasks.rs`); the unit test
`tasks::tests::task_tool_definitions_match_the_capture` compares all three against the fixture, so
a paraphrase or a schema edit fails.

### `TaskOutput`

| Parameter | Type | Default | Bounds |
|---|---|---|---|
| `task_id` | string | — | required (named in `required`) |
| `block` | boolean | `true` | required (named in `required`) |
| `timeout` | number (ms) | `30000` | `0..=600000` |

`additionalProperties: false`. The captured description is marked **DEPRECATED** by the reference:
it tells the model to prefer `Read` on the output-file path the task returned. Jack ships that text
unchanged and keeps the tool callable — the deprecation is the reference's, not a Jack ruling.

### `TaskStop`

| Parameter | Type | Notes |
|---|---|---|
| `task_id` | string | the current parameter |
| `shell_id` | string | the captured deprecated alias |

`additionalProperties: false`; **nothing is `required`** in the captured schema. Jack accepts
`task_id`, else `shell_id`, and refuses a call naming neither.

---

## 2. `TaskOutput` behaviour (Jack's design)

A task is one entry in the lead's `TaskRegistry` (`crates/jack-core/src/tasks.rs`). The result
carries the task's status and, when the task has one, its captured output.

- **Background shell.** The `Bash` tool records the job's combined-output file when the job starts
  (`TaskRegistry::set_output_path`, set from `ShellJob::output_path`). `TaskOutput` reads that file
  and returns its **tail**, capped at 256 KiB, naming the path. A running job is read at the moment
  of the call, so partial output is returned rather than refused.
- **Background agent.** A subagent has no output file. The result reports the registry's live state
  — status, label, last activity, token totals — and says explicitly that no output file exists.
  It does not drain the completion channel: that report is the lead's notification and must not be
  stolen by a read.
- **`block`.** `block=true` (the captured default) waits for the task to leave a live state, up to
  `timeout`; on expiry the result says it timed out and reports the current, non-terminal status.
  `block=false` reads once. The wait is runtime-agnostic: the registry's single `on_change` slot
  belongs to the driver, so a blocking read polls on a short-lived monitor thread and wakes the
  awaiting tool call through an `AtomicWaker`.
- **Unknown id.** A refusal, never an empty success.

## 3. `TaskStop` behaviour (Jack's design)

- The id is exact (no label/substring resolution — that is `StopWorker`). A call naming an unknown
  task, or a task that is already terminal, is a refusal; it is not a silent success.
- The stop goes through `TaskRegistry::cancel`, which does two things: it sets the per-task
  cancellation token (a background agent stops at its next model/tool boundary) and it runs the
  task's registered **stopper**. A background shell registers a stopper that `SIGKILL`s the job's
  own process group (`jack_tools::stop_shell_group`), so `TaskStop shell-N` signals exactly that
  job and every other job keeps running.
- `shell_id` is accepted only as the captured deprecated alias; the result says so.

## 4. Declared divergences and non-coverage

- The captured `TaskOutput` description names a `/tasks` command and "remote sessions". Jack ships
  the text verbatim but has neither: task ids are the ids printed when the task started, and the
  only task kinds are background shells and background agents.
- The reference's tool result bytes (`content`/`toolUseResult`) for either tool were **not**
  observed; §2–§3 are Jack's design over the captured schema and descriptions, not a reproduction
  of reference output.
- A background agent's final report is delivered through the completion notification, not through
  `TaskOutput`; reading it there remains the lead's wake path.
- The output tail bound (256 KiB) is Jack's choice; the fixture does not pin a size.
