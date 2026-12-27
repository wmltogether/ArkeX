// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Changes on phones and other portable devices (#737), on top of the single steps of
//! [`crate::mtp::Portable`]:
//!
//! - What the device allows ([`Access`]) is asked before anything is begun, and what it doesn't
//!   is refused then, never halfway. The answers are kept by storage ([`AccessBook`]), so the
//!   menus and drops can go by them without asking the device.
//! - A write that fails after the file was begun has what it left removed; when that can't be
//!   done (the cable was pulled), the error names the file ([`RemoteError::LeftBehind`]).
//! - A write counts as done once the device holds the whole size: only then may a moved
//!   original go.
//! - A move between the device's folders is the device's own where it has one; otherwise the
//!   caller copies by way of the PC ([`Remotes::moves_on_device`]), as it does for every copy.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arke_core::remote::RemoteUrl;

use super::{Remotes, TransferSink};
use crate::error::{RemoteError, RemoteResult};
use crate::mtp::{
    Access, AccessBook, Device, NewFile, Object, Portable, WriteFailure, child_path,
    parent_and_name, storage_of,
};

impl Remotes {
    /// Shares the hub's services while binding every portable source and destination for one
    /// complete operation, including recursive copying, source removal, cleanup and rollback.
    /// Collect the locations before the first I/O of that operation.
    pub fn for_operation(&self, urls: &[RemoteUrl]) -> RemoteResult<Self> {
        let mut bound = HashMap::new();
        for url in urls.iter().filter(|url| url.scheme.is_portable()) {
            if !bound.contains_key(&url.host)
                && let Some(adapter) = self.portable_for(url)?.bind_attachment(&url.host)?
            {
                bound.insert(url.host.clone(), adapter);
            }
        }
        let mut operation = self.clone();
        if !bound.is_empty() {
            operation.portable = Arc::new(OperationDevices {
                base: Arc::clone(&self.portable),
                bound,
            });
        }
        Ok(operation)
    }

    /// What the devices said they allow, for the checks that have no hub at hand (a drop).
    pub fn phone_access_book(&self) -> Arc<AccessBook> {
        Arc::clone(&self.phones)
    }

    /// What the device of `url` allows in the storage `url` is in, as it said when last asked;
    /// `None` when it wasn't asked yet. Memory only: for the UI thread.
    pub fn phone_access(&self, url: &RemoteUrl) -> Option<Access> {
        if url.scheme == arke_core::remote::Scheme::Afc {
            return Some(Access::default());
        }
        self.portable_for(url).ok()?;
        self.phones.get(&url.host, &url.path)
    }

    /// Asks the device what it allows in the storage `url` is in, now, and keeps the answer.
    pub fn ask_phone_access(&self, url: &RemoteUrl) -> RemoteResult<Access> {
        let adapter = match self.portable_for(url) {
            Ok(adapter) => adapter,
            Err(error) => {
                self.phones.forget(&url.host);
                return Err(error);
            }
        };
        let revision = self.phones.revision();
        let result = (|| {
            let attachment = adapter.attachment_identity(&url.host)?;
            let access = if url.scheme == arke_core::remote::Scheme::Afc {
                Access::default()
            } else {
                adapter.access(&url.host, &url.path)?
            };
            if attachment != adapter.attachment_identity(&url.host)? {
                return Err(RemoteError::DeviceGone);
            }
            if let (Some(storage), Some(attachment)) = (storage_of(&url.path), attachment) {
                self.phones
                    .set(&url.host, &attachment, storage, access, revision);
            }
            Ok(access)
        })();
        if result.is_err() {
            self.phones.forget(&url.host);
        }
        result
    }

    /// Whether the device of `url` has left a request unanswered for a while: Windows is reading
    /// everything on it again ([`crate::mtp::Portable::stalled`]). Memory only: for the UI thread.
    pub fn phone_stalled(&self, url: &RemoteUrl) -> bool {
        url.scheme.is_portable()
            && self
                .portable_for(url)
                .is_ok_and(|adapter| adapter.stalled(&url.host))
    }

    /// The user left a folder of the device of `url` while it was stalled: what only looked at it
    /// is withdrawn from the driver where it can be. Returns at once.
    pub fn give_up_on_phone(&self, url: &RemoteUrl) {
        if url.scheme.is_portable()
            && let Ok(adapter) = self.portable_for(url)
        {
            adapter.give_up(&url.host);
        }
    }

    /// Mutations always revalidate permissions; cached UI state is only an affordance.
    fn phone_access_now(&self, url: &RemoteUrl) -> RemoteResult<Access> {
        self.ask_phone_access(url)
    }

    /// After a listing of `url`: what the storages listed allow (at the device's top), or the
    /// storage of the folder listed, where that isn't known yet. One question per storage the
    /// first time; nothing after, until the device goes away. A failure is only logged: the
    /// listing stands.
    pub(super) fn learn_access(&self, url: &RemoteUrl, objects: &[Object]) {
        let storages: Vec<RemoteUrl> = if storage_of(&url.path).is_none() {
            objects
                .iter()
                .filter(|o| o.is_folder)
                .map(|o| url.with_path(&child_path("/", &o.name)))
                .collect()
        } else {
            vec![url.clone()]
        };
        for storage in storages {
            if self.phone_access(&storage).is_some() {
                continue;
            }
            if let Err(err) = self.ask_phone_access(&storage) {
                log::info!("portable device: what it allows isn't known: {err}");
            }
        }
    }

    /// Whether items move between the folders of `url`'s device on the device itself; else a
    /// move goes by way of the PC. Always for servers.
    pub fn moves_on_device(&self, url: &RemoteUrl) -> RemoteResult<bool> {
        if !url.scheme.is_portable() {
            return Ok(true);
        }
        Ok(self.phone_access_now(url)?.moves)
    }

    /// Free bytes where `url` is, as the device says now; `None` for servers and devices that
    /// don't say.
    pub fn free_space(&self, url: &RemoteUrl) -> RemoteResult<Option<u64>> {
        if !url.scheme.is_portable() {
            return Ok(None);
        }
        Ok(self.ask_phone_access(url)?.free)
    }

    pub(super) fn phone_mkdir(&self, url: &RemoteUrl) -> RemoteResult<()> {
        if !self.phone_access_now(url)?.create {
            return Err(RemoteError::ReadOnly);
        }
        self.portable_for(url)?.create_folder(&url.host, &url.path)
    }

    /// Refuses a delete the device doesn't allow, before anything goes. A storage, or the device
    /// itself, is never deleted.
    pub(super) fn phone_may_delete(&self, url: &RemoteUrl) -> RemoteResult<()> {
        if parent_and_name(&url.path).is_none_or(|(folder, _)| folder == "/") {
            return Err(RemoteError::ReadOnly);
        }
        if self.phone_access_now(url)?.delete {
            Ok(())
        } else {
            Err(RemoteError::ReadOnly)
        }
    }

    /// Writes a new file; done only once the device holds all of it.
    pub(super) fn phone_upload(
        &self,
        url: &RemoteUrl,
        reader: &mut dyn Read,
        file: NewFile,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        if !self.phone_access_now(url)?.create {
            return Err(RemoteError::ReadOnly);
        }
        let len = file.len;
        match self
            .portable_for(url)?
            .write(&url.host, &url.path, reader, file, sink)
        {
            Ok(size) if size == len => Ok(()),
            Ok(size) => {
                log::warn!("portable device: {len} bytes written, the device holds {size}");
                Err(self.discard(url, RemoteError::Incomplete))
            }
            Err(WriteFailure {
                error,
                begun: false,
            }) => Err(error),
            Err(WriteFailure { error, begun: true }) => Err(self.discard(url, error)),
        }
    }

    /// Removes what a failed write left at `url`. What is said: why it failed (`error`), or that
    /// part of the file stayed.
    fn discard(&self, url: &RemoteUrl, error: RemoteError) -> RemoteError {
        match self
            .portable_for(url)
            .and_then(|adapter| adapter.delete(&url.host, &url.path))
        {
            Ok(()) | Err(RemoteError::NotFound) => error,
            Err(left) => {
                log::warn!("portable device: an incomplete file stayed ({error}; {left})");
                RemoteError::LeftBehind(url.name().unwrap_or_default().to_owned())
            }
        }
    }

    /// Whether something is at `path` on the device.
    fn on_device(&self, device: &str, path: &str) -> RemoteResult<bool> {
        match self.portable.stat(device, path) {
            Ok(_) => Ok(true),
            Err(RemoteError::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// A rename in a folder of the device, or a move between two of its folders on the device
    /// itself; never over an existing item, and never of a storage.
    pub(super) fn phone_rename(&self, from: &RemoteUrl, to: &RemoteUrl) -> RemoteResult<()> {
        let (Some((from_folder, from_name)), Some((to_folder, to_name))) =
            (parent_and_name(&from.path), parent_and_name(&to.path))
        else {
            return Err(RemoteError::ReadOnly);
        };
        if from_folder == "/" || to_folder == "/" {
            return Err(RemoteError::ReadOnly);
        }
        if !from.same_origin(to) {
            return Err(RemoteError::Unsupported);
        }
        self.portable_for(from)?;
        self.portable_for(to)?;
        let access = self.phone_access_now(from)?;
        let renames = from_name != to_name;
        if renames && !access.rename {
            return Err(RemoteError::ReadOnly);
        }
        if from_folder == to_folder {
            return if renames {
                self.portable.rename(&from.host, &from.path, to_name)
            } else {
                Ok(())
            };
        }
        if !access.moves {
            return Err(RemoteError::Unsupported);
        }
        if !self.phone_access_now(to)?.create {
            return Err(RemoteError::ReadOnly);
        }
        let device = from.host.as_str();
        if self.on_device(device, &to.path)? {
            return Err(RemoteError::Exists);
        }
        let landing = child_path(&to_folder, from_name);
        if !renames || !self.on_device(device, &landing)? {
            self.portable.move_into(device, &from.path, &to_folder)?;
            if renames && let Err(err) = self.portable.rename(device, &landing, to_name) {
                // Back where it was: nothing moved.
                let _ = self.portable.move_into(device, &landing, &from_folder);
                return Err(err);
            }
            return Ok(());
        }
        // Something has the old name where it goes: it gets a name of its own for the way.
        let temp = self.passing_name(device, &from_folder, &to_folder)?;
        self.portable.rename(device, &from.path, &temp)?;
        let leaving = child_path(&from_folder, &temp);
        if let Err(err) = self.portable.move_into(device, &leaving, &to_folder) {
            let _ = self.portable.rename(device, &leaving, from_name);
            return Err(err);
        }
        let arrived = child_path(&to_folder, &temp);
        if let Err(err) = self.portable.rename(device, &arrived, to_name) {
            let _ = self.portable.move_into(device, &arrived, &from_folder);
            let _ = self.portable.rename(device, &leaving, from_name);
            return Err(err);
        }
        Ok(())
    }

    /// A name nothing has in either folder, for an item on its way from one to the other.
    fn passing_name(&self, device: &str, a: &str, b: &str) -> RemoteResult<String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!("arke-move-{}-{n}.tmp", std::process::id());
            if !self.on_device(device, &child_path(a, &name))?
                && !self.on_device(device, &child_path(b, &name))?
            {
                return Ok(name);
            }
        }
    }
}

/// Routes each device through the attachment captured for this operation.
struct OperationDevices {
    base: Arc<dyn Portable>,
    bound: HashMap<String, Arc<dyn Portable>>,
}

impl OperationDevices {
    fn adapter(&self, device: &str) -> &dyn Portable {
        self.bound.get(device).unwrap_or(&self.base).as_ref()
    }
}

impl Portable for OperationDevices {
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        self.base.devices()
    }
    fn scheme(&self, device: &str) -> arke_core::remote::Scheme {
        self.adapter(device).scheme(device)
    }
    fn supports_preview(&self, path: &str, is_folder: bool) -> bool {
        self.base.supports_preview(path, is_folder)
    }
    fn requires_local_preview(&self, device: &str, path: &str) -> bool {
        self.adapter(device).requires_local_preview(device, path)
    }
    fn list(&self, device: &str, path: &str) -> RemoteResult<Vec<Object>> {
        self.adapter(device).list(device, path)
    }
    fn stat(&self, device: &str, path: &str) -> RemoteResult<Object> {
        self.adapter(device).stat(device, path)
    }
    fn attachment_identity(&self, device: &str) -> RemoteResult<Option<String>> {
        self.adapter(device).attachment_identity(device)
    }
    fn bind_attachment(&self, device: &str) -> RemoteResult<Option<Arc<dyn Portable>>> {
        self.adapter(device).bind_attachment(device)
    }
    fn access(&self, device: &str, path: &str) -> RemoteResult<Access> {
        self.adapter(device).access(device, path)
    }
    fn read(
        &self,
        device: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        self.adapter(device).read(device, path, out, max, sink)
    }
    fn read_head(&self, device: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        self.adapter(device).read_head(device, path, len)
    }
    fn thumbnail(&self, device: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        self.adapter(device).thumbnail(device, path)
    }
    fn create_folder(&self, device: &str, path: &str) -> RemoteResult<()> {
        self.adapter(device).create_folder(device, path)
    }
    fn write(
        &self,
        device: &str,
        path: &str,
        input: &mut dyn Read,
        file: NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        self.adapter(device).write(device, path, input, file, sink)
    }
    fn delete(&self, device: &str, path: &str) -> RemoteResult<()> {
        self.adapter(device).delete(device, path)
    }
    fn rename(&self, device: &str, path: &str, name: &str) -> RemoteResult<()> {
        self.adapter(device).rename(device, path, name)
    }
    fn move_into(&self, device: &str, path: &str, folder: &str) -> RemoteResult<()> {
        self.adapter(device).move_into(device, path, folder)
    }
    fn stalled(&self, device: &str) -> bool {
        self.adapter(device).stalled(device)
    }
    fn give_up(&self, device: &str) {
        self.adapter(device).give_up(device);
    }
}
