# M8 clean-container A5 re-run on the artifact for 91505c97 — #516 install fix VERIFIED; gate red at the live turn (workspace-trust)

**Issues:** Relates to #431 (M8 gate) and #516 (pinned CPython in the bundle) · **Area:** `area::ci` · **Run:** 2026-11-10
**Artifact:** CI build job `189383` (pipeline `9118`, source `push`, ref `main`) at
sha `91505c97382e31b7cd3dfcff5abddb04f66542f3` — the merge of `jack-core/516-bundled-python`.
**Runner:** `ops/m8-clean-container-gate.sh` → `ops/m8_clean_container_gate.py` taken from the
**merge sha** (91505c97), not from a working tree.
**Design:** `docs/gates/m8-clean-container-gate.md`. This page records an A5 re-run; it does **not**
modify `docs/gates/m8-clean-container-gate.evidence` (that file's nonce/image pair is only valid from
a clean gate PASS).

## Verdict

**#516 INSTALL POINT — PASS.** The artifact installs on a python-free `debian:bookworm-slim`, and the
shipped `jack` resolves on PATH. This is the exact assertion that failed in
`m8-clean-container-gate.fail-2026-11-07.md`.

**Committed M8 gate — FAIL, at the live turn only**, because the harness never trusts the workspace
(#188):

```
FAIL: container sentinel 'ran' missing: install/run did not complete (exit 1; turn.err tail:
jack: this directory is not recorded as trusted: /work | jack: refusing to start a session here — no
provider or tool set is built until it is trusted. | jack: to trust it and continue, run: cd /work &&
jack --trust-workspace)
```

Every assertion before the turn passed: artifact build, static-x86_64 ELF, toolchain-absence,
install, version, PATH, and the #516 bundled-judge probes.

### The three results, kept separate

| Layer | Result | Witness |
|---|---|---|
| INSTALL — the #516 point | **PASS** | `out/host_python.txt`=ABSENT, `out/bundled_python.txt`=Python 3.12.16, `out/judge.txt`=SELFTEST PASSED, `out/jack.path`, `out/version.txt`, `out/install.txt` |
| Committed M8 gate — live turn | **FAIL** (gate-runner staleness, #188) — A5 **UNMEASURED**, no nonce | `out/turn.err` trust refusal |
| Supplementary trust-enabled turn (same container) | **PASS** — real nonce `M8-26719753f534` | `out/turn-openai.txt` |

The committed-gate A5 is **UNMEASURED**: its turn never executed and no nonce was minted. The nonce in
the third row came from a supplemental run that adds the harness steps the committed runner omits; it
is not a gate PASS.

## Environment

| Fact | Value |
|---|---|
| host | `jetson-agx-orin` (aarch64; NVMe staging under `~/Documents`, never the 57 G eMMC) |
| engine | `docker 29.1.1` |
| container userland | `linux/amd64` — required because the artifact is `linux-x64`; the Jetson kernel is aarch64, so user-mode `qemu-x86_64` binfmt was registered for the run (`tonistiigi/binfmt --install amd64`, non-persistent) |
| image | `debian:bookworm-slim` |
| resolved digest | `debian@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc` |
| python3 in image | **ABSENT** (`out/host_python.txt` = `ABSENT`; `command -v python3` = none) |

The qemu layer bridges the aarch64 kernel to an amd64 userland; the artifact, the installer and every
binary it runs are genuine x86_64. Install/PATH semantics are unaffected by emulation.

## Artifact identity

| Field | Value |
|---|---|
| pipeline | `9118` (source `push`, ref `main`, sha 91505c97) |
| build job | `189383` (`build`, success, 847 s) |
| file | `jack-v0.2.0-g91505c97382e-linux-x64.tar.gz` |
| size | `96,872,768` bytes |
| sha256 | `ba141c0b3129ddc06e8f194ece1bd6ed772c2162ba515bd7bce93c7e17d5a4d6` (matches the shipped `.sha256` sidecar) |
| bundle | `./python-runtime.tar.gz` present; `bundle.lock` pins CPython 3.12.16 (`x86_64-unknown-linux-gnu`, staged sha256 `16e782d4…`), hunch v2.1.0 (`ebf1974…`), sage-gui v11.25.4 (`dca0a1cd…`) |

## What the run measured — the #516 fix (PASS)

Read from the kept scratch (`out/`), these are the committed gate's own #516 probes:

```
out/probe.txt           cargo/rustc/rustup ABSENT; find_hits=NONE
out/host_python.txt     ABSENT
out/bundled_python.txt  Python 3.12.16
out/bundled_python.marker  yes
out/judge.txt           SELFTEST PASSED: one round-trip against the in-process stub
out/judge.exit          0
out/jack.path           /work/prefix/bin/jack
out/version.txt         jack 0.2.0
```

`out/install.txt` shows the installer completing where !1231 died:

```
jack install: installed the bundled Python runtime to /work/prefix/lib/jack/python (221236 KiB installed)
jack install: installed the bundled Hunch judge (hunch.pyz) to /work/prefix/lib/jack/hunch.pyz
ok:   jack jack 0.2.0
ok:   sage-gui sage-gui v11.25.4 (commit dca0a1cd…)
ok:   python runtime Python 3.12.16
ok:   hunch hunch v2.1.0+ebf1974…
bundle-health-check: PASS: bundle healthy — jack, sage-gui, hunch and the judge all answered
jack install: installed jack 0.2.0 to /work/prefix/bin/jack
```

The !1231 die line (`the bundle carries hunch.pyz but python3 was not found on PATH`) no longer
fires: `install.sh` selects the bundle's own `python-runtime.tar.gz` and falls back to a host
`python3` only when that tree is absent.

## The live turn (A5) — gate FAIL, but satisfiable

The committed gate runs `jack -p "$PROMPT"` in `/work` and hits the #188 first-run refusal. The
91505c97 runner issues no `jack --trust-workspace`, so the gate cannot reach A5 on any current
artifact.

A supplementary run against the **same installed prefix in the same container**, adding only the two
missing steps, minted a real nonce:

```
jack --trust-workspace
    -> jack: trusted /work (recorded in /root/.jack/trusted-workspaces.json)
JACK_PROVIDER=openai-compat       # the default is anthropic-wire; this gateway is OpenAI-compatible
jack -p "Reply with exactly this token and nothing else: M8-26719753f534"
    -> exit 0, response "\n\nM8-26719753f534"   (strips to exactly the nonce)
```

So the artifact's live turn is healthy; A5 is reachable once the workspace is trusted and the provider
wire matches the gateway. This supplementary nonce is **not** a committed-gate PASS and is not written
to `m8-clean-container-gate.evidence`.

Recorded explicitly: **committed-gate A5 = UNMEASURED** (no nonce minted); **supplementary A5 =
PASS** (nonce `M8-26719753f534`, obtained before the `qemu-x86_64` binfmt registration was removed).

## Ruling / follow-ups

- **#516 is VERIFIED FIXED** on a python-free clean image: install, PATH resolution, version, bundled
  interpreter, bundled judge and bundle health all pass.
- **The M8 runner's `CONTAINER_SCRIPT` is stale** and must be updated before the gate can PASS:
  1. record workspace trust (`jack --trust-workspace`, or a pre-seeded `trusted-workspaces.json`)
     before the turn (#188); and
  2. select the provider wire and forward the endpoint/key the gateway needs (`JACK_PROVIDER`; and
     `JACK_JUDGE_URL` / `JACK_JUDGE_API_KEY`, because the artifact now provisions a one-token judge
     whose URL defaults to `127.0.0.1:8791`, the embedder port).
- `docs/gates/m8-clean-container-gate.evidence` is unchanged.
- **This MR is a record only.** No `ops/` file is modified here: the gate-runner staleness is a
  distinct finding and its fix (the `CONTAINER_SCRIPT` changes above) belongs to a separate change
  under #431, not to this record.

## Evidence location

On `jetson-agx-orin`:
`/home/sniffski/Documents/jack-fleet/a5-91505c97/evidence/m8-gate-43ul2cdf/`
— the tarball, `run-in-container.sh`, `run-gate.sh`, `run-turn-trusted.sh`, `gate.log`, `out/`,
`prefix/`. The key `out/` files are transcribed above.
