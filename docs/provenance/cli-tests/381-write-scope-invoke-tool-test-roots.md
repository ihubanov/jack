# #381: the write-scope gate on `--invoke-tool` forced two pre-existing tests to name their root

## Observed

At head `279f0ee50`, two test binaries that predate the #381 gate went RED once M3 wired the
write-scope gate onto `--invoke-tool` and `--invoke-tool-script`:

- `crates/jack-cli/tests/invoke_tool.rs::edit_without_a_prior_read_is_error_but_exit_zero`
  — `crates/jack-cli/tests/invoke_tool.rs:116` panicked with
  `assertion left == right failed`, `left: String("denied")`, `right: "error"`.
- `crates/jack-cli/tests/read_ledger_780.rs` — all 8 tests, e.g.
  `assertion left == right failed: an edit inside the read window must be licensed:
  "write-scope: Edit would change `/home/sniffski/Documents/tmp/jack-780-in-window-1150202/big.md`,
  which is outside this session's workspace (`…/jack-574-merged/crates/jack-cli`) and outside any
  --add-write-dir root (#381). … (no interactive approver available; denied)"`.

CI's `test` job reported only the first: `cargo test --workspace` stops at the first failing binary,
so `read_ledger_780` never ran there and its 8 failures were invisible in the CI log. Both are real
at the pushed head — the Jetson tree was byte-identical to HEAD (`sha256sum` of
`write_scope.rs`, `main.rs`, `edit.rs`, `invoke_tool.rs`, `read_ledger_780.rs` matched on both).

## Why that is the failure, not a coincidence

M3 (`3943dcec6`) gave `--invoke-tool` / `--invoke-tool-script` the same permission chain a live
session runs. Its `PermissionContext.workspace_root` is the child process's current directory
(`crates/jack-cli` for a cargo test binary), and the ONLY write grant is `--add-write-dir`
(`crates/jack-cli/src/main.rs` ~708); `--add-dir` is deliberately read-only for writes. Both test
files write into a `std::env::temp_dir()` scratch dir, which is therefore ALWAYS outside the
workspace root, this surface has no approver, and the `Ask` lands as `denied` before the tool — and
so before the read-before-edit ledger in `crates/jack-tools/src/edit.rs` — is ever consulted. The
tests were asserting the read-before-edit refusal through a surface whose gate now answers first.

The gate is right; the tests were not granting their scratch root.

## Fix

Test-only; no production code, no gate weakener.

- `invoke_tool.rs`: pass both `--add-dir` and `--add-write-dir` for the scratch dir. Both are
  needed — with only `--add-write-dir` the file stays outside `ToolContext::allowed_roots`, so
  `permits_read` is false and `edit.rs`'s `read_would_refuse_scope` returns the #895
  out-of-scope variant instead of the byte-pinned NOT_READ sentence. The assertions were then
  tightened to the exact byte-pinned strings (the #895 variant is still pinned by the unit test at
  `crates/jack-tools/src/edit.rs:915-936`).
- `read_ledger_780.rs`: `script()` now delegates to a `script_in(calls, read_dirs, write_dirs)`
  that passes `read_dirs` as `--add-dir` and `write_dirs` as `--add-write-dir`. The #680 arm
  (`a_read_of_a_file_the_session_created_licenses_an_edit`) passes ZERO read roots and only a
  write root, so its claim still holds: `--add-write-dir` feeds only the gate's `extra_roots` and
  never `ToolContext::allowed_roots`, so the read is still admitted by the created-path set alone
  and the edit still needs the ledger record.

## Verified

Jetson, `CARGO_TARGET_DIR=$HOME/Documents/jack-fleet-targets/target-jack574-merged`,
`TMPDIR=$HOME/Documents/tmp`, in `$HOME/Documents/jack-check/jack-574-merged`:

- `cargo test -p jack-cli --features tui --test invoke_tool`
  → `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.75s`
- `cargo test -p jack-cli --features tui --test read_ledger_780`
  → `test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.05s`
- `cargo test -p jack-cli --features tui --test write_scope_381` (the gate's own file)
  → `test result: ok. 9 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 2.17s`

## Generalised lesson

A surface that gains a permission gate retroactively invalidates every test that used it as a
convenient tool-invoker with a scratch path outside the workspace. Grant the root on the invocation
(`--add-write-dir`, plus `--add-dir` where the read scope matters) rather than weakening the gate,
and check whether the surface's new refusal can mask the refusal under test.
