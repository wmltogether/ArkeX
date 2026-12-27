// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Directory entries ([`Entry`]) and the process-wide rules for which ones count as hidden.

#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(unix)]
mod posix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(all(unix, not(target_os = "macos")))]
use posix as platform;
#[cfg(windows)]
use windows as platform;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

#[cfg(not(any(unix, windows)))]
mod platform {
    pub(super) fn is_hidden(entry: &super::Entry) -> bool {
        entry.has_hidden_attribute()
    }
}

/// One directory entry. Names are `Arc<str>` so cloning the whole list only bumps refcounts.
#[derive(Clone, Debug)]
pub struct Entry {
    /// File name only, as listed (original case).
    pub name: Arc<str>,
    /// Lowercase name for sorting and type-ahead, computed on the background thread.
    pub sort_key: Arc<str>,
    /// File, folder or link.
    pub kind: EntryKind,
    /// Size in bytes; 0 for folders and links.
    pub size: u64,
    /// Last write time; `None` if unknown.
    pub modified: Option<SystemTime>,
    /// Creation time. Comes with the listing; other sources (search results) may not have it.
    pub created: Option<SystemTime>,
    /// When anything about the item last changed, its name, place and times included; `None`
    /// where the listing doesn't say (servers, search results). See [`Self::last_changed`].
    pub changed: Option<SystemTime>,
    /// Windows-compatible attribute encoding used by the index and journal. Native adapters
    /// project supported flags into this encoding; POSIX permissions stay in `mode`.
    pub attributes: u32,
    /// Native directory-package classification, filled on background threads.
    pub(crate) package: OnceLock<bool>,
    #[cfg(target_os = "macos")]
    pub(crate) system_path_hidden: bool,
    /// Whether optional Finder metadata was read; indexing must retry an unknown result.
    #[cfg(target_os = "macos")]
    pub(crate) finder_visibility_known: bool,
    /// Allocated bytes reported by POSIX metadata; unknown for virtual or indexed entries.
    #[cfg(unix)]
    pub(crate) allocated_size: Option<u64>,
    /// Unix `st_mode`, file type bits included, so a file whose permissions are all off still has
    /// one; 0 when the source has none (native Windows listings, indexes, most archives).
    pub mode: u32,
    /// Windows' sort key for the name, made when first needed ([`Self::collation`]). Whatever
    /// builds an entry under another name starts this afresh.
    pub(crate) collation: OnceLock<Arc<[u8]>>,
    /// The name File Explorer shows for a folder whose `desktop.ini` names it (#370), such as
    /// "文件" for Documents; it sorts, filters and jumps by that name. Paths use [`Self::name`].
    pub shown: Option<Arc<str>>,
}

/// What an [`Entry`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntryKind {
    /// Regular folder.
    Dir,
    /// Regular file (anything that is not a folder or link).
    File,
    /// Symlink or junction (a Windows reparse point).
    Link {
        /// The link target is a folder (Windows: the reparse point has the directory attribute).
        is_dir: bool,
    },
}

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Process-wide hiding rules from settings: whether dot-prefixed names count as hidden,
/// and whether protected system files are shown.
static DOT_HIDDEN: AtomicBool = AtomicBool::new(cfg!(unix));
static SHOW_PROTECTED: AtomicBool = AtomicBool::new(false);
/// Bumped whenever the rules change; cached listings filtered under old rules are stale.
static HIDDEN_RULES: AtomicU32 = AtomicU32::new(0);

/// Changes the hiding rules. Returns whether they changed (open folders need a relist).
pub fn set_hidden_rules(dot_hidden: bool, show_protected: bool) -> bool {
    let dot_hidden = effective_dotfile_rule(dot_hidden);
    let changed = (DOT_HIDDEN.swap(dot_hidden, Ordering::Relaxed) != dot_hidden)
        | (SHOW_PROTECTED.swap(show_protected, Ordering::Relaxed) != show_protected);
    if changed {
        HIDDEN_RULES.fetch_add(1, Ordering::Relaxed);
    }
    changed
}

/// Resolves a stored visibility preference against the native dot-name policy.
pub const fn effective_dotfile_rule(preference: bool) -> bool {
    platform::dotfile_rule(preference)
}

/// Current version of the hiding rules.
pub fn hidden_rules_version() -> u32 {
    HIDDEN_RULES.load(Ordering::Relaxed)
}

pub(crate) fn dotfiles_hidden() -> bool {
    DOT_HIDDEN.load(Ordering::Relaxed)
}

pub(crate) fn is_macos_metadata(name: &str) -> bool {
    cfg!(target_os = "macos") && matches!(name, ".DS_Store" | ".localized")
}

/// Metadata that macOS/Linux tools scatter beside real files. Archives ignore these entries on
/// every platform: they are not shown, compressed, extracted, or added to an archive.
pub fn is_archive_junk(name: &str) -> bool {
    let metadata = matches!(
        name.to_ascii_lowercase().as_str(),
        ".ds_store"
            | ".localized"
            | "__macosx"
            | ".trash"
            | ".spotlight-v100"
            | ".fseventsd"
            | ".temporaryitems"
            | ".appledouble"
            | ".appledb"
            | ".appledesktop"
            | ".documentrevisions-v100"
            | ".directory"
            | ".gvfs"
            | "icon\r"
    );
    metadata
        || name
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".trash-"))
        || name.strip_prefix("._").is_some_and(|rest| !rest.is_empty())
}

/// Hidden attribute bit.
pub(crate) const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
/// System attribute bit (with Hidden: a protected system file).
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
/// Data is not local (legacy offline files).
pub(crate) const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
/// Opening the file recalls it from the cloud.
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
/// Reading the data recalls it from the cloud (OneDrive "online-only").
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Cloud file pinned with "Always keep on this device".
const FILE_ATTRIBUTE_PINNED: u32 = 0x8_0000;
/// Cloud file set to "Free up space" (kept online-only).
const FILE_ATTRIBUTE_UNPINNED: u32 = 0x10_0000;
/// The attributes of an item whose content isn't here, any of them.
const ONLINE_ONLY: u32 =
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE;
/// Has a reparse point. Cloud Files placeholders are reparse points with a cloud tag, so a plain
/// file without one inside a sync root hasn't been taken over by the sync client yet.
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// What the sync client reports beyond the attributes (read per item from the Cloud Files API).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloudSync {
    /// A placeholder the sync client hasn't marked in sync: uploading, downloading or waiting.
    Syncing,
    /// A plain file the sync client hasn't converted to a placeholder: not synced yet, or held
    /// back by an error (name not allowed, too large, ...).
    NotSynced,
    /// A folder holding something online-only. Once opened it is a folder like any other by its
    /// attributes, whatever is in it.
    OnlineOnly,
    /// Left out of the sync on purpose: it is on this PC only.
    Excluded,
}

/// Whether an item with these `attributes` is online-only: see [`Entry::is_cloud_placeholder`].
pub const fn is_online_only(attributes: u32) -> bool {
    attributes & ONLINE_ONLY != 0
}

/// Cloud state of one item, as shown after its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CloudStatus {
    /// Content isn't local (online-only).
    OnlineOnly,
    /// Available on this device.
    Local,
    /// "Always keep on this device".
    Pinned,
    /// Transfer pending or running.
    Syncing,
    /// Not synced (or a sync error).
    NotSynced,
}

/// Sync states for one folder's items from attributes alone, before any per-item reads: plain
/// files (no reparse point) count as not synced. Only meaningful inside a Cloud Files sync root,
/// and only when the folder holds at least one placeholder; a folder without any is either fully
/// outside the client's control or a provider without placeholders, and flagging every item there
/// would be noise. System files (`desktop.ini`) are left alone.
pub fn unsynced_by_attributes(entries: &[Entry]) -> Vec<Arc<str>> {
    let placeholder = |e: &Entry| e.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    if !entries.iter().any(placeholder) {
        return Vec::new();
    }
    entries
        .iter()
        .filter(|e| !placeholder(e) && !e.is_system() && !matches!(e.kind, EntryKind::Link { .. }))
        .map(|e| Arc::clone(&e.name))
        .collect()
}

impl Entry {
    /// Creates an entry with no creation time; also computes the lowercase `sort_key`.
    pub fn new(
        name: impl Into<Arc<str>>,
        kind: EntryKind,
        size: u64,
        modified: Option<SystemTime>,
        attributes: u32,
    ) -> Self {
        let name: Arc<str> = name.into();
        let sort_key = lowercase(&name);
        Self {
            name,
            sort_key,
            kind,
            size,
            modified,
            created: None,
            changed: None,
            attributes,
            package: OnceLock::new(),
            #[cfg(target_os = "macos")]
            system_path_hidden: false,
            #[cfg(target_os = "macos")]
            finder_visibility_known: false,
            #[cfg(unix)]
            allocated_size: None,
            mode: 0,
            collation: OnceLock::new(),
            shown: None,
        }
    }

    /// The name's place in File Explorer's name order (`collate.rs`), made the first time it's
    /// asked for: the name shown, as there.
    pub fn collation(&self) -> &[u8] {
        self.collation
            .get_or_init(|| crate::collate::key(self.shown_name()))
    }

    /// The name shown: the one `desktop.ini` gives (#370), else the file name.
    pub fn shown_name(&self) -> &str {
        self.shown.as_deref().unwrap_or(&self.name)
    }

    /// [`Self::shown_name`] in lowercase, as [`Self::sort_key`] is for the file name.
    pub fn shown_key(&self) -> std::borrow::Cow<'_, str> {
        match &self.shown {
            Some(shown) => std::borrow::Cow::Owned(shown.to_lowercase()),
            None => std::borrow::Cow::Borrowed(&self.sort_key),
        }
    }

    /// The same item shown as `shown` (`None`: by its file name); it sorts by that name.
    #[must_use]
    pub fn with_shown(&self, shown: Option<Arc<str>>) -> Self {
        Self {
            shown,
            collation: OnceLock::new(),
            ..self.clone()
        }
    }

    /// The same item under another name (the lowercase sort key follows it).
    #[must_use]
    pub fn renamed(&self, name: &str) -> Self {
        Self {
            created: self.created,
            changed: self.changed,
            mode: self.mode,
            #[cfg(unix)]
            allocated_size: self.allocated_size,
            ..Self::new(name, self.kind, self.size, self.modified, self.attributes)
        }
    }

    /// Sets the creation time.
    #[must_use]
    pub const fn with_created(mut self, created: Option<SystemTime>) -> Self {
        self.created = created;
        self
    }

    /// The same entry with the time of its last change ([`Self::changed`]).
    #[must_use]
    pub const fn with_changed(mut self, changed: Option<SystemTime>) -> Self {
        self.changed = changed;
        self
    }

    /// When the item last changed or came here, as well as the listing tells. A copy keeps the
    /// modified date of what it was made from, so that date alone says nothing of when a file
    /// came; where the listing has no time for every change, the creation date does for a copy.
    pub fn last_changed(&self) -> Option<SystemTime> {
        self.changed.or_else(|| self.modified.max(self.created))
    }

    /// The same entry with a Unix `st_mode` ([`Self::mode`]).
    #[must_use]
    pub const fn with_mode(mut self, mode: u32) -> Self {
        self.mode = mode;
        self
    }

    /// Known native allocation, without opening content or estimating from the file length.
    pub const fn allocated_size(&self) -> Option<u64> {
        #[cfg(unix)]
        return self.allocated_size;
        #[cfg(not(unix))]
        {
            let _ = self;
            None
        }
    }

    /// Builds from a `std::fs::DirEntry`. On Windows `DirEntry::metadata()` reuses the
    /// FindNextFileW data, so there is no extra syscall.
    pub fn from_dir_entry(entry: &std::fs::DirEntry) -> Option<Self> {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = entry.metadata().ok()?;
        let item = Self::from_metadata(&name, &meta, || entry.path());
        #[cfg(target_os = "macos")]
        let item = item
            .with_macos_metadata(&entry.path(), &mut macos::SystemPaths::default())
            .ok()?;
        Some(item)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn with_macos_metadata(
        mut self,
        path: &std::path::Path,
        system_paths: &mut macos::SystemPaths,
    ) -> std::io::Result<Self> {
        self = system_paths.project(self, path);
        if !self.system_path_hidden && !self.has_hidden_attribute() {
            match macos::finder_hidden(path) {
                Ok(hidden) => {
                    self.finder_visibility_known = true;
                    if hidden {
                        self.attributes |= FILE_ATTRIBUTE_HIDDEN;
                    }
                }
                // Denied optional metadata must not remove an otherwise listable file.
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self)
    }

    /// Builds from metadata read without following links (`symlink_metadata`). `path` gives the
    /// item's whole path; only a link's is asked for.
    pub(crate) fn from_metadata(
        name: &str,
        meta: &std::fs::Metadata,
        path: impl FnOnce() -> PathBuf,
    ) -> Self {
        Self::from_metadata_with_link(name, meta, || is_dir_link(meta, path))
    }

    /// The caller supplies the target classification when its walk restricts link resolution.
    pub(crate) fn from_metadata_with_link(
        name: &str,
        meta: &std::fs::Metadata,
        directory_link: impl FnOnce() -> bool,
    ) -> Self {
        let attributes = attributes_of(meta);
        let ft = meta.file_type();
        let kind = if ft.is_symlink() {
            EntryKind::Link {
                is_dir: directory_link(),
            }
        } else if ft.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        let size = if matches!(kind, EntryKind::File) {
            meta.len()
        } else {
            0
        };
        let entry = Self::new(name, kind, size, meta.modified().ok(), attributes)
            .with_created(meta.created().ok())
            .with_changed(changed_of(meta))
            .with_mode(mode_of(meta));
        #[cfg(unix)]
        let entry = Self {
            allocated_size: Some(std::os::unix::fs::MetadataExt::blocks(meta).saturating_mul(512)),
            ..entry
        };
        entry
    }

    /// Folder, or a link to a folder: something to navigate into.
    pub const fn is_dir_like(&self) -> bool {
        matches!(self.kind, EntryKind::Dir | EntryKind::Link { is_dir: true })
    }

    /// Whether the host presents this directory as a document or application.
    pub fn is_package(&self) -> bool {
        self.is_dir_like() && self.package.get().copied().unwrap_or(false)
    }

    /// Records classification supplied by the filesystem adapter.
    #[must_use]
    pub fn with_package(self, package: bool) -> Self {
        Self {
            package: OnceLock::from(package),
            ..self
        }
    }

    /// Reads optional native package metadata once. Background thread only.
    /// Constructs the path only for an uncached directory on a supporting platform.
    pub fn read_package(&self, path: impl FnOnce() -> std::path::PathBuf) {
        if !self.is_dir_like() || self.package.get().is_some() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let path = path();
            if !crate::site::off_disk(&path) {
                crate::fs::debug_assert_not_ui_thread("package metadata", &path);
                if let Some(package) = macos::is_package(&path) {
                    let _ = self.package.set(package);
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = path;
    }

    /// Has the Hidden attribute (ignores the dot-prefix rule; see [`Self::concealed`]).
    pub const fn has_hidden_attribute(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_HIDDEN != 0
    }

    /// Hidden according to the native platform, independently of display preferences.
    pub fn is_hidden(&self) -> bool {
        platform::is_hidden(self)
    }

    /// Whether this entry is hidden under the current rules (see [`set_hidden_rules`]).
    pub fn concealed(&self, show_hidden: bool) -> bool {
        self.concealed_with(
            show_hidden,
            DOT_HIDDEN.load(Ordering::Relaxed),
            SHOW_PROTECTED.load(Ordering::Relaxed),
        )
    }

    /// Protected system files (both Hidden and System, e.g. `pagefile.sys`, `$Recycle.Bin`)
    /// stay hidden even with "show hidden items" on unless `show_protected`, as in Explorer.
    /// Other hidden items, and dot-prefixed names when `dot_hidden`, show only with `show_hidden`.
    pub fn concealed_with(
        &self,
        show_hidden: bool,
        dot_hidden: bool,
        show_protected: bool,
    ) -> bool {
        if self.always_concealed() {
            return true;
        }
        if self.has_hidden_attribute() && self.is_system() && !show_protected {
            return true;
        }
        !show_hidden && self.counts_as_hidden(&self.name, dot_hidden)
    }

    /// Metadata excluded from listings even when hidden items are shown.
    pub fn always_concealed(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.system_path_hidden || is_macos_metadata(&self.name);
        #[cfg(not(target_os = "macos"))]
        is_macos_metadata(&self.name)
    }

    /// Whether this name is hidden under the current visibility preference.
    fn counts_as_hidden(&self, name: &str, dot_hidden: bool) -> bool {
        self.has_hidden_attribute() || (effective_dotfile_rule(dot_hidden) && name.starts_with('.'))
    }

    /// A shown hidden entry is dimmed, including dot names in nested tree paths.
    pub fn dimmed(&self) -> bool {
        self.counts_as_hidden(
            crate::tree::leaf(&self.name),
            DOT_HIDDEN.load(Ordering::Relaxed),
        )
    }

    /// Has the System attribute.
    pub const fn is_system(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_SYSTEM != 0
    }

    /// Cloud placeholder (OneDrive Files On-Demand etc.): content is not local and
    /// **reading it triggers a download**. Thumbnails, system icons and previews must not
    /// touch it; only attributes from the listing are safe.
    pub const fn is_cloud_placeholder(&self) -> bool {
        is_online_only(self.attributes)
    }

    /// This entry as it will be once its cloud content is downloaded: the attributes that say it
    /// is online-only taken away. For asking what it would show (a thumbnail of what kind) without
    /// reading it (#1317).
    #[must_use]
    pub fn as_downloaded(&self) -> Self {
        let mut local = self.clone();
        local.attributes &= !ONLINE_ONLY;
        local
    }

    /// Cloud file pinned with "Always keep on this device" (attributes only).
    pub const fn is_cloud_pinned(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_PINNED != 0 && !self.is_cloud_excluded()
    }

    /// Left out of the sync by its attributes: Windows marks an item so (`CF_PIN_STATE_EXCLUDED`)
    /// with both the pinned and the unpinned one, whether the sync client made it a placeholder
    /// or not (measured, #2834).
    pub const fn is_cloud_excluded(&self) -> bool {
        const BOTH: u32 = FILE_ATTRIBUTE_PINNED | FILE_ATTRIBUTE_UNPINNED;
        self.attributes & BOTH == BOTH
    }

    /// The attribute bits the cloud state shown after the name comes from: online-only (recall
    /// and offline bits), pinned and unpinned. Two entries of one item that differ here draw a
    /// different mark.
    pub const fn cloud_attributes(&self) -> u32 {
        self.attributes & (ONLINE_ONLY | FILE_ATTRIBUTE_PINNED | FILE_ATTRIBUTE_UNPINNED)
    }

    /// Whether this item might have a sync state worth reading per item: a local Cloud Files
    /// placeholder (reparse point, content on disk). Online-only items never get a handle opened,
    /// and system files are skipped.
    pub const fn wants_sync_check(&self) -> bool {
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && !self.is_cloud_placeholder()
            && !self.is_system()
    }

    /// Cloud state shown after the name. `in_cloud`: the folder is inside a sync root; `sync`:
    /// what the sync client reported for this item, if anything. Online-only wins over everything
    /// (opening it would download); outside sync roots only online-only placeholders are marked,
    /// and inside them nothing is that is left out of the sync: a check would say it is backed up
    /// (#2834).
    pub const fn cloud_status(
        &self,
        in_cloud: bool,
        sync: Option<CloudSync>,
    ) -> Option<CloudStatus> {
        if self.is_cloud_placeholder() {
            return Some(CloudStatus::OnlineOnly);
        }
        if !in_cloud {
            return None;
        }
        Some(match sync {
            Some(CloudSync::Syncing) => CloudStatus::Syncing,
            Some(CloudSync::Excluded) => return None,
            _ if self.is_cloud_excluded() => return None,
            Some(CloudSync::NotSynced) => CloudStatus::NotSynced,
            Some(CloudSync::OnlineOnly) => CloudStatus::OnlineOnly,
            None if self.is_cloud_pinned() => CloudStatus::Pinned,
            None => CloudStatus::Local,
        })
    }

    /// The Read-only, Hidden, System and Archive attributes as letters ("RHSA" order, like the
    /// Attributes column in File Explorer); empty when none is set.
    pub const fn attribute_letters(&self) -> &'static str {
        attribute_letters(self.attributes)
    }

    /// What the Attributes column shows: the permissions as `ls -l` writes them (`rwxr-xr-x`)
    /// where the entry has a Unix mode. Unknown permissions stay empty on POSIX hosts.
    pub fn attributes_shown(&self) -> &'static str {
        if self.mode != 0 {
            permissions(self.mode)
        } else if cfg!(unix) {
            ""
        } else {
            self.attribute_letters()
        }
    }

    /// Whether this is a symlink or junction.
    pub const fn is_link(&self) -> bool {
        matches!(self.kind, EntryKind::Link { .. })
    }

    /// A shortcut arrow belongs on ordinary links, not symlinked packages such as the system
    /// apps macOS links into `/Applications`; those open and display as applications.
    pub fn shows_link_badge(&self) -> bool {
        self.is_link() && !self.is_package()
    }

    /// Lowercase extension without the dot. Empty for folders. Only the file name counts, so a
    /// nested tree row (`photos.2024\readme`, see [`crate::tree`]) has none.
    pub fn extension(&self) -> &str {
        if self.is_dir_like() {
            return "";
        }
        let name = crate::tree::leaf(&self.sort_key);
        match name.rfind('.') {
            Some(0) | None => "",
            Some(ix) => &name[ix + 1..],
        }
    }
}

/// `name` in lowercase, the same `Arc` when it has no capitals. Run for every item listed, so an
/// ASCII name (nearly all of them) takes one allocation and no walk over its `char`s.
fn lowercase(name: &Arc<str>) -> Arc<str> {
    if !name.is_ascii() {
        return if name.chars().any(char::is_uppercase) {
            name.to_lowercase().into()
        } else {
            Arc::clone(name)
        };
    }
    if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return Arc::clone(name);
    }
    let mut lower: Arc<str> = Arc::from(&**name);
    if let Some(lower) = Arc::get_mut(&mut lower) {
        lower.make_ascii_lowercase();
    }
    lower
}

/// Read-only attribute bit.
const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
/// Archive attribute bit.
const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;

/// Letters for every combination of R, H, S and A, indexed by those bits in that order.
const ATTRIBUTE_LETTERS: [&str; 16] = [
    "", "R", "H", "RH", "S", "RS", "HS", "RHS", "A", "RA", "HA", "RHA", "SA", "RSA", "HSA", "RHSA",
];

/// See [`Entry::attribute_letters`]. A table lookup, so sorting by it allocates nothing.
pub const fn attribute_letters(attributes: u32) -> &'static str {
    let mut ix = 0;
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        ix |= 1;
    }
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        ix |= 2;
    }
    if attributes & FILE_ATTRIBUTE_SYSTEM != 0 {
        ix |= 4;
    }
    if attributes & FILE_ATTRIBUTE_ARCHIVE != 0 {
        ix |= 8;
    }
    ATTRIBUTE_LETTERS[ix]
}

/// `rwxr-xr-x` for every permission and special bit combination, made at compile time, so the
/// column and sorting by it allocate nothing.
static PERMISSIONS: [[u8; 9]; 0o10000] = permission_table();

#[expect(
    clippy::large_stack_arrays,
    reason = "only ever run by the compiler, to make the static"
)]
const fn permission_table() -> [[u8; 9]; 0o10000] {
    // Read, write and run for owner, group and others, then the bit that replaces each `x`
    // (set-user-ID, set-group-ID, sticky) with its letters when `x` is on and off.
    const SPECIAL: [(u32, u8, u8); 3] = [
        (0o4000, b's', b'S'),
        (0o2000, b's', b'S'),
        (0o1000, b't', b'T'),
    ];
    let mut table = [[b'-'; 9]; 0o10000];
    let mut mode = 0;
    while mode < 0o10000 {
        let mut who = 0;
        while who < 3 {
            let bits = (mode >> (6 - 3 * who)) & 0o7;
            let row = &mut table[mode as usize];
            if bits & 0o4 != 0 {
                row[3 * who as usize] = b'r';
            }
            if bits & 0o2 != 0 {
                row[3 * who as usize + 1] = b'w';
            }
            let (special, on, off) = SPECIAL[who as usize];
            row[3 * who as usize + 2] = match (bits & 0o1 != 0, mode & special != 0) {
                (true, true) => on,
                (false, true) => off,
                (true, false) => b'x',
                (false, false) => b'-',
            };
            who += 1;
        }
        mode += 1;
    }
    table
}

/// The permissions of a Unix `mode` as `ls -l` writes them, without the file type letter.
pub fn permissions(mode: u32) -> &'static str {
    std::str::from_utf8(&PERMISSIONS[(mode & 0o7777) as usize]).unwrap_or_default()
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    posix::mode(meta)
}

#[cfg(not(unix))]
fn mode_of(_meta: &std::fs::Metadata) -> u32 {
    0
}

/// The inode's change time, which nothing but the kernel sets.
#[cfg(unix)]
fn changed_of(meta: &std::fs::Metadata) -> Option<SystemTime> {
    use std::os::unix::fs::MetadataExt;
    let secs = u64::try_from(meta.ctime()).ok()?;
    let nanos = u32::try_from(meta.ctime_nsec()).ok()?;
    SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

/// `std` doesn't tell it; the listings of [`crate::winfs`] do.
#[cfg(not(unix))]
fn changed_of(_meta: &std::fs::Metadata) -> Option<SystemTime> {
    None
}

#[cfg(windows)]
fn attributes_of(meta: &std::fs::Metadata) -> u32 {
    windows::attributes(meta)
}

#[cfg(target_os = "macos")]
fn attributes_of(meta: &std::fs::Metadata) -> u32 {
    macos::attributes(meta)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn attributes_of(_meta: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(windows)]
fn is_dir_link(meta: &std::fs::Metadata, _path: impl FnOnce() -> PathBuf) -> bool {
    windows::is_dir_link(meta)
}

/// A symlink doesn't say what it points at, so the target is asked: a second stat, for links
/// only. One that leads nowhere (or can't be followed) is no folder.
#[cfg(not(windows))]
fn is_dir_link(_meta: &std::fs::Metadata, path: impl FnOnce() -> PathBuf) -> bool {
    std::fs::metadata(path()).is_ok_and(|target| target.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_is_lowercase_and_skips_dotfiles() {
        let e = Entry::new("Photo.JPG", EntryKind::File, 1, None, 0);
        assert_eq!(e.extension(), "jpg");
        let e = Entry::new(".gitignore", EntryKind::File, 1, None, 0);
        assert_eq!(e.extension(), "");
        let e = Entry::new("a.b", EntryKind::Dir, 0, None, 0);
        assert_eq!(e.extension(), "");
        let sep = crate::tree::SEP;
        let e = Entry::new(
            format!("photos.2024{sep}readme"),
            EntryKind::File,
            1,
            None,
            0,
        );
        assert_eq!(e.extension(), "", "the folder's dot isn't the file's");
        let e = Entry::new(format!("a{sep}.env"), EntryKind::File, 1, None, 0);
        assert_eq!(e.extension(), "");
        let e = Entry::new(format!("a.b{sep}Notes.TXT"), EntryKind::File, 1, None, 0);
        assert_eq!(e.extension(), "txt");
    }

    /// The sort key is the name in lowercase, whatever its script, and the name itself (not a
    /// copy) when there is nothing to change.
    #[test]
    fn the_sort_key_is_the_name_in_lowercase() {
        for name in [
            "",
            "Report 12 FINAL.Txt",
            "ÉCLAIR.TXT",
            "ΟΔΟΣ.md",
            "İstanbul",
            "報告 A.docx",
            "\u{1F389} Party",
            "ｆｕｌｌ Ｗｉｄｅ",
            "\u{FFFD}B",
        ] {
            let entry = Entry::new(name, EntryKind::File, 0, None, 0);
            assert_eq!(*entry.sort_key, *name.to_lowercase(), "{name}");
        }
        for name in ["plain-name_01.txt", "報告.docx", "éclair"] {
            let entry = Entry::new(name, EntryKind::File, 0, None, 0);
            assert!(Arc::ptr_eq(&entry.name, &entry.sort_key), "{name}");
        }
    }

    /// Where the listing has a time for every change, that is when it last changed. Elsewhere it
    /// is the later of the dates there are: a copy keeps the modified date, not the creation date.
    #[test]
    fn the_last_change_is_told_as_well_as_the_listing_can() {
        let at = |secs| Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        let file = |modified| Entry::new("a.txt", EntryKind::File, 1, modified, 0);
        assert_eq!(file(None).last_changed(), None);
        assert_eq!(file(at(5)).last_changed(), at(5));
        let copied = file(at(5)).with_created(at(9));
        assert_eq!(copied.last_changed(), at(9));
        assert_eq!(copied.with_changed(at(7)).last_changed(), at(7));
        let renamed = file(at(5)).with_changed(at(7)).renamed("b.txt");
        assert_eq!(renamed.last_changed(), at(7));
    }

    /// As `ls -l` writes them, special bits in the `x` places; the file type bits don't show.
    #[test]
    fn permissions_are_written_as_ls_does() {
        assert_eq!(permissions(0o100_644), "rw-r--r--");
        assert_eq!(permissions(0o040_755), "rwxr-xr-x");
        assert_eq!(permissions(0o100_600), "rw-------");
        assert_eq!(permissions(0o100_000), "---------");
        assert_eq!(permissions(0o104_755), "rwsr-xr-x");
        assert_eq!(permissions(0o102_745), "rwxr-Sr-x");
        assert_eq!(permissions(0o041_777), "rwxrwxrwt");
        assert_eq!(permissions(0o041_776), "rwxrwxrwT");
    }

    #[test]
    fn the_attributes_column_shows_permissions_where_there_is_a_mode() {
        let file = Entry::new("a", EntryKind::File, 1, None, 0x1);
        assert_eq!(file.attributes_shown(), if cfg!(unix) { "" } else { "R" });
        assert_eq!(
            file.clone().with_mode(0o100_000).attributes_shown(),
            "---------"
        );
        assert_eq!(file.with_mode(0o100_640).attributes_shown(), "rw-r-----");
    }

    #[test]
    fn renaming_keeps_unix_permissions() {
        let original = Entry::new("draft.txt", EntryKind::File, 7, None, 0).with_mode(0o100_640);
        let renamed = original.renamed("Report.TXT");
        assert_eq!(renamed.mode, 0o100_640);
        assert_eq!(renamed.attributes_shown(), "rw-r-----");
        assert_eq!(&*renamed.name, "Report.TXT");
        assert_eq!(&*renamed.sort_key, "report.txt");
    }

    #[test]
    fn package_metadata_is_preserved_by_cloning_and_invalidated_by_renaming() {
        let entry = Entry::new("Document.bundle", EntryKind::Dir, 0, None, 0).with_package(true);
        assert!(entry.is_package());
        entry.read_package(|| panic!("Cached package metadata must not construct a path"));
        let entries = [entry.clone(), entry];
        assert!(entries.iter().all(Entry::is_package));
        assert!(!entries[0].renamed("ordinary").is_package());
        assert!(
            !Entry::new("file.app", EntryKind::File, 1, None, 0)
                .with_package(true)
                .is_package()
        );
        let remote = Entry::new("Editor.app", EntryKind::Dir, 0, None, 0);
        remote.read_package(|| std::path::PathBuf::from("sftp://host/Editor.app"));
        assert!(!remote.is_package());
        #[cfg(not(target_os = "macos"))]
        Entry::new("ordinary", EntryKind::Dir, 0, None, 0)
            .read_package(|| panic!("Unsupported platforms must not construct a path"));
    }

    #[test]
    fn symlinked_packages_open_and_display_like_bundles_not_links() {
        let link = Entry::new("Safari.app", EntryKind::Link { is_dir: true }, 0, None, 0)
            .with_package(true);
        assert!(link.is_package());
        assert!(!link.shows_link_badge());
        let folder = Entry::new("Folder Link", EntryKind::Link { is_dir: true }, 0, None, 0)
            .with_package(false);
        assert!(folder.shows_link_badge());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reads_package_metadata_through_a_symlink_to_an_app_bundle() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Tool.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        let link = dir.path().join("Tool Link.app");
        symlink(&app, &link).unwrap();
        let entry = std::fs::read_dir(dir.path())
            .unwrap()
            .find_map(|item| {
                let item = item.unwrap();
                (item.file_name().to_str() == Some("Tool Link.app"))
                    .then(|| Entry::from_dir_entry(&item))
                    .flatten()
            })
            .unwrap();
        assert!(matches!(entry.kind, EntryKind::Link { is_dir: true }));
        entry.read_package(|| link.clone());
        assert!(entry.is_package());
        assert!(!entry.shows_link_badge());
    }

    /// A listed file carries its mode, so its permissions show.
    #[cfg(unix)]
    #[test]
    fn a_listed_file_shows_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft.txt");
        std::fs::write(&path, b"x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let entry = std::fs::read_dir(dir.path())
            .unwrap()
            .find_map(|e| Entry::from_dir_entry(&e.unwrap()))
            .unwrap();
        assert_eq!(entry.attributes_shown(), "rw-r-----");
    }

    #[cfg(unix)]
    #[test]
    fn sparse_allocation_and_zero_permissions_survive_listing_and_rename() {
        use crate::{Fs, RealFs};
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(8 << 20)
            .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        let entry = RealFs.stat(&path).unwrap();
        let listed = RealFs
            .read_dir(dir.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(entry.attributes_shown(), "---------");
        assert_eq!(entry.attributes & FILE_ATTRIBUTE_READONLY, 0);
        assert_eq!(entry.allocated_size, Some(metadata.blocks() * 512));
        assert_eq!(listed.allocated_size, entry.allocated_size);
        assert_eq!(
            entry.renamed("renamed").allocated_size,
            entry.allocated_size
        );
        assert_eq!(
            crate::dirsize::file_on_disk(&entry, 4096),
            metadata.blocks() * 512
        );
    }

    /// A symlink to a folder is a folder, listed or stat'ed, as on Windows (#1703); one to a file,
    /// or to nothing, is not.
    #[cfg(unix)]
    #[test]
    fn a_symlink_to_a_folder_is_a_folder() {
        use crate::filetype::{FileKind, file_kind};
        use crate::fs::{Fs, RealFs};
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("real")).unwrap();
        std::fs::write(at("notes.txt"), b"x").unwrap();
        symlink(at("real"), at("to-folder")).unwrap();
        symlink("to-folder", at("to-link")).unwrap();
        symlink("notes.txt", at("to-file")).unwrap();
        symlink("gone", at("to-nothing")).unwrap();
        let listed: Vec<Entry> = RealFs
            .read_dir(dir.path())
            .unwrap()
            .collect::<std::io::Result<_>>()
            .unwrap();
        for (name, is_dir) in [
            ("to-folder", true),
            ("to-link", true),
            ("to-file", false),
            ("to-nothing", false),
        ] {
            let in_list = listed.iter().find(|e| &*e.name == name).unwrap();
            let alone = RealFs.stat(&at(name)).unwrap();
            for entry in [in_list, &alone] {
                assert_eq!(entry.kind, EntryKind::Link { is_dir }, "{name}");
                assert_eq!(file_kind(entry) == FileKind::Folder, is_dir, "{name}");
            }
        }
    }

    #[test]
    fn attribute_letters_follow_explorer_order() {
        assert_eq!(attribute_letters(0), "");
        assert_eq!(attribute_letters(FILE_ATTRIBUTE_ARCHIVE), "A");
        assert_eq!(attribute_letters(0x1 | 0x20), "RA");
        assert_eq!(attribute_letters(0x2 | 0x4 | 0x20), "HSA");
        assert_eq!(attribute_letters(0x1 | 0x2 | 0x4 | 0x20 | 0x400), "RHSA");
        // Other bits (directory, reparse point) don't show.
        assert_eq!(attribute_letters(0x10 | 0x400), "");
    }

    #[test]
    fn hidden_rules() {
        let plain = Entry::new("a.txt", EntryKind::File, 1, None, 0);
        let hidden = Entry::new("b.txt", EntryKind::File, 1, None, FILE_ATTRIBUTE_HIDDEN);
        let protected = Entry::new(
            "pagefile.sys",
            EntryKind::File,
            1,
            None,
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM,
        );
        let system_only = Entry::new("s.dll", EntryKind::File, 1, None, FILE_ATTRIBUTE_SYSTEM);
        let dot = Entry::new(".git", EntryKind::Dir, 0, None, 0);
        // Args: (show hidden, dot counts as hidden, show protected).
        // Native dot-name policy also applies to legacy preferences that were false.
        assert!(!plain.concealed_with(false, false, false));
        assert!(hidden.concealed_with(false, false, false));
        assert!(protected.concealed_with(false, false, false));
        assert_eq!(
            dot.concealed_with(false, false, false),
            cfg!(target_os = "macos")
        );
        // System without Hidden is not a protected system file.
        assert!(!system_only.concealed_with(false, false, false));
        // Show hidden: plain hidden items appear, protected system files stay hidden.
        assert!(!hidden.concealed_with(true, false, false));
        assert!(protected.concealed_with(true, false, false));
        // Protected files need their own switch, and still need "show hidden".
        assert!(!protected.concealed_with(true, false, true));
        assert!(protected.concealed_with(false, false, true));
        // Dot-hidden follows "show hidden".
        assert!(dot.concealed_with(false, true, false));
        assert!(!dot.concealed_with(true, true, false));
        assert!(!plain.concealed_with(false, true, false));
        for name in [".git", ".vscode"] {
            let entry = Entry::new(name, EntryKind::Dir, 0, None, 0);
            for preference in [false, true] {
                assert_eq!(
                    entry.concealed_with(false, preference, false),
                    effective_dotfile_rule(preference)
                );
                assert!(!entry.concealed_with(true, preference, false));
            }
        }
        let lookalike = Entry::new("project.git", EntryKind::Dir, 0, None, 0);
        assert!(!lookalike.concealed_with(false, true, false));
    }

    #[test]
    fn macos_metadata_is_concealed_independently_of_hidden_settings() {
        for name in [".DS_Store", ".localized"] {
            let entry = Entry::new(name, EntryKind::File, 0, None, 0);
            for show_hidden in [false, true] {
                assert_eq!(
                    entry.concealed_with(show_hidden, false, true),
                    cfg!(target_os = "macos")
                );
            }
        }
        for name in [
            "DS_Store",
            ".localized.txt",
            "localized",
            "custom.localized",
        ] {
            assert!(
                !Entry::new(name, EntryKind::File, 0, None, 0).concealed_with(true, true, true)
            );
        }
    }

    #[test]
    fn ordinary_system_lookalikes_remain_visible_with_hidden_items_shown() {
        use crate::{Fs, RealFs};

        let dir = tempfile::tempdir().unwrap();
        for name in [
            ".file",
            ".vol",
            ".nofollow",
            ".resolve",
            ".Spotlight-V100",
            ".fseventsd",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"ordinary file").unwrap();
            let entry = RealFs.stat(&path).unwrap();
            assert!(!entry.always_concealed());
            assert_eq!(entry.is_hidden(), cfg!(unix));
            assert_eq!(
                entry.concealed_with(false, false, true),
                cfg!(target_os = "macos")
            );
            assert!(!entry.concealed_with(true, false, true));
        }
        assert_eq!(RealFs.read_dir(dir.path()).unwrap().count(), 6);
    }

    #[test]
    fn cloud_status_priority() {
        let file = |attrs| Entry::new("a.txt", EntryKind::File, 1, None, attrs);
        let online = file(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS);
        let local = file(FILE_ATTRIBUTE_REPARSE_POINT);
        let pinned = file(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_PINNED);
        // Online-only shows anywhere and beats any reported state.
        assert_eq!(
            online.cloud_status(false, None),
            Some(CloudStatus::OnlineOnly)
        );
        assert_eq!(
            online.cloud_status(true, Some(CloudSync::Syncing)),
            Some(CloudStatus::OnlineOnly)
        );
        // Outside sync roots nothing else is marked.
        assert_eq!(local.cloud_status(false, Some(CloudSync::Syncing)), None);
        assert_eq!(local.cloud_status(true, None), Some(CloudStatus::Local));
        assert_eq!(pinned.cloud_status(true, None), Some(CloudStatus::Pinned));
        // A reported state beats the pinned attribute.
        assert_eq!(
            pinned.cloud_status(true, Some(CloudSync::Syncing)),
            Some(CloudStatus::Syncing)
        );
        assert_eq!(
            local.cloud_status(true, Some(CloudSync::NotSynced)),
            Some(CloudStatus::NotSynced)
        );
    }

    /// #2834: what is left out of the sync has no mark, as its attributes say it (the ones
    /// measured, on a placeholder and on a plain folder) or as the sync client does.
    #[test]
    fn nothing_left_out_of_the_sync_is_marked() {
        let folder = |attrs| Entry::new("node_modules", EntryKind::Dir, 0, None, attrs);
        for attrs in [0x0018_0410, 0x0018_0010] {
            let excluded = folder(attrs);
            assert!(!excluded.is_cloud_pinned());
            assert_eq!(excluded.cloud_status(true, None), None);
            assert_eq!(
                excluded.cloud_status(true, Some(CloudSync::NotSynced)),
                None
            );
            assert_eq!(
                excluded.cloud_status(true, Some(CloudSync::Syncing)),
                Some(CloudStatus::Syncing)
            );
        }
        for attrs in [0x410, 0x0008_0410] {
            let said = folder(attrs).cloud_status(true, Some(CloudSync::Excluded));
            assert_eq!(said, None);
        }
        assert!(folder(0x0008_0410).is_cloud_pinned());
    }

    /// Only the bits the mark comes from: pinning an item changes them, writing to it doesn't.
    #[test]
    fn cloud_attributes_are_the_bits_the_mark_comes_from() {
        let attrs = |bits| Entry::new("a.txt", EntryKind::File, 1, None, bits);
        let local = attrs(FILE_ATTRIBUTE_REPARSE_POINT);
        let pinned = attrs(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_PINNED);
        let freed = attrs(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_UNPINNED);
        assert_ne!(local.cloud_attributes(), pinned.cloud_attributes());
        assert_ne!(pinned.cloud_attributes(), freed.cloud_attributes());
        let archived = attrs(FILE_ATTRIBUTE_REPARSE_POINT | 0x20);
        assert_eq!(local.cloud_attributes(), archived.cloud_attributes());
        let online = attrs(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS);
        assert_ne!(local.cloud_attributes(), online.cloud_attributes());
    }

    #[test]
    fn sync_checks_only_local_placeholders() {
        let file = |attrs| Entry::new("a.txt", EntryKind::File, 1, None, attrs);
        assert!(file(FILE_ATTRIBUTE_REPARSE_POINT).wants_sync_check());
        assert!(!file(0).wants_sync_check());
        assert!(
            !file(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                .wants_sync_check(),
            "online-only items are never opened"
        );
        assert!(!file(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_SYSTEM).wants_sync_check());
    }

    #[test]
    fn plain_files_next_to_placeholders_are_not_synced() {
        let entry = |name: &str, attrs| Entry::new(name, EntryKind::File, 1, None, attrs);
        let synced = entry("synced.txt", FILE_ATTRIBUTE_REPARSE_POINT);
        let fresh = entry("fresh.txt", 0);
        let ini = entry("desktop.ini", FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM);
        let names = unsynced_by_attributes(&[synced.clone(), fresh.clone(), ini.clone()]);
        assert_eq!(names, vec![Arc::<str>::from("fresh.txt")]);
        // No placeholder at all: nothing is flagged.
        assert!(unsynced_by_attributes(&[fresh, ini]).is_empty());
        assert!(unsynced_by_attributes(&[synced]).is_empty());
    }
}
