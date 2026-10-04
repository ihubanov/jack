# Contributing to Jack

Jack is a **clean-room** reimplementation of a reference command-line agent. The single most
important rule follows from that; the rest is ordinary practice.

## 1. The clean-room rule (non-negotiable)

**Run the reference; never read its source.** Every behavior Jack implements must be pinned by an
*observation* of the running reference — a captured fixture, a `--debug` log, a socket trace, a help
capture. Do not read the reference tree while writing Jack.

Record each observation as a row in `docs/provenance/<area>/<issue>-<slug>.md`, citing the
observation in the **"Established by"** column. Then run `ops/provenance-build.sh` and commit the
regenerated rollup — CI fails on drift.

The claim is machine-checked: `conformance/gates/ip-provenance/run.sh` fails if any row rests on the
reference source. Run it before you push.

## 2. How to submit

- Branch, then open a Merge Request. Reference the issue with **"Relates to #N"**; never "Closes
  #N" — only the maintainer closes issues.
- Keep CI green: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, and the conformance suite.
- One issue per MR.

## 3. Licensing of contributions (inbound = outbound)

By submitting a contribution you agree it is licensed under the terms of this project:
**MIT OR Apache-2.0** (the recipient's choice of either). You retain copyright to your contribution;
there is no copyright assignment.

You must be able to certify the contribution is your original work or is otherwise compatible with
these terms. Sign off your commits (`git commit -s`) to attest to the Developer Certificate of Origin
(DCO) — see <https://developercertificate.org/>.

## 4. Style

Rust: `rustfmt` defaults, `clippy` clean, and no new dependency added to the default build without a
feature gate — the workspace must keep building on the fleet's minimum toolchain.
