# Versioning policy (Jack)

The version has **one** source of truth and the shipped artifact's name follows it. This page is the
policy; `ops/version-gate.sh` (CI job `version-gate`) enforces the two mechanical properties.

## One source of truth

`version` lives **only** in the root manifest, `Cargo.toml`:

```toml
[workspace.package]
version = "0.2.0"
```

Every crate inherits it:

```toml
[package]
version.workspace = true
```

No crate may carry its own `version = "…"`. `ops/version-gate.sh` fails if any does (#139: ten crates
once hardcoded `0.1.0`, so a workspace bump silently moved only five of them). A crate that
genuinely needs an independent version must say why in a comment and be exempted here — none does.

## The artifact name follows the version

`ops/release.sh` **derives** the version; it never hardcodes one:

1. `--version V` wins (an explicit override);
2. else `$CI_COMMIT_TAG` (the release trigger — a tag is what cuts a release);
3. else `v<workspace.version>-g<short-sha>` (a dev build: `v0.2.0-g1a2b3c4`).

`--print-version` prints the resolved version with no build — the seam the gate uses. The gate proves
derivation by **perturbation**: it sets `[workspace.package].version` to a sentinel in a throwaway
copy and asserts `release.sh` follows it. A value-comparison would pass the pre-fix tree by
coincidence (the literal happened to equal the manifest); perturbation cannot.

## The numbering policy

Jack is **0.x** and follows semantic versioning, applied as:

- a **user-visible behaviour change** (a new capability, or a change to what an existing one does)
  bumps the **minor** (`0.1 → 0.2`);
- a **fix** with no user-visible behaviour change bumps the **patch** (`0.2.0 → 0.2.1`);
- the **tag is the release trigger** — nothing ships without one; `publish`/`build` are tags-only.

There is no pre-1.0 instability licence here: a minor bump is still a promise that nothing a user
relied on was removed without a note in `CHANGELOG.md`.

## Bumping

1. Set `version` in `Cargo.toml` `[workspace.package]`.
2. Refresh `Cargo.lock` (any `cargo` resolve; e.g. `cargo metadata --format-version 1 >/dev/null`).
3. Add a `CHANGELOG.md` entry.
4. Run `ops/version-gate.sh` (and `bash ops/release.sh --print-version`) — both must be green.

That is the whole bump: one manifest line, the lock, the changelog. The gate fails if that stops
being true.

## Non-coverage

The gate checks *propagation and naming* — that the version lives in one place and the artifact name
follows it. It cannot tell whether the chosen number is semantically right for the change; that is a
judgement made here, in `CHANGELOG.md`, and at review.
