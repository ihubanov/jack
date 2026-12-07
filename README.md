# Jack

Most coding agents forget everything the second you close the terminal. Jack doesn't.

It runs on whatever model you point it at... your own vLLM box, a gateway you control,
anything OpenAI-compatible. No hosted API key. One static binary, written in Rust.

What it does that the others don't:

- **Tiny requests. No /compact. Ever.** Jack doesn't resend your whole history every turn.
  It sends what the turn needs, orders of magnitude less context per request, and folds the
  rest on the wire instead of throwing it away. Sessions with thousands of messages just keep going.
- **It remembers.** Every session feeds a memory layer ([SAGE](https://github.com/l33tdawg/sage)).
  Open the project tomorrow and Jack already knows what you tried, what broke and what worked.
- **Hunch.** The quick calls (which search result, which memory matters, is this goal actually
  met) get made by Hunch, off the main loop, so the model spends its tokens on the work.
- **Squire built in.** Drives a real browser or an Android device (Playwright + Appium) out of
  the box. It can even co-drive the browser you're looking at.
- **Done means done.** Jack checks its own work before it says it's finished: the tests, the CI
  run, the thing you actually asked for.
- **A second pair of eyes.** A background companion watches the session and steps in when the
  main loop drifts or starts going in circles.
- **Moves in with your setup.** `jack takeover` pulls in the agents, skills and hooks you already
  have from other CLIs.
- **Your terminal, with attitude.** Dense, fast, colour-coded... built by someone who never really
  left the command line. Open it once and you'll get it.

Install: [Linux](docs/install.md) · [macOS](docs/install-macos.md) · [Windows](docs/install-windows.md) ·
[the settings we actually run with](docs/recommended-settings.md)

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

`jack-cli`'s `default` feature set is **empty** (`crates/jack-cli/Cargo.toml:15`), so the two
commands above are a *lean* build and a *reduced* test run: a plain `cargo test --workspace`
compiles **13 of `jack-cli`'s integration test files to nothing** — 12 behind
`#![cfg(feature = "live-transport")]` and `interactive_startup.rs` behind `#![cfg(feature = "tui")]`
— and exits green without running them and without saying so. Add `--all-features` to both to
exercise the whole suite, and say which feature set a result is for when quoting one.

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

Each set also builds at the floor **with every target compiled**: `msrv-floor` runs
`cargo build --all-targets` per set, so the lib, the bins and the unit and integration tests are
all held to 1.86 — the test targets matter because a `[dev-dependencies]` edge can carry its own
higher `rust-version`. The floor is **measured, not aspirational**, and
pinned from **both sides** on the same notion: a **plain** build, which is what a user on that
toolchain actually gets. On the `rust:1.86-bookworm` image every set above builds
plainly; on `rust:1.85-bookworm` the default and `live-transport` sets do not (cargo enforces the
declared `rust-version`, and `live-transport` additionally hits the `icu_*` tree's own 1.86).

Bounded transitive pins hold each heavy tree on its last rustc-1.86-compatible line: the `reqwest`
`icu_*` tree in root `[workspace.dependencies]`, and the `tui` / `grep-tool` trees — `instability`,
`encoding_rs`, `globset`, `ignore` — inline in the manifests of `crates/jack-tui` and
`crates/jack-tools`; see the comments there. `msrv-floor` re-proves the seven-set coverage on every
change to the manifests or to those pins, so it is **proven in CI**, not a one-time hand
measurement. It is **compile-only on every pipeline shape** (#309): the declaration promises a
toolchain a user can *build* on, and running the suites on 1.86 would re-answer a question the
stable-toolchain jobs already answer on the same tree, because no test here is
toolchain-conditional. Dropping that execution takes ~21 minutes off a run; the coverage it could
look like it was adding only exists when a stable job is missing, so each of the seven suites is
executed by a **named** stable job — `test`, `feature-live-transport`, `feature-tui`,
`feature-linux-sandbox`, `feature-webfetch`, `feature-grep-tool`, `feature-mcp-remote`. What a
release proves is unchanged: a tag pipeline builds *and* tests all seven sets at 1.86
before `publish` ships it. (#309)

Recorded **code-level** finding (NOT the declaration): walked with `--ignore-rust-version`, the
code builds at **1.85** for both feature sets and fails at **1.84** (`clap_lex 1.1.1` requires
Cargo's `edition2024`, stabilized in 1.85). That flag lifts cargo's declared-`rust-version` gate,
so it measures the compiler against the code, not the plain-build promise a user gets; the `icu_*`
deps' own 1.86 is why the plain floor sits one above it.

## Install (from a release artifact)

Release builds publish a musl-static tarball (`jack-<version>-linux-x64.tar.gz`) with an
`install.sh`; unpack the tarball and run that script to install.

**Platforms.** Linux x86-64 and macOS arm64 are the two published artifacts: both are built and
attached to a GitHub Release by `.github/workflows/release.yml`, each beside its own `.sha256`.
Neither is uploaded to the GitLab registry, so a release asset is the download path — see
[`docs/install.md`](docs/install.md) for the asset name, the checksum step and the install.

The Windows build runs in a **GitHub Actions** workflow (`.github/workflows/windows.yml`), not
GitLab CI: it produces `jack-windows-x86_64.zip` with `install.ps1` and uploads it as a **workflow
build artifact** only (retained 14 days, downloadable from the run). No release publishes it, so
there is no published Windows installer — Windows support covers build and install only for now —
supply an OpenAI-compatible model endpoint. The bundled judge is not in the macOS or Windows
artifact yet.

**First run: trust the workspace once.** A session starts only in a directory recorded as trusted.
On an interactive terminal the first `jack` run in an untrusted directory asks — default **no**;
without a terminal (or under `-p`) it does not ask, it refuses, naming the directory and the fix.
To record the current directory as trusted and exit:

```bash
cd <your-project> && jack --trust-workspace
```

The record lives in Jack's config home — `$HOME/.jack/trusted-workspaces.json` by default — so a
fresh `HOME` starts with an empty list, and every directory an isolated install runs a first turn
in needs this line first. It is a **trust decision about that directory** (Jack can read, edit and
execute files there): make it deliberately, per workspace, and do not add it to a shell profile or
an install script that would trust every future directory without review.

## Security

Command confinement is **opt-in and Linux-only**. `JACK_SANDBOX=1` (or `true`/`yes`/`on`) confines
every command the `Bash` tool runs — mount/pid/net namespaces, Landlock over the session's roots,
and seccomp syscall filtering — and the tool result names each layer's real state. It is **off by
default**: unset, commands run unconfined. The release bundle compiles the backend in; a source
build without the `linux-sandbox` feature (the default) refuses under `JACK_SANDBOX=1` instead of
running bare. Where the kernel denies unprivileged user namespaces the
namespace layer (and with it network denial) stays off while Landlock and seccomp still apply; there
is no macOS or Windows backend, and asking for confinement there refuses to run rather than running
bare. Network reach is reported separately from the layers: `allow_network: false` denies sockets at
the kernel, which is what the `Bash` tool asks for, so a confined command has no network. A host
allow-list (`allow_hosts`, #355) exists as policy data, and `jack-sandbox` can report the resulting
reach mode — but **no client consults the list yet**, and nothing shipped sets it, so it narrows no
egress today. Wiring a caller to honour it is tracked on #355.

## Read in this order

1. [`docs/AGENTIC_HARNESS_SPEC.md`](docs/AGENTIC_HARNESS_SPEC.md) — the harness design
   specification.
2. [`CONTRIBUTING.md`](CONTRIBUTING.md) — how to contribute, and the observation discipline that
   keeps Jack's behavior pinned to what is actually observed.

## Contributing

Read [`CONTRIBUTING.md`](CONTRIBUTING.md) before you open a pull request. Contributions are
accepted under the project's licence (inbound = outbound), with DCO sign-off and no CLA.

## License

Licensed under the terms in [`LICENSE`](LICENSE); see [`NOTICE`](NOTICE) for attribution.
