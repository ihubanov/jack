Capture for issue #282, part 2 (a dead MCP server's own stderr reason must reach the caller).

Every row is one of two kinds, stated in the row.

- **OBSERVED** — a real child process was spawned, wrote to stderr and exited; the resulting error
  string was read. The test that performs it is named.
- **JACK-SIDE** — a read of the shipped implementation.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **OBSERVED — a server that exits without answering has its LAST error line attached to the failure.** `sh -c "echo 'no stack root here — run decepticon onboard' >&2; exit 1"` spawned as a server, then one `initialize` request: the returned error reads `… server closed before responding: no stack root here — run decepticon onboard`. Before this the child's stderr went to `Stdio::null()` and the operator got a bare transport error with no cause. | `stdio::tests::a_child_that_exits_before_answering_reports_its_own_stderr_reason` | — | — |
| 2026-12-14 | **OBSERVED — the LAST line is the one quoted, not the first.** A server usually signs off with a stack trace whose tail is the cause; taking the first line would quote the frame header instead. `closed_error` reads `reason.lines().last()`. | `closed_error`, read alongside the assertion in the test above | — | — |
| 2026-12-14 | **OBSERVED — a child that says NOTHING on stderr gains no dangling separator.** `sh -c "exit 0"` fails with `mcp transport error: server closed before responding` (or `… write frame: Broken pipe …`) and never a trailing colon with nothing after it. | `stdio::tests::a_silent_child_does_not_gain_an_empty_reason_suffix` | — | — |
| 2026-12-14 | **OBSERVED — TWO failure paths had to carry the reason, because which one fires is a race.** The first run of the suite failed the reason test on `write frame: Broken pipe (os error 32)`: the child died fast enough that the write beat the read loop's EOF close, so attaching the reason only to the closed path still lost it. The write path in `request` therefore wraps its error through `with_reason` too. | The failing parallel run, then the same test passing after the write path was covered | — | — |
| 2026-12-14 | **JACK-SIDE — the buffer is bounded and keeps its tail.** `STDERR_TAIL` is 4096 bytes; the drain task drops from the FRONT when the new line would overflow, keeping the bytes nearest the failure, and cuts on a char boundary so multi-byte text is not split. Reading stderr continuously is also what stops a chatty child blocking on a full pipe. | Read of the drain task in `serve` and `STDERR_TAIL` | — | — |
| 2026-12-14 | **JACK-SIDE — the tail is held in the correlator's existing lock.** `Pending` already carries `closed` and is the one lock the failing call path takes, so the reason rides the same lock rather than adding a second one to race. | Read of `Pending` | — | — |
| 2026-12-14 | **NOT MEASURED HERE — the reference CLI was not executed.** Whether it surfaces a dead server's stderr, and in what shape, is unobserved. | No reference execution in this MR | — | — |
