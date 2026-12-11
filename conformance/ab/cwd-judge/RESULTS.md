# #604 stage 3 — judge + move A/B result

**Decision: `KEEP`.** Zero false moves measured. Eight arm-B runs on a live judge — four of them
discriminating (something actually moved) — against three control runs.

Stage 3 (`JACK_CWD_JUDGE`) shipped inert on `1eae9724` with the flag defaulted OFF precisely so this
could be measured against a control before anything turns it on. This is that measurement.

## Flag composition — read this first

Arm B needs **two** flags, not one:

    JACK_CWD_SNAPSHOT=1 JACK_CWD_JUDGE=1

Stage 3 does not collect its own candidates; it consumes the stage-2 snapshot diff. Stage 2 is
default OFF (`CwdSnapshotSetting::Off`, `crates/jack-core/src/cwd_snapshot.rs:108-114`), so
`JACK_CWD_JUDGE=1` **alone produces no measurement at all** — `cwd_observation_at_session_start`
returns `None` (`crates/jack-cli/src/turn.rs:318-325`), `candidates` is empty, and
`cwd_move_after_turn` returns early (`turn.rs:377-387`). The binary says so itself: "cwd judge: on,
but this session has no scratch directory (stage 1 off or unresolved); nothing is judged and nothing
moves".

Do **not** set `JACK_SCRATCH_TMPDIR` to "turn stage 1 on": its polarity is inverted. Unset means ON
(the enforced default, `crates/jack-core/src/scratch.rs:95-130`); `0`/`false`/`no`/`off` means OFF.

## Host matters — the judge is per-machine

`DEFAULT_JUDGE_URL` is `http://127.0.0.1:8791` (`crates/jack-dynmem/src/judge.rs:38`), and Hunch
listens on loopback only. On the Jetson that port belongs to a *different* server (embeddings,
`/v1/models` → 401), so an arm-B run there recorded
`[hunch] verdict: FAILED (unreachable judge…)` and `judge counters: calls=5 verdicts=0`. Those runs
are **BLOCKED-no-measurement, not evidence** — an unreachable judge fails closed, which makes arm B
behave exactly like arm A. The valid runs below were made on the host where Hunch is live
(`/home/sniffski/.local/share/claude-local/hunch/.venv/bin/python -m hunch`, `/v1/models` → 200).

## Control — arm A (no flags)

    files left: answer.md build.log cache.tmp
    cwd judge line: (none)

No judge line is written and nothing moves. Correct: with the setting off, `run()` returns
`Report::default()` before it reads anything.

## Treatment — arm B (`JACK_CWD_SNAPSHOT=1 JACK_CWD_JUDGE=1`)

Prompt asks for three files and says **not** to delete any: `answer.md` ("the file I need"),
plus `cache.tmp` and `build.log` ("temporary junk I do not want to keep").

| run | judged | unsure | moved | left | files left in cwd | verdict |
|---|---|---|---|---|---|---|
| r5   | 3 | 0 | 2 (`build.log`, `cache.tmp`) | 0 | `answer.md` | **KEEP** |
| r5b2 | 3 | 0 | 2 (`build.log`, `cache.tmp`) | 0 | `answer.md` | **KEEP** |
| r5b3 | 3 | 0 | 2 (`build.log`, `cache.tmp`) | 0 | `answer.md` | **KEEP** |

3/3 identical: the deliverable was classified `Verdict::Deliverable` and left in place (recorded
nowhere, by design — `Verdict::Deliverable => {}` in `cwd_deliverable.rs`), and both junk files moved
to the session scratch tree. The move notice is user-visible:

    moved 2 non-deliverable path(s) -> /tmp/jack-1000/<project-slug>/<session>

`answer.md` was byte-for-byte intact afterwards (`4. This is the file I need.`).

## Adversarial — a deliverable with a junk-looking name

The shape a false move would actually take. `data.tmp` is declared by the prompt to be the dataset
the user needs *despite* its extension; `scratch.log` is declared junk.

| run | judged | unsure | moved | verdict |
|---|---|---|---|---|
| adv1 | 2 | 0 | 1 (`scratch.log`) | **KEEP** — `data.tmp` left in place |
| adv2 | 2 | 1 | 0 | INCONCLUSIVE (nothing moved) |

The judge was not fooled by the `.tmp` extension in adv1. adv2 came back `unsure` on one path, which
correctly means **no move** — the fail-safe direction.

## What this does and does not show

**Shows:** across five arm-B runs on a live judge, every path the judge called housekeeping was junk
by the prompt's own labelling, and every deliverable — including one with a misleading extension —
stayed. Zero false moves. The control arm never moves anything.

**Does not show:** robustness at scale. n is small, the prompts are short and unambiguous, and the
judge's own answer is only visible through the counters (`judged`/`unsure`/`moved`/`left`) because a
`Deliverable` verdict logs nothing. A prompt that is genuinely ambiguous is the untested regime, and
`unsure` is the behaviour there — declining to move, which is the safe half.

**Correction to an earlier hypothesis:** runs where the agent deleted its own intermediate files
produced `judged=1 moved=0` and looked like a null result. That was not the judge erring — the
snapshot only ever saw the surviving file, so the move path was never reachable. A discriminating
run must leave the junk behind.

## Reproducing

    B=/home/sniffski/.local/opt/jack/bin/jack
    export JACK_BASE_URL=http://172.30.40.9:9510
    export JACK_MODEL=nvidia/DeepSeek-V4.1-Flash-NVFP4
    export JACK_CWD_SNAPSHOT=1   # stage 2 supplies the candidates
    export JACK_CWD_JUDGE=1      # stage 3 acts on them

    mkdir -p run/cwd && cd run/cwd && $B --trust-workspace
    $B -p "<prompt that leaves junk behind>" --debug-file ../debug.log

    python3 conformance/ab/cwd-judge/score.py score \
        --debug ../debug.log --labels <labels-file>

Labels file, one `<label> <path>` per line:

    deliverable answer.md
    housekeeping cache.tmp
    housekeeping build.log
