# Regenerates rust\crates\dm-app\assets\DiskMonitor.ico from the icon drawn in code (icon_art.rs).
# Builds the app, then runs DiskMonitor.exe --make-icon with the asset path.

$ErrorActionPreference = "Stop"

$root = Split-Path $PSScriptRoot -Parent
$rust = Join-Path $root "rust"
$icon = Join-Path $rust "crates\dm-app\assets\DiskMonitor.ico"

# Cargo reads rust\.cargo\config.toml from the current directory.
Push-Location $rust
try {
    & cargo build --release -p dm-app
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed"
    }
}
finally {
    Pop-Location
}

$exe = Join-Path $rust "target\release\DiskMonitor.exe"
$process = Start-Process $exe -ArgumentList @("--make-icon", "`"$icon`"") -Wait -PassThru -NoNewWindow
if ($process.ExitCode -ne 0) {
    throw "DiskMonitor.exe --make-icon failed with exit code $($process.ExitCode)"
}

Write-Host "Wrote $icon" -ForegroundColor Green
Write-Host "Rebuild the app so the executable embeds the new icon."
