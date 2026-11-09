# M8 clean-container gate — FAIL on the shipped v0.2.0 artifact (python3 absent)

**Issue:** Relates to #431 · **Fix:** is addressed by #516 · **Area:** `area::ci` · **Run:** 2026-11-07
**Artifact:** the published `v0.2.0` generic-registry tarball (tag commit `c1d651e4`).
**Runner:** `ops/m8-clean-container-gate.sh` → `ops/m8_clean_container_gate.py`, the same runner as
main `f5eb6b43` (the scratch's `run-in-container.sh` is byte-identical to `CONTAINER_SCRIPT` there).
**Design / assertion set:** `docs/gates/m8-clean-container-gate.md`. This page records ONE FAIL; it
is not a gate re-run and it does not modify `docs/gates/m8-clean-container-gate.evidence`.

## Verdict

```
FAIL: installed `jack` did not resolve on PATH after the installer ran
```

The container's verifier wrote no `out/jack.path`, because the install stage died before the runner
reached its `command -v jack` line. This is an **install-time** failure, not a turn failure.

## Environment

| Fact | Value |
|---|---|
| container engine | `docker 23.0.2` |
| image | `debian:bookworm-slim` |
| resolved digest | `debian@sha256:3783cc01769c7b2b1b83a5c5ad96c815348e28ed7da68e2e3687004faa906251` |

The digest is the one the last PASS recorded (`m8-clean-container-gate.evidence:19`). The gate's own
`image: … digest=…` stdout line was not preserved in the scratch; the literal above is the same image
tag resolved on this host at recording time via `docker image inspect`, which returned exactly that
`RepoDigest`. The run's printed-digest line itself is therefore **UNMEASURED** as a run artifact.

## Artifact identity (verified against the registry, not assumed)

| Field | Value |
|---|---|
| tag | `v0.2.0` (annotated; `refs/tags/v0.2.0^{}` = `c1d651e4894853109c1a3920ca9afcebcc03854d`) |
| tag pipeline | `8949` (`ref=v0.2.0`, `sha=c1d651e4`) |
| build job | `183113` (name `build`, `success`) |
| file | `jack-v0.2.0-linux-x64.tar.gz` |
| size | `33,400,295` bytes |
| sha256 | `de57763b847542076c4c703b47d4ee80b24c48dd44cb27ab3ac1fc683ddfc9f5` |

The sha256 matches the registry file record and the shipped `.sha256` sidecar, and re-computed
`sha256sum` over the preserved tarball agrees. The artifact is the bundle-carrying build: the
tarball contains `./hunch.pyz` beside `./jack`, `./sage-gui`, `./install.sh` and `bundle.lock`.

## What the run did and where it stopped

The runner's own `--self-test` is green — the negative controls for an unset endpoint/model (A0) and
a cargo-needing artifact are exercised and rejected; the same suite is the green CI job
`m8-clean-container-gate-selftest` (`183086`, pipeline `8949`). The exact assertion count printed by
the architect's local `--self-test` invocation was not preserved, so it is **UNMEASURED**; the CI
row is the witness for the suite being green.

Inside the container the toolchain-absence probe passed (`out/probe.txt`: `cargo`/`rustc`/`rustup`
all `ABSENT`, `find_hits=NONE`), the installer ran, and then it aborted. `out/install.txt` ends at:

```
jack install: the bundle carries hunch.pyz but python3 was not found on PATH — Hunch requires python3 >= 3.10 (fail, not warn: an absent judge silently degrades memory)
```

The second, independent install (`prefix-recheck`) printed the identical message
(`out/install-recheck.txt`), so the failure is deterministic, not a one-off.

Measured sentinels after the run: `out/` holds only `probe.txt`, `layout.txt`, `jack.extracted`,
`install.txt`, `install-recheck.txt`. There is **no** `out/jack.path`, `out/version.txt`,
`out/endpoint.txt`, `out/turn.txt` or `out/ran`. `prefix/bin/` does contain the already-copied
`jack` and `sage-gui` — the installer copies them before it reaches the python3 check, so their
presence is not evidence the install completed.

The host-side driver lines `PYTHON3-ABSENT` and `INSTALLER_EXIT=1` are **UNMEASURED**: they are not
in the preserved scratch (no host log survived), and they are not emitted by the committed runner,
which prints only its artifact/engine/image header and the container's stdout/stderr. What the
scratch DOES prove is the equivalent, above: the die message in `install.txt` and the absence of
every post-install sentinel.

## Root cause chain

1. The tagged tarball carries `./hunch.pyz` (`bundle.lock`, Hunch pin `v2.1.0`).
2. `debian:bookworm-slim` ships no `python3` (the gate image is deliberately python-free).
3. `install.sh:1120-1122` (blob at `c1d651e4`): when `HUNCH_SRC` is set, `command -v python3 ||
   die "the bundle carries hunch.pyz but python3 was not found on PATH …"`.
4. `die()` is `exit 1` (`install.sh:70`) under `set -eu` (`install.sh:55`), so the container aborts.
5. The runner never reaches `command -v jack > out/jack.path`, so A4 fails with its generic
   "did not resolve on PATH" message — see the diagnosability note below.

**Diagnosability nit.** The A4 message names PATH although the container never ran the
`command -v jack` line; the real cause is one file earlier in `out/install.txt`. A reader who only
sees the verdict would look for a bad `PREFIX`, not for a missing interpreter. The verdict is still
honest (the installed binary genuinely does not resolve), but the message points at the wrong layer.

## Why this never red'd before

The last PASS (`g19953d8`) is dated **2026-10-14** and predates bundle Hunch. The fail-closed
python3 requirement arrived in commit **`3f999780` (2026-10-21, #272)** — "install, pin-check and
health-check the full bundle". Both commits are present in this tree's history. Between them, no
clean-container run of a bundle-carrying artifact was recorded, so the incompatibility surfaced on
the first A5 attempt against the shipped `v0.2.0` artifact rather than at the change that made
python3 fatal.

## Scope — this is NOT an A5 measurement

The gate assigns its nonce only after the install and version stages. Here the container died at the
install stage: **no nonce exists**, the turn stage was never reached, and therefore this run says
nothing about A5, about the model, or about the gateway. The tag pipeline `8949` being green is also
not install evidence: its `m8-evidence-staleness` job (`183133`) proved name + source-sha +
tarball/sidecar consistency only. Neither row is evidence that the artifact installs and runs.

## Ruling

- The fix is addressed by **#516** — ship a pinned, self-contained Python runtime in the linux-x64
  bundle, so the artifact does not depend on a host interpreter.
- The **#272 fail-closed rule stands**: an absent judge silently degrades memory, so a missing
  python3 must fail the install rather than warn. Downgrading `die()` to a warning was rejected.
- The gate image stays python-free: adding `python3` to `debian:bookworm-slim` would test a
  different machine than the one the artifact claims to support.
- `docs/gates/m8-clean-container-gate.evidence` stays byte-identical at the old `g19953d8` PASS
  until `#516` lands and a fresh A5 run produces a new nonce.

## Evidence location

The preserved scratch (tarball, `run-in-container.sh`, `out/`, `prefix/`, `prefix-recheck/`) now
lives at `~/.local/state/jack-fleet/m8-gate-j0avt7my/` (moved off `/tmp`, which is volatile).
