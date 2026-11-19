# Terminal restore on every exit path

**Status:** contract for `#557`. Written by **reading this tree at `f838afc2`** — no terminal was
killed, no test was run, nothing was compiled. Every code assertion below carries a `file:line` and
was re-read before it was written down. Where a fact could not be read from Jack's own source it
says so instead of being smoothed over (§10).

**Anchor:** this page has **two** trees, which is why it cannot use the single-sha form the other
`tui` pages use. The body's `path:line` cites are declared at **`f838afc2`** (the pre-fix tree it
describes); the OUTCOME block's cites are declared at **`8f82dfaa`** (the tree the fix landed on).
Every cite belongs to exactly one of the two, and the block it sits in says which.

**Extends:** `docs/spec/tui/interactive.md` §7 (`not reproduced — do not infer`) and
`docs/spec/tui/scrollback.md` §4 (mouse reporting is the selection mode).

> **OUTCOME — `#557` is closed, and this page is now history, not a live contract.** `#557` closed
> **2026-11-13T01:08:00**; the fix landed at **`a6dd0073`** ("Restore the terminal on every exit
> path (#557)"), merged by `23f5343c`. Everything below was written at **`f838afc2`** and describes
> the *pre-fix* tree. Its `file:line` cites were correct **there**, and several of its central
> findings are **false at `8f82dfaa`**. Read §2, §2.1, §4, §5 and §10 as the case that justified the
> fix, never as a description of current behaviour. What actually shipped, re-read at `8f82dfaa`:
>
> - **The SIGHUP gap (§2 row 4, §5 table) is closed.** `Screen::enter` now arms all three signals in
> one loop — `for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP]`
> (`crates/jack-cli/src/interactive.rs:557-558`) — so the "nobody / **none** / all five lost" row is
> no longer true. There is no empty fourth path.
> - **§3 form 1 shipped: one constant.** `TERMINAL_MODES_OFF` (`:387`) is
> `ESC[?1006l ?1002l ?1000l ?2004l ?1049l ?25h`, and every path writes **that** constant. The two
> paths are now structurally incapable of diverging, which was §3's preferred outcome.
> - **§4's option (i) shipped: a fourth static.** The "a pop is owed" fact left `struct Screen`
> entirely — the `kbd_enhanced: bool` field `:298` cited below **no longer exists**. It is now
> `static KBD_PUSHED` (`:415`), which signal context can read, and the pop's byte form is the
> constant `KBD_POP = ESC[<1u` (`:393`). So §2.1's boundary ("genuinely unreachable from where the
> restore runs") is the constraint that was **solved**, not one that still holds.
> - **Both paths run one function.** `restore_line_settings` (`:452`) is called by the signal handler
>   (`:524`, inside `restore_on_signal`) *and* by `impl Drop for Screen` (`:627`); its at-most-once
>   guard is the `SCREEN_TAKEN` swap (`:458`).
> - **The deficit this page exists to describe is gone.** §2's "the deficit is exactly two flags on
>   every signal path" and §11's "four of five on SIGTERM and SIGINT, none on SIGHUP" state the
>   *motivating* gap. Both are superseded: the off-sequence clears all five, paste included.
> - **§10's grep claim is now simply wrong.** It says "there is **no literal `2004` anywhere in
>   `crates/`** (grep over the whole tree, zero hits)". At `8f82dfaa` there is one, by design:
>   `\x1b[?2004l` in `TERMINAL_MODES_OFF` (`:387`). The bullet's *advice* still stands — a `2004l`
>   claim should be pinned on the emitted stream — but its factual premise has inverted.
>
> The one part of this page that is **still open** is §5's signal-ownership question, and it stays
> open on purpose: whether `signal_hook_registry`'s chain still reaches `record_fatal_signal` after
> `restore_on_signal` replaces the handler is a runtime property, settled by test, not by reading.

The terminal is a shared resource. Jack borrows it on start, changes several of its flags, and owes
it back unchanged on **every** way out. Today it pays that debt on one path and partially on two
others, and on a fourth it pays nothing. This page pins what "unchanged" means, which path owes
what, and the one rule that stops the set drifting apart again.

---

## 1. What Jack switches on, and where

All of it happens in `Screen::enter` (`crates/jack-cli/src/interactive.rs:357-434`). Five things,
switched on in this order:

| # | Flag / mode | Emitted as | Line | Recorded in |
|---|---|---|---|---|
| 1 | Bracketed paste + alternate screen + hide cursor | crossterm `EnableBracketedPaste, EnterAlternateScreen, Hide` | `:405` | — |
| 2 | Mouse reporting (cell + button-drag + SGR) | `ESC[?1000h ESC[?1002h ESC[?1006h` | `:408` | — |
| 3 | Keyboard-enhancement level `DISAMBIGUATE_ESCAPE_CODES` | crossterm `PushKeyboardEnhancementFlags` | `:422-428` | `kbd_enhanced` field `:298`, set at `:432` |

Two properties of this list matter for the rest of the page, and both are easy to miss:

- **Item 3 is conditional.** The push may legitimately fail — a terminal that does not support the
  protocol leaves `kbd_enhanced` **false** and the session runs on the bare-CR fallback
  (`:363` initialises it false). So "a pop is owed" is a *runtime fact*, not a constant. That is
  precisely why it cannot be handled by a hardcoded escape (§4).
- **Item 2 deliberately avoids crossterm's `EnableMouseCapture`**, which would also switch on
  `1003h`; the three modes are written raw instead (`:406-408`). The absence of `1003h` is part of
  the contract and is asserted by `gate17` (`crates/jack-cli/tests/tui_pty.rs:2682` in this page's
  tree `f838afc2`; `:2759` at `25267d79`, when a `#295` follow-up re-pointed it).

---

## 2. (a) The flag table — who restores what

The centre of this page. Four exit paths, plus the one nothing can be done about.

| Path | Trigger | Who runs the restore | Bytes emitted | Flags restored | **Flags NOT restored** |
|---|---|---|---|---|---|
| **Normal return** | turn loop ends, `/quit`, `Ctrl-D` on empty composer, `Ctrl-Q` | `impl Drop for Screen` (`:441-461`) | pop `ESC[<1u` (gated, `:453-455`) → `ESC[?1006l ?1002l ?1000l` (`:457`) → crossterm `DisableBracketedPaste, LeaveAlternateScreen, Show` (`:458`) | all five | **none** |
| **SIGTERM** | external `kill` | `restore_on_signal` (`:351`) → `restore_line_settings` (`:310`) | `ESC[?1006l ?1002l ?1000l ?1049l ?25h` (`:317`) | mouse ×3, alt screen, cursor, `ECHO`/`ICANON` | **keyboard-enhancement level, bracketed paste** |
| **SIGINT** | external `kill -INT` (not a typed `Ctrl-C`, which takes the clean path) | same as SIGTERM | same as SIGTERM | same as SIGTERM | **same two** |
| **SIGHUP** | terminal or shell closes, SSH drops | **nobody** — no arm exists (`:380-386`) | **none** | **nothing** | **all five** |
| **SIGKILL** | `kill -9` | **nobody, ever** | none | nothing | all five — unrecoverable by design |

Registered where: `libc::signal` for **SIGTERM** (`:380-382`) and **SIGINT** (`:384-386`), both to
`restore_on_signal`. There is **no SIGHUP arm anywhere in `interactive.rs`** — verified by grep over
the file. `sage_node` does arm all three (`crates/jack-cli/src/sage_node.rs:702`) but its handler
only stores the signal number into an atomic (`record_fatal_signal`, `:652`); it restores nothing.
So SIGHUP is not "handled badly" — it is **entirely absent from the restore story**, and a session
that dies of SIGHUP leaves the terminal in whatever state Jack last left it.

**The deficit is exactly two flags** on every signal path: the keyboard-enhancement level, and
bracketed paste. Everything else already comes back.

### 2.1 Why the signal deficit exists at all — the structural reason

This is not an oversight of two missing escape sequences; it is a boundary in the code, and the page
must say so or an implementer will "just add two writes" and produce something that cannot work.

`restore_line_settings` (`:310`) runs from a signal handler, so it is confined to
**async-signal-safe** operations: `tcgetattr`/`tcsetattr` and raw `write(2)`. It may not allocate,
lock, or call crossterm. The only state it can read is the three statics `:303-305`:

```rust
static SAVED_IFLAG: AtomicU32 = ...;   // :303
static SAVED_LFLAG: AtomicU32 = ...;   // :304
static SAVED_SET:   AtomicBool = ...;  // :305
```

But "is a pop owed" lives in `kbd_enhanced`, a **field on `struct Screen`** (`:298`) — an object the
handler cannot reach. The handler also cannot call `PopKeyboardEnhancementFlags`, because crossterm
is not async-signal-safe. The same applies to `DisableBracketedPaste`.

**So the fact "a pop is owed" is genuinely unreachable from where the restore runs.** That is the
constraint §4 has to satisfy.

---

## 3. (b) One sequence definition for every path — the load-bearing clause

`#557` done-when (3). If this section is honoured, the two-flag deficit cannot silently regrow.

**Rule.** There is **one** definition of "the terminal flags Jack owns and must clear", and every
restore path is expressed in terms of it. Two acceptable forms, and only these two:

1. **One constant.** A single `const` holding the complete off-sequence, written by every path with
   the same raw `write(2)`. The normal path stops using crossterm's `DisableBracketedPaste` and uses
   the same constant, which also removes the crossterm dependency from the comparison entirely.
2. **A test asserting byte-set equality.** If the paths keep different emit mechanisms (raw write on
   the signal path, crossterm on the Drop path), a test must assert that **the set of flags the two
   sequences clear is identical**, so that a flag added to one path and forgotten in the other reds.

**Why form 1 is preferred, stated plainly:** it makes the two paths *structurally* incapable of
diverging, rather than merely *tested* not to. Form 2 is accepted because the Drop path's crossterm
call is load-bearing for correctness today, and forcing it to raw writes is a bigger change than
`#557` needs to demand.

**What this rule buys:** the next person who adds a terminal mode to `Screen::enter` has exactly one
place to add its off-sequence. Today they have one obvious place (the Drop impl) and one they will
not find (a byte string in a signal handler).

**A caveat the implementer must not skip:** form 1 or 2 must cover the **conditional** pop. The pop
is not a fixed byte — it is emitted only when `kbd_enhanced` was true. So the comparison is over
"flags cleared", not over "bytes written", unless the pop's condition is also made available to
every path (§4).

---

## 4. (c) Where the "a pop is owed" fact lives — a CONSTRAINT, not an operator choice

The structural fact in §2.1 forces a decision. It is stated here as a **constraint the
implementation must satisfy**, not as a product question for the operator, and this page says which
and why: the only operator-visible consequence is whether a keyboard-enhancement level leaks into
the parent shell after a signal death, and §2 already contracts for exactly that. There is no taste
involved and nothing user-facing to choose.

**The constraint:** the fact "a pop is owed" must become reachable from signal context, or the pop
must move out of signal context. Exactly two placements satisfy it:

- **(i) A fourth static.** Add `static KBD_PUSHED: AtomicBool`, written by `Screen::enter` when the
  push succeeds and cleared by the Drop path, read by `restore_line_settings`. The pop's byte form
  is the constant `ESC[<1u`, which a raw `write(2)` can emit async-signal-safely — which is
  precisely why crossterm cannot be called there but the sequence can still be sent.
- **(ii) Move the pop off the signal path** into a bounded, normal-context teardown that the handler
  schedules and the process completes before exit.

**Why (i) is the smaller change:** it reuses the existing three-static pattern (`:303-305`), needs no
new thread or handoff, and keeps the handler's guarantee that the restore is immediate. **Why (ii)
may still be right:** it also gives bracketed paste (`2004l`) a home, which (i) only partly
addresses, and it removes the last dependency on "the handler happens to run before exit". The
implementer picks; **the page requires that whichever is chosen, the SIGHUP path (§5) and the paste
flag (§2) are answered in the same breath**, because a fix that closes the pop and leaves SIGHUP
empty has moved the debt, not paid it.

**Explicitly out of scope for this constraint:** the exact byte crossterm emits for bracketed-paste
off. See §10 — it cannot be read from this repository.

---

## 5. Signal ownership — three installers, and an open question

Three separate places install signal handlers, and they do not compose by default:

1. **`sage_node::install_shutdown_teardown()`** — called from `main` at
   `crates/jack-cli/src/main.rs:1049`, **before** `run(cli)` at `:1052`. Arms SIGTERM/SIGHUP/SIGINT
   to `record_fatal_signal` (`sage_node.rs:702`), which only stores into an atomic (`:652`).
   Installed first so it is active for every path, including early refusals.
2. **`Screen::enter`** — `libc::signal` for SIGTERM (`:380-382`) and SIGINT (`:384-386`) to
   `restore_on_signal`. Because this runs **after** (1) and `libc::signal` **replaces** rather than
   chains, `restore_on_signal` is the handler in force for a running TUI, not
   `record_fatal_signal`.
3. **`turn::spawn_peer_cleanup`** — the turn path's peer cleanup, which per `#329` **owns** SIGTERM
   for a held session, and whose documentation at `crates/jack-cli/src/turn.rs:895-896` states that
   tokio's registration goes through `signal_hook_registry`, which **chains** to
   `record_fatal_signal`.
4. **`turn::run_turn`** — the plain `-p` driver, which per `#621` now owns **SIGTERM as well as
   SIGINT** for a print run. It arms `tokio::signal::unix` listeners for both and hands each to the
   driver via `sage_node::yield_sigterm_to_print_driver` /
   `yield_sigint_to_print_driver` (both set the same `PEER_OWNS_*` flags
   [`signal_is_peer_owned`] reads). **This reverses the `#329` arrangement for SIGTERM on the `-p`
   path**: the signal used to stay with the watcher, which detached the node and re-raised, so the
   run died OF the signal. It now trips the driver's `CancelToken`, the turn loop returns, and the
   run writes a terminal `result` frame carrying `graph_counts`, usage and an honest
   `stop_reason: "interrupted"`, then exits **143**. Without that, half the trials in a benchmark
   A/B (the timeouts) reported no per-run summary at all.

**Open question — to be settled BY TEST, not by argument.** The chaining premise in (3) was written
about a world where `sage_node`'s handler was the one in force. After `Screen::enter` replaces the
SIGTERM handler with `restore_on_signal`, does the chain that `spawn_peer_cleanup` relies on still
exist? For it to, `restore_on_signal` would have to reach `record_fatal_signal` — and it does
(`:351-354` calls it immediately after the restore). **Whether that is sufficient for the peer
cleanup's "owns, not assumed" guarantee is the thing `#557` asks to prove**, and this page
deliberately does not resolve it: the answer depends on `signal_hook_registry`'s re-raise behaviour
under a replaced handler, which is a runtime property. `gate6` does not test it. **A test must.**

| Signal | `sage_node` arms | `interactive` arms | Peer cleanup claims | `-p` driver (`#621`) | Restore actually runs |
|---|---|---|---|---|---|
| SIGTERM | yes (`:702`) | yes, replaces (`:380`) | yes (`#329`) | **yes** (`yield_sigterm_to_print_driver`) | `restore_on_signal` |
| SIGINT | yes (`:702`) | yes, replaces (`:384`) | yes (`sage_node.rs:680`) | **yes** (`yield_sigint_to_print_driver`) | `restore_on_signal` |
| SIGHUP | yes (`:702`) | **no** | no | **no** — stays with the watcher | **nothing** |

The `-p` column is per-path state, not process-wide: the handoffs are permanent for the process
once a print run arms them, but a held session (`--input-format stream-json`) hands SIGTERM to the
**peer arm** instead (`yield_termination_to_peer`), so the two owners never both act on one run.


---

## 6. (d) The Ctrl+C bound

Today's behaviour, from the tree:

- `CTRL_C_EXIT_WINDOW` is **800 ms** (`:60`).
- `Ctrl-C` is a **double-press**: the first press interrupts a running turn, or on an idle composer
  is forwarded as `Interrupt` so the driver can show the hint; a second press within the window
  exits (`:3853`, arm at `:4155`).
- During a turn, `Interrupt` cancels the lead's own turn (`:2500` `turn_cancel.cancel()`), cancels
  foreground registry tasks (`cancel_foreground_tasks`, `:2528`), and kills the lead's own
  foreground command group (`kill_foreground_children`, `:2545-2548`) — the last one because
  `bash::run` blocks in a `try_wait` poll that dropping the tool future cannot reach (`:2542-2545`).

**The contract, stated as four bounds rather than one repro timing.** A single stopwatch number is
not a contract — it becomes true or false by luck on a loaded runner. These four are checkable:

1. **The first press during a turn never exits.** It cancels; the session survives. (`gate22`,
   `tui_pty.rs:3840`, and `gate5`, `:1851`, cover the exit-key halves.)
2. **With a tool call in flight, the foreground process group is gone within a probe deadline.** The
   child must not outlive the interrupt. This is the bound `gate83`'s shape tests (`:11817`) —
   a deadline on a probe, not a sleep.
3. **The cancelled turn issues no further model request.** Checked by sampling after the cancel
   (`accept_435`'s two-sample shape, `:11969-11981`).
4. **The composer accepts the next submission** once the cancel settles — the session is *usable*,
   not merely alive.

**A trap for whoever writes the test:** `wait_exit(N)` in the pty harness takes **seconds, not an
exit code** (`tui_pty.rs:1371`, e.g. `wait_exit(15)` meaning "within 15 s" at `:9853`). A bound
written as `wait_exit(6)` is a six-second deadline, not "expects exit status 6". Use
`wait_exit_code` (`:1378`) when the status is what is being asserted.

---

## 7. Mouse reporting is the selection mode — cross-reference

`docs/spec/tui/scrollback.md` §4 (lines `70-74`) already contracts the same flag set from the other
direction: the terminal is switched to `1000h` + `1002h` + `1006h`, explicitly **not** `1003h`, and
restored on exit, with `gate17` (`tui_pty.rs:2682`) asserting those bytes and the absence of `1003h`.

**Its citations had drifted — now repaired, and not the way this note first read it.** That page
cited `crates/jack-cli/src/interactive.rs:253` for the switch-on and `:271` for the restore. Judged
against **this** tree those would be `:408` (on) and `:457` (off), with the signal-path copy at
`:317` — but `scrollback.md` anchors at **`a37e8c30`**, not here, and against *its* tree only the
first cite was wrong: `:253` is `out.flush()?;`, the write is `:252`. `:271` was correct all along
(it is the off-write in both trees). So the prose was right, one line number was off by one, and the
rest was this note comparing two different trees. Fixed in `scrollback.md` itself (`:252`).

One direction of reading is worth stating: `scrollback.md` describes mouse reporting as a
**selection-mode** requirement (it is how a drag selects). This page treats the same three modes as
**restore** debt. Both are true; they are the same flags seen from two sides.

---

## 8. (e) Acceptance — what is byte-testable and what needs a real pane

Requirement: *a killed session leaves a usable shell, with no `reset` typed.*

**Byte-testable from the pty stream** — these can be asserted with the existing harness:

| Assertion | Why it is enough |
|---|---|
| Every off-flag present, in order, on each path | the stream is the only channel the terminal reads |
| `ECHO`/`ICANON` match pre-launch | already done by `gate6` (`:1868`) |
| mouse `1006l 1002l 1000l` present on the signal path | **missing today**; this is gap 1 |
| keyboard-enhancement pop present on the signal path | **missing today**; this is gap 2 |
| **no restore bytes at all** on SIGHUP | pins that SIGHUP is the empty path (§2) rather than "probably fine" |

**Needs a real pane** — the harness cannot prove it: that the shell is genuinely **usable without
`reset`**. The harness re-implements `ESC[?1049l` as its own `clear()` (`tui_pty.rs:912`), so it
simulates leaving the alternate screen rather than making a real terminal do it. Anything about the
operator's actual terminal state after death is therefore outside the harness's reach.

**Permanently uncovered:** SIGKILL. Nothing can run a handler there; this is a fact, not a gap to
close, and the page records it so no one reads a green suite as "every exit path".

---

## 9. Existing coverage, and exactly what it misses

| Gate | Asserts | Misses |
|---|---|---|
| `gate6_restores_the_tty_line_settings_on_signal` (`:1868`) | `ECHO`/`ICANON` match pre-launch after SIGINT and SIGTERM | mouse off-flags, keyboard pop, paste-off, SIGHUP — **the whole of gaps 1 and 2** |
| `gate17_mouse_reporting_is_the_selection_mode_set` (`:2682`) | the three `h` modes on start, and no `1003h` | that they come back **off** on a signal |
| `gate92_keyboard_enhancement_is_pushed_popped_and_shift_enter_inserts_a_newline` (`:13139`) | push `ESC[>1u` (`:13146`) **and the pop as real bytes** `ESC[<1u` (`:13207`) with a failure message | the **signal** path's pop — it tests the Drop path only |
| `gate5_exits_on_ctrl_c` (`:1851`), `gate22_ctrl_c_double_press_and_ctrl_d_empty_only` (`:3840`) | the exit-key contract | tool-in-flight kill and no-further-request bounds (§6) |

**Correction to a claim about this table.** An earlier reading said "the only pop assertion in the
suite is a comment at `tui_pty.rs:13204`". **That is false**, and it is recorded here rather than
quietly dropped. `:13204` is a comment *beside* a live assertion; `:13207` asserts the pop bytes
with a failure message. So the **normal** path's pop is already byte-gated — the gap is the
**signal** path's pop, which no gate covers. The distinction matters: it means `gate6` is weaker
than done-when 1 for the four restore flags, not that the pop was never tested anywhere.

---

## 10. Not covered — do not infer

- **The exact byte crossterm emits for bracketed paste off was not read.** There is **no literal
  `2004` anywhere in `crates/`** (grep over the whole tree, zero hits): the normal path disables
  paste only through crossterm's `DisableBracketedPaste` (`:458`), whose byte comes from inside the
  crossterm crate — and that crate's source is not on this machine. **Any `2004l` claim is
  version-dependent and must be pinned by test on the emitted stream, not by a source citation.**
- **Nothing was measured at runtime.** No terminal was killed; no pty was driven. Every claim here
  is code reading at `f838afc2`.
- **The chaining question in §5 is open**, deliberately, and must be settled by test.
- **SIGKILL is permanently uncovered** (§8).
- **The real-pane half of §8 was not observed.**

---

## 11. The contract in one paragraph

Jack owns five terminal flags and must clear all five on every exit it can observe. It clears all
five on a normal return, four of five on SIGTERM and SIGINT, and none on SIGHUP. The missing two are
the keyboard-enhancement level and bracketed paste, and they are missing because the fact "a pop is
owed" is a `Screen` field while the restore runs in signal context (§2.1). The fix is not two extra
writes: it is (i) one definition of the owned-flag set that every path uses (§3), (ii) a home for
the pop-owed fact that signal context can read (§4), and (iii) a SIGHUP arm, so the fourth path
stops restoring nothing (§5).
