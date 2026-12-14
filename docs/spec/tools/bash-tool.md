# Spec: Bash tool — execution behavior

**Area:** `area::tools` · **Issue:** #35 (M1-prep; feeds #30) · **Status:** M0/M1 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** real-gateway runs of the observed CLI entrypoint —
`node dist/cli.mjs -p "Use the Bash tool to run exactly: <cmd>" --permission-mode bypassPermissions`,
controlled `CLAUDE_CONFIG_DIR` + cwd — reading the session transcript's `tool_use` / `tool_result` /
record-level `toolUseResult`.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixture: `conformance/fixtures/tools/bash-tool.json`.
> The tool's **input schema** is pinned in `docs/spec/tools/tool-set.md` §2 (fixtures
> `tools/tools.json`); the **transcript record shape** in `docs/spec/session/session-store.md` §4.3.

---

## 1. Tool surface (input)

`Bash` input schema (from `tools/tools.json`, issue #4): required **`command`** (string); optional
`description` (string), `timeout` (ms, max 600000), `run_in_background` (bool),
`dangerouslyDisableSandbox` (bool).

**Observation:** fixture `tools/bash-tool.json` (`input_schema`).

**Jack divergence (#9):** the reference's captured `timeout` ceiling is 600000 ms (ten minutes) and
Jack ships **3600000 ms (one hour)** instead, with the 120000 ms default unmoved. This is a
deliberate, strictly permissive widening, not a corrected observation — nothing that fit the
captured bound behaves differently — so the capture above stays as captured. Above the wire, an
over-max ask is clamped **visibly**: the result carries a note naming the figure asked for and the
ceiling, because a silent clamp is indistinguishable from a hung command. Graded by
`bash::tests::the_timeout_property_states_the_default_the_ceiling_and_what_expiry_does`,
`bash::tests::the_description_states_the_same_ceiling_as_the_schema`, and
`bash::tests::an_over_max_timeout_is_clamped_and_the_result_says_so`.

---

## 2. Where and how it runs

- **Working directory:** the command runs in the **session's cwd**.
  *Observation:* `pwd` → `/tmp/jbash35b/cwd` (the session cwd).
- **Shell:** the shell is initialized from the **user's profile (bash or zsh)** — not a fixed bash.
  *Observation:* `echo $0` → `/bin/zsh`; `$BASH_VERSION` empty (the probe user's shell is zsh).

**Observation:** fixture `tools/bash-tool.json` (`behaviors_observed.cwd`, `.shell`).

---

## 3. Success result shape

On exit 0, the transcript records:

```jsonc
// message content block
{"type": "tool_result", "is_error": false, "content": "<captured output text>", "tool_use_id": "…"}
// record-level (sibling to `message`)
{"stdout": "<output>", "stderr": "", "interrupted": false, "isImage": false, "noOutputExpected": false}
```

`tool_result.content` equals the captured output text; the structured `toolUseResult` is the
**object**.

**Observation (fixture):** command `printf 'out-line\n'; printf 'err-line\n' 1>&2` →
`content`/`stdout` = `"out-line\nerr-line"`, `stderr` = `""`.

### 3.1 stderr is **merged into stdout**

A command writing to **both** stdout and stderr returned both lines in `stdout`/`content` with
`"stderr": ""`. So stderr is **folded into the captured stdout**; the `stderr` field was empty in
every observed success. (The `stderr` field exists in the shape but is not populated separately in
these observations.)

---

## 4. Failure (non-zero exit)

A **non-zero exit is an error**:

```jsonc
// message content block
{"type": "tool_result", "is_error": true, "content": "Exit code 3", "tool_use_id": "…"}
// record-level
"Error: Exit code 3"        // a STRING, not the object
```

**Observation (fixture):** command `printf 'out-line\n'; printf 'err-line\n' 1>&2; exit 3` →
`tool_result {is_error:true, content:"Exit code 3"}`; record-level `toolUseResult` = the **string**
`"Error: Exit code 3"`. The captured output is **not** surfaced in this simple form (contrast §3).

**Consequence for Jack:** the Bash `Outcome` must distinguish success (structured
`{stdout,stderr,interrupted,isImage,noOutputExpected}`) from a **non-zero exit** (error:
`content` = `"Exit code <N>"`, outcome serialized as the string `"Error: Exit code <N>"`).

### 4.1 Death by signal (#775)

`status.code()` is `None` exactly when the shell was **killed by a signal** — and also when its
status could not be read at all. Rendering both as `Exit code -1` hid the distinction that matters
most: a timeout, an OOM kill, a closed pipe and an SSH drop all looked identical, so the model could
not correct for any of them.

A signal death is therefore its own outcome, not a `-1`:

```
Bash: command killed by SIGKILL (signal 9) after 0.8s
Hint: <the cheap likely cause, when one can be named>

--- command output (stdout+stderr) ---
<whatever was captured before the death>
```

The signal is named **and** numbered (an unknown number still reads `signal <n>`), the elapsed time
is one decimal and deliberately coarse, and output captured before the death is returned under the
banner §3.1 already uses.

Cheap causes are named only where they are cheap and near-certain; no speculation otherwise:
SIGKILL inside a memory-capped cgroup → the lane memory cap (an OOM kill); SIGKILL elsewhere →
named as never being the command's own choice; SIGPIPE → a pipe reader exited early; SIGHUP → it lost
its controlling terminal. Any death whose command line contains a process sweep (`pkill`/`killall`/
`kill %N`) also says the sweep may have matched the shell itself (the #680 class).

After **two identical** opaque deaths of the same command (a signal death that captured nothing) the
next step is diagnosis, not a third blind retry: the result carries one line naming `bash -x`, a
stderr file, or another route. A death that did capture output is not opaque and breaks the run.

**A spawn failure is not a death.** Nothing ran, so it is said apart — `Bash: could not start the
command shell \`<shell>\` — the command never ran: <err>` — and never worded as one.

The measured limits: `-1` still appears for an unreadable status, and on Windows, where the shell
path carries no signal. A plain non-zero exit is byte-unchanged (§4), and the §4 fixture still pins
that shape.

---

## 5. Working-directory containment — **partially characterized**

A denied case was observed in issue #5:

> `ls in '/tmp/jperm/danger-target' was blocked. For security, Claude Code may only list files in
> the allowed working directories for this session: '/tmp/jperm/cwd'.`

as a `tool_result {is_error:true}` + a `permission_denials` entry (fixture
`perm/deny-outcomes.json`).

**But the rule is NOT "cwd only":** in #35 probes, `ls /usr` and `ls -la /tmp/jbash35g` (both
outside the cwd) were **allowed**, and `cat /etc/hostname` succeeded. So the guard is narrower/
different than the #5 message implies.

**Not reproduced / undetermined:** the exact condition that triggers the outside-directory block.
Do **not** implement a blanket "outside cwd ⇒ deny" from this page. (Cross-ref
`docs/spec/perm/permission-model.md` §3.3, which pins the *message* for the one observed case.)

---

## 6. Not characterized (recorded limits)

- **Output truncation** on very large stdout — the probe was inconclusive; not pinned.
- **`interrupted` / `noOutputExpected`** non-default values; and **`isImage`**.
- **Background execution** (`run_in_background`).
- **`timeout`** expiry behavior.
- The **sandbox** the `dangerouslyDisableSandbox` flag governs (see `jack-sandbox`, M2).

---

## 7. What #30 must satisfy (grading)

A turn that calls `Bash` executes the command in the session cwd and feeds the result back into the
next turn, producing (§3) the structured success `toolUseResult` object and (§4) the
`"Exit code <N>"` error form for non-zero exits; stderr folds into stdout (§3.1). Fixture:
`conformance/fixtures/tools/bash-tool.json`.
