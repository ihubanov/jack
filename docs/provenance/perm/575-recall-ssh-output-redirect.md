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

## The wordless-segment residual (security delta review of #609, MEDIUM)

A redirect target that stands ALONE in its own segment — no command words beside it — was recorded
in `output_redirects` and then DISCARDED, because `segments()` pushed a segment only when
`current.words` was non-empty (`crates/jack-perm/src/ssh_guard.rs:602` in the `Token::Separator` arm
and `:628` at the tail). An output redirect standing alone puts its target in `output_redirects` and
nothing in `words`, so the whole segment — including the recorded target — was dropped before
`:1036` (`local_out.extend(segment.output_redirects…)`) could read it. Reachable spellings:
`ssh host 'cat ~/secret' &> ~/secret` (`&` is a `Separator` → fresh wordless segment),
`ssh host 'cat ~/secret' ; > ~/secret`, the same after a newline, and bare `> ~/secret`. The shell
opens the target LOCALLY in every one of them. Fix: emit the segment when it carries anything —
`if !current.words.is_empty() || !current.output_redirects.is_empty()` at both sites — so a wordless
segment's targets reach the LOCAL half. A wordless segment has no `ssh` command, so it takes the
`local_out.extend(words)` branch and adds no remote text.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **An ssh line's OUTPUT redirect target (`>` / `>>`) is opened locally and stays under the guard: when the remote command text spells the same token, the local target is still REFUSED (`ssh host 'cat ~/secret' > ~/secret`, and the absolute spelling `ssh host 'cat /home/u/secret.txt' > /home/u/secret.txt`) (#575, security delta review of #609 HIGH).** | **Measured on the Jetson (`jetson-agx-orin`), RED first then GREEN.** RED (pre-fix code at `505bbf85c` + the two new tests): `an_ssh_output_redirect_target_is_local_not_remote` rc 101 `test result: FAILED. 0 passed; 1 failed`, `an_ssh_absolute_output_redirect_target_is_local_not_remote` rc 101; both panicked with `must stay refused`. GREEN (fix + tests): both ok; `cargo test -p jack-perm --lib peer_origin:: -- --test-threads=1` = `test result: ok. 38 passed; 0 failed`; `ssh_guard::` = `test result: ok. 15 passed; 0 failed`; `cargo fmt --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `an_ssh_output_redirect_target_is_local_not_remote`, `an_ssh_absolute_output_redirect_target_is_local_not_remote` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **A RED row for the residual wordless-segment hole: an OUTPUT redirect target standing ALONE in its own segment is still opened locally, so `ssh host 'cat ~/secret' &> ~/secret`, `ssh host 'cat ~/secret' ; > ~/secret`, and bare `> ~/secret` must stay REFUSED — before the fix they were wrongfully allowed because `segments()` dropped the wordless segment (#575, security delta review of #609 MEDIUM).** | **Measured on the Jetson (`jetson-agx-orin`), RED before the fix.** Pre-fix code at `340ef8090` with the two new tests: `cargo test -p jack-perm --lib -- --test-threads=1 wordless` rc 101, `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 202 filtered out`; failing tests `an_ssh_wordless_output_redirect_segment_is_local_not_remote` (panicked with `is still opened locally and must stay refused: ssh example-host 'cat ~/secret' &> ~/secret`) and `a_bare_wordless_output_redirect_is_refused` (panicked with `is opened locally and must stay refused: ssh example-host 'cat ~/secret' ; > ~/secret`) | `docs/spec/perm/permission-model.md` §3 | `an_ssh_wordless_output_redirect_segment_is_local_not_remote`, `a_bare_wordless_output_redirect_is_refused` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **A GREEN row for the same fix: `segments()` emits a segment when it carries anything (`if !current.words.is_empty() || !current.output_redirects.is_empty()` at `crates/jack-perm/src/ssh_guard.rs:602` and `:628`), so a wordless segment's output-redirect target reaches the LOCAL half at `:1036`; both new tests pass and no remote text is added by a wordless segment (#575, security delta review of #609 MEDIUM).** | **Measured on the Jetson (`jetson-agx-orin`), GREEN after the two-line fix.** `cargo test -p jack-perm --lib -- --test-threads=1 wordless` rc 0, `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 202 filtered out`; whole crate `cargo test -p jack-perm --lib -- --test-threads=1` rc 0, `test result: ok. 204 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`; `cargo fmt --all -- --check` rc 0; `cargo clippy --all-targets -p jack-perm -- -D warnings` rc 0 | `docs/spec/perm/permission-model.md` §3 | `an_ssh_wordless_output_redirect_segment_is_local_not_remote`, `a_bare_wordless_output_redirect_is_refused` in `crates/jack-perm/src/peer_origin.rs` |
