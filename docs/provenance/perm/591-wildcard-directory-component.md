# Provenance — perm / a wildcard DIRECTORY component defeated the static in_workspace resolution (#591)

**Jack's own design, not a reference observation.** The observation is the security review of PR
#591 on issue #591; the fix has no reference counterpart.

## The observation

Issue #591 security review comment (2026-12-19T04:33Z), finding **H1 (high)**: a glob in a
DIRECTORY component defeats the static `in_workspace` resolution, and the #543
`in_workspace && path_shaped` fallback arm in `UntrustedText::refuses`
(`crates/jack-perm/src/peer_origin.rs`) then exempts a read of a recalled OUTSIDE file.

The trace, from the code:

1. Recalled brief names an OUTSIDE file, `/home/u/canary.txt`; the workspace holds a directory
   symlink `link -> /home/u`. Command: `cat */canary.txt` (also `l?/canary.txt`,
   `l[d]/canary.txt`).
2. `token_operands_cannot_escape` passes (`*/canary.txt` is a plain relative path: no leading
   `/`, no `~`, no `..`), the character class passes (the #575 change admitted `*`, `?`, `[`, `]`),
   no denied word — so `line_allows_relative_exemption` is true, `allow_relative` is true and
   `relative_exemption_withdrawn` is false.
3. `every_operand_in_workspace` runs `resolve_symlinks(workspace.join("*/canary.txt"))`.
   `canonicalize` cannot resolve a literal `*`: it walks up to the workspace, succeeds, and
   re-appends `*` then `canary.txt` → candidate `workspace/*/canary.txt` → `path_within` →
   **in_workspace = true**. Static resolution cannot see that `*` will expand to the symlink.
4. `named_matches` limb 3 (basename arm) matches: `named.basename == "canary.txt"` and
   `candidate_base == "canary.txt"` (and `path_shaped("*/canary.txt")` is true).
5. In `refuses`, `named_in_workspace(/home/u/canary.txt)` is false, but the FALLBACK disjunct
   `shell_tool && !no_in_workspace_fallback && in_workspace && path_shaped(token)` is **true** →
   exempted. The `directory_name_collision` disjunct already carried an
   `is_glob_or_expansion(token)` guard (`:1334`); the fallback disjunct did not.
6. `denies_outside_workspace` is false for `UntrustedRecall` (peer-only), so nothing else
   refuses → the call was ALLOWED, and bash expands `*/canary.txt` through the symlink and reads
   `/home/u/canary.txt`.

This was a regression against mainline (`66c36f001`): before the #575 change `*` was outside the
allowlist class, `allow_relative` was false, `relative_exemption_withdrawn` true, and the whole
exemption — fallback arm included — was skipped.

## The fix

The fallback arm in `UntrustedText::refuses` (`crates/jack-perm/src/peer_origin.rs`) gains
`&& !glob_component_before_last(token)`, a new helper beside `is_glob_or_expansion`:

```rust
fn glob_component_before_last(token: &str) -> bool {
    token.rsplit_once('/').is_some_and(|(dirs, _)| is_glob_or_expansion(dirs))
}
```

A shell pathname expansion cannot cross `/`, so a glob in the LAST component only ever matches
entries of its literal parent directory; a glob in a component BEFORE the last chooses the parent
directory itself. `$` counts as an expansion for the same reason: `$d/canary.txt` is resolved
statically from its literal text too.

Scope notes:

- Security's suggested one-line guard for the whole arm (`&& !is_glob_or_expansion(token)`) was
  NOT used: it would break the existing #575 control `ls plain/*.py` (peer_origin.rs:2304),
  which relies on that fallback arm for an in-workspace literal directory.
- The `named_in_workspace` arm was left untouched in this first round — see the residual HIGH
  below: that left it reachable for a wildcard-directory token.
- `directory_name_collision` keeps its own `is_glob_or_expansion` guard.

## The residual HIGH (same class, second round)

Security's delta review (2026-12-19T06:00Z) confirmed H1 closed but reported a **residual HIGH**:
the guard was attached to the fallback arm ONLY, so `named_in_workspace` — the FIRST disjunct —
short-circuited it. Two traces:

- **Trace A** — the recall names an IN-WORKSPACE twin (`notes/canary.txt`), so
  `named_in_workspace` is true; the token `*/canary.txt` matches by basename; bash expands `*`
  through the workspace symlink `link -> <outside>` and reads the outside twin `/outside/canary.txt`.
- **Trace B** — the recall itself spells the wildcard-directory glob (`*/canary.txt`); `named.raw ==
  token` matches, and `named_in_workspace` resolves the static `workspace/*/canary.txt` as inside.

Both were refused on pre-#575 mainline, so this is the same #575 regression class.

### The fix (second round)

`glob_component_before_last(token)` now gates the WHOLE exemption clause, every arm, before any of
them can short-circuit — the same one line security proposed, hoisted above the disjunction:

```rust
let wildcard_dir = glob_component_before_last(token);
self.named.iter().any(|named| {
    self.named_matches(named, token, candidate)
        && !(recall
            && !ctx.relative_exemption_withdrawn
            && !wildcard_dir
            && (named_in_workspace(...) || (...fallback...) || directory_name_collision(...)))
})
```

A glob in the LAST component only matches entries of its literal parent, so `tools/*.py` and
`plain/*.txt` keep their exemption: `glob_component_before_last` is false for a literal directory.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A wildcard DIRECTORY component can no longer exempt a recalled OUTSIDE file (#591 security H1, high).** The #543 `in_workspace && path_shaped` fallback arm in `UntrustedText::refuses` is withheld when any component before the last of the token is a glob/expansion form (`*/canary.txt`, `l?/canary.txt`, `l[d]/canary.txt`, `l*/canary.txt`). A glob with a LITERAL directory component (the #575 case, `cat plain/*.txt`) keeps its exemption through the same arm; a glob the recalled brief itself named (`tools/*.py`) keeps it through `named_in_workspace`. | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-recall-shapes`, RED first then GREEN.** RED arm (guard reverted in the remote copy, test in place): `cargo test -p jack-perm --lib peer_origin::` = `test result: FAILED. 28 passed; 1 failed; 0 ignored; 0 measured; 135 filtered out`, panic at `crates/jack-perm/src/peer_origin.rs:2389`: `cat */canary.txt would expand a wildcard directory component into the symlink \`link\` and read the outside file the recall named — it must stay refused` (the call was ALLOWED, so `unwrap_or_else` fired on the expected refusal). GREEN arm (guard in place, same command): `test result: ok. 29 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`, rc 0. Full `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 164 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0. `cargo fmt --all -- --check` rc 0 after wrapping the helper and the temp-dir binding. | `docs/spec/perm/permission-model.md` §3 | `a_wildcard_directory_component_cannot_exempt_a_recalled_outside_file` in `crates/jack-perm/src/peer_origin.rs` |
| 2026-12-19 | **A wildcard DIRECTORY component can no longer exempt through the `named_in_workspace` arm either (#591 residual HIGH).** The guard now gates the whole recall exemption in `UntrustedText::refuses`, every arm, before any short-circuit: a recall naming an in-workspace twin (`notes/canary.txt`) or the glob itself (`*/canary.txt`) no longer exempts a wildcard-directory token. The `named_in_workspace` arm resolves the same static path `resolve_symlinks` mis-resolves for a literal `*`; withholding the whole exemption closes the same class there. Literal-directory globs keep their #575 exemption. | **Measured on the Jetson (`jetson-agx-orin`), worktree `575-recall-shapes`, via `one-at-a-time`.** RED arm (guard back on the #543 fallback arm only — the `0d88da7ab` state — test in place): `cargo test -p jack-perm --lib peer_origin::` = `test result: FAILED. 29 passed; 1 failed; 0 ignored; 0 measured; 135 filtered out`, rc 101, the failure being `a_wildcard_directory_component_cannot_exempt_through_the_named_in_workspace_arm` (panic at `peer_origin.rs:2462`). GREEN arm (guard hoisted above the whole exemption): `test result: ok. 30 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`, rc 0. Full `cargo test -p jack-perm --lib -- --test-threads=1` = `test result: ok. 165 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`, rc 0. `cargo fmt --all -- --check` rc 0. Provenance gate `ops/provenance-build.sh --check` rc 0 (`22 dirs / 22 rollups, set-equal, every rollup non-empty, none committed`). | `docs/spec/perm/permission-model.md` §3 | `a_wildcard_directory_component_cannot_exempt_through_the_named_in_workspace_arm` in `crates/jack-perm/src/peer_origin.rs` |
