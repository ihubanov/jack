# Spec: the statusline payload — one schema, two directions

**Area:** `area::tui` · **Rows:** **T-34** (the TUI emits it) and **P-28** (the `statusline-setup`
sub-agent documents it to the user) · **Status:** reconciled spec — both rows share *this* field list

> **T-34 and P-28 describe the same object from two directions.** The TUI hands it to a
> user-supplied formatter on stdin; the sub-agent tells the user how to read it. If the two ever
> diverge, the user is told to `jq` a field the TUI never emits. This page is the single list both
> point at.

**Sources reconciled (verbatim, from `origin/main`):**
- `docs/HARNESS_AGENT_PROMPTS.md` **§7** — the `statusline-setup` sub-agent's system prompt, which
  quotes the JSON the `statusLine` command *receives* (this is the observed contract).
- `docs/TUI_ARCHITECTURE_SPEC.md` **§7.2** — an explicitly **"Illustrative statusline payload"**
  (the spec's own word).

---

## 1. The reconciled field list

This is the object the TUI emits on stdin to the user's `statusLine` command, and the object
`statusline-setup` documents. Optional fields may be absent.

| field | type | meaning |
|---|---|---|
| `session_id` | string | unique session id |
| `session_name` | string *(optional)* | human-readable name, set via `/rename` |
| `transcript_path` | string | path to the conversation transcript on disk |
| `cwd` | string | current working directory |
| `model` | `{ id: string, display_name: string }` | the configured model |
| `workspace` | `{ current_dir: string, project_dir: string, added_dirs: string[] }` | dirs |
| `version` | string | app version |
| `output_style` | `{ name: string }` | active output style |
| `context_window` | `{ total_input_tokens: number, total_output_tokens: number, context_window_size: number, current_usage: object\|null, used_percentage: number\|null, remaining_percentage: number\|null }` | token state |
| `rate_limits` | `{ five_hour: {...}, seven_day: {...} }` *(optional)* | rate-limit state |
| `vim` | `{ mode: "INSERT"\|"NORMAL" }` *(optional)* | editor mode when vim keys are on |
| `agent` | `{ name: string, type: string }` *(optional)* | the active sub-agent, when one is |
| `worktree` | `{ name: string, path: string, branch: string, … }` *(optional)* | git worktree, when in one |

---

## 2. Disagreements, resolved — and the reason for each pick

The two sources **do** disagree. On every conflict **§7 wins**, because §7 quotes the JSON the
reference's `statusLine` command actually receives (an observed contract), while §7.2 is labelled
*"Illustrative"* — a sketch, not a promise. I did **not** union the two; each row below picks one.

| # | field | §7 (HARNESS_AGENT_PROMPTS) | §7.2 (TUI_ARCHITECTURE_SPEC) | **picked** | reason |
|---|---|---|---|---|---|
| 1 | `model` | object `{ id, display_name }` | bare string (`'the configured model'`) | **§7 — object** | the string loses `id`, which a formatter needs to map to cost/limits; `display_name` is the part actually shown. A bare string cannot express both. |
| 2 | `workspace` | `{ current_dir, project_dir, added_dirs[] }` | `{ cwd, projectName }` | **§7 — the three fields** | `cwd` and `current_dir` are the same value under two names → one field, `current_dir`; `projectName` is exactly `basename(project_dir)`, i.e. **derivable, not a field**; `added_dirs` is real (`/add-dir`) and §7.2 has no analogue, so it survives. |
| 3 | `context_window` | `{ total_input_tokens, total_output_tokens, context_window_size, current_usage, used_percentage, remaining_percentage }` | `{ used, max, pct }` | **§7 — the full names** | §7.2's three numbers are the same three quantities under shorter names; the emitted keys must match what the sub-agent tells the user to `jq`, so the longer (documented-in-§7) names are the ones a user script will already use. |
| 4 | `cost` | **absent** | `{ totalUsd }` | **§7 — dropped** | §7.2 is the *only* source for it; the observed stdin JSON carries no cost field. Emitting a field the documented reader has never seen is the exact divergence this page exists to prevent. **If cost is wanted, it is a new row that must add it to §7 first** — not a quiet addition here. |
| 5 | `mode` | **absent** (has `agent`, `vim.mode`) | `'default'\|'acceptEdits'\|'plan'\|'bypass'` | **§7 — dropped** | genuine divergence, not a rename: §7.2 promises the **permission mode** in the payload; §7's observed JSON does not carry it (`agent.name/type` is the sub-agent, `vim.mode` is the editor). The permission mode is a **footer** surface; putting it in the *payload* is a change to §7's contract, so it is not adopted speculatively. Recorded here as the one place §7.2 asserts something §7 does not. |

**Net:** §7.2 contributed **no** field that survives. That is the honest outcome — it is an
illustrative sketch, and where it invented a field (`cost`) or a value (`mode`) the observed
contract does not have it. Both rows must therefore be read as *"the field list in §1"*, which is
§7's.

---

## 3. Non-coverage

Defines the payload schema only. It does **not** implement the emit side (T-34, jack-tui) or the
sub-agent (P-28, jack-core/tools); it does **not** decide the on-screen footer (a *separate* surface —
T-33/T-32); and it does **not** add `cost`/`mode` to the payload — those are named here as the two
places §7.2 diverges from §7, for whoever wants them to open a row against §7.
