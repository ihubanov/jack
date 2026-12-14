# Spec: plugin install / update / uninstall + the lockfile

**Area:** `plugins` · **Issues:** #160 (this page), consuming #159
(`docs/spec/plugins/marketplace-source.md`, the source/catalog/selection contract) and composing
with #158 (`docs/spec/plugins/plugin-load-path.md`) and #535
(`docs/spec/plugins/plugin-command-dispatch.md`); the confinement half is #161
(`ops/plugin-confinement-gate.sh`).
**Status:** **DESIGN** — Jack's own format. The **only** observed behaviour on this page is the
refusal surface in §1, captured from the shipped binary. Every other rule is a contract Jack defines
and is marked **DESIGN**, never presented as observation. §7 states what is deliberately unmeasured.
**Fixtures:** `conformance/fixtures/plugins/plugin-install-lockfile.txt` (E1–E11, the refusal
surface and the two help listings with exit codes; plus a declared **UNMEASURED** block for the
design half).

> **Why this page exists.** #160 was `state::needs-spec`: no spec page and no fixture. It carries a
> hard constraint from the issue body — *every write is confined to Jack's config home (`~/.jack`),
> never outside it* — and it inherits #159's constraint that Jack defines its own marketplace rather
> than copying the reference's. There is **no installer to observe**: `plugin_cmd.rs` parses the
> grammar and every leaf refuses. So the design is the deliverable, and §1 is the only part that is
> measurement.

---

## 0. One measurement that changes the brief's vocabulary

The assignment (and the issue title) says the three verbs are **install / update / remove**. Measured
against the shipped binary, there is **no `remove` verb at the `plugin` level**:

```
$ jack plugin --help
Commands:
  disable      Disable a plugin (not supported)
  enable       Enable a plugin (not supported)
  install      Install a plugin (not supported)
  list         List plugins (not supported)
  marketplace  Manage plugin marketplaces (not supported)
  uninstall    Uninstall a plugin (not supported)
  update       Update a plugin (not supported)
  validate     Validate a plugin manifest (not supported)
  help         Print this message or the help of the given subcommand(s)

$ jack plugin remove jack-dev
error: unrecognized subcommand 'remove'
Usage: jack plugin [COMMAND]
exit 1
```

The source agrees and is the stronger witness: `PluginCommand`
(`crates/jack-cli/src/plugin_cmd.rs:26`) declares **no** `Remove` variant, while
`MarketplaceCommand` declares `Remove` at `:104`. So `remove` is a real subcommand one level down
(`plugin marketplace remove`) and a **parse error** one level up.

**Decision (DESIGN delta, declared).** This page specs **`uninstall`**, the shipped name, and
records that the issue body's *"remove"* means the install-side verb `uninstall`. Renaming the verb
to `remove` would be a larger, separate divergence from the grammar Jack already ships and prints in
`--help`; it is not needed to satisfy #160 and is not taken here. If the operator prefers `remove`,
that is an explicit rename whose blast radius is the `--help` listing, the fixture and §1 — say so
and it becomes a one-commit change.

---

## 1. What Jack has today (OBSERVED)

Captured from the shipped binary, `jack 0.2.0`, at
`/home/sniffski/.local/opt/jack-trial-3f63/bin/jack`, run from the trusted repo directory, stdin
closed, `timeout 20`, arguments passed as separate argv elements:

| argv | exit | stream |
|---|---|---|
| `plugin` | 1 | ``jack: `plugin` is not supported: Jack has no plugin system — Jack runs the tools and commands it ships`` |
| `plugin install` | 1 | ``jack: `plugin install` is not supported: Jack installs nothing at runtime — Jack runs the tools and commands it ships`` |
| `plugin install jack-dev` | 1 | `… — Jack runs the tools and commands it ships (requested: jack-dev)` |
| `plugin install jack-dev@jack-local` | 1 | `… (requested: jack-dev@jack-local)` |
| `plugin update` | 1 | ``jack: `plugin update` is not supported: Jack installs nothing at runtime, so there is nothing to update — Jack runs the tools and commands it ships`` |
| `plugin update jack-dev` | 1 | `… (requested: jack-dev)` |
| `plugin uninstall` | 1 | ``jack: `plugin uninstall` is not supported: Jack installs nothing at runtime, so there is nothing to uninstall — Jack runs the tools and commands it ships`` |
| `plugin uninstall jack-dev` | 1 | `… (requested: jack-dev)` |
| `plugin remove` | 1 | `error: unrecognized subcommand 'remove'` (clap) |
| `plugin remove jack-dev` | 1 | `error: unrecognized subcommand 'remove'` (clap) |
| `plugin list` | 1 | ``jack: `plugin list` is not supported: Jack has no plugin registry, so there is nothing to list — …`` |
| `plugin validate` | 1 | ``jack: `plugin validate` names no root: expected `jack plugin validate <dir>` where <dir> is a plugin root carrying `.claude-plugin/plugin.json` — Jack runs the tools and commands it ships`` |
| `plugin --help` | **0** | the listing in §0 |
| `plugin marketplace --help` | **0** | the four marketplace leaves |

**Observation (E1–E11).** Two things this table exists to pin down, because both are easy to get
wrong:

1. **The argument-taking leaves already echo their argument** as `(requested: <arg>)` and then refuse
   — so `install`/`update`/`uninstall` **do** accept a positional argument today. The argument
   grammar in §3 is therefore *parsed but not honoured*, not absent. A capture harness that
   mis-splits argv reports the opposite (see the fixture's warning), which is why every row here
   names its exact argv.
2. **A help listing is not a refusal.** `plugin --help` and `plugin marketplace --help` exit **0**;
   every refusal exits **1**. A fixture that folded the two together would encode "help is
   unsupported".

The shared refusal tail is the constant `WHAT_JACK_DOES` (`plugin_cmd.rs:119`); a refusal never acts
and never silently accepts (`refuse()`, `:123`).

The one config fact this design rests on: **Jack has exactly one config home** —
`resolve_config_home()` (`crates/jack-config/src/lib.rs:92-97`) returns an explicit non-empty
`JACK_CONFIG_DIR`, else `$HOME/.jack`; no candidate list, no legacy fallback (#153, operator ruling
2026-10-13).

---

## 2. The lockfile — `<config-home>/plugins/installed.json` (DESIGN)

#159 §2.1 already reserved this file and named it as #160's half:

```
<config-home>/plugins/marketplaces.json   # subscribed sources        (#159 owns)
<config-home>/plugins/installed.json      # resolved installs         (#160 owns)
```

**This page does not add a third file.** The lockfile *is* `installed.json`: the set of resolved
installs and the versions they are pinned to is the same record, and splitting "what is installed"
from "what version it is pinned to" would let the two disagree — the exact class of bug a lockfile
exists to prevent.

```json
{
  "schema": 1,
  "plugins": {
    "jack-dev@jack-local": {
      "name": "jack-dev",
      "source": "jack-local",
      "version": "1.4.0",
      "digest": "sha256:<hex of the payload as installed>",
      "install_path": "cache/jack-local/jack-dev/1.4.0",
      "installed_at": "2026-11-11T19:40:00Z"
    }
  }
}
```

Rules:

- **Key is `<name>@<source-id>`** — the qualified form from #159 §2.4. The source is part of the
  identity, so two sources offering the same plugin name are two distinct installs, and an entry can
  never be ambiguous about where it came from.
- **`install_path` is relative to `<config-home>/plugins/`**, never absolute. A lockfile that stores
  an absolute path breaks the moment the config home moves (a different `JACK_CONFIG_DIR`, a backup
  restore, a second machine) *and* would record a path outside the config home. Relative keeps the
  confinement invariant true by construction.
- **Deterministic serialisation**: keys sorted, two-space indent, trailing newline, no
  floating-point. The file is diffable and hashable, so a gate can assert on it.
- **Atomic replacement**: write a sibling temp file inside the same directory, `fsync`, then
  `rename(2)` into place. A reader never sees a half-written lockfile, and the only syscalls that
  appear are writes to paths inside the config home (§6).
- **`digest` is recorded as installed, not as advertised.** If the catalog declares a digest, it is
  *verified* before write and the verified value is stored. If the catalog declares none, the value
  is still computed and stored — so a later `update` can detect that the same version's bytes
  changed (§4.3). Integrity is local and always present; authenticity is not (§7).

---

## 3. `install <name>[@<source-id>]` (DESIGN)

```
jack plugin install <name>                 # unqualified: resolve across subscribed sources
jack plugin install <name>@<source-id>     # qualified: that source only
```

**Resolution order — the whole of it, in order:**

1. **Already-installed check.** If `installed.json` holds an entry for the resolved key, **refuse**,
   naming `plugin update`. `install` never silently re-installs or upgrades over an existing pin;
   that is `update`'s job (§4). Refusing keeps the two verbs' meanings disjoint.
2. **Source selection.** Qualified → exactly the named source. Unqualified → every subscribed source
   in `marketplaces.json`, and the result must be **exactly one**. Zero matches refuse, naming what
   *is* subscribed; two or more refuse, naming the candidates and the qualified form. Never a silent
   pick, never last-wins — #159 §2.4's rule, restated here because it is the resolution order and
   this page is where an installer would otherwise be tempted to pick a winner.
3. **Candidate selection within the source.** The catalog was already validated when it was fetched
   (#159 §2.3: a duplicate `plugins[].name` **refuses the catalog**), so within a valid source there
   is exactly one candidate for a name. This is why #159 refuses duplicate names at catalog level
   rather than listing both: an install must resolve to exactly one target, and a lockfile cannot
   pin "one of two".

   > **Answering the brief's "resolution order when a source declares several candidates":** under
   > this contract that state is *unreachable* — a catalog declaring two entries with one name is
   > invalid and refuses before selection. The "several candidates" case therefore exists **across
   > sources**, and step 2 is its answer. A future revision that allowed duplicate names in one
   > catalog would have to define a winner (highest `version`? declaration order?), and this page
   > deliberately does not, because a silent tie-break is how lockfiles become non-reproducible.
4. **Fetch and verify.** Fetch the entry's `source` per #159 §2.2, compute the digest, and if the
   catalog declared one, compare — mismatch **refuses** before anything is written to the cache.
5. **Root check.** The payload must resolve to a plugin **root** as `plugin-load-path.md` §2.1
   defines it (`.claude-plugin/plugin.json` plus payload dirs), and that manifest's `name` must
   equal the selected `name`. Mismatch refuses; never renamed to reconcile (#159 §2.3, because
   dispatch namespaces by that name).
6. **Write, then pin.** Write the payload to
   `<config-home>/plugins/cache/<source-id>/<name>/<version>/`, then atomically update
   `installed.json`. The order matters: a crash between the two leaves an unreferenced cache
   directory, which is inert; the reverse order would leave a lockfile entry pointing at bytes that
   do not exist, which is a broken install.

**Installing does not enable.** A plugin may carry `hooks/`, which run commands. `install` writes
files and records a pin; it does **not** enable the executable payload — that is separate explicit
operator consent (#159 §4). Enabling is outside this page (§7).

---

## 4. `update [<name>]` (DESIGN)

```
jack plugin update            # every installed plugin
jack plugin update <name>     # that one (qualified form accepted)
```

`update` re-fetches the owning source's catalog and reconciles the pin against it. **This is the
verb that moves a pin.** `install` never does.

**4.1 The disagreement cases, each with a distinct outcome.** The brief asks specifically what
happens when the lockfile pin and the source now disagree. There are four shapes and they must not
be collapsed:

| # | catalog vs pin | outcome |
|---|---|---|
| a | same version, same digest | **no-op**, reported as unchanged. No write. |
| b | same version, **different digest** | **REFUSE, loudly.** The same version number with different bytes means the catalog was restated under an existing version. Advancing would make the lockfile meaningless; this is the case a lockfile exists to catch. Nothing is written. |
| c | **newer** version | **advance**: verify the new digest, write the new cache dir, repoint the pin, report `old → new`. The previous version's cache directory is **left in place** (see §4.4). |
| d | **older** version | **REFUSE.** A downgrade is a different intent from "update" and must not be reachable by the verb whose name means forward. Nothing is written. |
| e | plugin **absent** from the catalog | **REFUSE**, naming the plugin. A pin is not silently dropped because a source stopped advertising it; removing an install is `uninstall` (§5). |

**4.2 All-or-nothing per plugin.** A refused `update` changes no field of that plugin's entry. Bare
`update` (all plugins) reports per plugin and is **not transactional across plugins** — one plugin's
refusal does not roll back another's success, and the summary names both. Making it transactional
would need a journal, which is not warranted; what matters is that every entry is individually
consistent and every outcome is reported.

**4.3 Why (b) is a refusal and not a "same version, so no-op".** If the digest differs under an
unchanged version, exactly one of two things is true: the publisher restated a version (a contract
violation by the catalog), or the bytes were altered. Both are conditions where the correct action
is to stop and tell the operator, not to quietly keep the old bytes and call it up to date.

**4.4 The old version is left in the cache.** `update` does not delete the previous version's
directory. Reaping is a cache policy with its own failure modes (a running session may be loading
from that directory), and deleting bytes that a concurrent reader has open is precisely the kind of
"update broke my session" bug that is hard to attribute later. Reaping is declared out of scope in
§7; the cost of keeping it is disk, the cost of reaping it wrongly is a live process reading
vanished files.

---

## 5. `uninstall <name>[@<source-id>]` — the "remove" of the issue (DESIGN)

```
jack plugin uninstall <name>
```

**What it removes, exhaustively:**

1. The plugin's entry in `installed.json` (the pin — gone).
2. Its cache: `<config-home>/plugins/cache/<source-id>/<name>/` — **all** versions of that plugin,
   not merely the pinned one. Leaving older versions behind would resurrect them on a later
   `install` as if they were still known, which is worse than disk cost.
3. Then, and only if now empty, the `<source-id>/` directory inside `cache/` (a directory that
   contains nothing is noise). **Never** the `cache/` root itself, and never
   `marketplaces.json`.

**What it deliberately does NOT remove:**

- **The source subscription** in `marketplaces.json`. Subscribing to a source and installing from it
  are different decisions, and uninstalling the last plugin from a source must not silently
  unsubscribe — the operator would lose the source they added. #159's asymmetry is preserved:
  `marketplace remove` refuses while an install still depends on the source, naming the orphans;
  `uninstall` never touches the source.
- **Anything outside the config home.** There is nothing to remove outside it, because confinement
  (§6) means nothing was written outside it.

**Refusals:** no matching entry (refuse, name what *is* installed); an ambiguous key (refuse, name
the qualified form); and — the sharp one — **an enabled plugin refuses to uninstall until it is
disabled**, naming the disable step. Deleting the files of a plugin whose hooks are still enabled
would leave an enabled entry pointing at vanished files; refusing converts a latent, confusing
failure into a clear instruction.

**Order:** delete the cache directory first, then the lockfile entry (mirror of §3's write order). A
crash between the two leaves a pin pointing at a missing directory — visible and re-runnable —
whereas dropping the pin first would leave orphaned bytes with no record of what they were.

---

## 6. Confinement — the hard constraint, mechanically

*Every write stays inside the config home. This is the issue body's hard constraint and it is not a
nicety.*

Permitted write targets, exhaustively:

```
<config-home>/plugins/installed.json        (+ its atomic-write temp sibling)
<config-home>/plugins/cache/<source>/<plugin>/<version>/…
```

**Forbidden, and refused rather than merely avoided:** writing into the marketplace source directory
(it may be read-only, shared, or another user's), into the process cwd, into `$TMPDIR`, or anywhere
else. A fetch is a **read**. If an implementation needs a temporary file, it goes *inside*
`<config-home>/plugins/` so the rename in §2 stays same-filesystem and atomic — a temp file in
`/tmp` would also violate the invariant it is being used to implement.

This is the rule `ops/plugin-confinement-gate.sh` already asserts as a **positive tripwire**: it
traces the shipped binary on every advertised leaf and reds on any write-flag syscall
(`O_WRONLY|O_RDWR|O_CREAT|O_TRUNC|O_APPEND`, plus `mkdir`/`rename`/`unlink`/`link`/`symlink`/
`mknod`/`truncate`) against a path **outside** `$JACK_CONFIG_DIR`. It is green today because nothing
writes, which is exactly why it is worth having: it reds the moment #160's installer writes
somewhere wrong, and it asserts the **syscall set** rather than the absence of a message, so a
future installer that silently exits 0 while writing elsewhere still reds (`:28-31`).

### 6.1 The pin conflict, resolved in this MR

`ops/plugin-confinement-gate.sh:18-26` carried a **forward-declared pin** naming the install
destination as `<config-home>/plugins/{known_marketplaces,installed_plugins}.json`. #159 §2.1 chose
Jack's own names (`marketplaces.json`, `installed.json`) and said this MR must change the pin
deliberately. **It is changed in this commit**, and the reasoning is recorded rather than assumed:

- The pin's own cited **layout witness** is
  `conformance/fixtures/core/cli-subcommands-runtime.meta.json:26-51`, and that fixture's header says
  **`"source": "reference"`** — it is a capture of the *reference CLI's* config-home layout, taken
  against `reference.lock`'s pin. The names `known_marketplaces.json` / `installed_plugins.json` are
  therefore **the reference's on-disk surface**, not an observation of Jack.
- **A second, independent witness agrees.** `docs/spec/config/config-resolution.md:138` lists
  `plugins/  # known_marketplaces.json, installed_plugins.json, marketplaces/` — and that page's own
  header declares **"Reference under test: `claude-local` @ `77c0428`"** and "Clean-room reference
  material. Every claim cites an observation of the running binary". So both places these names
  appear, they are attributed to the reference, not to Jack. That is corroboration for the decision
  rather than a coincidence of one fixture's header.
- #159's hard constraint is *"Jack defines its own — do NOT copy the reference's marketplace."*
  File names on disk are part of what would be copied; the whole point of #159's naming was to not
  inherit that surface.
- The pin's comment already says it is a *destination #160 must honour, revocable by deliberate
  change*, and names this MR as the place to revoke it. So honouring the pin and obeying #159 are
  contradictory, and the resolution is the one the pin itself prescribes: **change the pin here.**

The revised pin names `marketplaces.json` / `installed.json` and `<config-home>/plugins/cache/…`,
and now records *why* the reference-sourced names were rejected, so the next reader does not
re-introduce them as "the pinned layout".

---

## 7. Non-coverage / UNMEASURED

**There is no implementation, so none of §0–§6's design is observed.** Specifically unmeasured:

- **No installer exists.** Every write order in §3/§5, the atomic-replace in §2, and the crash
  behaviour between cache write and pin write are *designed*, not tested. No `installed.json` exists
  on any machine.
- **No lockfile has ever been written or read by Jack.** The schema in §2 is a proposal; its
  deterministic serialisation is untested, and nothing yet gates on its bytes.
- **`update`'s five disagreement cases (§4.1) are unexercised** — there is no fetcher and no catalog
  parser, so (a)–(e) are contract, not behaviour. In particular case (b), same version / different
  digest, has never been produced.
- **Cache retention and reaping (§4.4)** — when an old `<version>` directory may be deleted, and the
  interaction with a running session loading from it, is out of scope. Today nothing is retained
  because nothing is installed.
- **Enabling an executable payload** (a plugin's `hooks/`) is a separate consent this page does not
  spec. §5's "enabled plugins refuse to uninstall" therefore names a check whose enabling side does
  not exist yet.
- **Concurrency.** Two sessions installing or updating at once, and whether `installed.json`'s
  atomic rename is sufficient under `flock`-free contention, is unmeasured.
- **Digest byte-range.** #159 §6 left "sha256 of the payload, canonicalised how?" open; §2 here
  pins *that it is recorded and compared* but not the exact canonicalisation (file order, mode bits,
  symlink handling). That must be pinned by whoever implements it, and the choice must be recorded
  in a provenance row.
- **Exit codes for success.** §1 observes only refusals (exit 1) and help (exit 0). A successful
  `install`/`update`/`uninstall` has no observed exit code.
- **`state::ready` for #160** is a board act by the Architect after this page, its fixture and a
  green pipeline exist — not a claim this page can make.
