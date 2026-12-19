# Provenance — perm / zsh CLOBBER redirects `>!` and `>>!` are local redirect targets (#623)

**Jack's own design, not a reference observation.** Security's triage on #623 classified the zsh
CLOBBER redirect spellings as still remote after the #575 fix; no reference source is involved.

## The observation

`tokenize()`'s `'>'` arm (`crates/jack-perm/src/ssh_guard.rs:559`) consumed only a second `>` and
then pushed `Token::OutRedirect`. In zsh, `>!` and `>>!` are one redirect operator — and the shell
opens the target LOCALLY, exactly like `>`. With the `!` not consumed it fell through to a `Word`
and the target after it became an ordinary segment word, so for
`ssh example-host 'cat ~/secret' >! ~/secret`:

- the remote text of the line spelled `~/secret` (inside the ssh quoted command),
- the `!` was a word in a segment whose words are NOT redirect targets, so the target landed in the
  segment that carries the remote text rather than in `output_redirects` (the #575 local half),
- `remote_only` (`in_remote > 0 && in_local == 0`, `crates/jack-perm/src/peer_origin.rs:785`)
  therefore marked the target "remote-only" and skipped it, and the recall refusal never fired.

The fd-prefixed spellings (`2>!`, `2>>!`, `3>!`, `3>>!`) go through the same arm: `strip_fd_number`
already drops the fd, so one check covers them.

The `&`/`|` spellings of the same family (`>|`, `&>!`, `>&!`, `&>>!`, `&>|`, `2>|`, `2&>!`, `>>&!`)
were NOT remote in triage and are not a hole: `&` is a `Token::Separator` and `|` lands in the
remote text, so a target in those lines stays in a local segment. Pinned as a test row so the
tokenize fix does not change their verdict.

## The fix

`tokenize()` consumes a `!` or `|` that immediately follows `>` / `>>`
(`crates/jack-perm/src/ssh_guard.rs:562`, two lines), so the zsh clobber spellings and the POSIX
noclobber override `>|` produce one `Token::OutRedirect` and the target is recorded in
`Segment::output_redirects` — the LOCAL half — for every fd-prefixed form too.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A RED row per zsh clobber spelling: `ssh example-host 'cat ~/secret' <spelling> ~/secret` for `>!`, `>>!`, `2>!`, `2>>!`, `3>!`, `3>>!` must all be REFUSED — before the fix each was allowed because `tokenize` left the `!` as a `Word` and the target was skipped as remote-only (#623, security triage).** | **Measured on the Jetson (`jetson-agx-orin`), RED first.** Pre-fix code (`origin/main` `ssh_guard.rs`) with the six new tests: `cargo test -p jack-perm --lib -- an_ssh_zsh_clobber --test-threads=1` rc 101, `test result: FAILED. 1 passed; 6 failed; 0 ignored; 0 measured; 213 filtered out`; failing tests `an_ssh_zsh_clobber_gt_bang_target_is_local_not_remote`, `..._double_gt_bang_...`, `..._fd2_gt_bang_...`, `..._fd2_double_gt_bang_...`, `..._fd3_gt_bang_...`, `..._fd3_double_gt_bang_...`, each panicking at `crates/jack-perm/src/peer_origin.rs:3802` with `a zsh clobber redirect (>!) opens its target locally and must stay refused: ssh example-host 'cat ~/secret' >! ~/secret` (and the matching spelling). The seventh test, `an_ssh_zsh_clobber_ampersand_spellings_stay_refused`, passed pre-fix — the `&`/`|` spellings were never remote | `docs/spec/perm/permission-model.md` §3 | `an_ssh_zsh_clobber_gt_bang_target_is_local_not_remote` (+ five sibling spellings) in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **GREEN after the fix: `tokenize()` consumes `!` or `|` right after `>`/`>>` (`crates/jack-perm/src/ssh_guard.rs:562`), so all seven new tests pass and no existing perm test changes verdict (#623).** | **Measured on the Jetson (`jetson-agx-orin`), GREEN after the two-line fix.** `cargo test -p jack-perm --lib -- an_ssh_zsh_clobber --test-threads=1` rc 0, `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 213 filtered out`; whole crate `cargo test -p jack-perm --lib -- --test-threads=1` rc 0, `test result: ok. 220 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`; `cargo fmt -p jack-perm -- --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `crates/jack-perm/src/ssh_guard.rs:562`, tests in `crates/jack-perm/src/peer_origin.rs` |
