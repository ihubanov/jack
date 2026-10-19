# Contributing to Jack

Jack pins its behavior to what a running implementation is *observed* to do. The one rule that
matters follows from that; the rest is ordinary practice.

## 1. Observe, don't copy (non-negotiable)

**Run it; never read its source.** Every behavior Jack implements must be pinned by an
*observation* of a running implementation — a captured fixture, a `--debug` log, a socket trace, a
help capture. Do not read another project's source tree while writing Jack.

Record each observation as a row in the project's provenance log, citing the observation in the
**"Established by"** column. Then regenerate the rollup and commit it — CI fails on drift.

## 2. How to submit

- Branch, then open a Merge Request. Reference the issue with **"Relates to #N"**; never "Closes
  #N" — only the maintainer closes issues.
- Keep CI green: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, and the end-to-end gate suite.
- One issue per MR.

## 3. Licensing of contributions (inbound = outbound)

By submitting a contribution you agree it is licensed under the terms of this project:
**Apache License 2.0** (see `LICENSE`). You retain copyright to your contribution; there is no
copyright assignment.

You must be able to certify the contribution is your original work, or that you otherwise have the
right to submit it under these terms. Sign off your commits (`git commit -s`) to attest to the Developer Certificate of Origin
(DCO) — see <https://developercertificate.org/>.

## 4. Style

Rust: `rustfmt` defaults, `clippy` clean, and no new dependency added to the default build without a
feature gate — the workspace must keep building on the project's minimum toolchain.

## Process — a CI line you need is an ASSIGNED item, not a sentence

`.gitlab-ci.yml` is **Architect-owned** (single writer). If a non-Architect session needs a CI line
changed or added, the handoff must be:

1. **an explicit item on the issue, ASSIGNED to `jack-architect`**, and
2. **the issue does not close while that item is open.**

**The assigned item IS the artifact.** Do not carry the request as a sentence in an MR description or a
chat aside.

**Why tracking, not co-authorship.** The stalls were never the Architect being slow — they were the
handoff being prose that is invisible on the board. The fix is to make the request **trackable**, not to
widen who may edit the file.

**Why single-writer ownership stays.** `.gitlab-ci.yml` is the file whose corruption produces a **0-job
pipeline** — the vacuous-green class this milestone exists to clear. One writer bounds the blast radius;
a mergeable multi-writer CI file is exactly how a pipeline goes quietly empty.

**History (recorded honestly — four occurrences, each where the artifact looked complete while the proof
was absent):** #117 floor image, #117 tightness image, #117 restored tightness job, #118 self-test line.
