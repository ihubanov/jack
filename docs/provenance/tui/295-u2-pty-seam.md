# Provenance — tui — #295 the live status row is graded at two seams, not one

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-17 | **`live-status.md` claimed U2 was graded "All at the renderer seam", but the reveal rule is also graded on a live pty grid by the shipped binary.** The page's §5 said the whole row is witnessed at the renderer seam only, and its Status line said "witnessed by renderer tests". Both were false at the page's own anchor tree `9852bbce`: `gate21_a_hung_turn_is_interruptible_and_the_composer_keeps_accepting_input` (`crates/jack-cli/tests/tui_pty.rs:3802`) carries a `#295/U2` witness at `:3907`, inside a turn that provably never answers, so the grid it reads is a LIVE running frame. It grades the **negative** half — the row is the verb alone, with no `<elapsed>` / `<tokens>` suffix, while the turn is young (`assert!`s at `:3896-3905`). The page now names that gate, and its Status line says "renderer tests and one real-pty gate". | Re-read `docs/spec/tui/live-status.md` §5 and Status line against `crates/jack-cli/tests/tui_pty.rs` at `9852bbce` (`git show 9852bbce:...`) — not against a later tree, because the page declares that anchor | `docs/spec/tui/live-status.md` | none — this row corrects a coverage claim about a test; it adds no capture chain |

**Why this is a provenance row and not a silent doc fix.** The defect is the same class this fragment's
siblings record: a page that *under*-reports coverage tells a reader — or a worker dispatched from the
page — that a half of the rule is ungraded, and invites duplicate work building a witness that already
runs in CI. The U2 provenance page already names this gate in its own Non-coverage; only the spec page
still said "All at the renderer seam", so the two disagreed with each other.

**The correction is scoped to what the gate actually proves.** It does not claim U2 is fully graded on
a pty. Two limits are stated in the page so the gate cannot be read as more than it is: (1) the test is
**time-safe by measurement, not by assertion** — if more than `ELAPSED_REVEAL_MS` elapses before the
row is read, the suffix is *correctly* present, so it records an explicit `295-U2: PARTIAL` witness and
asserts only the always-true half rather than letting an expired measurement read as a passed rule
(`:3912-3919`); and (2) it cannot grade the **positive** half — the row gaining the numbers after 30 s
— which would need a turn held open past the reveal. Both remain ungraded on a pty, as before.

**Non-coverage.** This row changes one spec page and no behaviour: no judge, no fixture, no gate, no
source file, no `.gitlab-ci.yml` entry. §6.3's "no capture chain exists for this row" is deliberately
left standing and is still true — a real-pty gate is not a capture chain, and the harness still cannot
record an in-flight row. This row does **not** audit the other tui pages for the same coverage-claim
staleness; only this page was checked against its anchor.
