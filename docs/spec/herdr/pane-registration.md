# Spec: herdr pane registration & the observed CLI's herdr-facing protocol

**Area:** `area::herdr` · **Issue:** #84 · **Status:** M6 observation
**Reference under test:** `claude-local` build `1.0.0-local+g1e0b65ffb.dirty.20261002` running in
live herdr panes; herdr **0.8.2** (socket protocol 20).
**Companion page:** `docs/spec/herdr/pane-protocol.md` — the `herdr-agent-stream/1` *contract*
(discovery tokens, framing, HITL) pinned from herdr-web's prose spec + its reference mock-agent.

> Clean-room. Established by **running** the observed CLI in a herdr pane and reading herdr's own
> metadata for it, plus a socket probe of the observed CLI process — never from the observed CLI source
> tree. `herdr`, `herdr-web`/`herdr-web-jack` are the *interoperating* projects (herdr-web is the
> consumer), not the `claude-local` reference tree.

---

## 1. How the observed CLI registers with herdr

An agent in a herdr pane is discovered through **herdr's own pane metadata**, not a registry or
config file. The observed CLI writes it with herdr's socket API:

```
pane.report_metadata { pane_id, source, tokens: {…}, ttl_ms }
```

and herdr hands it back inside the pane object (`pane.get` → `.result.pane.tokens`). The token
carries a **TTL**; re-report before it expires or the advertisement silently disappears. There is
no unregister step — expiry *is* the teardown, except that a clean exit may also clear the tokens.

**Observation (`herdr/ref-pane-tokens.json`):** two live reference panes (`w1:p2H`, `w1:p15`)
report the token set

```json
{ "attr_fmt": "json1",
  "pane_session": "4b1a8214-5092-4050-aaf5-6e487ef959e5",
  "pane_tui": "1",
  "stream_build": "1.0.0-local+g1e0b65ffb.dirty.20261002" }
```

Note what is **absent**: no `stream_proto`, `stream_sock`, or `stream_fmt` (§5).

---

## 2. Two distinct token schemes

herdr metadata keys are a **shared namespace**; two different schemes live in it and must not be
conflated. The observed CLI emits scheme **B**; only herdr-web's own mock producer emits scheme **A**.

### A. Stream-discovery tokens — advertise a `herdr-agent-stream/1` socket

| Token | Value | Meaning |
|---|---|---|
| `stream_proto` | `"1"` | protocol major |
| `stream_sock` | absolute AF_UNIX path | where to connect |
| `stream_fmt` | `"stream-json"` | payload format |
| `stream_session` | session id | optional |

Read by herdr-web (`bridge.ts` → source `"live"`) to switch a pane from terminal rendering to
**message-level chat**. Emitted by `tools/mock-agent.ts` — **not** by the observed CLI (§5).

### B. Pane-attribute tokens — how to *talk to* a plain TUI pane

| Token | Values | Consumer use (herdr-web) |
|---|---|---|
| `attr_fmt` | `json1` \| `prefix` \| `none` | how to wrap an attributed input line (§3) |
| `pane_tui` | `"1"` (presence only) | pane draws its own TUI — used to *suppress* a hint; absence means nothing (`bridge.ts:1350`) |
| `pane_session` | session/conversation id | the pane's stated session — **beats** herdr's inferred `agent_session` (`bridge.ts:425`; `stream_session ?? pane_session`) |
| `stream_build` | version string | the agent build (display) |

**Observation (`herdr/ref-pane-tokens.json`):** both reference panes report scheme **B** with
`attr_fmt=json1`, `pane_tui=1`, `pane_session=<uuid>`, `stream_build=<version>`.

**Why `pane_session` and not `session`:** herdr's own vocabulary already uses "session" for
`session.snapshot`; a token that reads ambiguously in the host's terms gets misread. `pane_session`
exists so an agent running a **plain TUI** can still *state* which conversation it is writing —
a launcher knows the id before it execs, where herdr can only infer one from the screen afterwards.

---

## 3. The attribution envelope (`attr_fmt=json1`) — the inbound half

There is **no out-of-band channel** on the typed-input path: a pane that draws a TUI is fed
*keystrokes*, so attribution has to live inside the line. `attr_fmt` is how a pane asks herdr-web
which shape to use:

```
json1   {"herdr":1,"author":"alice","text":"…"}   the author is its own field
prefix  "alice: …"                                 legacy; corrupts the first line
none    the text verbatim, attribution dropped
```

herdr-web picks the format from the pane's `attr_fmt` token and defaults to the **prefix** form
for panes that do not ask (`bridge.ts:256`). The `json1` envelope is **opt-in** precisely because
an agent that does not understand it would read JSON where a sentence should be. The key is
`"author"` — deliberately the same name `herdr-agent-stream/1` uses, so two transports carrying
the same fact do not disagree about its name; the envelope is unwrapped by the *harness*, so the
model never sees it.

**Observation:** the observed CLI advertises `attr_fmt=json1` (`herdr/ref-pane-tokens.json`) — i.e. it
opts **into** the structured envelope for input delivered to its pane.

---

## 4. What herdr-web needs to render message-level chat

Rendering a pane as *chat* (rather than xterm bytes) requires the **scheme-A** tokens: advertise
`stream_proto`+`stream_sock`+`stream_fmt`, then serve newline-delimited JSON over the socket —
`hello` → `ready`, seq'd `frame` payloads (whole `stream-json` SDKMessages), and the HITL
round-trips. The full frame vocabulary, `seq`/replay rules, and the `permission`/`question`
patterns are in **`docs/spec/herdr/pane-protocol.md` §4–§7**; they are not restated here.

The observed CLI provides **none** of scheme A (§5), so herdr-web falls back to the terminal for a
reference pane. What the observed CLI *does* contribute to a chat view is the **scheme-B** identity
and format hints in §2–§3: which conversation the pane is writing (`pane_session`), that it draws
its own TUI (`pane_tui`), and how to attribute input (`attr_fmt`).

---

## 5. The observed CLI does **not** serve `herdr-agent-stream/1`

**Observation (`herdr/ref-socket-probe.log`).** For each live reference pane, enumerating the
`claude` process's listening AF_UNIX sockets via `/proc` yields **exactly one**:

```
/tmp/claude-local-<uid>/<pid>.sock        # e.g. /tmp/claude-local-1000/2623263.sock
```

and no socket under `$XDG_RUNTIME_DIR/herdr-agent-stream/` (that directory is empty). Sending the
`herdr-agent-stream/1` client `hello` to that socket is **refused**:

```
→ {"type":"hello","proto":1,"client":"jack-spec-probe","from_seq":0}
← {"type":"receipt","status":"error","reason":"unrecognised frame"}
```

The `receipt` frame is the **peer-bus** protocol (see `docs/spec/peer/`), a *different* protocol
on the *same* socket kind — not `herdr-agent-stream/1`. No pane in this environment advertises
`stream_proto`/`stream_sock`. So:

- The observed CLI's **only** listener is the peer bus at `/tmp/claude-local-<uid>/<pid>.sock`.
- The observed CLI is **not** an `herdr-agent-stream/1` producer here; the protocol's wire behaviour
  is pinned from herdr-web's spec + mock producer (companion page §9), not from the observed CLI.

This is the disjoint boundary with the peer-protocol lane: the herdr stream and the peer bus are
separate protocols; a client cannot reach one from the other.

---

## 6. Not reproduced / open

- **The observed CLI as an `herdr-agent-stream/1` producer** — NOT reproduced (the observed CLI version
  observed here does not implement it). If a later reference build advertises `stream_proto`, this
  page must be re-observed; the §5 probe is the re-check recipe.
- **The observed CLI's `pane.report_metadata` call itself** — not captured on the wire (herdr's socket
  is not tapped here); the tokens are read back via `pane.get`, which is the client's own route and
  is authoritative for what herdr stored. The *refresh cadence* and the `ttl_ms` the observed CLI
  sends are not observed.
- **`stream_build` semantics** — the value tracks the agent build string; herdr-web treats it as
  display only. Nothing depends on its format.
- **`attr_fmt` values other than `json1`** (`prefix`, `none`) — not observed emitted by the
  reference; the accepted set is from herdr-web's consumer (`send-queue.ts:96`).
- **herdr's own socket protocol (20)** — out of scope here; see `herdr-web-jack` `docs/API-NOTES.md`.

---

## 7. Capture commands (reproducible)

```bash
HB="$HERDR_BIN_PATH"                                   # herdr 0.8.2

# 1. The observed CLI's registration tokens (scheme B) for a live pane:
$HB pane get w1:p2H | jq '.result.pane.tokens'

# 2. Its ONLY listening socket, and the herdr-agent-stream refusal (scheme A = absent):
PID=$($HB pane process-info --pane w1:p2H | jq '.result.process_info.foreground_processes[]
                                              | select(.name=="claude").pid')
python3 - <<'PY'
import socket, json
s=socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.settimeout(2)
s.connect(f"/tmp/claude-local-1000/{__import__('os').environ['PID']}.sock")
s.sendall((json.dumps({"type":"hello","proto":1,"client":"probe","from_seq":0})+"\n").encode())
print(s.recv(4096).decode())        # -> {"type":"receipt","status":"error","reason":"unrecognised frame"}
PY
```

Fixtures: `conformance/fixtures/herdr/ref-pane-tokens.json`, `herdr/ref-socket-probe.log`.
