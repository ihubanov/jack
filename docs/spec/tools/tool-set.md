# Spec: Tool set & input schemas

**Area:** `area::tools` · **Issue:** #4 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the exact `POST /v1/messages` request body the observed CLI sends to the model. A local
**capture gateway** was placed at `ANTHROPIC_BASE_URL`; the request body carries the full
`tools` array (name, description, `input_schema`) that defines the model's tool surface.

> Clean-room reference material. Observed behaviour only; no reference source read.
> Fixtures: `conformance/fixtures/tools/`.

---

## 1. How the tool set is declared

Tools are declared to the model in the request body as a top-level **`tools`** array, each entry:

```json
{ "name": "<tool>", "description": "<prose>", "input_schema": { "type": "object", "properties": {…}, "required": […] } }
```

**Observation:** captured request `POST /v1/messages?beta=true` (156 KB); top-level keys
`["chat_template_kwargs","context_management","max_tokens","messages","metadata","model",
"output_config","reasoning_effort","stream","system","thinking","tools"]`. Fixture
`tools/request-shape.json`.

At the moment of capture the request had **29 tools**, `model = nvidia/DeepSeek-V4.1-Flash-NVFP4`
(the local gateway's model), `stream = true`, `max_tokens = 32000`, `system` = a **4-block list**,
`messages` = 1 user message. Full tool array: `tools/tools.json`.

**Environment dependence.** The tool set is affected by configuration (plugins, MCP servers,
`--tools`/`--allowed-tools`/`--disallowed-tools`). The 29 tools below are the **default built-in
set as observed in this environment**; the CLI-surface spec pins the flags that alter it.

---

## 2. The built-in tools (29)

Parameters are shown as `name: type`; **`*`** marks a required parameter. Full descriptions and
the complete JSON Schema for each tool are in `tools/tools.json` (authoritative).

### Filesystem

| Tool | Purpose | Parameters |
|---|---|---|
| `Read` | Read a file | `*file_path: string`, `limit: integer`, `offset: integer`, `pages: string` |
| `Write` | Write a file | `*file_path: string`, `*content: string` |
| `Edit` | Exact string replace | `*file_path`, `*old_string`, `*new_string`, `replace_all: boolean` |
| `NotebookEdit` | Edit a Jupyter cell | `*notebook_path`, `*new_source`, `cell_id`, `cell_type`, `edit_mode` |
| `Glob` | Find files by pattern | `*pattern: string`, `path: string` |
| `Grep` | Search file contents (ripgrep) | `*pattern`, `path`, `glob`, `type`, `output_mode`, `-A/-B/-C/context`, `-i`, `-n`, `multiline`, `head_limit`, `offset` |

### Execution

| Tool | Purpose | Parameters |
|---|---|---|
| `Bash` | Run a shell command | `*command: string`, `description`, `timeout: number`, `run_in_background: boolean`, `dangerouslyDisableSandbox: boolean` |
| `Monitor` | Run a background monitor script | `*command`, `*description`, `timeoutSeconds: integer` |
| `TaskOutput` | Read a background task's output | `*task_id`, `*block: boolean`, `*timeout: number` |
| `TaskStop` | Stop a background task | `task_id`, `shell_id` (deprecated) |

Jack implements both; their definitions are the captured entries and their execution contract is
documented in `docs/spec/tools/task-output-stop.md`.

### Web

| Tool | Purpose | Parameters |
|---|---|---|
| `WebFetch` | Fetch + summarize a URL | `*url: string`, `*prompt: string` |
| `WebSearch` | Web search | `*query: string`, `allowed_domains: array`, `blocked_domains: array` |

### Planning / interaction

| Tool | Purpose | Parameters |
|---|---|---|
| `EnterPlanMode` | Enter plan mode | _(none)_ |
| `ExitPlanMode` | Exit plan mode (request approval) | `allowedPrompts: array` |
| `TodoWrite` | Update the todo list | `*todos: array` |
| `AskUserQuestion` | Ask the user structured questions | `*questions: array`, `answers`, `annotations`, `metadata` |
| `Skill` | Execute a skill | `*skill: string`, `args: string` |

### Worktree

| Tool | Purpose | Parameters |
|---|---|---|
| `EnterWorktree` | Create + enter an isolated git worktree | `name: string` |
| `ExitWorktree` | Leave a worktree | `*action: string` (`keep`\|`remove`), `discard_changes: boolean` |

### Agents / teams / peering

| Tool | Purpose | Parameters |
|---|---|---|
| `Agent` | Launch a subagent | `*description`, `*prompt`, `subagent_type`, `model`, `mode`, `name`, `team_name`, `run_in_background`, `isolation` |
| `TeamCreate` | Create a team | `*team_name`, `agent_type`, `description` |
| `TeamDelete` | Delete a team | `force: boolean` |
| `SendMessage` | Message an agent/session | `*to: string`, `*message: string \| object`, `summary: string` |
| `ListPeers` | List other local sessions | `include_self: boolean` |
| `DeepExplore` | Programmatic codebase exploration | `*description`, `*prompt`, `path` |

### MCP

| Tool | Purpose | Parameters |
|---|---|---|
| `ListMcpResourcesTool` | List MCP resources | `server: string` |
| `ReadMcpResourceTool` | Read an MCP resource | `*server: string`, `*uri: string` |
| `find_tools` | Load deferred tools by keyword | `*query: string`, `*max_results: number` |

### Memory

| Tool | Purpose | Parameters |
|---|---|---|
| `remember_fact` | Stage a durable project fact | `*fact: string`, `source`, `evidence` |

**Observation for the whole table:** parsed from the captured `tools` array. Fixture
`tools/tools.json`.

### 2.1 Union-typed and nested-schema params

Some parameters are not plain scalars and must be modelled as unions/objects to match exactly:

- `SendMessage.message` — `string` **or** object (`anyOf`): a plain-text message, or a
  structured protocol message (`shutdown_request`, `shutdown_response`, `plan_approval_response`).
- `AskUserQuestion.questions` — array of objects with `question`, `header`, `options`,
  `multiSelect`; `answers`/`annotations`/`metadata` are free-form objects set by the harness.
- `TodoWrite.todos` — array of `{content, status, activeForm}`.
- `Agent.isolation` — enum `"worktree"`.

**Observation:** the `input_schema` of each in `tools/tools.json` (e.g. `SendMessage` uses
`anyOf` for `message`; `AskUserQuestion` defines nested `properties`).

---

## 3. Tool invocation / result wire shape — NOT reproduced here

This page pins the tool **definitions** (name/description/schema) as sent to the model. The
**invocation** shape (`tool_use` content block the model returns) and the **tool_result** the CLI
sends back on the next request are part of the **provider wire format** (issue #8) and are **not
reproduced** on this page — the capture returned a text-only turn, so no `tool_use`/`tool_result`
round-trip was recorded. Establish that by capturing a turn in which the model emits a `tool_use`.

---

## 4. Open questions / not reproduced

- **Conditional tools.** Whether a tool is omitted from the `tools` array under some settings
  (e.g. worktree/team/plan tools, or `--tools ""`) is not established here — the flags exist
  (cli-surface spec §3) but their effect on this array was not probed. The **acceptance** half is
  now observed (§5); the effect on the array is still unprobed.
- **MCP tool naming.** MCP tools appear with a `mcp__<server>__<tool>` naming scheme (seen in the
  session's own tool list) and are **deferred** (loaded via `find_tools`) rather than all sent
  upfront; the exact inclusion rule is not probed here.
- **`input_schema` dialect.** Schemas are JSON Schema; the exact subset/dialect and any
  `additionalProperties` behaviour is not separately characterised.
- **Description bytes** are version-specific; the authoritative text for the pinned commit is
  `tools/tools.json`.

---

## 5. `--tools` — the observed acceptance contract

`--tools` is the **selection** flag: it names which built-ins a turn may use. What follows is
**observed**, not inferred from the help text. Source: the non-interactive sweep
(`docs/spec/core/observation-sweep-noninteractive.md` §#164, recorded 2026-10-14) and the pinned
help capture `conformance/fixtures/core/cli-help.txt:56`.

| Observation | Result |
|---|---|
| `--tools nosuchtool -p hi` | exit **0** — the value is accepted with **no validation** against the built-in set, and a turn runs |
| `--help` (pinned capture) | `--tools <tools...>` — *"Specify the list of available tools from the built-in set. Use "" to disable all tools, "default" to use all tools, or specify tool names (e.g. "Bash,Edit,Read")."* |

**Declared non-coverage — do NOT infer these from the above:**

- **The wire effect.** Whether `""` actually sends an empty `tools` array, whether `default` is a
  literal sentinel or a resolution step, and whether a named subset shrinks the array, are **not
  observed** (§4).
- **Composition with allow/deny.** How `--tools` composes with `--allowed-tools` /
  `--disallowed-tools` — override, intersection, or independence — is **not observed**. The
  reference's deny-wins rule is documented for the allow/deny pair only, not for this flag.
- **Tokenisation.** The help text shows a comma example, but the parameter is variadic
  (`<tools...>`); whether a single comma-joined value is split is **not observed**. Note the
  sibling flags state "comma or space-separated" explicitly; `--tools` does not.
- **An unknown name is silently accepted** — the observation is that no error is raised, not that
  the name is understood. Treat unknown values as semantically undefined.
