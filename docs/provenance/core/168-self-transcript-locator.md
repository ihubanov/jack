# Provenance — core — #168 the prompt states where the session's own transcript is

"Read the transcript" used to be answered by **search**. In the observed session the agent grepped
`~/.jack/ledger/*.jsonl` and read 0 hits for the project name, because those files are
**token-accounting metrics** — their keys are `cached_tokens`, `completion_tokens`, `turn`, `ts`,
`folded`, so a project-name grep never matches. It then read
`~/.claude/history.jsonl` and `~/.claude/projects/...`, which are **the sibling source tool's** store
(a stale session ended there), and only a broad `find ~ -name '*.jsonl'` surfaced the real file. Two
minutes, three wrong trees.

The path is fully derivable — `<config-home>/projects/<slug(cwd)>/<session-id>.jsonl` — so the fix
**states** it in the assembled prompt instead of leaving it to be discovered. The id and the path
are both read from the session store's own resolution, never constructed: the running session passes
its resolved `SessionPlan::id`; a dump, which has no plan, falls back to
`SessionStore::latest_session_id` — the same newest-transcript rule `--dump-session` resolves.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **The assembled prompt carries `# Your Own Transcript`**: the session's own id, the absolute path of its own transcript, and the two explicit boundaries (`<config-home>/ledger` holds token-accounting metrics, `~/.claude/` is the source tool's store). Rendered from `Facts::{session_id,transcript_path,ledger_dir}` by `prompt::self_location::render`, **dynamic** and placed immediately after `# Environment` — the environment says where the work happens, this says where the record of it is. Empty `transcript_path` → section absent, so the golden prompt bytes (no session) are unchanged. The path comes from `SessionStore::transcript_path` (`session.rs:373`, over `project_dir` `session.rs:369`), so it cannot disagree with where the session writes; `ledger_dir` is `token_ledger::dir()` (`token_ledger.rs:345`), the store actually written. Live turn and TUI pass their resolved `plan.id`; `--dump-system-prompt` passes `None` and so reports the newest transcript, the same rule as the `--dump-session` row at `docs/spec/session/session-store.md` §1/§5. No new config knob and no new dependency; nothing is searched at answer time. | The issue's transcript of the incident (grep over the ledger, the `~/.claude` detour, the eventual `find`, ~2 min). Graded by `dump_system_prompt_states_where_this_sessions_own_transcript_is` against the real `--dump-system-prompt`: it learns the slug from the product's own `--dump-session` (the cwd is `getcwd()`-resolved, so a path rebuilt by the test can differ under a symlink) and asserts the emitted path is that resolved `<config-home>/projects/<slug>/<id>.jsonl`. It FAILS before the section exists — nothing else in the prompt carries a `.jsonl` path — which is the reason it pins. `self_location`'s own unit tests pin the absent arm, the "(not recorded)" id arm, and the two boundary sentences. **Non-coverage:** the acceptance turn itself (a resumed session asked for first/last timestamps) is UNMEASURED here. The sibling store's directory name is a captured identifier the publish-voice gate refuses, so it is carried ONCE in source, by the loader's existing `COMPAT_SKILL_DIR` constant — the section renders the path from it and names no product. | `docs/spec/session/session-store.md` §1, §5 | `crates/jack-cli/tests/dump.rs`, `crates/jack-core/src/prompt/self_location.rs` |
