# Provenance — perm / `WatchOutput`'s `source: "file"` target is scanned by the untrusted-origin guard (#569)

**Jack's own design, not a reference observation.** The observation is the guard's own test
suite on the Jetson and the source tree; the fix has no reference counterpart.

## The observation

Issue #569 was filed by the security lane while reviewing #545: the untrusted-origin guard's
`request_path_tokens` (`crates/jack-perm/src/peer_origin.rs`) originally read `file_path` /
`path` / `notebook_path` / `directory` / `cwd`, `command` / `cmd`, `pattern` / `glob`, `url`,
and not `target`. `WatchOutput` carries its log path or command in `target`, so the issue named
the missing pairing as the `source: "command"` shape (shell line) and the `source: "file"` shape
(plain path).

The guard fix is already on `origin/main`: `request_path_tokens` reads `target` for
`WatchOutput`/`watch_output` regardless of `source` (the `target` arm in
`crates/jack-perm/src/peer_origin.rs`), so a `file` target landing outside the workspace is
refused under the peer origin. What was missing was a test row pinning the `source: "file"` +
`TurnOrigin::UntrustedPeer` pairing. This fragment records that observation; the PR is
test-only and touches no production code.

## The row

`watch_output_file_source_target_is_scanned_by_the_untrusted_origin_guard` in
`crates/jack-perm/src/peer_origin.rs` (immediately after
`every_tool_that_hands_a_string_to_a_shell_gets_the_allowlist_and_no_exemption`):

- **Refusal row**: `WatchOutput {"action":"arm","source":"file","target":"/home/u/canary.txt","goal":"x","description":"x"}`
  under `TurnOrigin::UntrustedPeer` — asserts the refusal starts with
  `UNTRUSTED_ORIGIN_REFUSAL_PREFIX` and contains `"outside the workspace"`.
- **Control**: `WatchOutput {"action":"arm","goal":"the suite finishes","source":"command","target":"cargo test --lib"}`
  in the same untrusted turn — `refusal(...) == None`, so the refusal row is load-bearing.

## Measured

On the Jetson (`jetson-agx-orin`, aarch64), worktree `/home/sniffski/Documents/tmp/jack569-peer-origin-row`,
through `~/Documents/tmp/one-at-a-time`, `CARGO_TARGET_DIR=/home/sniffski/Documents/jack-fleet-targets/target-jack569`:

```
cargo test -p jack-perm --lib -- peer_origin
```

`test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **`WatchOutput`'s `source: "file"` target is scanned by the untrusted-origin guard (#569, test-only pin).** `request_path_tokens` reads `target` for `WatchOutput`/`watch_output` regardless of `source`, so a `source: "file"` target pointing outside the workspace is refused under `TurnOrigin::UntrustedPeer`; a `source: "command"` target naming nothing recalled and staying in-workspace remains allowed. | Jetson (`jetson-agx-orin`), worktree `jack569-peer-origin-row` at commit `b73c847a5`: `cargo test -p jack-perm --lib -- peer_origin` → `test result: ok. 27 passed; 0 failed; 0 ignored; 0 measured; 135 filtered out`, with `peer_origin::tests::watch_output_file_source_target_is_scanned_by_the_untrusted_origin_guard ... ok`. | `docs/spec/perm/permission-model.md` §3 | `watch_output_file_source_target_is_scanned_by_the_untrusted_origin_guard` in `crates/jack-perm/src/peer_origin.rs` |
