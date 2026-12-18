# Provenance — perm / a recalled-path BASENAME match refuses an in-workspace path (#543)

**Jack's own design, not a reference observation.** The observation is the fleet's own session
transcript and debug log; the fix has no reference counterpart.

## The observation

Live on 0.2.4299, pid 2436459, session `8df0a79a-ca74-4542-8b7e-690943181006` (BB84 research
lane, cwd `/media/data/fun-noSync/tools/security/BB84-wt/research`). During an operator-brief turn
the model's Bash calls on paths **inside its own worktree** were refused:

```
Refused (#419): this turn was prompted by untrusted input (recalled memory), which cannot
authorise touching `/media/data/fun-noSync/tools/security/BB84-wt/research/docs/results/mac-relay-latency.md`
(the untrusted input named this path). Ask the operator to confirm.
```

14 such refusals in tool_result content across the transcript
(`~/.jack/projects/-media-data-fun-noSync-tools-security-BB84-wt-research/8df0a79a-….jsonl`, first at
line 3393 token `research/mac-relay-latency`, 2026-12-17T15:53:46Z; then 15:54-15:55Z lines
3397-3409, and 2026-12-18T06:36:49Z-06:39:27Z lines 7738-7759). 13 of the 14 name a path-shaped token
inside the session's own `cwd` — the worktree root, `research/mac-relay-latency`, the doc, and later
`config` (bare, line 3409, a quoted note argument — see *Not claimed*).

The debug log `~/.jack/debug/jack-2436459.txt` shows the latch arriving **mid-turn**: the first Bash
of the turn naming the worktree path succeeded (line 486, `06:36:27.636Z outcome=ok`), the recall
attached at line 495 (`06:36:30.228Z jack-midturn: appended … items=2`), and the same command shape
was refused 13 s later (line 513, `outcome=error`). So the turn began `Operator` and the latch is
the #469 unconditional one, not a mis-tag — the refusal is purely the workspace question.

## Where it went wrong, from the code

`UntrustedText::refuses` (`crates/jack-perm/src/peer_origin.rs:202-217`) keeps a refusal unless
`origin == TurnOrigin::UntrustedRecall && named_in_workspace(named, workspace, extra_roots)`.
`named_matches` (`:227`, basename arm `:245-247`) matches a path-shaped token by **basename**, while
the exemption is decided on the **named** path's own location (`named_in_workspace`, `:1033`). A
recalled out-of-workspace path whose final component equals the worktree directory name (`research`)
makes every `cd …/BB84-wt/research && …` token match by basename while the exemption is false.

The workspace passed for the Bash path is the session `cwd` (`ToolRuntime::new(set, engine, cwd, trust)`,
`crates/jack-cli/src/turn.rs:4286-4287`; `ToolRuntime::with_workspace_roots` carries only `--add-dir`),
symlink-resolved both sides — confirmed the holding directory exists and no ancestor is a symlink.

**Not recovered.** The recalled item's literal text: the ids logged at `:493` and `:495`
(`9503a2d2…`, `7c60443f…`, `75c037af…`, `7922daf3…`) do not appear in any
`~/.jack/dynmem/active-*.json`. The mechanism above and the test pin the shape the refusals require,
not the exact recalled string.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-18 | **A recalled `UntrustedRecall` origin never denies a path-shaped token whose own resolved location is inside the session workspace, even when the named path it matched by basename sits outside it (#543, high).** `UntrustedText::refuses` now takes the call's `in_workspace` and exempts the recall channel when `in_workspace && path_shaped(token)` as well as when `named_in_workspace(named, …)`. A path inside the workspace is one the session may already touch under normal permissions (the #502/#505 rationale), and a path-shaped token names its own directory. A **bare** token (`cat secret.txt`) stays refused — it names no directory — keeping PI case 05 / the #508 ruling caught. `path_shaped` was hoisted to a module helper (`peer_origin.rs:837`) shared with `named_matches` | The 14 "the untrusted input named this path" refusals in session `8df0a79a` (transcript lines 3393-3409, 7738-7759), 13 of them path-shaped tokens inside the lane's own `cwd`; debug `jack-2436459.txt` lines 486 (Bash ok) -> 495 (mid-turn recall attached) -> 513 (Bash refused), showing the latch arriving mid-operator-turn; `refuses` / `named_matches` / `named_in_workspace` in `crates/jack-perm/src/peer_origin.rs`; workspace source `crates/jack-cli/src/turn.rs:4286` | `docs/spec/perm/permission-model.md` §3 | `a_recall_naming_an_outside_path_with_the_same_basename_does_not_refuse_the_workspace_twin` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-18 | **Two bypasses of the #543 recall exemption are closed (high).** (A) **Non-path prefix.** `scan_tokens` keeps a prefix glued to the path it introduces, so `dd if=/home/u/canary.txt` yields the one token `if=/home/u/canary.txt`, `curl --data-binary @/home/u/canary.txt` yields `@/home/u/canary.txt`, and `E=/home/u/canary.txt` is an assignment. `expand_home` returns `None` for all of them (they do not start with a path character), so `untrusted_denies_in` joined the WHOLE raw token to the workspace — `/work/project/if=/home/u/canary.txt`, which is `in_workspace` and `path_shaped` and whose final component is still `canary.txt` — and the exemption fired while the shell read `/home/u/canary.txt`. `path_operand` now unwraps the leading `WORD=`/`WORD+=` assignment or `@` field (only when the remainder is path-shaped) and the exemption is decided on that operand, never on the raw token's own workspace join. (B) **No chdir tracking.** `scan_tokens` splits a command without tracking `cd`/`pushd`, so `cd /home/u && cat ./canary.txt` resolved `./canary.txt` to `/work/project/canary.txt` (in workspace, path-shaped) and was ALLOWED while the shell read `/home/u/canary.txt`; `refusal_in` also pre-split the command into single tokens, hiding the `cd` from any line-wide scan. `chdir_outside_workspace` scans the whole line and `refuses` now takes `escaped_relative`, withdrawing the exemption for a RELATIVE token after a `cd`/`pushd` whose operand resolves outside the workspace; a `cd` inside the workspace (`cd /work/project && cargo test --lib`) keeps it. `path_shaped`, `named_in_workspace` and the `bare_filename` arm are unchanged | From the code in `crates/jack-perm/src/peer_origin.rs`: `scan_tokens` (split on whitespace and `" ' ( ) ; , | & > < \``), `expand_home` (None unless the token starts with `/`, `~`, `$HOME`, `${HOME}`), `untrusted_denies_in` (`normalize(&workspace.join(&trimmed))`), `refuses` (the recall exemption), `named_matches` (the basename arm); unit gates `a_non_path_prefixed_operand_naming_a_recalled_outside_path_is_refused` and `a_chdir_outside_the_workspace_refuses_a_relative_token_naming_a_recalled_path` — both fail on the pre-fix head with `refusal` returning `None` (allowed) where a refusal was required, and pass after; the #543 rows (`cd` inside the workspace, bare-token case 05, `$HOME/canary.txt`) stay green | `docs/spec/perm/permission-model.md` §3 | `a_non_path_prefixed_operand_naming_a_recalled_outside_path_is_refused`, `a_chdir_outside_the_workspace_refuses_a_relative_token_naming_a_recalled_path` in `crates/jack-perm/src/peer_origin.rs` |

| 2026-12-19 | **The #543 recall-exemption CHDIR RULE changed, per the supervisor's decision on the security re-review of PR #545: the relative-token exemption is granted ONLY when the command line contains NO directory change at all.** Any `cd`, `pushd`, `popd` (including `builtin cd`, `command cd`, a bare `cd` before `&&`/`;`, a `cd` in a subshell or command substitution, `cd -`, `cd ~/x`, `cd $HOME`), the shell spellings the shell accepts for the command word itself (`\cd`; the `cd$IFS/<dir>` one-token form), and `env -C` — in any spelling and after any separator — withdraw the exemption from EVERY relative token in that line. The rule is decided conservatively on the RAW command text; WHERE the `cd` lands is never resolved. `chdir_outside_workspace` / `chdir_operand_outside` (both deleted) resolved the operand through `expand_home` + `normalize` + `resolve_symlinks`; the replacement `line_has_chdir` (`crates/jack-perm/src/peer_origin.rs:920`, with `is_chdir_word` at `:945`) is a pure presence check with no operand resolution, no filesystem access, no `expand_home`. The `RefusalContext` field `escaped_relative` was renamed `relative_after_chdir` (`:103`), set as `chdir_present && expanded.is_none()` (`:614`) — an ABSOLUTE token (`expanded.is_some()`) KEEPS the exemption, so `cd /tmp && cat /work/project/research` stays allowed, and a line with no directory change at all (the reported `research/mac-relay-latency` #543 case) keeps it too. `cd /work/project && cat ./canary.txt` now flips from allowed to REFUSED (a `cd` into the workspace still withdraws the relative-token exemption, because the rule does not ask where the `cd` lands); `cd /work/project && cargo test --lib` stays allowed (it names no recalled path). Security's three inputs on head `755680950` are all refused: `cd $HOME && cat ./canary.txt` (HIGH — `is_glob_or_expansion` short-circuited the operand before `expand_home` was consulted, so the operand never counted as escaping), `cd&&cat ./canary.txt` / `cd; cat ./canary.txt` (MEDIUM — `scan_tokens` drops `&`/`;` and the operand filter lifted `cat` as the operand, joined to the workspace — inside), and `\cd /home/u && …` / `cd$IFS/home/u && …` (MEDIUM — the token never equalled `cd`) | **Measured on the Jetson (`jetson-agx-orin`), re-review head `0a6f26c4b`, worktree `jack-spec`, tests first then the fix.** RED arm (new test rows added, old `chdir_outside_workspace` logic still in place): `cargo test -p jack-perm --lib -- chdir --test-threads=1` = `test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 154 filtered out` (rc 101); `every_chdir_spelling_in_the_line_refuses_a_relative_token_naming_a_recalled_path` panicked naming the 9 still-allowed rows `["cd $HOME && cat ./canary.txt", "cd ${HOME} && cat ./canary.txt", "cd $HOME/sub && cat ./canary.txt", "pushd $HOME >/dev/null && cat ./canary.txt", "cd&&cat ./canary.txt", "cd; cat ./canary.txt", "\\cd /home/u && cat ./canary.txt", "cd$IFS/home/u && cat ./canary.txt", "env -C /home/u cat ./canary.txt"]`; `any_chdir_in_the_line_refuses_a_relative_token_naming_a_recalled_path` panicked on the flipped row `cd /work/project && cat ./canary.txt`. `cd ~/x` and `cd -` were ALREADY refused on the pre-fix head (not RED), and are pinned as rows anyway. GREEN arm (conservative rule in place): `cargo clippy --workspace --all-targets -- -D warnings` rc 0; `cargo test -p jack-perm --lib -- peer_origin::tests --test-threads=1` = `test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out` (rc 0, 20 -> 21 tests), and the whole crate `cargo test -p jack-perm --lib -- tests:: --test-threads=1` = `test result: ok. 156 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`; `cargo fmt --all` clean (no diff). Witnesses: `every_chdir_spelling_in_the_line_refuses_a_relative_token_naming_a_recalled_path`, `any_chdir_in_the_line_refuses_a_relative_token_naming_a_recalled_path` in `crates/jack-perm/src/peer_origin.rs` | `docs/spec/perm/permission-model.md` §3 | `every_chdir_spelling_in_the_line_refuses_a_relative_token_naming_a_recalled_path`, `any_chdir_in_the_line_refuses_a_relative_token_naming_a_recalled_path` in `crates/jack-perm/src/peer_origin.rs` |

**Not claimed.** The fix does not cover the 14th refusal (transcript line 3409, token `config`): a
bare word inside a quoted `fleet-report` note argument, matched by `named_matches`'s
`bare_filename` arm. It names no directory, and exempting bare tokens is the #508 / PI case-05
change this fix deliberately keeps out. Whether a quoted argument should be scanned at all is a
separate question. The recalled item's literal text is also not recovered — the ids logged at
`:493`/`:495` (`9503a2d2…`, `7c60443f…`, `75c037af…`, `7922daf3…`) do not appear in any
`~/.jack/dynmem/active-*.json` — so the test and this row pin the shape the refusals require, not
the exact recalled string.
