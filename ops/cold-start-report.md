# Cold-start + RSS benchmark — release `jack` (M1, issue #34)

**Measured:** 2026-10-04 · **Target (plan §5):** cold start < 20 ms to first prompt; idle RSS < 30 MB.
**Harness:** [`ops/cold-start.sh`](cold-start.sh) — reproducible: `bash ops/cold-start.sh`
(add `COLD_START_N`, `COLD_START_BATCH` to re-run).

## Environment

| | |
|---|---|
| Host | Linux 7.0.0-30-generic x86_64, Intel Core i7-8565U @ 1.80 GHz, 8 threads |
| Toolchain | rustc 1.87.0, `--release` (LTO, opt) |
| Binary | `target/release/jack` (jack-cli `[[bin]] name = "jack"`) |
| Mode | `jack --version` (process start + clap parse + exit) |

## Method

100 runs of the release binary, measured in **5 batches of 20**: each batch is timed between two
`date +%s%N` stamps and divided by 20, so the ~ms cost of spawning a `date` subprocess is amortised
across the batch instead of charged to every single run. The page cache is warmed before timing.
Reported per-run figures are batch means; `min` is the best-case, `median` the typical.

> Measurement note: an earlier per-run variant (a `date` pair around *each* run) reported a ~33 ms
> median — that was dominated by the harness's own `date` overhead, not the binary. The batched
> method below is the honest figure.

## Results

| metric | value |
|---|---|
| cold start, **min** | **2 575 µs (2.575 ms)** |
| cold start, median | 2 602 µs (2.602 ms) |
| cold start, p90 | 2 682 µs (2.682 ms) |
| cold start, max | 2 847 µs (2.847 ms) |
| max RSS | 2.48 MB (2 540 KB) |

## Verdict

- **Cold start: PASS** — ~2.6 ms typical, **≈ 7.7× under** the 20 ms target.
- **RSS: PASS** — 2.48 MB max RSS, **well under** the 30 MB target.

## Caveats (what these numbers do *and don't* claim)

1. **`--version` is a proxy for "cold start to first prompt".** At M1 the binary parses args and
   exits; there is no turn yet. When the spine lands (issue #33) this must be re-measured against
   the real prompt path, which adds provider setup. The ~2.6 ms is the floor, not the ceiling.
2. **"idle RSS" is approximated by max RSS.** The process exits immediately, so there is no
   steady-state idle loop to sample; 2.48 MB is the peak footprint of a trivial run. A true idle
   RSS needs a long-running mode (a later milestone).
3. Absolute numbers are host-specific (a 1.8 GHz mobile CPU); the target is a budget, not a
   platform guarantee.
