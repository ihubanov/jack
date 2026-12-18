#Requires -Version 5.1
<#
.SYNOPSIS
    Install Jack on Windows from a release zip (or a local copy of one).

.DESCRIPTION
    The Windows counterpart of install.sh, and deliberately the same shape: verify the
    sibling .sha256 if one is published, unpack, install into a prefix, say where the
    binary went, run the binary, and report plainly which SAGE recall mode this install
    ended up in.

    The artifact is a ZIP whose members are at the archive root:
        jack.exe        required
        sage-gui.exe    optional — the bundled SAGE node
        hunch.pyz       optional — the bundled judge (needs python 3.10+)

    A member that is present but zero-length is treated as MISSING, never installed: an
    empty binary is the failure mode this installer exists to refuse.

    The pinned local embedder (a prebuilt llama.cpp and the gte-Qwen2 Q8_0 GGUF) is fetched
    on the network path; set JACK_EMBED_LOCAL=fetch to fetch it from a local-zip install, or
    =skip to never fetch. A failed or skipped fetch never fails the install.

    Runs on Windows PowerShell 5.1 and PowerShell 7. Written for 5.1 first — no ternary,
    no null-coalescing, no `Get-FileHash` alternatives.

.PARAMETER Source
    A path to a local .zip, or an http(s) URL to download. Defaults to the artifact for
    -Version under the release base URL.

.PARAMETER Prefix
    Install prefix. Default: $env:LOCALAPPDATA\jack. The binary lands at <Prefix>\bin\jack.exe.

.PARAMETER Version
    Release version, e.g. v0.1.0. Used only when -Source is a URL or omitted.

.PARAMETER BaseUrl
    Release base URL. Default: https://github.com/ihubanov/jack/releases/download

    NOTE (#429): the default names a release location that nothing currently publishes TO. No
    workflow creates a GitHub release — `.github/workflows/windows.yml` uploads
    `jack-windows-x86_64.zip` as a GitHub Actions *workflow artifact* (14-day retention) — and
    GitLab CI publishes only the linux-x64 tarball. So the default URL resolves to nothing today;
    the network path works only against a release published elsewhere, and `-Source <zip>` (a zip
    you downloaded from a workflow run, or built yourself) is the route that works.

.PARAMETER Help
    Print this help and exit 0.

.EXAMPLE
    .\install.ps1 -Source .\jack-windows-x86_64.zip

.EXAMPLE
    $env:JACK_EMBED_URL = "http://127.0.0.1:9501"; .\install.ps1 -Version v0.1.0
#>
[CmdletBinding()]
param(
    [string]$Source,
    [string]$Prefix,
    [string]$Version,
    [string]$BaseUrl = "https://github.com/ihubanov/jack/releases/download",
    [switch]$Help
)

$ErrorActionPreference = "Stop"
$Prog = "jack"

# The RELEASE minisign public key — the same key crates/jack-cli/src/update.rs compiles in
# (`PUBLIC_KEY`), so an artifact the updater would accept is the only artifact this installer
# will unpack (#387). A build carrying a different key rejects every genuine release, so this
# must never be a stand-in. It is a LITERAL on purpose and no environment variable may move it:
# an override reachable from the environment would be a bypass of exactly this check, and an
# installer runs before any binary exists to enforce the updater's own key rule.
$ReleasePubKey = "RWSjL3wc4ePgfd1nrVEfHpHHBRoNhp/idqhvGahBiTO1WIIkHKHV6lK6"

function Say([string]$msg) { Write-Host "$Prog install: $msg" }
function Die([string]$msg, [int]$code = 1) { [Console]::Error.WriteLine("${Prog} install: ERROR: $msg"); exit $code }

if ($Help) {
    Get-Help $PSCommandPath -Detailed
    exit 0
}

if (-not $Prefix) {
    $localAppData = $env:LOCALAPPDATA
    if (-not $localAppData) { Die "LOCALAPPDATA is not set; pass -Prefix explicitly" 2 }
    $Prefix = Join-Path $localAppData "jack"
}

$DestDir = Join-Path $Prefix "bin"
$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("jack-install-" + [Guid]::NewGuid().ToString("n"))

if (-not $Source) {
    if (-not $Version) { Die "pass -Source <zip|url> or -Version <vX.Y.Z>" 2 }
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "aarch64" } else { "x86_64" }
    $Source = "$BaseUrl/$Version/jack-windows-$arch.zip"
}

function Get-Artsha256([string]$Path) {
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Verify-Checksum([string]$Zip, [switch]$Required) {
    $sumFile = "$Zip.sha256"
    if (-not (Test-Path $sumFile)) {
        if ($Required) {
            Die "no .sha256 alongside the artifact - refusing to install without a digest (#387)"
        }
        Say "no .sha256 alongside the artifact - skipping checksum (not verifiable)"
        return
    }
    # A release publishes `<hex>  <name>`; read the hex, never the name (it may differ).
    $line = (Get-Content -Path $sumFile -TotalCount 1).Trim()
    if (-not $line) { Die "the .sha256 at $sumFile is empty" }
    $expected = ($line -split '\s+')[0].ToLowerInvariant()
    $actual = Get-Artsha256 $Zip
    if ($expected -ne $actual) {
        Die "checksum verification failed for $Zip`n  expected $expected`n  actual   $actual"
    }
    Say "checksum OK ($actual)"
}

function Verify-Signature([string]$Zip, [switch]$Required) {
    # #387: prove WHO BUILT the artifact, not that a server agreed with itself. The .minisig the
    # release publishes is checked against the key compiled into crates/jack-cli/src/update.rs.
    # PowerShell 5.1 has neither Ed25519 nor BLAKE2b, so there is no python3-style fallback here:
    # minisign.exe on PATH, or a named refusal on the network path.
    $sigFile = "$Zip.minisig"
    if (-not (Test-Path $sigFile)) {
        if ($Required) {
            Die "no .minisig alongside the artifact - refusing to unpack an unverifiable artifact (#387)"
        }
        Say "no .minisig alongside the artifact - skipping signature check (not verifiable)"
        return
    }
    $m = Get-Command minisign -ErrorAction SilentlyContinue
    if (-not $m) {
        if ($Required) {
            Die "cannot verify $sigFile - minisign is not on PATH, and this installer will not unpack an artifact whose signer it cannot check. Install minisign (or use -Source <local zip>) (#387)"
        }
        Say "minisign is not on PATH - skipping signature check (not verifiable)"
        return
    }
    # -H is load-bearing: the release signs pre-hashed (`ED`), the shape the updater's
    # allow_legacy = false insists on. Without -H a legacy `Ed` signature would verify.
    $out = & $m.Source -V -H -P $ReleasePubKey -m $Zip -x $sigFile 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Die "minisig verification FAILED for $Zip - the artifact is not signed by the release key (#387)`n$out"
    }
    Say "minisig OK"
}

function Fetch([string]$From, [string]$Dest) {
    if ($From -match '^https?://') {
        try {
            # PS 5.1 needs TLS 1.2 opted in for GitHub.
            [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
            Invoke-WebRequest -Uri $From -OutFile $Dest -UseBasicParsing
        } catch {
            Die "download failed for $From : $($_.Exception.Message)"
        }
    } else {
        Copy-Item -LiteralPath $From -Destination $Dest -Force
    }
}

function Install-Member([string]$Root, [string]$Name, [string]$DestName) {
    $src = Join-Path $Root $Name
    if (-not (Test-Path $src)) { return $false }
    $len = (Get-Item $src).Length
    if ($len -le 0) {
        Say "member $Name is present but EMPTY - refusing it (an empty binary is not an install)"
        return $false
    }
    Copy-Item -LiteralPath $src -Destination (Join-Path $DestDir $DestName) -Force
    Say "installed $DestName to $DestDir"
    return $true
}

function Record-Embedder() {
    # Read-only: this installer never assigns these, and neither does the artifact.
    $endpoint = [Environment]::GetEnvironmentVariable("JACK_EMBED_URL")
    $modelEnv = [Environment]::GetEnvironmentVariable("JACK_EMBED_MODEL")
    $etcDir = Join-Path $Prefix "etc\jack"
    $embedFile = Join-Path $etcDir "embed-managed.json"

    if (-not $endpoint) {
        Say "no embedding endpoint named - SAGE recall will be KEYWORD-ONLY. Name one with JACK_EMBED_URL (an OpenAI-compatible base, e.g. http://host:9501) and re-run to enable semantic recall."
        return
    }
    if (Test-Path $embedFile) {
        Say "keeping the existing embedder record at $embedFile"
        return
    }
    $base = $endpoint.TrimEnd('/')
    if ($base.EndsWith('/v1')) { $base = $base.Substring(0, $base.Length - 3) }
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $models = Invoke-RestMethod -Uri "$base/v1/models" -TimeoutSec 3 -UseBasicParsing
    } catch {
        Say "the embedding endpoint at $base did not answer - SAGE recall stays KEYWORD-ONLY (nothing was recorded; a guessed endpoint is worse than none)."
        return
    }
    $found = $null
    if ($models -and $models.data -and $models.data.Count -gt 0) { $found = $models.data[0].id }
    if (-not $found) { $found = $modelEnv }
    $json = [pscustomobject]@{ url = $base; model = $found } | ConvertTo-Json -Compress
    New-Item -ItemType Directory -Path $etcDir -Force | Out-Null
    Set-Content -Path $embedFile -Value $json -Encoding ascii
    Say "embedding endpoint $base (model $found) recorded at $embedFile - SAGE recall will run semantically."
}

# --- pinned local embedder (#226 / #227) ----------------------------------------------
# Pins are MEASURED, not guessed: the GGUF sha256 is the HuggingFace LFS oid and matches
# #227 note 18516's truncated 8bc296bc...58254 plus its 1,893,576,384-byte size; each
# llama.cpp asset sha256 is the GitHub release's published `digest` for tag b11510.
$LlamaPin = "b11510"
$LlamaRelUrl = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaPin"
$GgufName = "gte-Qwen2-1.5B-instruct-Q8_0.gguf"
$GgufUrl = "https://huggingface.co/second-state/gte-Qwen2-1.5B-instruct-GGUF/resolve/main/$GgufName"
$GgufSha256 = "8bc296bcdb8f71d4c00aa98add5688c5a5721f329bf9dd329fa4106377a58254"
$GgufBytes = 1893576384
$EmbedDim = 1536

function Get-LlamaAssets([string]$Arch) {
    if ($Arch -eq "arm64") {
        return @(
            @{ backend = "vulkan"; asset = "llama-b11510-bin-win-vulkan-arm64.zip"; sha = "af982b4d420b0033d889a99a0959f97ddcdb78d212a33f2de5ec61f07ba9f9c4" },
            @{ backend = "cpu";    asset = "llama-b11510-bin-win-cpu-arm64.zip";    sha = "aeae954ca8fee8effdf6adaaf6d03f9e5f28a54766eb0a85760bd0049025fc8f" }
        )
    }
    return @(
        @{ backend = "vulkan"; asset = "llama-b11510-bin-win-vulkan-x64.zip"; sha = "1137d7ffa61103f651d9d0e3e8f43b97d4df1c2fa44f768bf8275701b4d38891" },
        @{ backend = "cpu";    asset = "llama-b11510-bin-win-cpu-x64.zip";    sha = "e56a5c6713751e5b5943271558a8abe46e83e0602232ba32a71d2dea789d8fe9" }
    )
}

function Try-Fetch([string]$From, [string]$Dest) {
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Invoke-WebRequest -Uri $From -OutFile $Dest -UseBasicParsing
        return $true
    } catch {
        return $false
    }
}

function Fetch-Engine([hashtable]$Engine) {
    $backend = $Engine.backend
    $asset = $Engine.asset
    $sha = $Engine.sha
    $dest = Join-Path $Prefix ("lib\jack\llama\" + $LlamaPin + "\" + $backend)
    $stamp = Join-Path $dest ".asset-sha256"
    $server = Join-Path $dest "llama-server.exe"
    if ((Test-Path $server) -and (Test-Path $stamp)) {
        if ((Get-Content -Path $stamp -TotalCount 1).Trim() -eq $sha) {
            Say "local embedder engine ($backend) already present - skipping"
            return $true
        }
    }
    $work = Join-Path $TmpDir ("llama-" + $backend)
    New-Item -ItemType Directory -Path $work -Force | Out-Null
    $zip = Join-Path $work $asset
    if (-not (Try-Fetch "$LlamaRelUrl/$asset" $zip)) {
        Say "could not download the ($backend) llama.cpp prebuilt - skipping the local embedder tier."
        return $false
    }
    if ((Get-Artsha256 $zip) -ne $sha) {
        Say "checksum mismatch for the ($backend) llama.cpp prebuilt - refusing it and skipping the local embedder tier."
        return $false
    }
    $unpacked = Join-Path $work "x"
    New-Item -ItemType Directory -Path $unpacked -Force | Out-Null
    try {
        Expand-Archive -LiteralPath $zip -DestinationPath $unpacked -Force
    } catch {
        Say "could not unpack the ($backend) llama.cpp prebuilt - skipping the local embedder tier."
        return $false
    }
    $found = @(Get-ChildItem -Path $unpacked -Recurse -File -Filter "llama-server.exe" | Select-Object -First 1)
    if ($found.Count -eq 0) {
        Say "the ($backend) prebuilt has no llama-server.exe - skipping the local embedder tier."
        return $false
    }
    if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    Copy-Item -Path (Join-Path $found[0].Directory.FullName "*") -Destination $dest -Recurse -Force
    Set-Content -Path $stamp -Value $sha -Encoding ascii
    return $true
}

function Fetch-Gguf {
    $modelDir = Join-Path $Prefix "lib\jack\models"
    $dest = Join-Path $modelDir $GgufName
    New-Item -ItemType Directory -Path $modelDir -Force | Out-Null
    if (Test-Path $dest) {
        if ((Get-Item $dest).Length -eq $GgufBytes) {
            if ((Get-Artsha256 $dest) -eq $GgufSha256) {
                Say "pinned GGUF already present - skipping"
                return $true
            }
        }
    }
    $part = "$dest.part"
    if (-not (Try-Fetch $GgufUrl $part)) {
        Say "could not download the pinned GGUF - skipping the local embedder tier."
        if (Test-Path $part) { Remove-Item -Force $part }
        return $false
    }
    if ((Get-Artsha256 $part) -ne $GgufSha256) {
        Say "checksum mismatch for the pinned GGUF - refusing it and skipping the local embedder tier."
        Remove-Item -Force $part
        return $false
    }
    Move-Item -LiteralPath $part -Destination $dest -Force
    Say "fetched the pinned GGUF to $dest (sha256 verified)"
    return $true
}

function Install-LocalEmbedder {
    $mode = $env:JACK_EMBED_LOCAL
    $online = ($Source -match '^https?://')
    if (-not $mode) {
        if ($online) { $mode = "fetch" } else { $mode = "skip" }
    }
    $mode = $mode.ToLowerInvariant()
    if ($mode -match '^(skip|0|no|off|false)$') {
        Say "skipping the local embedder - SAGE uses the remote embedder if configured, else keyword recall."
        return
    }
    if ($mode -notmatch '^(fetch|1|yes|on|true|auto)$') {
        Say "ignoring unknown JACK_EMBED_LOCAL=$mode (use fetch or skip); skipping the local embedder."
        return
    }
    $arch = "x64"
    if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { $arch = "arm64" }
    $enginesOk = 0
    $engineRecords = @()
    foreach ($engine in (Get-LlamaAssets $arch)) {
        if (Fetch-Engine $engine) {
            $enginesOk = $enginesOk + 1
            $engineRecords += [pscustomobject]@{
                backend = $engine.backend
                path = "lib/jack/llama/$LlamaPin/$($engine.backend)/llama-server.exe"
                sha256 = $engine.sha
            }
        }
    }
    $ggufOk = $false
    if ($enginesOk -gt 0) { $ggufOk = Fetch-Gguf }
    if (($enginesOk -gt 0) -and $ggufOk) {
        $etcDir = Join-Path $Prefix "etc\jack"
        $record = Join-Path $etcDir "embed-engine.json"
        if (Test-Path $record) {
            Say "keeping the existing local-embedder record at $record"
            return
        }
        New-Item -ItemType Directory -Path $etcDir -Force | Out-Null
        $modelObj = [pscustomobject]@{
            path = "lib/jack/models/$GgufName"
            sha256 = $GgufSha256
            bytes = $GgufBytes
        }
        $recordObj = [pscustomobject]@{
            schema = 1
            pin = $LlamaPin
            dim = $EmbedDim
            model = $modelObj
            engines = $engineRecords
        }
        $json = $recordObj | ConvertTo-Json -Compress -Depth 5
        Set-Content -Path $record -Value $json -Encoding ascii
        Say "local embedder installed (engines=$enginesOk) with the pinned GGUF; record at $record"
    } else {
        Say "local embedder incomplete (engines=$enginesOk, GGUF not verified) - no record written; SAGE uses the remote embedder if configured, else keyword recall."
    }
}

function Report-PathHint() {
    $parts = ($env:PATH -split ';') | Where-Object { $_ }
    if ($parts -contains $DestDir) { return }
    Say "PATH hint: $DestDir is not on your PATH. Add it for this user with:"
    Write-Host ""
    Write-Host "    [Environment]::SetEnvironmentVariable('Path', [Environment]::GetEnvironmentVariable('Path','User') + ';$DestDir', 'User')"
    Write-Host ""
    Say "then open a new shell."
}

# --- 1. fetch ---------------------------------------------------------------------------
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null
try {
    $zip = Join-Path $TmpDir "artifact.zip"
    Say "artifact  $Source"
    Fetch $Source $zip
    if (-not (Test-Path $zip)) { Die "artifact not found: $Source" 2 }

    $network = $Source -match '^https?://'
    if ($network) {
        try { Fetch "$Source.sha256" "$zip.sha256" } catch { }
        try { Fetch "$Source.minisig" "$zip.minisig" } catch { }
    } else {
        if (Test-Path -LiteralPath "$Source.sha256") {
            # A LOCAL artifact carries its digest beside it; copy it so the SAME verifier runs.
            Copy-Item -LiteralPath "$Source.sha256" -Destination "$zip.sha256" -Force
        }
        if (Test-Path -LiteralPath "$Source.minisig") {
            Copy-Item -LiteralPath "$Source.minisig" -Destination "$zip.minisig" -Force
        }
    }
    # #387: on the NETWORK path a missing digest or a missing/unverifiable signature is a hard
    # refusal. Both checks run before Expand-Archive so nothing unverified is ever unpacked.
    Verify-Checksum $zip -Required:$network
    Verify-Signature $zip -Required:$network

    # --- 2. unpack ----------------------------------------------------------------------
    $unpack = Join-Path $TmpDir "unpack"
    New-Item -ItemType Directory -Path $unpack -Force | Out-Null
    try {
        Expand-Archive -LiteralPath $zip -DestinationPath $unpack -Force
    } catch {
        Die "could not unpack $zip : $($_.Exception.Message)"
    }

    # A GitHub zipball wraps everything in one directory; a release zip does not. Descend
    # only when the root has no members at all.
    $root = $unpack
    if (-not (Test-Path (Join-Path $root "jack.exe"))) {
        $subdirs = @(Get-ChildItem -Path $unpack -Directory)
        if ($subdirs.Count -eq 1) {
            $candidate = $subdirs[0].FullName
            if (Test-Path (Join-Path $candidate "jack.exe")) { $root = $candidate }
        }
    }
    if (-not (Test-Path (Join-Path $root "jack.exe"))) {
        Die "the artifact has no jack.exe at its root - this is not a Jack Windows bundle"
    }

    # --- 3. install ---------------------------------------------------------------------
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    if (-not (Install-Member $root "jack.exe" "jack.exe")) { Die "jack.exe could not be installed" }

    if (Install-Member $root "sage-gui.exe" "sage-gui.exe") {
        Say "the bundled SAGE node is installed; Jack starts its own node when it finds sage-gui.exe on PATH"
    } else {
        Say "no SAGE node bundled - Jack starts its own node only if sage-gui.exe is on PATH or JACK_SAGE_BIN is set; otherwise SAGE recall reports a loud error (never an empty store)."
    }
    if (Install-Member $root "hunch.pyz" "hunch.pyz") {
        $py = Get-Command python -ErrorAction SilentlyContinue
        if (-not $py) {
            Say "the bundled judge needs python 3.10+ on PATH and none was found - memory decisions run JUDGE-LESS until it is installed"
        }
    }

    # --- 4. embedder record -------------------------------------------------------------
    Record-Embedder
    # --- 4b. pinned local embedder (#226 / #227) ----------------------------------------
    try { Install-LocalEmbedder } catch { Say "local embedder step failed - skipping it." }

    # --- 5. health check ----------------------------------------------------------------
    $bin = Join-Path $DestDir "jack.exe"
    Say "health    running $bin --version"
    $out = & $bin --version 2>&1
    if ($LASTEXITCODE -ne 0) {
        Die "the installed binary did not run (exit $LASTEXITCODE):`n$out`n  Installed at $bin - remove it before retrying."
    }
    Say "health OK: $out"

    Report-PathHint

    # #518: a fresh HOME starts with an EMPTY trust list, so the first jack turn in any directory
    # REFUSES until that directory is trusted. Without this note the person who just installed
    # reads the success line, types `jack`, and meets a refusal from the tool that just told them
    # it worked. A NOTE only - never something this installer runs: trust is a deliberate
    # per-directory decision (Jack may read, edit and execute files there), so an installer that
    # granted it would trust every future directory unreviewed. Same wording as install.sh.
    Say "NOTE a fresh HOME starts with no trusted workspaces, so the first jack turn refuses"
    Say "     until its directory is trusted. To trust one deliberately, run:"
    Say "       cd <your-project> && jack --trust-workspace"
    Say "     This installer does not run that for you - trust is per directory."

    Say "done. binary at $bin"
} finally {
    if (Test-Path $TmpDir) { Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue }
}
