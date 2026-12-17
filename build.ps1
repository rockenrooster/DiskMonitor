param(
    [string]$Version,
    [switch]$NoIncrement
)

$ErrorActionPreference = "Stop"

# Budgets: the installed executable and the installer download.
$ExeBudgetBytes = 8MB
$SetupBudgetBytes = 8MB

function Get-InnoCompiler {
    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($command) {
        return $command.Source
    }

    $candidate = Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"
    if (Test-Path $candidate) {
        return $candidate
    }

    return $null
}

function Write-SignedUpdateManifest {
    param(
        [string]$Version,
        [string]$SetupPath,
        [string]$ManifestPath,
        [string]$SignaturePath
    )

    $setupItem = Get-Item $SetupPath
    $setupHash = (Get-FileHash $SetupPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifestJson = [ordered]@{
        schemaVersion = 1
        version = $Version
        tag = "v$Version"
        assetName = "DiskMonitor-Setup.exe"
        downloadUrl = "https://github.com/rockenrooster/DiskMonitor/releases/download/v$Version/DiskMonitor-Setup.exe"
        sha256 = $setupHash
        sizeBytes = $setupItem.Length
        createdUtc = (Get-Date).ToUniversalTime().ToString("o")
    } | ConvertTo-Json -Compress

    [System.IO.File]::WriteAllText($ManifestPath, $manifestJson, [System.Text.UTF8Encoding]::new($false))

    $privateKey = $env:DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM
    if ([string]::IsNullOrWhiteSpace($privateKey) -and $env:DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM_FILE) {
        $privateKey = Get-Content $env:DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM_FILE -Raw
    }

    if ([string]::IsNullOrWhiteSpace($privateKey)) {
        Remove-Item $ManifestPath, $SignaturePath -Force -ErrorAction SilentlyContinue
        if ($env:GITHUB_ACTIONS -eq "true") {
            throw "DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM is required to sign update manifests."
        }

        Write-Warning "DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM is not set; skipped signed update manifest."
        return
    }

    $rsa = [System.Security.Cryptography.RSA]::Create()
    try {
        $rsa.ImportFromPem($privateKey)
        $manifestBytes = [System.IO.File]::ReadAllBytes($ManifestPath)
        $signature = $rsa.SignData(
            $manifestBytes,
            [System.Security.Cryptography.HashAlgorithmName]::SHA256,
            [System.Security.Cryptography.RSASignaturePadding]::Pkcs1)
        [System.IO.File]::WriteAllBytes($SignaturePath, $signature)
    }
    finally {
        $rsa.Dispose()
    }
}

$rustDir = Join-Path $PSScriptRoot "rust"
$versionPath = Join-Path $rustDir "VERSION"
$innoScript = Join-Path $PSScriptRoot "installer\DiskMonitor.iss"

# The four-part version lives in rust/VERSION (Cargo's own version field cannot hold it).
$current = (Get-Content $versionPath -Raw).Trim()
if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$') {
        throw "Version must be x.y.z.w"
    }
    $newVersion = $Version
}
elseif ($current -match '^(\d+)\.(\d+)\.(\d+)\.(\d+)$') {
    if ($NoIncrement) {
        $newVersion = $current
    }
    else {
        $newVersion = "$($matches[1]).$($matches[2]).$($matches[3]).$([int]$matches[4] + 1)"
    }
}
else {
    throw "rust/VERSION must hold a version like 2.1.0.0"
}

# LF only: Set-Content would add CRLF and the file would show as changed.
[System.IO.File]::WriteAllText($versionPath, "$newVersion`n")

# Cargo reads .cargo/config.toml (the static C runtime) and rust-toolchain.toml from the current
# directory, so every cargo command runs inside rust/.
Push-Location $rustDir
try {
    & cargo build --release --locked -p dm-app
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed"
    }
}
finally {
    Pop-Location
}

$builtExe = Join-Path $rustDir "target\release\DiskMonitor.exe"

# The executable must start on a clean Windows install, with no Visual C++ runtime DLLs.
$exeText = [System.Text.Encoding]::ASCII.GetString([System.IO.File]::ReadAllBytes($builtExe))
if ($exeText -match '(?i)vcruntime\d+\.dll|api-ms-win-crt-') {
    throw "DiskMonitor.exe links the C runtime dynamically; rust\.cargo\config.toml was not applied."
}

# The executable starts and runs its self-check. The checks' own results depend on this PC's disks and
# event logs, so only the report itself is required; its exit code is shown.
$report = Join-Path ([System.IO.Path]::GetTempPath()) ("diskmonitor-selfcheck-" + [System.Guid]::NewGuid().ToString("N") + ".txt")
$check = Start-Process $builtExe -ArgumentList @("--self-check", "--output", "`"$report`"") -NoNewWindow -Wait -PassThru
if (-not (Test-Path $report) -or -not (Select-String -Path $report -Pattern "Disk Monitor self-check" -Quiet)) {
    throw "DiskMonitor.exe did not start (self-check exit code $($check.ExitCode))."
}
Remove-Item $report -Force -ErrorAction SilentlyContinue
Write-Host "Self-check ran; exit code $($check.ExitCode)"

$publishDir = Join-Path $rustDir "target\publish"
$artifactDir = Join-Path $PSScriptRoot "artifacts"
Remove-Item $publishDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Path $publishDir -Force | Out-Null
Copy-Item $builtExe (Join-Path $publishDir "DiskMonitor.exe") -Force

$artifactExe = Join-Path $artifactDir "DiskMonitor.exe"
$artifactSha = Join-Path $artifactDir "DiskMonitor.exe.sha256"
$setupArtifact = Join-Path $artifactDir "DiskMonitor-Setup.exe"
$setupSha = Join-Path $artifactDir "DiskMonitor-Setup.exe.sha256"
$setupManifest = Join-Path $artifactDir "DiskMonitor-Setup.exe.manifest.json"
$setupManifestSig = Join-Path $artifactDir "DiskMonitor-Setup.exe.manifest.sig"

New-Item -ItemType Directory -Path $artifactDir -Force | Out-Null
Remove-Item $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
try {
    Copy-Item $builtExe $artifactExe -Force -ErrorAction Stop
}
catch {
    throw "Could not replace $artifactExe. Close any running DiskMonitor.exe from artifacts, then retry."
}

$hash = (Get-FileHash $artifactExe -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  DiskMonitor.exe" | Set-Content $artifactSha

$iscc = Get-InnoCompiler
if ($iscc) {
    & $iscc "/DAppVersion=$newVersion" "/DSourceDir=$publishDir" "/DOutputDir=$artifactDir" $innoScript
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC failed"
    }

    $setupHash = (Get-FileHash $setupArtifact -Algorithm SHA256).Hash.ToLowerInvariant()
    "$setupHash  DiskMonitor-Setup.exe" | Set-Content $setupSha
    Write-SignedUpdateManifest -Version $newVersion -SetupPath $setupArtifact -ManifestPath $setupManifest -SignaturePath $setupManifestSig
}
elseif ($env:GITHUB_ACTIONS -eq "true") {
    throw "Inno Setup 6 is required to build DiskMonitor-Setup.exe."
}
else {
    Write-Warning "Inno Setup 6 not found; skipped DiskMonitor-Setup.exe."
    Remove-Item $setupArtifact, $setupSha, $setupManifest, $setupManifestSig -Force -ErrorAction SilentlyContinue
}

# Sizes against the budgets.
$exeSize = (Get-Item $artifactExe).Length
Write-Host ("DiskMonitor.exe: {0:N2} MB (budget {1:N0} MB)" -f ($exeSize / 1MB), ($ExeBudgetBytes / 1MB))
if ($exeSize -gt $ExeBudgetBytes) {
    throw "DiskMonitor.exe is over its size budget."
}

if (Test-Path $setupArtifact) {
    $setupSize = (Get-Item $setupArtifact).Length
    Write-Host ("DiskMonitor-Setup.exe: {0:N2} MB (budget {1:N0} MB)" -f ($setupSize / 1MB), ($SetupBudgetBytes / 1MB))
    if ($setupSize -gt $SetupBudgetBytes) {
        throw "DiskMonitor-Setup.exe is over its size budget."
    }
}

Write-Host "Published $artifactExe ($newVersion)" -ForegroundColor Green
