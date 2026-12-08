# Provenance — herdr

Observation-backed provenance for the **herdr** area (spec: `docs/spec/herdr/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | `herdr-agent-stream/1` discovery = herdr pane metadata tokens (`stream_proto=1`,`stream_sock=<AF_UNIX path>`,`stream_fmt=stream-json`,`stream_session?`, TTL); no pane advertises it in this env (a claude pane carries an unrelated `{attr_fmt,pane_session,pane_tui,stream_build}` scheme) | herdr-web `docs/PROTOCOL.md` (prose spec) + `herdr pane list` on live herdr 0.8.2 | `docs/spec/herdr/pane-protocol.md` §2 | `herdr/pane-metadata.json` |
| 2026-10-04 | Transport = AF_UNIX SOCK_STREAM, newline-delimited JSON both ways, socket mode 0600, one connection = one subscriber, many allowed | captured socket mode + reference client hygiene check (`socket=true symlink=false uid=true mode=600`) | §3 | `herdr/handshake.log` |
| 2026-10-04 | Frame set: client `hello`(from_seq)/`say`/`ping`/`interrupt`/`permission_reply`/`question_reply`; agent `ready`(high-water seq)/`frame`(seq'd SDKMessage)/`participants`/`error`/`bye` + `permission_request`/`*_resolved`,`question_request`/`*_resolved` | real frames captured from herdr-web's reference mock-agent (frame lifecycle + HITL) | §4,§5,§7 | `herdr/agent-stream-frames.log`, `herdr/agent-stream-hitl.log` |
| 2026-10-04 | `seq` monotonic+gapless; `ready.seq` is a HIGH-WATER mark (not a frame position); `from_seq=0` replays all held frames, `from_seq=N` replays `seq>N` | two clients (from_seq 0 vs 6) + reference client conformance (`8 ok, 2 skip`) | §6 | `herdr/agent-stream-hitl.log`, `herdr/handshake.log` |
| 2026-10-04 | Reference PRODUCER not reproduced: a claude-local run with `HERDR_ENV=1 HERDR_PANE_ID=… XDG_RUNTIME_DIR=…` created no `herdr-agent-stream` socket and advertised nothing | ran the reference under HERDR env; checked the socket dir | §9 | `herdr/pane-metadata.json` |
| 2026-10-04 | Live HTTP transport (#27): `ReqwestTransport` implements `Transport::send` over `reqwest`+`rustls` (feature `live-transport`), streaming the SSE body to the #26 decoder; base URL from `ANTHROPIC_BASE_URL` — **transport, no reference behavior** | Transport, not observed — graded by an in-process mock HTTP server (real TCP `127.0.0.1` round-trip) through the adapter + `TurnAssembler`, plus a non-2xx setup-error case; the wire it speaks is #26/§8. (reqwest's tree needs rustc ≥1.88; the feature is off by default so the fleet's 1.87 default builds are unaffected; CI job `feature-live-transport` builds it on 1.98) | — | — |

# #178 — the fake herdr is installed through a child, not written in place

**The observation.** Post-merge main pipeline `6157` at `2b1a41f0`, job `83893` (`test`):
`registration::tests::a_refresh_is_one_report_call_after_the_pane_check` panicked with
`Herdr("cannot run /tmp/jack-herdr-reg-.../herdr: Text file busy (os error 26)")` — 24 passed,
1 failed, and `conformance`/`tui-parity` were then skipped, so that main push had no conformance
measurement. `git diff fe5e84aa 2b1a41f0 -- crates/jack-herdr/` is empty: the code is unchanged,
so this is a latent flake the merge's pipeline caught, not a regression from it.

**Mechanism.** `crates/jack-herdr/src/registration.rs:451-454 @ 2b1a41f0` created the fake binary
in place — `File::create` → `write_all` → `drop` → `chmod 0755` — and the test then exec'd that
path. `cargo test` runs the file's tests on parallel threads; a sibling `fork()` landing in the
open-writer window copies the write fd, and the kernel's `execve` ETXTBSY check (`i_writecount`)
sees that live writer in the child even after this process dropped its handle.

**Why the obvious fix is not enough.** A staging inode plus `rename` alone does not close the
window: the rename makes the staging inode the executable, so a write fd still open on staging is
a write fd on the executable. This was measured in job `73289`, and is the stated reason
`crates/jack-cli/tests/sage_wipe_empties.rs::write_executable` (`:150-193 @ 2b1a41f0`) writes and
chmods inside a **short-lived child** that `mv`s the staging inode onto the target and exits
before returning.

**What this cut does.** `fake_herdr` installs the script the same way: one `sh -c` child does
`printf '%s' "$2" > "$1"; chmod 0755 "$1"; mv -f "$1" "$3"` with the staging path, the script
body and the target as positional arguments (never interpolated), and the child exits before the
function returns. The installing process therefore never holds a write fd for the installed inode,
so there is nothing for a sibling fork to copy. The now-unused `Write` and `PermissionsExt`
imports are dropped with it.

**Why the fix is measured, not merely asserted.** A green suite would also be green on a kernel or
filesystem that never reports `ETXTBSY`, so the fix alone can pass vacuously. The new control
`a_write_handle_on_the_herdr_binary_fails_the_spawn_with_executable_file_busy` holds a write
handle on the installed fake herdr's own inode — the exact state an in-place install leaves — and
spawns it. It asserts `raw_os_error() == Some(26)` and `ErrorKind::ExecutableFileBusy` on the raw
spawn, then `Error::Herdr` carrying `Text file busy (os error 26)` from
`Registrar::pane_exists`, which proves a spawn failure is *named* rather than folded into
`Ok(false)` ("pane gone"). This is the planted shape of
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` in
`crates/jack-cli/tests/sage_wipe_empties.rs` (`:699 @ 2b1a41f0`).

That reference control's post-`drop` tail ("the very next exec succeeds") is deliberately not
copied: it is deterministic only behind that file's `FORK_EXEC` mutex, which serializes every
fork against the open-writer window. This module has no such seam — the production forks are
inside `pane_exists` and `report_once` — so a tail here would race sibling test forks and could
flake the way jobs `76722`/`76724` measured. Only the planted direction, which is deterministic
while the handle is open, is ported; the two 200-attempt concurrent-spawn controls in the
reference are not ported for the same reason (they are probabilistic and would need that lock to
close their vacuity hazards).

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

| 2026-10-23 | **Pane registration envelope (Jack side, #178 site 1 of 6).** One refresh = **one** `pane report-metadata` call carrying the merged scheme-A + scheme-B token map. Basis is the operation's signature, `pane.report_metadata { pane_id, source, tokens: {…}, ttl_ms }` — one operation, one `tokens` map — not an inference from the scheme taxonomy. The two schemes are disjoint key sets in a shared namespace: `:45-46` "must not be conflated" constrains how a consumer *interprets* a key, not whether the producer may co-emit them | spec read at `5c83d5a` (the architect's verify rev; ranges byte-identical at `3d5ba138`, the branch base) — `docs/spec/herdr/pane-registration.md:22`, `:45-46`; implementation `crates/jack-herdr/src/registration.rs` | `pane-registration.md:22`, `:45-46` | — |
| 2026-10-23 | **Scheme A is advertised only with an existing, non-symlink socket.** `stream_proto`/`stream_sock`/`stream_fmt` (+ optional `stream_session`) are emitted only when the caller supplies a path that is an existing `AF_UNIX` socket and is not a symlink (checked with `symlink_metadata`, so a symlink to a real socket is refused rather than advertised); the token is the contract, so such a path is refused before any call rather than sending herdr-web into a failed connect. This mirrors two of the client's three `lstat` conditions (`pane-protocol.md:238-239`); ownership by the client's uid is not checked. Existence only — liveness is not probed. With no stream, the envelope is exactly the observed CLI's scheme-B set `{attr_fmt=json1, pane_tui=1, pane_session, stream_build}` | spec read (`pane-protocol.md:37-51`, `:238-239`, `:241-242`; `pane-registration.md:32-37`); unit tests `jack-herdr/src/registration.rs` (both-schemes map, one-call argv, non-socket-path refusal, symlink-to-socket refusal with a positive control) | `pane-protocol.md:46-51`, `:238-239`, `:241-242` | — |
| 2026-10-23 | **Required-ness is not overstated.** Only the four stream keys carry a Required column (`stream_proto`/`stream_sock`/`stream_fmt` = yes, `stream_session` = no); the four scheme-B keys have no Required column at all. Three required, one optional, four unstated — the code documents no claim beyond that. `attr_fmt`'s observed partner is **`pane_session`** (`:64` value enumeration, `:66` precedence row `stream_session ?? pane_session`), never `stream_session` | spec read at `5c83d5a`: `pane-protocol.md:46-51`, `pane-registration.md:64`, `:66` | `pane-protocol.md:46-51`; `pane-registration.md:64`, `:66` | — |
| 2026-10-23 | **The merged witness is architect-set acceptance, not a spec clause.** The doc never states that both sets appear in one `pane get` token object (`git grep` over `docs/spec/` finds no "merged token"/"one call"/"both schemes"). "Both schemes visible in one token object" is the acceptance criterion the architect set; `:22` supports the single-call shape, `:45-46` constrains the reading. Merge-vs-replace on a repeat `report_metadata` stays **unmeasured** (no probe) and does not gate the one-call design, which is correct under either semantics | `git grep` over `docs/spec/` at `5c83d5a`; architect ruling quoted in the MR body | `pane-registration.md:22`, `:45-46` | — |
| 2026-10-23 | **Refresh cadence + pane re-check.** TTL is the liveness signal (≤86 400 000 ms; ~45 s refresh suggested; no unregister step) and an agent must re-check the pane still exists on each refresh. Every refresh therefore runs `pane get <id>` first and stops when the pane cannot be confirmed; the single `report-metadata` call follows. A kill leaves expiry to tear the advertisement down, per the spec | spec read (`pane-protocol.md:53-55`); unit test drives a fake herdr and asserts the call sequence `pane get` → `pane report-metadata` per refresh (never two report calls) | `pane-protocol.md:53-55` | — |
| 2026-10-23 | **The socket guard's order is absolute → UTF-8 → `lstat`, and a spawn failure is not a gone pane.** `stream_sock` is a token *string*, so a non-UTF-8 path is refused by its own variant (`SocketNotUtf8`) before the stat; otherwise the lossy rendering in `tokens()` would advertise a maimed path. The UTF-8 check is producer-side and not one of the client's three `lstat` conditions. Separately, a `herdr` binary that cannot be spawned is `Error::Herdr` ("cannot run …", exit non-zero), never `Outcome::PaneGone` — folding a broken install into "pane gone" would stop the refresh silently — while a non-zero `pane get` exit remains `PaneGone` | unit tests `jack-herdr/src/registration.rs` (the non-UTF-8 path is never created, so only the *variant* proves the check precedes the stat; a nonexistent binary asserts `Herdr`; the fake-herdr alive-marker test is the `PaneGone` control) | `pane-protocol.md:54-55`, `:238-239`, `:241-242` | — |

| 2026-10-24 | **A spawn failure is its own class (#299).** `Error::Spawn` names a `herdr` binary that could not be *spawned* — missing or non-executable, or `ETXTBSY` from a write handle on its inode; `Error::Herdr` now names only a herdr that RAN and failed (non-zero exit, stderr carried). Both `pane_exists` and `report_once` map `.output()` spawn failures to `Spawn`, and the CLI maps `Spawn` → `Failure::Spawn` in an exhaustive match with no catch-all arm while every other variant stays `Failure::Advertise`, so a launch red names its class instead of rendering a broken install as a refusal and a future spawn-class variant must decide its class rather than falling through. The rendered line is byte-identical to before (`herdr: cannot run …`) because the two variants share one `Display` arm; only the *variant* changes. This supersedes the variant name in the 2026-10-23 socket-guard row — the behavior it states (a spawn failure is never `Outcome::PaneGone`) is unchanged | `crates/jack-herdr/src/registration.rs` `an_unrunnable_herdr_is_an_error_not_a_gone_pane` (missing binary asserts `Error::Spawn`, not `Herdr`) and `a_write_handle_on_the_herdr_binary_fails_the_spawn_with_executable_file_busy` (the ETXTBSY control asserts `Error::Spawn` carrying `Text file busy (os error 26)`); `crates/jack-cli/src/herdr_launch.rs` `an_unrunnable_herdr_is_a_spawn_failure_not_an_advertisement_refusal` (an unrunnable binary yields `Failure::Spawn`, not `Advertise`, and leaves no socket), plus the one-line announcement table which now covers `Spawn` and `Advertise` | `pane-protocol.md:54-55` | — |

# #350 — the launch advertises a herdr stream that nothing can publish to

**The observation, and the rev it was made at.** The herdr launch path binds a producer socket
and advertises it with the three required `stream_*` tokens, but no code ever publishes a frame on
that producer. A client therefore follows the protocol exactly as `docs/spec/herdr/pane-protocol.md`
§2/§6 describe it — connect, `hello`, receive `ready` — and then waits forever for a `frame` that is
never sent. Read at **`main = 4e903b89`**. The four files involved are byte-identical to `e6137ee6`
(`git rev-parse <rev>:<path>` agrees at both revs), and the blob ids are recorded here because they,
not the line numbers, are the durable anchor:

| path | blob |
|---|---|
| `crates/jack-cli/src/herdr_launch.rs` | `ba8d8266` |
| `crates/jack-cli/src/main.rs` | `d8c853ce` |
| `crates/jack-herdr/src/server.rs` | `e3780d0f` |
| `crates/jack-tui/src/herdr.rs` | `57cb8b21` |

## The launch sequence, as observed in the tree

1. `main.rs:1465 @ 4e903b89` calls `herdr_launch::attach(&plan.id)` and holds the result in
   `let _herdr = …` for the life of the run — so the `Advertisement` (and the bound socket) really
   does live for the session; it is not dropped early.
2. `herdr_launch.rs:136` binds the producer with `Server::bind(&sock, "jack", session)`; `:141`
   sets `registration.stream = Some(StreamAdvert { sock, session })`; `:150` does the first
   `registrar.refresh_once()` synchronously. The registrar only accepts an advertisement whose
   socket is listening (`HerdrError::SocketNotListening`, matched at `:167`), so a successful
   launch has a live `AF_UNIX` listener.
3. **The signal that advertises readiness is `AgentFrame::Ready`, written at
   `crates/jack-herdr/src/server.rs:210 @ 4e903b89`**, on the connection thread: `serve_connection`
   subscribes at `:198`, snapshots the high-water mark at `:201-207`, and then writes
   `producer.ready(high_water, from_seq.is_some())`. `ready` carries the **high-water mark**, which
   is **0 on a fresh launch** — that is not a constant `0`: on a catch-up connection
   (`from_seq.is_some()`) it is non-zero by §6. On this path it is 0, and it stays 0.

## What never arrives

Nothing calls `Producer::publish` on the producer the launch advertises.

- `Server` owns the `Producer` (`server.rs:124-128`) and exposes it at `server.rs:154` — but every
  `.producer()` call site in the tree is inside a **test module**: `server.rs:276`, `:319`, `:351`
  and `crates/jack-tui/src/herdr.rs:121`.
- `HerdrPublisher`, the `UiEvent` → `stream-json` → `frame` bridge, is re-exported at
  `crates/jack-tui/src/lib.rs:62` and **constructed nowhere outside its own test**. Its own module
  doc says so: the CLI's herdr launch and client→agent frames are "*follow-ups*"
  (`jack-tui/src/herdr.rs:16-18`).
- `Advertisement` (`herdr_launch.rs:30-33`) exposes no accessor at all: `_server` is private, so no
  caller can reach the producer to feed it even if it wanted to.
- jack-cli contains no bridge: the only herdr code there is the `jack herdr register` verb.

Client-side, the result is exactly the reported symptom — `hello` → `ready` (high-water mark 0 on
this path) → the `for frame in rx` loop at `server.rs:221` blocks for the session's lifetime.

## The arms: one is spec-mandated, the other needs an operator ruling

The issue offers two arms as if they were symmetric. They are not, and only one is a lane choice.

- **The one allowed arm: publish.** Serving is Jack's own obligation, stated as such in the spec —
  `docs/spec/herdr/pane-protocol.md` **§1 `:21-25`**: "*Jack must **serve** it (a crown jewel,
  plan §3/§7-M6) for herdr-web to render a Jack pane*"; and **§2 `:46-50`** makes
  `stream_proto`/`stream_sock`/`stream_fmt` each **Required: yes**. So a Jack pane that advertises
  the three tokens has promised a stream it must feed. The authority here is the spec page, not
  `herdr_launch.rs:254` — a test is evidence about what the code currently does, never about what
  the product must do.
- **The other arm: withdraw the mandate.** "Do not advertise the stream" is therefore **not a lane
  choice**. It is small in code (it flips
  `a_launch_binds_a_producer_and_advertises_both_schemes_in_one_call`, `herdr_launch.rs:254`,
  which asserts one `pane report-metadata` carrying all **eight** tokens and `sock.exists()`), but
  taking it means withdrawing the §1 obligation and rewriting §2. That is **AWAITING OPERATOR**.

**The design constraint that makes "publish" non-trivial — the datum a future implementer will trip
on.** `main.rs:1465 @ 4e903b89` (`let _herdr = herdr_launch::attach(&plan.id);`) sits **before**
both the `stream-json`/held branch (`:1468`) and the interactive path. The advertisement therefore
exists in *every* session mode, including modes that have no `UiEvent` stream to bridge at all. That
is why the bridge cannot live at the UI seam the way `HerdrPublisher` does: it has to sit at the
**message/turn boundary**, which is a different seam and a cross-crate change (the bridge is in
`jack-tui` behind the `herdr` feature; the launch is in `jack-cli`).

**Why no page is written yet, stated explicitly rather than left implied:** the protocol itself is
already pinned — §1 the mandate, §2 the three required tokens, §6 `ready`-then-`frame`, §9 the
observed CLI's declared non-implementation. What is missing is not a *description* of the protocol
but the **bridge decision at the message/turn boundary** described above. A page written before it
would describe a seam that does not exist yet. The code fix belongs to the owning lane; this
fragment records the measured state it must start from.

**The gate lesson.** The existing test asserts the readiness advertisement by **presence** —
`sock.exists()`, `report.contains("stream_sock")` — and never connects a client. A readiness marker
asserted by existence cannot fail when nothing ever serves it. The missing arm is the one the
issue's Done-when names: a connected client receives at least one event — or an explicit assertion
that no stream token is advertised while no publisher is wired.

# #531 — Jack reports its agent lifecycle state to herdr

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-10 | Jack reports `working` on turn start, `blocked` (with the pending permission/question in `--message`) the instant an interactive dialog opens, `working` again when the dialog is answered, `idle` at turn end, and `unknown` on exit. Identity is reported once at launch as `--source jack --agent jack --agent-session-id <session>`; every state call carries `--agent-session-id` and a strictly increasing `--seq` seeded from the wall clock. Transport is the documented CLI (`herdr pane report-agent` / `report-agent-session`), on one background worker that swallows every error. | The gap, observed: `herdr agent list` on the operator's spaces showed only claude panes, and a Jack lane that sat on a question dialog for ~1h45m drew no red dot, while `herdr agent explain` on a claude pane shows its state is *detected* from screen rules (`live_prompt_box`, manifest `remote/claude.toml`) rather than reported. The interface is `herdr pane report-agent --help` (states `idle|working|blocked|unknown`, `--message`, `--seq`, `--agent-session-id`) and `herdr pane report-agent-session --help`; `blocked` is the waiting-on-user state. Jack's own tests grade the mapping and a fake-herdr call log. | — (Jack-design; adjacent surface `docs/spec/herdr/pane-registration.md`) | `crates/jack-herdr/src/state.rs` unit + fake-herdr tests |

**NOT measured (this cut):** the round-trip witness against a live herdr — one `herdr agent list`
showing a Jack pane, and a red dot while a question dialog is open. The fake-herdr call log is not
that witness. Design deviation made explicit: a dialog *answer* reports `working` (the turn is
still live); only the turn's own end reports `idle`. Both clear `blocked`, which is the only state
that draws the dot.

| 2026-10-05 | Reference pane **registration** = herdr pane metadata tokens. A live reference session in a herdr pane reports `{attr_fmt:"json1", pane_session:"<uuid>", pane_tui:"1", stream_build:"<ver>"}` via `pane.report_metadata` (TTL'd, no unregister step; read back at `pane.get` → `.result.pane.tokens`). **No** `stream_proto`/`stream_sock`/`stream_fmt` — the reference does not advertise the stream | ran the reference in live herdr 0.8.2 panes and read herdr's metadata for it (`pane get`) | `docs/spec/herdr/pane-registration.md` §1, §2 | `herdr/ref-pane-tokens.json` |
| 2026-10-05 | Two token schemes share herdr's metadata namespace: **A** stream-discovery (`stream_proto`/`stream_sock`/`stream_fmt`/`stream_session`, emitted only by herdr-web's mock producer) vs **B** pane-attribute (`attr_fmt`/`pane_tui`/`pane_session`/`stream_build`, emitted by the reference). Consumer semantics: `pane_session` is the pane's *stated* session and beats the inferred `agent_session`; `pane_tui` is presence-only (absence ≠ draws nothing); `stream_build` is display-only | live pane tokens (reference) + herdr-web consumer source `bridge.ts`/`send-queue.ts` | §2, §4 | `herdr/ref-pane-tokens.json` |
| 2026-10-05 | The typed-input **attribution envelope**: `attr_fmt=json1` opts a pane into `{"herdr":1,"author":"alice","text":"…"}` for input delivered as keystrokes (no out-of-band channel on that path); default for panes that don't ask is the legacy `"alice: …"` prefix. The key is `author`, deliberately matching `herdr-agent-stream/1`; the envelope is unwrapped by the harness, not shown to the model. The reference advertises `attr_fmt=json1` | live reference pane token + herdr-web consumer source (`bridge.ts:256`, `send-queue.ts:96`); semantics from `attr_fmt` value | §3 | `herdr/ref-pane-tokens.json` |
| 2026-10-05 | Reference does **NOT** serve `herdr-agent-stream/1`. A reference session's only listening AF_UNIX socket is the peer bus `/tmp/claude-local-<uid>/<pid>.sock` (found via `/proc` — exactly one listener; `herdr-agent-stream/` dir empty). Sending the agent-stream client `hello` to it is refused with `{"type":"receipt","status":"error","reason":"unrecognised frame"}` — a *different* protocol. So herdr-web falls back to the terminal for a reference pane; the stream's wire contract is pinned from herdr-web's spec + mock producer, not the reference | live socket probe of the reference process (`/proc` listen-scan + `hello` round-trip) | §5, §6 | `herdr/ref-socket-probe.log` |
| 2026-10-05 | Producer contract — the minimum a Jack producer must emit and the exact fields the renderer reads (#87/#88): `frame.msg` is the `stream-json` message **verbatim** (#32), read as `msg.type`/`subtype`/`model`/`message.role`/`message.content[]`(text,thinking,tool_use,tool_result,image)/`message.usage`/`duration_ms`, with `msg.type:"result"` closing the turn; `hello` is the **literal first client frame** (no server greeting); the socket path is the producer's choice, advertised absolutely in `stream_sock`, and lstat-checked (socket, uid-owned, not a symlink) — `$XDG_RUNTIME_DIR/<agent>/<session>.sock` is convention, not rule; minimum frames = `ready` + seq'd `frame`(+closing `result`) + `bye`; `participants` is advisory and the renderer ignores it | consumer source read (herdr-web-jack `src/server/agent-stream.ts`, `src/web/app.js` — the *interoperating* client, not the `claude-local` reference tree) + mock-producer emit | `docs/spec/herdr/pane-protocol.md` §10 | `herdr/renderer-contract.md` |

# Provenance — herdr — #853 chat launcher and Jack's agent kind

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-07 | herdr's `Agent` enum and `lookup_agent` table have **no `jack`**, and `load_manifest` opens with `bundled_manifest(agent)?` — so `HERDR_AGENT=jack` parses to `None` and an override at `jack.toml` is never read. A chat pane therefore advertises `HERDR_AGENT=claude`, and the kind file carries `aliases = ["claude"]` and installs as `claude.toml` | Ran herdr 0.8.2's binary: `agent explain --file <a valid jack manifest> --agent jack` returned `fallback_reason:"unknown_agent"` and `evaluated_rules:[]` (the file was never opened); the same file installed as `claude.toml` appears in `server agent-manifests` as `source_kind:"local override"` | `docs/spec/herdr/chat-launch.md` §2 | — |
| 2026-12-07 | `jack herdr chat` supplies **both** format flags (`--input-format stream-json` and `--output-format stream-json`) and passes everything after `--` through untouched, because a pane becomes message-level chat only when Jack advertises a stream; an omitted flag yields a silent terminal pane and a client waiting forever for frames. An explicit `--output-format` in the trailing args still wins | Observed on the launcher: the flag pair is what the stream publisher keys on, and the pass-through is the whole arg vector after `--`, so an operator-supplied `--output-format` survives | `docs/spec/herdr/chat-launch.md` §1 | — |
| 2026-12-07 | `jack herdr install-kind` writes the bundled kind file to the path herdr's own `config_dir` resolves and **refuses an existing file unless `--force`**, so Jack never silently clobbers a tuned local manifest. Every rule in the kind file fires on chrome Jack really draws and names its source | Observed: herdr reads overrides from `agent-detection/<agent>.toml` under its config dir. Driven by running the binary against a scratch config dir — the first install writes `claude.toml`, the second refuses and names `--force` | `docs/spec/herdr/chat-launch.md` §2–§3 | — |

# Provenance — herdr — #853 shared-view co-drive

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-27 | `jack_herdr::shared_view` — a browser MCP `create_session` inside a herdr pane attaches to that pane's **shared View** browser at the input-lock **gate** instead of launching a headless browser: the pane token is read from the bridge's pane file, `GET /api/share?pane_id=` reports whether a View is open and in which `cdp_mode`, `POST /api/share {pane_id, action:"browser"}` starts one when the call asked to share, co-drive default leaves the user's lock alone, `exclusive` claims and heartbeats `/api/input-lock` and releases it at `delete_session`. Kill switch `JACK_HERDR_SHARED_VIEW` | Observed against a running herdr-web bridge: the three routes and the `cdp_mode` field in `src/server/bridge.ts`, the `0600` pane file `<runtime>/herdr-web/panes/<percent-encoded pane>.json` and its `/run/user/<uid>` fallback in `src/server/pane-tokens.ts`, and in `tools/cdp-gate.ts` that the gate — not the browser's debug port — is what refuses an unheld agent. Replayed in-crate against a stub bridge over a real loopback socket | `docs/spec/herdr/shared-view.md` | `herdr/shared-view.json` |
| 2026-11-27 | The **lock rule** the module encodes: co-drive attaches alongside the user and never claims or renews their lock; `exclusive` claims with a short `ttl_ms` under the `agent` owner and renews inside it, so a crashed agent's lock lapses rather than wedging the display. A claim the user wins is not a failure — the endpoint is still injected and the gate answers `423` | Observed: the lock is a pane-scoped lease with owner + label, and the gate refuses an agent that does not hold it. Jack's own design: the label, the TTL/heartbeat numbers, and releasing on `delete_session` rather than on a timer | `docs/spec/herdr/shared-view.md` §3–§4 | `herdr/shared-view.json` |

# Provenance — herdr — #87 seq/replay core

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `jack-herdr::hub` — the **seq/replay** core (§6): `seq` monotonic+gapless; the **high-water mark** is `max(seq)` of buffered seq'd frames and is **not** a cursor; `replay_from(N)` returns buffered seq'd frames with `seq > N`; only seq'd frames (`frame`, permission/question request/resolved) are buffered — `ready`/`participants`/`error`/`bye` are not; the buffer is bounded (oldest evicted) | Implements the observed replay windows: `from_seq=0` → seq 1..8, `from_seq=6` → seq 7,8 (`herdr/agent-stream-hitl.log`); reference-client conformance marks `ready.seq` a high-water mark | `docs/spec/herdr/pane-protocol.md` §6 | `herdr/agent-stream-hitl.log` |

# Provenance — herdr — #87 AF_UNIX server

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `jack-herdr::server` — the AF_UNIX `herdr-agent-stream/1` **producer** (#87): binds a `0600` `SOCK_STREAM` socket and accepts subscribers; each connection's first frame is the client's **`hello`** (§10 — no server greeting), then the server sends **`ready`** (`seq` = **high-water mark**, §6), replays held frames with `seq > from_seq`, and streams live `frame`s; `Producer::publish` assigns `seq`, buffers for replay (the [`hub`]) and fans out; the socket is removed on drop. Read-only render path only — client `say`/`interrupt`/HITL replies are a follow-up slice | Built to the observed wire (`docs/spec/herdr/pane-protocol.md` §3–§7, §10); the reference **producer** is not reproduced (§9). Verified by in-crate tests over a real unix socket: hello → ready → live frame; `from_seq=6` replays `seq 7,8`; mode `0600` + unlink-on-drop | `docs/spec/herdr/pane-protocol.md` §3–§7, §10 | `herdr/agent-stream-frames.log`, `herdr/agent-stream-hitl.log` |

# Provenance — herdr — #88 pane bridge

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `jack-tui::herdr::HerdrPublisher` — the herdr pane **bridge** (#88): turns a session's `UiEvent`s into `frame`s and publishes them over the #87 producer server, so herdr-web can render a Jack pane. Buffers `AssistantTextDelta` → one `assistant` message on `AssistantTextDone`; `RunResult` → a `result` message. **`frame.msg` is the #32 stream-json message verbatim** (the bridge REUSES `stream_json`, no reshaping). Feature-gated (`herdr`, off by default) | Implements the pinned consumer contract (`docs/spec/herdr/pane-protocol.md` §5, §10–§12) by reusing `stream_json`. Verified by an in-crate test over a real unix socket: a scripted turn streams `assistant` + `result` frames to a `hello`'d subscriber. The reference **producer** is not reproduced (§9) | `docs/spec/herdr/pane-protocol.md` §5, §10–§12 | `herdr/renderer-contract.json` |

