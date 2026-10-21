# Provenance — sage — #148 SAGE setup gate (§5 assertions)

The §5 assertions are **Jack's own design** (`docs/spec/sage/sage-setup.md` §5), not oracle
behavior, so they are established by the spec contract — not by an observation. Each is pinned as a
tracked **pending** conformance case whose `reason` names the **#147** bundle (jack-core, in
progress) as the activation dependency: Jack has no first-run brain yet, so no assertion is
replayable against the built binary. The observed reference evidence that informs assertions 1 and 4
is recorded separately in `148-sage-first-run-observed.md`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5 zero questions (tracked, pending)** (#148): a fresh state reaches a working brain with no input beyond `jack`, question count asserted ZERO. | Jack design (spec contract), no observation. Reference baseline exists (a fresh-`HOME` run completes with no stdin read — see `148-sage-first-run-observed.md` §1); the Jack-side count is unmeasured until #147. **[MEASURED 2026-10-20 by #259 — see `259-zero-question-setup-test.md`; the conformance case itself stays `pending` until a jack-spec meta edit.]** | `docs/spec/sage/sage-setup.md` §5 | `sage/sage-setup-zero-questions.meta.json` |
| 2026-10-20 | **§5 later agent joins (tracked, pending)** (#148): a second agent added afterwards is addressable by the first WITHOUT re-running setup. | Jack design (spec contract), no observation — provenance records a spawned+registered agent as "Not observed". Owed by #147 plus the onboarding slice. | §5 | `sage/sage-setup-later-agent-joins.meta.json` |
| 2026-10-20 | **§5 wipe empties (tracked, pending)** (#148): the wipe command empties the brain — a recall returns NOTHING where it previously returned something. | Jack design (spec contract), no observation — the wipe flow was "never exercised". Owed by #147. | §5 | `sage/sage-setup-wipe-empties.meta.json` |
| 2026-10-20 | **§5 distinct identities (tracked, pending)** (#148): each agent's key path DIFFERS, asserted directly. | Jack design (spec contract). Reference evidence exists (distinct `team/worker-N.key` per worker — see `148-sage-first-run-observed.md` §4); Jack-side distinctness is unmeasured until #147. | §5 | `sage/sage-setup-distinct-identities.meta.json` |
