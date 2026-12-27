# Parity with the C# app (2.0.0.4)

This page describes version 2.1.0.0, the release that replaced the C# app. The app has moved on since: later
versions look and behave differently on purpose, and `CHANGELOG.md` says where.

The Rust app replaces the C# app in place: same executable name, install folder, AppId, data folder,
settings and state files, single-instance mutex, pipe names, scheduled task, Run value, toast app ID,
protocol links, update channel, release assets and signing key. Version 2.0.x updates to it through its
own updater; CI rehearses that path on every push (install 2.0.0.4, run this build's installer with the
updater's arguments, check the version, the settings and uninstall).

## How parity was checked

- `--render-screens` renders every screen in dark, light and high contrast at 100 % and 150 % from the same
  demo data and fixed clock as the C# harness. Of 198 images, 155 are identical to the C# 2.0.0.4 build pixel
  for pixel. The rest differ only where expected: the version number (2.1 vs 2.0.0.4), progress rings whose
  angle follows the clock, a C# capture that caught the mouse pointer over a row, a C# full-page capture at
  150 % that measured the page before laying it out, and up to two levels of anti-aliasing in the composed
  menu shadow.
- `cargo test -p dm-core`: settings and state round trips against files the C# app wrote, the signed
  2.0.0.4 update manifest, version comparisons, event rules, IPC, CHKDSK output parsing, and .NET's seeded
  random numbers for the demo data.
- `--self-check` on a real PC, and the live window read through native UI Automation.

## Screens and services

| Area | Status |
|---|---|
| Tray icon, menu, balloons, single instance, links, `--tray`, `--exit`, `--simulate` | Ported |
| Overview, Events and its drawer, Drives, Check Disk, Settings (all sections) | Ported, renders identical |
| Dialogs, menus, toasts, tooltips, drop-down lists | Ported |
| Event log monitoring, rules, drive health, CHKDSK runner and elevated helper, scan task | Ported |
| Notifications, quiet hours, snooze, update check, download, verification, install | Ported |
| `--self-check`, `--render-screens`, `--make-icon` (icon files identical) | Ported |
| `--render-screens` reference sheets (components, dialogs, icons, gallery) | Not ported: development aids only |

## Differences

- **Accessibility.** Each control has its role, name, and value or checked state, for MSAA and UI
  Automation. The C# app also exposed the rows of a painted card and of the events list as separate
  child objects; here the focused row is the card's or list's value, announced as the focus moves.
- **Updates.** A portable copy offers *Install* only when the latest release is not older than itself;
  the C# app offered it whenever the release verified, which could install an older version.
- **Tab order** in Settings › Notifications: the quiet-hours switch comes right after Snooze, before the
  times it enables. In the C# app equal tab indexes put it before Snooze.
- **Memory and start-up**: about 2 MB private memory in the notification area (C#: 27 MB), 170 handles
  (C#: 684), window shown 0.15 to 0.3 s after launch; a 1.7 MB executable with no runtime to install.
