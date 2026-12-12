# The NTFS change journal and ArkeX

(Linux: see [On Linux](#on-linux).)

Every NTFS drive keeps a change journal (the USN journal): a running list of the files and folders
that were created, renamed, changed or deleted on it. Windows keeps it, not ArkeX, and one journal is
shared by every program that reads it, such as Windows Search, backup tools and Everything.

## How ArkeX uses it

Only with the optional search service (Settings › Search › Live updates (background service)). ArkeX stores how far it
had read along with its index; when it starts again, it reads what changed while it was closed and
the index is current at once. Without the service, ArkeX doesn't read the journal at all and keeps
the index current with folder watching instead.

ArkeX only reads the journal. It never changes its size and never deletes it.

## When the journal doesn't reach back far enough

The journal has a maximum size, 32 MB by default on most drives: roughly a day of normal use, a few
hours on a very busy drive. Once it is full, the oldest entries are dropped. If ArkeX was closed
longer than that, or the journal was deleted or replaced, ArkeX can't tell what changed and rebuilds
that index instead: with the search service it reads the drive's file table directly, which takes
about 10 to 40 seconds for a few million files. The previous index keeps answering searches
meanwhile. This is expected and not an error; the log says why it happened
(`global search: rebuilding C:\: ...`).

Leaving ArkeX running in the tray (Settings › General › Keep running after closing windows) means it
keeps reading as changes happen, so this rarely comes up.

## Why ArkeX no longer offers to make the journal larger

Earlier versions let you raise the journal size in Settings. Windows can make an existing journal
larger, but it never makes one smaller again: asked for a smaller size, it keeps the current one
and still reports success. This was checked on Windows 11 by asking for 32 MB on a 128 MB journal,
waiting, filling the journal until Windows trimmed it, and remounting the drive; the journal stayed
at its larger size every time (see [#150](https://github.com/wmltogether/ArkeX/issues/150)).

Since the journal is shared, a larger one is a change to your system that other programs see too,
and since rebuilding ArkeX's index takes seconds, ArkeX doesn't need it.

## Going back to the default size

A larger journal does no harm besides the disk space it takes. If you want that space back, the
only way is to delete the journal and let a new one be created, which needs an administrator
command prompt:

```bat
fsutil usn queryjournal C:
fsutil usn deletejournal /n C:
```

On the system drive (usually `C:`), Windows creates a new journal of the default size within a few
seconds. On other drives, create it yourself; `m=0 a=0` means "the default size for this drive":

```bat
fsutil usn createjournal m=0 a=0 D:
```

What this does to other programs: every program that reads the journal sees a new one and has to
look through the drive again to know what changed. Windows Search re-indexes the folders it
covers, backup tools that use the journal may compare files on their next run instead of using the
journal, and Everything and ArkeX rebuild their indexes. Your files and settings are not touched.
Don't do this on a server that uses DFS Replication: it resynchronizes the replicated folders.

## On Linux

Linux file systems keep no such journal, so on Linux the search service keeps one itself. It's
the same switch (Settings › Search › Live updates (background service)), approved with your
administrator password.

- **What it is.** A systemd service, `arkex-indexd.service`, that starts at boot and follows each
  disk ArkeX indexes as a whole with fanotify: one mark per file system, however many folders it
  has. Without it ArkeX watches folders with inotify, which needs one watch per folder and runs out
  on large disks (ArkeX then says some folders update only daily).
- **What it records.** Only the paths that changed, never what's in the files, in
  `/var/lib/arkex-indexd`. The newest 262,144 changes per disk are kept, about a day of a busy
  disk; when ArkeX was closed longer than that, it walks that disk again, as on Windows.
- **Who sees what.** It answers only the users who installed it (each user who turns it on is
  added), and each of them hears only of changes in folders they can open themselves: another
  user's private home folder stays private.
- **btrfs.** Subvolumes (Fedora's and openSUSE's `/` and `/home`) are followed through the file
  system's top level, which the service mounts read-only where only it sees it.
- **When it starts over.** A disk's journal is saved when the service stops and taken up at the
  next start. After a crash or power loss, or for a disk that was unmounted, the journal starts
  anew and ArkeX walks that disk once. Changes made while the service isn't running (the last
  moments of a shutdown, another system on the same disk) aren't recorded; ArkeX's daily check
  catches them.
- **Which program it runs.** A package's `/usr/bin/arkex`, where it is, so updating the package
  updates the service. ArkeX run from anywhere else (the tarball in a home folder, `/opt`) is
  copied to `/usr/local/sbin/arkex-indexd` first: what runs as root must be something only root
  can change, and under SELinux (Fedora, RHEL) only a program in a folder of programs may run
  unconfined, as the service needs to follow whole file systems.
- **Disks mounted later** (USB drives, `nofail` and automounted disks) are followed from the
  first time ArkeX asks about them: ArkeX walks such a disk once, then follows it. When a disk at a
  folder ArkeX indexes is unmounted, or another is mounted there, ArkeX walks that folder again.
- **Network and FUSE file systems** aren't followed: ArkeX watches those itself.
- **NixOS** builds `/etc` from its configuration, so the switch can't add the service there.
  Declare the ArkeX index service in the system configuration instead. This fork does not
  currently provide a NixOS module.
- **Removing it.** Turn the switch off again, or run `sudo arkex --indexd uninstall`. Removing
  ArkeX's package without doing so leaves a service that no longer starts; the command above, run
  with a copy of ArkeX, removes it.
