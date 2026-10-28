# Provenance — sage — #259 zero-question SAGE setup (§5.1, measured)

The §5.1 assertion (`docs/spec/sage/sage-setup.md` §2/§5) is now **measured against the shipped
binary**, not described. `crates/jack-cli/tests/sage_setup.rs` drives the setup path
(`sage_node::ensure` attach-or-start plus the identity mint) with a stdin that is **not a TTY and
never reaches EOF**: the write end of a pipe stays open and no byte is ever written, so any prompt
would block forever and the test's bounded deadline would fail. The observables are the exit status
and the artifacts setup writes — the ownership sentinel naming a live node pid with this jack as an
attacher, and a 32-byte identity seed that persists after exit — plus the empty board rendered
through the LIVE transport (not the loud `Broken` fallback).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5.1 zero questions (MEASURED on linux)** (#259): a fresh state — scratch `HOME`/`JACK_CONFIG_DIR`, no key, no node — completes setup with no prompt: exit 0, the empty board rendered through a LIVE transport, and both artifacts written (`sage/jack-node.json` naming a live node pid and this jack as an attacher; `sage/agent.key` a 32-byte Ed25519 seed that persists after exit). | CI job `<job>` at `<sha>` (placeholder never filled in this row; the claim is linux-scoped): `cargo test -p jack-cli` runs `sage_setup::fresh_setup_completes_with_zero_questions`; its negative control `held_open_stdin_would_block_a_prompt` proves the same held-open stdin blocks a reader, so the zero-prompt assertion is not vacuous. The node is a stand-in `sage-gui` with its own scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §2, §5 | `crates/jack-cli/tests/sage_setup.rs` |
| 2026-10-28 | **§5.1 zero questions (RED on darwin — declared divergence, not a flake)** (#357): the same test is RED on macOS at `crates/jack-cli/tests/sage_setup.rs:192:5` — the `node_alive_seen` assertion, "the sentinel's node pid was never a live process — the recorded node did not come up". Setup itself now COMPLETES (no prompt, no deadline expiry); the assertion fails because the test's own liveness probe reads `/proc/{node_pid}` (`sage_setup.rs:145`), a path darwin does not have. Not closable by raising `SETUP_DEADLINE`. | **MEASURED by this MR's author (job trace read at 2026-10-28T11:20:44Z)**: CI job 113742 (`test-macos-census`, pipeline 7126) at `a5bce9d0` (MR !825 head, the S3 portable-liveness branch): `fresh_setup_completes_with_zero_questions ... FAILED` at `sage_setup.rs:192:5`, `finished in 2.57s`. The pre-port baseline on main `239be6ba` (job 113092, sampled 2026-10-28T10:02:56Z) failed at `:160:13` (`SETUP_DEADLINE`) after 60.12 s — the failure POINT moved, so a duration comparison would misread this as the same cause. **UNMEASURED here:** a darwin census at the current main tip `a3ba3b45`. Cure owner: #357 S2/S5 (darwin setup-path portability, no `/proc`, node lifecycle); if S5 does not cure it, it stays a declared divergence. | `docs/spec/sage/sage-setup.md` §2, §5 | `crates/jack-cli/tests/sage_setup.rs` |

**Non-coverage (declared, not claimed).** This measures the SETUP contract, not the whole wire: the
stand-in node answers only the board READ (`GET /v1/memory/tasks`), so it does not prove that the
bundled `sage-gui` serves recall/submit. The where-it-lives line (§2 item 3) is still absent and is
NOT asserted here. The conformance fixture `sage/sage-setup-zero-questions.meta.json` stays
`pending` — flipping a case counted→verified is a jack-spec meta edit, not this test's to make.
Later-agent onboarding (§5.2, #260) and wipe (§5.3, #261) remain separate.
