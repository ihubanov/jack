# Judge qualification bench

Jack's memory gate (#436 S3) points SAGE's write gate at a **bundled, local Hunch service**
serving `sage-memory-judge:v16` from `llama-server`. This directory qualifies *that exact
stack* before it ships: the runner starts the pinned `llama-server`, the bundled `hunch.pyz`
HTTP service, and scores the labelled seed set through `POST /v1/judge`.

## Provenance

`qualify.py`, `metrics.py` and `pairs/*.jsonl` are copied verbatim from SAGE's own
`bench/judge-qualify` at the commit Jack pins in `sage-version.lock`
(`l33tdawg/sage@96c297521ea5790029f1d0dffca0087db402d6e6`, Apache-2.0). They are the
publisher's method and the publisher's dataset; do not edit them to make a run pass. A
divergence from the upstream numbers is a finding to report, not a fixture to fix.

The check wordings in `qualify.py` mirror SAGE's `internal/hunch/checks.go`; bump
`CHECKS_VERSION` there and here together if the wording ever changes.

**Declared divergence — the timeout patch.** `qualify.py` carries one Jack-side change on top of
the vendored copy, marked `JACK PATCH` in its module docstring: a per-request timeout retries the
item once, then records it as `UNMEASURED` and continues instead of aborting the run, and more
than `--max-unmeasured` (default 1) unmeasured items per axis yields `VERDICT: INCOMPLETE` rather
than `QUALIFIED`. The vendored default client deadline was 60 s, below the service's own
`timeout_s x (retries + 1) = 240 s`; that mismatch made a slow-but-healthy answer look like a
backend failure (job 153727, "backend error on s009: timed out"). The patch changes no scoring
code, no threshold and no fixture: the measured rows go through the same metrics. Re-apply it when
syncing a new upstream tag, and do not let a future sync silently drop it.

## What Jack actually sends

SAGE's gate can ask two questions, `lasting` and `supported`. **Jack has no evidence upload**,
so only `lasting` runs in Jack's writes; `supported` is out of scope for the product. The
harness still scores both axes because it qualifies the *serving stack*, not Jack's request
mix — say so when quoting a result.

## Running it

```bash
# start the exact stack (ports are examples; use the bundle's own install)
#   1. llama-server: -m sage-judge-v16-q8_0.gguf --alias sage-memory-judge:v16 \
#                    --host 127.0.0.1 --port 18080 -c 4096 -np 1 --jinja --cache-ram 0
#   2. Hunch:        python3 hunch.pyz serve   (HUNCH_CONFIG -> backend url / model / limits)
python3 bench/judge-qualify/qualify.py --backend hunch --url http://127.0.0.1:8791 \
    --json /tmp/judge-qualify.json
```

A run prints `VERDICT: QUALIFIED ...`, `QUALIFIED BUT NOT USABLE`, `NOT QUALIFIED`, or
`INCOMPLETE` per axis. **The exit status is 0 for every verdict**; a consumer must grade the
output (the CI job does: it requires exactly two `VERDICT: QUALIFIED` lines and zero
`NOT QUALIFIED` / `QUALIFIED BUT NOT USABLE` / `INCOMPLETE` lines, and prints every measured
`UNMEASURED`/`RETRY` line). A timeout is never a verdict: it is retried once, then named as
`UNMEASURED: <axis> <id>` and excluded from that axis's metrics. The report's `unmeasured` list
and `max_unmeasured` limit carry the same fact in the JSON artifact.

## Junk is never accepted

`abstain.py` asks the same `lasting` question about gibberish. A confident pass (`p >= 0.9`)
would let junk into durable memory, so that is the failure it asserts; it prints the measured
band (accepted/held/rejected).

Measured on the exact x86 bundle (2026-11-02): the raw judge does **not** abstain on junk — four
of five samples were confidently rejected (`p` = 0.2120, 0.0318, 0.1074, 0.0686) and one was held
(0.5168). Rejecting junk is the gate's job; the lasting-floor shim is what turns any low score
into a HELD memory rather than a rejected one. Run it against Hunch directly (never against the
shim): it measures the model, not the shim.

```bash
python3 bench/judge-qualify/abstain.py --url http://127.0.0.1:8791
```

## Dependencies

`numpy` (for `metrics.py`). The `hunch` backend uses the standard library only.
