# Provenance — core / #722 hook-deny log class and hook name

Observation-backed provenance for #722 item 4: the `--debug` `tool-call` line must carry the
hook-deny failure **class** and the **name of the hook** that refused, so a watcher can count
denies and tell one guard from another from the log alone. The behaviour is **Jack's own loop and
debug sink**, observed by driving one real turn through the dispatch seam; **no reference source was
read**.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | A `PreToolUse` hook deny leaves `failure=hook-deny:<hook name>` on the `tool-call` line. The name is the guard script's basename (`no-local-build.sh`), taken from the hook's own `command` by `jack_hooks::hook_name` — bounded and log-safe, never the whole command line. A call refused by a hook is still an `outcome=error` row, and the model-visible `tool_result` still carries the guard's own reason. The retired constant-word spelling `failure=hook-blocked` must not appear | GREEN on the fixed tree, Jetson `jetson-agx-orin`: `cargo test -p jack-core --test hook_deny_722` → `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s`, exit `0`; the witness line printed to fd 2 was `tool-call name=Bash call_id=call-deny-722 outcome=error duration_ms=12 agent=main failure=hook-deny:no-local-build.sh command=cargo build`. `cargo fmt --all -- --check` on the fixed tree printed no diff hunks, exit `0` | `docs/spec/hooks/hook-events.md` §2.2 (refused before execution) | `crates/jack-core/tests/hook_deny_722.rs` (`a_pre_tool_use_deny_logs_the_deny_class_and_the_hook_name`) |
