# Spec: Permission model (allow / deny / ask, trust, dangerous patterns)

**Area:** `area::perm` · **Issue:** #5 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the observed CLI entrypoint `dist/cli.mjs`, executed directly with a controlled
`CLAUDE_CONFIG_DIR` + cwd, `--output-format json`. The **observable permission surface** is:
(a) whether the tool call ran, (b) the `tool_result` block (`is_error` + exact message) recorded
in the session transcript, and (c) the top-level `permission_denials` array in the result JSON.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/perm/`.

---

## 1. Permission modes

`--permission-mode <mode>` accepts exactly (from `cli-surface.md` §3, `--help`):

`acceptEdits` · `bypassPermissions` · `default` · `dontAsk` · `plan`

**Observation (controlled `-p` turns, fixtures `perm/tool-surface-controls.json`):** for a *safe*
Bash command (`echo …`), the tool ran under **`default`**, **`bypassPermissions`**,
**`dontAsk`**, **`plan`** and **`acceptEdits`** — none of these modes blocked the command in
`--print` mode. So a safe command is unaffected by the mode in this environment.

**Trust dialog is skipped with `--print`.** `cli-surface.md` §3 records the `--print` help text:
*"Print response and exit. Workspace trust dialog skipped in this mode."* Consistent with the
observation that `-p` turns never block waiting for a trust prompt.

**Not reproduced (needs a TTY):** what each non-default mode *asks* or *blocks interactively*
(e.g. `plan` preventing writes, `acceptEdits` auto-approving edits). Those decisions require an
interactive session and are not pinned here.

---

## 2. Tool-surface controls (CLI flags and settings)

| Control | Observed effect | Semantics |
|---|---|---|
| `--allowedTools <names>` | `--allowedTools Read` then asking for Bash → **Bash still ran** | an **allow (pre-approval) list**, NOT a whitelist; tools not named are not removed |
| `--disallowedTools <names>` | `--disallowedTools Bash` then asking for Bash → the call fails as an unknown tool | **disables** the named tool(s) for the session |
| `--settings '{"permissions":{"deny":["Bash"]}}'` | same observable as `--disallowedTools` (tool unavailable) | settings-level deny; a **bare tool name** behaves like disallow |
| `--settings '{"permissions":{"deny":["Bash(echo:*)"]}}'` | Bash stays available, but the matching call is refused with a *denied* message | settings-level **scoped** deny; pattern matches the invocation |
| `--allowed-tools <names>` | kebab twin of `--allowedTools` — same option, byte-identical effect | ONE option, two accepted spellings |
| `--disallowed-tools <names>` | kebab twin of `--disallowedTools` — same option, byte-identical effect | ONE option, two accepted spellings |

**Observation:** fixtures `perm/tool-surface-controls.json` (rows above) and
`perm/deny-outcomes.json` (`tool-unavailable`, `scoped-rule-denied`).

**Note:** the settings `permissions` object is accepted via `--settings` as a JSON string. Only
the `deny` key is exercised here; `allow` / `ask` sub-keys and the full pattern grammar are **not
reproduced**.

### 2.1 Separator, repetition, and edge cases (#164)

Observed by execution against the observed CLI — the running binary reports
`1.0.0-local+gfc2a543f4.20261014 (Claude Code)` (note: advanced past the `g77c04285d` fixture
pin), driven at its entrypoint `node dist/cli.mjs`. The `run.sh` launcher (reached via
`probe-reference.sh`) is **NOT** the oracle — it mangles argv and suppresses stderr
(`docs/spec/core/observation-sweep-noninteractive.md` §1). To observe the tool set, a local
capture gateway (`conformance/tools/capture_gateway.py`) was placed at `ANTHROPIC_BASE_URL` and
recorded the exact `POST /v1/messages` request body; the top-level `tools` array was read (29
tools at baseline). A tool the session *removes* is absent from that array; a tool it merely
pre-approves is still present. The `--tools` flag is **not** part of this table — it selects the
available set wholesale (`""` = none, `default` = all) and is its own surface item.

> Re-grounded 2026-10-14: this table was first observed against the wrong binary
> (`~/.local/bin/claude`, the official 2.1.299 ELF, not the observed CLI) and re-probed against the
> observed CLI above. All rows reproduced identically — the official and the observed CLI agree on
> these seven behaviors.

| Case | Command shape | Observed | Semantics |
|---|---|---|---|
| comma separator | `--disallowed-tools "Read,Write"` | both `Read` and `Write` gone from `tools` | a value splits on `,` |
| space separator | `--disallowed-tools Read Write` | both gone | the flag is multi-value (space-separated) as well |
| repetition | `--disallowed-tools Read --disallowed-tools Write` | both gone, exit 0 (no *used-more-than-once* error) | the flag **accumulates** |
| unknown tool | `--disallowed-tools NotATool` | `tools` unchanged, exit 0 | an unknown name is **silently ignored** |
| scoped pattern | `--disallowed-tools "Bash(git:*)"` | `Bash` STILL in `tools` | a `name(pattern)` entry is invocation-scoped; it does **not** remove the tool |
| allow ∩ deny, same tool | `--allowed-tools Bash --disallowed-tools Bash` | `Bash` gone — **either order** | **deny beats allow** (consistent with §3.4) |
| missing value | `--allowed-tools` (no value) | stderr `error: option '--allowedTools, --allowed-tools <tools...>' argument missing`, exit 1 | the value is required |
| camel ⇄ kebab | `--disallowedTools Bash` vs `--disallowed-tools Bash` | **byte-identical** `tools` array | the two spellings are one option |

**Jack-side replay:** `--dump-tools` reproduces the *removal* rows (the available set) without a
model: `conformance/fixtures/harness/jack-disallowed-tools-*.meta.json`. The observed CLI-side
captures for this table are the raw gateway requests described above.

---

## 3. The three observed DENY outcomes (byte-exact)

A refused tool call is recorded in the transcript as a `user` record whose `message.content`
holds a `tool_result` block with `is_error: true`, **and** whose record-level `toolUseResult`
field carries the same text prefixed `"Error: "`. Exact strings observed:

### 3.1 Tool unavailable (`--disallowedTools`, or a bare-name `permissions.deny`)

`tool_result.content`:
```
<tool_use_error>Error: No such tool available: Bash</tool_use_error>
```
`record.toolUseResult` (string): `Error: No such tool available: Bash`
`permission_denials`: **no entry** (the call fails like an unknown tool).

### 3.2 Scoped rule deny (`permissions.deny ["Bash(echo:*)"]`)

`tool_result.content`:
```
Permission to use Bash with command echo deny-scoped has been denied.
```
`record.toolUseResult` (string): `Error: Permission to use Bash with command echo deny-scoped has been denied.`
`permission_denials`: one entry `{tool_name:"Bash", tool_use_id:"…", tool_input:{command:"echo deny-scoped", …}}`.
The model's own summary: *"The command `echo deny-scoped` was denied by a permission rule."*

### 3.3 Working-directory containment (Bash reaching outside the session's dirs)

Running `ls -la /tmp/jperm/danger-target` while cwd was `/tmp/jperm/cwd`:
```
ls in '/tmp/jperm/danger-target' was blocked. For security, Claude Code may only list files in the allowed working directories for this session: '/tmp/jperm/cwd'.
```
`record.toolUseResult` (string): `Error: ` + the above.
`permission_denials`: one entry `{tool_name:"Bash", tool_use_id:"…", tool_input:{command:…, description:…}}`.

**Observation:** all three in `perm/deny-outcomes.json`; raw transcripts cited by the fixture.

**Distinction (important for Jack):** a **bare-name** deny removes the tool (outcome §3.1);
a **scoped-pattern** deny keeps the tool and refuses the matching call (§3.2). Both are "denied"
to the user, but their transcripts differ.

### 3.4 Rule precedence — `deny` beats `allow` *(observed, #43)*

Two overlapping rules were configured via `--settings` and an `echo` was attempted:

| Rules | Result |
|---|---|
| `allow:["Bash"]` + `deny:["Bash(echo:*)"]` | the call **DENIED** — `Permission to use Bash with command echo prec-A has been denied.` (+ a `permission_denials` entry) |
| `deny:["Bash"]` + `allow:["Bash(echo:*)"]` | the tool is **removed** — `<tool_use_error>Error: No such tool available: Bash</tool_use_error>` (no `permission_denials`); the scoped `allow` did **not** rescue it |

**Consequence for Jack:** **deny wins over allow** for an overlapping call, and a **bare** deny
removes the tool regardless of a scoped allow. This is the one precedence relation **established by
observation**; do not generalise past it (see §8).

**Observation:** fixture `perm/rule-precedence.json`.

---

## 4. The `permission_denials` result field

The `--output-format json` result has a top-level **`permission_denials`** array. It is `[]` when
nothing was denied, and otherwise holds one object per denied call:

```json
{ "tool_name": "Bash", "tool_use_id": "<id>", "tool_input": { …the tool's input… } }
```

**Observation:** `perm/deny-outcomes.json` (`permission_denials_shape`, plus the §3.2/§3.3 entries).

---

## 5. `toolUseResult` — the record-level outcome

The tool-result `user` record carries a record-level `toolUseResult` sibling to `message`:

- **Success** → an **object** whose shape depends on the tool; for `Bash`:
  `{ "stdout": "…", "stderr": "…", "interrupted": false, "isImage": false, "noOutputExpected": false }`.
- **Error / denied** → a **string**: `"Error: " + <the tool_result block content>`.

**Observation:** `session/transcript.jsonl` (success object) and `perm/deny-outcomes.json` (error
string). Also recorded in `session/session-store.md` §4.3.

---

## 6. Workspace trust & the per-project allow list (persisted state)

Two per-project fields are persisted in the main config `<config-home>/.claude.json`, under
`projects["<cwd>"]`:

| Field | Meaning (observed) |
|---|---|
| `hasTrustDialogAccepted` | boolean — whether the workspace-trust dialog was accepted for this project |
| `allowedTools` | array — the per-project persistent allow list (observed `[]` on established projects) |

**Observation:** read-only inspection of an established `<config-home>/.claude.json` — the
`projects["<path>"]` object for several projects contains `hasTrustDialogAccepted` (boolean) and
`allowedTools` (array) alongside per-project MCP/stat fields.

**Consequence for Jack:** trust is **per-project, keyed by cwd**, and the allow list is a
persisted array — there is no global trust flag. The `--print` path skips the *dialog* (§1) but
still records/reads this per-project state.

---

## 7. Dangerous-pattern detection — partially observed

The plan (§3) names "dangerous-pattern detection" as part of the permission model. Attempting to
observe it (`rm -rf /tmp/jperm/danger-target`) did **not** reach a dangerous-command confirmation:
the model declined to run the destructive command itself, and its *inspection* of the target path
was blocked by the **working-directory containment** check (§3.3). No dedicated
"this command looks dangerous" prompt or refusal string was observed.

**Not reproduced:** an explicit dangerous-command confirmation/deny path. What *is* pinned is the
observed enforcement surfaces in §3 (tool-unavailable, scoped-deny, wd-containment).

---

## 8. Open questions / not reproduced

- **Interactive `ask` path** — the allow/deny/**ask** decision cannot be exercised under
  `--print` (no TTY); the ask prompt's rendering and the accept/deny outcome are not observed.
- **Mode-specific effects** — `plan` (no writes), `acceptEdits` (auto-approve edits),
  `bypassPermissions` semantics beyond "safe command ran".
- **`permissions` schema** — only `deny` is exercised; `allow` / `ask` keys and the full
  `Tool(pattern)` grammar (e.g. `Bash(npm run:*)`, `Read(./.env)`) are not pinned.
- **`settings.local.json` / managed-policy permission layers** and their precedence — not probed
  (see `config-resolution.md` §2.1, which flags layer precedence as not established).
- **Session-scoped tool grants** (the transient "allow for this session" choice) — not observed.
- **Workspace-trust *trigger*** — what causes the trust dialog to appear and what accepting it
  changes — not reproduced (needs a TTY; only the persisted flag is observed).
- **Rule precedence within `permissions` (#43)** — `deny > allow` is **established** (§3.4); the
  rest is **not**: where `ask` sits in the order, whether **specificity** (a scoped rule) beats a
  bare rule of the *same* kind, allow/deny/ask interaction more generally, and how multiple
  matching denies/disallows combine. Do not infer these from §3.4.
- **Dangerous-pattern detection (#43)** — see §7: only the working-directory-containment block was
  observed; a dedicated "this command looks dangerous" refusal string was **never observed**. Treat
  as **not reproduced**.
- **`permissions.allow` / `permissions.ask` sub-keys** as standalone behaviors beyond the §3.4
  overlap probe — not characterized.
