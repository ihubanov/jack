# Spec: herdr shared-view co-drive

**Area:** `area::herdr` · **Issue:** #853 · **Status:** M6 — ported from herdr-web's API
**Subject under test:** nothing under Jack — this page pins the *herdr-web* API a Jack session
drives, and the attachment behaviour Jack must produce from it.
**Interoperating project:** `herdr-web` (the bridge and its browser pane are hers; Jack is a
client of three of its routes). Not the reference CLI's source tree.

> Clean-room. Established by driving the routes on a running bridge and reading the bridge's own
> routes (`src/server/bridge.ts`, `src/server/pane-tokens.ts`, `tools/cdp-gate.ts`). `herdr-web` is
> the project Jack interoperates with, so reading it is not reading the reference tree.

---

## 1. What shared view is, and why an agent attaches to it

A herdr pane can show a **View**: a real browser on a virtual display, streamed into the user's
window. The user drives it by hand; an agent can drive it over CDP. Both look at one page.

Without shared view an agent's browser tool launches its own headless browser, so a task that needs
one page — a login, a click-through, something only the user can complete — is done twice: the
agent in a browser nobody sees, the user watching a different one.

So on a browser MCP `create_session` call **inside a pane**, the session attaches to that pane's
View instead. Outside a pane there is nothing to share and the call is unchanged.

## 2. Discovery: the pane file

The bridge writes a per-pane credential file so a program in the pane can authenticate without a
token on a command line (scrollback is a leak):

```
<runtime>/herdr-web/panes/<encodeURIComponent(pane_id)>.json    mode 0600
{ "pane_id": "w1:p2", "token": "…", "url": "http://127.0.0.1:<port>" }
```

`<runtime>` is `$XDG_RUNTIME_DIR`, or `/run/user/<uid>` when the bridge has none. A reader inside a
pane has `$XDG_RUNTIME_DIR` from its login session; the last place both sides agree on when neither
has one is `/tmp`. `url` is where the bridge answers; `token` is sent as the `token` query
parameter and scopes the request to that pane.

Absent file, unparseable file, or a dead `url` = no shared view. Never an error: a call must still
be able to start a headless browser.

## 3. The three routes

| Route | Body | Answer |
|---|---|---|
| `GET /api/share?pane_id=` | — | `{running:false, cdp_gate_port:null}` · or `{running:true, display:<n>, cdp_gate_port:<port>, cdp_mode:"co-drive"\|"exclusive", iframe_url}` |
| `POST /api/share` | `{pane_id, action:"browser"\|"stop"}` | the same running shape for the View it started |
| `GET /api/input-lock?pane_id=` | — | `{owner:"user"\|"agent"\|null, label, since, expires}` |
| `POST /api/input-lock` | `{action:"claim"\|"release"\|"heartbeat", owner:"agent"\|"user", label?, ttl_ms?}` | `{ok, state}`; **409** when the lock is someone else's and no force |

The share probe is read-only — it neither starts a View nor takes anything. A View is started only
when the call asked to share, by the `action:"browser"` body with `pane_id` in the **body** (the
route is pane-scoped, and a body field keeps the id out of a URL a reader would copy).

`cdp_gate_port` is a **gate**, not the browser's own debug port. The gate enforces the lock, so
attaching to the raw port silently bypasses the arbitration the pane exists to provide. It is the
gate port that is injected as `cdpEndpoint`, in both modes.

## 4. The two modes, and the lock rule

`cdp_mode` is `co-drive` (default) or `exclusive`, set per pane.

- **co-drive** — the person is expected to be driving too. Attach alongside them. **Never claim and
  never heartbeat**: a lock the agent renews under the user's own would arbitrate against the very
  person it exists for. If they already hold the lock, say so — the model should expect the page to
  move under it and narrate what it does.
- **exclusive** — the agent takes the display. Claim, then heartbeat well inside the TTL, and
  release at session end (`delete_session`). A claim the user wins is **not a failure**: the
  endpoint is still injected, the gate answers **423** until the lock frees, and the note says so —
  refusing to attach would turn a busy display into a broken one.

The TTL must be short enough that a crashed agent frees the display: claim `30000`, renew every
`10000`. The claim is labelled so the user's lock indicator says who holds it. A pane token is the
program, so the bridge already treats it as the `agent` side; it can never force the lock away.

## 5. Where the call says it

The call carries a Jack-only key, `shared: true`, which is stripped again before the call is
forwarded (the browser server does not declare it): with a View already up it is the same as
`shared` absent, and with none up it is the instruction to start one. Only a `platform` of `web`
takes `cdpEndpoint`; an android or iOS session ignores it.

## 6. Matching, and the kill switch

The tool is matched by the **`__create_session` suffix** of its bridged name, so any browser MCP
server qualifies rather than one plugin's full name. Release is matched on `__delete_session`.

`JACK_HERDR_SHARED_VIEW=0` (`false`/`no`/`off`) switches it off. **Unset means on**: a pane with a
View open is the case the behaviour exists for.

## 7. Not established

- Whether the bridge ever reports a `cdp_mode` other than the two above (an unknown value is read as
  co-drive, the bridge's own default).
- The lock's exact expiry arithmetic and the gate's own timeout; Jack only needs its TTL to be
  inside whatever the bridge allows, and the observed default is `30000`.
- What a `POST /api/share {action:"stop"}` does to a session attached to it — Jack reads the port it
  returns, and does not stop a View at session end (the user may still want it).

## 8. Fixtures

`conformance/fixtures/herdr/shared-view.json` — the three routes' reply shapes and a recorded
request/response transcript, replayed against a stub bridge in `crates/jack-herdr`.
