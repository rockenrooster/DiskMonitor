<p align="center">
  <img src="docs/DiskMonitor.png" alt="Disk Monitor logo" width="96">
</p>

<h1 align="center">Disk Monitor</h1>

<p align="center">
  <b>Know when a disk is in trouble, in plain language.</b><br>
  A small Windows app that watches the event logs and each drive's health, alerts you, and runs CHKDSK for you.
</p>

<p align="center">
  <a href="https://github.com/rockenrooster/DiskMonitor/releases/latest"><img alt="Download the latest release" src="https://img.shields.io/github/v/release/rockenrooster/DiskMonitor?label=download&color=3a86ff"></a>
  <img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0aa5c8">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-native-7a5cff">
</p>

<p align="center">
  <img src="docs/screens/overview.png" width="860" alt="Disk Monitor's Overview page">
</p>

Disk Monitor watches the disks of a Windows PC and tells you, in plain language, when something goes
wrong. It reads the Windows event logs in real time for physical and file system errors, follows each
drive's own S.M.A.R.T. or NVMe health readings, sorts every problem into one of four tiers, and sends a
notification that leads straight to the event or to a scan of the affected volume. It lives in the
notification area, starts with Windows if you want it to, runs CHKDSK for you without a command prompt,
and updates itself from signed releases.

## Download

Get the latest build from [GitHub Releases](https://github.com/rockenrooster/DiskMonitor/releases/latest).

- `DiskMonitor-Setup.exe`: the installer (recommended). Installing needs administrator rights.
- `DiskMonitor.exe`: the portable executable, one file.

Windows 10 22H2 or Windows 11, x64. Nothing else to install: Disk Monitor is a native Rust program of
under 2 MB. Version 2.0 (C#) updates itself to it and keeps its settings.

> Windows may say "Windows protected your PC" the first time, because the files are not signed with a paid
> certificate. Click **More info**, then **Run anyway**.

## Screenshots

<table>
  <tr>
    <td><img src="docs/screens/events-drawer.png" alt="Events with the detail drawer"></td>
    <td><img src="docs/screens/drives.png" alt="Drives and their health"></td>
  </tr>
  <tr>
    <td align="center">Events, with the detail drawer</td>
    <td align="center">Drives and their health</td>
  </tr>
</table>

The screenshots are rendered from demo data with `--render-screens`, so nothing in them describes a real
machine. The interface follows the design system Disk Monitor shares with
[MediaVerifier](https://github.com/rockenrooster/MediaVerifier): custom-painted components in dark, light and
high contrast themes, at any display scale.

## Features

- **Real-time monitoring** of the System and Application event logs for disk, controller and file system
  errors, classified by a rule catalog into physical, file system, drive health and capacity problems.
- **Drive health** from S.M.A.R.T. and NVMe readings, read without administrator rights: reallocated and
  pending sectors, media errors, wear, temperature, spare capacity. A reading that gets worse raises an
  alert; a sleeping drive is never woken. Drives appear as soon as they are plugged in.
- **Four severity tiers** (Critical, High, Medium, Low), each with its own notification, sound and
  stay-on-screen options. Any kind of event can be moved to another tier or turned off.
- **Notifications** that open the event, or offer a scan of the volume, with quiet hours, snooze, repeat
  combining and a burst limit. Nothing in a notification repeats raw event text or file names.
- **CHKDSK from the app**: read-only scans with live output and progress, repairs with confirmation, and
  the result explained in one sentence. A repair always runs to its end, even when Disk Monitor exits.
- **Proactive checks**: a read-only scan after a file system error (at most once a day per volume),
  routine scans of fixed NTFS volumes on a schedule, and optional prompt-free scans through a registered
  task.
- **Notification-area app**: the icon shows the current state with a severity shape; the window is
  created only when you open it. It runs at the lowest CPU, disk and memory priority, so it never slows a
  game.
- **Start with Windows**, optionally straight into the notification area.
- **Recommended next steps**, a drive health page, a summary of what happened while it was not running,
  CSV export, and a self-check for troubleshooting.
- **Signed updates** from GitHub Releases: the manifest signature, then the installer's size and SHA-256
  are verified before anything is installed.
- **Light on the PC**: in the notification area it uses about 3 MB of private memory and no CPU while
  nothing happens; the window opens in about 0.2 s.

## How it decides severity

| Tier | Meaning | Examples |
|---|---|---|
| Critical | Data is being lost, or a drive says it is failing | Bad block on disk; data read does not match data written; drive failure predicted |
| High | Errors that need action soon | Disk controller error; I/O error during a paging operation; CHKDSK found file system problems |
| Medium | Warnings worth a look | Disk timed out; I/O request retried; storage device was reset |
| Low | Information and housekeeping | File system repaired; write cache enabled; crash dump written |

Each kind of event can be moved to another tier or turned off in Settings › Rules; the change applies
at once to the whole history and can be reset.

## Privileges

Disk Monitor runs as a standard user. It asks for administrator approval only for:

- **CHKDSK**: every scan and repair runs `chkdsk.exe` through a small elevated helper that accepts only
  a drive letter and a fixed mode.
- **Prompt-free scans** (optional, installed version only): registering a scheduled task once, so that
  read-only scans start without a prompt. Repairs always ask.
- **Installing** and installing updates.

<details>
<summary><b>Build from source</b></summary>

Requirements: Windows x64, Rust (the toolchain in `rust/rust-toolchain.toml` installs itself through
rustup), and Inno Setup 6 only to build the installer locally. Run cargo from `rust\`: it reads the
static C runtime setting from `rust\.cargo\config.toml` there.

```powershell
cd rust; cargo test; cargo build -p dm-app
```

Try it beside an installed copy: a development instance has its own data folder, never registers with
Windows and never checks for updates by itself.

```powershell
$env:DISKMONITOR_DEV = "test"; .\target\debug\DiskMonitor.exe
```

Check what Disk Monitor can see on this PC, or render every screen from demo data:

```powershell
.\target\debug\DiskMonitor.exe --self-check
```

```powershell
.\target\debug\DiskMonitor.exe --render-screens screens
```

Build the executable (and the installer, when Inno Setup is installed) into `artifacts\`:

```powershell
.\build.ps1 -NoIncrement
```

</details>

<details>
<summary><b>Release notes for maintainers</b></summary>

```powershell
.\release.ps1 -Version X.Y.Z.W
```

`release.ps1` sets the version, promotes the `Unreleased` section of `CHANGELOG.md`, commits, pushes,
tags and pushes the tag; the release workflow builds and uploads the assets. The update manifest is
signed with the repository secret `DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM`; to sign a local build,
set `DISKMONITOR_UPDATE_SIGNING_PRIVATE_KEY_PEM_FILE` to the key file's path.

</details>

## Known limits

- Most USB bridges do not pass drive health data through; such drives show "No health data".
- CHKDSK cannot check drive pools and other virtual volumes that only look like NTFS. Disk Monitor marks
  them and does not offer a scan; the drives behind them can be checked.
- Whether a volume is marked dirty is visible only when Disk Monitor runs as administrator.
- Some events are classified by their English message text.
- The binaries are not code-signed, so SmartScreen may warn on first run.

## Privacy

Disk Monitor reads the Windows event logs and drive health on this PC and sends nothing anywhere. Its
only network use is the update check against GitHub.

## License

No license file is currently included.
