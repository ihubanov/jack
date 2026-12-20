# Provenance — perm / an own-session recalled relative path latched and refused the session's own commands (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own #575 debug log
from the resumed session on 0.2.4656; the fix has no reference counterpart.

## The observation

A resumed session (lane `jack-spec`, sid `9917b257-7d0f-4698-8bab-a5bcf4763472`, binary 0.2.4656,
debug file `~/.jack/debug/jack-2708263.txt`) had ordinary work refused by the #419 untrusted-recall
guard. The four trace lines the #639 instrumentation wrote all named ONE recalled item and a RELATIVE
path:

```
jack-perm: named-path match refused: item=9917b257-7d0f-4698-8bab-a5bcf4763472:u919 arm=glob   raw=src/lib.rs expanded=- token=[REDACTED]
jack-perm: named-path match refused: item=9917b257-7d0f-4698-8bab-a5bcf4763472:u919 arm=raw    raw=src/lib.rs expanded=- token=[REDACTED]
jack-perm: named-path match refused: item=9917b257-7d0f-4698-8bab-a5bcf4763472:u919 arm=raw    raw=src/lib.rs expanded=- token=[REDACTED]
jack-perm: named-path match refused: item=9917b257-7d0f-4698-8bab-a5bcf4763472:u919 arm=basename raw=src/lib.rs expanded=- token=[REDACTED]
```

The recalled item `…:u919` is a 7052-char dynmem transcript chunk of that session's OWN earlier Bash
output: a cargo build-log line `Executable unittests src/lib.rs (/home/…/target-jack-spec/debug/…)`.
The tokens that were refused were relative tokens resolving OUTSIDE the session workspace (commands
run from `~/.jack/debug`, `~/.jack/dynmem`), so the `named_in_workspace` exemption never applied.

The trace, from the code (the write path established from the log and the source):

1. `NamedPath.id` is set ONLY by `UntrustedText::from_recall_text_with_id`
   (`crates/jack-perm/src/peer_origin.rs`); every other constructor leaves `id: None`.
2. Its only caller is `Agent::recall_text_of` (`crates/jack-core/src/agent.rs`), wired to the latch
   write `Agent::note_untrusted_recall -> note_untrusted(TurnOrigin::UntrustedRecall, text)`.
3. A recalled chunk of the session's own tool output was therefore latched as untrusted input, and
   the relative path inside a build log became a named path the guard refuses on.

A fix inside `refuses` is NOT available: the same path geometry is pinned as must-refuse by existing
rows (`a_workspace_cd_prefix_does_not_withdraw_the_exemption_for_a_recalled_relative_path`,
`a_recalled_workspace_relative_glob_operand_is_allowed_for_a_plain_shell_command`). The discriminator
is the recalled item's PROVENANCE, not the path geometry.

## The fix

`Agent::own_session_id()` and `recall_text_of` (`crates/jack-core/src/agent.rs`) now drop the
RELATIVE named paths of a recalled item whose `provenance.session` is this session
(`UntrustedText::without_relative_named_paths`, `crates/jack-perm/src/peer_origin.rs`). Security
direction kept: an own-session ABSOLUTE outside path still latches and still refuses, and any item
from another session (or with no provenance) latches whole and still refuses.

Also, a `--debug` latch-write trace at both fold-side latch writes, naming the site, the recalled
item ids and the count of named paths latched:

```
jack-latch: site=fold-prefix    sid=<sid> items=<n> ids=<id,…> latched=<n>
jack-latch: site=fold-continued sid=<sid> ids=<id,…> latched=<n>
```

`named_count()` and `named_item_ids()` on `UntrustedText` are the accessors the trace and the
relatch site use (the relatch site holds only the stored text, whose ids live on `NamedPath.id`).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-20 | **An own-session recalled item's RELATIVE named path no longer latches, and both fold-side latch writes log a `jack-latch:` trace (#575).** `recall_text_of` drops relative named paths when `provenance.session == own_session_id()`, keeping own-session absolute paths and every other-session item latched as before. `jack-latch: site=fold-prefix` / `site=fold-continued` name the site, item ids and `latched=` count | **Measured on the Jetson (`jetson-agx-orin`) by the worker's `/tmp/jack-fleet/575-red.sh` and `575-green.sh` runs (slots `575red` / `575green`, each a git-ls-files tarball of the worktree, `cargo test -p jack-core --lib -- …`).** RED (origin/main source + the new tests; discriminator `grep -c own_session_id` = `0`): `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 1998 filtered out`, `an_own_session_recalled_relative_path_does_not_latch ... FAILED` panicking at `crates/jack-core/src/agent.rs:46209:13` with `an own-session recalled relative path must not latch; got Some((UntrustedRecall, UntrustedText { named: [NamedPath { … }] }))`, and `the_fold_latch_sites_write_a_debug_trace ... FAILED` at `:46307:9` (`the fold-prefix latch site must log its item ids:`). GREEN (fix in the copied tree; `grep -c 'fn own_session_id'` = `1`, `without_relative_named_paths` = `1`): the two new tests `test result: ok. 2 passed; 0 failed` (rc 0); the `recall_origin_latch_469` module `test result: ok. 10 passed; 0 failed` (rc 0); `cargo test -p jack-perm --lib peer_origin::` `test result: ok. 57 passed; 0 failed; 1 ignored` (rc 0), so the existing must-refuse rows still refuse. `bash /tmp/jack-fleet/jetson-fmt.sh` → `formatted crates/jack-core/src/agent.rs` / `clean peer_origin.rs` (rc 0), then `clean` both (rc 0). Locally re-checked on the branch tree (`by-jack/575-relative-recall-path-fix`, commit `9872b869f`): both test names exist at `crates/jack-core/src/agent.rs:46220` and `:46333`, the two trace lines at `:14741` and `:17808` | `docs/spec/perm/untrusted-origin.md` | `an_own_session_recalled_relative_path_does_not_latch`, `the_fold_latch_sites_write_a_debug_trace` in `crates/jack-core/src/agent.rs` (module `recall_origin_latch_469`) |
