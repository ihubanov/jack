# Provenance — cli-tests — the flaky pair take their backend and their port from the test

**Jack's own design, established from Jack's own code and two CI reds.** The reference source is
not consulted.

Both tests failed once and passed on a re-run of the same sha, which is the signature of a
dependency on something the test does not own. Neither was a product bug: each asserted a real
property through a fixture whose *premise* was decided elsewhere.

**1. `dynmem::tests::the_sweep_embeds_rows_whose_text_is_on_disk` (panicked at `dynmem.rs:3472`,
"the fixture must exercise a seek+read, not a resident string").** The test wants `ChunkText::OnDisk`
and seeds through `seed`, which resolves `Backend::from_env()`. `OnDisk` is a locator into
`chunks.jsonl`: `add_chunk` writes one only on the flat arm — the sqlite arm stores
`ChunkText::Rowid` instead, because the text goes into an `index.sqlite` row and there is no byte
range to point at. `Backend::from_config` defaults everything unrecognised to `Sqlite`, so on the
default backend the premise is simply false. Read through the environment, it depended on a
process-global, and a sibling test mutating the env could flip it under `cargo test --all`. The
sibling `seed_on` exists for exactly this ("a case whose premise is about ONE store's own file") and
the test now pins `Backend::Jsonl` with it.

**2. `tests/node_reattach_733.rs a_foreign_node_answering_on_the_old_port_is_never_re_attached`
(panicked in `wait_for`).** The arm starts node A on `127.0.0.1:0`, drops it, then has a foreign
node rebind the *same* address — that is the whole point of the test. The port therefore comes from
the kernel's ephemeral pool, which every other client on the box draws from too, and nothing entreated
a stranger from taking it in the gap between the drop and the re-bind. Ports now come from
`own_port()`, below `ip_local_port_range`, so the test's ports and ephemeral ports are disjoint by
construction; a shared `AtomicU16` cursor hands them out so parallel arms of the same binary cannot
collide with each other either (a plain scan from a common base would). The stub's bind also retries
for 20 s and prints to stderr: stderr was `/dev/null`, so a failed bind killed the node silently and
the harness saw only that the address file never appeared, 30 s later, with no cause recorded.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **A test whose premise is one backend's own file states that backend** rather than reading the process environment. | `add_chunk`'s arms: the `Some(db)`/rowid arm vs the `None`/`write_row` arm, and `Backend::from_config` defaulting to `Sqlite` | — | `the_sweep_embeds_rows_whose_text_is_on_disk` |
| 2026-12-15 | **A test that must rebind a fixed address takes its port below the ephemeral range, through a shared cursor**, so neither a stranger's ephemeral listener nor a sibling test can collide; the stub waits out a taken port and names it on stderr rather than dying silently. | the reported flake, and `STAND_IN_NODE`'s former bare `s.bind` with `stderr(Stdio::null())` in `start_node_mode` | — | `a_foreign_node_answering_on_the_old_port_is_never_re_attached` |
