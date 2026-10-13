# Spec: Task board — the `tasks/<id>/` subsystem

**Area:** `area::core` · **Issue:** #175 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the reference's **on-disk artefacts** under a real, live config home
(`~/.claude-local/tasks`, 62 entries on the operator's machine, observed 2026-10-12). No
reference source was read (clean-room §2).

> Clean-room reference material. Every claim below cites an observation of files the reference
> **wrote** — its shape on disk. Nothing here was inferred from source. Claims that the
> artefacts alone cannot settle are marked **not established**.

---

## 1. Where the board lives

The board is a directory named `tasks` directly under the **config home** — the same home that
holds `projects/` (session store, `docs/spec/session/session-store.md` §1) and `teams/` (teammate
inboxes). Jack's home is resolved by the **one** resolver, `jack_config::resolve_config_home`
(`JACK_CONFIG_DIR` else `~/.jack`, per operator ruling 1a37ce3 / #153); the board is
`<config-home>/tasks` joined the same way `session.rs` joins `projects` and `team.rs` joins
`teams`. **With one directory per board entry:**

```
<config-home>/
  tasks/
    <id>/                 # one directory per board entry
      .lock               # lock file — see §3
      .highwatermark      # a bare decimal integer — see §2
    <id>/
      …
```

**Observation T1 (the shape, 62 live entries):** listing `~/.claude-local/tasks` yields **62**
directories. **All 62** contain a `.lock`. **58 of 62** contain a `.highwatermark` (the other
four are discussed in §4). A majority are named by a canonical hyphenated UUID — **59** are
8-4-4-4-12 hex; **3** are human slugs (`jack-tui-128`, `kai-contacts-drift-fix`,
`map-fix-impl`). So the entry name is **not required to be a UUID**; UUID and slug forms both
appear in the same directory. (The issue title says "`tasks/<uuid>`" — the observed reality is
"`tasks/<id>`", where `id` is usually but not always a UUID.)

---

## 2. `.highwatermark` — a bare decimal integer

`.highwatermark` is a small file whose entire content is one ASCII decimal integer, with **no
trailing newline and no other bytes**. Across the 58 entries present:

- byte lengths are exactly the number of decimal digits (`1` byte for `1`…`9`, `2` bytes for
  `10`…`51`), i.e. `od -c` shows no terminating `\n`;
- values range **1 … 51**; there is no `0`; leading zeros were not observed.

**Observation T2 (content):** `od -c ~/.claude-local/tasks/<id>/.highwatermark` for the sampled
entries prints only the digits, e.g. `0000000   5` → one byte `5`, and `0000000   1   5` → two
bytes `15` (not three). Confirmed across all 58 files.

**Interpretation (inference, not established):** the name and the monotonic range (a per-entry
counter that only climbs) are consistent with a *high-water mark* — the largest value handed out
so far, so a caller allocates `highwatermark + 1` next and never reuses an id. **Not
established:** that this is its meaning. The four entries in §4 without the file, and one entry
whose value is *lower* than the largest sibling id, are evidence against the naive reading that
the file simply equals "the count" or "the max id".

**Not established:** who writes it, when (on first item vs. every item), and what a caller does
with the value. Establishing that needs a live write observation, which was **not** performed
(doing so would mutate the operator's real board; see §5).

---

## 3. `.lock` — an empty lock file

`.lock` is **always empty**: 0 bytes in all 62 entries (`stat -c%s` → `0`, uniformly).

**Observation T3 (content):** every `.lock` is a zero-byte file. No pid, token, or JSON was ever
observed in it.

**Summary (inference, not established):** an empty file is the shape of a lock whose *existence*
(and an advisory `flock`/`O_EXCL` on it) carries the mutual exclusion, not its *contents*. The
mtime ordering is consistent with the file being created first: in every sampled entry the
`.lock` mtime is `<=` the `.highwatermark` mtime (equal for at least one entry, `02895a22…`, whose
two files share one timestamp — a single creation tick). **Not established:** the locking
protocol (advisory `flock` vs. `O_EXCL` create vs. neither), the lock's lifetime, and whether a
stale `.lock` is ever reclaimed.

---

## 4. A second, co-resident shape (observed, **not modelled**)

Five of the 62 directories carry numbered JSON item files (`1.json`, `2.json`, …) in addition to
or instead of `.highwatermark`:

| entry | `.lock` | `.highwatermark` | `N.json` items |
|---|---|---|---|
| `bfc807c4-…` | yes | **absent** | 1–5 |
| `e62ccacd-…` | yes | **absent** | 1–4 |
| `kai-contacts-drift-fix` | yes | **absent** | 1–3 |
| `map-fix-impl` | yes | **absent** | 1–5 |
| `9029c91f-…` | yes | `10` | `11.json` |

**Observation T4:** the four directories with `N.json` items have **no** `.highwatermark`; the
one directory that has both a `.highwatermark` (`10`) and an item (`11.json`) shows an item id
(`11`) *above* its high-water mark (`10`) — which is why §2 refuses to read the file as "the max
id". A `1.json` sample carries `{ "id", "subject", "description", "activeForm", … }`.

**Not established:** whether this JSON-item shape is the *same* feature as the
`.lock`/`.highwatermark` directories or a **different subsystem that shares the `tasks/` name**.
The two shapes do not co-occur cleanly (4 of 5 diverge), which favours "different subsystems",
but that is an inference. **#175 deliberately models only the `.lock`/`.highwatermark` shape**
(the issue's stated deliverable) and does **not** parse `N.json`.

---

## 5. What this spec can and cannot support

- **Supports:** the board's *location* (`<config-home>/tasks`), its *unit* (one directory per
  entry), the *existence* and *byte-content* of `.lock` (empty) and `.highwatermark` (bare
  decimal, no newline), and the entry-name freedom (UUID or slug).
- **Does not support (not established):** the *semantics* of `.highwatermark` (allocation
  counter vs. something else), the *locking protocol*, the *write cadence*, and the relationship
  of the `N.json` shape to this one. These need a controlled live write, which was declined here
  to avoid mutating the operator's live board. Any Jack implementation of these points is Jack's
  own design and must say so (see the crate docs).

---

## 6. Jack's implementation

`jack-tasks` (`crates/jack-tasks`) reproduces the **shape** — one directory per entry under
`<config-home>/tasks`, an empty `.lock`, and a bare-decimal `.highwatermark` written with no
trailing newline — and derives the board path from the **one** config-home resolver
(`jack_config::resolve_config_home`), never a second constant (#153). Because §5 leaves the
semantics unestablished, the crate documents the counter/lock behaviour it implements as **Jack's
own design**, and offers a read surface (`jack --dump-tasks`).
