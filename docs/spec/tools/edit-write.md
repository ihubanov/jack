# Spec: Edit & Write tools — behavior

**Area:** `area::tools` · **Issue:** #41 (feeds) · **Status:** M2 observation
**Reference under test:** `claude-local` @ `77c0428`
**Oracle:** real-gateway runs, reading the transcript's `tool_use` / `tool_result` /
record-level `toolUseResult`. No reference source read. Fixture: `tools/edit-write.json`.

> **Load-bearing for #41 parity:** the three error strings and the two success strings below are
> byte-exact — a builder must not infer them.

---

## 1. Read-before-edit / read-before-write (the gate)

Both `Edit` and `Write` **refuse to touch a file that has not been `Read` this session**:

```jsonc
// tool_result: is_error=true
"<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>"
// toolUseResult (string):
"Error: File has not been read yet. Read it first before writing to it."
```

**Observed:** `Edit` on `g.txt` (not read) → this error; `Write` on an existing `existing-unread.txt`
(not read) → the **same** error. A `Write` to a **new** file does **not** need a prior read (§3.1).

### 1.1 What a read licenses (Jack-specific, not in the reference)

The gate is on **what was shown**, not on the path (#780 note 44197). A whole-file `Read` licenses
any later write of that file. A **ranged** `Read` (`offset`/`limit`, or a file cut by the 2,000-line
default cap) licenses only the lines it displayed: an `Edit` whose `old_string` occurs anywhere
outside the shown range takes the §1 refusal, because that is text the model has not been shown.

- `Write` replaces the whole file, so **any** read of it licenses the write (a window included).
- `Edit` with `replace_all` needs **every** occurrence inside a shown range.
- An `old_string` that occurs nowhere is refused by §2.2, not by this gate.
- A zero-line selection (an `offset` past the end) and an empty file are whole-file claims.
- A needle ending in `\n` occupies the line that newline TERMINATES, not the one after it — so
  editing a window's last line is licensed, which a naive newline count would refuse.
- A successful `Edit` **moves the record with the text**: shown ranges after the change shift by the
  line delta, and the rewritten text licenses its own new range. Without that the first successful
  edit would be what makes the second one refuse, re-opening the re-read loop one edit later.
- The refusal is the byte-pinned §1 string, unchanged; `--debug` logs the match's line(s) and the
  shown ranges.

The ledger is **session-scoped**: a rebuilt tool set (a spawned child, `/resume`, a
re-registration) rejoins it instead of starting empty, so a rebuild — like a transcript fold —
cannot turn a file the session just read back into an unread one. A fresh **process** still starts
empty, which §6 below relies on.

---

## 2. Edit

Input (from `tools.json`): `file_path` (required), `old_string` (required), `new_string` (required),
`replace_all` (bool, default false).

### 2.1 Success

```jsonc
// tool_result content:
"The file <abs-path> has been updated successfully."
// record toolUseResult:
{"filePath":"<abs>","oldString":"present","newString":"now-present",
 "originalFile":"present\n","structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,"lines":[…]}],
 "…": "…"}
```

### 2.2 `old_string` not found

```jsonc
// tool_result: is_error=true
"<tool_use_error>String to replace not found in file.\nString: zzz</tool_use_error>"
// toolUseResult (string):
"Error: String to replace not found in file.\nString: zzz"
```

(`String: <old_string>` echoes the missing needle.)

### 2.3 `old_string` non-unique without `replace_all`

```jsonc
// tool_result: is_error=true
"<tool_use_error>Found 2 matches of the string to replace, but replace_all is false. To replace all occurrences, set replace_all to true. To replace only one occurrence, please provide more context to uniquely identify the intended match.</tool_use_error>"
// toolUseResult (string):
"Error: Found 2 matches of the string to replace, but replace_all is false. …identify the intended match."
```

---

## 3. Write

Input (from `tools.json`): `file_path` (required), `content` (required).

### 3.1 New file (no prior read needed)

```jsonc
// tool_result content:
"File created successfully at: <abs-path>"
// toolUseResult:
{"type":"create","filePath":"<abs>","content":"hello","structuredPatch":[],"originalFile":null}
```

### 3.2 Existing file, already read

```jsonc
// tool_result content:
"The file <abs-path> has been updated successfully."
// toolUseResult:
{"type":"update","filePath":"<abs>","content":"overwrite",
 "structuredPatch":[{"oldStart":1,"oldLines":4,"newStart":1,"newLines":1,"lines":["-alpha","-bravo","-charlie","-delta","+overwrite","\\ No newline at end of file"]}],
 "…":"…"}
```

### 3.3 Existing file, not read

Same gate as §1 (`<tool_use_error>File has not been read yet…</tool_use_error>`).

---

## 4. Result summary (byte-exact strings)

| Tool | Case | `tool_result.content` | is_error |
|---|---|---|---|
| Edit | not read | `<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>` | true |
| Edit | old absent | `<tool_use_error>String to replace not found in file.\nString: <old_string></tool_use_error>` | true |
| Edit | non-unique | `<tool_use_error>Found N matches of the string to replace, but replace_all is false. …</tool_use_error>` | true |
| Edit | success | `The file <path> has been updated successfully.` | false |
| Write | new | `File created successfully at: <path>` | false |
| Write | existing+read | `The file <path> has been updated successfully.` | false |
| Write | existing+unread | `<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>` | true |

`toolUseResult` is a **string** `"Error: …"` on errors; an **object** (`structuredPatch`, `originalFile`,
`oldString`/`newString` for Edit; `type:"create"|"update"` for Write) on success.

---

## 5. Not reproduced / open questions

- **When is a file "read"?** (whole-file vs any `Read`; does a partial `offset`/`limit` read satisfy
  the gate?) — not established.
- **`replace_all: true`** success shape; overlapping matches.
- **`structuredPatch`** exact `lines` for multi-hunk edits.
- **`originalFile`** on large files (truncation).
- **Edit/Write** concurrency (two writers), and idempotence.

---

## 6. What the conformance suite executes

| Spec row | Fixture | Status |
|---|---|---|
| §1 read-before-write gate | `tools/invoke-write-unread.meta.json` | **active** |
| §1 read-before-edit gate | `tools/invoke-edit-notread.meta.json` | **active** |
| §2.2 `old_string` absent | (payload only — `tools/edit-write.json`) | not activated |
| §2.3 non-unique | (payload only) | not activated |
| §2.1 Edit success | `tools/invoke-edit-success.meta.json` | **pending** — see below |
| §3.1 Write new file | `tools/invoke-write-new.meta.json` | **active** (workspace-isolated) |
| §3.2 Write existing+read | (payload only) | not activated |

**The Edit-success path is unreachable through the single-tool surface, measured not assumed.**
`jack --invoke-tool` builds a fresh tool set per process (`crates/jack-cli/src/main.rs:1622`), so
the shared read-ledger is empty and `Edit` always takes the §1 refusal — invoking it on a file
that exists and was never read returns `<tool_use_error>File has not been read yet…</tool_use_error>`,
never the §2.1 success string. Activating that row needs a turn-level driver that performs
`Read → Edit` in one process (or a seam that seeds the ledger); the reference bytes are already
captured in `tools/edit-write.json` (`edit.success`).
