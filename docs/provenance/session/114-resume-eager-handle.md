# Provenance — session — #114 the resume keeps its transcript handle open

A launch with NO transcript must not create one: a session exited without typing otherwise leaves a
0-byte `<id>.jsonl` for ever and the resume list fills with `(empty session)` rows (#896). A **resume
or fork of an existing transcript** is the other half and stays EAGER — the append handle is opened
at session open, so the session holds that fd for its whole life.

That asymmetry is what makes an in-place `/resume` switch possible: the switch releases the left
session's fd *and* its exclusive lock so the old session becomes openable elsewhere (#763), and a
handle that was never opened leaves nothing to release. gate141 asserts it positively — A's
`<id>.jsonl` is in the child's `/proc/<pid>/fd` before the switch and gone after it — so a tree that
opens nothing fails the precondition at `tui_pty.rs` "the child must have A's transcript OPEN before
the switch".

Observed on this tree: taking the lazy-only side turned `create`/`resume` into a single
`Mutex::new(None)` start, which reproduced that panic in 3.65 s (`G141_RC=101`). Restoring the
`path.is_file()` conditional puts the fd back and the gate passes. The store-level guard
`resume_opens_the_existing_transcript_at_open_time` (appends to the existing file rather than
replacing it) passes too, and gate141 then held for **5 consecutive runs** (2.9-5.8 s each) rather
than once — the eager open is on the same path the resume's first record appends
through, so it cannot truncate.

The store-level test is the cheap half: an empty handle would still WRITE correctly, so the only
observable difference is the release path — which is why the pty gate, not the unit test, is the one
that actually fails without the eager open.
