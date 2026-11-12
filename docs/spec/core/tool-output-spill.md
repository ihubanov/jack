# Spec: huge tool output spills, and the cut is marked (#544)

**Area:** `area::core` · **Issue:** #544 · **Contract:**
`docs/spec/core/context-window-contract.md` §2.1 · **Status:** **absent** — no tool marks its cut, and
three of four return unbounded (measured below) ·
**Register:** none (Jack's own tool-result shaping)
**Anchor:** every `file:line` re-read at `dd302a3e` for this page. **One cite in the issue brief did
not match the tree and is corrected here** (§1 A).

> **Clean-room:** Jack behaviour only. No reference source was read and no reference CLI was
> launched. See §3 for the one page in the tree that *is* a reference observation and how this page
> differs from it.

**This page does not restate the contract.** §2.1 pins the requirement (spill to disk with path +
bounded preview, mark every truncation). This page pins the **mechanism per tool**, and the
observation that would have caught the incident.

---

## 1. Where the cut happens today — what is a real bound and what is not

Four tools can return more than they return. Each fails §2.1 **differently**, which is why a
general fix is needed rather than one patch.

### A. Foreground `Bash` — no bound at all

Two drain threads accumulate the child's output into a growing `Vec` and send it whole:

- `bash.rs:915`, `:918` — `let mut buf = Vec::new();`, `stdout` drain; `:933` for `stderr`
- `:939` — `buf.extend_from_slice(&chunk[..n])` on every chunk
- `:1024` — `let stdout = String::from_utf8_lossy(&out_bytes.unwrap_or_default())`, **the whole buffer**

There is **no foreground size cap anywhere**. The only size constants in the file are
`BACKGROUND_TAIL_LINES = 120` (`:670`) and `BACKGROUND_TAIL_BYTES = 8 * 1024` (`:672`), and both are
used exclusively by the background tail (`read_tail`, `:836-845`).

**Correction to the brief:** `bash.rs:850` is `fn run(...)`, the function's **signature** — not a
cap. The `:915`/`:933` "drain buffers" are not bounds either; they are the accumulation that *causes*
the unboundedness. The honest statement is that foreground `Bash` has **no cut at all**, so this page
does not cite a line as though one existed.

### B. `Read` — a real bound, silently applied

- `DEFAULT_LIMIT = 2000` (`read.rs:29`), documented as the value the tool description is generated
  from "so the guidance cannot promise a cap the reader does not enforce" (`:27-28`)
- `:198-204` — `limit` from input or `DEFAULT_LIMIT`, then `.take(limit)` on the selected lines

**This is a genuine bound.** Its defect is different and worse for the contract: the model-facing
`content` is `numbered` (`:221-222`), the joined slice, with **no marker that anything was omitted**.
`totalLines` *is* computed and placed in `data` (`:228-230`), but `data` is transcript metadata, not
the text the model reads. **A 33,417-line file reads exactly like a 2,000-line file** — the model has
no way to know it saw a window.

### C. `Grep` — no bound, and a schema that lies

`head_limit` and `offset` are **declared in the schema and never read**:
`grep.rs:106-107` are the schema strings; a whole-file grep for both identifiers returns only those
two schema lines plus a doc comment at `:23`. `call()` (`:112`) takes `pattern` and `output_mode` and
never consults either. `format_outcome` (`:244`) joins every hit with no marker.

So the tool **advertises a limit it does not implement**. That is a worse failure than absence,
because the model requests a bounded search and is silently given an unbounded one.

### D. `Glob` — no bound, and a false claim

`glob.rs:122` hardcodes `"truncated": false` in every result, and the tool never truncates. The field
is not merely unset — it **positively asserts completeness** on an unbounded result.

### E. Background work — the one path that already does it right

Not a fifth defect; the opposite, and Jack's own precedent for the required shape:

- `output_path = dir/{id}.log` (`bash.rs:707-716`)
- the model is told `Output is being written to: <path>` (`:794-799`)
- on completion: `"Command {status}: {command}\nFull output: {path}\n--- output tail ---\n{tail}"`
  (`crates/jack-tools/src/lib.rs:103-108`)
- the tail is bounded byte-first then line-first (`read_tail`, `bash.rs:836-845`)

**This is the shape §2 requires and the reason it is achievable in this codebase** — it is Jack's own
wiring, not a borrowed design. One honest gap: the tail itself carries **no marker saying it is a
tail**, so a `--- output tail ---` head is the only cue. The required shape below closes that.

---

## 2. The required shape of a spilled result

Stated as **behaviour Jack must exhibit**, on Jack's own terms — not as a rendering of any other
product's output.

### The three parts

1. **A path the model is told.** The full payload is written to a file, and the tool result names
   that path in the text the **model** sees — not only in `data`.
2. **A bounded preview.** The model receives a bounded prefix (or, for a tail-shaped tool, a bounded
   tail) of the payload — bounded **in bytes first, then lines**, so one enormous line cannot bloat
   the fold (the ordering `read_tail` already uses, `bash.rs:833-844`).
3. **A marker that says plainly the output was cut**, carrying the path and the original size.

### What the marker must carry

- **That it was cut** — stated, not implied.
- **The path** — so the model can issue a follow-up read and get the remainder.
- **The original size and/or the budgeted counts**, so the model can size its follow-up: the line
  counts for a line-windowed tool ("showing lines 1–2000 of 33,417"), the hit counts for a search
  ("N more results omitted"), the byte size for a stream.
- **Matchable as a named constant**, following the standing precedent in the tree
  (`RESIDENT_EVICTED_TAG`, `crates/jack-dynmem/src/resident.rs:89`, matched by a test) — so a test
  asserts the marker's presence without parsing prose.

### What must be ABSENT

1. **A size-capped result with no marker.** This is `Read` today (§1 B): a real bound, silently
   applied.
2. **A marker that names a path which does not exist.** A marker is a promise; a path that was never
   written, or was cleaned up before the turn ended, makes the promise false and is strictly worse
   than an honest "cut, remainder unavailable". *A marker must not promise retrieval it cannot
   deliver* — the same rule `image-paste-budget.md` §3 applies to a dropped payload.
3. **A field positively asserting completeness on a cut result.** `Glob`'s hardcoded
   `"truncated": false` (§1 D) is the canonical instance: it does not merely omit the fact, it
   contradicts it.
4. **A schema promising a limit the implementation ignores.** `Grep`'s `head_limit` (§1 C).

### The one shape that is NOT required

**Spilling must not be a fallback that only fires on enormous output.** For a line-windowed tool the
marker is required on **every** windowed read, not only ones over some byte threshold — because the
injury is the *silence*, not the size, and a 33,417-line file windowed at 2,000 is exactly the case
where the model most needs to know. Spill-to-disk may be size-triggered; **marking must not be.**

---

## 3. The contamination to avoid: `docs/spec/tui/tool-result-truncation.md`

There is a page in this tree, `docs/spec/tui/tool-result-truncation.md` (#199), which is an
**observation of the reference CLI** — its own header says so: *"Clean-room reference material. Every
claim is an observation of the running binary; no reference source was read"* (`:3-9`), and its §2 is
explicitly marked *"Jack design (NOT an observation — stated separately)"* (`:50`).

**This page does not inherit its shapes.** Specifically:

- That page records a `<persisted-output>` block and an `exceeds maximum allowed size` refusal as
  **what the reference CLI does**. Those are **observations of another product**, not Jack's
  requirements. §2 above therefore specifies the three parts Jack must exhibit — path, preview,
  marker with counts — **without** adopting those strings or that block syntax. If Jack's
  implementation later chooses a similar block, that is a Jack decision, and it is not required by
  this page.
- That page's scope is **the TUI's rendering** of an already-received result (#199, `jack-tui`), plus
  a Jack bug in `strip_read_gutter`. **This page is the opposite end of the pipe**: what the tool
  *returns to the model*. They are adjacent and must not be conflated — a faithful *renderer* of an
  unmarked, unbounded result still fails §2.1.

Where I use anything from that page, it is marked as an observation, and I used exactly one fact from
it — that the observed CLI caps tool results rather than passing them whole — which is **not** a
requirement on Jack and does not appear in §2.

---

## 4. The observation, and the incident it must catch

### The incident (measured, from the issue record)

From the lanes' `--debug` logs, as recorded on #544: **348,552-token post-fold tails at a 50,000 cap
— 11 messages where one tool result carried 348k tokens (1.7× the declared 200k window), and 67
folds had a single item over the cap. Nothing told the model that result was cut.**

(*Provenance: this figure is on issue #544, sourced from the lanes' `--debug` logs. It is not
recorded anywhere in this repo — I grepped `docs/` and `conformance/` and found no artifact — so it
is cited as an issue-supplied measurement, not as something this page verified independently.*)

### The observable that would have caught it

The test must target **the incident**, not the implementation, so it is stated as a property of the
request, not of any tool:

> **No message in an assembled request may carry a single tool result whose content alone exceeds the
> per-item share of the window, unless that result carries a spill marker naming a path and its
> original size.**

That single assertion catches the incident (348k in one result at a 200k window ⇒ violation), catches
`Read` (§1 B: bound applied, no marker ⇒ violation), and catches a future tool added without marking.
It is stated **over the assembled request**, so it holds for every tool at once and does not need to
be re-derived per tool.

The concretely writable form, needing **no live model call**:

- Build a result whose content alone is over the window share, run it through the assembly, and
  assert the request contains **a marker and a path** and **not** the full payload.
- For `Read`: assert the model-facing text contains the omitted-count marker when
  `totalLines > limit` — a unit test on the tool, no provider needed.
- For `Glob`: assert the field is no longer hardcoded `false` — i.e. that it is **absent or true when
  truncation occurred**, and `false` only when the list is genuinely complete.

### What needs a live call

**Nothing in §4.** Every assertion is on request bytes or tool output text. The only unverifiable
question is whether a real provider would have accepted the payload — which is not this page's claim
(§6).

---

## 5. No conformance fixture — and why that is deliberate

**No fixture pins this behaviour.** There is no marking behaviour at the anchor to pin: §1 shows
three tools with no marker and one with no bound at all. A fixture recorded now would freeze
**today's silence** — an unmarked 2,000-line `Read`, an unbounded `Bash`, a `"truncated": false` — and
encode that absence as **expected output**. A later fix would then have to defeat a golden file that
asserts the defect.

The §4 assertions are written as **test clauses** in this page instead. Once a marker exists its
exact rendering becomes fixture-worthy; until then the only honest artifact is the marker's required
content, pinned as spec text.

---

## 6. What cannot be measured without a live provider call

- **Whether the preview bound is small enough for a real window.** The bound is a policy; how a
  provider counts those bytes is not observable in-process. This page pins the *shape* (bounded
  preview + path + counts), not a byte value.
- **Whether the model actually issues the follow-up read.** This page proves the path and counts were
  **shown**, never that the model **used** them — the contract §5 limit, cited not restated.
- **Whether a provider would have accepted the unspilled payload.** Not claimed.

---

## 7. Excluded by ruling

Compaction, collapse and snip are not recovery or shaping paths (H-04 `WONT`
`docs/harness-implementation-plan.md:69`; H-29 WONT `:125`; H-65/H-66 register `TODO` `:71`,`:72`).
For this page specifically: an oversized result may be **spilled to disk and previewed with a
marker**. It may **never** be summarised into prose, sampled down, or replaced by a description of
what it probably contained. Spill preserves the original at a path; the excluded paths destroy it.

---

## 8. Status ledger at the anchor

| Tool | Bound today | Marked | Proof |
|---|---|---|---|
| Foreground `Bash` | **none** | n/a | accumulate `:915`,`:939`, whole buffer `:1024`; no foreground cap |
| `Read` | **yes**, 2000 lines | **no** — `totalLines` in `data` only | `:29`, `:198-204`, `:221-233` |
| `Grep` | **none**; `head_limit` schema-only | **no** | schema `:106-107`, never read; `format_outcome` `:244` |
| `Glob` | **none**; asserts `false` | **no — false claim** | `:122` |
| Background | **yes** (tail) + path | partial (head line only) | path `:794-799`, tail `:836-845`, render `lib.rs:103-108` |

**One-line status: one tool bounds silently, three do not bound at all, and only background work
spills — so the exemplar and the defect live in the same file.**
