# Provenance — ci

Observation-backed provenance for the **ci** area (gates and packaging tooling; governing plan:
`JACK_REWRITE_PLAN.md` §7 M8 and `docs/gates/`). Append-only; add a row for each behavior. Part
of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|

| 2026-10-04 | **Clean-container install gate (#97, design seam; no reference behavior):** a single command runs the #99 release tarball inside ONE stock container (`debian:bookworm-slim`, recorded digest), proves `cargo`/`rustc`/`rustup` and `$HOME/.cargo`/`.rustup` are ABSENT there (PATH scan + `find / -xdev`, judged on the host), runs the artifact's own `install.sh`, then runs the INSTALLED binary by PATH (`jack --version` + one real `-p` turn echoing a fresh runner-minted nonce). PASS = A1–A6 over files the container wrote; a 0-byte/absent artifact FAILS (M5 zero-byte lesson); `--self-test` executes the ELF reader, probe parser, artifact validator and assert engine against positive AND negative samples in CI | authored from the M8 acceptance (`JACK_REWRITE_PLAN.md` §7: "a clean machine installs and runs Jack from one artifact") + §6.2 distribution shape + the M5 blank-capture failure; the artifact contract (#99) is asserted, not assumed | `docs/gates/m8-clean-container-gate.md` §1–§8; `JACK_REWRITE_PLAN.md` §6.2,§7 | — (gate runner `ops/m8_clean_container_gate.py`; `--self-test` is the CI-executable evidence; live run is the architect's) |

| 2026-10-05 | M8 static release artifact + installers (#99): `ops/release.sh` builds a statically-linked `jack` (gnu + `-C target-feature=+crt-static`, or musl) and packages `jack-<version>-linux-x64.tar.gz` (+ `.sha256`) with `install.sh`; `install.sh` installs the **sibling** binary offline (the #97 path) or downloads from the generic package; CI `build` produces the artifact and a no-Rust `install-smoke` job installs and runs it. The build **fails** if the binary carries a `PT_INTERP` segment — the static contract cannot pass vacuously | Packaging is Jack's own design (plan §6.2/§13) — it reproduces **no** reference behavior, so no fixture is owed; the artifact contract is pinned in `docs/release/packaging.md` and the binary's behavior is graded by the conformance gate | `docs/release/packaging.md` | — |

