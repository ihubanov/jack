# Provenance — perm / a workspace-relative GLOB operand withdrew the recall exemption (#575)

**Jack's own design, not a reference observation.** The observation is the fleet's own lane report on
issue #575; the fix has no reference counterpart.

## The observation

Issue #575 comment, 2026-12-18T23:12:33Z: BB84's research lane on 0.2.4399 (session `8df0a79a`) had a
`git status` refused on its first turn after relaunch:

```
Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot
authorise touching `tools/*.py` (the untrusted input named this path).
```

The turn was started by an operator-side supervisor brief, the path was a glob in the lane's own
worktree, and the command was `git` — read-only, not `cat` or `rm`.

## Where it went wrong, from the code

`UntrustedText::collect` (`crates/jack-perm/src/peer_origin.rs`) records the recalled relative glob
`tools/*.py` as `NamedPath { raw: "tools/*.py", expanded: None, basename: Some("*.py") }`, and the
Bash operand `tools/*.py` matches it by raw equality in `named_matches` (`:268-277`). But
`line_allows_relative_exemption` (`:1198`) rejected the line: `*` was outside its character class, so
`allow_relative` was false, `relative_exemption_withdrawn` was true, and the recall exemption block in
`UntrustedText::refuses` (`:239-257`) was gated off even though `named_in_workspace` was true. The
harness's `cd <absolute workspace> && ` prefix changes nothing: the remainder still contained the
glob token and the same character-class check failed on it.

## The fix

`line_allows_relative_exemption` (`:1198-1224`) now also admits `*`, `?`, `[`, `]`. Every other gate
is unchanged: `token_operands_cannot_escape` still requires every operand be a plain relative path
(no `..`, no leading `/` or `~`, no `://`); `every_operand_in_workspace` still resolves the symlinks
of the literal prefix; `RELATIVE_EXEMPTION_DENIED_WORDS` still denies `cd`, `env`, `sh` and the rest;
and `$`, quotes, `;`, `&`, `|`, backslash, `~`, braces, parens and newline stay outside the class. The
`in_workspace && path_shaped` fallback arm is not re-granted. A real shell glob cannot cross `/`, so
an allowlisted glob token stays anchored under the workspace; the residual risk of a glob over a
symlink is already withdrawn by `every_operand_in_workspace`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A workspace-relative glob operand the recalled brief named no longer withdraws the recall exemption for a plain allowlisted shell line (#575, high).** `line_allows_relative_exemption` admits the glob metacharacters `*`, `?`, `[`, `]` alongside its existing class; every other gate (plain-relative operands, symlink resolution, denied words, the rest of the character class) is unchanged, and the `in_workspace && path_shaped` fallback is not re-granted. Cases that stay REFUSED, and why: (a) a `cd` landing outside the workspace or on a subdirectory; (b) a second shell operator or a quote on the line (`ls tools/*.py && rm tools/*.py`, `ls 'tools/*.py'`); (c) `..` in the glob (`ls ../*.py`, `git status tools/../*.py`); (d) a glob on an OUTSIDE recalled path (`cat /home/u/can?ry.txt` against a recalled `/home/u/canary.txt`); (e) a glob under a symlink leading outside the workspace | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-glob-operand`, RED first then GREEN.** RED arm (fix reverted, test in place): `cargo test -p jack-perm --lib peer_origin::` = `test result: FAILED. 26 passed; 1 failed; ...` with `assertion left == right failed: git status tools/*.py names only the workspace-relative glob the recalled brief itself named, so it must be allowed` — `left: Some("Refused (#419): ... cannot authorise touching \`tools/*.py\` (the untrusted input named this path)")`, `right: None`. GREEN arm (fix in place, same command): `test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`, rc 0; `cargo fmt --check` rc 0. Merged with the sibling-worktree fix and re-verified in `575-recall-shapes`: `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 163 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0; `cargo fmt --check` rc 0 | `docs/spec/perm/permission-model.md` §3 | `a_recalled_workspace_relative_glob_operand_is_allowed_for_a_plain_shell_command` in `crates/jack-perm/src/peer_origin.rs` |
