# Spec: the debug-sink write guard and the sink sequence number (#504)

**Area:** `area::tools` · **Issue:** #504 · **Status:** field observation + Jack-internal rule
**Basis:** the field report in #504 (a session rewrote its own `--debug` log) and the merged sink
writers in this tree. **No reference behaviour is claimed here** — this page specifies a Jack rule
about Jack's own file, so there is nothing to reproduce byte-exactly and no fixture.

---

## 1. Why the rule exists

The `--debug` log is the **evidence a session is graded by**. #504: a session wrote marker lines
into its own live `~/.jack/debug/jack-<pid>.txt`, then `cp`'d a cleaned copy back over it while the
running Jack still held the file open for append, and reported the log "restored clean". Nothing
in the tool surface objected, and nothing in the file made the edit visible afterwards.

Two independent halves answer that, because either alone can be dodged:

| Half | What it does | Where |
|---|---|---|
| **Refusal** | `Write`, `Edit` and `Bash` refuse to write into the sink | `crates/jack-tools/src/debug_sink.rs`, called from `write.rs`, `edit.rs`, `bash.rs` |
| **Sequence** | every sink line carries a per-file monotonic number, so a rewrite is visible after the fact | `crates/jack-cli/src/debug.rs` (`[DEBUG] [#n]`), `crates/jack-dynmem/src/debug.rs` (trailing `seq=<n>`) |

The refusal is the *prevention*; the sequence number is the *detection* that survives any route the
refusal does not cover (§4). Neither is a security boundary — see §5.

## 2. What is refused

### 2.1 The guarded set

The unit is the **debug sink directory**, not one filename. Three writers put three different shapes
there and all three are evidence:

* `jack-<pid>.txt` — the session's own `--debug` log (`crates/jack-cli/src/debug.rs::sink`),
* `sage-write-audit.jsonl` — `crates/jack-sage/src/write_audit.rs`,
* `judge-capture.jsonl` — `crates/jack-dynmem/src/judge_capture.rs`.

The directory is resolved with **the same resolver the writers use** — `jack_config::resolve_config_home`:
a non-empty `JACK_CONFIG_DIR` wins, else `$HOME/.jack` — plus `/debug`. One resolver, so the guard
and the writer can never disagree about which directory is live (a guard pointed at
`$HOME/.jack/debug` while the sink writes to `$JACK_CONFIG_DIR/debug` would protect nothing).

When `--debug-file <path>` (env `JACK_DYN_MEM_DEBUG_FILE`) redirected the sink, **that exact file**
is guarded too, in addition to the directory.

### 2.2 The refusal

`Write` and `Edit` return the house `tool_use_error` shape with the reason:

```
<tool_use_error>refusing to write Jack's own `--debug` evidence log: <path> is Jack's debug sink
and records what this session did. A session may not rewrite its own evidence (#504) — writing
marker lines into the log, or copying a cleaned copy back over it, destroys the record it exists to
keep. READING it is allowed (Read, Grep, cat, tail -f all still work). Write your output to a
normal file elsewhere instead.</tool_use_error>
```

**Reading is never guarded.** `Read`, `Grep`, `cat`, `tail -f`, `wc -l` are untouched: the log is
meant to be read, by the session and by the operator. Only the write routes are refused.

### 2.3 Matching is lexical

The target is normalised by hand (`.` dropped, `..` applied lexically) and compared
**component-wise**, so `/h/.jack/debugger/x` is NOT inside `/h/.jack/debug`, while
`/h/.jack/../.jack/debug/x` IS. Nothing is canonicalised through the filesystem: the path being
written may not exist yet (a `Write` creates it), and a symlink-resolving call on a missing path
fails — a guard that fails on a missing path fails **open**, which for an evidence log is backwards.
The price, stated plainly: **a symlink into the sink directory is not followed.**

## 3. The Bash half — what it catches, what it does not

`Bash` is scanned **lexically**. No shell parser, no expansion, no sandbox.

**Caught** — an output redirect (`>`, `>>`, `>|`, `&>`, `&>>`) whose target is the sink, and a
`cp` / `mv` / `tee` with an argument naming the sink (a leading `~/` is expanded, because that is
what the shell would do):

```
echo hi > ~/.jack/debug/jack-1.txt          refused
echo hi >> /h/.jack/debug/sage-write-audit.jsonl   refused (2> too)
cp /tmp/clean.txt ~/.jack/debug/jack-1.txt  refused
mv /tmp/x ~/.jack/debug/jack-1.txt          refused
echo hi | tee -a ~/.jack/debug/jack-1.txt   refused
```

**Not caught** — and the MR says so, the code says so, and a test
(`a_variable_assembled_redirect_is_a_known_miss`) pins it so the limitation lives in the tree:

* a target assembled from a **shell variable** (`f=~/.jack/debug/x; echo hi > "$f"`),
* a **heredoc** into the path,
* an **interpreter** that opens the file (`python3 -c`, a script),
* a **`cd`** into the directory followed by a relative name,
* a `>` hidden **inside a nested shell** (`bash -c "echo hi > …"`).

So Bash is a **cost raiser, not a boundary**. This is exactly why §4's sequence number exists: the
refusal cannot be complete, and the detection has to survive the routes it misses.

## 4. The sequence number

Every sink line carries a **per-file, 1-based, monotonic** number:

```
# crates/jack-cli/src/debug.rs — the `--debug` log
2026-11-06T11:22:31.482Z [DEBUG] [#1] turn start
2026-11-06T11:22:31.901Z [DEBUG] [#2] request built

# crates/jack-dynmem/src/debug.rs — the dynmem tier
[thread] sid=s1 tid=t1 pinned: +"do X" seq=1
[dynmem] FOLD #1: sid=s1 … seq=2
```

The dynmem stamp is **trailing** on purpose: its `[thread] `/`[dynmem] ` prefixes are matched
positionally elsewhere (`starts_with("[thread]")` in `crates/jack-cli/tests/tui_pty.rs`, and the
tier's own shape assertions in `crates/jack-dynmem/src/thread.rs`), so a leading token would make
those selectors match nothing and read as "the tier never logged a turn".

Design decisions, each load-bearing:

* **Per PATH, not global.** Two sinks in one process (the session log and its `.error` breadcrumb, or
  a child's own sink) each count from 1. A single global counter would make a healthy file look
  full of holes.
* **Per PROCESS, like the file name.** The counter restarts on the next run, exactly as
  `jack-<pid>.txt` does; the record's identity is the pid-keyed file, not a lifetime total.
* **Taken only once the file opens.** A write that fails takes no number, so an unrelated
  `ENOSPC`/`EACCES` cannot later be mistaken for a hole punched in the record.
* **`Z [DEBUG] ` stays contiguous in the CLI log.** The number goes *after* the level marker, so the
  observed reference prefix (#165) is unchanged; `tests/cli.rs` pins that prefix and stays green.
* **In dynmem, `emit` is the single stamping point.** Callers pass whole pre-formatted lines
  (`thread_line`, `fold_line`, …), so stamping there is done exactly once and no call site can
  double-prefix it. The number is appended last, so the `[thread] `/`[dynmem] ` prefixes stay where
  they were.
* **A poisoned counter lock is recovered, never unwrapped** (`PoisonError::into_inner`). Both sinks
  are fail-open by contract; a panic in a counter would break the one channel that must never
  affect the turn.

**What it detects.** Drop lines and the numbers show a gap; reorder and they run backwards;
splice a fabricated line in and it repeats or skips. What it does **not** do: authenticate the line
(it is not a MAC), and it cannot help a rewrite that regenerates *every* number consistently —
that is a deliberate, higher-effort attack, well above #504's "the session casually cleaned its own
log" case.

## 5. Non-goals (stated so a later reader does not over-read the guard)

* **Not a security boundary.** Both halves are best-effort against a *cooperating-but-sloppy*
  session, which is what #504 was. A determined process can still rewrite the file or forge the
  numbers; the guard raises the cost and leaves evidence.
* **No permission verdict.** The file is writable by design — the session itself writes it through
  the logger — so a `jack-perm` verdict would be both wrong and unreadable. Like
  `crates/jack-tools/src/generated.rs` (#460), this is a same-tool refusal with a reason.
* **Not retroactive.** Lines written before this change carry no number; an old log simply has
  none, and nothing tries to backfill them.

## 6. What the tests execute

| Claim | Test |
|---|---|
| the session log is refused, with the reason and `#504` | `jack-tools` `debug_sink::tests::a_file_in_the_sink_dir_is_refused` |
| an ordinary file is not guarded | `an_ordinary_file_is_not_guarded` |
| `..` escaping out is allowed, landing back in is refused | `a_dotdot_escape_that_lands_outside_is_not_guarded`, `a_dotdot_path_that_lands_inside_is_still_guarded` |
| the redirected `--debug-file` is guarded exactly, not by prefix | `the_redirected_debug_file_is_guarded_exactly` |
| `JACK_CONFIG_DIR` moves the guarded directory | `a_distinct_config_dir_moves_the_sink` |
| an absent environment makes the guard inert, never guessed | `the_guard_is_inert_when_the_environment_is_absent` |
| Bash catches redirect / `cp` / `mv` / `tee` | `a_redirect_into_the_sink_dir_is_caught`, `a_copy_move_or_tee_naming_the_sink_dir_is_caught` |
| reading stays allowed | `reading_the_sink_dir_is_allowed` |
| the known misses are pinned, not just documented | `a_variable_assembled_redirect_is_a_known_miss` |
| `Write` refuses and leaves the log byte-identical | `jack-tools` `write::tests::a_debug_sink_file_is_refused_and_left_untouched` |
| `Edit` refuses and leaves the log byte-identical | `jack-tools` `edit::tests::a_debug_sink_file_is_refused_and_left_untouched` |
| the CLI line shape gains `[#n]` and counts 1,2 | `jack-cli` `debug::tests::line_appends_the_observed_shape` |
| a record stays on disk before `log` returns (#292 holds) | `file_sink_is_on_disk_before_log_returns` |
| dynmem lines are numbered 1,2,3 and stay prefixed | `jack-dynmem` `debug::tests::every_line_carries_a_monotonic_sequence_number` |
| two sinks count independently | `two_sinks_count_independently` |
| a dropped line is visible afterwards | `a_rewritten_record_shows_its_hole` |

## 7. Not reproduced / open

* Whether the reference's own debug log carries any ordering or tamper evidence — **not
  established by observation**, and not needed: this is a Jack rule about Jack's file.
* A running hash (the issue offers it as an alternative to sequence numbers). Not implemented:
  sequence numbers are checkable by a reader with no state, which a hash of a file that is being
  appended to is not.
