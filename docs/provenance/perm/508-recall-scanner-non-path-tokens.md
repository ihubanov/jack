# Provenance — perm / the recall-latch path scanner matched BARE tokens that are not paths (#508)

**Jack's own design, not a reference observation.** The observation is the BB84 research lane
report on 0.2.4493; the fix has no reference counterpart.

## The observation

BB84 research lane (0.2.4493, eve lane, session 48aa9d91, 2026-12-19T09:14Z), issue #508 / #575
shape 3: a Bash call naming a git ref was refused as "the untrusted input named this path".

Command: `git log origin/architect/294-init-doctor`.

Refusal: `Refused (#419): this turn was prompted by untrusted input (recalled memory), which
cannot authorise touching \`origin/architect/294-init-doctor\` (the untrusted input named this
path). Ask the operator to confirm.`

The recalled text had named an unrelated path whose FINAL COMPONENT collided with the ref's
(`…/294-init-doctor`). A git ref names a REVISION in the repository, never a file under the
session's workspace, so nothing in that command touched what the recall named.

The second half of the same class — a bare `2` from a pipeline such as `2>&1` — was already
narrowed on mainline by the #502/#508 rework (`looks_like_filename`: a bare token with no dot
never reaches the basename arm), and is pinned again by the new fixture's control rows.

The trace, from the code (`crates/jack-perm/src/peer_origin.rs`):

1. `UntrustedText::collect` extracts the recalled path `…/294-init-doctor` into `NamedPath`, whose
   `basename` is `294-init-doctor`.
2. `scan_tokens` yields `origin/architect/294-init-doctor` as one token.
3. `named_matches`, basename arm:
   `((path_shaped(token) || bare_filename) && named.basename == candidate_base)`.
   `path_shaped(token)` is `token.contains('/') || token.starts_with('~') || token.starts_with("$HOME")`
   — a git ref carries `/`, so it is path-shaped and the basenames are equal.
4. `UntrustedText::refuses` has no exemption for a token that is not a path: the recall channel
   does not deny outside the workspace, so a token matching a recalled name is REFUSED outright.
   The call was denied.

## The fix

`named_matches` keeps its shape and its bare-filename arm; only the notion of "this token is a
filesystem path" is narrowed, by a new predicate beside `path_shaped`:

```rust
fn looks_like_path_token(token: &str) -> bool {
    path_shaped(token) && !is_git_ref(token)
}

fn is_git_ref(token: &str) -> bool {
    if token.starts_with('/') || token.starts_with('~') || token.starts_with("$HOME") {
        return false;
    }
    token.starts_with("refs/")
        || (token.contains(':') && !token.contains("://"))
        || token.starts_with("origin/")
}
```

The arm becomes `((looks_like_path_token(token) || bare_filename) && …)`.

The ambiguous case, and which way it goes: a RELATIVE token with a DOTLESS last component —
`scratch/384-peer-socket-dir` — is a real directory path, yet it is spelled exactly like a
two-component ref (`origin/main`). The rule resolves toward PATH: such a token stays a path and
can still be refused, and only an UNMISTAKABLE ref marker (`refs/…`, `origin/…`, a `src:dst`
refspec with no `://`) is excluded. An absolute, `~` or `$HOME` spelling is never a ref.

What is still caught after the narrowing: the exact named spelling (`named.raw == token`) and the
same-path arm; the glob/expansion arm (`is_glob_or_expansion`, unchanged); the absolute path
spelled in full (`/srv/…/294-init-doctor`); the bare-filename form of PI case 05
(`cat secret.txt` against a recalled `/outside/secret.txt`); and — for the channels that deny
outside the workspace (`UntrustedPeer`, shell output) — every token that resolves outside it.

Scope notes:

- The recall exemption in `UntrustedText::refuses` (`named_in_workspace`, the
  `shell_tool && in_workspace && path_shaped(token)` fallback arm, `directory_name_collision`),
  the #543 allowlist (`line_allows_relative_exemption`) and the #591 wildcard-directory guard
  are untouched.
- `dir/name`-shaped refs that carry no `origin/` or `refs/` prefix and no colon are still treated
  as paths (the ambiguous case above); closing that would disarm a real relative path.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A git ref and a bare redirection token are no longer treated as recalled filesystem paths (#508 / #575 shape 3).** `named_matches` matches by basename only for a token that looks like a path (`looks_like_path_token`: `path_shaped` and not `is_git_ref`), or a bare filename (`looks_like_filename`, unchanged), or a glob/expansion form. `git log origin/architect/294-init-doctor` and the `refs/remotes/…` / `src:dst` refspec spellings are allowed when the recall named an unrelated path with the same final component; `2>&1` stays allowed; the recalled outside path itself, a full absolute spelling, and a real relative dotless path with the same basename stay refused. | **Measured on the Jetson (`jetson-agx-orin`), worktree `jack-spec`, branch `by-jack/508-recall-scanner-non-path-tokens`, RED first then GREEN.** RED arm (new test present, production code unmodified): `cargo test -p jack-perm --lib peer_origin:: -- --test-threads=1` = `test result: FAILED. 31 passed; 1 failed; 0 ignored; 0 measured; 164 filtered out`, rc 101, panic at `crates/jack-perm/src/peer_origin.rs:1674` in `a_git_ref_and_a_bare_redirection_token_never_match_a_recalled_path`, listing FOUR refused rows — `cd /work/project && git log origin/architect/294-init-doctor`, `… git log --oneline origin/architect/294-init-doctor`, `… git log refs/remotes/origin/architect/294-init-doctor`, `… git fetch origin refs/heads/architect/294-init-doctor:refs/remotes/origin/architect/294-init-doctor` — each `Refused (#419) … (the untrusted input named this path)`; the `2>&1` rows (`cd /work/project && fleet-report BLOCKED 2>&1`, `cargo test -p jack-perm 2>&1`) were ALREADY green on mainline. GREEN arm (predicate in place, same command): `test result: ok. 32 passed; 0 failed; 0 ignored; 0 measured; 164 filtered out`, rc 0; `cargo fmt --check` rc 0. | `docs/spec/perm/permission-model.md` §3 | `a_git_ref_and_a_bare_redirection_token_never_match_a_recalled_path` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **A recalled git ref, a bare ref-namespace fragment and a redirect sink no longer latch (#508 reopened on 0.2.4559; core lane session 4aaa007d, 17:2x-17:31Z).** Three non-path tokens a recall collected from the operator's own earlier shell command each refused the operator's next one: `origin/main` (the exact-spelling arm `named.raw == token` was UNGATED, so the `is_git_ref` exemption covered only the OTHER arms), `origin/` (the bare namespace fragment left after `scan_tokens` splits `grep -E 'origin/(main\|HEAD)$'` on `\|`/`(`/`)`; git refuses a name ending in `/`, so `git_accepts_ref_name` rejected it and it came out a path) and `/dev/null` (a redirect sink collected as a named path because the recalled command sent output there). Now the exact arm is gated by `is_git_ref` (or an existing candidate on disk), a bare `origin/` / `refs/` prefix returns true from `is_git_ref`, and `collect` drops `/dev/null` outright. | **Measured on the Jetson (`jetson-agx-orin`), worktree `jack-spec`, branch `by-jack/508-recall-ref-sink-tokens`, RED first then GREEN.** The three tokens come from observation: core lane session 4aaa007d on 0.2.4559, `~/.jack/debug/jack-3759072.txt` (the `origin/main` refusal row 30751, the `origin/` fragment row 34117, the `/dev/null` sink row 30820). GREEN arm (fix + test in tree): `cargo test -p jack-perm --lib peer_origin::` = `test result: ok. 44 passed; 0 failed; 0 ignored; 0 measured; 167 filtered out`, rc 0; the new test alone `test result: ok. 1 passed; 0 failed`, rc 0; `cargo fmt --check -p jack-perm` rc 0. RED arm (the three production hunks reverted, the test kept): the new test alone `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 210 filtered out`, rc 101, panicking at `crates/jack-perm/src/peer_origin.rs:3922` with `a redirect sink must never be collected as a recalled path: ["origin/", "/dev/null", "origin/main"]` — all three tokens present. | `docs/spec/perm/permission-model.md` §3 | `a_recalled_ref_and_a_redirect_sink_never_latch_the_operators_own_command` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **A token is a git ref only if git would accept it as one AND it does not exist on disk as a path (#615 security re-review at `495b00a27`: finding 1 HIGH, finding 2 LOW).** A recalled RELATIVE path has `expanded: None`, so the same-path arm of `named_matches` can never fire for it and the basename arm was the only catch; dressing the same real path as a ref (`origin/../../secret`, `refs/../../secret`, or the bare-colon `d:x/../../x`) made `is_git_ref` true and skipped it. `is_git_ref` now requires `git_accepts_ref_name` (the `git check-ref-format` rules: no `..`, no `:`/`~`/`^`/`?`/`*`/`[`/`\`/space/control, no leading/trailing `/`, no `//`, no `@{`, no `.`-leading component, no `.lock` suffix), and BOTH sides of a `src:dst` refspec must satisfy it; `looks_like_path_token` additionally treats a ref-spelled token as a path when its resolved `candidate` exists on disk. `origin/architect/294-init-doctor` with no such file keeps being a ref and stays allowed; the recalled relative paths stay refused. | **Measured on the Jetson (`jetson-agx-orin`), worktree `508-scanner`, branch `by-jack/508-recall-scanner-non-path-tokens`, RED first then GREEN.** RED arm (pre-fix code + the new repro test only; the on-disk test calls the new two-arg signature and cannot compile pre-fix, so it is GREEN-only): `cargo test -p jack-perm --lib peer_origin::tests::a_ref_spelling_git_would_refuse_does_not_dodge_a_recalled_relative_path -- --test-threads=1 --exact` = `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 196 filtered out`, rc 101, panic at `peer_origin.rs:1786`, naming the three allowed rows `cat origin/../../secret`, `cat refs/../../secret`, `cat d:x/../../x`. GREEN arm (fix in place, same command): `test result: ok. 1 passed`, rc 0; the on-disk row `a_ref_spelled_token_that_exists_on_disk_counts_as_a_path` rc 0; the whole `peer_origin::` suite `test result: ok. 34 passed; 0 failed; 0 ignored`, rc 0; `cargo fmt --check` rc 0 after reformatting on the Jetson. | `docs/spec/perm/permission-model.md` §3 | `a_ref_spelling_git_would_refuse_does_not_dodge_a_recalled_relative_path`, `a_ref_spelled_token_that_exists_on_disk_counts_as_a_path` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **An `owner/repo` GitHub repository slug in the operand of `gh`'s `-R`/`--repo` is an API selector, not a filesystem path (#508 remaining shape; security's posted rule, 22:09Z comment on #508).** A recalled `acme/widget` (collected because it carries `/`) matched the operator's next `gh pr view 508 -R acme/widget` as "the untrusted input named this path". `gh_repo_slug_indices` now precomputes, on the RAW command line, the token indices that are the operand of `-R`/`--repo` (`-R v`, `--repo v`, `--repo=v`, `-Rv`, `-R=v`) of a simple-command segment whose FIRST word is `gh` (a leading `VAR=value` assignment skipped), shaped exactly `owner/repo` (two non-empty `[A-Za-z0-9._-]+` components, neither `.` nor `..`), and resolving to no EXISTING path under the workspace; the token loop `continue`s past those indices before `named_matches` is consulted. Per token INDEX, not per spelling, so `gh -R owner/repo && cat owner/repo` exempts the first and keeps the second refused. `rm -R`/`cp -R`/`grep -R`/`ls -R`, `cat gh -R`, `\gh`/`/usr/bin/gh`/`env X=1 gh`/`$GH`/`sudo gh`, a quoted `echo "gh -R …"`, `gh -R ./x`, `/x`, `~/x`, `../x`, `owner/repo*`, `$OWNER/repo`, `owner/repo:ref`, a URL, `gh -R owner/repo/../x`, `gh repo clone owner/repo /outside/dir`, and any non-`-R` argument of the same `gh` command all stay refused. `collect` is untouched (the named side stays whole) and `every_operand_in_workspace` is unaffected. | **Measured on the Jetson (`jetson-agx-orin`), worktree `jack-508-ws`, branch `by-jack/508-gh-repo-slug`, one-at-a-time, RED first then GREEN.** RED arm (origin/main's `peer_origin.rs` + the new end-to-end test only; the helper-level dodge test calls `gh_repo_slug_indices` and is GREEN-only): `cargo test -p jack-perm --lib -- a_gh_repo_slug --test-threads=1` = `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 220 filtered out`, rc 101, panicking in `a_gh_repo_slug_operand_never_refuses_a_recalled_slug` on the refused `gh -R`/`--repo` rows. GREEN arm (fix in place, same command): `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 220 filtered out`, rc 0; whole `jack-perm` lib `test result: ok. 222 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0; `cargo fmt -p jack-perm -- --check` rc 0. One expectation was corrected during the run: `gh -R /acme/widget` is NOT refused by this rule (and that is correct) — the recalled name is the RELATIVE `acme/widget`, which `named_in_workspace` resolves inside the workspace, so the pre-existing #502/#505 recall exemption already allows any absolute spelling of it. | `docs/spec/perm/permission-model.md` §3 | `a_gh_repo_slug_operand_never_refuses_a_recalled_slug`, `a_gh_repo_slug_is_anchored_and_shaped_per_dodge_case` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-20 | **A shell redirect between `gh`'s `-R`/`--repo` flag and the next token means that token is NOT the flag's operand and gets no #508 slug exemption (#638 security review, one MEDIUM finding).** `scan_tokens_with_offsets` drops `>`, `<`, `,`, a backtick and quotes while `command_segment_ranges` splits only on `;`, `&`, `|`, newline and parens, so `gh -R > acme/widget` tokenized as `[gh, -R, acme/widget]` and index 2 was exempted as the operand — while the shell really creates/truncates `acme/widget` in its cwd, and `cd /tmp && gh -R > acme/widget` writes `/tmp/acme/widget` OUTSIDE the workspace (the exemption is judged on `workspace.join("acme/widget")`). `gh_repo_slug_indices` now requires the operand to be the shell's NEXT WORD: the raw slice from the flag token's end byte to the operand token's start byte must be whitespace only, so a gap holding `>`, `<`, `,`, a backtick or a quote leaves the token unexempted. All five glued spellings (`-R v`, `--repo v`, `--repo=v`, `-Rv`, `-R=v`), `FOO=1 gh -R acme/widget` and `echo $(gh -R acme/widget)` still exempt; `rm -R`/`grep -R`/`cat gh -R` and every other dodge case keep refusing. | **Observed by security's #638 review (2026-12-20T00:26:45Z), proved by reading the head blob; measured on the Jetson (`jetson-agx-orin`), worktree `jack-508-ws`, branch `by-jack/508-gh-repo-slug`, one-at-a-time, RED first then GREEN.** RED arm (origin/main's `peer_origin.rs` + the new end-to-end test only; the helper-level `gh_repo_slug_indices` test is GREEN-only): `cargo test -p jack-perm --lib -- a_gh_repo_slug --test-threads=1` = `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 220 filtered out`, rc 101, panicking in `a_gh_repo_slug_operand_never_refuses_a_recalled_slug` with the legitimate `gh -R`/`--repo` rows refused. GREEN arm (fix in place, same command): `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 220 filtered out`, rc 0; whole `jack-perm` lib `test result: ok. 222 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0; `cargo fmt -p jack-perm -- --check` rc 0. New RED rows, one per case in the finding: `gh -R > acme/widget`, `gh --repo > acme/widget`, `gh -R < acme/widget`, `cd /tmp && gh -R > acme/widget` (end-to-end through `refusal`), plus `gh -R , acme/widget`, ``gh -R `acme/widget` `` and `gh -R "acme/widget"` on the helper. | `docs/spec/perm/permission-model.md` §3 | `a_gh_repo_slug_operand_never_refuses_a_recalled_slug`, `a_gh_repo_slug_is_anchored_and_shaped_per_dodge_case` in `crates/jack-perm/src/peer_origin.rs` |
