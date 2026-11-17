# `NotebookEdit` — edit one cell of a Jupyter notebook (#591)

Status: **implemented** in `crates/jack-tools/src/notebook_edit.rs`.

The model-facing shape — name `NotebookEdit`, the verbatim `description`
(`crates/jack-tools/src/descriptions/NotebookEdit.txt`) and the `input_schema` — is the captured
`tools` entry in `conformance/fixtures/tools/tools.json` (index 541 of the capture; authoritative).
The read side it depends on is `crates/jack-tools/src/notebook.rs` (#590), whose `parse` / `Cell::raw`
/ `render` seam `lib.rs` publishes **for this lane**.

## 1. Provenance

**The model-facing surface is observed; the behaviour is Jack's design.**

- The `description` and `input_schema` are the capture's bytes, adopted verbatim (`§7` of the
  fixture is the only source for them).
- **No transcript of a notebook edit exists** under `conformance/fixtures` — no `tool_result`, no
  `toolUseResult`, no success or error string was ever captured. So every rule in §3–§6 below is
  **Jack's own design**, pinned by this page and by the tests in `notebook_edit.rs`, and reproduces
  no observed bytes. Nothing here is claimed as a capture.
- What *is* observed and binding is the input shape (§2) and the *prose* of the description, which
  states the edit modes and the insert/delete semantics in the reference's own words.

## 2. The accepted input set (from `input_schema` only)

`additionalProperties: false`. `required: ["notebook_path", "new_source"]`.

| Input | Type | Required | Meaning |
|---|---|---|---|
| `notebook_path` | string | **yes** | Absolute path to the `.ipynb` file |
| `new_source` | string | **yes** | The new source for the cell |
| `cell_id` | string | no | The cell to act on (§3) |
| `cell_type` | `code` \| `markdown` | no | Cell type; default = the current cell's (§5) |
| `edit_mode` | `replace` \| `insert` \| `delete` | no | Default `replace` (§6) |

### 2.1 Trap: `cell_number` is **not** an input

The fixture **description** says *"The cell_number is 0-indexed. Use edit_mode=insert to add a new
cell at the index specified by cell_number. Use edit_mode=delete to delete the cell at the index
specified by cell_number."* — but **`cell_number` does not appear in `input_schema.properties`**,
and the schema is `additionalProperties: false`.

**Resolution: `cell_number` is NOT accepted.** A call carrying it is refused with the schema
violation, exactly as any other unknown property is. The description is stale prose: it describes a
positional parameter the schema does not declare, and the schema governs what the tool reads. This
is stated rather than silently ignored because it is the single most likely way a builder mis-reads
this tool: implementing `cell_number` would add an input the pinned schema forbids, and would give a
second, contradicting positioning rule beside `cell_id`'s (§4). Positioning is by `cell_id` only.

The fixture wins over the issue summary, and `input_schema` wins over the fixture's own prose.

### 2.2 Trap: `new_source` is required even when `edit_mode=delete`

`new_source` is in `required`, unconditionally. A `delete` call therefore must still carry it, even
though its value is meaningless for a delete — it is never written.

**Resolution: the schema is honoured as written.** A `delete` call without `new_source` is refused
for the missing required input; a `delete` call *with* `new_source` ignores the value and deletes.
The oddity is documented, not "fixed": narrowing `required` would diverge from the captured schema
that grades this tool, and inventing a conditional-required rule is behaviour the capture does not
license. The tool never reads `new_source` on the delete path, so a model that sends anything
(generally the old source, or `""`) is not punished for the value.

## 3. Which cell `cell_id` matches — the pin

`Cell` (#590) carries **two distinct identity fields on purpose**: `id` is the nbformat **4.5+**
`id`; `cell_id` is the **legacy** (nbformat 4.0–4.4, and nbgrader's) field. `notebook.rs:70-76`
states that a writer which conflated them would corrupt one or the other — and that separation is
what makes the read side lossless.

The tool exposes a single input named `cell_id`. **That name would lie if it matched only the legacy
field**, and this project has a documented failure mode of exactly that shape: a field named after a
behaviour is not the behaviour. So the rule is pinned explicitly:

> **`cell_id` matches a cell's nbformat 4.5+ `id` first; only if no cell has that `id` does it match
> a cell's legacy `cell_id`.**

- The 4.5+ `id` is the identity every current notebook actually has; matching it only through the
  legacy field would make the tool useless on a modern notebook.
- The legacy fallback keeps an nbformat 4.0–4.4 (or nbgrader) notebook editable with the same input.
- The two are **never** written or merged into one another (§4): the matched cell's own field is the
  one edited, and the untouched sibling field keeps its original bytes.
- A value matching **both** fields on **different** cells resolves to the 4.5+ `id` match — the
  primary rule — and this is stated because a notebook can hold a 4.5+ notebook with nbgrader
  metadata that collides.
- An unmatched value is an error naming the ID (§8). `cell_id` is **optional only for `insert`**
  (§5.1); for `replace` and `delete` it is required in behaviour even though the schema cannot say so
  (the schema has no conditional `required`).

## 4. Serialising back — through `Cell::raw`

The tool reuses `notebook::parse` to decode, edits the decoded `Notebook`, and serialises through
**`Cell::raw` / `notebook::render`** — never a second cell model. `raw` is each cell's original
JSON, so every field this tool does not name (`metadata`, `execution_count`, `outputs`, future
nbformat additions) round-trips **byte-equivalently** (JSON-value equivalent) instead of being
reconstructed from what the typed fields happened to keep.

Concretely, the edit is applied to `Cell::raw` and the notebook object:

- **`source`** is replaced with `new_source`, stored in nbformat's list-of-lines form (one string per
  line, each keeping its `\n`), which is the canonical shape and parses back to the same text
  through `notebook::source_text`.
- **A `replace` of a code cell's source clears its `outputs` and `execution_count`.** Outputs belong
  to the source that produced them; keeping them beside new source is a notebook that lies about
  what ran. This is stated as Jack's design — no observation covers it.
- **Every other field of the cell survives untouched**, including the identity fields (§3) and
  `metadata`.
- The notebook's own top-level fields (`nbformat`, `nbformat_minor`, `metadata`) are preserved as
  parsed.
- The file is rewritten as pretty-printed JSON with a trailing newline — the shape Jupyter itself
  writes — so a round-trip of an unmodified notebook is stable.

## 5. `cell_type` defaulting, and its insert-time requirement

- **`replace` / `delete`**: omitted means *keep the current cell's `cell_type`*. A supplied value
  changes the cell's type on a replace (its `raw.cell_type` is rewritten); on a delete it is
  meaningless and ignored.
- **`insert`**: `cell_type` is **required**. The captured description says so — *"If using
  edit_mode=insert, this is required"* — and an inserted cell has no current type to default from.
  An `insert` with no `cell_type` is refused with a message saying exactly that, rather than
  guessing `code`. **Note the tension**: the JSON Schema cannot express "required when
  `edit_mode=insert`", so this requirement is enforced in the tool body, not declared in
  `input_schema`. It is honoured because the description states it and a default would be a guess
  the model did not ask for.
- **`raw` cells** are a legal `cell_type` in nbformat but **not** in this tool's `enum`
  (`code` | `markdown`). A supplied `raw` is refused as a schema violation. A `replace` / `delete`
  of an existing `raw` cell still works — the default path preserves the type it did not choose.

## 6. Insert positioning and `edit_mode` default

- **`edit_mode` defaults to `replace`.** Any other value is refused (the enum).
- **`insert` with a `cell_id`** places the new cell **immediately after** the matched cell. The
  captured `cell_id` description says exactly this: *"the new cell will be inserted after the cell
  with this ID"*.
- **`insert` with no `cell_id`** places the new cell **at the beginning** (index 0). The description
  says *"or at the beginning if not specified"*.
- **`insert` never consults `cell_number`** — it is not an input (§2.1). The description's
  *"at the index specified by cell_number"* is unreachable prose; positioning is by `cell_id` only.
- The new cell carries the required `cell_type` (§5), the `new_source`, and — for a notebook whose
  cells carry one — a **freshly generated 4.5+ `id`**: a notebook with ids must not gain an
  id-less cell, which would make the file invalid against its own `nbformat_minor`. Empty
  `outputs` (for `code`) and `metadata: {}` are set; nothing else is invented.

### 6.1 Delete semantics

`delete` removes the cell matched by `cell_id` from the notebook entirely — source, outputs and
metadata with it — and rewrites the file with the remaining cells in their original order. It does
not empty the cell, does not replace its source with `""`, and does not leave a tombstone. The
`new_source` the schema forces the caller to send is discarded (§2.2). Deleting the only cell leaves
a notebook with `"cells": []`, which is legal nbformat.

## 7. Errors and the read gate

- **Read-before-edit.** The notebook must have been `Read` this session — the same shared
  `ReadLedger` `Edit` and `Write` use (`docs/spec/tools/edit-write.md` §1). A `Read` of a `.ipynb`
  records it (#590 §5), so the ordinary flow licenses the edit. Unread → the same byte-pinned
  `NOT_READ` refusal `Edit`/`Write` return.
- **Path scope.** The path must be a `.ipynb` (`notebook::is_notebook_path`) and must lie inside
  the workspace roots the tool is given. A path outside is `Outcome::Denied` (§8).
- **Not a notebook.** A file that `notebook::parse` rejects is an **error here**, not a plain-text
  fall-through: `Read` may degrade to text, but an *edit* has no correct text interpretation of a
  malformed notebook. The message names the path. (This deliberately differs from the read path,
  where the fall-through is the useful outcome; the difference is stated so nobody "harmonises" it.)
- Errors are `Outcome::Error`, fed back to the model.

## 8. Messages (Jack's design — no capture)

No error string for this tool was ever observed, so none is claimed as the reference's. The strings
below are Jack's, and are pinned by the module's tests so they cannot drift silently:

| Situation | Outcome | Message shape |
|---|---|---|
| missing required input | `Error` | `NotebookEdit: missing required \`<name>\`` |
| unknown property (incl. `cell_number`) | `Error` | names the offending property |
| bad `edit_mode` / `cell_type` enum value | `Error` | names the value and the allowed set |
| `insert` without `cell_type` | `Error` | states it is required for `insert` |
| `replace`/`delete` without `cell_id` | `Error` | states `cell_id` is required for the mode |
| `cell_id` not found | `Error` | names the ID and the notebook |
| file not read | `Error` | the byte-pinned `NOT_READ` string |
| path is not `.ipynb` | `Error` | states the tool edits `.ipynb` only |
| notebook does not parse | `Error` | names the path and that it is not a notebook |
| path outside the workspace | `Denied` | the scope refusal |
| success | `Ok` | names the mode, the cell, and the path |

## 9. What is *not* reproduced

- The reference's success and error **bytes** — never captured for this tool (§1). Jack's own
  strings are used and marked as such.
- `execution_count` / output invalidation policy beyond §4's replace-clears-outputs rule, which is
  Jack's design.
- Concurrent edits, and preserving comments/whitespace *inside* a hand-formatted notebook's JSON:
  the file is re-serialised as canonical JSON, so a notebook whose authors hand-formatted the JSON
  is normalised on first edit. Acceptable because nbformat is a JSON document, not a diff target;
  stated so it is not discovered as a surprise.
