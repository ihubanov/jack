---
name: milestone-gate
description: The Architect's milestone gate — verify a milestone's acceptance criteria against CI (conformance green) and close it. Only the Architect runs this, and it is the only path to state::done.
---
# /milestone-gate — accept or reject a milestone (Architect only)

1. Confirm every issue in the milestone is `state::in-review` or `state::done` and CI is green
   (lint + test + conformance).
2. Run the milestone's **acceptance criteria** from §7 of the plan — verify each, do not assume.
3. If all pass: close the issues and the milestone; broadcast on `jack.plan`.
4. If any fail: file follow-up issues with the failing evidence, keep the milestone open.
5. The word "done" means verified, never claimed.
