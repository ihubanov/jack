# Spec: `/takeover` — importing an official Claude Code install into Jack (#558)

**Area:** `area::config` · `area::tools` · **Issue:** #558 · **Status:** behaviour pinned, implementation absent
**Oracle:** the **on-disk layout of an installed official Claude Code on this machine, read only** (no
process launched, no source read), plus Jack's own tree at `d0f5fc01` for the destination side.
**Destination:** Jack's single config home, `JACK_CONFIG_DIR` else `$HOME/.jack`.

> **Naming exception — operator ruling, Ivo 2026-11-12.** Public Jack may name **Claude Code**, its
> **source paths**, its **format names** and its docs **for this importer only**. It is a deliberate,
> limited hole in the no-vendor-wording rule (`ops/publish-voice-gate.sh`, denylist term `claude`),
> not a loosening of it. Every byte of it must be attributable to this importer: if a reviewer cannot
> trace a literal to `/takeover`, it does not belong in the tree.
>
> **This page is inside the exception.** `docs/spec/` is pruned from the public export
> (`ops/publish-exclude.txt:73`), so naming the product here is both permitted and invisible to the
> export gate — exactly as `docs/spec/agents/bundled-commands.md` and
> `docs/spec/config/config-resolution.md` already do. What **ships** is the code, and §8 pins how the
> code carries the literal.
>
> **Clean-room.** This page records an **installed product's on-disk format**, read directly from
> this machine's filesystem. No reference source was read and no reference CLI was executed for it.
> Where a claim comes from that observation it says so (§2). Jack behaviour is pinned on Jack's own
> terms; nothing here is a transcription of another tool's implementation.

---

## 1. What the command is for, and the one rule that decides everything below

`/takeover` answers one question: *a user has work in an official Claude Code install; how do they
continue it in Jack?* The answer is a **copy**, in one direction.

**Nothing live transfers.** That phrase is the ruling's, and it is load-bearing in three separate
places, which is why it is stated once here rather than re-derived in each section:

1. **The source is read-only** (§4) — never written, never locked, never migrated in place.
2. **No process state crosses** — a live session registry entry is *live*, and live is exactly what
   does not transfer (§5.4). What crosses is a finished transcript.
3. **Nothing keeps running** — the import writes files and exits. It starts no proxy, spawns no
   child, and leaves no daemon behind. A `--resume` afterwards is an ordinary Jack resume against
   ordinary Jack files.

**Subcommands:** `detect` · `config` · `session [<uuid>|latest|list|info]`
**Options:** `--dry-run` · `--force` · `--project-only` · `--global-only` · `--root DIR`

**Severity is P1 because a shipped prompt already promises this.** `SESSION_TAKEOVER_SUBAGENT_PROMPT`
(`crates/jack-core/src/agents.rs:844`+) instructs an agent to run `takeover detect`, `takeover session
list`, `takeover session info <uuid>`, `takeover config`, `takeover config --project-only` and
`takeover session <uuid|latest>`. **Every one of those is a command that cannot parse today** — the
subcommand enum carries `Auth`, `Sage`, `Mcp`, `Agents`, `Plugin`, `Herdr`, `Stop`, `Wipe` and no
`Takeover` (`crates/jack-cli/src/main.rs:848,858,867,877,901,910,924,931`), and `crates/jack-cli/src/slash.rs`
has no `takeover`. The prompt is the requirement; the binary is the gap.

---

## 2. The source layout — observed, and what may be copied

**Observation (this machine, read only).** The install's config home holds both files and
directories. Counts are entries at the time of observation; they are given to show scale and to
establish which of these a user's work actually lives in, not as expected values.

| Path | Kind | Contents observed | Takeover duty |
|---|---|---|---|
| `.claude.json` | file, `$HOME` **outside** the config dir | 107 top-level keys: `projects` (149), `mcpServers` (9), `oauthAccount` (21), `userID`, `machineID`, and ~90 UI/telemetry caches (`tipsHistory`, `skillUsage`, `toolUsage`, `cachedGrowthBookFeatures` at 1256 entries) | **excluded** except `mcpServers` — see §10 |
| `agents/` | dir | 4 entries; each `*.md` = YAML frontmatter (`name`, `description`, `tools`, `model`, `color`) + markdown body | **copy** |
| `skills/` | dir | 18 entries; each a directory with `SKILL.md` (frontmatter `name`, `description`, `argument-hint`, `allowed-tools`) + `references/` | **copy** |
| `hooks/` | dir | 2 entries, executable `.sh` (e.g. `dispatch-guard.sh`) | **copy**, path-rewritten |
| `commands/` | dir | **absent at top level on this machine** | **copy if present** |
| `plugins/` | dir | `installed_plugins.json`, `known_marketplaces.json`, `marketplaces/`, `cache/`, `store/`, `data/`, `synced/`, `blocklist.json` | **excluded** — a plugin set is a separate surface with its own spec |
| `projects/<slug>/<uuid>.jsonl` | dir tree | 105 project dirs; one holding 3690 transcripts | **copy**, per §5 |
| `sessions/<pid>.json` + `<pid>.<hash>.key` | dir | 62 entries; keys `pid`, `pidDomain`, `procStart`, `sessionId`, `status`, `bridgeSessionId`, `messagingSocketPath`, `startedAt` | **excluded** — live registry, §5.4 |
| `.credentials.json` | file, 912 B | secret | **excluded, never read for content** |
| `settings.json`, `settings.local.json` | files | 13 top-level keys incl. `permissions`, `hooks`, `env`, `enabledPlugins` | **excluded** from this page's scope — §12 |
| `settings.json.bak-*` (9 variants) | files | backup copies | **excluded** |
| `history.jsonl` (6.8 MB), `shell-snapshots/` (243), `paste-cache/` (91), `file-history/` (84), `session-env/` (416), `telemetry/` (67), `debug/`, `daemon*`, `jobs/`, `tasks/`, `plans/`, `state/`, `notes/`, `transcripts/`, `uploads/`, `cache/`, `backups/`, `downloads/`, `feedback/`, `ide/`, `teams/`, `mcp-servers/` | mixed | internal caches and runtime state | **excluded** — §10 |

**Source root resolution, and `--root`.** The default source root is the install's own config home:
`$CLAUDE_CONFIG_DIR` if set, else the first READABLE layout under `$HOME` among, in order,
`~/.claude` then `~/.claude-local`. **Observed on this machine:** the directory present is `~/.claude`,
and the same env-var-first rule is what `docs/spec/config/config-resolution.md` §1 records for the fork
under test (there defaulting to `~/.claude-local`) — same mechanism, different default directory name.

**Both layouts are probed (#587).** The importer serves one Jack, and the install it is reading may be
either layout, so a single hard-coded name would silently report "source root missing" on the other.
The order is deliberate: the official name is probed **first**, so an install carrying both keeps the
meaning it had before #587, and the renamed layout is the fallback. `detect` prints **which** layout it
used (`from the official layout` / `from the renamed layout`), never a bare "default" that would hide
the choice, and it is a fact the operator acts on: it decides whether the tree being read is the one
they expect. When neither exists, the FIRST name is reported so the error names the layout that was
expected. `--root DIR` overrides all of this outright and is the only way to point `takeover` at a
copy, a backup, or a second install; the env override sits between them, exactly as before.

**Two `claude.json` files, and this is a trap.** The observation found `.claude.json` **inside** the
config dir (61 KB, stale) *and* `.claude.json` in `$HOME` (440 KB, current). An importer that globs
the config dir for `*.json` picks the stale one. The state file's location is `$HOME/.claude.json`,
beside the config dir, not inside it — and §10 excludes it from the copy anyway.

---

## 3. The CLI surface

### 3.1 Shape

```
jack takeover detect    [--limit N] [--root DIR]
jack takeover config    [--dry-run] [--force] [--project-only | --global-only] [--root DIR]
jack takeover session                [--root DIR]
jack takeover session <uuid|latest>  [--dry-run] [--force] [--root DIR]
jack takeover session list           [--limit N] [--all-projects] [--root DIR]
jack takeover session info <uuid>    [--root DIR]
jack takeover merge     [--dry-run] [--accept all|none|NAMES] [--session <uuid|latest>] [--root DIR] [--rollback]
```

A bare `session` is the interactive picker when stdout is a TTY, and otherwise the same listing
`session list` prints (§3.7). It is not a usage error: the operator's least-informed invocation must
not be the one that fails.

**In-session only (#736):** `/takeover` with no words prints short help — what the command does, the
three verbs, and `detect` as the next step. It does NOT run `detect`. Recon stays the always-first
*command* (§3.2) and `jack takeover` still requires an explicit verb; the in-session spelling differs
because the operator is already inside a session, so the least-informed keystroke must orient rather
than perform the one operation that lists every session in the source install. The help is a static
string, so it cannot drift back into a dump.

`--project-only` and `--global-only` are **mutually exclusive**; supplying both is a usage error and
does nothing. They are meaningful only for `config`: `--project-only` narrows to the repository's own
config, `--global-only` to the config home's.

`--limit N` applies to the two verbs that LIST (`detect`, `session list`) and is a usage error
anywhere else, so it cannot silently no-op. Omitting it lists **every** session (§3.2).

`--all-projects` likewise applies only to the verbs that list, and only changes the **in-session**
view (§3.8). A CLI run lists every project already, so it accepts the flag and is unaffected by it
rather than refusing a word that is meaningful one screen away.

### 3.2 `detect` — recon, and it is always the first command

`detect` answers, without writing anything:

- whether the source root exists and is readable;
- which importable config categories are present, **counted** (`agents`, `skills`, `commands`, `hooks`);
- the session list — for each session, its id, human name, last-modified time, transcript size in
  human units, and recorded cwd, **newest first** (§3.6).

`detect` performs **no writes anywhere** and is not affected by `--dry-run` (it is always a dry run).
Its output must be sufficient for an agent to choose its next command without a second call: the
subagent prompt says *"ALWAYS run `detect` first and base your actions on what it reports."*

### 3.3 Exit codes and streams

| Code | Meaning |
|---|---|
| `0` | The requested action succeeded — **including "there was nothing to import"**, which is a finding, not a failure |
| `1` | The action failed: source root missing or unreadable, a transcript unparseable, a destination write refused, `--force` not given where it is required |

Diagnostics go to **stderr**; the values a caller acts on (counts, the resume line of §7) go to
**stdout**. An error leaves stdout empty — Jack's existing session-argument contract
(`docs/spec/session/session-store.md` §5) already promises this, and a takeover that printed a
resume line *and* exited `1` would hand a caller a command that cannot work.

A malformed invocation (unknown `session` verb, both `--project-only` and `--global-only`) is a clap
parse error and exits as every other Jack subcommand does; that is inherited, not decided here.

### 3.4 `--dry-run`

`--dry-run` performs **no writes anywhere** — not the destination tree, not a temporary file, not a
backup. It reports, per item, the action it *would* take (`would create` / `would overwrite` /
`skip`), the destination path, and the reason for a `skip`. A `--dry-run` that has to create a
staging directory to report accurately is a bug, not an implementation detail.

**A dry run must be distinguishable from an import that happened (#736).** The verb is therefore
tense-dependent and the two runs do not share one: a `--dry-run` row reads `would create <path>`,
while the run that really imported the same item reads `created <path>`. The tense is the claim —
`created` says a write occurred and must never appear in a dry run's output. The report also leads
with a whole-block `DRY RUN — nothing will be written` banner, so the mode is read before the
columns rather than inferred by comparing verbs. `skip` and `refused` carry no tense: neither is a
write in any mode. The destination path is printed in BOTH tenses, because where an item lands is
the thing the operator acts on.

### 3.5 `--force`

`--force` overwrites **Jack's own destination only**. It never extends to the source, which is
read-only under every flag (§4), and it never deletes: an existing destination file that is
overwritten is replaced, not merged, and the report says which of the two happened.

Without `--force`, an import that would overwrite an existing Jack file is **refused** (`1`) with the
path on stderr. Silently preferring either side — source-wins or destination-wins — is a data-loss
bug in one direction or the other, so the choice is made by the caller.

### 3.6 The session list never dead-ends

The list is the operator's map of what is importable, so it must not hide rows it knows about.

- **Every session is listed by default.** There is no built-in cap and no `… N more` line standing in
  for rows. A cap that replaces reachable data with a count is a dead end (#589).
- **`--limit N` is the only truncation**, and when it applies the remainder is reported with the exact
  number held back and the flag that lifts it — the rest stays reachable.
- **Newest first**, by transcript modification time, the same rule `-c` / `latest_session_id()` uses
  (§5.3). A tie on mtime breaks on id, so two runs over one tree print the same order.
- **A name is shown when the source recorded one.** Precedence: the user's `custom-title`, an
  `agentName`, an `aiTitle`, a `summary`, then the first non-meta user message. `info` says which of
  these supplied the name, because a title the user typed and a first message are not the same
  confidence. `-` means the session recorded none.
- **A name too long for the column is cut at a word, never mid-word** (#589). The cut is marked with
  `…` and the prefix that fits is kept whole, so `deploy the staging cluster` elides to
  `deploy the staging…` rather than `deploy the stagi…` — a half-spelled word reads as a different
  name, and the name is the field a person picks a session *by*. A name with no space to break at (a
  single hyphenless token) has no boundary to honour and is cut at the width instead of being
  reduced to the marker. `info` and the picker's detail view carry the name in full, so a shortened
  row is always one key from its whole text. The same rule governs the picker's rows (§3.7).
- **Sizes are human units** (`91 MB`, not `91085468`); `info` shows both.

### 3.7 The interactive picker

On a TTY, a bare `session` opens a navigable list over the same rows `session list` prints. Off a
TTY it degrades to exactly that listing — the same rows, never a refusal — so a pipe or a script is
never worse off for the picker's existence.

| Key | In the list | In the detail view |
| --- | --- | --- |
| `↑`/`k`, `↓`/`j` | move one row | — |
| `PgUp`/`PgDn`, `Space` | move a page | — |
| `/` | filter by name, cwd or id | — |
| `i`, `Enter` | open the detail view | import the session |
| `t` | import the session | import the session |
| `Esc` | quit, importing nothing | back to the list |
| `q` | quit, importing nothing | quit, importing nothing |

Two properties are load-bearing:

- **The cursor never reaches a row the operator cannot see.** With a filter on, movement clamps over
  the *visible* rows, so `t` can only ever import a session that is on screen.
- **A key that the picker has no meaning for is swallowed, never leaked behind it** — while the
  picker is open it owns the keyboard.

Importing from the picker runs the same `session <uuid>` path (§5.3), so it prints the same
`jack --resume <id>` line and obeys the same read-only guarantee (§4).

---

### 3.8 Two views of one listing (#736)

`detect` and `session list` render the SAME rows through ONE renderer, in one of two views. The
view is chosen by where the output is going, not by a flag the operator has to remember:

| | **CLI view** (stdout is a pipe/file) | **In-session view** (`/takeover` in the TUI) |
| --- | --- | --- |
| Rows | every session | one page (20) |
| Projects | every project | the current one (cwd-matched) |
| Automated projects | listed | collapsed into a count line |
| Truncation | only via `--limit N` | the page, lifted by `--limit N` |
| Each row | one line | one line |

Why they differ: the CLI is a surface a script reads, so §3.6's "never hide a row" governs it
absolutely. The pane is a view a person reads, over a tree that holds thousands of transcripts (the
reporting operator's held ~3700 automated sessions against a handful of their own), so a pane that
printed all of it buried the operator's own work. Only the DEFAULT narrows — every narrowing is
announced with the exact flag that widens it, so nothing becomes unreachable.

- **The in-session default is the current project.** A row belongs to the project whose recorded
  `cwd` slug matches `project_slug(current dir)`. When nothing is filed there, the pane lists the
  operator's projects anyway and says so, rather than showing an empty pane.
- **Automated projects are collapsed, not hidden.** A project whose recorded `cwd` carries a hidden
  path component is "automated" — a memory plugin's observer transcripts, a dot-directory worktree.
  They render as one count line naming how many sessions and projects were collapsed.
  `--all-projects` includes them. Measured against the reporting operator's tree, this rule caught
  all ~3700 automated sessions and no operator project, so it needs no per-plugin name list.
- **The classification costs one read per project, not per session.** Transcripts are newest-first,
  so the first entry seen for a slug is inspected and its cwd decides the project.
- **`--limit N` caps the listing as a whole**, not each rendered section: the defect was a `--limit
  10` that printed ~20 rows because the cap applied inside each section.
- **An unnamed session shows its project's name, never `-`.** `-` in the name column told the
  operator nothing about which project a row belonged to, and the project is known without reading
  the transcript.
- **Ids are printed verbatim, and rows get their own lines.** This is a property of the SINK, not of
  this module: an in-session report travels as a verbatim block, never as a notice. A notice is one
  dimmed row rendered through `notice::shorten`, which rewrites every uuid-shaped token to `<id>`
  and welds `\n` into spaces — together, that turned the listing into a single `<id>`-riddled
  paragraph and the resume line into `jack --resume <id>`, the two defects reported in #736.

## 4. The read-only guarantee

**The source is never modified. Ever.** Not under `--force`, not under `--dry-run`, not by `detect`.

This is testable as a fact rather than a promise: **a test hashes the source tree before and after
every mode and asserts the hashes are unchanged.** Not "the files we know about" — the whole tree,
including mtimes where the check can get them, because a read that updates an access time or a lock
file is still a write.

Concretely, what "read-only" rules out, so a reviewer can check the code against it:

- no lock file, no `.lock`, no pid file created in the source;
- no in-place migration, no "read then fix up" of any source record;
- no deletion, move or rename, not even of a stale or corrupt item;
- the source is opened for reading, and the only writes in the process target Jack's home.

---

## 5. What each subcommand imports

### 5.1 `config` — agents, skills, commands, hooks

Copies the four config categories from §2 into Jack's home, **project + global** unless narrowed by
`--project-only` / `--global-only`.

The destination side, in Jack's own vocabulary (verified constants, not invented paths):

| Category | Jack destination | Source of truth |
|---|---|---|
| skills | `managed_content_dir()/skills` — `MANAGED_CONTENT_DIR` = `/etc/jack` (`crates/jack-config/src/lib.rs:43`), else `<cwd>/.jack/skills` (`PROJECT_SETTINGS_DIR` = `.jack`, `:45`) | `crates/jack-cli/src/skills.rs:40,42` |
| agents | `<config-home>/agents/` | `crates/jack-cli/src/sage_node.rs:1824` |
| hooks | Jack's hook layer, with `PLUGIN_ROOT_ENVS` (`crates/jack-core/src/hooks.rs`) expanded in commands | — |
| commands | Jack's command surface | — |

**A structural mismatch must be reported, not papered over.** A skill directory is
`<name>/SKILL.md` (+`references/`); an agent is a flat `<name>.md`. If a source item does not have the
shape the destination expects, it is **skipped with a named reason**, never "made to fit" by inventing
frontmatter. The observation found real instances of the awkward cases — a skill whose file is
`SKILL.md.off` (`burp-api`), and a `SKILL.md.bak-20261022` beside its live `SKILL.md`
(`ntfy-notify`) — so the importer must have a rule for a disabled or backed-up item and say it out
loud. The rule: **only the live name is imported** (`SKILL.md`, `<name>.md`); `.off`, `.bak*` and
other sidecars are skipped and listed as skipped.

### 5.2 `session list` / `session info <uuid>`

`list` enumerates importable transcripts: id, human name, last-modified time, size in human units, and
recorded cwd — the same columns `detect` prints (§3.6), plus whether Jack already holds that id. Rows
are newest-first and **every** session is listed unless `--limit N` asks otherwise. `info` is the deep
dive on one: the same fields plus the name's provenance, the byte count alongside the human size, the
record-type counts and the first and last timestamps, so a caller can judge whether the transcript is
complete.

Both are read-only, both exit `0` on an empty source (an empty list is a finding).

### 5.3 `session <uuid|latest>`

Imports one transcript into Jack's session store so `jack --resume <id>` continues it.

`latest` means **the newest transcript by modification time in the source's project directories** —
the same rule Jack's own `-c` / `latest_session_id()` uses (`crates/jack-core/src/session.rs`), so the
two tools agree on what "latest" means instead of each inventing it.

**What crosses:** the transcript records. **What does not:** the live registry (§5.4), and any
destination-side state that has no meaning in Jack.

### 5.4 The live registry, and why `nothing live transfers` forbids it

The observation found `sessions/<pid>.json` beside `projects/<slug>/<uuid>.jsonl`, and the two are
easily confused because both look like "sessions". They are not the same thing:

- `projects/<slug>/<uuid>.jsonl` is a **finished transcript** — an append-only record of what was
  said. It is the thing resume reads.
- `sessions/<pid>.json` is a **live-process registry** — `pid`, `pidDomain`, `procStart`, `status`,
  `bridgeSessionId`, `messagingSocketPath`. It describes processes that are running *now*, on the
  source machine, right now.

**Importing the second is precisely what the ruling forbids.** A pid from another machine is not a
session; it is a stale pointer that would make Jack believe a child is alive when nothing is there.
So `takeover session` reads `projects/` and **never** `sessions/`. This is not a convenience
exclusion — it is the sharpest reading of "nothing live transfers", and a test should assert that no
`<pid>.json` is ever written into Jack's home by this command.

### 5.5 `merge` — the RE-takeover, and why a second pass needs its own rules

`config` adopts an item once. The source install is a live tool the operator keeps using, so a later
`config` finds the destination `exists` and keeps it, while the source item has moved on — every newer
source edit is silently left behind. `--force` is no answer either: it replaces the whole file, so the
runtime preamble, the branch rules and every local fix Jack added go with it. One drops the operator's
work, the other drops Jack's.

`merge` is a **3-way merge** against a pristine base the previous import stored, so both sides move
without either being lost. The rules that fall out, and each is a ruling:

1. **Content, not names or bytes.** The delta is per markdown SECTION, compared against the base. An
   identical filename carrying new content is new content; a filename match is never "already
   current".
2. **The source session is evidence.** `--session` hands that session's recent turns to the resolver
   as the statement of intent behind a delta. It is evidence for a PLACEMENT question; the files it
   describes are still the authority.
3. **Every source layer.** Both config directory names under the project, and a skill from `skills/`
   as well as from `libraries/<name>/SKILL.md` — all landing at their plugin path.
4. **Additive by default.** A clean hunk ports; a section Jack alone has stays; a section the source
   DROPPED is reported for approval and never removed. Nothing Jack-side is lost without the operator
   saying so.
5. **Never a parallel copy.** The run edits the project's `.jack/plugin/` when it has one and
   otherwise REFUSES, naming `config` — a second set of files under `.jack/agents/` would answer to
   the same names and nothing would read it.

**A clean hunk never reaches a model.** Only a section BOTH sides rewrote is a conflict, and only a
conflict reaches the resolver — it answers which section, what text, and why, and is told to preserve
Jack-only blocks. A section it declines stays unapplied and is reported; additivity over guessing.

**`--accept`** is `all` (default), `none`, or a comma-separated name list. It is a flag rather than an
interactive prompt because the pipeline has to run headless; the in-session surface passes the same
value from its picker, so the two cannot disagree.

**The base is what makes a re-run cheap.** After a run the base becomes a faithful copy of what the
SOURCE now says — a section the source dropped leaves the base, a section only Jack owns never enters
it, and an unresolved conflict keeps the OLD base text. Without that, a fresh run re-reports itself
for ever, or a conflict silently overwrites the very text the report promised to keep.

**Adoption is a stage, not a side effect.** Every merged and new item is adopted and then VALIDATED:
the frontmatter parses, every `tools:` name exists, no source-only path survives. The review prints
the adoption diff beside the merge diff, so the operator sees what Jack's own rules changed before
agreeing to it — a failed validation HELDs the item and does not advance its base.

**Order.** The merge, the adoption, the review, then a snapshot, then the writes, then the named
session last (so the conversation lands on the merged items), then the new base. `--rollback` restores
the last real run's snapshot — plugin AND base together, since restoring the plugin alone would leave
a base advanced past the files.

**The gate.** `JACK_TAKEOVER_AGENTIC` gates the WRITE, never the analysis: off, the verb still plans,
`--dry-run` prints the whole report and exits `0`, and a real run refuses by naming the flag so a
merge never becomes a silent replacement for `config`.

---

## 6. The path rewrite

Every embedded absolute path that references the source root is rewritten to Jack's root in the
imported copy. The observed corpus makes this concrete: agent bodies, skill `SKILL.md` prose, and hook
commands all carry absolute paths, and a hook that still points at the source install would fire
against files the user believes they migrated.

**Rule:** an occurrence of the source root prefix is replaced with Jack's config home. Everything
else — relative paths, URLs, unrelated absolute paths — is left byte-identical. The rewrite is textual
and prefix-anchored, not a general path search: a blanket "replace anything that looks like a home
directory" corrupts content, and a rewrite that misses a hook command leaves a live path to the old
install, so the test is that **no imported file contains the source root prefix** after import.

**Idempotence.** Importing twice is not an error and does not double-rewrite: the second import finds
Jack's home where the first left it, and either skips (already-current) or rewrites to the same value.
`--force` makes the second import overwrite; without it, the second import reports `skip`.

---

## 7. The resume line — and the constraint that decides where a transcript lands

On a successful `session` import, the command prints the exact line to continue:

```
jack --resume <session-id>
```

That line must **actually work**. It is the whole point of the command and the reason `nothing live
transfers` is acceptable: the user is handed a real continue, not a file.

**The load-bearing constraint, verified in Jack's own tree.** `--resume <id>` is spelled
`-r, --resume <session-id>` (`crates/jack-cli/src/main.rs:745`) and its lookup is **strictly
slug-scoped**:

```
resume(id)        -> Session::open(..)        (crates/jack-core/src/session.rs:192)
transcript_path() -> project_dir().join("{id}.jsonl")
project_dir()     -> home/projects/{project_slug(&self.cwd)}
project_slug()    -> cwd.to_string_lossy().replace('/', "-")
```

**There is no cross-slug search.** A resume run from cwd *X* looks only in
`projects/<slug(X)>/<id>.jsonl`; if the transcript is under another slug, Jack reports
`No conversation found with session ID: <id>` and exits `1`
(`crates/jack-core/src/session.rs:267`).

Therefore **the destination slug is a correctness decision, not a detail**, and the importer must
choose it deliberately:

1. **Import into the slug of the transcript's own recorded `cwd`**, and print the resume line together
   with the directory to run it from when that cwd differs from the caller's. The printed instruction
   is then `cd <recorded-cwd> && jack --resume <id>` — or the plain line when they already match.
2. **Never import into the caller's slug** just because it is convenient: the transcript's records name
   their cwd, and filing it under a different project silently detaches it from its own history.

The one-line check that separates a working import from a plausible one: **run the printed command
from the directory it names, and confirm the transcript is picked up.** A printed line that produces
`No conversation found` is a failed acceptance, whatever the import reported.

**Also slug-scoped, and a way to corrupt `--continue`:** `latest_session_id()` treats *every* `*.jsonl`
in the project dir as a transcript. An importer that writes a sidecar `.jsonl` (a manifest, a report)
into `projects/<slug>/` would have it offered as a session and resumed as one. Any auxiliary file this
command writes must not carry the `.jsonl` extension — the existing `report_log_path()` uses
`.reports.ndjson` for exactly this reason (`crates/jack-core/src/session.rs`).

---

## 8. The gate discipline — the literal lives in one captured identifier

This is the constraint that shapes the **implementation**, and the issue calls it the hard part.

`ops/publish-voice-gate.sh` denylists `claude` (case-insensitive), and its allowlist is
**exact path + TAB + exact full line text + TAB + reason** — *"never a token-substring, never a path
glob, and NO LINE NUMBER"* (`ops/publish-voice-allow.txt`). One pin excuses **one** occurrence, an
edited line orphans its pin, a pin whose text carries no denylist token is stale, and stale pins are
**RED** on purpose.

So the ruling's *"constructed paths, format names and docs"* **cannot** be expressed as a path glob.
If the importer scatters the literal across a module, it needs a pin per occurrence, and every later
edit reddens the gate and orphans a pin.

**The precedent is already in the tree and the spec adopts it verbatim.** `ops/publish-voice-allow.txt:73`
pins exactly one line:

```
crates/jack-cli/src/plugin_cmd.rs	const PLUGIN_MANIFEST_DIR: &str = ".claude-plugin";	…
```

whose doc comment says the value is *"a captured identifier, not prose, and the publish voice
allowlist excuses exactly this line."* The same discipline already covers
`const PLUGIN_ROOT_ENVS: [&str; 2] = ["CLAUDE_PLUGIN_ROOT", "JACK_PLUGIN_ROOT"];` (`hooks.rs`) and the
`mcp__claude-code-explorer__` prefix in `dispatch.rs`.

**Required shape, stated as a rule the implementation can be held to:**

1. Every denylisted literal — the directory name, the state-file name, the env-var name, the product
   name in any user-facing string — lives in **one small module or one captured identifier per
   concept**, never inline in prose, never repeated at each use site.
2. The allowlist therefore grows by **a handful of exact lines**, each with a reason that names this
   importer, and **no orphans**.
3. **A commit message must not contain the denylisted word.** The gate scans commit messages, and
   *"a commit MESSAGE hit is never excusable (it has no path/text)"* — so the subject and body say
   "the importer" or "the takeover surface", and cite the issue. This is a hard red, not style. A
   squash-merge takes the MR title as the commit subject, so the **MR title obeys the same rule**.
4. **Generated files are never allowlistable**: a machine-produced artifact needing an exemption is a
   generator bug. The importer's imports are data, not generated source, and must not end up under a
   `/generated/` path or behind a "this file is generated" header.

`ops/publish-voice-gate.sh --history` must be **GREEN on the export tree and the export history**,
with the importer's pins listed and justified. Note what that means precisely: `docs/spec/` is pruned
from the export (`ops/publish-exclude.txt:73`), so **this page never reaches the gate** — the gate
constrains the shipped code and the commit messages, not this document.

---

## 9. The agent's name — one decision, and three places must agree

The naming rule already renamed this agent once and the tree is **currently inconsistent**. All three
of the following are real:

| Where | Value |
|---|---|
| code — the allowlist match arm | `session-takeover` (`crates/jack-core/src/agents.rs:246`) |
| code — the built-in roster | `session-takeover` (`crates/jack-cli/src/generated/self-map.json:85`; `dump.rs:900` names it explicitly) |
| fixture — `conformance/fixtures/mcp/157-builtin-mcp-roster.json:17` | `claude-takeover` |
| fixture — `conformance/fixtures/core/cli-subcommands-runtime.json:14` | stdout `claude-takeover · inherit` |

**Decision: `session-takeover` is canonical.** `jack agents` prints Jack's **own** built-in set —
`jack_core::SUBAGENT_TYPES` — and `dump.rs:900` states in terms that the roster is *"its OWN set — which
includes `verification` / `session-takeover` — NOT a literal name list copied from any other surface."*
The code is the authority; `session-takeover` is also what the prompt's doc comment already records
(the 2026-10-18 ruling that the text must name *"an upstream CLI installation"*, not the product).

**The two fixtures are not evidence against that decision, and should not be "reconciled" by editing
the code.** Both carry `captured_against_commit 77c04285…` with oracle
`node dist/cli.mjs (reference entrypoint)`: they are **observations of the source product**, recording
what *it* prints. `claude-takeover` is the observed product's name. Changing Jack's built-in to match
would be adopting another tool's identifier as Jack's own — the opposite of what the renaming ruling
intended — and it would drag a denylisted literal into the roster surface, needing a pin for no
benefit.

So the reconciliation is **one decision with two consequences**:

1. **Jack's name is `session-takeover`**; code, `self-map.json`, and `dump.rs` already agree — no change.
2. **The fixtures keep the observed name and are labelled as observations.** They are excluded from
   the export (`conformance/` is pruned) and are evidence of the source, not a Jack requirement;
   a reader must not mistake `claude-takeover` there for a name Jack ships.

And the **prompt is reconciled to the command that now exists**: `SESSION_TAKEOVER_SUBAGENT_PROMPT`
already lists exactly the six invocations of §3.1, so once `Takeover` parses, the prompt becomes true
as written and needs **no edit**. That is the strongest argument for the §3.1 surface: the prompt is
the specification the binary must catch up to.

---

## 10. What is never imported, and why each one is named

Excluded from every mode. Named explicitly so an implementer does not fill the gap by accident, and
so a reviewer can ask "why not this one?" and find an answer:

- **`.credentials.json`, `oauthAccount`, `userID`, `machineID`** — credentials and machine identity.
  They are not the user's work, they authenticate the *source* install, and copying them into Jack is
  a credential leak with no migration value.
- **`sessions/<pid>.json`** — live process registry (§5.4).
- **`history.jsonl`** (prompt history), `shell-snapshots/`, `paste-cache/`, `file-history/`,
  `session-env/`, `telemetry/`, `debug/`, `daemon*`, `jobs/`, `tasks/`, `plans/`, `state/`, `notes/`,
  `transcripts/`, `uploads/`, `cache/`, `backups/`, `downloads/`, `feedback/`, `ide/`, `teams/`,
  `mcp-servers/` — runtime state and internal caches. They are large (the observed tree carries
  thousands of entries across these), machine-specific, and none of them is config a user would
  recognise as theirs.
- **`plugins/`** — a plugin set is its own surface with its own spec (#158/#159/#160). Importing it
  here would duplicate that contract and silently pin a marketplace.
- **`settings.json` / `settings.local.json` / `settings.json.bak-*`** — settings merge is a
  permissions-and-hooks decision with its own risk, and the observed files carry `permissions` and
  `hooks` that would change Jack's security posture on import. Out of scope for this page (§12).
- **`mcpServers`** — the one item from `.claude.json` that is arguably config. It names servers with
  commands and env; importing it means Jack executes the source's MCP commands. Held out of scope
  (§12) rather than half-done.

---

## 11. What a test writes from this page, and what needs a live run

### 11.1 Unit and contract, no source install needed (CI)

Each is an assertion about behaviour, not about an implementation:

1. `detect` on a synthetic source tree reports the four config counts and the session list, and
   **writes nothing** — the destination tree is byte-identical afterwards, and no temp path exists.
2. **Read-only:** the source tree's hashes are **unchanged** after `detect`, `config`, `session`, and
   after `--force`. This is the ruling's core claim and the one a reviewer should check first.
3. `--dry-run` performs no writes for either `config` or `session`, and its report enumerates the same
   items the real run then imports.
4. `--force` overwrites a destination file **and** leaves the source unchanged; without it, the same
   import is refused with exit `1` and a path on stderr.
5. `--project-only` and `--global-only` each narrow the import to their half; both together is a usage
   error and imports nothing.
6. Every imported file is free of the **source root prefix** (§6), and a second import is idempotent.
7. Only live items import: a skill with `SKILL.md.off` and a `SKILL.md.bak*` sidecar is imported as
   `SKILL.md` only, and the skips are reported.
8. **No `<pid>.json` from `sessions/` is ever written** into Jack's home (§5.4).
9. `session <uuid>` writes to the slug of the transcript's **recorded cwd**, and the printed line's
   directory is the one the slug belongs to (§7) — assertable purely from the path arithmetic.
10. An unsuccessful action exits `1` with **empty stdout**; `0` includes "nothing to import".
11. A malformed `session` verb is a parse error, and a bad `--resume` id afterwards still exits `1`
    with Jack's existing `No conversation found with session ID: <id>` text.

For `merge` (§5.5), the operator's acceptance case in their own words — one source-edited item, one
Jack-edited item, one edited on both sides:

12. The source's edit is imported, Jack's own block survives, the both-sides item merges cleanly, and
    `--force` is never needed. **No data loss:** every section either side had is still on disk.
13. A second run over an untouched tree changes nothing and reports `0 create, 0 update` — the base
    converges, so the verb cannot re-report itself for ever.
14. `--dry-run` writes nothing yet still names the work and shows the diff; `--accept none` applies
    nothing yet still LISTS every item (the plan is what the operator chooses from).
15. A project with no adopted plugin is refused by name, naming `takeover config`, with empty stdout.
16. With the flag off the plan still prints and names `JACK_TAKEOVER_AGENTIC`.
17. `--rollback` restores the plugin byte-for-byte, and the base with it, so the next run is honest.
18. A section the source deleted is kept in the file, reported as `removed in the source`, and stops
    being reported on the following run.
19. In the pure stages: presence outranks content (`DeletedInJack` before any content question), a
    Jack-only section is never a removal and never enters the base, and settling a base makes the
    NEXT run classify the item `Current`.

### 11.2 Needs a real install, and a real resume (acceptance — #558 done-when (8))

The layout in §2 was observed, but **the import→resume round trip is not observable from a spec
page**: it needs a real transcript and a real `jack --resume` run against it. The acceptance run is
therefore:

1. `detect` on this machine's unmodified install — it reports importable config and the session list,
   and a before/after hash of the source tree proves it changed nothing.
2. `config` — agents, skills, commands and hooks land in Jack's home with the paths rewritten.
3. `session <uuid>` and then **the printed `jack --resume <id>` line, run from the directory it
   names**, continuing the conversation. The transcript is recorded as an evidence note on #558.
4. `ops/publish-voice-gate.sh --history` green on the export, with this importer's pins listed and no
   orphans.

**What cannot be observed without that run** is stated plainly rather than implied to be covered: that
a real source transcript parses into a Jack session Jack can continue, and that the printed line works
from the directory it names. A fixture proving "the file was copied" does not prove "the conversation
continues", and it is the second claim the command exists for.

### 11.3 No conformance fixture pins today's behaviour, deliberately

There is no `takeover` behaviour to pin: the subcommand does not parse, so a fixture would record a
clap error as expected output. The fixtures that do exist (`157-builtin-mcp-roster.json`,
`cli-subcommands-runtime.json`) are **observations of the source product** (§9), not Jack behaviour —
recording them as Jack's contract would encode another tool's output as Jack's requirement.

---

## 12. Status ledger at the anchor `fd90c171`

| Clause | State today | Evidence |
|---|---|---|
| §1 `Takeover` subcommand exists | **absent** — greenfield | `main.rs:848…931`; no `takeover` in `slash.rs` |
| §1 subagent prompt matches a real command | **absent, and promised** | `agents.rs:844`+ promises six invocations that cannot parse |
| §2 source layout observed | **done** — this page | read-only survey of `~/.claude` on this machine |
| §3.2 `detect` | **absent** | — |
| §3.4 `--dry-run` | **absent** | — |
| §3.5 `--force` | **absent** | — |
| §4 read-only guarantee | **absent** — nothing to guarantee yet | — |
| §5.1 config import (agents/skills/commands/hooks) | **absent** | destinations exist: `skills.rs:40,42`, `sage_node.rs:1824` |
| §5.4 live registry excluded | **absent** | `sessions/` observed beside `projects/` |
| §6 path rewrite | **absent** | `PLUGIN_ROOT_ENVS` is the existing rewrite precedent |
| §7 resume line works | **absent** — and the slug constraint is the risk | `main.rs:745`; `session.rs:192,127,74,267` |
| §8 gate discipline | **not yet exercised** — no code to pin | `publish-voice-allow.txt:73` precedent |
| §9 agent name canonical | **code agrees; fixtures are observations** | `agents.rs:246`, `self-map.json:85`, `dump.rs:900` vs two fixtures |
| §11.2 live acceptance run | **not yet run** | #558 done-when (8) |

---

## 13. Excluded by ruling

- **Two-way sync, or watching the source for changes.** The copy is one direction, once. A sync
  daemon would write to, or read a moving tree from, an install Jack does not own.
- **Importing the source's credentials or machine identity.** §10 — a leak, not a migration.
- **Importing the live session registry.** §5.4 — the ruling's *"nothing live transfers"*.
- **A second importer for another product's store on the public surface.** The operator's ruling is
  that `/takeover` imports the **official** install; the private counterpart (same contract, different
  store) is a separate, operator-only issue. Conflating them here would put an internal store name into
  the public contract.
- **Compaction, collapse and snip.** H-04 is WONT. Where this page cuts something (§10), it cuts by
  **excluding it and naming it**, never by summarising or silently dropping.
- **Writing to the source under any flag.** §4 — the guarantee, not a mode.
