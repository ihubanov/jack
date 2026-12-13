---
name: next
description: Pick the next unit of work for THIS session and begin. Reads the issue board for the top state::ready issue in this session's area::, claims it on the SAGE bus, loads its spec page and fixture, and starts. Use at the start of a work cycle or whenever you are idle.
---
# /next — claim and start the next issue

1. Determine **your area** from your session name (e.g. `jack-core` → `area::core`).
2. Query the GitHub issue board for the highest-priority issue labelled `area::<yours>` and
   `state::ready` in the current milestone.
3. **Claim it**: post a `claim` message on the SAGE bus (`jack.plan`), then set the issue to
   `state::in-progress`. Claiming before starting is mandatory.
4. Load the issue's **spec page** (`docs/spec/…`) and its **fixture**
   (`conformance/fixtures/…`). If either is missing, the issue was not Ready — bounce it to
   `state::needs-spec` and notify `jack-spec` on the bus.
5. Work in your own git worktree on a branch `jack-<role>/<issue>-<slug>`.
6. Run `/work-issue` to execute.
