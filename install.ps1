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

function Verify-Checksum([string]$Zip) {
    $sumFile = "$Zip.sha256"
    if (-not (Test-Path $sumFile)) {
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

    if ($Source -match '^https?://') {
        try { Fetch "$Source.sha256" "$zip.sha256" } catch { }   # optional
    } elseif (Test-Path -LiteralPath "$Source.sha256") {
        # A LOCAL artifact carries its digest beside it; copy it so the SAME verifier runs.
        Copy-Item -LiteralPath "$Source.sha256" -Destination "$zip.sha256" -Force
    }
    Verify-Checksum $zip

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

    # --- 5. health check ----------------------------------------------------------------
    $bin = Join-Path $DestDir "jack.exe"
    Say "health    running $bin --version"
    $out = & $bin --version 2>&1
    if ($LASTEXITCODE -ne 0) {
        Die "the installed binary did not run (exit $LASTEXITCODE):`n$out`n  Installed at $bin - remove it before retrying."
    }
    Say "health OK: $out"

    Report-PathHint
    Say "done. binary at $bin"
} finally {
    if (Test-Path $TmpDir) { Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue }
}
