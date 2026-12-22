# Provenance — peer — #795: the #775 clippy RED, and why both hits were real

**Observation (2026-12-22, public `clippy` job, run 51029060009).** Head `33d046ef2`
("Relates to #775: release the sender's EOF as soon as it half-closes") failed `clippy` with two
`-D warnings` errors in one file, `crates/jack-peer/src/inbox.rs`:

1. `inbox.rs:26` — `error: unused import: std::time::Duration`;
2. `inbox.rs:438` — `error: this can be std::io::Error::other(_)`.

Both are ordinary lint hits on the same commit, not a flaky or environment-bound failure: the job
compiles with `--workspace --all-targets`, so the lib is linted in the default set.

**Why each was real, checked on the tree rather than assumed.**

The import really was dead. Every `Duration` use in the file is written fully qualified
(`std::time::Duration::from_secs` / `from_millis` — const, `pump`, and the test arms), so the bare
`use` bound nothing. The two hit sites are separate: `Duration` was imported for the
`recv_timeout`/`set_read_timeout` work but never taken into scope, and an unused import is a
`-D warnings` failure under this gate.

`ErrorKind::Other` is the pre-1.74 spelling of `io::Error::other(..)`, whose whole body is an
`io::Error::new(ErrorKind::Other, ..)` anyway. The call site is the `reader_side.join()` arm of the
reader scope: a panicked peer read thread becomes the connect error. `io::Error::other(<str>)`
spells the same value and is what the lint asks for.

**Fix shape.** Drop the unused `use std::time::Duration;` and collapse the join arm to
`Err(io::Error::other("the peer read thread panicked"))`. Behaviour is unchanged — the same error
kind, the same message, only the constructor — so no test moves with it.

**How it is checked.** `rustfmt --edition 2021 --check` on the touched file and
`cargo clippy -p jack-peer --all-targets -- -D warnings` on the Jetson, then the public `clippy`
job at the pushed head. The Jetson run is the proof the two hits are gone; the public job is the
proof the gate agrees.
