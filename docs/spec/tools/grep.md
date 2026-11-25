# Spec: Grep tool — search behavior

**Area:** `area::tools` · **Issue:** #40 (feeds) · **Status:** M2 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** real-gateway runs of the observed CLI entrypoint reading back the transcript's
`tool_use` / `tool_result` / record-level `toolUseResult`.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source read. Fixture: `conformance/fixtures/tools/grep-tool.json`.
> Input schema pinned in `docs/spec/tools/tool-set.md` §2 (`tools/tools.json`).

---

## 1. Input

`Grep` input schema (from `tools.json`): `pattern` (required), plus `path`, `glob`, `output_mode`
(default `files_with_matches`), `-A`/`-B`/`-C` context, `-n`, `-i`, `type`, `head_limit`,
`multiline`, `offset`.

---

## 2. Output modes (observed)

A search of `pattern: "alpha"` across a cwd containing `f.txt`, `g.txt`, `.hidden.txt`,
`sub/s.txt`, and a `.gitignore`d `ignored.txt`:

### 2.1 `files_with_matches` (the **default**)

```jsonc
// tool_result content:
"Found 4 files\n.hidden.txt\ng.txt\nsub/s.txt\nf.txt"
// record toolUseResult:
{"mode":"files_with_matches","filenames":[".hidden.txt","g.txt","sub/s.txt","f.txt"],"numFiles":4}
```

### 2.2 `content`

```jsonc
// tool_result content (file:line:match):
"g.txt:2:alpha here\nsub/s.txt:1:alpha in sub\n.hidden.txt:1:hidden alpha\nf.txt:1:alpha bravo charlie\nf.txt:2:second alpha line"
// record toolUseResult:
{"mode":"content","numFiles":0,"filenames":[],"content":"<the same lines>","numLines":5}
```

### 2.3 `count`

```jsonc
// tool_result content (file:count lines) + a trailing summary:
"g.txt:1\nsub/s.txt:1\n.hidden.txt:1\nf.txt:2\n\nFound 5 total occurrences across 4 files."
// record toolUseResult:
{"mode":"count","numFiles":4,"filenames":[],"content":"g.txt:1\n…","numMatches":5}
```

Note: `count`'s `tool_result` appends `"\n\nFound N total occurrences across M files."`, and
`numMatches` lives on `toolUseResult`.

---

## 3. Ignore / hidden-file semantics (observed)

Against the same tree (`.gitignore` contains `ignored.txt`; `ignored.txt` contains `alpha`):

| Query | Files matched | Meaning |
|---|---|---|
| `{pattern:"alpha"}` (default) | `.hidden.txt, g.txt, sub/s.txt, f.txt` (**4**) | **respects `.gitignore`** — `ignored.txt` excluded; **hidden files are NOT skipped** (`.hidden.txt` included) |
| `{pattern:"alpha", glob:"*.txt"}` | `.hidden.txt, g.txt, ignored.txt, sub/s.txt, f.txt` (**5**) | an **explicit `glob` included the `.gitignore`d file** |

**Consequence for Jack:** default search **honors `.gitignore`** and **does not skip hidden files**;
an explicit `glob` widened the result set to include a gitignored file. The exact rule behind the
glob/ignore interaction is **not fully characterized** — see §5. Do **not** grade #40's ignore-file
acceptance beyond what this table establishes.

---

## 4. Result shape summary

| mode | `tool_result.content` | `toolUseResult` |
|---|---|---|
| `files_with_matches` | `Found N files\n<file per line>` | `{mode, filenames:[…], numFiles}` |
| `content` | `<file>:<line>:<match>` lines | `{mode, numFiles:0, filenames:[], content, numLines}` |
| `count` | `<file>:<count>` lines + `\n\nFound N total occurrences across M files.` | `{mode, numFiles, filenames:[], content, numMatches}` |

`numFiles` means "files matched" only in `files_with_matches`/`count`; it is `0` in `content` mode.

---

## 5. Not reproduced / open questions

- **Ignore precedence / opt-out** — the exact rule when `glob` and `.gitignore` disagree (the glob
  case *included* a gitignored file); whether there is an explicit opt-out param; `.ignore` vs
  `.gitignore` precedence.
- **`head_limit`**, `offset`, and how they cap/`truncated` the result. The *cut* semantics are
  still unobserved; what Jack defines is the order they cut (next bullet).
- **`-n` / `-A`/`-B`/`-C` context** interplay with `content` mode (the line numbers above may be
  the default, not `-n`).
- **`type`**, `multiline`, `-i` case-insensitivity.
- **Ordering** of the matched files — *observed* as "not obviously sorted; possibly mtime". This
  remains an **observation**, not a contract: Jack **defines** its own order below.
- **No-match** output for each mode (only `files_with_matches` no-match was seen for Glob; Grep's
  no-match string is not pinned here).

---

## 6. Result order — **defined by Jack** (#625), not observed

The observed CLI's order is uncharacterized (§5), so this section defines Jack's rather than
reproducing one. It is a **total** order, applied at collection so that `offset`/`head_limit` slice
an ordered sequence:

1. **path** ascending — the rendered display string (`path` relative to the search root, as the
   result prints it), not `Path`'s component-wise `Ord`;
2. then **line number** ascending;
3. then **byte offset** within the file ascending.

The third key is what makes the order total: in `multiline` mode two matches can share a line, and
their text can even be identical, so `(line)` alone still ties. Byte offset is unique per match.

Why this is a definition and not a parity risk: no executed fixture pins order — the
`invoke-grep-*.meta.json` cases compare with `"contains"` and record that "the full match set is not
stable", and `grep-tool.json` has no `.meta.json` sidecar so it is never run. A defined order also
makes `offset` an actual paging cursor, which an offset into an unordered walk never was.
