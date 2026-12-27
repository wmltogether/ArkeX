// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Routes the existing portable-location facade to USB MTP/PTP or independent iPhone AFC.

use std::io::{Read, Write};
use std::sync::Arc;

use arke_remote::TransferSink;
use arke_remote::error::{RemoteError, RemoteResult};
use arke_remote::mtp::{Access, Device, Object, Portable, WriteFailure};

use super::Mtp;
use crate::macos::iphone::{self, Iphone};

/// Native portable devices, with read-only AFC photos for iPhone and MTP/PTP for other USB devices.
#[derive(Default)]
pub struct Devices {
    mtp: Mtp,
    iphone: Iphone,
}

impl Devices {
    /// Creates both adapters without opening a device or changing system services.
    pub fn new() -> Self {
        Self::default()
    }

    fn adapter(&self, key: &str) -> &dyn Portable {
        if iphone::owns(key) {
            &self.iphone
        } else {
            &self.mtp
        }
    }
}

impl Portable for Devices {
    fn scheme(&self, key: &str) -> arke_core::remote::Scheme {
        self.adapter(key).scheme(key)
    }

    fn devices(&self) -> RemoteResult<Vec<Device>> {
        let mut devices = match (self.mtp.devices(), self.iphone.devices()) {
            (Ok(mut devices), Ok(phones)) => {
                devices.extend(phones);
                devices
            }
            (Ok(devices), Err(RemoteError::DeviceGone)) => devices,
            (Ok(devices), Err(error)) if !devices.is_empty() => {
                log::warn!("iPhone discovery unavailable: {error}");
                devices
            }
            (Err(error), Ok(phones)) if !phones.is_empty() => {
                log::warn!("MTP discovery unavailable: {error}");
                phones
            }
            (_, Err(error)) | (Err(error), _) => return Err(error),
        };
        devices.sort_by(|a, b| a.key.cmp(&b.key));
        if devices.windows(2).any(|p| p[0].key == p[1].key) {
            return Err(std::io::Error::from(std::io::ErrorKind::InvalidData).into());
        }
        Ok(devices)
    }
    fn supports_preview(&self, path: &str, folder: bool) -> bool {
        self.mtp.supports_preview(path, folder)
    }
    fn requires_local_preview(&self, key: &str, path: &str) -> bool {
        self.adapter(key).requires_local_preview(key, path)
    }
    fn list(&self, key: &str, path: &str) -> RemoteResult<Vec<Object>> {
        self.adapter(key).list(key, path)
    }
    fn stat(&self, key: &str, path: &str) -> RemoteResult<Object> {
        self.adapter(key).stat(key, path)
    }
    fn thumbnail(&self, key: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        self.adapter(key).thumbnail(key, path)
    }
    fn read_head(&self, key: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        self.adapter(key).read_head(key, path, len)
    }
    fn read(
        &self,
        key: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        self.adapter(key).read(key, path, out, max, sink)
    }
    fn attachment_identity(&self, key: &str) -> RemoteResult<Option<String>> {
        self.adapter(key).attachment_identity(key)
    }
    fn bind_attachment(&self, key: &str) -> RemoteResult<Option<Arc<dyn Portable>>> {
        self.adapter(key).bind_attachment(key)
    }
    fn access(&self, key: &str, path: &str) -> RemoteResult<Access> {
        self.adapter(key).access(key, path)
    }
    fn create_folder(&self, key: &str, path: &str) -> RemoteResult<()> {
        self.adapter(key).create_folder(key, path)
    }
    fn write(
        &self,
        key: &str,
        path: &str,
        input: &mut dyn Read,
        file: arke_remote::mtp::NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        self.adapter(key).write(key, path, input, file, sink)
    }
    fn delete(&self, key: &str, path: &str) -> RemoteResult<()> {
        self.adapter(key).delete(key, path)
    }
    fn rename(&self, key: &str, path: &str, name: &str) -> RemoteResult<()> {
        self.adapter(key).rename(key, path, name)
    }
    fn move_into(&self, key: &str, path: &str, folder: &str) -> RemoteResult<()> {
        self.adapter(key).move_into(key, path, folder)
    }
}
