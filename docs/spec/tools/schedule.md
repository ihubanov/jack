# `Schedule` — a durable wake for the idle session (#626)

Status: **implemented**, with one part **absent** (§6, the `-p` fire path). The tool lives in
`crates/jack-tools/src/schedule.rs`, its store and due decision in
`crates/jack-tools/src/schedule_store.rs`, and the fire seam in the REPL's idle tick
(`crates/jack-cli/src/interactive.rs`, `fire_due_schedules`).

**This page records a Jack-authored contract, not a captured one.** The `Schedule` row of #572 lists
the capability as "absent as a tool" and notes that the reference's schedule is **vendor-derived**,
so there is no `Schedule` entry in `conformance/fixtures/tools/tools.json` to reproduce. What
follows is therefore Jack's own design, and every part of it is marked as such rather than presented
as parity.

## 1. The gap

A turn that says "I'll look at CI again in ten minutes" and then ends has nothing to wake it. The
operator must remember, or the lane sits until someone types. Everything the surface had was the
wrong shape:

- `Monitor` (#431) watches a **running** process — good for output, useless for "later".
- A background `Bash` is a **child** of this process — its life is bounded by the session.
- `Sleep` in a shell blocks a **turn**, so the turn never ends.

A schedule is the fourth shape: a prompt plus a time, stored on disk, fired by the idle tick. The
promise survives the turn and the process.

## 2. Model-facing shape (Jack's own)

One tool, three actions, one schema:

| field | use |
|---|---|
| `action` (required) | `add`, `list`, `remove` |
| `prompt` | for `add` — the text the fired turn is given |
| `everyMinutes` | for `add` — repeat on this period (a delay when `once`) |
| `inMinutes` | for `add` — fire ONCE after this delay |
| `maxFires` | for `add` — drop the row after this many firings (see §4.1) |
| `expiresInMinutes` | for `add` — stop renewing after this many minutes (see §4.1) |
| `id` | for `remove` — the id `list` reported |

`everyMinutes` and `inMinutes` are **exclusive**: both, neither, and `0` are each a named refusal,
never a silently chosen default. A blank prompt is refused at `add` because it would fire an empty
turn later, where the fault is harder to attribute.

`add` reports the assigned id and the fire time — and, for a bounded row, the cap and the expiry
**as stored**, never as asked, so the report and the store cannot disagree; `list` renders one line
per schedule and the words
`no schedules` for an empty store (never a bare `[]`, so "nothing scheduled" cannot be read as "the
call failed"); `remove` returns the removed prompt. Removing an unknown id is an **error naming the
ids that do exist**, because a stale id carried in an old fired prompt otherwise does nothing.

The description opens "Set a durable wakeup …" — the verb is `Set` and not `Write` on purpose:
`--dump-tools` gates assert a removed tool's name appears on no line, and `Write` is a tool name.

## 3. The store

One JSON file under the config home, beside the team inboxes and the debug sink
(`jack_config::resolve_config_home`: a non-empty `JACK_CONFIG_DIR`, else `$HOME/.jack`).

- **Publication** is temp-and-rename, the same shape `jack_core::team` uses for an inbox.
- **Read-modify-write is locked** across processes: a schedule can be added by one Jack while
  another's idle tick fires it. Without the lock two ticks would read one row and both advance it,
  and the operator would get the prompt twice. A lock older than 30 s is presumed abandoned and
  broken, so a killed process cannot wedge the tick for ever.
- **A corrupt store is reported, never replaced** — replacing it would drop every schedule the
  operator still expects.
- **Ids are never reused within a store** (`s1`, `s2`, … from the highest existing), so a stale id
  in a fired prompt cannot address a different schedule.
- **The cap is 64.** A bound keeps the listing readable and the per-tick work finite.

**Time base is the wall clock, in milliseconds since the epoch.** Monotonic time is right for a
duration and wrong here: a store read back after a restart has no monotonic anchor. The cost is
stated rather than hidden — a clock step forward fires early and a step back fires late, and both
are visible in the `due` state.

## 4. Firing

`schedule_store::fire(home, now)` is the whole decision, and it is pure over an injected `now`:

- every row with `next_fire_ms <= now` is handed back as a `Due` (id, framed text, `last`);
- a **one-shot** is dropped; a **repeater** advances by **its own** `every_ms`, not from `now`, so a
  late tick fires once and keeps the row's original phase instead of shifting the whole rhythm;
- the catch-up is capped (`CATCH_UP_MAX` = 64 periods) so a machine asleep for a day cannot spin
  here; any remainder is still due and is picked up by the next tick;
- **an idle pass writes nothing** — one read, and the file's mtime does not move, which is what
  makes a 500 ms tick over an idle store affordable.

### 4.1 The two bounds — a cap and an expiry

"Armed a later run" and "left a wake nobody remembers adding" differ only by a bound, so every
schedule carries one. Both are decided by whether a **next** fire exists, which is why neither can
skip the firing it costs: the last firing inside the bound is served, and the row is dropped after
it.

- **`maxFires`** is the recurrence cap. A repeater with no cap named gets `DEFAULT_MAX_FIRES` (24) —
  "none named" is not "unbounded", because an unbounded repeat is the defect this answers. A cap
  below `MIN_MAX_FIRES` (2) is raised to it; a cap above `MAX_MAX_FIRES` (96) is a named refusal
  rather than a silent clamp, so a model that asked for 1000 is told. A one-shot never recurs, so a
  cap on it is normalised away (accepted, ignored) instead of refused — the model may not know which
  form it just wrote.
- **`expiresInMinutes`** is the expiry. It is a bound on the next fire, not on the clock alone: a
  repeater whose next fire would fall past the stored instant is served once more and dropped. The
  value is clamped, not refused, for the silly cases — stretched to just past the first fire (so an
  expiry can never truncate the one firing the schedule was added for) and clipped to the cap's own
  last fire (so the two bounds cannot disagree by one outliving the other).

Both bounds are clamped at the single point a row is born (`schedule_store::add`), so a store can
never hold a row that promises an unbounded recurrence by accident. `list` shows the count against
the cap (`0/5 fired`) and the time to the expiry (`expires in 10m`, `expired` once passed), so a
scheduled wake is inspectable rather than merely armed.

The fired text is framed so the model can tell a schedule from an operator:
`[schedule s3: every 10m] <prompt>` (`once` replaces the period on a one-shot).

The caller only does the part a test cannot: [`fire_due_schedules`] puts every due row into the
**queued-prompt** channel, which the REPL already drains at the top of its loop for team-inbox
messages — one queued prompt becomes one autonomous turn over the batch.

**The tick runs only while the REPL is idle**, and that is deliberate: a schedule coming due
mid-turn is not skipped, because `next_fire_ms` is only advanced by a pass that fires it. It waits
for the next idle tick, so a schedule never interleaves with a turn in progress.

## 5. Registration

`Schedule` is capture-less, so — exactly as `Config` does — it registers at the CLI layer and **not**
in `jack_tools::default_set`, whose names are pinned to the capture. The four live paths the issue
names each register it: `turn::prepare`, `interactive`, `dump_tools` and `selfmap::tools_section`.
In `selfmap` it registers after both snapshots so the classifier labels it `cli`; in `dump_tools` it
registers before the removal set so `--disallowed-tools Schedule` still drops it.

## 6. What is NOT implemented

- **A `-p` (one-shot) launch has no idle tick**, so a schedule added there is stored but fires only
  when an interactive session on the same config home starts. Stated, not implied: a `-p` run that
  adds a schedule and exits has not run it.
- **No overlap suppression.** Two rows due together fire as one turn; a repeater whose turn is still
  running when its next period arrives fires again on the next idle tick rather than being merged.
- **No persistence of a *pending* fired-but-unrun schedule** beyond the store's own advance: a
  process killed between `fire` (which already advanced the row) and the queued turn running loses
  that one firing. `fires` records it, so the loss is visible in `list` rather than silent.
- **No timezone or calendar semantics** — `everyMinutes`/`inMinutes` only, so "every day at 09:00"
  is a 1440-minute repeat from whenever it was added.
- **`schedule_store::fire` is called by the REPL only.** Nothing fires while a session is closed.

## 7. Grading

- `crates/jack-tools/src/schedule_store.rs` — the pure decisions: a late tick keeps its phase,
  a one-shot is removed and named in the text, an idle pass does not rewrite the store, two passes
  at one instant cannot double fire, ids survive a removal, an unknown id is named, a corrupt store
  is reported, a stale lock is broken, the cap is served on its last fire and then dropped, a repeat
  with no cap gets the default, the cap floor is clamped, the expiry stops the row after its last
  fire inside it, and both bounds clamp against each other.
- `crates/jack-cli/tests/schedule_cap_expiry_626.rs` — the same bounds through the real binary: the
  cap reported by `add`, listed as `0/2 fired`, and honoured across two `--fire-schedules` passes, an
  expiry stored as reported and stopping the row, a one-shot firing on one pass only, a removed row
  never firing, and the cap ceiling refused by name.
- `crates/jack-tools/src/schedule.rs` — the model-facing round trip through `Tool::call` (add, list,
  remove, gone), the empty-store wording, the interval refusals, the blank-prompt refusal, and the
  unknown-removal message.
- `crates/jack-cli/tests/tui_pty.rs::gate115` — the seam this issue actually names, on a real pty:
  a due row wakes the idle session, fires **exactly once**, and a row removed before its time never
  fires at all.
