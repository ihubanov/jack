# Provenance — perm / a recalled SIBLING-WORKTREE name refused in-workspace path collisions (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own lane reports on
issue #575; the fix has no reference counterpart.

## The observation

Issue #575 comments, 2026-12-18: a worktree lane reported plain read-only ops refused on paths the
operator's own brief had just named — `cd <worktree> && git pull --no-rebase origin
by-jack/384-peer-socket-dir`, `cd ... && git fetch origin 'refs/heads/by-jack/384-peer-socket-dir:...'`
— with `Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot
authorise touching <path>`. A sibling worktree (a checkout of the same repo) named in the recalled
brief collides by basename with every path-shaped token of the session's OWN worktree that merely
ends in the same directory name.

## Where it went wrong, from the code

Sibling `worktree_family` checkouts are deliberately NOT the workspace for this guard: `extra_roots`
in `RefusalContext` is the explicit `--add-dir` list only (`#505` ruling). The basename arm of
`named_matches` (`crates/jack-perm/src/peer_origin.rs:268-277`) then matches any token ending in the
recalled sibling's directory name, and the exemption block in `UntrustedText::refuses` did not cover
that collision: a non-shell tool has no fallback (`ctx.shell_tool` required), the `cd <workspace> && `
prefix sets `no_in_workspace_fallback` for relative tokens, and a line failing the allowlist sets
`relative_exemption_withdrawn` — so three of the four shapes stayed refused.

## The fix

New helper `directory_name_collision(named, token, candidate, ctx)` (`:1328`), wired as a fourth arm
of the exemption guard in `UntrustedText::refuses` (`:256`), recall channel only and gated on
`!ctx.relative_exemption_withdrawn`. It fires only when the token is path-shaped and resolves
(symlinks followed) inside the session's own workspace, is not a glob/expansion, the match is
basename-only (not the named spelling, not the same file), and the recalled path resolves to an
existing DIRECTORY. A call on the sibling path itself stays refused (#505), a recalled FILE keeps
its basename arm (#508 / PI case 05), the peer channel gets no exemption, and a symlink leading
outside remains refused.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A recalled brief naming a sibling worktree no longer refuses a call on the session's own in-workspace path that merely shares its directory name (#575, high).** `directory_name_collision` exempts a basename-only collision on the recall channel alone, for a path-shaped non-glob token resolving inside the session workspace where the recalled name is an existing directory. Cases that stay REFUSED, and why: (a) a call on the recalled sibling path ITSELF (#505); (b) the peer channel naming the same sibling; (c) a token resolving outside via a symlink; (d) a relative token on a line the #543 allowlist withdraws (`cd /home/u && ...`, quoted operand — #545); (e) a recalled FILE with the same basename (#508 / case 05) | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-sibling-worktree`, RED first then GREEN.** RED arm (collision arm made inert, test in place): `cargo test -p jack-perm --lib peer_origin:: -- --test-threads=1` rc 101, `test result: FAILED. 26 passed; 1 failed; 0 ignored; 0 measured; 135 filtered out`; panic: `Bash {"command":"cd .../ws && git pull --no-rebase origin by-jack/384-peer-socket-dir"} touches only the session's own worktree and merely shares a directory name with the recalled sibling`, `left: Some("Refused (#419): ... cannot authorise touching \`by-jack/384-peer-socket-dir\` ...")`, `right: None`. GREEN arm (fix in place, same command): `test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`, rc 0; `cargo fmt --check` rc 0. Merged with the glob-operand fix and re-verified in `575-recall-shapes`: `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 163 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0; `cargo fmt --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `a_recall_naming_a_sibling_worktree_does_not_refuse_an_in_workspace_name_collision` in `crates/jack-perm/src/peer_origin.rs` |
