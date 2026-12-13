# Provenance — install — #87 libgomp guard on minimal images

The bundled reranker engines carry `NEEDED libgomp.so.1` (GCC's OpenMP runtime). Minimal images —
fresh Ubuntu 24.04, WSL2, Alpine — do not ship it, so `llama-server` dies at launch with
`libgomp.so.1: cannot open shared object file`. The only place it surfaces is `rerankd.log`, which an
operator has no reason to open, so the reranker was silently dead and recall quietly fell back.

**The `vitals` half landed and the `install.sh` half was lost.** Commit `39f7c110e`
("feat(#859): warn on the missing OpenMP runtime and add a vitals row", on `origin/main`) added both:
`libgomp_resolvable` / `libgomp_package_line` / `libgomp_note` in `install.sh` plus the
`LibgompPresent` vitals row. A later single-parent commit, `e5b85ae0e`, rewrote `install.sh` from a
stale base and dropped all 17 gomp lines wholesale.

Measured on this tree:

| Commit | `grep -c -i gomp install.sh` |
|---|---|
| `e5b85ae0e^` | 17 |
| `e5b85ae0e` | 0 |
| `origin/main` | 0 |

So `vitals.rs` still promises in its own doc comment that "`install.sh` now warns about it up front"
while the script contains nothing, and `docs/gates/m8-clean-container-gate` records that the #859
warning was never covered by a clean-container PASS. This fragment restores the lost half.

**The guard is never fatal.** The tier is optional, so a miss prints the distro's own install command
and marks the reranker DEGRADED; the install continues and exits 0. `install.sh` runs under `set -eu`
(line 63), so the note is written to be safe there — `libgomp_resolvable && return 0` cannot abort
under `set -e` because its exit status is consumed by `&&`.

`apk` is added to the manager set (apt / dnf / apk / pacman) rather than left to the generic tail,
because Alpine and the container images that inherit it are exactly the minimal-distro case.

**Observed**, in `--rm` containers on the aarch64 host, `ubuntu:24.04`, guard functions sourced
straight out of the patched `install.sh`:

| Arm | `ldconfig` libgomp | `libgomp_resolvable` | Printed line | Guard under `set -eu` |
|---|---|---|---|---|
| no `libgomp1` | 0 hits | rc=1 | `sudo apt install libgomp1` | warned, did not abort |
| `apt install libgomp1` | 1 hit (`/lib/aarch64-linux-gnu/libgomp.so.1`) | rc=0 | — | silent |

End-to-end on the unmodified image, the real script:

```
jack install: WARNING: the OpenMP runtime (libgomp.so.1) is missing.
jack install: the local reranker links it and will fail to start without it.
jack install: install it with: sudo apt install libgomp1
jack install: continuing — the reranker is DEGRADED, not failed; nothing else is affected.
...
jack install: installed  to /tmp/j87-prefix/bin/jack
INSTALL-EXIT=0
```

The positive arm end-to-end, on an image with `libgomp1` installed — the guard is silent, the install
completes, and the engine the guard is about actually links and starts:

```
=== ldd on the engine (libgomp must show a => path, not 'not found'):
	libgomp.so.1 => /lib/aarch64-linux-gnu/libgomp.so.1 (0x0000ffff9c430000)
=== launching the engine
ENGINE-ALIVE pid=1942
0.00.003.438 I srv  llama_server: initializing ...
0.00.022.568 I srv    load_model: loading model '.../bge-reranker-v2-m3-Q8_0.gguf'
0.02.856.466 I cmn          init: llama threadpool init, n_threads = 12
```

Not exercised: the fetch arms of this run went to the network, so the `--from DIR` offline path
printed its own "the offline source carries no … engine archive" notices and was not what installed
the engines. A first attempt also omitted `JACK_RERANK=fetch`, which left `OFFLINE_TIERS=1`, installed
no engines and made `ldd` run against an empty variable — so that run proved the warning but nothing
about linkage. Both are noted so the next reader does not repeat them.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | `install.sh` warns before the reranker fetch when the loader cannot find `libgomp`, printing the host package manager's own command (apt/dnf/apk/pacman), and continues with the reranker degraded rather than failing | `git log -S'libgomp_note' -- install.sh` names `e5b85ae0e`, whose parent holds 17 gomp lines and whose own tree holds 0. Container arms above (`--rm`, `ubuntu:24.04`): miss → rc=1 + apt line + no abort under `set -u`; `libgomp1` installed → rc=0 + silent. Full script run prints the warning and exits 0, and with `libgomp1` present the fetched engine resolves `libgomp.so.1` and stays up | — | — |
