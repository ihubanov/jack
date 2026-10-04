# Release artifact + install contract (M8)

**Owner:** jack-core (#99 static binary + installers; #100 artifact pipeline)
**Consumers:** #97 clean-container install gate, #100 release pipeline
**Status:** M8. Reproduces **no reference behavior** — packaging is Jack's own (plan §6.2, §13).

This page is the single pinned contract between the thing that **builds** the release
artifact (#99/#100) and the gate that **installs and runs it** (#97). Nothing else is
assumed; if a builder or gate needs a name, path, or digest, it is written here.

## 1. Artifact

One file, one tarball:

```
jack-<version>-linux-x64.tar.gz        # the artifact
jack-<version>-linux-x64.tar.gz.sha256 # its digest (sha256sum format)
```

`<version>` is the release tag (e.g. `v0.1.0`) when building a tag; on a branch it is
`v0.1.0-g<short-sha>`. The filename shape matches plan §6.2/§13
(`jack-<tag>-linux-x64.tar.gz`). `<version>` never contains `/`.

### 1.1 Contents (flat, no top-level directory)

| Path | What |
|---|---|
| `jack` | the statically-linked Linux x86-64 binary |
| `install.sh` | the installer (same file as repo-root `install.sh`) |
| `LICENSE`, `NOTICE` | included when present at the repo root |

### 1.2 Static-linkage contract

`file jack` reports an ELF 64-bit executable and `ldd jack` reports
`not a dynamic executable` (or `statically linked`). The binary carries **no**
`PT_INTERP` and needs **no** libc, no interpreter and no Rust toolchain on the host.
`ops/release.sh` fails the build if a `PT_INTERP` segment is present, so the contract
cannot pass vacuously.

Link route: `x86_64-unknown-linux-gnu` + `-C target-feature=+crt-static` (default), or
`x86_64-unknown-linux-musl` when a musl C cross-compiler is installed. Both produce a
static binary; the filename's `linux-x64` is OS+arch and is independent of libc.

## 2. How to build it

```
ops/release.sh [--version V] [--target TRIPLE] [--out DIR]
```

- `--version` defaults to `$CI_COMMIT_TAG`, else `v0.1.0-g<short-sha>`.
- writes `dist/jack-<version>-linux-x64.tar.gz` and `.sha256`.
- building runs `cargo build --release --workspace --all-features --target $TRIPLE` with
  the static flag; the shipped binary is the **all-features** build (same feature set the
  conformance gate uses), so `--invoke-tool`, WebFetch/Grep and the `tui` shell are present.

## 3. How to install it (#97 handoff)

Offline, from the unpacked artifact — no network, no cargo, no rustc:

```
tar -xzf jack-<version>-linux-x64.tar.gz -C jack-art
JACK_VERSION=<version> ./jack-art/install.sh --prefix /usr/local
jack --version          # -> jack 0.1.0
```

`install.sh` installs the **sibling** `jack` binary when it sits next to the script (the
tarball layout), so the clean-container gate needs only `tar` + the artifact. With
`--from <url|tarball>` or `--version` + a network it fetches from the generic package
registry instead.

Online, one line:

```
JACK_VERSION=<version> \
  sh -c "$(curl -fsSL https://gl-dcnf-rwn.infosec-consult.com/api/v4/projects/13/packages/generic/jack/<version>/install.sh)"
```

(The published generic-package layout and the URL form are #100's deliverable; this page
pins the names so #100 and #97 agree. Until #100 publishes, #97 should consume the
`build` CI job artifact — same file, same contents.)

## 4. Digest handoff to #97

The gate consumes exactly:

- **name:** `jack-<version>-linux-x64.tar.gz`
- **digest:** the contents of `jack-<version>-linux-x64.tar.gz.sha256`
  (`sha256sum -c jack-<version>-linux-x64.tar.gz.sha256` must pass)
- **CI artifact:** job `build`, path `dist/*.tar.gz` (+ `.sha256`)
- **run proof (in-CI):** job `install-smoke` extracts the artifact on a **no-Rust** image
  (`debian:bookworm-slim`), runs `install.sh`, and asserts `jack --version` plus
  static linkage — the in-repo proxy for #97's out-of-band clean-container run.

## 5. Held / not covered

- `cargo-dist` / `cargo-binstall` (plan §6.2 names them as alternatives) are **not** wired:
  they target GitHub Releases, while the plan's CI row pins the GitLab generic package
  (`jack-<tag>-linux-x64.tar.gz`). `install.sh` is the chosen installer. Held until a spec
  pins `cargo-dist`.
- macOS/Windows artifacts, aarch64, and code signing are out of scope for M8 (plan §6.3
  targets Linux first).
