# `Monitor` — the background script that wakes the lead (#431)

Status: **implemented** in `crates/jack-tools/src/monitor.rs`, wired to a session sink by
`crates/jack-cli/src/monitor_relay.rs`. The model-facing contract (name, description, schema) is the
captured `Monitor` entry in `conformance/fixtures/tools/tools.json`; this page records what Jack
does with it, and marks which parts are the capture's and which are Jack's own.

## 1. Why the tool exists

`crates/jack-tools/src/descriptions/Bash.txt:22` tells the model to "Use the Monitor tool to stream
events from a background process". Until #431 the build shipped no such tool: the guidance named a
tool the model could not call, so a lane watching CI had to fall back to a blocking shell loop. The
registration is therefore not a new capability but the completion of one the surface already
promised.

## 2. The model-facing shape (captured)

From the `Monitor` entry in `conformance/fixtures/tools/tools.json` (authoritative):

- `description` — embedded verbatim from `descriptions/Monitor.txt` (1,986 chars, byte-identical to
  the capture).
- `input_schema` — `command` (string, `minLength: 1`) and `description` (string, `minLength: 1`)
  both **required**; `timeoutSeconds` (integer, `exclusiveMinimum: 0`, `maximum: 86400`, default
  1200); `additionalProperties: false`.

The description states the behavioural difference from `Bash` with `run_in_background: true`: that
one notifies **once, on exit**; this one notifies **while the script is still running**, in ~5 s
windows of new output, and again on exit. The window interval is `SAMPLE_INTERVAL`
(`Duration::from_secs(5)`).

## 3. Argument handling

| Input | Behaviour |
|---|---|
| `command` missing, not a string, or blank | `Outcome::Error` — the capture's `minLength: 1` |
| `description` missing, not a string, or blank | `Outcome::Error` |
| `timeoutSeconds` absent | 1200 s |
| `timeoutSeconds` outside `1..=86400`, or not an integer | `Outcome::Error` naming the unit. It is **refused, never clamped**: the capture calls out the milliseconds mistake (`timeoutSeconds: 600000`) by name, and a silent clamp would look accepted while killing the script ~7 days early |

## 4. What the tool does with the script

- It runs `$SHELL -c <command>` with the working directory and stdin of the calling
  `ToolContext` — the same profile shell `Bash` uses (`crate::bash::profile_shell`).
- It spawns into its **own process group** (`process_group(0)`), so a timeout kill takes descendants
  with it, and joins `bash.rs`'s live-group table (`track_group` / `untrack_group_of`) so the CLI
  exit path (`kill_live_children`) does not leave it running past Jack.
- It applies the **same confinement `Bash` applies** (#428): `JACK_SANDBOX` resolves once
  (`crate::bash::confinement_from_process`), and when it is on, the same `SandboxSpec` is built from
  the context and armed between `process_group` and `spawn`. A monitor is therefore never a way to
  run a command a `Bash` call would have confined.
- stdout and stderr are drained on two threads into **one** merged buffer, so a full pipe cannot
  wedge the script and the sampler sees a single stream. Both are also written, flushed per chunk,
  to the job log.
- The tool call itself **returns immediately** — the script outlives it.

## 5. Delivery to the lead (Jack's own design)

The tool owns *how* a script is started; the session owns *what the output does*. The seam is
`jack_tools::MonitorSink`:

```rust
fn output_dir(&self) -> PathBuf;
fn started(&self, job: MonitorJob) {}   // default no-op
fn event(&self, event: MonitorEvent);
```

Ordering is fixed: `started` once, then `event` for each window oldest first, ending with exactly
one event whose `exit` is set. A window delivered after the terminal event is therefore
unrepresentable.

The CLI's one implementation (`MonitorRelay`) is shared by both live launches — and, since #491, by
every child spawned from them — so they cannot differ:

1. It deposits each window on the session's report `NotificationChannel` as a folded report
   (`[monitor "<label>" output]` / `[monitor "<label>" finished: <ending>]`, then the script's
   bytes, then the full-output path). An unchanged window is folded rather than deposited, and the
   report that follows a folded run says so in its header (§5.2). Reusing that channel means ONE
   tested wake path — the same
   one both drivers already drain — instead of a second notification system with its own timing.
   A window is deposited **before** the wake fires, so the relay turn always finds a non-empty
   queue. #463: the channel's fold now carries a **progress/ending** flag, and only the terminal
   event is a `completed`/`failed` report. A mid-stream window is an `update`; folding it as a
   completion made the lead stop watching after the first sample while the script kept printing.
   The flag also keeps the durable report log to **endings** — a window is transient.
2. It fires the driver's **own waker** (the interactive loop's `Notify`; the same callback
   `TaskRegistry::on_change` uses). The interactive idle loop selects on a keystroke, the sub-agent
   tree and one `Notify` — it never polls the channel — so a deposit alone would wait for the user
   to type, which is the opposite of the contract.

It deliberately **registers nothing on `TaskRegistry`.** `StopWorker` stops a *worker* by setting a
token the agent polls at its loop boundaries, and a monitor is a detached shell that never polls
one, so an entry would show a row the stop key cannot stop. It would also make `-p`'s end-of-run
wait (`relay_background`, which loops while `TaskRegistry::running() > 0` under an **unbounded**
default deadline) hold the process open for the script's whole life. The documented control on a
monitor is its own `timeoutSeconds`.

### 5.1 Watch hygiene (#471)

Because a monitor is not a registry row, nothing else in the session could see it, and watchers
piled up: five live pipeline pollers in one lane, two on the same dead pipeline, and a `while :`
scanner that outlived its work by 40+ minutes. The sink therefore keeps its **own** live set, and
the tool and the TUI read that one set:

- `MonitorSink::live()` returns the watches still running (`id`, `description`, `command`,
  `age_secs`). `started` inserts; the event carrying an `exit` removes. A mid-stream window is not
  an exit (the #463 rule).
- Every arm result names the whole live set (and carries `liveWatchCount` / `liveWatches` in its
  data payload), so the lead can see what it already has running rather than arming blind.
- Arming a watch on the **same command** (whitespace-normalised) is not a second poller: the sink
  stops the old watch's process group and the result says `Replaced the previous watch…`. A sink
  that cannot stop (no process group on this platform) refuses the duplicate by name instead.
- The arm result states the bound whenever it could be mistaken for unbounded: when
  `timeoutSeconds` was omitted (the 1200 s default applies) and when the command looks like a loop
  with no exit condition (`while :`, `while true`, `until false`, `tail -f`, …). The cap is
  unchanged — this is a warning, not a second limit.
- `stop_all()` stops every live watch by signalling its own process group; the interactive
  `Ctrl-K` (`InputEvent::StopAgents`) calls it and reports `N live monitor(s) stopped` in the same
  notice that reports agents and shell groups. The status row draws the live count
  (`1 monitor` / `N monitors`, nothing at `0`) from `UiEvent::MonitorsChanged`, which the runner
  pushes from this registry on every start/stop/exit.

The model-facing description stays the captured 1,986-char text: this knowledge is delivered in the
tool **result** and the status row, not by paraphrasing the capture.

### 5.2 An unchanged window is not a wake (#768)

The sampler emits a window whenever the script printed **anything** in the interval, which is the
capture's contract. A script that repeats itself — the documented `until <check>; do sleep 2;
done` echoing the same line each tick, a `tail -f` that reprints, a poller whose status line has
not moved — therefore deposited a window **and fired the waker every interval** carrying bytes the
lead already had. Each wake interrupts an idle driver to start a relay turn that narrates nothing.

`MonitorRelay` now compares each mid-stream window with the one it last **delivered** for the same
job (keyed by job id, FNV-1a 64 over the bytes plus their length). An identical window is folded:
no deposit, no wake. Its `--debug` line is `jack-monitor fold=<id> folded=<n> bytes=<n>`, so a log
that already shows `tool=Monitor window=` every interval can still be told from a session whose lead
was woken every interval.

- The fold is recorded, not silent. The next window that differs, and the job's ending, name the
  run they absorbed (`[monitor "…" output 3 unchanged window(s) folded]`), so a watch that reprinted
  one line for a minute reads as **quiet**, not as broken. The count rides the header so it survives
  the fold that keeps a report's first line.
- A **terminal** event is never folded, even when its closing residue repeats the last window: how
  the job ended is the one thing a lead must always be woken for. The entry is dropped with the
  watch, so a reused job id starts fresh rather than being folded against a dead job's window.
- The comparison is per job, so two watches printing the same bytes never fold each other, and the
  first window of a watch is always delivered.
- No output is lost: the script's bytes are in the window that IS delivered and in the job log at
  the path every rendered window names.

#### A stalled watch is reported once, then folded silently

The fold above removes the *wake*, but it also removes the only thing that would ever have said the
watch is stuck: the transcript simply goes quiet, and a lead promised "you will be woken as it
prints" cannot tell a silent watch from a dead one. The fold therefore carries its own clock.

- The clock starts at the **first repeat**, not at the window's delivery. The question is "how long
  has it been stuck", not "how long has this window existed" — a window delivered ten minutes ago
  that only began repeating now has not been stalled for ten minutes.
- Once one uninterrupted run of repeats passes `JACK_MONITOR_STALL_SECS` (default **120 s** — the
  issue measured the stuck watch reprinting "roughly every 1-2 minutes"), the sink delivers **one**
  report: `[monitor "…" stalled: no new output for 120s]`, with the `--debug` line
  `jack-monitor stall=<id> quiet=<n>s folded=<n>`. Every further repeat of that run is folded
  silently, so a watch stuck for twenty minutes produces one report and not twenty.
- The report is **not** an ending and not a failure. `terminal` stays false, the live count still
  holds the driver, `-p` keeps waiting, and `timeoutSeconds` still bounds the job. It is the
  information the fold withheld, said once.
- The unchanged bytes are **not** re-sent with it: the lead already had them on the last delivery
  and in the job log, and sending them again would be the very repetition the fold exists to stop.
- New output ends the run, so a recovered poller is delivered normally, reads as progress, and can
  stall **again** later — a separate fact about a still-live job, reported once in its own right.
- `JACK_MONITOR_STALL_SECS=0` keeps the fold and drops the report, for a caller who only wanted the
  wakes stopped. A malformed value falls back to the default, because a typo must not silently
  switch the report off.
- A watch that prints **nothing at all** cannot be detected this way — there is no window to
  observe — and is bounded by the `timeoutSeconds` the arm result already states. This module never
  invents a second timer for a job it has heard nothing from.

Job logs live at `<config-home>/monitor/<session-id>/<job-id>.log`
(`jack_tools::session_output_dir`), so two sessions never share a file and a resumed session can
find the path its tool result named. A spawned child shares its session's sink, so its watches use
the session's own directory; job ids are minted per process and the child runs in-process, so a
child's log can never collide with the lead's.

## 6. Wiring and the refusal

`default_set` registers `MonitorTool::unwired()` — advertised, but every call refused. Every path
that HAS a session replaces the registration by name (`ToolSet::register` replaces):

- The **interactive lead** (`run_interactive`) and the **`-p` turn** (`run_turn`) each build one
  `MonitorRelay` over that session's report channel and driver waker (§5).
- A **spawned child** (`ChildFactory::build`, `crates/jack-cli/src/subagents.rs`) is rebuilt from
  `default_set`, so before #491 it inherited the UNWIRED tool: a child — and every child it spawned
  in turn — refused every `Monitor` call while its lead could arm one on the same build. #491 fixes
  this by handing the factory the **session's own sink** (the same `Arc<dyn MonitorSink>` the lead
  registered), so a child's monitor deposits on the same report channel and fires the same waker a
  finished child report uses, and it shares the session's live set and job-log directory. The
  registration happens BEFORE the child's allowlist removal, so a read-only type (`Explore`,
  `Plan`, `verification`) still has `Monitor` removed rather than gaining an unclassified shell.

Paths that genuinely have no session stay unwired: `--invoke-tool` (a one-shot process with no
session), `--dump-tools` (it lists definitions and calls no tool, so the refusal is unreachable
there), and an embedder that constructs `default_set` without installing a session sink. Such a
call refuses with a message saying the session has no background-report sink — advertising a tool
that would start a script nobody can be woken by is worse than not advertising it — rather than a
silent foreground run. Since #491 that refusal is also **logged** through
`jack_provider::debug::log` before it is returned:

```
tool=Monitor refused=no-background-report-sink call_id=<id> cwd=<dir> ...
```

The line names the tool and the call context, so `--debug` says *which* construction lacked a sink;
before #491 the refusal left no trace at all.

`Monitor` is in `EAGER_CORE`, not the deferred pool: `Bash.txt` points the model at it by name, and
a pooled Monitor would be stubbed, so the first call would be refused with a load-and-retry hint —
an extra turn to reach a tool the guidance already told it to call.

### 6.1 The lifecycle is observable in `--debug` (#491)

Every lifecycle event writes one `jack_provider::debug::log` line, so a `--debug` log can be read
for what a session's Monitor actually did rather than inferred from the model's paraphrase:

```
tool=Monitor armed=<id> command=<first line, collapsed, <=120 chars> timeout=<n>s
tool=Monitor refused=no-background-report-sink call_id=<id> cwd=<dir> ...
tool=Monitor window=<id> bytes=<n> lines=<n> first=<first line> sample_interval_ms=<n>
tool=Monitor exit=<id> ending=<exited|signal|timed_out> code=<N|none> timeout=<n>s
```

`window=` is written once per window the sampler **emits**, including the terminal residue;
`exit=` carries separate fields because `MonitorExit::describe` is prose, and `code=none` covers
both a signal kill and a `timeoutSeconds` kill (`ending` tells them apart).

Two limits, stated rather than implied:

- **The line is written at the producer.** `MonitorSink::event` returns `()`, and the report
  channel's `notify` returns `()`, so a sink that drops an event is unobservable from either side.
  `window=` therefore proves the sampler emitted a window with that content — not that a lead was
  woken by it.
- **At most one `window=` line per `sample_interval`** (5 s by default): a chatty script is
  coalesced, so the line counts emissions, not lines printed. `bytes=` and `lines=` are the window
  and `first=` is its first non-empty line, collapsed and truncated exactly as the live set's
  command summary is.

## 7. What is NOT established

- **No live capture of Jack's own delivery.** The behaviour above is implemented from the captured
  wire contract; the mid-stream/terminal distinction is graded by
  `crates/jack-tools/src/monitor.rs::tests`
  (`output_arrives_while_the_script_is_still_running`) and end to end by
  `crates/jack-cli/tests/tui_pty.rs::accept_431_a_monitored_script_wakes_the_lead_while_it_is_still_running`.
  #491's child half is graded by
  `crates/jack-cli/tests/tui_pty.rs::accept_491_a_spawned_child_can_arm_a_monitor_the_lead_is_woken_by`
  (in one session the lead arms a watch, a spawned child arms its own, and the child's window
  reaches a lead request with no further prompting) and by
  `crates/jack-tools/src/monitor.rs::tests::an_unwired_refusal_is_logged_with_its_context`.
  #491's `--debug` lifecycle is graded by
  `crates/jack-tools/src/monitor.rs::tests::a_monitors_whole_lifecycle_is_logged_in_debug`, which
  asserts all four lines in §6.1 for one armed watch (the refusal with its own call id, `armed=`
  with the returned id, two `window=` lines selected on that id, and `exit=` with `code=0`). It
  lives in `jack-tools` deliberately: CI's `test` job runs `cargo test --workspace --features
  jack-tui/tui` and never enables `jack-cli/live-transport`, so a witness behind that feature would
  compile out and a green job would prove nothing.
  No reference-binary run of a monitor was recorded for this page.
- ~~The background tasks indicator is not driven by a monitor.~~ **Established (#617).** The
  description's claim that the label is "shown in the background tasks indicator" is now true. A
  live watch is a row of the `ctrl+b` surface, labelled with the `description` it was armed with,
  and the status row names the live labels beside its count rather than a bare figure. The
  `TaskRegistry` reasoning in §5 still holds and is untouched: the row is not a registry entry, it
  is published on the monitor sink's own event (`KIND_MONITOR`), which is why the stop differs
  (see the next bullet). Witness:
  `crates/jack-cli/tests/tui_pty.rs::gate117_a_live_monitor_is_listed_and_stoppable_from_the_background_surface`,
  which asserts the label on the status row and in the open panel, so several live watches are
  distinguishable by label.
- ~~No per-watch stop from the TUI.~~ **Established (#617).** One named watch is stopped without
  stopping the others: `ctrl+x` ends the row the open panel has selected (`monitors.stop_one` by
  process group, never `tasks.cancel`), and the panel teaches that chord from the live keymap, so a
  rebind is named under its new key and an unbind drops the hint (T-50). The session-wide `ctrl+k`
  → `stop_all` (#471) is unchanged and remains the other instrument: `ctrl+k` ends everything,
  `ctrl+x` ends the one row. The model-facing duplicate rule (re-arming the same command replaces
  it) is likewise unchanged. The same witness asserts the stop, that only the selected watch ends,
  and that the pane names what it stopped.
