# Release artifact pipeline (#100)

The CI that turns a tagged commit into **one shippable artifact**, and the jobs that prove it.

```
build ──▶ dist/jack-<version>-linux-x64.tar.gz (+ .sha256)      [packaging: scripts/release.sh, #99]
           │
           ├─▶ install-smoke   installs + runs it with NO cargo/rustc on PATH, ldd = static
           └─▶ publish         (tags only) uploads it to the generic package registry
```

## Jobs

| Job | When | What |
|---|---|---|
| `build` | default branch, tags, or an MR that changes a packaging input | `bash scripts/release.sh --out dist` → the tarball + digest |
| `install-smoke` | same rules as `build` | extracts the tarball, runs `install.sh`, runs `jack --version` under `env -i` (no toolchain), asserts `ldd` = not dynamic |
| `publish` | **tags only** | uploads the tarball + `.sha256` to the **generic package registry** |

## The one artifact

A consumer (and the **#97 clean-container gate**) installs from a stable URL:

```
$CI_API_V4_URL/projects/:id/packages/generic/jack/<tag>/jack-<tag>-linux-x64.tar.gz
```

`CI_JOB_TOKEN` authorises package publishing, so no extra token variable is required. The
artifact is versioned by the git tag — the tag is the release.

## Operator install path (#113)

A user installs Jack on a clean machine with **one command** against the published artifact —
`bootstrap.sh` (repo root) fetches the URL above, verifies its `.sha256`, unpacks it, and runs
the installer inside the tarball:

```
curl -fsSL https://<gitlab-host>/dreamteam/jack/-/raw/<tag>/bootstrap.sh | \
  JACK_BASE_URL=https://<gitlab-host>/api/v4/projects/<project-id>/packages/generic/jack \
  sh -s -- --version <tag>
```

`bootstrap.sh` assumes **no** layout beyond this page: it builds `$JACK_BASE_URL/<tag>/jack-<tag>-linux-x64.tar.gz`
and delegates to the artifact's own `install.sh`. The **#97 clean-container gate** re-runs only the
**post-fetch** half — install-from-the-unpacked-tarball — because it consumes a local/`JACK_ARTIFACT_URL`
artifact, **not** the registry URL. `install-smoke` drives `bootstrap.sh` against a local server
exposing `dist/` in this same `<tag>/` layout on every packaging MR, which proves the URL
composition and `sha256sum -c` but not reachability of a **published** artifact.

The registry fetch itself was exercised against the **real** registry once, with a throwaway
`0.0.0-smoke` package, under #115 (see `docs/provenance/ci/115-registry-roundtrip.md`). On a
**private** instance the download is auth-gated (`401` unauthenticated) and the web-raw
`bootstrap.sh` URL redirects to sign-in, so the literal command needs an authenticated fetch.

## Relationship to #97 and #99

- **#99** owns the *packaging* (`install.sh`, `scripts/release.sh`, the tarball layout). This
  pipeline consumes it — it does not reimplement it.
- **#97** is the authoritative clean-container gate (a real `debian:bookworm-slim`, no
  toolchain ever installed). `install-smoke` is the cheap in-repo proxy so a broken tarball is
  caught on the MR that breaks it, not only at the out-of-band gate.

## Notes / non-goals

- **Static means musl.** A `x86_64-unknown-linux-gnu` + `crt-static` build still references
  `libnss_files.so.2` and dlopen/ld-linux machinery, so it is not *portably* static; only a
  `--target …-musl` build makes the clean-container gate meaningful (see #99).
- No cross-compile matrix, and no code signing / attestation. An OS matrix is **partial**: on
  every `*release-inputs` pipeline a `macos-arm64` runner builds and smoke-tests
  `jack-<tag>-macos-arm64.tar.gz` (`build-macos`, `bundle-smoke-macos`), while `publish` still
  uploads linux-x64 alone. Witnessed on a **main** push at `25ee401b`: jobs 111963 / 111964
  (pipeline 7058). The tip `6c4e9f05` has no darwin row — its increment was docs-only, so the
  witness rev is `25ee401b`, not "main" (`docs/provenance/ci/357-macos-built-not-published.md`).
