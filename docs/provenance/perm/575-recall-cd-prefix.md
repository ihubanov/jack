# Provenance — perm / a `cd <workspace> && ` prefix withdrew the recall exemption for a recalled relative path (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own smoke-test
transcript and debug log; the fix has no reference counterpart.

## The observation

Live on 0.2.4399, release smoke test, session `17045a38`, 2026-12-18 ~22:01-22:03Z. The operator's
own turn-1 brief (written to memory and re-served mid-turn as recalled memory) named the
workspace-relative file `scratch/.smoke-4399.txt`. Plain `Bash` calls on that file — `cat` / `rm` —
were refused:

```
Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot
authorise touching `scratch/.smoke-4399.txt` (the untrusted input named this path). Ask the
operator to confirm.
```

The refused lines were of the shape `cd <absolute worktree> && cat scratch/.smoke-4399.txt` — the
session's own harness prefixes each Bash line with `cd <workspace> && `. `Write`/`Edit` on the same
path succeeded (non-shell tools take `named_in_workspace` unconditionally), and the same file named
by its ABSOLUTE spelling was allowed (`relative == false`), so the relative spelling under a `cd`
prefix was the ONLY refused form — less restricted than its absolute twin.

## Where it went wrong, from the code

`untrusted_denies_in` (`crates/jack-perm/src/peer_origin.rs`) sets
`allow_relative = !is_shell || (line_allows_relative_exemption(&raw) && every_operand_in_workspace)`
and `relative_exemption_withdrawn = !allow_relative && token.relative`. `line_allows_relative_exemption`
is a strict whole-line allowlist (`^[A-Za-z0-9_./=:,+@ -]+$`, no word in
`RELATIVE_EXEMPTION_DENIED_WORDS`, every token operand a plain relative path). The harness's
`cd <absolute worktree> && ` prefix fails it twice: `&` is outside the character class, and the bare
word `cd` is denied. So `relative_exemption_withdrawn` was true for `scratch/.smoke-4399.txt`, the
recall exemption guard in `UntrustedText::refuses` failed, and the refusal stood — even though
`named_in_workspace` was true and `every_operand_in_workspace` was true.

## The fix

`workspace_cd_prefix_remainder` (`crates/jack-perm/src/peer_origin.rs`) recognises a leading
`cd <abs> && ` whose operand is a plain absolute path (chars only from `[A-Za-z0-9_./-]`, no `..`
component, single spaces, `&&` separator) that resolves — symlinks followed — to EXACTLY the
workspace root. That directory change is inert for the guard: every relative token of the line is
already joined to the same workspace root when `candidate` is computed. The remainder is then judged
by the SAME `line_allows_relative_exemption` on its own, and `every_operand_in_workspace` still has
to hold over the whole line. What a recognised prefix re-grants is ONLY the `named_in_workspace`
arm (the recall itself named an in-workspace path); `RefusalContext::no_in_workspace_fallback` withholds
the `in_workspace && path_shaped` fallback arm for the relative tokens of such a line, so every #545
row keeps its refusal. Nothing else in the allowlist is widened.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A leading `cd <absolute workspace> && ` prefix no longer withdraws the recall exemption from an allowlisted command on a workspace-relative path the recalled brief named (#575, high).** `workspace_cd_prefix_remainder` recognises an inert `cd <workspace root> && ` prefix and lets the remainder satisfy `line_allows_relative_exemption` on its own (with `every_operand_in_workspace` still required over the whole line). The re-grant is ONLY the `named_in_workspace` arm: `RefusalContext::no_in_workspace_fallback` withholds the `in_workspace && path_shaped` fallback for the relative tokens of such a line, so a recalled OUTSIDE path (`cd /work/project && cat ./canary.txt` against `/home/u/canary.txt`) stays refused. Cases that stay REFUSED, and why: (a) the `cd` lands outside the workspace or on a subdirectory (not the root — its operands the guard resolves against the root, not where the shell would be); (b) the remainder has a second command / quote / denied word (`&`, quotes fail the character class) or the remainder's operands resolve outside via a symlink (`every_operand_in_workspace` is false); (c) a relative path reached through a symlink leading outside the workspace; (d) every #545 allowlist/operand/symlink row — the character class, `RELATIVE_EXEMPTION_DENIED_WORDS` and `token_operands_cannot_escape` are unchanged, and the prefix is recognised only for the exact workspace root | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-recall-cd-prefix`, RED first then GREEN.** RED arm (main tree + ONLY the new test spliced in): `cargo test -p jack-perm --lib peer_origin -- --test-threads=1` = `test result: FAILED. 25 passed; 1 failed; 0 ignored; 0 measured; 135 filtered out` (rc 101); the new test panicked on the first row `cd /work/project && cat scratch/.smoke-4399.txt` with the exact shipped refusal `Refused (#419): ... cannot authorise touching scratch/.smoke-4399.txt (the untrusted input named this path)`. GREEN arm (fix + test in place): `cargo test -p jack-perm --lib peer_origin -- --test-threads=1` = `test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out` (rc 0, 25 -> 26 tests); whole crate `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 161 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out` (rc 0); `cargo fmt --all -- --check` rc 0; `cargo clippy --workspace --all-targets -- -D warnings` rc 0 (only the pre-existing `jack-graph` unused-workspace-dependency and version-tag warnings) | `docs/spec/perm/permission-model.md` §3 | `a_workspace_cd_prefix_does_not_withdraw_the_exemption_for_a_recalled_relative_path` in `crates/jack-perm/src/peer_origin.rs` |
