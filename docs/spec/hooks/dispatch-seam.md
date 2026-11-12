# Spec: Hook dispatch seam — `PreToolUse` / `PostToolUse` (Jack-side)

**Area:** `area::hooks` · **Issue:** #256 (slice 3) · **Status:** observed at a lane sha
**Observed at:** `bfd3b6bf36a357047f9dbfc08c924b8a0e071cf0` (MR !651 head)
**Witness:** pipeline **6045**, job **80498** (`test`), `success` — trace line
`2026-10-23T10:12:34.633194Z test hooks::tests::a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam ... ok`
**Fixture:** `conformance/fixtures/hooks/child-seam-sequence.json`

> **Axis note.** `hook-events.md` records what the **observed CLI** does (events, field sets,
> control decisions). This page records Jack's **own** dispatch seam — the implementation axis
> that `hook-events.md` §2 deliberately leaves to #256. It is an observation of Jack at a named
> sha, not a reference capture, and it does not amend any reference row.

---

## 1. Where the events are fired

The `-p` driver arms the tool-event observer for **one turn** and runs the agent loop with it:

- `crates/jack-cli/src/turn.rs:278-283` @ `bfd3b6bf` — `HookTurnObserver::new(prep.hooks.clone(),
  hook_permission_mode.clone())`, passed to `agent.run_with(messages, Some(&hook_observer))`.
  Without the observer the two event names never leave the binary even when a settings file
  configures them.

The observer is the loop's existing dispatch seam; no second seam is introduced:

| Loop callback | Seam call | Cite |
|---|---|---|
| `TurnObserver::tool_call(call_id, name, input)` | `SubagentHookSeam::pre_tool_use` | `crates/jack-core/src/hooks.rs:342-349` |
| `TurnObserver::tool_result(call_id, content, is_error)` | `SubagentHookSeam::post_tool_use` | `crates/jack-core/src/hooks.rs:351-368` |

`tool_call` remembers `(name, input)` keyed by call id, because `tool_result` hands back only the
id and the result while the observed `PostToolUse` payload **repeats** `tool_name` and
`tool_input`. A `tool_result` for a call the observer never saw as a `tool_call` emits **nothing**
— no fabricated name/input pair (`hooks.rs:358-360`).

Emission is non-blocking and fail-open: the emitter spawns the hook child and returns.

## 2. The child-seam witness

The observer under test is anchored at the **child process boundary**, not at a callback:

- Turn scratch directory: `/tmp/jack-256-tool-hooks-turn-<pid>` — `hooks.rs:460-462`.
- Hook log the child appends to: `/tmp/jack-256-tool-hooks-turn-<pid>/hooks.log` — `hooks.rs:555`.
- Tool marker the stub runner writes: `/tmp/jack-256-tool-hooks-turn-<pid>/tool-ran` —
  `hooks.rs:556`.
- Hook command, one appending `printf` per child:
  `printf '%s\n' "$(cat)" >> '<cwd>/hooks.log'` — `hooks.rs:474-476`. The single write is
  deliberate: the tool runner keys on the payload's own event name, and a newline lagging behind
  it could let the next event's line concatenate onto it.

## 3. Observed sequence (firing arm)

With `PreToolUse` **and** `PostToolUse` configured against that command (`hooks.rs:560`), one real
one-tool turn produced exactly two JSON lines on disk:

```
index 0: hook_event_name = "PreToolUse"
         (tool marker <cwd>/tool-ran written here)
index 1: hook_event_name = "PostToolUse"
```

Assertions at `bfd3b6bf`: exactly two records (`hooks.rs:640-644`), `records[0]` is
`PreToolUse` and `records[1]` is `PostToolUse` (`hooks.rs:645-646`), and the tool marker exists
(`hooks.rs:630-634`).

**What enforces the order.** The stub tool runner does not return on a timer: it polls
`hooks.log` until a line containing `"hook_event_name":"PreToolUse"` is on disk (10 s deadline),
then writes `tool-ran`, then returns. `PostToolUse` can only be emitted when the loop reports
`tool_result`, i.e. after that return. So the sequence is enforced by the runner's precondition,
not by thread-scheduling luck.

**Capture class (stated, not glossed).** The CI log records the **assertion PASS**, not the raw
child lines: the test reads `hooks.log` inside the job and asserts on the parsed records. The
field sets it asserts are the one-tool capture's own (`conformance/fixtures/hooks/hook-payloads.json`,
loaded by the test at `hooks.rs:432-440`). `child-seam-sequence.json` transcribes the asserted
sequence with `"record_timestamps_captured": false`.

## 4. Payload at the seam

Common four `{session_id, transcript_path, cwd, hook_event_name}` plus:

| Event | Additional fields at the seam |
|---|---|
| `PreToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_use_id` — and **no** `tool_response` (`hooks.rs:680-683`) |
| `PostToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_response`, `tool_use_id` |

Values observed in the witness turn: `session_id = 66666666-7777-4888-8999-000000000000`,
`tool_name = "Bash"`, `tool_input = {"command":"echo hook6","description":"Echo hook6"}`,
`tool_use_id = "chatcmpl-tool-8faf8b3be0bababa"`, `permission_mode = "bypassPermissions"`.

**`tool_response` shape — reproduced (#283).** For a `Bash` call this seam carries the reference's
**structured outcome object** — `{stdout, stderr, interrupted, isImage, noOutputExpected}` — not the
tool result *content* string (`"hook6"`), matching `hook-events.md` §3 and the capture in
`conformance/fixtures/hooks/hook-payloads.json`. The value is chosen by
`jack_hooks::post_tool_use_response` (`crates/jack-hooks/src/lib.rs`): a `Bash` call whose
structured outcome is an object emits that object; any other tool keeps the content string.

Produced by `crates/jack-core/src/hooks.rs::tests::a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam`,
which asserts on the payload the child process actually received in `hooks.log` — that
`records[1].tool_response` **is an object** with the observed field set, is the observed object
value, and is **not** the content string. The chooser's own controls are
`bash_tool_response_is_the_structured_outcome_object` and
`a_tool_without_a_structured_outcome_keeps_the_content_string`
(`crates/jack-hooks/src/lib.rs`): the first pins the Bash shape, the second is the negative control
that stops "always emit the outcome" from passing.

**Still declared, not reproduced:** a tool *other than* Bash keeps the content string here. The
capture pins only Bash's shape, so no structured object is invented for the rest — that residual is
recorded rather than claimed as reproduced.

## 5. Control arm — the same turn, one config change

The control runs the **same** helper, provider script, messages, tool runner, observer
construction and log path; only the hooks config differs — it names `Stop` instead
(`hooks.rs:564`). Result:

- the turn reaches `EndTurn`, the tool **still runs**, and the transcript carries its result
  (`hooks.rs:697-706`);
- the tool marker exists;
- **`hooks.log` does not exist at all** (`hooks.rs:707-711`) — no `PreToolUse` and no `PostToolUse`
  line was written, so the absence is not "a log with the wrong event", it is no child at all.

`temp_dir` recreates the directory for the control run, so the missing file cannot be a leftover
from the firing arm.

## 6. What is and is not determinable from this evidence

- **Ordering: determinable.** The runner's blocking precondition plus the two-record index
  assertions, green at `bfd3b6bf`.
- **Per-record timestamps: not captured.** Both records are asserted by index, not by time.
- **Reordering under load: not exercised.** The runner serialises this turn; what a concurrent
  turn would do to a shared log is outside this witness.
- **Exact raw bytes: not in the CI log**, because the test asserts on records read inside the job
  (see §3).
