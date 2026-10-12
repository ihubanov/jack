# Jack

**Jack** is a clean-room, from-scratch reimplementation of a local-first agentic coding CLI: a
self-hosted assistant that drives **local LLM endpoints** (vLLM / OpenAI-compatible gateways)
instead of a hosted cloud API. It is written in **Rust** and ships as a single static binary.

What makes Jack **more than a reimplementation** is **beast / beast-sage** — Jack's built-in
**memory and learning layer**, a behavioral harness backed by [SAGE](https://github.com/l33tdawg/sage):
persistent recall, record, fitness, and a curator that keeps what it learns. It is the one part of
Jack that is **original work** (there is no reference to reproduce it from), it is **core and ships
in the public repo**, and it is why Jack gets better at your work over time instead of starting cold
every session. See [`JACK_REWRITE_PLAN.md`](JACK_REWRITE_PLAN.md) §0.

Jack is a **behavioral reimplementation**. It reproduces the observable behavior of the
`claude-local` fork (originally derived from Anthropic's proprietary Claude Code CLI) *without
reusing any of that source*. The reference is used only as a source of **observed behavior** —
captured wire traffic, CLI help text, and specs — never as code. The clean-room rule is
machine-checked: `conformance/gates/ip-provenance/` fails if any provenance row rests on the
reference source tree. See [`JACK_REWRITE_PLAN.md`](JACK_REWRITE_PLAN.md) §2 and
[`docs/provenance.md`](docs/provenance.md).

> **Status: M0–M8.** Specs, the conformance suite, and the crates under `crates/` are in place;
> the M8 milestone (packaging, licence, clean-container gate) is the last with open work. See the
> GitLab board for the live state.

## Build & test

```bash
cargo build --workspace                 # default (lean) build
cargo test  --workspace                 # unit + integration tests
cargo fmt --all --check                 # formatting
cargo clippy --workspace --all-targets -- -D warnings
bash conformance/run.sh                 # replay the golden fixtures against the built binary
```

Heavier or non-default-toolchain features are gated and off by default (e.g. `live-transport`,
`linux-sandbox`, `webfetch`, `grep-tool`, `tui`); CI builds them on its newer toolchain.

**MSRV: rustc 1.86.** `rust-version` names the lowest toolchain Jack is actually built and
tested on **plainly** (no `--ignore-rust-version`), and it covers **all seven** feature sets —
not only the two the floor job first exercised (#124):

```bash
cargo build -p jack-cli                                    # default
cargo build -p jack-cli     --features live-transport
cargo build -p jack-cli     --features tui
cargo build -p jack-sandbox --features linux-sandbox
cargo build -p jack-tools   --features webfetch
cargo build -p jack-tools   --features grep-tool
cargo build -p jack-mcp     --features remote-transport    # the `mcp-remote` set
```

Each set is also `cargo test`ed at the floor. The floor is **measured, not aspirational**, and
pinned from **both sides** (#117) on the same notion: a **plain** build, which is what a user
on that toolchain actually gets. On the real `rust:1.86-bookworm` image every set above builds
and tests plainly; on `rust:1.85-bookworm` the default and `live-transport` sets do not (cargo
enforces the declared `rust-version`, and `live-transport` additionally hits the `icu_*` tree's
own 1.86).

Bounded transitive pins hold each heavy tree on its last rustc-1.86-compatible line: the
`reqwest` `icu_*` tree in root `[workspace.dependencies]` (#111), and the `tui` / `grep-tool`
trees — `instability`, `encoding_rs`, `globset`, `ignore` (#124) — inline in the manifests of
`crates/jack-tui` and `crates/jack-tools`; see the comments there. `msrv-floor`
now **builds and tests all seven sets** at the floor, so the seven-set coverage is **re-proven in
CI** on every change to the manifests, the floor job, or those pins (#124) — not a one-time hand
measurement.

Recorded **code-level** finding (NOT the declaration): walked with `--ignore-rust-version`, the
code builds at **1.85** for both feature sets and fails at **1.84** (`clap_lex 1.1.1` requires
Cargo's `edition2024`, stabilized in 1.85). That flag lifts cargo's declared-`rust-version`
gate, so it measures the compiler against the code, not the plain-build promise a user gets; the
`icu_*` deps' own 1.86 is why the plain floor sits one above it.

## Install (from a release artifact)

Release builds publish a musl-static tarball (`jack-<version>-linux-x64.tar.gz`) with an
`install.sh`; see [`docs/release/packaging.md`](docs/release/packaging.md).

## Read in this order

1. [`JACK_REWRITE_PLAN.md`](JACK_REWRITE_PLAN.md) — the plan of record: goals, clean-room rules,
   target architecture, phases M0–M8, the GitLab execution model, and the dev-team roster.
2. [`docs/provenance.md`](docs/provenance.md) — the clean-room evidence trail (thin index → per-area
   provenance; see also [`docs/provenance-corpus-audit.md`](docs/provenance-corpus-audit.md)).
3. [`docs/spec/`](docs/spec/) — behavior specs, [`conformance/`](conformance/) — the gate fixtures.

## Contributing

Read [`CONTRIBUTING.md`](CONTRIBUTING.md) before you open a Merge Request — above all, the
clean-room rule (**run the reference; never read its source**) and the per-issue provenance
discipline. Contributions are accepted under the project's licence (inbound = outbound), with DCO
sign-off and no CLA.

## License

Licensed under the terms in [`LICENSE`](LICENSE); see [`NOTICE`](NOTICE) for attribution. Two
candidates are pre-staged under [`licensing/`](licensing/) — **dual MIT OR Apache-2.0** and
**Apache-2.0 only** — awaiting the final pick; `licensing/apply.sh <dual|apache>` installs the
chosen variant at the repo root. Until then the `LICENSE`/`NOTICE`/`CONTRIBUTING.md` files land
with the pick.
