# Contributing to Jack

Jack is a Rust workspace. This file covers what to run before you push, how to open a pull
request, and the conventions a reviewer will hold you to.

## 1. Before you start: build and test locally

You need a stable Rust toolchain. The minimum supported version is declared as `rust-version` in
`Cargo.toml`, and CI compiles at that floor, so a dependency that quietly raises it will fail
there rather than on your machine.

Run these three before you push:

```sh
cargo fmt
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The first two are hard gates: a formatting diff or a lint warning fails the pull request. Run the
third yourself rather than assuming it passes — a reviewer reads your claim that it does.

If you changed a feature-gated path, build with that feature too. The default-feature run does not
compile every cfg arm, so `cargo test --workspace --features jack-tui/tui` is the fuller check.

## 2. Branch and pull request

- Branch off `main` (`git switch -c my-change main`).
- One logical change per pull request. A patch that fixes a bug and also renames a module is two
  pull requests.
- One issue per pull request.
- Open the pull request against `main` on GitHub.

Keep the description short and concrete: what changed, why, and how you tested it. If you made a
judgment call, name the alternative you rejected — it saves a review round trip.

## 3. Reference the issue with "Relates to #N"

Put this line in the pull request body:

```
Relates to #N
```

**Do not use a closing keyword.** `Closes #N`, `Fixes #N`, `Resolves #N` and their variants close
the issue automatically when the pull request merges. Issues are closed by maintainers once the
change has been verified, not by a merge. Use `Relates to #N` and nothing else.

This is the convention that gets broken most often, by a wide margin. Check your pull request body
and your commit messages for it before you push.

## 4. Labels: you do not need to do this

Maintainers apply labels. You do not have to pick one, and a pull request with no labels is not
being ignored. Automated and agent-authored changes are labelled by maintainers so that a human
reviews them.

## 5. The checks that run on your pull request

Two GitHub Actions workflows are involved.

### `.github/workflows/pr-gate.yml`

Runs on every pull request, on pushes to `main`, and on manual dispatch. The Rust jobs run on
`ubuntu-24.04`. The jobs are:

- **fmt** — `cargo fmt --all -- --check`. On a miss it uploads a `rustfmt.patch` artifact so the fix
  can be applied with `git apply`.
- **clippy** — four scoped commands, not one: the default-feature workspace lint
  (`cargo clippy --workspace --all-targets -- -D warnings`); a `live-transport` lint on the three
  crates that were blind to it; a `jack-tui/tui` lint; and `jack-cli` with `tui`, binaries and
  library only. Each scope exists because it once hid a real error.
- **test** — `cargo test --workspace --features jack-tui/tui`, run through a helper that repairs,
  and then refuses to vouch for, a run whose changed crates were served from a stale build cache.
  A second guard fails the job if too few TUI test arms actually executed.
- **msrv-1.86** — compiles the declared feature sets at the minimum supported toolchain, so a
  dependency that raises the floor fails here. On a pull request the test targets compile at the
  floor; the suites themselves are executed on `main`.
- **Seven feature jobs** — `live-transport`, `mcp-remote`, `linux-sandbox`, `webfetch`,
  `grep-tool`, `tui`, `herdr`. Each builds and tests one feature set and nothing else.
- **Two pinned-binary jobs** — build a helper binary and a helper archive from their lock files,
  then verify each reports the version the lock pins. They run first so the artifact jobs consume a
  pinned build rather than whatever the runner happens to have.
- **build (linux-x64 musl)** — produces the shipped static tarball. `install-smoke` and the bundle
  smokes then install and run that tarball — the artifact, not `target/` — the way an outside user
  would.
- **macOS arm64** — a cross-built helper plus `build-macos`, followed by the same install and smoke
  jobs against the macOS artifact.

There is no `paths:` filter on purpose: a required check that does not run reads as green.

### `.github/workflows/windows.yml`

Runs on pushes to `main` that touch the crate sources, the manifests and lock files, or `.github/`,
and on manual dispatch — not on pull requests. It covers `windows-2022` and `windows-2025`:
it builds the pinned helper, runs `cargo build --release --workspace --all-features`, compiles the
`jack-cli` test targets with `--no-run` so a Unix-only test cannot land unnoticed, stages the
bundle, then installs it under both PowerShell 7 and Windows PowerShell 5.1, checks that a
corrupted digest is refused, and runs a smoke turn.

Some checks still run on the pre-migration infrastructure and will move to GitHub Actions. If a
check you expected is absent from your pull request, say so in the description rather than merging
on the assumption that it passed.

## 6. Licensing of contributions (inbound = outbound)

By submitting a contribution you agree it is licensed under the terms of this project:
**Apache License 2.0** (see `LICENSE`). You retain copyright to your contribution; there is no
copyright assignment.

You must be able to certify the contribution is your original work, or that you otherwise have the
right to submit it under these terms. Sign off your commits (`git commit -s`) to attest to the
Developer Certificate of Origin (DCO) — see <https://developercertificate.org/>.

## 7. Observe, don't copy

Jack pins its behavior to what a running implementation is *observed* to do, not to another
project's source. That is a clean-room method and it is not negotiable:

- **Run it; don't read its source.** If you are adding behavior an existing program already has,
  run that program and pin your work to what it actually does — a captured response, a log, a help
  output, a trace. Do not copy its source into Jack, and do not read its source to decide what the
  behavior is.
- **Show the observation.** Record what you saw where a reviewer can check it: the fixture, the
  capture, or the test that asserts the behavior. A behavior claim with no observation behind it is
  a bug waiting to be filed.
- **Copy nothing across.** No source, comments, or identifiers from another project.

## 8. Style

Rust: `rustfmt` defaults, `clippy` clean, and no new dependency in the default build without a
feature gate — the workspace must keep building on the minimum supported toolchain.
