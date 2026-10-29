# Provenance — sage — #227 install the embed stand-in inside a short-lived child

`crates/jack-sage/src/embed_server.rs::fake_server` wrote the `fake-llama-server` stand-in to its
final path in place and chmod'd it there. That leaves the inode at `path` open for writing while
the test binary's other threads fork; the forked child inherits that write fd, and its `execve` of
the same path fails with ETXTBSY — so no tier ran at all. This row records the harness fix, not a
product behavior change.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-29 | **The embed stand-in is installed by a short-lived `sh` child (staging file, `chmod 0755`, `mv -f` onto the destination), never by writing the destination in place.** Job **121158** (`test`, pipeline **7399**, ref `main` @ `c2d09542`, terminal `failed`, `script_failure`) prints `thread 'embed_server::tests::gpu_failure_falls_back_to_cpu_and_reaps_the_loser' (14555) panicked at crates/jack-sage/src/embed_server.rs:542:33:` followed by `CPU tier should have won: no local embedding tier answered a 1536-dim probe (gpu: could not start /tmp/jack-227-fallback-14550-1793244823465906169/fake-llama-server (gpu tier): Text file busy (os error 26); cpu: could not start …/fake-llama-server (cpu tier): Text file busy (os error 26))`. Both tiers failing with errno 26 in the same test means neither was ever executed. The installer now mirrors `crates/jack-cli/tests/common/mod.rs::write_executable`, which measured the same race and records why rename alone is insufficient (the rename installs the staging inode, so a write fd held by the installing process poisons the exec anyway). `fake_server`'s signature is unchanged and both arms still spawn a real child; no assertion was deleted, relaxed, or cfg-gated. | Read `/jobs/121158/trace` and quoted the failing test name, panic site and both errno-26 tier lines verbatim; the fix's own `test` row on this MR is the post-fix measure — **until that row is terminal the fix is UNMEASURED**. | — (harness, no spec page) | `crates/jack-sage/src/embed_server.rs` |
