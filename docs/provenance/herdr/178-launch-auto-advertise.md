# #178 — the launch half: a session advertises itself

**What was missing.** The merged envelope (`!664`, `fbbb9593`) gave Jack the registration
*envelope* and a *reachable verb* (`jack herdr register`, hidden): given `--pane`/`$HERDR_PANE_ID`,
`--sock` and `--bin`/`$HERDR_BIN_PATH`, it renders ONE `pane report-metadata` call carrying all
eight tokens and refreshes it. Nothing in the binary called it — a wrapper had to. So Jack did not
advertise itself on launch, and site 1 of 6 was not done.

**What this cut adds** (`crates/jack-cli/src/herdr_launch.rs`, wired at `main.rs::run` once the
session plan resolves):

1. Inside a herdr pane (`$HERDR_PANE_ID` non-empty, `$HERDR_BIN_PATH` set), bind the producer: an
   `AF_UNIX` `SOCK_STREAM` socket, mode `0600`, at `$XDG_RUNTIME_DIR/jack-herdr-<pid>.sock`
   (else the temp dir). The path is producer-internal (`pane-protocol.md` §11); consumers read only
   the absolute `stream_sock` token.
2. Advertise with ONE call — scheme A (`stream_proto`/`stream_sock`/`stream_fmt`/`stream_session`)
   and scheme B (`attr_fmt`/`pane_tui`/`pane_session`/`stream_build`) — through
   `Registrar::refresh_once`, the same code path the verb uses.
3. Refresh at `DEFAULT_REFRESH_SECS` (45 s) under `DEFAULT_TTL_MS` (120 s); every refresh first
   re-checks the pane exists (`pane-protocol.md:54-55`), which `refresh_once` does before any
   report. A gone pane or an unrunnable herdr ends the loop; the TTL expires the advertisement.

**Never fatal.** Absent env, an unbindable socket, or a refused envelope leaves the session
running exactly as it would outside herdr. The socket is removed when the handle drops.

**A refused advertisement is named, not silent.** `launch` used to collapse bind refusal, herdr
refusal and pane-gone into `None`, which made a launch that was *supposed* to advertise
indistinguishable in the artifact record from one that quietly succeeded. Each is now a `Failure`
variant (`NoPane`, `NoBin`, `Bind`, `Advertise`, `PaneGone`) written to stderr as one line,
`jack: herdr: <why>; not advertising this pane`. The silent path is preserved exactly for a plain
launch — neither variable set means herdr is not in play, and the reference contract on stderr is
byte-exact.

**The announcement itself is now tested, not just asserted.** The decision was split from the
environment read (`attach_with(pane, bin, session, sock)`), so the arms are driven without
`std::env::set_var` (process-global, racy under the parallel harness). The line is produced by
`announce(&Failure)` and written at ONE `eprint!` site, so "one line" is one call: the test asserts
the exact byte string including the trailing newline, that it has no embedded newline, for `NoBin`,
`NoPane`, `PaneGone` and `Bind`; and that pane-without-bin is `Err(NoBin)`, bin-without-pane is
`Err(NoPane)`, and neither variable is silent. Scope: this witnesses the bytes handed to stderr, not
an fd capture — in-process stderr cannot be captured without a subprocess, and the single print site
is what makes the byte string the whole announcement.

**Measured here:** unit tests with a fake herdr — one `pane get` → one `report-metadata` per
refresh; the single report argv carries 8 `--token` pairs incl. both schemes; the advertised
`stream_sock` is the socket this session bound; a gone pane yields `PaneGone`, advertises nothing
and removes the socket; a socket path already in use yields `Bind`, refuses **before** herdr is
executed, and leaves the pre-existing file untouched; dropping the handle removes the socket.

**NOT measured (this cut):** the round-trip witness against **real herdr 0.8.2** — one `pane get`
showing scheme-B keys AND `stream_proto`/`stream_sock`/`stream_fmt` in the SAME token object, on a
CI-built artifact. The fake-herdr log is not that witness. The witness must be taken on the artifact
built from THIS cut: `fbbb9593` cannot self-advertise by construction.

**Out of scope (unchanged):** the herdr-web files (`bridge.ts:635`, `send-queue.ts:198`,
`app.js:1256`, `fleet.ts:124`), the `queue-operation` parse gap, and merge-vs-replace behaviour.
A green registration is not "#178 done".
