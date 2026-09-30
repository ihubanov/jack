# Jack — session state (updated 2026-09-30)

Handoff for whoever picks this up next. Read `JACK_REWRITE_PLAN.md` first.

## Working
- Repo `dreamteam/jack` + GitLab board (labels, milestones M0–M8, "Jack Flow" board).
- `jack-dev` plugin loads via `--plugin-dir` (verified: `jack-dev@inline` ✔ loaded).
  Hooks verified: clean-room-guard DENIES reads of the reference tree, ALLOWS running it.
- CI: `.gitlab-ci.yml` + group runner `jack-group-runner` (online). bootstrap-check green (pipeline 1993).
- M0 backlog seeded: 13 open issues (#1–#13), 12 spec + conformance harness.
- Launcher `run-jack-session.sh` names sessions via `CLAUDE_CODE_SESSION_NAME` + `--name`
  (verified: registry shows jack-architect/spec/core/tools/tui).
- `reference.lock` pins claude-local @ a0e912ac (re-pin if it advances).

## Launch (one session per herdr pane; workspace jack-OSS = wB)
Open panes wB:p1..p5 (labels jack-architect…jack-tui), run in each:
    cd /media/data/fun-noSync/tools/jack && ./run-jack-session.sh <name>
Architect first. Startup takes ~1–2 min (beast-sage brings up SAGE). jack-spec then /next → M0.

## Open threads
1. **Ink crash** `<Box> can't be nested inside <Text>` (src/ink/reconciler.ts:339) — seen once in a
   jack session; NOT reproduced on demand. Briefed to the `claude-local-dev` session (w5:p1); no reply yet.
2. **Per-session SAGE node** — each session boots its own `sage serve` (not as designed). `claude-local-dev`
   is on the fix. Stopgap: run one shared node + `BEAST_SAGE_AUTOSTART=0`.
3. **SAGE identities** for the 5 `jack-*` principals not yet approved (app-v23 operator gate). Until then
   bus falls back to local peering.
4. **Clean-room** decided: behavioral oracle — RUN the reference, never READ it. The recon inventories were
   built by reading source, so they must NOT become docs/spec content; jack-spec produces specs by observation.

## Not yet done
- jack-mcp / jack-qa / jack-crown roles (fire at M2/M5/M6).
- License decision (§9.2) and the M0 spec work itself.
