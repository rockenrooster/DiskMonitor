# Changelog

## Unreleased

- Add upcoming user-visible changes here before tagging a release.

## 2.1.0.1 - 2026-12-27

- Notifications reach you again. In 2.1.0.0, Windows rejected every one of them until Disk Monitor's window had been opened once, so a copy that had only started with Windows stayed silent.
- A running repair is never cut short. Until now it stopped half-way when Disk Monitor exited, updated itself or crashed, which can damage a volume. While a repair runs, Disk Monitor also asks Windows to wait before shutting down.
- Warnings no longer hold back the notification of a critical problem, and a notification says how many earlier ones were held back.
- Problems logged while Disk Monitor was not running are always reported. A log that cannot be read or watched is tried again, and Overview says so meanwhile.
- More events name their drive, including those in which Windows names only the controller or a volume without a letter.
- Drive pools and other virtual volumes that only look like NTFS are marked on Check Disk and no longer scanned, because CHKDSK cannot check them.
- A scan that could not check a volume says so instead of reporting problems, and one such volume no longer ends a scan of all volumes. Repairs that worked, wait for a restart or failed are told apart, also in their notification.
- Drives and volumes appear a few seconds after they are plugged in. A sleeping drive shows when its health was really read. Two drives in one dock that report the same serial number no longer raise the same alert at every check.
- An update no longer turns *Start with Windows* back on, deletes its installer afterwards, waits for a running scan, and tries again after an hour when the check did not get through.
- Settings and Check Disk open when the program's folder has characters such as é or 山 in its name; the app used to end there.
- The window needs about a sixth of the processor time it used to while a scan runs, and closing it frees almost half of its memory. The Events page stays quick with tens of thousands of events.
- Disk Monitor writes its state to the disk only when something changed, instead of about ten times an hour. A damaged settings or state file is kept as a copy that ends in `.bad`.
- Long drop-down lists scroll. The times for quiet hours used to open mostly off the screen.
- The mouse wheel scrolls as far as set in Windows, and touchpads scroll smoothly.
- Page Up, Page Down, Home and End scroll the pages, Tab always brings the selected control into view, and Shift+F10 opens an event's menu.
- Events has a Search button, and its filters wrap in a narrow window instead of being cut off.
- A notification you click while Disk Monitor is not running opens its event or its scan as soon as everything is loaded.
- In high contrast, the ring on Overview and the bars for used space show how full they are.
- Narrator reads the numbers on the Overview cards.
- The icon in the notification area appears even when Windows is not ready for it at sign-in.
- Smaller fixes: long file paths in event messages wrap, texts that are cut off show in full in a tooltip, disabled buttons say why, Overview's buttons keep the focus when the page refreshes, and *Licences* works in a portable copy.

## 2.1.0.0 - 2026-12-17

- Disk Monitor is now a native Rust program. It no longer needs the .NET 10 Desktop Runtime, the installer is under 3 MB, and in the notification area it uses about 2 MB of private memory instead of 27 MB, with a quarter of the handles. The window opens in about 0.2 s and looks the same as before.
- Updating from 2.0 installs it in place: the same folder, settings, read and scan history, start-up entry and notifications.
- A portable copy no longer offers to install a release older than itself.
- Screen readers announce the name, role and state of every button, switch, list and card, also through UI Automation (Narrator).

## 2.0.0.4 - 2026-12-10

- Disk Monitor runs at the lowest CPU, disk and memory priority, so it never slows down a game or whatever else you are using; CHKDSK scans it starts run at that priority too. Folders, links and Event Viewer it opens still start at normal priority.

## 2.0.0.3 - 2026-11-16

- After *Download and install*, Disk Monitor opens its window again when the update is done, instead of starting only in the notification area.
- On Check Disk, the progress ring beside the volume being scanned keeps turning; it stood still between progress updates.
- CHKDSK's console shows every line a CHKDSK window shows; counts such as "3647232 file records processed." used to appear as blank lines.
- The scan's progress bar follows CHKDSK's stages and never goes back, and the time left is estimated from the pace so far. CHKDSK's own total restarted after the first stage, so the bar fell back and the run then ended at 2 %, with hours left.
- Disk Monitor now runs on the .NET 10 Desktop Runtime installed on the PC instead of carrying its own copy, so the download is a few MB instead of 118 MB. Install the runtime from https://dotnet.microsoft.com/download/dotnet/10.0 first; the installer checks for it.

## 2.0.0.2 - 2026-11-16

- Menus, drop-down lists and tooltips show crisp text again; it came out heavy and darker than intended.
- Filter chips and drop-downs on the Events page resize as soon as their count, label or selection changes. Before, their text could be cut off or sit oddly in the button until you switched pages.
- The window keeps itself up to date when it was opened while Disk Monitor was still starting. Before, it could stay on what it first showed until you switched pages.
- The drive filter on Events shows "All drives" even when no event names a drive.
- Settings shows the full four-part version, for example 2.0.0.1.

## 2.0.0.1 - 2026-11-16

- Uninstalling now also removes Disk Monitor's notification and link registration, so nothing is left pointing at the removed program.

## 2.0.0.0 - 2026-11-16

- First public release of Disk Monitor 2.0, rebuilt from scratch.
- Watches the System and Application event logs in real time for physical and file system disk errors.
- Reads S.M.A.R.T. and NVMe health without administrator rights and alerts when it gets worse.
- Four severity tiers with per-tier notification options and per-event tier overrides.
- Toast notifications that lead straight to the event or to a scan of the affected volume, with quiet hours and snooze.
- CHKDSK from the app: read-only scans with live output, repairs with confirmation.
- Proactive scans after file system errors and on a schedule.
- Tray icon that shows the current state; start with Windows.
- Signed updates from GitHub Releases.

