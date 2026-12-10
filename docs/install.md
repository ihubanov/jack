# Installing Jack from a release

`.github/workflows/release.yml` attaches two tarballs to a GitHub Release, each
beside its own `.sha256`:

| artifact | platform |
| --- | --- |
| `jack-<version>-linux-x64.tar.gz` | Linux x86-64, musl-static |
| `jack-<version>-macos-arm64.tar.gz` | macOS on Apple silicon |

Those two are the published artifacts. **Windows is not one of them.**

## 1. Download the asset for your platform

Take the tarball *and* its `.sha256` from the same release — either a `vX.Y.Z`
tag, or the rolling pre-release named `main`, rebuilt from the tip of `main` and
so newer than the last tag. The `<version>` in the filename is derived from
`git describe --tags` by `scripts/release.sh`; in a published tree, which carries
no tags, it comes from the `VERSION` file the export writes beside `Cargo.toml`.

## Upgrading, and what happens to an older install

```bash
./install.sh                       # follows the latest release, no --version needed
```

The installer reads the version already at the prefix and refuses to step
*backwards*: a download older than what is installed stops with the installed
version named, and `--force` performs the downgrade. Equal versions reinstall,
which is how a repair run works.

From a source checkout the same command works: `install.sh` prefers the release
named by `JACK_RELEASE_REPO` (default `github.com/ihubanov/jack`) and needs no
token.

## 2. Verify the checksum

Both tools read the `<hex>  <name>` line the release publishes. Run each in the
directory you downloaded into:

```bash
sha256sum -c jack-<version>-linux-x64.tar.gz.sha256          # Linux (GNU)
shasum -a 256 -c jack-<version>-macos-arm64.tar.gz.sha256    # macOS (BSD)
```

Each prints `<name>: OK` on a match and fails on a mismatch — never install from
a tarball that did not verify.

## 3. Unpack and run the installer

The tarball's root *is* the bundle: `install.sh` sits beside the `jack` binary,
so installing needs no network and no Rust toolchain.

```bash
mkdir jack-bundle
tar -xzf jack-<version>-linux-x64.tar.gz -C jack-bundle
./jack-bundle/install.sh --prefix "$HOME/.local"
```

The binary lands at `<prefix>/bin/jack`; `--prefix` defaults to `~/.local`.
`install.sh --help` lists the rest of its interface (`--version`, `--from`,
`--base-url`, `--print-slug`, `-h`), and it is POSIX `sh`, so it runs unchanged
on macOS. Run it from the unpacked tarball rather than piping it from the
network path — that path needs a package base URL, a sibling binary does not.
Local model tiers are off by default: `JACK_EMBED_LOCAL=fetch` opts into the
pinned embedder, `JACK_RERANK=fetch` / `JACK_RERANK_CUDA=skip` the reranker.

## Configure the endpoints and features

Jack needs an OpenAI-compatible model endpoint, and optionally embeddings and reranking for
memory. [recommended-settings.md](recommended-settings.md) has the full env file: endpoints, the
memory judge, and the features the maintainers run with. Save it as `~/.config/jack/env`
(`chmod 600`) and load it from your login profile:

```bash
echo '[ -r ~/.config/jack/env ] && . ~/.config/jack/env' >> ~/.profile
```

## 4. First run

Jack only starts a session in a directory you have trusted. Record it once:

```bash
cd <your-project> && jack --trust-workspace
```

## macOS and Windows

The macOS arm64 bundle **does not carry the bundled judge**: the pinned
interpreter for that shape is older than 3.10, which `install.sh` refuses by
design. Linux x86-64 is the platform with the complete bundle.

Windows is a GitHub Actions **workflow artifact only**:
`.github/workflows/windows.yml` builds `jack-windows-x86_64.zip` with
`install.ps1`, checks the install, and uploads the zip as a workflow build
artifact (retained 14 days, downloadable from the run). No release publishes it,
so there is no published Windows installer; Windows support covers build and
install only.

To run Jack on a Windows PC today, use WSL2 and the Linux x86-64 release:
[install-windows.md](install-windows.md) is a step-by-step guide.

For a step-by-step macOS install (memory, embeddings and reranking included), see
[install-macos.md](install-macos.md).
