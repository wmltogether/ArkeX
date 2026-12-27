# What ArkeX changes on your system

## macOS

The app bundle is `ArkeX.app` (`com.arkex.app`), with `arkex` as its main executable. Settings and saved state live in `~/Library/Application Support/ArkeX`; rebuildable data and the log live in `~/Library/Caches/ArkeX`. Moving the bundle leaves those files in place.

### File and network access

- macOS may ask for access when you browse Desktop, Documents, Downloads, removable drives or mounted network volumes. Review these decisions in System Settings › Privacy & Security › Files & Folders.
- Connections to local SFTP or WebDAV servers can require Local Network permission on macOS 15 and later. Review access in System Settings › Privacy & Security › Local Network. Mounting a network volume and connecting to a server are separate permissions.
- Full Disk Access is optional for folders that macOS otherwise protects, such as app data and some backups. To grant it, open System Settings › Privacy & Security › Full Disk Access, click **+**, select `ArkeX.app`, and reopen ArkeX. For the development build, select `target/debug/ArkeX.app` inside the checkout. To revoke access, turn ArkeX off in the same panel. [Apple’s file access guide](https://support.apple.com/guide/security/controlling-app-access-to-files-secddd1d86a6/web)

macOS records and enforces your choices. Standard file ownership and system protections still apply.

### Android MTP devices

ArkeX tries direct USB first. If opening reports exclusive access, ArkeX prioritizes taking
over the interface before trying ImageCaptureCore: it temporarily
terminates only the current user's verified `ptpcamerad` and `mscamerad-xpc` processes, then
immediately retries USB once. If takeover fails or no service can be released, it falls back
to a public ImageCaptureCore client session. Other USB errors go directly to that fallback
without terminating services. macOS may restart those processes; no launchd setting or persistent
helper is installed. This can interrupt a concurrent camera import. No camera process is
terminated after an ordinary file operation failure. MTP deletion is permanent and uses the
existing remote-operation confirmation; uploads publish through app-owned temporary names.

### iPhone photos

ArkeX reads the connected iPhone through the system USB multiplexer and standard AFC service.
Unlock the phone and establish trust with this computer first. The adapter uses the existing
system pairing record; it does not create a pairing or reset trust. DCIM folders and image files
are exposed read-only. Upload, delete, rename and directory creation are refused before opening
a device. System camera services are not terminated for AFC access. Selected photo content can
be cached locally for previews, including bounded HEIC/HEIF sources for the macOS image decoder.

### Keychain credentials

- Passwords for SFTP and WebDAV locations, and passphrases for SFTP private key files, are saved in macOS Keychain (`com.arkex.app.remote`, account `ArkeX:<scheme>://<user>@<host>:<port>`) only when you tick **Remember**. Private key file contents are never copied into Keychain, and app-managed SMB credentials stay session-only.
- If Keychain access is denied, cancelled, locked or unavailable when saving, ArkeX keeps your verified sign-in active for the current session and notifies you that the credentials were not saved.
- ArkeX uses standard macOS 13.0+ Keychain Services without weakening item access control lists or modifying your default keychain or search list. Ad hoc signed builds change code identity on rebuild, so macOS may ask for Keychain access again after an ad hoc rebuild; signing with a stable Apple identity (`ARKEX_MACOS_SIGN_IDENTITY` or Developer ID) preserves Keychain access across rebuilds.

### Optional background index service

Settings › Search › Live updates registers the bundled `com.arkex.app.indexd` LaunchAgent through
SMAppService on macOS 13 or later. It runs `arkex --indexd run` as the signed-in user, without a
window or administrator privileges. The app never registers it during installation or startup.
macOS can require approval in System Settings › General › Login Items; ArkeX shows that state
and a link to the settings. Removing the service unregisters it and stops its process.
ArkeX waits up to 30 seconds for removal to complete. A timeout does not cancel the system's
operation: further changes report busy until its completion arrives, while status queries remain
available. If the system drops the completion entirely, relaunch ArkeX before retrying.

Adding an external folder saves its selection without turning on This Mac search. When
search is enabled, the app walks those folders separately from the home index. Automatic
indexing in the app and the background service lists the user's system Pictures and Music
folders by name and skips everything inside them. This includes redirected targets. Native
Photos and Music library packages elsewhere, applications (.app) and bundles (.bundle)
are also searchable only by name. Other folders with similar names stay in scope.
Automatic scans skip dot files, hidden entries and the contents of hidden directories,
regardless of the file browser's visibility settings. Hidden directories and these packages
cannot be added as search roots. You can still browse them manually.
macOS may request access when you open protected locations.

The daemon lists metadata in the same visible-home scope used by This Mac search and does not
read file contents. Its private socket is under the user's ArkeX cache directory. The bounded
change journal stays in memory while the process runs; an event gap or daemon restart requires
a rebuild. SMAppService approval does not bypass Files & Folders permissions, Full Disk Access,
or POSIX ownership and permissions. Denied or incomplete listings remain errors.

## Native disk maintenance on macOS and Linux

Volume Properties separates General information from a Disk Tools tab. Entering Disk Tools
reads native disk metadata on a worker. Mount, unmount, check and repair execute in that pane
and report results inline, using diskutil on macOS or UDisks2 on Linux. The system disk manager
opens directly; no intermediate ArkeX tool window is created. The tools pane shows native
capacity, usage, access, device and available encryption/snapshot facts. APFS shared-storage
remainder includes other volumes and container overhead; a selected snapshot is labeled as such,
and is not presented as the whole volume group. Other filesystems use their native ordinary
capacity data. Missing information is omitted. Actions and results remain visible below the
scrolling information area. Unmount and repair require
confirmation; unmount is never forced. Availability depends on the filesystem and current mount
state. Repair requires an unmounted writable volume; protected system volumes remain under the
system manager's control. The system owns any required authorization. No persistent privileged
helper, policy change or new background service is installed.

A filesystem repair cannot be safely interrupted. ArkeX keeps its Properties window open while
its request runs and does not terminate native repair processes. Quitting the app can leave the
system operation running; inspect its result with the system disk manager. Mount/unmount changes
can be reversed by selecting the opposite operation. Repairs have no automatic undo. Erasing,
partitioning, encryption and recovery are available through the system disk manager, rather than
through ArkeX commands. Windows Format, Disk Cleanup and fast-copy options remain Windows-only.

## Windows

The installer, portable mode, registry integration and service described below apply to Windows.

## Files and shortcuts

- Settings live in `%APPDATA%\ArkeX`; the search index, the log and downloaded updates in
  `%LOCALAPPDATA%\ArkeX`, alongside learned context menu labels and icons, without file names.
  Menu learning is disabled while "Remember folders you visit" is off.
- "Start when I sign in to Windows" is a shortcut in your Startup folder, and "Show ArkeX in the Start
  menu" one in your Start menu folder.
- Passwords for SFTP, WebDAV and FTP locations go to Windows Credential Manager, and only when you tick
  "Remember".
- Tags you put on a file or folder are kept in `%APPDATA%\Arke\tags.jsonl`, and their names and colors
  with the item itself, so they are found again when another program moves it: on NTFS and ReFS drives
  and most file servers in a stream beside its data, `arke.tags`, on Linux in the attribute
  `user.xdg.tags`. The contents and the date modified stay as they are. Taking the last tag off takes
  it away. Items of sync folders and online-only files get none. On a shared folder, others who look
  for it can read it. It stays with tagged items after Arke is removed; other programs ignore it.
  `tags.jsonl` also notes up to when each folder was looked through for files that came with tags, by
  the number the drive has for the folder.

## The installer

The installer, if you use it, adds the uninstall entry Windows lists in Settings › Apps, for your
account, or for all users when you install it there. Only an all-users install asks for administrator
approval; it also writes the COM class described below.

## The search service

Settings › Search › Live updates installs a small Windows service, with administrator approval. It
reads only the file system's change journal and master file table, never file contents, and never
reports names inside other users' profile folders. Windows keeps it under
`HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\ArkeXIndex`. You can remove it from the same
place.

## Open folders in ArkeX

The optional "Open folders in ArkeX" setting makes ArkeX the folder handler for your Windows account.

**For your account**, under `HKEY_CURRENT_USER\Software\Classes`: the `open` and `explore` verbs of
`Folder`, so every folder the shell opens ("Show in folder" of browsers and editors included) starts
ArkeX instead of File Explorer, and its `opennewwindow` verb, so File Explorer's "Open in new window"
opens a new ArkeX window. For the places Win+E opens (Quick access, Home and This PC) that verb is
set to Windows' own value under their `CLSID`, so Win+E stays as it was. Whatever ArkeX can't show,
such as Control Panel, is handed straight to File Explorer. Only with "Win+E opens ArkeX too", the
Win+E handler as well.

**For programs running as administrator**, such as Task Manager's "Open file location": they don't
read per-user registrations, so turning the setting on also asks once for administrator approval to
register ArkeX's folder-open COM class under `HKEY_LOCAL_MACHINE\Software\Classes` (`CLSID` and `AppID`
`{CB343625-940D-4FF9-934E-BF699D729ED6}`, with "run as the signed-in user", so ArkeX never runs as
administrator). Declined, only those programs keep using File Explorer.

**Undoing it.** Whatever was there before is saved to `%APPDATA%\ArkeX\folder-handler-backup.json` and
put back exactly when you turn the setting off or run `arkex --restore-explorer`. Turning it off or
removing ArkeX asks to remove the COM class again.

**A copy you didn't install** (an exe run from where you downloaded or copied it, not the
installer's, winget's or Scoop's) puts the same values back each time it quits, without turning the
setting off: while it isn't running, folders open in File Explorer, so moving or deleting the exe
never leaves folders that don't open. The next time it starts, it registers again. An update that
restarts it keeps the registration. While ArkeX runs, renaming its exe or moving it to another folder
of the same drive is followed: the registration names the new place at once. Programs running as
administrator need the approval again for that place ("Fix" under the setting).

**A portable copy** (with an `arkex-data` folder or a `portable` file next to it) never registers
anything, and shows the setting off. When it starts and finds folders registered to an ArkeX exe
that is gone, or to itself (registered before it was made portable), it puts back what was there
before, as `arkex --restore-explorer` does, and turns that copy's setting off; another program's
values and another copy of ArkeX that is still there are left alone.

ArkeX also keeps watching for new File Explorer windows for the cases the registration can't reach,
such as `explorer.exe /select,...`. It hides such a window, opens its folder in ArkeX and closes the
window, or shows it again if ArkeX can't open the folder; when a program running as administrator
asked for it, the window is hidden the moment it appears. Clicking the taskbar's File Explorer icon
can make Windows show one of its own windows that is otherwise always hidden, named
`MS_WebcheckMonitor`; ArkeX hides that one again. The log names each window ArkeX acts on and its
process. On PCs where Windows sends Win+E straight to File Explorer without
asking the registration (a change Windows has been rolling out since late 2026), ArkeX takes Win+E with
a keyboard hook while it runs in the background: it only reacts to E while a Windows key is held and
never records what you type. When File Explorer opens at Home or This PC anyway, the log gets one line
saying how long ago a key and a Windows key reached the hook, and whether Shift, Ctrl or Alt was held
with a Win+E; when the program in front ran as administrator (Windows passes none of its keys to
the hook then), also that program's file name. When a program running as administrator asks File
Explorer for a window, which ArkeX can't take from it, the log names that program. Where no hook
runs, the line says instead what ArkeX read to decide that Windows doesn't send Win+E straight to
File Explorer. Each Win+E ArkeX takes gets
a line too: how long the hook took, and whether another program's keyboard hook kept the key or sent
it again. The same Windows change sends the taskbar's File Explorer icon straight to File Explorer,
which ArkeX does not work around: Settings › Integration says so under the setting, and the way to
have the icon open ArkeX is to unpin File Explorer from the taskbar and pin ArkeX instead.

## Folders you have no permission to open

On Windows, "Get access permanently…" asks for administrator approval before adding the current
account to the folder's permissions. This change survives removal of ArkeX and can be reversed
in the folder's Properties › Security. Protected system identities remain excluded.

**On Linux**, the setting makes ArkeX the app that opens folders (`inode/directory`) in your
`mimeapps.list` under `~/.config` (the desktop's own, such as `kde-mimeapps.list`, where it has
one), and lets ArkeX answer for the desktop's file manager on the session bus
(`org.freedesktop.FileManager1`), which browsers' "Show in folder" and the desktops' own tools call.
With no ArkeX running, the bus starts one for the call, through an activation file under
`~/.local/share/dbus-1/services`. Turning the setting off puts back what was there before. Nothing
outside your home folder changes.

GNOME's Home folder key (Super+E) opens whatever app opens folders, so it opens ArkeX with the
setting on. KDE Plasma's Meta+E is a shortcut of Dolphin itself and keeps opening it. To have it
open ArkeX: System Settings › Keyboard › Shortcuts, find Dolphin and remove Meta+E from it, then
Add New › Application, choose ArkeX, and give it Meta+E.

## Folders you have no permission to open

On Windows, a folder whose permissions refuse your account says so, with **Get access permanently…**, as File
Explorer's "Click Continue to permanently get access to this folder" does. After administrator
approval it adds your account to the folder's permissions with Full control, passed on to its
subfolders and files: the same change File Explorer makes. It stays after ArkeX is removed; take it
back in the folder's Properties › Security. Windows' own folders (System Volume Information,
WindowsApps, the Windows folder, and other folders that are both hidden and system) get no button.

## Network access

ArkeX goes online to check GitHub for updates (optional), download them, and reach network
shares, SFTP, WebDAV and FTP locations you explicitly open.

If GitHub is slow or blocked where you are, Settings › About and updates › Download route sends update
checks and downloads through a mirror (an `https://` address put in front of GitHub's) or an HTTP
proxy (`host:port`) you choose. ArkeX ships none of its own and uses one only if you type it in.
Whoever runs it sees your IP address and which ArkeX version you check for or download; nothing else
goes through it. When it fails, ArkeX asks GitHub directly and says so under the setting. ArkeX installs
only downloads signed with its own key, so a mirror or proxy can't slip in a changed or older version.

## Removing ArkeX

Settings › About and updates › **Remove ArkeX from this PC**. It turns off "Open folders in ArkeX" and
puts the previous folder handler back, removes the search service if you installed it (Windows asks
for administrator approval for that part), the shortcuts, saved SFTP, WebDAV and FTP passwords,
the jump list, `%LOCALAPPDATA%\ArkeX`, `%APPDATA%\ArkeX` (unless you tick "Keep my settings") and finally the exe
itself, then shows what it removed.

From a terminal or a script: `arkex --uninstall`, with `--keep-settings`, `--quiet` (no dialogs, only
the administrator prompt) or `--dry-run` (only lists what it would remove). Installed with Scoop?
`arkex --uninstall` leaves the exe to it; remove it with `scoop uninstall arkex`.

Removing an installed ArkeX by hand instead? Turn "Open folders in ArkeX" off (or run
`arkex --restore-explorer`) **before** deleting the exe, so folders keep opening in File Explorer:
Windows starts the exe from where it was registered and doesn't fall back to File Explorer when it is
gone. Already deleted it and folders don't open? Run `arkex --restore-explorer` with any copy of ArkeX,
a portable one too.
