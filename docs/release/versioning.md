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

`scripts/release.sh` **derives** the version; it never hardcodes one:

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
4. Run `ops/version-gate.sh` (and `bash scripts/release.sh --print-version`) — both must be green.

That is the whole bump: one manifest line, the lock, the changelog. The gate fails if that stops
being true.

## Proposal: how a real release version is cut (#687)

Today the version moves only when someone remembers to move it, and nothing ties a shipped
artifact to a decision — which is the same gap that let every main build call itself `jack 0.2.0`
alongside the `v0.2.0` tag. The stamp (#687) fixes *identifying* a build; this fixes *choosing* its
number. Proposed, for the operator to rule on:

1. **One release = one version, cut from a green `main`.** No release branch. The version is bumped
   in a commit of its own on `main` (`chore: release 0.3.0`), carrying only the manifest line, the
   refreshed lock, and the CHANGELOG section promoted from `## Unreleased` to `## [0.3.0] — <date>`.
2. **The bump follows the least-significant user-visible change since the last tag**, per the
   policy above — minor for a capability, patch for a fix. Determined by the operator at cut time,
   not by commit-message convention (no automated semantic-release: half of Jack's work is
   behavioural parity, which no `feat:`/`fix:` prefix describes honestly).
3. **Tag the release commit `v<version>`** — the tag stays the trigger, and it must point at the
   commit whose `Cargo.toml` already carries that version, so the artifact named from the tag and
   the version compiled into the binary can never disagree.
4. **The release build must not report `unknown`.** `scripts/release.sh` sets `JACK_BUILD_COMMIT`,
   `JACK_BUILD_DATE` and `JACK_BUILD_DIRTY`; a tagged build additionally exports
   `JACK_BUILD_DIRTY` as unset, so a release that reports `unknown` or `-dirty` is a failed cut,
   not a cosmetic wart. This is the one new mechanical check proposed here, and it belongs in
   `ops/version-gate.sh`: a release build whose stamp is not `<sha> <date>` fails.
5. **`CHANGELOG.md` is written at cut time from the `Unreleased` section**, which is kept current as
   changes land (it already is). No backfilling.

The open question for the operator is the release *cadence* (per milestone vs. per fixed interval);
the mechanics above hold either way.

## Non-coverage

The gate checks *propagation and naming* — that the version lives in one place and the artifact name
follows it. It cannot tell whether the chosen number is semantically right for the change; that is a
judgement made here, in `CHANGELOG.md`, and at review.
