# Installing Jack on macOS (Apple silicon)

Jack runs natively on macOS on Apple silicon (M1 and later) using the macOS arm64 release.
This guide takes a Mac to a working Jack with memory (SAGE), embeddings and reranking. A
person or an agent can follow it step by step; every step ends with a check.

Everything here is per user: each macOS account has its own Jack install, state and settings.
No administrator rights are needed.

## What you need

- A Mac with Apple silicon on a current macOS release (tested on macOS 15; `uname -m` prints `arm64`). Intel Macs are
  not supported by the published bundle.
- About 1 GB free disk for Jack and its memory store.
- An OpenAI-compatible **model endpoint** Jack can reach (a hosted API or your own server).
  Jack runs no language model locally in this setup.
- Optional but recommended: an OpenAI-compatible **embeddings endpoint** and a TEI-compatible
  **rerank endpoint** (`POST /v1/rerank`). Without embeddings, memory recall is keyword-only.

## 1. Check the machine

```bash
uname -m            # must print arm64
sw_vers -productVersion
```

**Check:** `arm64`.

## 2. Download and verify the release

Download the macOS arm64 tarball **and** its `.sha256` from a release (see
[install.md](install.md)), into a new folder:

```bash
mkdir -p ~/jack-dl && cd ~/jack-dl            # put both downloaded files here
shasum -a 256 -c ./*.sha256                   # must print: OK
```

If you downloaded with a web browser, macOS marks the files as quarantined. Clear the mark on
the verified tarball so the installed programs can run:

```bash
xattr -d com.apple.quarantine jack-*-macos-arm64.tar.gz 2>/dev/null || true
```

(Files fetched with `curl` or `scp` are not quarantined.)

**Check:** `shasum` printed `<file>: OK`.

## 3. Install

```bash
mkdir -p bundle && tar -xzf jack-*-macos-arm64.tar.gz -C bundle
./bundle/install.sh --prefix "$HOME/.local"
```

Add Jack to your `PATH` (zsh is the default shell on macOS):

```bash
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zprofile
source ~/.zprofile
```

**Check:** `jack --version` prints the version you downloaded. If macOS says the program
"cannot be opened" or "is damaged", the quarantine mark was not cleared before unpacking: run
`xattr -dr com.apple.quarantine ~/.local/opt/jack` and try again.

## 4. Configure the endpoints

Create `~/.config/jack/env`, readable only by you:

```bash
mkdir -p ~/.config/jack && touch ~/.config/jack/env && chmod 600 ~/.config/jack/env
```

Contents (replace the placeholders):

```bash
# Model
export JACK_BASE_URL=https://<model-endpoint>          # OpenAI-compatible base URL
export JACK_MODEL=<model-id>
# export JACK_API_KEY=<key>                             # only if your endpoint needs one

# Embeddings (optional, recommended): used by Jack and by its memory node
export JACK_EMBED_URL=https://<embeddings-endpoint>/v1/embeddings
export JACK_EMBED_MODEL=<embedding-model-id>
export SAGE_EMBEDDING_PROVIDER=openai-compatible
export SAGE_EMBEDDING_BASE_URL=https://<embeddings-endpoint>
export SAGE_EMBEDDING_MODEL=<embedding-model-id>
export SAGE_EMBEDDING_DIMENSION=<vector-size>           # e.g. 1024 or 1536, must match the model

# Reranking (optional): a TEI-compatible endpoint. Jack configures the memory node from these.
export JACK_RERANK_URL=https://<rerank-endpoint>        # base URL only
export JACK_RERANK_KIND=tei
export JACK_RERANK_MODEL=<rerank-model-id>

# Or, to run without reranking, use this line instead of the three above:
# export SAGE_RERANK_ENABLED=0

# Memory judge: the macOS bundle does not include the local judge (see below)
export JACK_SAGE_MEMORY_GATE=off

# Recommended: semantic search over past conversations (uses the embeddings endpoint)
export JACK_TRANSCRIPT_DENSE=1
```

Load it in every login shell:

```bash
echo '[ -r ~/.config/jack/env ] && . ~/.config/jack/env' >> ~/.zprofile
```

Never put a key in a shared file, a command line or a script that others can read.

**For the fully wired setup** (memory with semantic recall, the background companion, and the
verification and anti-loop checks), add the lines from
[recommended-settings.md](recommended-settings.md) to the same env file.

**About the memory judge:** on Linux, Jack's bundle includes a small local judge that decides
which memories to keep. The macOS bundle does not ship it (it needs Python 3.10 or later, and
macOS ships 3.9), so turn the gate off as above. Memories are then stored without a judge.

**Check:** in a new terminal,
`curl -s -o /dev/null -w '%{http_code}\n' "$JACK_BASE_URL/v1/models"` prints `200` (add
`-H "Authorization: Bearer $JACK_API_KEY"` if your endpoint needs a key).

## 5. First run

```bash
mkdir -p ~/work && cd ~/work
jack --trust-workspace
jack
```

Jack starts its memory node with the session and stops it when the last session ends. The first
start takes a little longer while the node initialises.

**Check:**
- A first prompt that uses a tool works, for example: "List the files here and tell me the macOS
  version."
- With Jack open, run `jack vitals` in a second terminal: `node-reachable PASS`, and
  `embedder-dim PASS` if you configured embeddings.

## 6. Daily use

Open Terminal (or your terminal of choice), `cd` to a trusted project folder, run `jack`. Trust
each new project folder once with `jack --trust-workspace`.

To upgrade, repeat steps 2–3 with the newer release; your settings and memory stay in place.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "cannot be opened because the developer cannot be verified" / "is damaged" | Quarantine mark from a browser download: `xattr -dr com.apple.quarantine ~/.local/opt/jack`. |
| `jack: command not found` | `~/.local/bin` is not on `PATH`: re-check step 3, open a new terminal. |
| Notice: "starting the SAGE node in THIS session's cgroup: no systemd-run on PATH" | Expected on macOS (there is no systemd). Informational only. |
| `jack vitals` shows `node-reachable SKIP … no managed node` | No Jack session is running, so the node is stopped. Run vitals while a session is open. |
| Recall is keyword-only | No embeddings endpoint configured or reachable. Check step 4's embeddings lines. |
| "the stream ended before a stop reason … retrying" | The model endpoint returned an empty reply; Jack retries automatically. Persistent repeats point at the endpoint. |
| No `timeout` command in scripts | macOS does not ship GNU `timeout`; use `gtimeout` from Homebrew coreutils if a script needs it. |
