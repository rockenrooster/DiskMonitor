# For the checks in ci.yml that install the app: they treat it as its users and its updater do.
$exe = Join-Path $env:ProgramFiles "DiskMonitor\DiskMonitor.exe"
$data = Join-Path $env:LOCALAPPDATA "DiskMonitor"
$silent = @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART")
$updater = $silent + "/CLOSEAPPLICATIONS" # INSTALLER_ARGUMENTS in update/mod.rs

# Start-Process -Wait would also wait for the app each installer starts; wait for the installer only.
function Invoke-Installer([string]$Path, [string[]]$Arguments) {
  $process = Start-Process $Path -ArgumentList $Arguments -PassThru
  $process.WaitForExit()
  $process.ExitCode
}

# Installs, and checks which version is there afterwards.
function Install-App([string]$Setup, [string]$Version, [string[]]$Arguments) {
  $code = Invoke-Installer $Setup $Arguments
  if ($code -ne 0) { throw "$Setup failed ($code)" }
  $found = (Get-Item $exe).VersionInfo.FileVersion
  if ($found -ne $Version) { throw "Expected version $Version, found $found" }
  "Installed $found"
}

function Show-State {
  Get-CimInstance Win32_Process -Filter "Name = 'DiskMonitor.exe'" | ForEach-Object { "running: $($_.ProcessId) $($_.CommandLine)" }
  $log = Join-Path $data "logs\diskmonitor.log"
  if (Test-Path $log) { "--- diskmonitor.log"; Get-Content $log -Tail 40 }
}

# The app is up once it listens for commands (pipe_name in ipc.rs; the C# app used the same name).
function Wait-App([string]$Suffix = "") {
  $user = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
  $pipe = "\\.\pipe\DiskMonitor.Ipc.$user.$((Get-Process -Id $PID).SessionId)$Suffix"
  $watch = [Diagnostics.Stopwatch]::StartNew()
  while ([IO.Directory]::GetFiles("\\.\pipe\") -notcontains $pipe) {
    if ($watch.ElapsedMilliseconds -gt 30000) { Show-State; throw "The app did not start within 30 s" }
    Start-Sleep -Milliseconds 100
  }
  "The app listens after $($watch.ElapsedMilliseconds) ms"
}

# The command that starts the app with Windows, if that is on.
function Get-RunValue {
  (Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name DiskMonitor -ErrorAction SilentlyContinue).DiskMonitor
}

# The uninstaller hands over to a copy of itself in the temporary folder and returns at once. That copy
# deletes the uninstaller last, half a second after everything else: an installation before that would
# find the old one and give its own another name.
function Uninstall-App {
  $log = Join-Path $env:RUNNER_TEMP "uninstall.log"
  $folder = Split-Path $exe
  $entry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{7375E2FD-A715-449C-949F-2E544F46B05C}_is1"
  $code = Invoke-Installer (Join-Path $folder "unins000.exe") ($silent + "/LOG=`"$log`"")
  if ($code -ne 0) { throw "The uninstaller failed ($code)" }
  $watch = [Diagnostics.Stopwatch]::StartNew()
  while ((Test-Path "$folder\*") -or (Test-Path -LiteralPath $entry) -or (Get-Process "_unins*", "_iu*", "unins*" -ErrorAction SilentlyContinue)) {
    if ($watch.ElapsedMilliseconds -gt 60000) {
      if (Test-Path $log) { "--- uninstall.log"; Get-Content $log }
      Show-State
      Get-Process "_unins*", "_iu*", "unins*" -ErrorAction SilentlyContinue | ForEach-Object { "uninstaller still running: $($_.Name) $($_.Id)" }
      throw "Uninstalling did not end within 60 s (files left: $((Get-ChildItem $folder -ErrorAction SilentlyContinue).Name -join ', '); entry left: $(Test-Path -LiteralPath $entry))"
    }
    Start-Sleep -Milliseconds 100
  }
  if (Get-RunValue) { throw "Uninstall left the Run value behind" }
  "Uninstalled after $($watch.ElapsedMilliseconds) ms"
}
