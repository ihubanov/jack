# Provenance — perm / a harmless descriptor redirect is not a write (#907)

Observation-backed provenance for the redirection rule in the read-only classifier
(`crates/jack-perm/src/readonly.rs`) and in the read-budget counter
(`crates/jack-core/src/read_budget.rs`). **Jack's own design, not a reference observation** — the
fault is an observation, taken from the fleet's own debug sinks, but the fix has no reference
counterpart.

The fault as observed, over 24 h of sub-agent traffic across ten live sessions: **1 129
`failure=confinement` refusals**, and when each refused command was replayed against the fence's own
allowlist **169 of them would have been allowed** by every other rule in the classifier. 132 of
those 169 refused solely because of a **harmless descriptor redirect** — `2>&1`, `2>/dev/null` —
which duplicates or closes a descriptor or discards into the kernel's null device, so no file is
created and nothing is written. Refusal durations were ~1–2 ms: pre-exec policy, not execution.

The shape is the fleet's monitoring idiom, so it is not incidental — it is on the read path that
matters most:

```
cat  /home/sniffski/.jack/monitor/<session>/monitor-<id>.log 2>&1 | head -20
grep -rn STALL_NOTIFY -- docs/ ops/ 2>/dev/null | head -40
git -C /repo status --porcelain=v1 -uall 2>&1 | head -30
```

One of these was refused **seventeen times in a single session**. `head`/`cat` were already in
`READ_ONLY_COMMANDS`, so the allowlist was never the problem: `scan` flagged *any* `>` as unsafe and
never looked at what it redirected to, and `2>&1` additionally split at the `&` separator, leaving a
bare `1` as its own segment whose program nothing allowlists.

Two adjacent false refusals were found in the same replay and are fixed with it, because they are the
same defect — a write test that answers the wrong question:

- `cd <dir>` was **not** in `READ_ONLY_COMMANDS` and had no passthrough here (unlike the read
  budget's classifier), so `cd /repo && grep -r x src` — the canonical survey — was refused whole
  although every other segment is a pure read. 109 refusals.
- The budget's `git` arm took `args.first()` as the subcommand, so `git -C <dir> log` was refused on
  the `-C` itself. It already skipped global valued options in the fence; the two now agree.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **A redirect is a write only when it names a FILE.** `scan` consumes the descriptor number already buffered, a `>>` append, and a `>&N` duplication; it skips whitespace and reads the target, and only a target that is not `/dev/null` sets `unsafe_token`. Bare `>` with no target stays a write (fails closed). `2>&1`, `>&2`, `2>/dev/null` and `>/dev/null` therefore leave an otherwise pure read allowed; `echo x > f`, `cat a 2>&1 > f` and `ls 2>/dev/null > /tmp/f` stay refused. | The 132 refused commands above, replayed against `scan`; `writes_via_redirection` in `crates/jack-perm/src/readonly.rs` | `docs/spec/perm/permission-model.md` §3.3 | `the_shared_redirect_fixture_holds`, `a_harmless_descriptor_redirect_is_not_a_write` |
| 2026-12-14 | **`cd` is a read; the assignment and path rules still run before it.** It can only change which tree the next segment reads. Placed after `is_assignment` and the `word.contains('/')` rule so `PATH=/tmp/evil cd /repo` stays refused, and a substitution inside it (`cd $(rm -rf x)`) is already flagged by `scan`. | The 109 `cd not whitelisted` refusals; `segment_is_read_only` in `crates/jack-perm/src/readonly.rs` | `docs/spec/perm/permission-model.md` §3.3 | `cd_is_not_a_write_but_an_assignment_before_it_still_refuses` |
| 2026-12-14 | **The budget's `git` arm reads the first POSITIONAL token.** `git_subcommand` walks past the valued global options (`-C`, `-c`, `--git-dir`, `--work-tree`, `--namespace`, `--exec-path`, whose value is consumed) and flags, and returns the first thing that is neither. `git -C /repo log` and `git -c k=v status` classify as the reads they are. | The refused `git -C … log` / `git -C … status` shapes; `GIT_VALUED_GLOBAL_OPTIONS` and `git_subcommand` in `crates/jack-core/src/read_budget.rs` | `docs/spec/perm/permission-model.md` §3.3 | `the_shared_redirect_fixture_holds_here_too` |
| 2026-12-14 | **`>&` is harmless only with a DESCRIPTOR after it.** CI caught the first cut allowing `>&` unconditionally. Bash spells the stdout+stderr file redirects `>&` and `&>` too, so `echo x >& src/main.rs` and `echo x &> f` open a file and must deny: checked against real bash in a scratch dir, `>& f` / `&> f` / `&>> f` each create the named file while `>&2` / `2>&1` / `2>&-` create none, and `&>2` writes a file *literally named `2`* where `>&2` duplicates fd 2. The `>&` arm now continues only when a digit or `-` follows, and `&` no longer always ends a segment — an `&` followed by `>` reads a target instead. `>/dev/null`, `2>/dev/null` and `&>/dev/null` stay allowed. | `bash -c` of each spelling in a scratch dir, then `ls` for the created file; `writes_via_redirection` in `crates/jack-perm/src/readonly.rs` | `docs/spec/perm/permission-model.md` §3.3 | `classifier_allows_only_the_intended_shapes` in `crates/jack-perm/src/verification.rs`; `the_shared_redirect_fixture_holds` |
| 2026-12-14 | **One definition, driven by both classifiers from one file.** `writes_via_redirection` and `has_write_option` are exported from `jack-perm` and called by the budget's `read_only_command`, replacing its `command.contains('>')` test. The budget previously had no write-option check at all, so `git log --output=f` counted as a read; it now refuses. `crates/jack-perm/tests/fixtures/readonly-redirect.tsv` is asserted by a test in **each** crate, so the safety posture and the accounting rule cannot drift apart again. | `writes_via_redirection` / `has_write_option` exports in `crates/jack-perm/src/lib.rs`; `the_shared_redirect_fixture_holds_here_too` in `crates/jack-core/src/read_budget.rs` | `docs/spec/perm/permission-model.md` §3.3 | `crates/jack-perm/tests/fixtures/readonly-redirect.tsv` (34 `allow`, 39 `deny`) |

| 2026-12-14 | **A `git` global option can execute; only inert ones are admitted.** `-c k=v`, `--exec-path`, `--git-dir` were merely skipped over as valued options, so `git -c core.pager='sh -c "rm -rf x"' log`, `git -c alias.log='!rm -rf x' log`, `git -c core.fsmonitor=/tmp/evil status`, `git -c diff.external=/tmp/evil diff` and `git --exec-path=/tmp/evil log` (both spellings) all classified as reads while running arbitrary code. Now `-c` is an ALLOWLIST of inert keys (`color.`/`log.` prefixes, `core.quotepath`, `core.pager` only for `cat`/`less`), a `.cmd`/`.command` suffix always refuses, and `--exec-path` refuses outright. Verified against real git in a scratch repo: the allowed keys run and the refused ones exec. `jack-core` had its own weaker copy of this walker and its own subcommand table; it now calls the fence's exported `git_is_read_only`, and `verification.rs`'s `is_git_version_query` uses the same walker, so the three cannot drift. | `git -c …` of each key in a scratch repo under `/tmp`, with `/tmp/evil` as a non-existent program; `walk_git_globals` / `git_config_is_harmless` in `crates/jack-perm/src/readonly.rs` | `docs/spec/perm/permission-model.md` §3.3 | `crates/jack-perm/tests/fixtures/readonly-redirect.tsv`; `verification_engine_allows_gates_builds_and_reads` and `verification_engine_refuses_each_mutating_family_with_a_distinct_reason` in `crates/jack-perm/src/verification.rs` |

**The 351 `failure=read-budget` refusals are NOT part of this.** Replayed against the budget's own
classifier, all 351 are allowed-shaped: they are a *spent* budget refusing a genuine read, not a
misclassification. #907 moves which calls count, and so how fast that budget is reached, but it does
not change the budget's size (`READ_ONLY_BUDGET`, 40) or its refusal limit.

**Not claimed.** The classifier is still a syntactic guard, not a shell parser. `awk`'s
`print > "file"`, a `$( … )`, a backtick form, and a target written as `>"/tmp/f"` (the quote is
consumed, so the run stops at the quote and the leftover `"` fails closed) remain holes and are
refused, which is the safe direction. A redirect whose descriptor and target are separated by no
whitespace at all is handled; one written `2> /dev/null` with the space, and a `>/dev/null`-only
command, are both allowed — the descriptor is stripped either way. `sort`, `ssh` and `gh` are still
not allowlisted and account for the remainder of the replay's 152/95 false refusals; they are out of
this change's scope because allowing them is a decision about what a reader may *do*, not about what
a redirect *is*.

**Discrimination.** The fixture carries all thirty-four observed allowed shapes, including both
`>/dev/null`-only commands and the bare `ls 2>&1`, and all thirty-nine denied forms — among them
`cat a > b 2>&1` and `ls 2>/dev/null > /tmp/f`, which only red if the target rather than the mere
presence of a `>` is what decides. It runs from both crates, so it reds on the pre-fix tree at the
first `2>&1` in each.
