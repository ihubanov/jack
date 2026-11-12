# Spec: Hook dispatch seam — `PreToolUse` / `PostToolUse` (Jack-side)

**Area:** `area::hooks` · **Issue:** #256 (slice 3) · **Status:** observed at a lane sha
**Observed at:** `e30a4362c08be7c6e8501604ec35b6ce1479f57d` (the capture head — the commit whose
pipeline produced the artifact; the fixture commit that materialises it follows)
**Witness:** pipeline **9422**, job **203465** (`test`), `success` — trace line
`2026-11-12T04:16:22.311403Z test hooks::tests::a_real_turn_fires_pre_and_post_tool_use_at_the_child_seam ... ok`
**Fixture:** `conformance/fixtures/hooks/child-seam-sequence.json` (built by
`ops/capture-child-seam-fixture.py` from that job's `artifacts/child-seam/` artifact)

> **Axis note.** `hook-events.md` records what the **observed CLI** does (events, field sets,
> control decisions). This page records Jack's **own** dispatch seam — the implementation axis
> that `hook-events.md` §2 deliberately leaves to #256. It is an observation of Jack at a named
> sha, not a reference capture, and it does not amend any reference row.

---

## 1. Where the events are fired

The `-p` driver arms the tool-event observer for **one turn** and runs the agent loop with it:

- `crates/jack-cli/src/turn.rs:308-309` @ `e30a4362` — `HookTurnObserver::new(prep.hooks.clone(),
  hook_permission_mode.clone())`, passed to `agent.run_with(messages, Some(&hook_observer))` at
  `turn.rs:316`. Without the observer the two event names never leave the binary even when a
  settings file configures them.

The observer is the loop's existing dispatch seam; no second seam is introduced:

| Loop callback | Seam call | Cite |
|---|---|---|
| `TurnObserver::tool_call(call_id, name, input)` | `SubagentHookSeam::pre_tool_use` | `crates/jack-core/src/hooks.rs:516` |
| `TurnObserver::tool_result(call_id, content, outcome)` | `SubagentHookSeam::post_tool_use` | `crates/jack-core/src/hooks.rs:583` |

`tool_call` remembers `(name, input)` keyed by call id, because `tool_result` hands back only the
id and the result while the observed `PostToolUse` payload **repeats** `tool_name` and
`tool_input`. A `tool_result` for a call the observer never saw as a `tool_call` emits **nothing**
— no fabricated name/input pair (`hooks.rs:722-725`).

Emission is non-blocking and fail-open: the emitter spawns the hook child and returns.

## 2. The child-seam witness

The observer under test is anchored at the **child process boundary**, not at a callback:

- Turn scratch directory: `/tmp/jack-256-tool-hooks-turn-<pid>` — `hooks.rs:1164`.
- Hook log the child appends to: `/tmp/jack-256-tool-hooks-turn-<pid>/hooks.log` — `hooks.rs:1267`.
- Tool marker the stub runner writes: `/tmp/jack-256-tool-hooks-turn-<pid>/tool-ran` —
  `hooks.rs:1268`.
- Hook command, one appending `printf` per child:
  `printf '%s\n' "$(cat)" >> '<cwd>/hooks.log'` — `hooks.rs:1176-1178`. The single write is
  deliberate: the tool runner keys on the payload's own event name, and a newline lagging behind
  it could let the next event's line concatenate onto it.

## 3. Observed sequence (firing arm)

With `PreToolUse` **and** `PostToolUse` configured against that command (`hooks.rs:1272`), one real
one-tool turn produced exactly two JSON lines on disk:

```
index 0: hook_event_name = "PreToolUse"
         (tool marker <cwd>/tool-ran written here)
index 1: hook_event_name = "PostToolUse"
```

Assertions at `e30a4362`: exactly two records (`hooks.rs:1352-1356`), `records[0]` is
`PreToolUse` and `records[1]` is `PostToolUse` (`hooks.rs:1357-1358`), and the tool marker exists
(`hooks.rs:1342-1345`).

**What enforces the order.** The stub tool runner does not return on a timer: it polls
`hooks.log` until a line containing `"hook_event_name":"PreToolUse"` is on disk (10 s deadline),
then writes `tool-ran`, then returns. `PostToolUse` can only be emitted when the loop reports
`tool_result`, i.e. after that return. So the sequence is enforced by the runner's precondition,
not by thread-scheduling luck.

**Capture class (stated, not glossed).** The fixture is **generated from the raw child lines**, not
transcribed from the assertions. The witness test writes the exact text of `<cwd>/hooks.log` — the
JSON payloads the two hook children appended — into `$JACK_CHILD_SEAM_CAPTURE` when that variable is
set, and the `test` job sets it and uploads the directory as an artifact.
`ops/capture-child-seam-fixture.py` then builds this fixture from those bytes, refusing to write
anything it cannot derive from them: it re-checks the two-record sequence, the per-event field
sets, and that `tool_response` is an object rather than a string. `"record_timestamps_captured":
false` still holds — the child lines carry no timestamps — so **per-record timing remains not
captured**, as §6 says.

## 4. Payload at the seam

Common four `{session_id, transcript_path, cwd, hook_event_name}` plus:

| Event | Additional fields at the seam |
|---|---|
| `PreToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_use_id` — and **no** `tool_response` (`hooks.rs:680-683`) |
| `PostToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_response`, `tool_use_id` |

Values observed in the witness turn: `session_id = 66666666-7777-4888-8999-000000000000`,
`tool_name = "Bash"`, `tool_input = {"command":"echo hook6","description":"Echo hook6"}`,
`tool_use_id = "chatcmpl-tool-8faf8b3be0bababa"`, `permission_mode = "bypassPermissions"`.

**`tool_response` shape — reproduced (#283).** For a `Bash` call this seam carries the observed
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
(`hooks.rs:1276`). Result:

- the turn reaches `EndTurn`, the tool **still runs**, and the transcript carries its result
  (`hooks.rs:1435-1444`);
- the tool marker exists;
- **`hooks.log` does not exist at all** (`hooks.rs:1445-1449`) — no `PreToolUse` and no `PostToolUse`
  line was written, so the absence is not "a log with the wrong event", it is no child at all.

`temp_dir` recreates the directory for the control run, so the missing file cannot be a leftover
from the firing arm.

## 6. What is and is not determinable from this evidence

- **Ordering: determinable.** The runner's blocking precondition plus the two-record index
  assertions, green at `e30a4362`.
- **Per-record timestamps: not captured.** Both records are asserted by index, not by time.
- **Reordering under load: not exercised.** The runner serialises this turn; what a concurrent
  turn would do to a shared log is outside this witness.
- **Exact raw bytes: determinable, and captured.** The child lines themselves are in the fixture
  because the `test` job uploads them as an artifact and the generator builds from those bytes
  (see §3). What the *CI log* carries is still the assertion PASS; the bytes come from the
  artifact.
