# Spec: Read & Glob tools — behavior

**Area:** `area::tools` · **Issue:** #39 (feeds) · **Status:** M2 observation
**Reference under test:** `claude-local` @ `77c0428`
**Oracle:** real-gateway runs, reading the transcript's `tool_use` / `tool_result` /
record-level `toolUseResult`. No reference source read. Fixture: `tools/read-glob.json`.

---

## 1. Read

Input (from `tools.json`): `file_path` (required), `offset`, `limit`.

### 1.1 Success — a text file

`Read ./f.txt` where `f.txt` is `alpha\nbravo\ncharlie\ndelta\n` (4 lines + trailing newline):

```jsonc
// tool_result content = cat -n style, PLUS a trailing <system-reminder> block:
"1\talpha\n2\tbravo\n3\tcharlie\n4\tdelta\n5\t\n\n<system-reminder>…conformance/CLAUDE.md…</system-reminder>"
// record toolUseResult:
{"type":"text","file":{"filePath":"<abs>","content":"alpha\nbravo\ncharlie\ndelta\n",
                       "numLines":5,"startLine":1,"totalLines":5}}
```

**Two different forms:** `tool_result.content` is **numbered** (`<n>\t<line>`); `toolUseResult.file.content`
is the **raw** slice (no numbers). `totalLines` counts the phantom line 5 (the trailing newline);
`numLines` is 5 for a 4-line file (same off-by-one — record it, don't "fix" it).

### 1.2 With `offset` / `limit`

`Read ./f.txt offset=2 limit=2`:

```jsonc
// tool_result content:
"2\tbravo\n3\tcharlie\n\n<system-reminder>…</system-reminder>"
// toolUseResult:
{"type":"text","file":{"filePath":"<abs>","content":"bravo\ncharlie","numLines":2,"startLine":2,"totalLines":5}}
```

Numbering starts at `offset`; `content` is the raw `[offset, offset+limit)` slice; `startLine`=`offset`.

### 1.3 Missing file

```jsonc
// tool_result: is_error=true, content:
"File does not exist. Note: your current working directory is <cwd>."
// toolUseResult (string):
"Error: File does not exist. Note: your current working directory is <cwd>."
```

### 1.4 Empty file

```jsonc
// tool_result content (a warning system-reminder is the content):
"<system-reminder>Warning: the file exists but is shorter than the provided offset (1). The file has 1 lines.</system-reminder>"
// toolUseResult:
{"type":"text","file":{"filePath":"<abs>","content":"","numLines":1,"startLine":1,"totalLines":1}}
```

Not an error (`is_error` absent/false); the empty case yields a warning reminder as content.

---

## 2. Glob

Input (from `tools.json`): `pattern` (required), `path`.

### 2.1 Match

`Glob pattern="*.txt"` (cwd has `f.txt`, `g.txt`):

```jsonc
// tool_result content (newline-separated relative paths):
"g.txt\nf.txt"
// toolUseResult:
{"filenames":["g.txt","f.txt"],"durationMs":129,"numFiles":2,"truncated":false}
```

### 2.2 No match

```jsonc
// tool_result content:
"No files found"
// toolUseResult:
{"filenames":[],"durationMs":18,"numFiles":0,"truncated":false}
```

### 2.3 Ordering & nondeterminism

- **Order looks like mtime descending** (`g.txt` was written after `f.txt` and listed first). Ties
  not established by the observation (only two files) — Jack **defines** them (see §3a).
  `durationMs` is **nondeterministic** — a fixture/driver must **normalize/ignore it**, never
  assert it.

---

## 3. Not reproduced / open questions

- **Glob sort key** (mtime? name?) on ties and across directories — the *observation* leaves this
  open; Jack **defines** the tie as path ascending (§3a). Absolute vs relative output paths.
- **Read** of a directory, a binary, a **symlink**, and a file > some size (line/token truncation).
- **Read** `numLines`/`totalLines` off-by-one on a file **without** a trailing newline.
- **Glob** `path` param, `**` and brace patterns, `truncated:true` threshold.
- **`Read` relative `file_path` — reference behavior not established; parity now aligned.** The
  reference was probed only with **absolute** paths (the model normalizes `./x` → absolute), so
  whether it accepts a relative `file_path` is **not observed**. Jack **now resolves a relative
  `file_path` against the call's cwd** (jack-core MR !54, `Relates to #46`) — matching the spec's
  `Read ./f.txt` example. The #46 tool driver still **absolutizes** a relative `file_path` before
  invoking (portable), so this gate does not exercise relative resolution; add a dedicated
  relative-path case once !54 is on `main` if we want it gated.

---

## 3a. Glob result order — **defined by Jack** (#625), not observed

§2.3 observes mtime descending; §3 records the tie as unestablished. Jack keeps the observed primary
key and defines the rest, so the order is **total**:

1. **mtime descending** (newest first) — the observed behaviour, preserved;
2. then **path ascending** — the rendered display string (relative to `path`, as the result prints
   it), not `Path`'s component-wise `Ord`.

Equal mtimes are the common case, not an exotic one: a fresh checkout writes hundreds of files
inside one clock tick. Before the tie-break those entries fell through to `read_dir` order —
filesystem hash order, which differs between machines and reshuffles as entries are added or
removed — so `MAX_RESULTS`' 1,000-entry cut picked a readdir-dependent *membership*, not merely a
readdir-dependent order. A total order makes the cut reproducible.

This is a definition, not a divergence: §3 lists the tie as an open question and no executed fixture
pins it, so defining it cannot break parity.
