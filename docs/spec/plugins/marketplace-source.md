# Spec: the plugin marketplace source — where it lives, what it lists, how a plugin is chosen

**Area:** `plugins` · **Issues:** #159 (marketplace source; spec-first), composed with #158
(`--plugin-dir` load path) and #535 (command dispatch); #160 (install / update / remove + lockfile)
consumes this page.
**Status:** **DESIGN** — Jack's own format. The **only** observed behaviour on this page is the
refusal surface in §1, captured from the shipped binary. Every other rule is a contract Jack defines
and is marked **DESIGN**, never presented as observation.
**Fixtures:** `conformance/fixtures/plugins/marketplace-source.txt` (E0–E5, the reachability
precondition and the five refusal leaves with exit codes; plus a declared **UNMEASURED** block for
the design half).

> **Why this page exists.** #159 carries a hard constraint: *"Jack defines its own — do NOT copy the
> reference's marketplace."* That constraint is easy to satisfy here for a blunt reason: **Jack has
> no marketplace implementation at all.** `crates/jack-cli/src/plugin_cmd.rs` parses the
> `plugin marketplace` grammar and every leaf refuses by name; there is no fetcher, no store and no
> catalog. There is therefore nothing to transcribe even if someone wanted to — this page is a
> design, and the design is the deliverable.
>
> This page is also the Definition-of-Ready artifact that moves #159 off `state::needs-spec`
> (`docs/spec/core/board-state-machine.md` §1: needs-spec = no spec page + fixture yet).

---

## 1. What Jack has today (OBSERVED)

Five leaves exist under `plugin marketplace` and all five refuse. Captured from the shipped binary,
`jack 0.2.0`, at `/home/sniffski/.local/opt/jack-trial-3f63/bin/jack`, run from the **trusted** repo
directory `/media/data/fun-noSync/tools/jack-wt/jack-spec`, stdin closed, `timeout 20`:

| leaf | exit | stderr |
|---|---|---|
| `plugin marketplace` | 1 | ``jack: `plugin marketplace` is not supported: Jack has no marketplace — Jack runs the tools and commands it ships`` |
| `plugin marketplace add <loc>` | 1 | ``jack: `plugin marketplace add` is not supported: Jack has no marketplace, so there is no source to add — Jack runs the tools and commands it ships (requested: <loc>)`` |
| `plugin marketplace list` | 1 | ``jack: `plugin marketplace list` is not supported: Jack has no marketplace, so there is nothing to list — Jack runs the tools and commands it ships`` |
| `plugin marketplace remove <id>` | 1 | ``jack: `plugin marketplace remove` is not supported: Jack has no marketplace, so there is nothing to remove — Jack runs the tools and commands it ships (requested: <id>)`` |
| `plugin marketplace update <id>` | 1 | ``jack: `plugin marketplace update` is not supported: Jack has no marketplace, so there is nothing to update — Jack runs the tools and commands it ships (requested: <id>)`` |

**Observation (E1–E5).** The shared tail is the constant `WHAT_JACK_DOES`
(`crates/jack-cli/src/plugin_cmd.rs:119`); a refusal is non-zero and names what Jack does instead
(`refuse()`, `:121-123`). A refusal never acts and never silently accepts.

**Observation (E0) — no session is needed.** The refusal leaves are reachable from an **untrusted**
directory too: the same `plugin marketplace` invocation run from `/tmp` produced the identical
message with exit 1 (captured 2026-11-11). A parse-and-refuse leaf never starts a session, so the
workspace-trust gate — which guards session start — is not in play here. The fixture records the leaf
output from both directories to make that explicit: the two are byte-identical, so no trust
precondition is being silently baked into the expectation.

The one config fact this design rests on: **Jack has exactly one config home** —
`resolve_config_home()` (`crates/jack-config/src/lib.rs:92-97`) returns an explicit non-empty
`JACK_CONFIG_DIR`, else `$HOME/.jack`; there is no candidate list and no legacy fallback (#153,
operator ruling 2026-10-13).

---

## 2. Design: the four questions

### 2.1 Where a marketplace source lives (DESIGN)

Two durable records, both inside the config home:

```
<config-home>/plugins/marketplaces.json   # the set of SUBSCRIBED sources (this page)
<config-home>/plugins/installed.json      # the resolved installs          (#160 owns this half)
```

`marketplaces.json` records only *which sources are subscribed and what they last resolved to*; it
does not cache plugin payloads. A source record is:

```json
{
  "schema": 1,
  "sources": [
    {
      "id": "jack-local",
      "kind": "dir",
      "location": "/srv/jack-marketplace",
      "fetched_at": "2026-11-11T17:20:00Z",
      "digest": "sha256:<hex of the catalog document as fetched>"
    }
  ]
}
```

`id` is the operator-facing handle used by `remove` / `update` and by a qualified install
(§2.4). It defaults to the catalog's own `name` (§2.3) and must be unique; adding a second source
with an existing `id` is **refused**, never last-wins.

**Declared delta, deliberate.** The forward pin in `ops/plugin-confinement-gate.sh:18-22` names
`plugins/{known_marketplaces,installed_plugins}.json` as the destination #160 must honour — and that
comment itself states the pin is a *destination*, not observed Jack behaviour, and that "if #160
chooses another layout, this pin is what must be changed deliberately." This page takes Jack's own
names (`marketplaces.json`, `installed.json`): #159 forbids copying the reference's marketplace, and
the on-disk file names are part of that copied surface. The implementing MR for #160 changes that
pin in the same commit — deliberately, as the pin instructs, with this page as the reason.

### 2.2 How a source is fetched (DESIGN)

Exactly two `kind`s are accepted. Everything else is refused by name, before any I/O:

| `kind` | `location` | fetch |
|---|---|---|
| `dir` | a local directory | read `<location>/.jack-plugin/marketplace.json` |
| `https` | an `https://` URL to the catalog document | one `GET`; the response body is the catalog |

**Refused:** `http://` (cleartext), `file://`, `git://`, `ssh://`, an archive or tarball as the
source itself, and any `https` redirect to a non-`https` scheme. A fetch is a **read**: nothing
fetched is executed at fetch time, and the catalog is parsed strictly as data.

Relative `source` paths inside a catalog (§2.3) resolve against the **catalog document's own
location** — not the process cwd, not the config home — so a catalog is relocatable and internally
consistent. A `dir` source must not be under `<config-home>` (that would be a self-referential
install) and must not be under the reference CLI's config home (`docs/operator-decisions.md`: nothing
migrates and nothing reaches into `~/.claude-local`).

### 2.3 What it lists — the catalog document (DESIGN)

A marketplace publishes one JSON document. That is the whole "marketplace":

```json
{
  "schema": 1,
  "name": "jack-local",
  "plugins": [
    {
      "name": "jack-dev",
      "version": "1.4.0",
      "source": "./plugins/jack-dev",
      "digest": "sha256:<hex>",
      "description": "Autonomy harness: role agents, work-loop skills, clean-room hooks."
    }
  ]
}
```

| field | required | rule |
|---|---|---|
| `schema` | yes | integer; an unknown version is **refused**, never best-effort parsed — same discipline as `plugin-load-path`'s manifest handling |
| `name` | yes | the marketplace's display name; default `id` for a subscription (§2.1) |
| `plugins[].name` | yes | must equal the plugin **root's** manifest `name` after resolution; a mismatch is **refused** (§3 — dispatch namespaces by that name) |
| `plugins[].version` | yes | required because #160's lockfile pins *resolved versions*; a catalog without versions cannot be locked |
| `plugins[].source` | yes | a relative path (resolved against the document's location) or an absolute `https://` URL to a plugin **root** payload |
| `plugins[].digest` | no | if present, verified against the payload before it is loadable; a mismatch is **refused** |
| `plugins[].description` | no | one line; used for listing only |

**Duplicates refuse the catalog.** Two entries with the same `name` make the catalog **invalid**.
This is the install-side analogue of dispatch's collision rule and it deliberately differs from it:
`plugin-command-dispatch.md` §5.1 lists *both* colliding commands because a session can hold both;
an **install** must resolve to exactly one target for a lockfile, so ambiguity cannot be papered
over. Refusing is the only honest answer.

### 2.4 How a plugin is selected (DESIGN)

```
jack plugin install <name>[@<source-id>]
```

- **Unqualified** (`<name>`): resolves iff exactly one subscribed source offers it. Zero matches
  refuses naming what *is* subscribed; two or more refuse naming the candidates and the qualified
  form — never a silent pick, never last-wins.
- **Qualified** (`<name>@<source-id>`): selects that source's entry, or refuses if absent.
- Selection is by `name`, exact and case-sensitive, matching the loader's own key (§3).
- The selected entry must resolve to a plugin **root**; the root's manifest `name` must equal the
  selected `name` (§2.3).

`plugin marketplace update <source-id>` re-fetches the catalog, replaces its record, and reports what
changed (added / removed / version-changed) **without** changing any install; changing an install is
`plugin update` (#160). `remove` deletes only the source record and refuses if an install still
depends on that source, naming the plugins that would be orphaned.

---

## 3. Composition with the load path and the dispatch page

This is the part that keeps the rest of the plugin surface honest.

1. **A marketplace entry resolves to a plugin ROOT, and is loaded by the same loader.** After
   install, the root lives at
   `<config-home>/plugins/cache/<source-id>/<plugin>/<version>/` and is read exactly as
   `plugin-load-path.md` §2.1 defines a root: `.claude-plugin/plugin.json` plus payload directories
   (`agents/`, `skills/`, `commands/`, `output-styles/`, `hooks/`). A parent directory of roots
   still loads nothing (§2.2 there). The marketplace adds *where the root came from*; it does not
   add a second kind of plugin.
2. **The `<plugin>:<command>` namespace is unchanged.** Because the root is the same shape and the
   name is the manifest's `name` (enforced in §2.3), `plugin-command-dispatch.md`'s naming,
   `$ARGUMENTS` expansion, `/`-menu annotation and collision rules all apply unchanged. A
   marketplace-sourced plugin is not a new namespace.
3. **`--plugin-dir` keeps its session-scoped contract, untouched.** `plugin-load-path.md` §2.4
   observes that the flag writes **no** marketplace/install record, and §3 step 5 states that as an
   implementation requirement. This page does not weaken it: `--plugin-dir` remains a pure load-time
   input. Installing from a marketplace is a *different input* to the same loader — persistent and
   recorded — and the two coexist. A session with both lists both sets; neither shadows the other,
   consistent with §3 step 7's "never shadow, replace or de-duplicate".
4. **Reading an install never mutates a record.** Loading an installed plugin opens
   `marketplaces.json` and `installed.json` read-only. Mutation happens only in `add` / `remove` /
   `update` / `install` / `uninstall`. This keeps the "a load input registers nothing" property
   true by construction on the marketplace side too.

---

## 4. Confinement and trust

**Every write stays inside the config home.** This is a hard requirement, not a nicety: the
`plugins/` tree above is the *only* place this feature may write. It is the same rule
`ops/plugin-confinement-gate.sh` already asserts as a positive tripwire — no write-flag syscall on a
path outside `$JACK_CONFIG_DIR`, traced on the real binary — and it is #161's acceptance line
("verify by observing written paths") turned into a gate that reds the moment an install path writes
elsewhere. A marketplace fetch must not write into the source directory, the cwd, or a temp path
outside the config home.

**A fetched catalog is untrusted input.** Two consequences, both deliberate:

- Installing a plugin does **not** enable its executable payload. A marketplace plugin may carry
  `hooks/`, which run commands; enabling those is a separate, explicit operator consent, never a
  side effect of `install`.
- `digest` is integrity (did the bytes change?), **not** authenticity (who made them?). There is no
  signing or publisher identity in this version. That is a gap, and it is named in §5 rather than
  implied away.

---

## 5. What an implementation must match

1. Parse the five `plugin marketplace` leaves; each refuses with the §1 strings and exit 1 until the
   feature exists. Replacing a refusal is an explicit, test-covered change.
2. Accept exactly `dir` and `https` source kinds; refuse every other scheme by name before I/O.
3. Read the catalog at `<dir>/.jack-plugin/marketplace.json` for a `dir` source, and the fetched
   body for an `https` source.
4. Refuse an unknown `schema`, a duplicate `plugins[].name`, a missing `version` or `source`, and a
   `source` that does not resolve to a valid plugin root.
5. Enforce `plugins[].name` == the root's `plugin.json` `name`; never rename to reconcile.
6. Resolve relative `source` against the catalog document's location.
7. Record subscriptions in `<config-home>/plugins/marketplaces.json`; refuse a duplicate `id`.
8. Install to `<config-home>/plugins/cache/<source-id>/<plugin>/<version>/`; write nothing outside
   the config home.
9. Load an installed root through the existing root loader, so the `<plugin>:<command>` namespace and
   the `/`-menu annotation are exactly `plugin-command-dispatch.md`'s.
10. Keep `--plugin-dir` session-scoped and record-free; list both inputs when both are present.
11. Refuse `install <name>` on zero or ≥2 matches, naming the candidates and the qualified form.
12. Treat a load as read-only with respect to `marketplaces.json` and `installed.json`.
13. Do not execute fetched content at fetch time, and do not enable a plugin's `hooks/` as a side
    effect of installing it.

---

## 6. Non-coverage / UNMEASURED

There is no implementation, so **none of §2–§4 is observed.** Specifically unmeasured:

- **No fetcher exists** — `dir` vs `https` behaviour, redirect handling, and failure modes are
  designed, not tested.
- **No catalog has ever been parsed by Jack** — the schema in §2.3 is a proposal; backward/forward
  compatibility with any future revision is untested.
- **Digest algorithm and its computation point** (over the payload tree, canonicalised how?) is
  unspecified beyond "sha256 of the payload"; the exact byte-range is #160's to pin.
- **Authenticity.** No signing, no publisher identity. A catalog is trusted because the operator
  added it, and that is the whole trust model in this version.
- **Concurrency and cache eviction** — two sessions installing at once, and when an old `<version>`
  directory may be reaped, are out of scope here.
- **`id` collision between two subscriptions** is refused (§2.1), but what the operator-facing
  recovery is (rename? replace?) is left to #160.
- The `state::ready` transition for #159 depends on this page **and** its fixture existing and being
  linked — that is a board act by the Architect, not a claim this page can make.
