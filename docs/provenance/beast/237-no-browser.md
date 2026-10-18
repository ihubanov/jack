# Provenance — beast — #237 SAGE node spawn disables the browser

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | Jack starts its SAGE node with `SAGE_NO_BROWSER=1` set **unconditionally** in the child environment, so a background node — and every test run that starts one — never opens the SAGE dashboard in a browser tab. The variable is asserted on the built spawn command, not by spawning a real node. | Reported, not reference-observed (#237): the node opens a dashboard tab on every start unless `SAGE_NO_BROWSER` is set, and Jack's node is a background service, so each session/test start opened a new tab on the operator's laptop. `sage-gui serve` (a pinned dependency, not the reference CLI) reads `SAGE_NO_BROWSER`. Jack's own design. | #237 | — |
