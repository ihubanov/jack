# Provenance — dynmem — the debug sink and the sufficiency measure (#225)

**Ported from the operator's own code, not from the running reference.** The source is the
operator-authored `beastSage/` modules in the operator's own `claude-local`
(`src/services/beastSage/virtualizeWiring.ts` `vdbg`/`logRecallSufficiency`, and
`threadState.ts` `tdbg`) — operator-authored throughout, so Jack's clean-room discipline is not
engaged; there is no reference observation to pin.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **A debug sink that is a FILE from the start, never stdout/stderr.** In an interactive session the TUI owns the terminal, so a diagnostic on stderr is swallowed or painted into the alternate screen — `BEAST_SAGE_DEBUG` was a silent no-op in every interactive session and a wrong conclusion was drawn from it. `emit(Some(path), line)` appends to `path` through its own `create+append` handle; `emit(None, _)` does no I/O. The process's stdout/stderr are never written. | Ported from `virtualizeWiring.ts::vdbg` / `threadState.ts::tdbg`; graded by `debug::tests::emit_appends_and_creates_the_file` and `debug::tests::absent_sink_does_no_io_and_never_panics`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-18 | **One gate, and it is the file.** claude-local gated pin count and pin text on two different flags, so a session could log counts while the contents stayed dark. `sink_from` yields a sink **iff a non-empty `JACK_DYN_MEM_DEBUG_FILE` resolves**; the master switch `JACK_DYN_MEM_DEBUG` (truthy `{1,true,yes,on}`) is inert without a file. | Ported from the #225 note ("log both under one gate"); graded by `debug::tests::a_sink_exists_iff_a_nonempty_file_resolves` and `debug::tests::truthy_matches_the_reference_set`. | — | — (unit fixtures) |
| 2026-10-18 | **Fail-open.** Every diagnostic I/O error (unwritable path, missing parent, full disk) is swallowed — a diagnostic never affects the turn. | Ported from `vdbg`'s `try/catch { /* diagnostic only */ }`; graded by `debug::tests::emit_fails_open_on_an_unwritable_path`. | — | — (unit fixtures) |
| 2026-10-18 | **Observed record shapes, with Jack's session + thread ids.** `[thread] sid=<sid> tid=<tid> <msg>` (every thread line starts `[thread] sid=` — #225 note), `recalled: total= pins= done= inject= qexpand= sid= tid=`, `sufficiency: p=0.NN\|null recalled=N sid= tid=`, `FOLD #<n>: sid= tid= older= tail= recalled= cap=`. `sid`/`tid` are passed in (the sink holds no session state); `p=null` is the unreachable-judge case, never a silent `0.0`. | Ported from `virtualizeWiring.ts` (lines 463/482/129) + `threadState.ts` (the `[thread] sid=` prefix); graded by `debug::tests::line_shapes_match_the_reference` and `debug::tests::thread_lines_start_with_the_thread_prefix`. | — | — (unit fixtures) |

**Non-coverage.** The **sufficiency measure's judge call** is not in this fragment: `sufficiency_line`
formats the record, but no judge is invoked — Jack has no fire-and-forget yes/no judge client wired
to the dynmem tier yet, and that call needs the live fold wiring (#220's next increment). The
**`[thread]` line emitters** used by the thread tier are here, but the tier that produces the
cursor/classify/consolidate decisions is #221.

**Decisions** (settled by the **supervisor** on 2026-10-18, not by the operator — Jack's own choices,
previously recorded here as AWAITING OPERATOR): the tag for fold/recall lines stays `[dynmem]` — Jack
names it for itself, not the upstream's `[sharpshooter]` — and the two knob names stay
`JACK_DYN_MEM_DEBUG` / `JACK_DYN_MEM_DEBUG_FILE`. These remain a one-line change if the operator
later rules otherwise, but they are not held open.

**Sufficiency judge now wired (2026-10-22).** The non-coverage above is closed: the live fold seam
(`agent.rs`) resolves the file sink once per session and, when it exists, arms `dynmem_judge` and
spawns one fire-and-forget `did_recall_suffice` per fold on a dedicated OS thread (the live judge
`block_on`s its own runtime, which would panic inside the session's async runtime). Its only sink is
the debug file; `p=null` still means "not measured". The judge is armed **only** when a sink exists —
an instrument that is logged nowhere is not worth a model call.

| 2026-10-22 | **One sufficiency judgement per fold, off the turn path.** `did_recall_suffice(transport, cue, recalled)` asks the dedicated `sufficiency_check` (near-miss: recalled material merely adjacent to the ask) at `Effort::High` with `SUFFICIENCY_TIMEOUT_MS = 30_000`; `None` (unreachable/unanswered) logs as `p=null`. The FOLD line is numbered by a per-thread `FoldCache` fold count (`folds`/`note_fold`, non-main threads refused), and the recall counts come from the fold's own merge. | Ported from `logRecallSufficiency`; graded by `thread_judge::sufficiency_check` wording + `agent::tests` on the gate's fail-open shape and `virtualize::tests::fold_twice_keeps_the_cue_alive_zero_failopen` (asserts the fold counter). | — | — (unit fixtures) |
