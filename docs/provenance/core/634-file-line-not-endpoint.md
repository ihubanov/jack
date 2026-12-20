# Provenance — core — #634 a `file:line` citation is a source location, not a served endpoint

**The observation.** `stop-gate: axis=A decision=block score=0.00 reason=(A) verification (#600): the
task names this served endpoint — isolated.py:1354 — and the run never exercised it.` A BB84
research lane's code-review task cited a docstring line in an in-process helper; nothing in that
package serves HTTP, and the lane had to send a NOTE to clear the gate.

`extract_endpoints` (`crates/jack-core/src/verify.rs`) scanned every `:` followed by digits and took
the `[a-z0-9.-]` run before the colon as the host, so `isolated.py:1354` became endpoint
`isolated.py` on port 1354 (above `MIN_ENDPOINT_PORT`).

**The change.** A host whose last dotted label is a known source-file extension is a file
reference, never a host, unless the host came from an explicit `http(s)://` scheme
(`is_source_file_name`, `extract_endpoints`). RED rows: `isolated.py:1354`,
`crates/jack-core/src/verify.rs:807`, `crates/jack-core/src/verify.rs:1354` and `foo.ts:42` yield
no endpoint; `localhost:8080`, `http://127.0.0.1:3000/` and `api.example.com:8443` still do.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | a `file.ext:LINE` citation in a task statement yields no endpoint criterion; a real `host:port` (loopback, IP, or dotted name whose last label is not a source extension, or any host behind `http(s)://`) still does | GREEN on `jetson-agx-orin` via `one-at-a-time` (`cargo test -p jack-core --lib -- verify::tests` → `test result: ok. 165 passed; 0 failed; 0 ignored; 0 measured; 1828 filtered out`, `GREEN_RC=0`); RED on the same tree with the `is_source_file_name` guard removed (`cargo test -p jack-core --lib -- verify::tests::a_file_line_citation_is_never_read_as_a_served_endpoint` → `test result: FAILED. 0 passed; 1 failed; 1992 filtered out`, `RED_RC=101`, panicked at `crates/jack-core/src/verify.rs:7232:13`: `"review isolated.py:1354 and report the bug" must yield no endpoint, got [Endpoint { host: "isolated.py", port: 1354, named: "isolated.py:1354" }]`); `rustfmt --edition 2021 --check crates/jack-core/src/verify.rs` → `FMT_RC=0`; `cargo clippy -p jack-core --all-targets -- -D warnings` → `CLIPPY_RC=0` | — | `crates/jack-core/src/verify.rs` (`a_file_line_citation_is_never_read_as_a_served_endpoint`) |
