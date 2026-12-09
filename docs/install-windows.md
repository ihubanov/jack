# Installing Jack on Windows (WSL2)

Jack runs on Windows inside **WSL2** (a Linux virtual machine built into Windows), using the
normal Linux x86-64 release. There is no native Windows build to install (see
[install.md](install.md)). This guide takes a Windows 10 22H2 or Windows 11 machine to a
working Jack with memory (SAGE), embeddings and reranking. A person or an agent can follow it
step by step; every step ends with a check.

Steps 1–3 are done **once per machine**, as a Windows administrator. Steps 4–9 are done **once
per Windows user account**: each account gets its own Linux system, its own Jack state and its
own settings.

## What you need

- 64-bit Windows 10 22H2 (build 19045) or Windows 11, with virtualization enabled in firmware.
- 16 GB RAM is comfortable; 8 GB works with a smaller WSL memory cap.
- About 10 GB free per account on the system drive, or on another drive you choose in step 4.
- An OpenAI-compatible **model endpoint** Jack can reach (a hosted API or your own server).
  Jack runs no language model locally in this setup.
- Optional but recommended: an OpenAI-compatible **embeddings endpoint**, and a TEI-compatible
  **rerank endpoint** (`POST /v1/rerank`). Without them, memory recall is keyword-only. On a
  machine without a suitable GPU, use remote endpoints rather than running these models on the
  CPU.

## 1. Check virtualization

In PowerShell:

```powershell
systeminfo | findstr /i "Hyper-V"
```

**Check:** the four Hyper-V requirement lines all say `Yes`, or one line says a hypervisor has
been detected. If "Virtualization Enabled In Firmware" says `No`, enable VT-x/AMD-V in the BIOS
first.

## 2. Turn on the WSL features (administrator) and reboot

```powershell
dism /online /enable-feature /featurename:Microsoft-Windows-Subsystem-Linux /all /norestart
dism /online /enable-feature /featurename:VirtualMachinePlatform /all /norestart
Restart-Computer
```

**Check:** after the reboot, both features show `Enabled`:
`dism /online /get-featureinfo /featurename:VirtualMachinePlatform`.

## 3. Install WSL (administrator)

On an interactive desktop, `wsl --install --no-distribution` works. Over SSH or any
non-interactive session the Microsoft Store route fails ("Catastrophic failure"), so install the
signed MSI instead:

1. Download the latest `wsl.<version>.x64.msi` from <https://github.com/microsoft/WSL/releases>.
2. Confirm the signature is Microsoft's:
   `(Get-AuthenticodeSignature .\wsl.<version>.x64.msi).SignerCertificate.Subject` should contain
   `Microsoft Corporation`.
3. Install it and set version 2 as the default:

```powershell
msiexec /i .\wsl.<version>.x64.msi /qn
wsl --set-default-version 2
```

**Check:** `wsl --version` prints a WSL version and a kernel version.

## 4. Create the Linux system for this account

Sign in as the Windows user who will use Jack (or run as that user):

```powershell
wsl --install -d Ubuntu-24.04 --no-launch
```

This puts the Linux disk in your Windows profile on the system drive. If that drive is short of
space, add `--location <folder>` to place it elsewhere, for example
`--location E:\WSL\Ubuntu-24.04`.

Create a Linux user and make it the default. Run these as root inside the new system
(`wsl -d Ubuntu-24.04 -u root`):

```bash
useradd -m -s /bin/bash <linux-user>
passwd <linux-user>                      # or configure sudo as you prefer
usermod -aG sudo <linux-user>
cat > /etc/wsl.conf <<'EOF'
[user]
default=<linux-user>

[boot]
systemd=true
EOF
```

Optional, to cap the VM's resources: create `%UserProfile%\.wslconfig` in Windows:

```ini
[wsl2]
memory=8GB
processors=4
swap=4GB
```

(Add `swapFile=<path>\\swap.vhdx` only if you want the swap file on another drive.)

Then restart WSL: `wsl --shutdown`.

**Check:** `wsl -d Ubuntu-24.04 -- whoami` prints `<linux-user>`, and
`wsl -d Ubuntu-24.04 -- systemctl is-system-running` prints `running` or `degraded`.

## 5. Make systemd start reliably (slow disks)

Jack's memory node runs under a systemd user scope. Run this step only after systemd has finished booting (degraded returns). On slow hardware, for example a Linux disk
on a spinning drive, WSL can log `/sbin/init failed to start within 10000ms`. The first command
after a cold start then has no user session bus. Reduce boot work and keep the user session
alive, as root inside Linux. First wait until systemd has finished booting, or these commands fail
with `Failed to connect to bus`:

```bash
until systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded'; do sleep 2; done
systemctl mask snapd.service snapd.socket wsl-pro.service 2>/dev/null || true
systemctl disable --now apt-daily.timer apt-daily-upgrade.timer unattended-upgrades.service 2>/dev/null || true
mkdir -p /var/lib/systemd/linger && touch /var/lib/systemd/linger/<linux-user>
```

`loginctl enable-linger` does the same thing, but it can itself fail during the boot race;
touching the file always works. Step 7 also adds a one-line fallback for the rare cold start
that still has no bus.

**Check:** after `wsl --shutdown` and a fresh `wsl`, `ls /run/user/$(id -u)/bus` exists.

## 6. Install Jack

Inside Linux, as `<linux-user>`:

```bash
sudo apt update && sudo apt install -y curl ca-certificates git python3 libgomp1
```

(`libgomp1` is needed by the optional local reranker. Minimal images do not ship it.)

Download the Linux x86-64 tarball **and** its `.sha256` from a release (see
[install.md](install.md)), then:

```bash
mkdir -p ~/jack-dl && cd ~/jack-dl            # put both downloaded files here
sha256sum -c ./*.sha256                       # must print: OK
mkdir -p bundle && tar -xzf jack-*-linux-x64.tar.gz -C bundle
./bundle/install.sh --prefix "$HOME/.local"
```

**Check:** `~/.local/bin/jack --version` prints the version you downloaded.

## 7. Configure the endpoints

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

# Memory judge: on a machine without a suitable GPU, turn the local judge off. Otherwise the
# first turn downloads a local model runtime and runs the judge on the CPU.
export JACK_SAGE_MEMORY_GATE=off

# Recommended: semantic search over past conversations (uses the embeddings endpoint)
export JACK_TRANSCRIPT_DENSE=1

# If a cold start left no session bus, run the memory node without a systemd scope
[ -S "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/bus" ] || export JACK_SAGE_NODE_NO_SCOPE=1
```

Load it in every login shell:

```bash
echo '[ -r ~/.config/jack/env ] && . ~/.config/jack/env' >> ~/.profile
```

Never put a key in a shared file, a command line or a script that others can read.

**For the fully wired setup** (memory with semantic recall, the background companion, and the
verification and anti-loop checks), add the lines from
[recommended-settings.md](recommended-settings.md) to the same env file.

**Check:** in a new shell,
`curl -s -o /dev/null -w '%{http_code}\n' "$JACK_BASE_URL/v1/models"` prints `200` (add
`-H "Authorization: Bearer $JACK_API_KEY"` if your endpoint needs a key).

## 8. First run

```bash
mkdir -p ~/work && cd ~/work
jack --trust-workspace
jack
```

The first start is slower while the memory node initialises; later turns are faster. Jack starts
its memory node with the session and stops it after the last session ends, so check its health
**while a session is open**: in a second Ubuntu window, run `jack vitals`.

Run Jack interactively for this first test. Driving it from PowerShell as `wsl ... jack -p "..."`
can cut the prompt short (see Troubleshooting).

**Check:**
- A first prompt that uses a tool works, for example: "List the files here and tell me the
  Linux kernel version."
- `jack vitals` (with the session open) shows `node-reachable PASS`, and `embedder-dim PASS` if
  you configured embeddings. A `transcript-vectors` warning right after install is normal; it
  clears as you use Jack.

## 9. Daily use

- **At the PC:** Start menu → *Ubuntu 24.04* → `cd ~/work` → `jack`.
- **From another machine over SSH** (with an OpenSSH server on Windows):
  `ssh -t <windows-host> "wsl --cd ~/work"`, then `jack`.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `Failed to connect to bus` in `~/.jack/sage/sage-gui.log`, node never starts | No systemd user session. Re-check step 5, or set `JACK_SAGE_NODE_NO_SCOPE=1`. |
| `Failed to start the systemd user session` when WSL starts | Slow cold boot; apply step 5. The fallback line in step 7 covers it. |
| Prompts arrive cut short when run as `wsl ... jack -p "..."` from PowerShell | PowerShell strips inner double quotes from native arguments. Run Jack interactively, or pass a script: `wsl -- bash -lc "echo <base64> \| base64 -d \| bash"`. |
| `libgomp.so.1: cannot open shared object file` in `~/.jack/sage/rerankd.log` | `sudo apt install libgomp1`. |
| A local reranker (`llama-server` on port 8082) runs although `JACK_RERANK_URL` is set | The memory node keeps the reranker mode it was started with. Close every Jack session, run `jack sage stop`, then start Jack again from a shell that has the env file loaded. |
| Recall is keyword-only | No embeddings endpoint configured or reachable. Check step 7's embeddings lines. |
| `wsl --install` fails with "Catastrophic failure" over SSH | Use the MSI route in step 3. |

## Adding more Windows accounts

Repeat steps 4–9 as each Windows user. Every account has its own Linux system, its own `~/.jack`
(sessions and memory) and its own `~/.config/jack/env`. Nothing is shared between accounts.
