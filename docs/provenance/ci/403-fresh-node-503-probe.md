# Provenance — ci — the fresh-node gate's `/ready` probe discards the 503 body (#403)

The fresh-node activation gate grades `#364`'s hold by reading the node's OWN `/ready` verdict. A
pre-activation node answers `/ready` with **503 + JSON**, which is the node's contract, not a probe
failure (`crates/jack-cli/src/sage_node.rs` states it; jack's own `http_get_json` parses the body
regardless of status). The gate's probe used `urllib.request.urlopen`, which raises before the body
is read, and its generic `except` returned `None` — so `vendored_agent.state` was **always** empty
and the hold arm refused on every host.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The refusal is structural, not per-host.** The gate's trace prints `state=?` beside a populated `height=0/1` from a *different* endpoint, then `FRESH-NODE: REFUSED — no short run exited while the node still reported it was waiting (last state 'unobservable')`. The asymmetry names the endpoint as the defect: `/status` parses (200), `/ready` never does (503). | CI traces, quoted verbatim: p7508 @ `8a65cb0e` job 124354 REFUSED; reproduced on p7520 @ `ab3a99bd` job 124642; and again on !915's p7564 job 126207 (`run 1 … state=?`, `height=0`, REFUSED, exit 1). No reference source read. | — | — |
| 2026-10-30 | **A non-2xx answer with a JSON body is the answer.** The probe now catches `HTTPError` and parses `e.read()`; an unparseable body stays unobservable. The fake node serves a chosen `/ready` status so the 503 shape is exercised as sent as well as parsed. Two new self-test arms grade it: `503+JSON -> state = waiting_for_app_v24` / `is_waiting = yes`, and the control `503+non-JSON -> state = ''` / `is_waiting = no` (an HTML proxy error page must never read as "the node is waiting"). | This branch's `ops/fresh-node-activation-gate.sh --self-test`: **GREEN 25/25 checks, rc=0**. Fail-capability, run against the same self-test with the OLD 2xx-only `get()` spliced back in: `self-test FAIL 503+JSON -> /ready.state = '' (want 'waiting_for_app_v24')` (also `.required`, `is_waiting`), `SELF-TEST FAIL — 3 of 25 check(s) failed`, **rc=1**. The HTML-body control passes in BOTH probes, so the fix cannot over-read a 503. No reference source read. | — | — |
| 2026-10-30 | **Not observed yet (post-merge gates):** a real `waiting_for_app_v24` state read from a fresh home on the CI image, and a darwin row where `FRESH-NODE: REFUSED` becomes a named verdict. The gate must be re-run by CI on a fresh home after this lands; the self-test proves the probe parses what the node sends, not that the node sends it on every host. | Stated as limits; no observation exists yet, so no behavior is claimed for the shipped gate. | — | — |
