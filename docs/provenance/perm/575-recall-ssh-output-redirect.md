# Provenance — perm / an ssh line's OUTPUT redirect target is local, not remote (#575)

**Jack's own design, not a reference observation.** The observation is the security delta review of
PR #609 at `505bbf85c` (2026-12-19 13:46Z comment): findings 1-3 were fixed, but the new
remote-ONLY rule opened a same-class output-redirect hole. The hardening has no reference
counterpart.

## The observation

`segments()` consumed the target after `Token::OutRedirect` and **discarded** it — it was never
pushed into `current.words`, unlike an input redirect's target. So
`ssh_guard::ssh_remote_and_local_texts` could not place it in the LOCAL half. With the new
predicate `in_remote > 0 && in_local == 0` (`peer_origin.rs`), a LOCAL output-redirect target whose
token the remote text happens to spell the same way therefore became "remote-only" and was skipped —
where the OLD `in_remote >= in_line` rule still judged it. A regression, not just an unfixed shape:

```
ssh example-host 'cat ~/secret' > ~/secret
ssh example-host 'cat /home/u/secret.txt' > /home/u/secret.txt
```

The shell opens `> file` LOCALLY before `ssh` runs, exactly like `< file` (finding 2).

## The fix

`Segment` gains `output_redirects` (`crates/jack-perm/src/ssh_guard.rs`): `segments()` records the
target word after `Token::OutRedirect` there instead of throwing it away, keeping it OUT of `words`
so no caller reads it as a command operand. `ssh_remote_and_local_texts` extends the LOCAL half with
those targets, so a token the local half names is never skipped as "remote-only".

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **An ssh line's OUTPUT redirect target (`>` / `>>`) is opened locally and stays under the guard: when the remote command text spells the same token, the local target is still REFUSED (`ssh host 'cat ~/secret' > ~/secret`, and the absolute spelling `ssh host 'cat /home/u/secret.txt' > /home/u/secret.txt`) (#575, security delta review of #609 HIGH).** | **Measured on the Jetson (`jetson-agx-orin`), RED first then GREEN.** RED (pre-fix code at `505bbf85c` + the two new tests): `an_ssh_output_redirect_target_is_local_not_remote` rc 101 `test result: FAILED. 0 passed; 1 failed`, `an_ssh_absolute_output_redirect_target_is_local_not_remote` rc 101; both panicked with `must stay refused`. GREEN (fix + tests): both ok; `cargo test -p jack-perm --lib peer_origin:: -- --test-threads=1` = `test result: ok. 38 passed; 0 failed`; `ssh_guard::` = `test result: ok. 15 passed; 0 failed`; `cargo fmt --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `an_ssh_output_redirect_target_is_local_not_remote`, `an_ssh_absolute_output_redirect_target_is_local_not_remote` in `crates/jack-perm/src/peer_origin.rs` |
