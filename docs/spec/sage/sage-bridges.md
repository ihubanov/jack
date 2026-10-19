# Spec: Crown jewels — beast/SAGE recall + vision/document bridges

**Area:** `area::beast` · **Issue:** #11 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** (a) the observed CLI **launcher** `run.sh`, whose `[beast-sage]` / `[peering]` **startup
banner** (on stderr) enumerates the beast layer's features and their toggles; (b) reference
**turns** through the capture/forward gateways (image and PDF reads), to observe the bridges.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/beast/`.

---

## 1. The beast-sage layer (what it is, and its toggles)

The launcher prints a `[beast-sage]` banner at startup enumerating the layer's features — each with
its disable flag. Verbatim (fixture `beast/startup-banner.txt`):

```
[beast-sage] adaptive mid-turn recall ON (sparse when memory cold, aggressive when warm; disable: BEAST_SAGE_MIDTURN_RECALL=0)
[beast-sage] capability telemetry + ratchet ON (fitness journal + start-higher/beat-baseline; disable: BEAST_SAGE_TELEMETRY=0)
[beast-sage] board curator ON — a Stop sub-agent reconciles the SAGE kanban with each turn (board: sage_backlog · disable: BEAST_SAGE_BOARD=0)
[beast-sage] SAGE memory wired → http://127.0.0.1:<port> (ours, pid <pid>) · dashboard: http://127.0.0.1:<port>/ui/
[beast-sage] 6 verification agent(s) on the MAIN model — cross-model judge OFF (unproven; enable: BEAST_SAGE_JUDGE=1 + BEAST_JUDGE_MODEL=…)
[beast-sage] parallel agents ON — up to 5 distinct-identity worker(s) … (cap: BEAST_SAGE_MAX_PARALLEL_AGENTS, 0=off)
[beast-sage] enabled — effort=high, verification overlay + Stop gate + SAGE memory (disable: --no-beast-sage)
[beast-sage] model thinking: off (off|on|subagents) — reasoning OFF by default (enable: BEAST_SAGE_THINK=on)
[beast-sage] vision bridge OFF — decided by BEAST_SAGE_VISION_OFF=1. … (see §4)
[peering] cross-session messaging ON — … (disable: CLAUDE_CODE_UDS_INBOX=0)
```

**Observation:** launcher stderr. Fixtures `beast/startup-banner.txt`, `beast/beast-sage-flags.json`.

**Consequence for Jack:** the beast layer is a **config-gated feature bundle** (recall, telemetry,
board curator, verification agents, parallel workers, thinking) with a master switch
(`--no-beast-sage`) and documented per-feature env toggles. Its **SAGE memory** is wired to a local
HTTP service (`http://127.0.0.1:<port>`, with an `/ui/` dashboard) — the same SAGE substrate.

---

## 2. `remember_fact` — the SAGE record path

`remember_fact` is the model-facing **record** tool for the SAGE/beast layer.

**Observation** (fixture `beast/remember-fact.json`): calling it with a fact returns a **staging**
result, not an immediate write:

> *"Staged (grounding: none). It is committed at the end of this turn if the turn verifies, and
> dropped if it does not. Its specifics were not found in anything this turn actually read or ran,
> so it will be stored WITHOUT corroboration: recallable, but it will not outrank checked
> knowledge. Establish it from a real source (read the file, run the check) and it will rank."*

Record-level `toolUseResult` = `{"staged": true, "grounding": "none", "note": …}`.

**Consequence for Jack:** recording is **turn-scoped and verification-gated** — a fact is staged
during the turn and committed only if the turn verifies; an ungrounded fact commits **without
corroboration** and ranks lower than checked knowledge. This is the recall/record contract the
`jack-beast` layer (plan §5/§7-M7) must reproduce.

**Not reproduced:** the actual SAGE commit/recall round-trip against a live SAGE node (the scratch
env has no wired SAGE); adaptive mid-turn **recall** behavior (banner §1) is not exercised here.

---

## 3. Document bridge — PDF → extracted text (reproduced)

**Observed.** Reading a PDF with the `Read` tool against a **text-only** model gateway: the
observed CLI **extracts the PDF text and injects it at the API send site**, so the model gets text, not
the binary.

Request after the `Read` (fixture `beast/document-bridge.json`):

```
tool_result:  "PDF file read: /tmp/jbeast5/cwd/doc.pdf (595 bytes)"
text block:   "[Attached PDF — extracted text (the local model cannot read PDF binaries directly):]\n\nJACK DOC PROBE 12345\n\x0c"
```

Transcript `toolUseResult` = `{"type":"pdf","file":{"filePath":…,"base64":<raw pdf>}}` (the binary
is kept in the transcript but not sent). The model quoted the extracted text.

**Consequence for Jack:** the document bridge = Read returns a short `"<fmt> file read: <path>
(<N> bytes)"` tool_result, and a **sibling text block** carries the extracted content behind the
banner `[Attached PDF — extracted text (the local model cannot read PDF binaries directly):]`.

---

## 4. Vision bridge — gated by `BEAST_SAGE_VISION_OFF` (partially reproduced)

The banner states the semantics (§1): *"vision bridge OFF — decided by `BEAST_SAGE_VISION_OFF=1`.
Images go to `<model>` as-is; if this endpoint refuses images, they are replaced with a 'vision is
off' note from then on. To use the bridge, unset `BEAST_SAGE_VISION_OFF`."*

**Observed (default, bridge OFF).** Reading a PNG: the image is sent to the model **as-is** as a
base64 `image` content block (`{"type":"image","source":{"type":"base64",…,"media_type":"image/png"}}`);
transcript `toolUseResult` = `{"type":"image","file":{base64,type,originalSize}}`. The text-only
gateway model received it but could not interpret it ("rendered as blank/white").

**Observed (bridge enabled).** With `env -u BEAST_SAGE_VISION_OFF`, the run engaged the **`hunch`**
vision-caption service — `$HOME/.cache/hunch/provision.log` appeared:
`provisioning on 127.0.0.1:<base-port> (<model>, ref v1.6.2)` + a git fetch of
`github.com/ihubanov/hunch`. It then failed (the provisioning pointed at the base-URL override).

**Not reproduced:** the actual **image → caption strip-and-replace** at the send site. The bridge is
**off by default** here and enabling it requires a working hunch endpoint. What **is** pinned: the
toggle + banner semantics, the default (off) behaviour (images sent raw), and that enabling it
engages hunch provisioning.

---

## 5. Wiring summary (for the implementer)

| Crown-jewel piece | Observed | Where |
|---|---|---|
| beast-sage feature bundle + toggles | yes (banner) | §1 |
| SAGE memory wired to a local HTTP service + dashboard | yes (banner) | §1 |
| `remember_fact` staging / grounding / verify-gated commit | yes | §2 |
| adaptive mid-turn recall | banner only | §1 |
| verification agents / parallel workers / board curator / telemetry | banner only | §1 |
| **document bridge** (PDF → extracted text) | **yes** | §3 |
| **vision bridge** (image → caption), gated by `BEAST_SAGE_VISION_OFF` | gate + default behaviour | §4 |

---

## 6. Open questions / not reproduced

- **Live SAGE recall/record** — no wired SAGE node in the scratch env; the SAGE commit/recall
  round-trip (and `recall` behavior) is not exercised.
- **Adaptive mid-turn recall** — the banner describes it; the recall injection into a turn is not
  observed.
- **The vision bridge strip** — not observed (off by default; needs a hunch endpoint) — see §4.
- **`hunch` protocol** — the caption service's API/framing is not captured (only that it is
  provisioned on enable).
- **Verification overlay / Stop gate / judge** — banner-described; the actual judge/verification
  exchange is not observed (`BEAST_SAGE_JUDGE` default off).
- **Board curator** — the Stop sub-agent reconciling the SAGE kanban is banner-described, not
  observed end-to-end.
