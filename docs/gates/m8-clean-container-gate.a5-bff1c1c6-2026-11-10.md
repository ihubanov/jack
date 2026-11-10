# M8 clean-container A5 re-run on bff1c1c6 — committed gate PASS (#188 workspace-trust + provider-wire runner fix VERIFIED)

**Issues:** Relates to #431 (M8 gate) · **Area:** `area::ci` · **Run:** 2026-11-10
**Artifact:** CI build job `189919` (pipeline `9130`, source `push`, ref `main`) at
sha `902245966d9ced9b6403acf807c0278e2dd12caf`.
**Runner:** `ops/m8-clean-container-gate.sh` → `ops/m8_clean_container_gate.py` taken from the
**merge sha bff1c1c6** (the merge of !1250, `spec/431-m8-runner-trust-provider`), not from a working
tree.
**Design:** `docs/gates/m8-clean-container-gate.md`. This page records an A5 re-run; it does **not**
modify `docs/gates/m8-clean-container-gate.evidence`.

## Verdict

**Committed M8 gate — PASS** on the committed runner. The previous A5 re-run
(`a5-91505c97-2026-11-10.md`) failed the gate at the live turn because the committed runner then
(a) never issued `jack --trust-workspace` (#188) and (b) defaulted to the binary's anthropic wire,
which 401s against this OpenAI-only vLLM.

Both gaps are now closed by the committed runner itself, proven with no hand-adding of steps:

```
trust:    jack --trust-workspace  -> "jack: trusted /work (recorded in /root/.jack/trusted-workspaces.json)"
provider: JACK_PROVIDER=openai-compat  -> out/provider.txt = "provider=openai-compat"
turn:     jack -p "<prompt>"      -> out/turn.txt = "M8-9dc25a414071" (nonce echoed alone)
verdict:  M8 CLEAN-CONTAINER GATE: PASS   (GATE_RC=0)
```

The minted nonce is **`M8-9dc25a414071`**; A5 is satisfied by the nonce alone (post-#122 assertion),
read from `out/turn.txt` on the host. The gate was run exactly as committed — no step was added around
it.

## Why the artifact is job 189919 and not a build of bff1c1c6

`bff1c1c6` is a docs/ops merge and creates **no `build` job**: `build` uses `rules: *release-inputs`,
so it is created only for a tag, a Draft MR labelled `run-build`, or a release-input path change.
bff1c1c6's tree differs from the last `main` build sha `90224596` by exactly five files, none of them
on the release surface. Measured directly:

```
$ git diff --name-status 90224596 bff1c1c6
A  docs/gates/m8-clean-container-gate.a5-91505c97-2026-11-10.md
M  docs/gates/m8-clean-container-gate.evidence
M  docs/gates/m8-clean-container-gate.md
M  ops/m8-clean-container-gate.sh
M  ops/m8_clean_container_gate.py
```

No `crates/`, `Cargo.*`, `install.sh`, `bundle.lock` or `.gitlab-ci.yml`. Therefore job 189919's
binary was compiled from the same crate source that bff1c1c6 carries (the five changed files are
docs/ops, none of them compiled), so it is the artifact for bff1c1c6's source tree: the A5 subject is
**job 189919's binary + the `ops/m8-*` runner at bff1c1c6** — the runner change is the thing under
test, which is exactly the irreducible case the evidence-drift design exists for. No tag was created
and no release action taken.

## Environment

| Fact | Value |
|---|---|
| host | `jetson-agx-orin` (aarch64; NVMe staging under `~/Documents`, never the 57 G eMMC) |
| engine | `docker 29.1.1` |
| container userland | `linux/amd64` — required because the artifact is `linux-x64`; user-mode `qemu-x86_64` binfmt was registered for the run (`tonistiigi/binfmt --install amd64`) and **removed afterwards** (`--uninstall amd64`; `uname -m` in an amd64 container then returns `exec format error`, confirming removal) |
| image | `debian:bookworm-slim` |
| resolved digest | `debian@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc` (amd64) |
| python3 in image | **ABSENT** (`out/host_python.txt` = `ABSENT`) |
| gateway | `http://127.0.0.1:8080`, vLLM, served model `Qwen/Qwen3.8-27B` |
| provider | `openai-compat` (selected explicitly; `M8_PROVIDER`/`JACK_PROVIDER`) |

The qemu layer bridges the aarch64 kernel to an amd64 userland; the artifact, the installer and every
binary it runs are genuine x86_64. Install/PATH/turn semantics are unaffected by emulation.

## Artifact identity

| Field | Value |
|---|---|
| pipeline | `9130` (iid 6258, source `push`, ref `main`, sha 90224596); the pipeline itself is `canceled` (superseded), but its `build` job succeeded and the artifact is live |
| build job | `189919` (`build`, success, 237.7 s, finished 2026-11-10T02:07:47Z; artifacts expire 2026-11-17T02:07:39Z) |
| artifact zip | `artifacts.zip`, `96,882,459` bytes (downloaded via `get-artifact.sh 189919`) |
| file | `jack-v0.2.0-g902245966d9c-linux-x64.tar.gz` |
| size | `96,885,841` bytes |
| sha256 | `ae2d864369881493f36af4f7d11b15b7deaef2094c8c620cbe3222fca6b93f7c` (matches the shipped `.sha256` sidecar) |
| embedded short g-hash | `g902245966d9c` (quoted literally; width is clone-dependent) |

## What the run measured — transcribed from the kept scratch `out/`

```
out/trust.txt        jack: trusted /work (recorded in /root/.jack/trusted-workspaces.json)
                     trust=OK
out/endpoint.txt     endpoint_set=yes
out/provider.txt     provider=openai-compat
out/turn.txt         M8-9dc25a414071          (nonce echoed alone; A5)
out/ran              OK
out/jack.path        /work/prefix/bin/jack
out/version.txt      jack 0.2.0
out/host_python.txt  ABSENT
out/bundled_python.txt  Python 3.12.16
out/judge.exit       0
out/probe.txt        path_cargo=ABSENT path_rustc=ABSENT path_rustup=ABSENT
                     cargo_home=ABSENT rustup_home=ABSENT find_hits=NONE
```

The gate's own summary lines:

```
judge: AVAILABLE via bundled Python 3.12.16 (host python3 ABSENT, #516)
image digest (recorded): debian@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc
artifact sha256 (recorded): ae2d864369881493f36af4f7d11b15b7deaef2094c8c620cbe3222fca6b93f7c
nonce echoed: M8-9dc25a414071
M8 CLEAN-CONTAINER GATE: PASS
GATE_RC=0 END 2026-11-10T03:08:41Z
```

`out/turn.err` carries only non-fatal advisories on this clean image: no semantic embedding tier, no
managed reranker, and `Hunch judge UNAVAILABLE` (no calibrated verdict within 20000 ms). These are the
same advisories the healthy supplementary turn produced in the prior record; they do not gate A5.

## Precondition — pipeline for the merge sha

Pipeline `9135` (iid 6263) at bff1c1c6 created 2026-11-10T02:57:57Z, **final status `success`**
(observed 2026-11-10T03:10:18Z): **18 of 18 jobs success** — including the two build-stage rows
`m8-evidence-drift` (190168, success 234 s) and `m8-evidence-staleness` (190169, `allow_failure: true`,
success 217 s — it did **not** red), and `.post gate-verdict` (190170, success 76 s). No `build` row
(release-inputs rule). Main green is the licence for this record.

## Ruling / follow-ups

- **The !1250 runner fix is VERIFIED on the committed gate** against a clean x86_64 artifact in a
  python-free `debian:bookworm-slim`: workspace trust is recorded and the OpenAI-compatible provider
  wire is selected, so the live turn reaches A5 and mints `M8-9dc25a414071`. The #188 trust gap and
  the provider-wire gap that made the prior record's gate red are both closed by the committed runner.
- `docs/gates/m8-clean-container-gate.evidence` is **unchanged** by this record. Its nonce/image pair
  is regenerated only by the evidence tooling; this page is an A5 re-run record, not a regeneration.
- **This MR is a record only.** No `ops/` file is modified here — the `ops/m8-*` changes already
  landed in bff1c1c6 via !1250; this change adds this page alone.

## Evidence location

On `jetson-agx-orin`:
`/home/sniffski/Documents/jack-fleet/a5-bff1c1c6/`
— the tarball and `.sha256` (`dist/`), the verbatim bff1c1c6 runner (`runner/ops/`), `run-gate.sh`,
`gate.log`, and the kept scratch `tmp/m8-gate-39k39074/` with `out/` and `prefix/`. The key `out/`
files are transcribed above.
