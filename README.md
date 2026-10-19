# Jack

**Jack** is a local-first agentic coding CLI. It runs a self-hosted assistant that drives **local
LLM endpoints** — a vLLM server or any OpenAI-compatible gateway. Your model runs where you run,
and no hosted API key is required. It is written in **Rust** and ships as a single static binary.

Three ideas define Jack's design:

- **Local-first.** Your model runs where you run: a local server, or a gateway you control. Jack
  does not need a hosted API key to work.
- **A harness that remembers.** Jack pairs the terminal session with a built-in **memory and
  learning layer** backed by [SAGE](https://github.com/l33tdawg/sage) — persistent recall, record,
  fitness, and a curator that keeps what it learns. Jack gets better at your work over time instead
  of starting cold every session.
- **A complete agentic surface.** Tools, skills, sub-agents, teams, hooks, MCP servers, a
  scriptable headless mode, and an interactive TUI — the whole harness, in one binary.

> **Status.** Specs, the crates under `crates/`, and the end-to-end gate suite are in place, and a
> static release builds. See the issue tracker for the live state.

## Build & test

```bash
cargo build --workspace                 # default (lean) build
cargo test  --workspace                 # unit + integration tests
cargo fmt --all --check                 # formatting
cargo clippy --workspace --all-targets -- -D warnings
```

Heavier or non-default-toolchain features are gated and off by default (e.g. `live-transport`,
`linux-sandbox`, `webfetch`, `grep-tool`, `tui`); CI builds them on its newer toolchain.

**MSRV: rustc 1.86.** `rust-version` names the lowest toolchain Jack is actually built and tested
on **plainly** (no `--ignore-rust-version`), and it covers **all seven** feature sets:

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
pinned from **both sides** on the same notion: a **plain** build, which is what a user on that
toolchain actually gets. On the `rust:1.86-bookworm` image every set above builds and tests
plainly; on `rust:1.85-bookworm` the default and `live-transport` sets do not (cargo enforces the
declared `rust-version`, and `live-transport` additionally hits the `icu_*` tree's own 1.86).

Bounded transitive pins hold each heavy tree on its last rustc-1.86-compatible line: the `reqwest`
`icu_*` tree in root `[workspace.dependencies]`, and the `tui` / `grep-tool` trees — `instability`,
`encoding_rs`, `globset`, `ignore` — inline in the manifests of `crates/jack-tui` and
`crates/jack-tools`; see the comments there. `msrv-floor` **builds and tests all seven sets** at
the floor, so the seven-set coverage is **re-proven in CI** on every change to the manifests or to
those pins — not a one-time hand measurement.

Recorded **code-level** finding (NOT the declaration): walked with `--ignore-rust-version`, the
code builds at **1.85** for both feature sets and fails at **1.84** (`clap_lex 1.1.1` requires
Cargo's `edition2024`, stabilized in 1.85). That flag lifts cargo's declared-`rust-version` gate,
so it measures the compiler against the code, not the plain-build promise a user gets; the `icu_*`
deps' own 1.86 is why the plain floor sits one above it.

## Install (from a release artifact)

Release builds publish a musl-static tarball (`jack-<version>-linux-x64.tar.gz`) with an
`install.sh`; see [`docs/release/packaging.md`](docs/release/packaging.md).

## Read in this order

1. [`docs/spec/`](docs/spec/) — Jack's behavior specs.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md) — how to contribute, and the observation discipline that
   keeps Jack's behavior pinned to what is actually observed.

## Contributing

Read [`CONTRIBUTING.md`](CONTRIBUTING.md) before you open a Merge Request. Contributions are
accepted under the project's licence (inbound = outbound), with DCO sign-off and no CLA.

## License

Licensed under the terms in [`LICENSE`](LICENSE); see [`NOTICE`](NOTICE) for attribution. Two
candidates are pre-staged under [`licensing/`](licensing/) — **dual MIT OR Apache-2.0** and
**Apache-2.0 only** — awaiting the final pick; `licensing/apply.sh <dual|apache>` installs the
chosen variant at the repo root. Until then the `LICENSE`/`NOTICE`/`CONTRIBUTING.md` files land
with the pick.
