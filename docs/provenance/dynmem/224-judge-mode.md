# Provenance — dynmem — the judge mode seam (#224)

**Ported from the operator's own code, not from the running reference.** The judge is the
operator-authored `judge/hunch.ts` / `hunchMcp.ts` in claude-local (operator-authored, not
vendor-forked), so Jack's clean-room discipline is not engaged; there is no reference observation to
pin. This fragment records the mode **seam**; the warm in-process child itself is not yet wired (see
Non-coverage).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | **The judge has a mode, resolved from Jack's own name with the harness name as fallback.** `JudgeMode` is `Http` (one `POST <url>/v1/judge` to the per-machine service — the default) or `Library` (the warm in-process child over stdio, #224: no daemon, no port, dies with the session). It is resolved from `JACK_JUDGE_MODE`, falling back to the harness `HUNCH_MODE`; only an explicit `library` (case-insensitive, trimmed) selects the library mode — anything else, including a typo, is fail-safe to `Http`, so an unreadable mode never silently disables the judge. | Ported from the operator's `hunchMcp.ts` `HUNCH_MODE=library` flag (#224); graded by `judge::tests::mode_resolves_to_library_only_on_an_explicit_value`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-19 | **Selecting `Library` with no provisioned child is fail-open.** `live_thread_judge` dispatches on the mode; the library branch is **absent** (there is no child to talk to), and absence is the same fail-open floor as every other unreachable judge — `observe_turn` is a quiet no-op, never an error. The mode seam is live so the child transport can land without a second config change. | The #224 note + the client's fail-open contract; graded by `thread_judge::tests::library_mode_without_a_provisioned_child_is_fail_open`. | — | — (unit fixtures) |

**Non-coverage (#224).** The warm in-process library **child transport** is not yet wired: its entry
point and **managed config file** come from provisioning, which Jack deliberately does **not** port
as a network side-door (the reference's `hunchProvision` `git clone`s and `pip install`s a service
into `$HOME` — the #202 launch-safety note). The trap #224 paid for once — a child spawned
**env-only** silently falls back to a low-accuracy single-token mode — is recorded on `JudgeMode` so
the transport that lands honours it: the child **must** be spawned with a managed config file. Until
the child lands, `Library` resolves correctly but is fail-open absent.
