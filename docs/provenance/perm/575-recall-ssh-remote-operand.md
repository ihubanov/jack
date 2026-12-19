# Provenance — perm / an ssh REMOTE command operand was judged as a local named path (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own lane reports on
issue #575 (08:15Z and 09:14Z comments); the fix has no reference counterpart.

## The observation

Issue #575 comments, 2026-12-19, on 0.2.4493: the operator's brief (typed into the pane) named
`ssh -o ConnectTimeout=15 jetson-agx-orin 'ls -l ~/Documents/tmp/one-at-a-time'`, and mid-turn recall
brought that same brief text back. The guard then refused the command the brief itself named:

`Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot authorise touching \`~/Documents/tmp/one-at-a-time\` (the untrusted input named this path).`

## Where it went wrong, from the code

`UntrustedText::collect` (`crates/jack-perm/src/peer_origin.rs:134-167`) records any token carrying
`/` from recalled text — including `~/Documents/tmp/x` inside an `ssh jetson-agx-orin '…'` string —
as a `NamedPath`, expanded against the **local** `$HOME` (`:155`). `untrusted_denies_in`
(`peer_origin.rs`) then tokenizes the Bash line, matches the same token by name, and refuses. Nothing
distinguished an operand of `ssh <host> '<remote command>'` — executed on the REMOTE host, whose
`~` is the remote user's home — from a local path.

## The fix

New `ssh_guard::ssh_remote_command_texts` (`crates/jack-perm/src/ssh_guard.rs:991`) returns the
remote-command words of every `ssh <dest> <command>` segment, skipping options exactly as
`ssh_destination` does. `untrusted_denies_in` (`peer_origin.rs:684`) drops tokens that occur ONLY
in that remote text before the operand scan, so a remote operand neither becomes a refusal row nor
withdraws the line's recall exemption as an out-of-workspace operand. Narrowings that keep local
reads under the guard: a loopback destination (`localhost`, `127.0.0.1`, `::1`) is NOT exempt
(`ssh localhost 'cat ~/secret'` reads a local file); any line carrying `$(…)`/backticks is not
exempt (a double-quoted substitution expands LOCALLY); `scp`/`rsync` are not covered (their operands
name local files too); a token that also appears as a local word keeps its row.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **An operand inside an `ssh <host> '<remote command>'` string is no longer judged as a local named path, so a recalled brief naming `ssh jetson-agx-orin 'ls ~/Documents/tmp/x'` no longer refuses that same command via its remote `~` operand (#575, high).** Exemptions that stay REFUSED: (a) a loopback ssh destination (`ssh localhost 'cat ~/secret'`); (b) any line with `$(…)` or backticks; (c) local path operands outside the ssh remote text; (d) a recalled outside path not in the operator's command (control row) | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-recall-shapes`, RED first then GREEN.** RED arm (`ssh_remote_command_texts` tokenizing an empty string): `cargo test -p jack-perm --lib peer_origin::tests::a_recalled_operator_brief_does_not_refuse_its_own_command -- --test-threads=1` rc 101, `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 195 filtered out`; panic listing `ssh jetson-agx-orin 'ls ~/Documents/tmp/x' => Refused (#419): ... cannot authorise touching \`~/Documents/tmp/x\`` and the `-o ConnectTimeout=15` form. GREEN arm (fix in place, forced rebuild after rsync): `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 196 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out` rc 0; `cargo fmt --all -- --check` rc 0; `cargo clippy -p jack-perm --all-targets -- -D warnings` reports only the two pre-existing `const_is_empty` test assertions (builtin_redirect.rs:1228, ssh_guard.rs:1568) | `docs/spec/perm/permission-model.md` §3 | `a_recalled_operator_brief_does_not_refuse_its_own_command` in `crates/jack-perm/src/peer_origin.rs` |
