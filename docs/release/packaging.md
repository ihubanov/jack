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
| `sage-gui` | the pinned SAGE node |
| `hunch.pyz` | the Hunch dynmem judge (a Python zipapp) |
| `python-runtime.tar.gz` | the judge's own pinned CPython (`python-build-standalone` `install_only`, #516), pruned of unneeded development trees |
| `THIRD-PARTY-LICENSES/python.LICENSE` | the bundled CPython's PSF-2.0 text, extracted from `python/lib/python3.12/LICENSE.txt` |
| `bundle.lock`, `sage-version.lock`, `ops/*` | the shipped pins and their check scripts |

The judge's interpreter is a release asset pinned by full URL + sha256 in `bundle.lock`
(`PYTHON_RUNTIME_*`). The `build` job verifies that upstream download; `scripts/release.sh`
re-verifies it, prunes the tree (see `docs/provenance/ci/516-bundled-python.md` for the set),
re-packs it deterministically, and records the derived digest in the artifact's `bundle.lock`
as `PYTHON_RUNTIME_STAGED_SHA256`. `install.sh` verifies the shipped bytes against that key
(falling back to `PYTHON_RUNTIME_SHA256` for a non-pruned bundle), extracts it to
`<prefix>/lib/jack/python`, and `jack-hunch` prefers it. The **host's** `python3` is only a
fallback for legacy artifacts — the linux-x64 bundle neither needs nor touches it (#516).

### 1.2 Static-linkage contract

`file jack` reports an ELF 64-bit executable; `ldd jack` reports
`not a dynamic executable` (or `statically linked`); `readelf -d` shows **no `NEEDED`,
`RPATH`/`RUNPATH` or `SONAME`**; and `readelf -l` shows **no `PT_INTERP`** segment. The
binary starts on any Linux x86-64 with **no program interpreter, no dynamic loader, and
no Rust toolchain** on the host. `scripts/release.sh` **fails the build** if a `PT_INTERP`
segment is present, so the contract cannot pass vacuously.

**"No interpreter" is not the same as "self-contained" — the libc matters.**

- **Shipped route (M8 decision, #99): `x86_64-unknown-linux-musl` — musl-static.** musl has
  its own resolver and `iconv` and never `dlopen`s NSS, so the binary references **no host
  shared object**: `libnss_*` and `ld-linux` are **absent**, `ldd` reports `statically
  linked`, and `readelf -d` shows no `NEEDED`. `scripts/release.sh` defaults to this target and
  **fails the build** if a musl artifact still contains a `libnss_*`/`ld-linux` string.
- Non-default option: `x86_64-unknown-linux-gnu` + `-C target-feature=+crt-static` —
  **glibc-static** (observed: Debian GLIBC 2.36). It has no loader to start, but it still
  carries glibc's `dlopen` machinery and resolves names/locales at runtime through the host:
  `getaddrinfo` on a **hostname** `dlopen`s `libnss_files.so.2`/`libnss_dns.so.2` from the
  same glibc version (embedded warning: *"Using 'dlopen' in statically linked applications
  requires at runtime the shared libraries from the glibc version used for linking"*), and
  iconv uses host `gconv` modules. That is why it is **not** the shipped artifact — the #97
  clean-container gate must measure a binary that depends on no host shared object. Select it
  explicitly with `--target x86_64-unknown-linux-gnu`.

The filename's `linux-x64` is OS+arch and is independent of libc. **The shipped default is
musl**; the gnu route is opt-in only.

Build gap: the musl route needs the rust target (`rustup target add
x86_64-unknown-linux-musl`) and a musl C cross-compiler for `ring`'s C/asm (`musl-tools` /
`x86_64-linux-musl-gcc`). `rust:1-bookworm` does not ship one; the CI `build` job installs
`musl-tools` (`apt-get`) and the target before calling `scripts/release.sh`.

## 2. How to build it

```
scripts/release.sh [--version V] [--target TRIPLE] [--out DIR]
```

- `--version` defaults to `$CI_COMMIT_TAG`, else `v0.1.0-g<short-sha>`.
- **default `$TRIPLE` is `x86_64-unknown-linux-musl`** (the shipped libc); pass
  `--target x86_64-unknown-linux-gnu` for the non-default glibc-static route.
- writes `dist/jack-<version>-linux-x64.tar.gz` and `.sha256`.
- building runs `cargo build --release --workspace --all-features --target $TRIPLE`; the
  shipped binary is the **all-features** build (same feature set the conformance gate uses),
  so `--invoke-tool`, WebFetch/Grep and the `tui` shell are present.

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

Online, **one command** (#113) — `bootstrap.sh` fetches the *published* artifact, verifies its
digest, unpacks it, and runs the `install.sh` **inside** the artifact (so the offline sibling
path above is the one that actually installs):

```
curl -fsSL https://<gitlab-host>/dreamteam/jack/-/raw/<tag>/bootstrap.sh | \
  JACK_BASE_URL=https://<gitlab-host>/api/v4/projects/13/packages/generic/jack \
  sh -s -- --version <tag>
```

`bootstrap.sh` (repo root) adds only the fetch step: the URL it builds is exactly #100's
generic-package layout (see `pipeline.md`), and the installer it runs is the one #99 ships in
the tarball — no second registry layout, no re-implementation. The base URL is
`JACK_BASE_URL`/`--base-url` because the built-in default is redacted for publication (#106);
`--from <tarball|dir|url>` installs a local artifact with **no network and no base URL**, which
is the path `install-smoke` exercises in CI.

(The published generic-package layout and the URL form were #100's deliverable, and #100 is
closed: the `publish` job has run and this project's registry holds `jack/v0.2.0` —
`jack-v0.2.0-linux-x64.tar.gz` plus its `.sha256`, uploaded from pipeline 8949 (2026-11-07).
#97 may therefore consume the published URL; what #115 proved was the round-trip against a
throwaway `0.0.0-smoke` package, not against `v0.2.0` (see **Authentication** below). The
`build` CI job artifact remains the same file with the same contents.)

**Authentication.** On this **private** instance the artifact download is auth-gated: an
unauthenticated `GET` of the generic-package URL returns `401`, and the web-raw `bootstrap.sh`
URL (`/-/raw/<tag>/…`) redirects an unauthenticated `curl` to sign-in (`302`). The one command
above therefore needs an authenticated fetch; `bootstrap.sh` itself only adds the download step
and sends no credentials. The published path was exercised against the **real** registry once,
with a throwaway `0.0.0-smoke` package, under #115
(`docs/provenance/ci/115-registry-roundtrip.md`); `install-smoke` continues to prove only the
**local-layout** path.

**First run in a directory: trust it once.** A successful install does not touch trust, so the
first turn refuses in a directory Jack has not been told to trust — deliberately, since the session
is not started until that directory is trusted. On an interactive terminal the first run asks
(default **no**); a non-interactive run (`-p`, or no terminal) prints the named refusal and exits
without reading stdin. Record the current directory and exit:

```
cd <your-project> && jack --trust-workspace
```

Trust is stored in Jack's config home — `$HOME/.jack/trusted-workspaces.json` by default — so a
fresh `HOME` starts empty. That is exactly the shape of an isolated clean-install verification:
every directory it runs a turn in needs this line first. It is a **trust decision about that
directory** (Jack may read, edit and execute files there), not an install step — run it per
workspace, deliberately, and never from a shell profile or installer that would trust future
directories unreviewed.

**On a shared host an isolated install runs without the operator's model sidecars (#509, #540).**
Jack's node serves a reranker on loopback `8082` and a memory judge on `11434`, and both ports are
**device-wide** — "something answers" is never evidence that the process belongs to *this* install.
The only witness is a live `rerankd.pid` / `ollamad.pid` under this install's own SAGE data root,
which SAGE writes only for a sidecar it spawned. An isolated install (a scratch `HOME`, a `--from`
source install) has no such record, so a port that answers is another instance's service: Jack
refuses it, never adopts it, never signals it, and never starts a second engine. The install still
succeeds and recall still works — without the rerank tier (RRF ordering is kept) and without the
judge gate. That is the intended outcome, not a failure, and it is announced rather than silent:

```
jack: SAGE's managed Ollama could not be prepared — the memory judge may not run: ignoring SAGE's
managed Ollama at http://127.0.0.1:11434 — it is owned by another instance: no live pid record at
<SAGE data root>/ollamad.pid under this install's SAGE data root <home>

jack: SAGE's managed reranker is not serving — recall keeps RRF ordering: ignoring SAGE's managed
reranker at <url> — it is owned by another instance: no live pid record at
<SAGE data root>/rerankd.pid under this install's SAGE data root <home> (sidecar log <path>)
```

Both are printed without any flag: the judge line when the node reports its memory gate ON, the
reranker line whenever the port answers with no record here. With `--debug` the same two reasons
also appear as `jack-judge:` and `jack-rerank:` lines.

There is no per-install port offset and no refusal to install: on a shared host, sharing the
operator's services is the thing to avoid, and resolving the sidecar as foreign is how Jack avoids
it. The ownership contract is `docs/spec/sage/sage-ownership.md` §2; the reranker's tier rules,
including that an ordinary `~/.jack/sage` install is refused the same way, are in
`docs/spec/sage/sage-rerank-tier.md` §2.

## 4. Digest handoff to #97

The gate consumes exactly:

- **name:** `jack-<version>-linux-x64.tar.gz`
- **digest:** the contents of `jack-<version>-linux-x64.tar.gz.sha256`
  (`sha256sum -c jack-<version>-linux-x64.tar.gz.sha256` must pass)
- **CI artifact:** job `build`, path `dist/*.tar.gz` (+ `.sha256`)
- **run proof (in-CI):** job `install-smoke` extracts the artifact, runs `install.sh`, and
  asserts `jack --version`, static linkage, and **no `libnss_*`/`ld-linux` reference** — all
  **under `env -i`** (cargo/rustc absent from `PATH`) — the in-repo proxy for #97's
  out-of-band clean-container run.

## 5. Held / not covered

- **libc pinned by decision (M8): musl-static is shipped.** The `--gnu` + `crt-static`
  glibc-static route remains available non-default (its NSS/`dlopen` caveat is documented in
  §1.2) but is **not** the artifact #97 measures. Build gap: the musl route requires
  `rustup target add x86_64-unknown-linux-musl` and `musl-tools` (C cross-compiler for
  `ring`); the CI `build` job installs both. A developer building locally needs the same.
- `cargo-dist` / `cargo-binstall` (plan §6.2 names them as alternatives) are **not** wired:
  they target GitHub Releases, while the plan's CI row pins the GitLab generic package
  (`jack-<tag>-linux-x64.tar.gz`). `install.sh` is the chosen installer. Held until a spec
  pins `cargo-dist`.
- macOS artifacts are **built but not published**: on every `*release-inputs` pipeline
  `build-macos` (on the `macos-arm64` runner, `--target aarch64-apple-darwin`) builds
  `jack-<tag>-macos-arm64.tar.gz`, and `bundle-smoke-macos` installs it under `env -i` and
  executes the bundled `sage-gui` against the shipped pin check. Witnessed on a **main** push at
  `25ee401b` (pipeline 7058): `build-macos` job 111963 and `bundle-smoke-macos` job 111964, both
  `success`, so this paragraph is a measurement rather than a plan — the current tip has no
  darwin row because its increment was docs-only (`docs/provenance/ci/357-macos-built-not-published.md`).
  Nothing uploads them —
  `publish` uploads only `dist/jack-*-linux-x64.tar.gz` and `dist/*.tar.gz.sha256`
  (`.gitlab-ci.yml` `publish:`), so the registry carries linux-x64 alone and the shipped route
  in §1 is unchanged. Windows artifacts are built and installed by the GitHub Actions workflow
  (`.github/workflows/windows.yml`: `jack-windows-<arch>.zip` + `install.ps1`), which is
  advisory and produces no GitLab row; Windows is not part of the GitLab release line, and the
  runtime gaps are tracked on #365. Code signing remains out of scope for M8 (plan §6.3 targets
  Linux first).


## Publication — consume the EXPORT, do not mirror this repo

The publish surface is the **export tree** produced by `ops/publish-export.sh` (a `git archive HEAD` snapshot with the `ops/publish-exclude.txt` paths pruned) — **not a push or mirror of this repository.** A mirror ships this history and the excluded paths (`.claude-local/**`, `ops/shift-log.md`) regardless; a later `git rm` does not un-ship them. So a publication repo must be seeded **from the export**, which carries no prior history.

This is now **enforced mechanically** by `ops/publish-push.sh <remote>` (#126). It seeds the target's initial commit from a **freshly built** export (built at run time — a stale directory is refused) and refuses, with a named reason and a non-zero exit, unless **all** of: (1) `ops/publish-gate.sh` is GREEN on that fresh export; (2) the target has **no history** yet; (3) the remote does **not** resolve to this repository or one of its remotes. `ops/publish-push.sh --self-test` proves each refusal is real (clean path GREEN; stale export, non-empty target and self-remote each RED) against local throwaway bare repos, and runs in CI (`publish-push-selftest`). It never publishes on its own: it acts only when invoked explicitly with a remote — no default remote, no auto-push. **Publication itself remains operator-reserved (#112).**
