# Provenance — dynmem — library-mode judge provisioning, an unwritable config and a zipapp child (#681)

**Jack's own design; the deployment shape is a field report, not a reference observation.** The
judge is operator-authored (#224, `224-judge-mode.md`), so the clean-room discipline is not engaged
and there is no reference-CLI behavior to pin. What #681 records is the **provisioning contract** for
the one judge transport that works with no local model and no local judge service, taken from the
KAI-online container integration of 2026-11-24 (green in CI), plus two defects that report exposed:
a managed config the agent cannot write, and a child path naming the bundle's `hunch.pyz`. Both were
silent, because the transport is fail-open by contract (#679) — the turn stayed green and the judge
simply never answered. The mechanism below is a tree-read of Jack's own sources; no fresh container
was built from this tree. **Compiled in CI only — this host never compiles.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-24 | **Library mode is the transport for a deployment with no local model.** `JACK_JUDGE_MODE=library` selects [`JudgeMode::Library`]: one warm child per transport over newline-delimited JSON-RPC on stdin/stdout, spawned on the first judgement, killed when the transport drops. There is no daemon, no port and no service — it dies with the session. `http` (the default) is one `POST <url>/v1/judge` to a per-machine service that needs a local model behind it. `library` is Jack's transport word, never written into the child's `mode` key, which carries Hunch's own judging mode (`one_token`). | The field report's working configuration, cross-read against the mode seam ported in #224. Graded by `judge::tests::mode_resolves_to_library_only_on_an_explicit_value` (existing) and stated as the page's §1-§2. | `docs/spec/dynmem/judge-library-mode.md` | — (no fixture: the contract is a deployment shape, not a wire behavior) |
| 2026-11-24 | **An unwritable managed config is named at startup, not discovered as a silent outage.** The managed config is rewritten on every spawn, so a root-owned file under the install prefix fails that write with `EACCES`; the child's stderr is nulled and the judge is fail-open, so the session went quiet. `managed_config_writable` probes the file for write at session resolution, **before** the startup smoke, opening for write only — never truncating, creating or altering a byte — and `managed_config_write_reason` builds a message with the path, the OS error and the knob. `SessionJudge::resolve` short-circuits the smoke on a probe failure, so the pre-screen `Hunch judge UNAVAILABLE` notice prints *that* reason. | The field report's `EACCES`, found by reading the spawn path in the source. Graded by `judge_child::tests::an_unwritable_managed_config_is_detected_without_writing` (the probe writes no byte) and `thread_judge::tests::an_unwritable_managed_config_is_named_at_startup` (the resolve arm short-circuits the smoke). | `docs/spec/dynmem/judge-library-mode.md` §9 | — (unit fixtures) |
| 2026-11-24 | **`JACK_JUDGE_CHILD` may name the zipapp, run through an interpreter with the shim's own precedence.** `hunch.pyz` has no shebang and no exec bit, so the previous `Command::new(<path>)` was refused by the OS; the judge went silent. `child_command` now applies the `jack-hunch` shim's three arms: a **directly executable** child is exec'd exactly as before; a **zipapp** runs through the bundled interpreter (`<exe_dir>/../lib/jack/python/bin/python3`), then a host `python3` on `PATH`; and with neither, the spawn is **refused** with a cause naming the file, the missing interpreter and the knob, rather than handed to `execve` for an `EACCES` that describes a permission bit and not the mistake. The interpreter is anchored on the **running binary's** directory — the same anchor `JudgeProvision::with_exe_defaults` uses to find the child at all — because `<prefix>/lib/jack/hunch.pyz`'s own parent cannot name the prefix. Zipapps are recognized by `.pyz` extension, consulted only *after* the executable test has declined the direct arm. | The field report's first failure, plus `install.sh`'s `jack-hunch` shim as the precedence of record. Graded by `judge_child::tests::a_directly_executable_child_is_executed_exactly_as_before`, `a_zipapp_child_runs_through_the_bundled_interpreter`, `a_zipapp_child_falls_back_to_a_host_python3`, and `a_zipapp_with_no_interpreter_is_fail_open_and_names_the_cause`. | `docs/spec/dynmem/judge-library-mode.md` §9 | — (unit fixtures: fake children over real pipes, offline) |

**The fail-open floor is unchanged (#679).** Every path above that produces no verdict — a missing
provision, an unwritable managed config, a child no interpreter can run, a spawn/write/read error, a
timeout, malformed JSON, an id mismatch, a JSON-RPC `error` — returns `None`, so the tier is a quiet
no-op and the turn ends normally. The two hardening items are **diagnostics**: they make a
provisioning mistake loud and by name, never a new way for a turn to fail.

**Observed vs unobserved.** *Read*: the spawn precedence and every failure arm in
`crates/jack-dynmem/src/judge_child.rs`, and the resolve/probe wiring in `thread_judge.rs`.
*Reported, and green in CI there, but not reproduced from this tree*: the whole deployment shape —
the working container configuration, the `EACCES`, and the `.pyz` spawn failure. *Deliberately not
claimed*: that a spawn refusal's cause reaches the human-facing startup line. It does not — the cause
reaches the `--debug` sink as `verdict: FAILED to have a child: <cause>`, and `startup_smoke`'s
`JudgeHealth::Unavailable` stays generic because it judges a verdict and never reads
`spawn_failure()`. The page's §5 says so.

**Trap this change re-paid for.** A near-miss `JACK_JUDGE_MODE` resolves to `http` (fail-safe, by
design), so a container that misspells it posts to a service that is not running and gets no judging
at all. Provisioning must be checked through §7's three checks, not inferred from a green turn.
