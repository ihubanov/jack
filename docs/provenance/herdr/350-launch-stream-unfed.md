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
   `producer.ready(high_water, from_seq.is_some())`. At that moment `seq = 0`, and it will stay 0.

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

Client-side, the result is exactly the reported symptom — `hello` → `ready{seq:0}` → the
`for frame in rx` loop at `server.rs:221` blocks for the session's lifetime.

## Why this is not a one-liner, and why no new spec page is written yet

The issue's two allowed arms are not symmetric, and neither is a launch-path edit:

- **Keep the handle and publish an event** requires constructing the bridge on the session path.
  The bridge lives in `jack-tui` behind the `herdr` feature (off by default), while the launch runs
  in `jack-cli` before any UI exists; a `-p` session has no `UiEvent` stream to bridge at all. That
  is a cross-crate change plus a product decision about what a non-interactive session publishes.
- **Do not advertise the stream** is small in code but flips a pinned behaviour and a passing test:
  `a_launch_binds_a_producer_and_advertises_both_schemes_in_one_call`
  (`herdr_launch.rs:254 @ 4e903b89`) asserts one `pane report-metadata` carrying all **eight**
  tokens, `stream_proto`/`stream_sock`/`stream_fmt` among them, and asserts `sock.exists()`.

**Why no page is warranted yet, stated explicitly rather than left implied:** the protocol itself is
already pinned — `docs/spec/herdr/pane-protocol.md` §2 fixes the three required tokens, §6 fixes
`ready`-then-`frame`, and §9 already declares that the observed CLI serves none of this. What is
missing is not a *description* of the protocol but a decision about **Jack's obligation when it
advertises**: serve the stream, or stop advertising it. A page written before that decision would
have to describe both behaviours at once. The decision is the issue's, the fix is the owning lane's,
and this fragment records the measured state it must start from.

**The gate lesson.** The existing test asserts the readiness advertisement by **presence** —
`sock.exists()`, `report.contains("stream_sock")` — and never connects a client. A readiness marker
asserted by existence cannot fail when nothing ever serves it. The missing arm is the one the
issue's Done-when names: a connected client receives at least one event — or an explicit assertion
that no stream token is advertised while no publisher is wired.
