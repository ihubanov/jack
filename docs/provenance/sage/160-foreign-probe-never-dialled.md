# Provenance — sage — #160 a zombie pid adopted the stranger, and one dial sample called a live address dead

**Companion to `160-foreign-node-reprobe-race.md`**, which records the failure and the pacing fix that
shipped (`f4893133a`, `e7f7e79a6`, `b6647c99`). This row adds the two causes that fix left in place:
the ownership rule treats a zombie pid as alive, and a single 400 ms connect sample is too thin to
answer under load.

**The observation.** `node_reattach_733::a_foreign_node_answering_on_the_old_port_is_never_re_attached`
failed on `main` and on three consecutive fix attempts (pr-161, pr-162, pr-163) at
`node_reattach_733.rs:666`, which is the **deadline** assert inside `wait_for`, after the full 240 s.
The measured session stderr carried `memory node LOST … re-probing on a backoff (#733)` — so the
session had already reported the outage — while the foreign stub's request record held only
`/v1/embed`, `/v1/memory/hybrid` and `/v1/memory/query` and **no `PROBE` line**. `probes()` counts
the bare `TcpStream::connect()` the ownership check makes, so the witness said the check never
dialled the address it was backing off to.

That reading invited a "the probe is gated off" theory, and the mode guard was the obvious
candidate. It is the wrong one, and this was established by reading, not by assumption:

- `memory_mode()` reads **only** `JACK_MEMORY` (`crates/jack-config/src/lib.rs:167`); `JACK_SAGE_URL`
  has no part in it, and an unset variable resolves to `Managed` (`lib.rs:211-212`).
- The test removes the variable outright — `.env_remove("JACK_MEMORY")` (`node_reattach_733.rs:637`)
  — so the mode here is `Managed` and `reprobe_owned_url`'s guard is satisfied.
- `sage_home()` resolves too, because the test sets `JACK_CONFIG_DIR` and `config_home_from`
  (`sage_node.rs:1435-1439`) honours it without `$HOME`.

The dial happens on both paths — so the missing `PROBE` was not a skipped call site. What it was, was
a dial that **could not succeed**. `Managed` → `node_is_jacks` → `addr_answers`
(`sage_node.rs:2765-2770`). Two independent faults made the same dial read `false`:

**Fault 1 — a zombie pid "proves" ownership.** `is_alive` answered "does `/proc/<pid>` exist"
(`sage_node.rs:1140-1142`), and a zombie keeps that entry until its parent reaps it while serving
nothing. `attach_plan` Attaches on `pid_matches && port_answers` (`sage_node.rs:2905`), and
`sentinel_pid_matches` → `process_matches` → `is_alive` is the `pid_matches` side. The test kills the
node; a FOREIGN node binds the port it freed; the zombie's `/proc` entry still says "alive", so the
pair reads (alive, answering) and the re-probe **adopts the stranger**. That is exactly the behaviour
the arm's name forbids.

**Fault 2 — one sample is too thin to answer.** `addr_answers` made a single 400 ms
`connect_timeout`. Measured on the ARM build host with 16 burners, the live listening address read
`false` four times in one run and `true` on the very next sample: a listen backlog delays the accept
past one window, so one scheduling slice is answering a question about the address.

**What actually starves it — the arithmetic.** `probe_failed` (`sage.rs:1128-1140`) is a doubling
ladder from `REATTACH_BASE` (1 s): the waits it records are 1, 2, 4, 8 … capped at `REATTACH_MAX`
(30 s). The wait loop (`node_reattach_733.rs:919-934`) releases one round per 1.1 s and stops at
`FOREIGN_ROUNDS = 11` (`:58`), so rounds 2..11 span about 11 s. Against that ladder the budget
affords roughly **three** probes (≈2.4 s, 4.4 s, 8.8 s) before the next wait is 8 s and there is no
round left to carry it. The only margin is that one degraded recall can probe twice
(`sage.rs:2153`, `:2236`). Under eight `yes` burners on ARM a single 400 ms `connect_timeout` miss
(`addr_answers`, `sage_node.rs:2768`) is enough to push the ladder on and spend the budget, and the
run then sits out the remaining 220 s to the deadline.

So the failure is marginal rather than absolute — at the pacing-fixed head, burners up, the arm ran
**5/5 PASS** (77.9 / 288.2 / 26.9 / 34.1 / 30.5 s on `dc6294fde`, load peaking 14.82), passing with
steps 8 and 16 s of the ladder still unclimbed. Those runs reach the deadline only when one sample
misreads. The heavy lane lock is the other variable: the 288 s run was a shared-lock queue, not a
hang, and the test needs the `jack` binary so every invocation recompiles it.

**The fix, in this commit.** `is_alive` reads the `/proc/<pid>/stat` state field and calls `Z`
(zombie) and `X`/`x` (dead) not alive, splitting on the LAST `)` exactly as `proc_starttime` already
does because the parenthesised `comm` may itself contain spaces and parentheses. `addr_answers` dials
four times, 20 ms apart (any success answers, no answer on any attempt is a genuine "nothing there"),
so it retries into the span instead of sampling one slice of it.

**The budget, and why it is 4×100 ms and not 4×400 ms.** Retrying at full width costs 4×400 ms on an
empty port, and that is enough to break the very rows this change touches. `tui_pty`
`gate162_vitals_is_a_named_table_of_one_row_per_check` renders `/vitals`, and `run_all()` executes
every check SYNCHRONOUSLY on the session thread (`interactive.rs:4405`), so the dial stall freezes
the pty and the harness then sits out its deadline waiting for a report that has not rendered.
Measured on the test host at load ~37: at 4×400 ms the row took **60 s and failed** against a 0.6 s
base; at 4×100 ms it passes **4/4** in 3.0–8.9 s. The attempts therefore share a ~460 ms budget
about the size of the single sample they replace.

An earlier reading of this file said "the ~1.6 s worst case is cheap" because both callers are
attach/start paths. That is true of `ensure` (`sage_node.rs:3410`) and false of `/vitals`, which is
what the 50-run arm never showed: the runs exercise `ensure`, not the report.

**Still open, and not fixed here — the `remote` arm.** `reprobe_owned_url` keeps the `Managed`-only
guard (`sage_node.rs:3887-3891`): `if memory_mode() != Managed { return None }`. A `remote` session
therefore answers `None` and falls into `ensure()`, which returns `Err` on the same mode before its
own dial, so a remote session that loses its one configured node re-probe-answers without ever
connecting to the URL it was given. Splitting the arms so `Remote` dials the configured
`JACK_SAGE_URL` and `Off` alone answers `None` is a separate change; it is **not** in this commit,
and this row does not claim it.

**Not a build.** `cargo test` is denied on the operator's laptop (#412, the box is power-capped), so
the compile and all repetition happen on the ARM build host; nothing here is verified by a local run.

**The evidence.** Held for the closing pass: the 50-consecutive-run proof on the ARM build host under burners,
and the file's other arms run alongside it to show they were not broken.
