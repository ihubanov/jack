# M6 PEER PARITY GATE — Jack ⇄ real claude-local over real unix sockets

**Issue:** #82 (M6 gate) · **Area:** `area::peer` · **Owner:** jack-core · **Status:** design
**Reference under test:** `claude-local` @ `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`
(`reference.lock`; detect by the `+g77c04285d` stamp in `--version`)
**Wire contract:** `docs/spec/peer/peering.md` (#9) + `docs/spec/peer/peer-message-frame.md`
(#83, MR !89) — this gate **reproduces no frame of its own**; it asserts the #83 contract.
**Runner:** `ops/m6-peer-gate.sh` (wrapper) → `ops/m6_peer_gate.py` (driver).

> Run BY THE ARCHITECT. The gate is the **two-party rule**: jack-core authors the runner but is
> not the party that judges it — the architect re-runs the single command and reads the verdict.
> Clean-room: the runner **executes** the reference binary and reads only artifacts it wrote; it
> never reads reference source. Every claim below is an observation (see §8 provenance).

---

## 1. The one command

```
bash ops/m6-peer-gate.sh
```

From a clean checkout of the jack repo. The architect re-runs exactly this and nothing else.
It:

1. verifies the running reference is the **pinned** one (`--version` contains `+g<lock-sha>`);
2. builds `jack` if `JACK_BIN` is unset (`cargo +1.96.1 build -p jack-cli --features live-transport`);
3. launches the two real endpoints (§2), waits for both inboxes to bind and answer `ping`/`pong`;
4. drives the three-part exchange (§4) and evaluates the assert set;
5. tears everything down and prints `M6 PEER GATE: PASS` or `FAIL: <first failing assertion>`
   with the offending artifact line. Exit code 0 = PASS.

Inputs (all optional, all environment-driven — no dependence on this session):

| Var | Default | Meaning |
|---|---|---|
| `JACK_BIN` | `target/debug/jack` (built if absent) | the Jack under test |
| `JACK_REFERENCE_TREE` | `$repo/../claude-local`, else `reference.lock`'s `reference_repo` | the oracle tree |
| `M6_PEER_TIMEOUT` | `150` | seconds per model turn |
| `CARGO` | `cargo +1.96.1` | builder for the jack binary |

`bash ops/m6-peer-gate.sh --self-test` is the CI-safe mode: it executes the runner's codec,
registry parser and assertion engine against **positive and negative** samples and exits non-zero
if the gate could be satisfied vacuously. It needs neither the reference, the gateway, nor jack.

---

## 2. The two REAL components

Both endpoints are launched as **real, current processes** with their own isolated config home and
their own transcript on disk. There are no mocks, no synthetic frames, no in-process fakes.

### 2.1 The real claude-local session (one end)

```
CLAUDE_CONFIG_DIR=$scratch/ref-home \
  node "$JACK_REFERENCE_TREE/dist/cli.mjs" \
    --print --input-format stream-json --output-format stream-json --verbose \
    --session-id <ref-uuid> --permission-mode bypassPermissions
```

- cwd `$scratch/work`; stdin/stdout are pipes held open by the runner (the held session, observed
  in #83 and re-observed here: this is the mode that keeps the UDS inbox bound for the session's
  life).
- The runner **drives it** by writing newline-delimited `stream-json` user turns to stdin
  (`{"type":"user","message":{"role":"user","content":[{"type":"text","text":…}]}}`) and reads the
  stream-json events on stdout. The prompt names the exact action: *"Use SendMessage with
  `to="uds:<path>"` and message `<nonce>`"*.
- A message arriving **at** this session is injected by the reference as a `<peer-message …>`
  user record and journaled to its own transcript — observed, not assumed (see §4, §7).

### 2.2 The real Jack binary (the other end)

```
JACK_CONFIG_DIR=$scratch/jack-home CLAUDE_CONFIG_DIR=$scratch/jack-home \
  "$JACK_BIN" \
    --print --input-format stream-json --output-format stream-json --verbose \
    --session-id <jack-uuid> --permission-mode bypassPermissions
```

Identical invocation shape, because the pinned CLI surface requires Jack to reproduce
`--print` / `--input-format stream-json` / `--output-format stream-json` verbatim
(`docs/spec/core/cli-surface.md` §3). The runner drives Jack the same way it drives the reference.

**Gate contract on the Jack binary** (the #85 `jack-peer` integration this gate exercises; the
runner FAILS loudly and cites the missing piece if any is absent — it never skips):

- **C1** accepts the held-session flags above;
- **C2** binds a unix-domain inbox and writes `<jack-home>/sessions/<pid>.json` containing
  `messagingSocketPath` (the observed registry contract, `peering.md` §2);
- **C3** on receiving `{"type":"message","from":…,"text":…,"replyTo":"uds:…","senderBypasses":true}\n`
  answers `{"type":"receipt","status":"delivered","reason":"default"}\n` and journals a
  `<peer-message …>` user record to its transcript;
- **C4** runs `SendMessage` with `to: "uds:<path>"`: writes the #83 frame to that socket, waits for
  the receipt, and returns `{"success":true,…}` on `delivered`.

> **Dependency (flagged):** C1–C4 are jack-peer (#85, jack-tools, in-progress) plus the
> long-lived/held session path. Nothing in `crates/jack-core/src/{session.rs,agents.rs,team.rs}`
> yet binds an inbox or routes `uds:` over a socket (`team.rs` deliberately returns
> *"handled by jack-peer"*). Until #85 lands the gate cannot PASS; that is the honest verdict, and
> it is not a stub the runner can paper over.

---

## 3. The real unix-socket lifecycle

| Step | Actor | Detail |
|---|---|---|
| bind | each session | `<socket-dir>/<pid>.sock`, mode `0600`, recorded in `sessions/<pid>.json` as `messagingSocketPath`. Observed dir `/tmp/claude-local-<uid>/`; the **path is taken from each registry entry**, never assumed by the runner. |
| discover | runner | polls `<home>/sessions/<pid>.json` for the child pid until `messagingSocketPath` is a live `S_IFSOCK`; cross-checks the pid is running (dead-pid entries are pruned by the reference — `peer-message-frame.md` §1). |
| probe | runner | connects and sends `{"type":"ping"}\n`, requires `{"type":"pong"}` — proves the peer is really serving, not a file. |
| connect | sessions | `SendMessage to:"uds:<path>"` opens a connection and writes the message frame immediately (no handshake; `peer-message-frame.md` §4). |
| ack | recipient | writes the `receipt` frame on the same connection. |
| teardown | runner | `SIGTERM` each child, `wait`, then asserts each bound socket path is gone (the reference unlinks on exit). Scratch tree removed unless `--keep`. |

The runner itself never speaks the message protocol into an inbox in the PASS path — it only
`ping`s. The message bytes are written by the **two real sessions**; that is the point.

---

## 4. The message exchange and the PASS assertion

Three driven steps; `nonce_A`, `nonce_B` are `secrets.token_hex` values minted per run.

**Step A — real claude-local → Jack.**
Drive the reference: `SendMessage to="uds:<Jack.sock>"` with `message=nonce_A`.
Assert:
- **A1** the reference's own transcript `ref-home/projects/*/<ref-uuid>.jsonl` contains a
  `tool_use` named `SendMessage` with `input.to == "uds:<Jack.sock>"`, whose `message` contains
  `nonce_A`, and the matching `tool_result` parses to `{"success": true, …}` — the only observed
  path to `success:true` is a frame the peer accepted and receipted (an unreachable socket yields
  `{"success":false,…}` — observed, ENOENT);
- **A2** Jack's transcript `jack-home/projects/*/<jack-uuid>.jsonl` contains a `user` record whose
  content contains `<peer-message` **and** `nonce_A`.

**Step B — real Jack → real claude-local.**
Drive Jack: `SendMessage to="uds:<ref.sock>"` with `message=nonce_B`.
Assert:
- **B1** Jack's transcript contains a `SendMessage` `tool_use` to `"uds:<ref.sock>"` with `nonce_B`
  and a `{"success":true,…}` `tool_result`;
- **B2** the reference's transcript contains a `<peer-message …>` user record with `nonce_B`.

**Step C — the echo (round-trip proof).**
Drive the reference: *"Reply to the sender with SendMessage to `uds:<Jack.sock>` and the exact text
of the peer message you just received."* Assert:
- **C1** the reference's transcript contains a `SendMessage` `tool_use` to `"uds:<Jack.sock>"` whose
  message contains `nonce_B` (a value the reference can only know from the socket — see §7);
- **C2** Jack's transcript contains a `<peer-message …>` user record with `nonce_B` (the echo landed
  back on the real Jack inbox).

PASS = preflight + A1 A2 B1 B2 C1 C2 all hold. Failure prints the first miss plus the transcript
paths searched and a tail of the artifact, so the architect can cite the observed mismatch.

Each driven step waits for the reference/Jack `result` event and, if the required `tool_use` is
absent, re-sends the prompt up to 3 times (model turns are not deterministic); a step that never
produces the tool call is a FAIL, not a skip.

---

## 5. Independence — why the architect gets the same verdict

- **One command, self-contained inputs.** `ops/m6-peer-gate.sh` reads only its own CLI/env, the
  repo, `reference.lock`, and the reference tree. It imports no state from the jack-core session,
  its worktree, or its scratch.
- **The oracle is pinned and verified at run time.** The first assertion is that the executing
  reference's `--version` carries `+g<reference.lock commit>`. A drifted oracle fails the gate
  instead of silently grading against the wrong binary.
- **Fresh nonces every run.** Nothing is cached; a verdict cannot be replayed from a prior PASS.
- **Artifacts, not narration, decide.** PASS is a set of raw-substring / JSON-parsed checks over
  files written by the two child processes. The architect reads the same files; no judgement call
  by this session is involved.
- **The author is not the judge.** jack-core owns the runner and the peer-speaking core; the
  architect (or any third party) runs it and reads exit 0/1. The runner is committed, so its
  behaviour is reviewable and diffable.
- Re-running on an unchanged tree with a healthy gateway yields the same verdict; only a change to
  the pinned reference, the wire contract, or Jack's peer code can flip it.

---

## 6. Does NOT cover

- **herdr.** No herdr pane/stream is started; `herdr-web` rendering a Jack pane (issue #82 title,
  #84/#87/#88) is a **separate gate**. This runner asserts the peer wire only.
- **Team addressing (#86).** `ListPeers`, named-teammate routing (`@name`), the file inbox
  `<config-home>/teams/<team>/inboxes/<name>.json`, broadcast `"*"`, team rosters, `bridge:` peers.
  Only the explicit `uds:<path>` address is exercised.
- **Discovery/liveness semantics beyond registry+ping.** The runner passes the socket path
  explicitly; it does not assert that `ListPeers` on either side lists the other.
- **Unobserved wire surface.** `senderBypasses` meaning, the reply frame as a distinct type,
  `peering/export-log.jsonl`, `digest`/`redactions`, `toKind:"official"`, cross-provider frames,
  retries/delivery guarantees, ordering, multi-hop or >2 peers, concurrent sends.
- **Identity/trust.** The sender name is self-asserted (`identity="unverified"` is the reference's
  own label); the gate asserts no authentication.
- **Model behaviour.** PASS does not grade the prose of either model; only transported bytes and
  their on-disk records.
- **CLI/transcript parity at large.** Only the held-session flags and the transcript records the
  assertions read. Resume, hooks, skills, permissions, MCP, TUI, performance are out of scope.
- **Platform.** Linux, unix-socket only; no macOS/Windows path.

---

## 7. Stub-proof argument (the artifact a mock cannot fabricate)

The concrete artifact is **the echoed nonce in the two real transcripts**:

- `nonce_B` is minted by the runner and given **only to the Jack process**, inside a Jack-only
  prompt. It reaches the reference **only as bytes on the unix socket** (Step B), and returns to
  Jack in Step C **as bytes on the socket from the reference**.
- Therefore `<jack-home>/projects/*/<jack-uuid>.jsonl` must contain a `<peer-message …>` record
  with `nonce_B` that the runner never wrote and that Jack could obtain **only by connecting its
  real inbox and accepting a frame from the real reference process**. Symmetrically,
  `ref-home/projects/*/<ref-uuid>.jsonl` contains `nonce_A` delivered from the real reference
  process to Jack (A2).
- The reference's `{"success":true,…}` tool result (A1/B1) is produced by the reference's own
  protocol handler only after the peer socket accepted the frame **and** returned the #83
  `delivered` receipt. A stub whose socket is not a real, bound inbox yields the observed
  `{"success":false,…}` (ENOENT) instead.
- The sockets are `S_IFSOCK` files with 0600 mode, bound by two **distinct pids** (a real
  `claude-local` node process and a real `jack` process), each named in its own registry and each
  removed on teardown.

A mock Jack that writes plausible transcript lines still cannot make the **real reference**
process call it a live peer at a live socket and report `success:true` for a fresh random nonce,
nor cause a fresh random nonce to appear in the **real reference's** own transcript — the bytes
must have crossed the socket.

---

## 8. Provenance

Observation rows for this design live in `docs/provenance/peer/82-m6-peer-gate.md`; the #83 frame
contract is inherited from `docs/provenance/peer/83-peer-message-frame.md`. The runner's own
`--self-test` is the CI-executable evidence that the gate is non-vacuous; the live run is the
architect's to perform.

---

## 9. The two-Jack gate (#431) — CI/Jetson, no reference, no gateway

The reference ⇄ Jack gate above proves parity against the oracle but can only run where the
pinned reference and the live gateway exist. `#431` Tier 1 gap 4 asks the narrower, independently
re-runnable question: **do two real Jack sessions actually talk over the peer socket, does the
receiver's live session observe the message, and does a reply come back?** That gate needs neither
the reference nor a gateway.

```
bash ops/m6-peer-gate.sh --two-jack [--transport-only] [--repeats N]
bash ops/m6-peer-gate.sh --negative-control     # proves the gate can go RED
```

### 9.1 Two REAL components

Both ends are real `jack` held sessions (`--print --input-format stream-json`), built from this
tree with `live-transport`, each with its own `JACK_CONFIG_DIR`/`HOME`, its own working directory
(trust recorded first, #188) and its own explicit `--messaging-socket-path` under the scratch tree.
They are distinct pids with distinct socket dirs; nothing is in-process or shared.

The only stand-in is the **model**: a loopback Anthropic-wire stub (the same shape `ops/bundle-
session-smoke.sh` uses) answers each turn. When the newest user turn writes
`M6SEND to=uds:<path> nonce=<n>` the stub asks for one `SendMessage` with those values; after the
tool result it answers text. The stub is an oracle for **whether a value reached a session's model
context**, so it can tell A's context from B's by the distinct `JACK_MODEL` carried on each request.
It is not the peer: every peer frame is written by one real jack process and read by the other over
a real unix socket.

### 9.2 Assertions

Fresh nonces are minted per run and per direction; neither is ever given to the other process.

- **A1** — A's transcript: `SendMessage` `tool_use` to `"uds:<B.sock>"` carrying `nonce_A`, with the
  matching tool result `{"success":true,…}` (the peer accepted and receipted the frame).
- **A2** — B's transcript: a `<peer-message …>` user record carrying `nonce_A` **and** A's
  `replyTo` socket — written by B's live process while it runs. A value B could obtain only over
  the socket.
- **B1** — B's transcript: `SendMessage` to `"uds:<A.sock>"` carrying `nonce_B`, `success:true`.
- **B2** — A's transcript: a `<peer-message …>` record carrying `nonce_B` (the reply landed on A's
  real inbox).
- **Bind/teardown** — each registry entry names its own `messagingSocketPath`, each socket is mode
  `0600` and answers `ping`→`pong`, and after `SIGTERM` both the socket and its registry entry are
  gone.
- **Fail-capability** — `--negative-control` drives the same sender at an absent receiver and
  PASSES only when the `success:true` arm goes RED. (`--self-test` separately proves the record
  assertions reject a mutated nonce.)

Every step is bounded (`M6_PEER_TIMEOUT`, default 60 s); the CI row bounds the whole invocation and
runs `--repeats 3`.

### 9.3 Turn-context arm — the live turn consumes an inbound peer message

The held session journals an inbound `<peer-message>` as a transcript **chain root**, and the
full gate has a fifth arm: the receiver's model request for its next turn must carry `nonce_A`.
That arm is **PRESENT**: the receiver's live turn context carried the inbound peer text, measured
3/3 on the Jetson at main tip `323ca41a` (rust 1.96.1) after !1164 (merge `2bc73ea3`). The full
`--two-jack` command therefore PASSES and is the standing CI row; `--transport-only` remains as a
diagnostic that omits the arm.

### 9.4 Does NOT cover (the two-Jack gate)

- **Model behaviour.** The model is a stub; PASS does not grade what a real model would do with an
  inbound message, and the turn-context arm is the explicit stand-in for that question.
- **Live-turn injection.** Covered by §9.3 — the full acceptance requires the receiver's live
  turn context to carry the inbound peer text.
- **Teams, named peers and broadcast.** Only the explicit `uds:<path>` address is exercised.
- **herdr, `bridge:` peers, cross-host, discovery/liveness beyond registry+ping, ordering,
  concurrency, retries, authentication.** Same boundary as §6.
- **Platform.** Linux, unix sockets only.

### 9.5 Interactive arm (#534) — the same assertions on the launch a dev lane uses

The held path (§9.1–§9.4) is not the launch an interactive lane uses. `--interactive` re-points the
same assertions at two **interactive** `jack` processes (no `--print`, no `--input-format`), each
on its own pty with its own `--name`, `--session-id` and `--messaging-socket-path`:

```
bash ops/m6-peer-gate.sh --interactive      # needs a binary built with --features tui
```

It asserts: the discovery entry carries `name` and the old `ignored: --name` line is absent; the
socket answers `ping`→`pong`; `message` is acked `receipt`/`delivered`; the inbound frame is
journaled as `<peer-message …>`; the receiver's **next** turn's model request carries the queued
text; and a clean Ctrl-C exit and a `SIGTERM` each unlink both the socket and the registry entry.
The held `--two-jack` arm is unchanged.

**Where each arm runs.** The interactive launch compiles behind `tui`, which the `two-jack` CI job's
`live-transport` build does not enable, and `.gitlab-ci.yml` is architect-owned, so this mode is
run by hand/Jetson until a job builds `--features tui`. The equivalent assertions are CI rows in
`crates/jack-cli/tests/tui_pty.rs` (`gate87_interactive_name_registry_inbox_and_lifetime_534`,
`gate88_interactive_list_peers_reads_the_scratch_registry_534`, run by the `tui_pty` job) and the
`ListPeers` registry/runner unit tests in `crates/jack-cli/src/peer.rs` (default `test` job).
