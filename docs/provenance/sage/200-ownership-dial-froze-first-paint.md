# Provenance — sage — #200 the ownership dial froze first paint, and a cold start paid it twice

**Companion to `160-foreign-probe-never-dialled.md`**, which records the ownership dial's pacing fix.
That fix made the dial retry across a span because one sample read a live address dead under load.
This row records the price the retry then charged the startup path, and the two reductions that make
the retry free where the answer is already known.

**The observation.** Public CI run `49034846323` at head `9c60d712f` came back `completed`/`failure`
with exactly one failed job, `feature-tui`, at `220 passed; 3 failed`. The three are startup/resume
gates, and each panicked on a paint that never arrived:

- `accept_303_s2b_crash_left_record_is_stale_on_restart` — `tui_pty.rs:9353`, "the resumed session
  never reached the composer". The wait is `sess2.wait_until(|s| s.composer_row_index().is_some())`
  on a cold `--continue` start.
- `gate108_resume_with_no_id_opens_the_picker_at_startup` — `:16243`, waiting for the picker's
  `STARTUPMARK_888` row.
- `gate162_vitals_is_a_named_table_of_one_row_per_check` — `:21740`, "`/vitals` never rendered its
  heading", past a `composer_row_index()` wait that did return.

The captured grids are the discriminator: startup DID paint its own notes (`binary-not-replaced`,
`libgomp-present`, the banner) and then stopped. So the session was not dead and nothing panicked in
the product — a synchronous step between the notes and the composer held the paint still until the
gate's deadline. `main` is green on all three.

**Cause.** The dial is synchronous on the session thread, and it sits on the startup path:

- `ensure` dials for the attach plan, unconditionally, before `already_running` is even known
  (`sage_node.rs`, `attach_plan(..., addr_answers(&home), ...)`), and
- then the foreign-brain guard dials the SAME address AGAIN a few lines later under the SAME held
  start lock.

The pacing fix had turned one 400 ms sample into four 100 ms attempts across three 20 ms gaps, so a
cold start — the shape every one of these gates performs — paid the whole retry span **twice**,
back to back, ahead of first paint. Under CI load that outlasts the gates' deadline.

**Reductions, both keeping #160's guarantee.**

1. *Refused is an answer.* The retry existed for the inconclusive case, which is a full listen
   backlog: Linux drops the SYN and the connect times out, so the address may well be serving and the
   sample is not yet evidence. `ECONNREFUSED` is different — the kernel replied and nothing is bound —
   so it returns `false` at once instead of sleeping out the gaps. A dead port now costs ~0 ms.
2. *One dial, not two.* The plan's answer is hoisted into `port_answers` and the guard reuses it.
   Both call sites read the same address under the same held lock, so the second dial was re-asking a
   question answered microseconds earlier.

Together a cold start goes from ~920 ms of blocking dials to ~0 ms, while a genuinely backlogged
address still gets all four attempts.

**Witness.** The three gates were run on the Jetson under `live-transport,tui`, one at a time through
`one-at-a-time`, and are re-run there after the change; the compiler check is the Jetson's because
local cargo is denied on the laptop (#412).
