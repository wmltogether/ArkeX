// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native USB MTP/PTP locations. Discovery does not claim an interface; sessions open lazily on
//! background callers and close after an idle interval so another application can use the phone.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use arke_core::remote::Scheme;
use arke_remote::TransferSink;
use arke_remote::error::{RemoteError, RemoteResult};
use arke_remote::mtp::{
    Access, Device, Object, Portable, WriteFailure, child_path, device_key, parent_and_name,
    segments,
};
use futures_lite::{StreamExt as _, future};
use futures_timer::Delay;
use image::ImageEncoder as _;
use mtp_rs::{ByteRange, FileDownload, MtpDevice, MtpDeviceInfo, ObjectInfo, Storage};
use parking_lot::Mutex;

const IO_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_POLL: Duration = Duration::from_millis(100);
const THUMB_FALLBACK_MAX: u64 = 8 * 1024 * 1024;

unsafe extern "C" {
    fn arkex_mtp_release_camera_claimants() -> i32;
}

fn open_device(
    info: &MtpDeviceInfo,
) -> RemoteResult<(MtpDevice, Option<Arc<image_capture::ImageCapture>>)> {
    let system = || {
        let proxy =
            image_capture::ImageCapture::open(info).map_err(|error| remote_error(error.into()))?;
        let transport: Arc<dyn mtp_rs::transport::Transport> =
            Arc::<image_capture::ImageCapture>::clone(&proxy);
        let device = future::block_on(
            MtpDevice::builder()
                .timeout(IO_TIMEOUT)
                .open_transport(transport),
        )
        .map_err(remote_error)?;
        log::info!("Portable photo transport: ImageCaptureCore");
        Ok((device, Some(proxy)))
    };
    let open = || {
        future::block_on(
            MtpDevice::builder()
                .timeout(IO_TIMEOUT)
                .open_by_location(info.location_id),
        )
        .map(|device| {
            log::info!("Portable photo transport: USB");
            (device, None)
        })
    };
    open_preferred_transport(open, system, || {
        // SAFETY: the SDK shim verifies current-user camera daemon identities before signalling.
        unsafe { arkex_mtp_release_camera_claimants() }
    })
}

fn open_preferred_transport<T>(
    usb: impl FnMut() -> Result<T, mtp_rs::Error>,
    system: impl FnOnce() -> RemoteResult<T>,
    release: impl FnOnce() -> i32,
) -> RemoteResult<T> {
    let error = match open_with_recovery(usb, release) {
        Ok(device) => return Ok(device),
        Err(error) => error,
    };
    // Take over an exclusively held interface before opening the shared camera service.
    // Only session establishment falls back; file operations are never replayed.
    system().or(Err(error))
}

fn open_with_recovery<T>(
    mut open: impl FnMut() -> Result<T, mtp_rs::Error>,
    release: impl FnOnce() -> i32,
) -> RemoteResult<T> {
    match open() {
        Err(mtp_rs::Error::ExclusiveAccess) => {
            let stopped = release();
            if stopped > 0 {
                // Do not log, sleep, or await another task between release and the USB claim.
                let result = open();
                log::info!(
                    "Portable photo camera-claim recovery: released={stopped}, connected={}",
                    result.is_ok()
                );
                result.map_err(remote_error)
            } else {
                log::info!(
                    "Portable photo camera-claim recovery: no claimant released ({stopped})"
                );
                Err(RemoteError::DeviceBusy)
            }
        }
        result => result.map_err(remote_error),
    }
}

/// The macOS portable-device adapter, with explicit file operations and image-only previews.
#[derive(Clone)]
pub struct Mtp {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    protocols: Arc<protocol::Protocols>,
    bound: Option<(String, String)>,
    _lifetime: flume::Sender<()>,
}

struct Session {
    fingerprint: Fingerprint,
    attachment: Option<nusb::DeviceId>,
    device: MtpDevice,
    proxy: Option<Arc<image_capture::ImageCapture>>,
    used: Instant,
}

impl Session {
    fn reusable(&self, fingerprint: &Fingerprint, attachment: Option<nusb::DeviceId>) -> bool {
        self.fingerprint == *fingerprint
            && self.attachment == attachment
            && self.proxy.as_ref().is_none_or(|proxy| proxy.is_open())
    }
}

impl std::ops::Deref for Session {
    type Target = MtpDevice;
    fn deref(&self) -> &Self::Target {
        &self.device
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    vendor: u16,
    product: u16,
    serial: Option<String>,
    location: u64,
}

impl From<&MtpDeviceInfo> for Fingerprint {
    fn from(info: &MtpDeviceInfo) -> Self {
        Self {
            vendor: info.vendor_id,
            product: info.product_id,
            serial: info.serial_number.clone().filter(|s| !s.is_empty()),
            location: info.location_id,
        }
    }
}

impl From<&mtp_rs::transport::UsbDeviceInfo> for Fingerprint {
    fn from(info: &mtp_rs::transport::UsbDeviceInfo) -> Self {
        Self {
            vendor: info.vendor_id,
            product: info.product_id,
            serial: info.serial_number.clone().filter(|s| !s.is_empty()),
            location: info.location_id,
        }
    }
}

impl Fingerprint {
    fn key(&self, name: &str) -> String {
        let identity = self.serial.as_ref().map_or_else(
            || format!("port:{:016x}", self.location),
            |serial| format!("serial:{}", arke_core::format::hex(serial.as_bytes())),
        );
        device_key(
            name,
            &format!("{:04x}:{:04x}:{identity}", self.vendor, self.product),
        )
    }
}

fn describe(info: &MtpDeviceInfo, scheme: Scheme) -> Device {
    let name = info
        .product
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map_or_else(
            || format!("{:04X}:{:04X}", info.vendor_id, info.product_id),
            str::to_owned,
        );
    Device {
        scheme,
        key: protocol::device_key(&Fingerprint::from(info).key(&name), scheme),
        name,
    }
}

impl Default for Mtp {
    fn default() -> Self {
        Self::new()
    }
}

impl Mtp {
    /// Creates the adapter without opening a device or reading files.
    pub fn new() -> Self {
        let sessions = Arc::new(Mutex::new(HashMap::<String, Session>::new()));
        let worker_sessions = Arc::clone(&sessions);
        let (lifetime, stopped) = flume::bounded::<()>(0);
        crate::spawn_thread("macos-mtp-idle", move || {
            loop {
                if matches!(
                    stopped.recv_timeout(Duration::from_secs(1)),
                    Err(flume::RecvTimeoutError::Disconnected)
                ) {
                    break;
                }
                if let Some(mut sessions) = worker_sessions.try_lock() {
                    let keys: Vec<_> = sessions
                        .iter()
                        .filter(|(_, session)| session.used.elapsed() >= IDLE_TIMEOUT)
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in keys {
                        if let Some(session) = sessions.remove(&key) {
                            close(session);
                        }
                    }
                    drop(sessions);
                }
            }
            for (_, session) in worker_sessions.lock().drain() {
                close(session);
            }
        });
        Self {
            sessions,
            protocols: Arc::default(),
            bound: None,
            _lifetime: lifetime,
        }
    }

    /// Creates an exclusively named native folder.
    pub fn mkdir(&self, key: &str, path: &str) -> RemoteResult<()> {
        self.with_session(key, |device| {
            future::block_on(mutations::mkdir(device, path))
        })
    }

    /// Uploads through bounded staging and verifies the complete object before publication.
    pub fn upload(
        &self,
        key: &str,
        path: &str,
        input: &mut dyn io::Read,
        file: arke_remote::mtp::NewFile,
        sink: &dyn TransferSink,
    ) -> RemoteResult<()> {
        self.with_session(key, |device| {
            future::block_on(mutations::upload_with_proxy(
                device,
                path,
                input,
                file,
                sink,
                device.proxy.as_deref(),
            ))
        })
    }

    /// Deletes a native tree with cancellation between objects.
    pub fn delete(&self, key: &str, path: &str, sink: &dyn TransferSink) -> RemoteResult<()> {
        self.with_session(key, |device| {
            future::block_on(mutations::delete(device, path, sink))
        })
    }

    /// Renames or moves to an exclusively named full path.
    pub fn rename(&self, key: &str, from: &str, to: &str) -> RemoteResult<()> {
        self.with_session(key, |device| {
            future::block_on(mutations::rename(device, from, to))
        })
    }

    fn discover(&self) -> RemoteResult<Vec<(MtpDeviceInfo, Scheme)>> {
        let native = mtp_rs::transport::NusbTransport::list_mtp_devices()
            .map_err(|error| remote_error(error.into()))?;
        self.protocols.retain(&native);
        MtpDevice::list_devices()
            .map_err(remote_error)?
            .into_iter()
            .filter(|info| info.vendor_id != 0x05ac)
            .map(|info| {
                let usb = native
                    .iter()
                    .find(|usb| usb.location_id == info.location_id);
                if usb.is_some_and(|usb| Fingerprint::from(usb) != Fingerprint::from(&info)) {
                    return Err(RemoteError::DeviceGone);
                }
                let scheme = usb.map_or(Scheme::Mtp, |usb| {
                    self.protocols.detect(&info, usb.native_info())
                });
                Ok((info, scheme))
            })
            .collect()
    }

    fn with_session<T>(
        &self,
        key: &str,
        work: impl FnOnce(&Session) -> RemoteResult<T>,
    ) -> RemoteResult<T> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let mut candidates = self
            .discover()?
            .into_iter()
            .filter(|(info, scheme)| describe(info, *scheme).key == key);
        let (info, scheme) = candidates.next().ok_or(RemoteError::DeviceGone)?;
        if candidates.next().is_some() {
            return Err(invalid_data());
        }
        let fingerprint = Fingerprint::from(&info);
        let attachment = attachment_at(info.location_id)?;
        let mut sessions = self.sessions.lock();
        // Discovery can wait behind another operation: validate the token only after acquiring
        // the session lock, before reusing or opening anything for this operation.
        let live = attachment_at(info.location_id)?;
        if live != attachment
            || self.bound.as_ref().is_some_and(|(device, expected)| {
                device != key
                    || attachment_identity(scheme, &fingerprint, live).as_ref() != Some(expected)
            })
        {
            return Err(RemoteError::DeviceGone);
        }
        let cached = match sessions.remove(key) {
            Some(session) if session.reusable(&fingerprint, attachment) => Some(session),
            Some(session) => {
                close(session);
                None
            }
            None => None,
        };
        let mut session = if let Some(session) = cached {
            session
        } else {
            // The system bridge owns one client at a time. Explicit device-to-device copies
            // stage between devices, so closing an idle client here preserves that lifecycle.
            let previous: Vec<_> = sessions
                .iter()
                .filter(|(_, session)| session.proxy.is_some())
                .map(|(key, _)| key.clone())
                .collect();
            for key in previous {
                if let Some(session) = sessions.remove(&key) {
                    close(session);
                }
            }
            let (device, proxy) = open_device(&info)?;
            // USB descriptors and MTP DeviceInfo have distinct serial fields. Revalidate against
            // USB discovery instead of assuming the phone reports the same string in both.
            if !MtpDevice::list_devices()
                .map_err(remote_error)?
                .iter()
                .any(|current| Fingerprint::from(current) == fingerprint)
                || attachment_at(info.location_id)? != attachment
            {
                let _ = future::block_on(device.close());
                return Err(RemoteError::DeviceGone);
            }
            Session {
                fingerprint,
                attachment,
                device,
                proxy,
                used: Instant::now(),
            }
        };
        let result = work(&session);
        session.used = Instant::now();
        // A cancelled/stalled operation must not leave a poisoned session for the next request.
        if result.as_ref().is_err_and(invalidates_session) {
            // Keep a new opener behind this close: the framework permits only one active client.
            close(session);
            drop(sessions);
        } else {
            sessions.insert(key.to_owned(), session);
            drop(sessions);
        }
        result
    }
}

fn attachment_identity(
    scheme: Scheme,
    fingerprint: &Fingerprint,
    attachment: Option<nusb::DeviceId>,
) -> Option<String> {
    attachment.map(|attachment| format!("{scheme:?}:{fingerprint:?}:{attachment:?}"))
}

fn attachment_at(location: u64) -> RemoteResult<Option<nusb::DeviceId>> {
    Ok(mtp_rs::transport::NusbTransport::list_mtp_devices()
        .map_err(|error| remote_error(error.into()))?
        .iter()
        .find(|device| device.location_id == location)
        .map(|device| device.native_info().id()))
}

fn close(session: Session) {
    let _ = future::block_on(session.device.close());
}

fn invalidates_session(error: &RemoteError) -> bool {
    match error {
        RemoteError::NotFound
        | RemoteError::Exists
        | RemoteError::TooLarge
        | RemoteError::Denied
        | RemoteError::ReadOnly
        | RemoteError::Locked
        | RemoteError::DeviceBusy => false,
        RemoteError::Local(error) => !matches!(
            error.kind(),
            io::ErrorKind::Unsupported | io::ErrorKind::StorageFull
        ),
        _ => true,
    }
}

impl Portable for Mtp {
    fn scheme(&self, key: &str) -> Scheme {
        protocol::key_scheme(key)
    }

    fn read_head(&self, key: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        self.with_session(key, |device| {
            future::block_on(async {
                let mut bytes = Vec::new();
                read_range_with_proxy(
                    device,
                    path,
                    &mut bytes,
                    len,
                    &arke_remote::NoProgress,
                    device.proxy.as_deref(),
                    ByteRange::Range { offset: 0, len },
                )
                .await?;
                Ok(bytes)
            })
        })
    }

    fn supports_preview(&self, path: &str, is_folder: bool) -> bool {
        !is_folder
            && std::path::Path::new(path)
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    arke_core::filetype::kind_for_extension(&ext.to_ascii_lowercase())
                        == arke_core::filetype::FileKind::Image
                })
    }
    fn devices(&self) -> RemoteResult<Vec<Device>> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let mut devices: Vec<_> = self
            .discover()?
            .iter()
            .map(|(info, scheme)| describe(info, *scheme))
            .collect();
        devices.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(devices)
    }

    fn list(&self, key: &str, path: &str) -> RemoteResult<Vec<Object>> {
        self.with_session(key, |device| future::block_on(list(device, path)))
    }

    fn stat(&self, key: &str, path: &str) -> RemoteResult<Object> {
        self.with_session(key, |device| {
            future::block_on(async {
                match resolve(device, path).await? {
                    Resolved::Root => Ok(folder(device.device_info().model.clone())),
                    Resolved::Storage(_, name) => Ok(folder(name)),
                    Resolved::Object(_, info) => Ok(object(&info)),
                }
            })
        })
    }

    fn thumbnail(&self, key: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        if !self.supports_preview(path, false) {
            return Ok(None);
        }
        if self.sessions.try_lock().is_none() {
            return Err(RemoteError::DeviceBusy);
        }
        self.with_session(key, |device| {
            future::block_on(thumbnail_source(device, device.proxy.as_deref(), path))
        })
    }

    fn read(
        &self,
        key: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        self.with_session(key, |device| {
            future::block_on(read_with_proxy(
                device,
                path,
                out,
                max,
                sink,
                device.proxy.as_deref(),
            ))
        })
    }

    fn attachment_identity(&self, key: &str) -> RemoteResult<Option<String>> {
        let mut matching = self
            .discover()?
            .into_iter()
            .filter(|(info, scheme)| describe(info, *scheme).key == key);
        let (info, scheme) = matching.next().ok_or(RemoteError::DeviceGone)?;
        if matching.next().is_some() {
            return Err(invalid_data());
        }
        let identity = attachment_identity(
            scheme,
            &Fingerprint::from(&info),
            attachment_at(info.location_id)?,
        );
        if self
            .bound
            .as_ref()
            .is_some_and(|(device, expected)| device != key || identity.as_ref() != Some(expected))
        {
            return Err(RemoteError::DeviceGone);
        }
        Ok(identity)
    }

    fn bind_attachment(&self, key: &str) -> RemoteResult<Option<Arc<dyn Portable>>> {
        let identity = self
            .attachment_identity(key)?
            .ok_or(RemoteError::DeviceGone)?;
        let mut bound = self.clone();
        bound.bound = Some((key.to_owned(), identity));
        Ok(Some(Arc::new(bound)))
    }

    fn access(&self, key: &str, path: &str) -> RemoteResult<Access> {
        if segments(path).is_empty() {
            return Ok(Access::default());
        }
        self.with_session(key, |device| {
            future::block_on(async {
                let storage_name = segments(path)[0];
                let (_, storage) = storages(device)
                    .await?
                    .into_iter()
                    .find(|(name, _)| name == storage_name)
                    .ok_or(RemoteError::NotFound)?;
                let capabilities = device.capabilities();
                let writable = storage.info().is_writable;
                Ok(Access {
                    // Native uploads publish a verified staging object by renaming it.
                    create: writable
                        && capabilities.can_upload
                        && capabilities.can_create_folder
                        && capabilities.can_rename,
                    delete: writable && capabilities.can_delete,
                    rename: writable && capabilities.can_rename,
                    moves: writable && capabilities.can_move,
                    free: Some(storage.info().free_space),
                })
            })
        })
    }

    fn create_folder(&self, key: &str, path: &str) -> RemoteResult<()> {
        self.mkdir(key, path)
    }

    fn write(
        &self,
        key: &str,
        path: &str,
        input: &mut dyn io::Read,
        file: arke_remote::mtp::NewFile,
        sink: &dyn TransferSink,
    ) -> Result<u64, WriteFailure> {
        let len = file.len;
        // The native uploader exclusively stages and validates the object before publication;
        // a failed staged write never authorizes deleting a preexisting final name.
        self.upload(key, path, input, file, sink)
            .map(|()| len)
            .map_err(WriteFailure::before)
    }

    fn delete(&self, key: &str, path: &str) -> RemoteResult<()> {
        self.with_session(key, |device| {
            future::block_on(mutations::remove_one(device, path))
        })
    }

    fn rename(&self, key: &str, path: &str, name: &str) -> RemoteResult<()> {
        if !valid_name(name) {
            return Err(RemoteError::Denied);
        }
        let (folder, _) = parent_and_name(path).ok_or(RemoteError::ReadOnly)?;
        self.rename(key, path, &child_path(&folder, name))
    }

    fn move_into(&self, key: &str, path: &str, folder: &str) -> RemoteResult<()> {
        let (_, name) = parent_and_name(path).ok_or(RemoteError::ReadOnly)?;
        self.rename(key, path, &child_path(folder, name))
    }
}

async fn thumbnail_source(
    device: &MtpDevice,
    proxy: Option<&image_capture::ImageCapture>,
    path: &str,
) -> RemoteResult<Option<Vec<u8>>> {
    let Resolved::Object(storage, info) = resolve(device, path).await? else {
        return Ok(None);
    };
    if info.is_folder() {
        return Ok(None);
    }
    if device.capabilities().supports_thumbnails {
        match storage.thumbnail(info.handle).await {
            Ok(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
            // NoThumbnailPresent is exposed as Other by this version of mtp-rs.
            // Optional thumbnail protocol refusals do not invalidate ordinary reads.
            Ok(_)
            | Err(
                mtp_rs::Error::Unsupported | mtp_rs::Error::NotFound | mtp_rs::Error::Other { .. },
            ) => {}
            Err(error) => return Err(remote_error(error)),
        }
    }
    if device.capabilities().supports_partial_download
        && info.size > arke_core::thumbs::PICTURE_HEAD
        && std::path::Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"))
    {
        let mut head = Vec::new();
        read_resolved_with_proxy(
            device,
            (&storage, &info),
            &mut head,
            arke_core::thumbs::PICTURE_HEAD,
            &arke_remote::NoProgress,
            proxy,
            ByteRange::Range {
                offset: 0,
                len: arke_core::thumbs::PICTURE_HEAD,
            },
        )
        .await?;
        if let Some(photo) = arke_core::thumbs::exif_preview_unscaled(&head) {
            return encode_thumbnail(photo).map(Some);
        }
    }
    if info.size > THUMB_FALLBACK_MAX {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    read_resolved_with_proxy(
        device,
        (&storage, &info),
        &mut bytes,
        THUMB_FALLBACK_MAX,
        &arke_remote::NoProgress,
        proxy,
        ByteRange::Full,
    )
    .await?;
    if std::path::Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tga"))
    {
        let photo = arke_core::thumbs::decode_photo_as(&bytes, 512, image::ImageFormat::Tga)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        return encode_thumbnail(photo.image).map(Some);
    }
    Ok(Some(bytes))
}

pub(super) fn encode_thumbnail(photo: arke_core::thumbs::Thumbnail) -> RemoteResult<Vec<u8>> {
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(
            &photo.rgba,
            photo.width,
            photo.height,
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(encoded)
}

fn folder(name: String) -> Object {
    Object {
        name,
        is_folder: true,
        size: 0,
        modified: None,
    }
}

fn object(info: &ObjectInfo) -> Object {
    Object {
        name: info.filename.clone(),
        is_folder: info.is_folder(),
        size: if info.is_folder() { 0 } else { info.size },
        modified: info.modified.and_then(timestamp),
    }
}

fn timestamp(date: mtp_rs::DateTime) -> Option<SystemTime> {
    let seconds = if date.offset.is_some() {
        date.to_unix_seconds()?
    } else {
        // MTP commonly omits the timezone. Interpret that wall clock in the host's local zone,
        // including DST for this date, rather than silently treating it as UTC.
        mtp_rs::DateTime::new(
            date.year,
            date.month,
            date.day,
            date.hour,
            date.minute,
            date.second,
        )?;
        // SAFETY: zero is valid for every field of the C calendar struct.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = i32::from(date.year) - 1900;
        tm.tm_mon = i32::from(date.month) - 1;
        tm.tm_mday = i32::from(date.day);
        tm.tm_hour = i32::from(date.hour);
        tm.tm_min = i32::from(date.minute);
        tm.tm_sec = i32::from(date.second);
        tm.tm_isdst = -1;
        // SAFETY: tm points to an initialized, writable C calendar struct.
        unsafe { libc::mktime(&raw mut tm) }
    };
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds.unsigned_abs()))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', '\0'])
}

async fn storages(device: &MtpDevice) -> RemoteResult<Vec<(String, Storage)>> {
    let stores = device.storages().await.map_err(remote_error)?;
    if stores.is_empty() {
        return Err(RemoteError::Locked);
    }
    let mut names = HashSet::new();
    let mut out = Vec::with_capacity(stores.len());
    for storage in &stores {
        let description = &storage.info().description;
        let duplicate = stores
            .iter()
            .filter(|s| s.info().description == *description)
            .count()
            > 1;
        let name = if valid_name(description) && !duplicate {
            description.clone()
        } else {
            format!("{:016X}", storage.id().0)
        };
        if !names.insert(name.clone()) {
            return Err(invalid_data());
        }
        out.push(name);
    }
    Ok(out.into_iter().zip(stores).collect())
}

async fn children(
    storage: &Storage,
    parent: Option<mtp_rs::ObjectHandle>,
) -> RemoteResult<Vec<ObjectInfo>> {
    let collection = storage
        .collect_objects(parent)
        .await
        .map_err(remote_error)?;
    if let Some(skipped) = collection.skipped.into_iter().next() {
        return Err(remote_error(skipped.error));
    }
    let mut names = HashSet::new();
    for info in &collection.objects {
        if !valid_name(&info.filename) || !names.insert(info.filename.as_str()) {
            return Err(invalid_data());
        }
    }
    Ok(collection.objects)
}

enum Resolved {
    Root,
    Storage(Storage, String),
    Object(Storage, ObjectInfo),
}

async fn resolve(device: &MtpDevice, path: &str) -> RemoteResult<Resolved> {
    let parts = segments(path);
    if parts.iter().any(|part| !valid_name(part)) {
        return Err(RemoteError::NotFound);
    }
    let Some((name, remaining)) = parts.split_first() else {
        return Ok(Resolved::Root);
    };
    let (name, storage) = storages(device)
        .await?
        .into_iter()
        .find(|(candidate, _)| candidate == name)
        .ok_or(RemoteError::NotFound)?;
    let mut parent = None;
    for (index, part) in remaining.iter().enumerate() {
        let info = children(&storage, parent)
            .await?
            .into_iter()
            .find(|info| info.filename == *part)
            .ok_or(RemoteError::NotFound)?;
        if index + 1 == remaining.len() {
            return Ok(Resolved::Object(storage, info));
        }
        if !info.is_folder() {
            return Err(RemoteError::NotFound);
        }
        parent = Some(info.handle);
    }
    Ok(Resolved::Storage(storage, name))
}

async fn list(device: &MtpDevice, path: &str) -> RemoteResult<Vec<Object>> {
    let (storage, parent) = match resolve(device, path).await? {
        Resolved::Root => {
            return Ok(storages(device)
                .await?
                .into_iter()
                .map(|(name, _)| folder(name))
                .collect());
        }
        Resolved::Storage(storage, _) => (storage, None),
        Resolved::Object(storage, info) if info.is_folder() => (storage, Some(info.handle)),
        Resolved::Object(_, _) => return Err(RemoteError::NotFound),
    };
    Ok(children(&storage, parent)
        .await?
        .iter()
        .map(object)
        .collect())
}

#[cfg(test)]
async fn read(
    device: &MtpDevice,
    path: &str,
    out: &mut dyn Write,
    max: u64,
    sink: &dyn TransferSink,
) -> RemoteResult<u64> {
    read_with_proxy(device, path, out, max, sink, None).await
}

async fn read_with_proxy(
    device: &MtpDevice,
    path: &str,
    out: &mut dyn Write,
    max: u64,
    sink: &dyn TransferSink,
    proxy: Option<&image_capture::ImageCapture>,
) -> RemoteResult<u64> {
    read_range_with_proxy(device, path, out, max, sink, proxy, ByteRange::Full).await
}

async fn read_range_with_proxy(
    device: &MtpDevice,
    path: &str,
    out: &mut dyn Write,
    max: u64,
    sink: &dyn TransferSink,
    proxy: Option<&image_capture::ImageCapture>,
    range: ByteRange,
) -> RemoteResult<u64> {
    let Resolved::Object(storage, info) = resolve(device, path).await? else {
        return Err(RemoteError::NotFound);
    };
    read_resolved_with_proxy(device, (&storage, &info), out, max, sink, proxy, range).await
}

async fn read_resolved_with_proxy(
    device: &MtpDevice,
    (storage, info): (&Storage, &ObjectInfo),
    out: &mut dyn Write,
    max: u64,
    sink: &dyn TransferSink,
    proxy: Option<&image_capture::ImageCapture>,
    range: ByteRange,
) -> RemoteResult<u64> {
    if info.is_folder() {
        return Err(RemoteError::NotFound);
    }
    let requested = match range {
        ByteRange::Full => info.size,
        ByteRange::Range { offset, len } => info.size.saturating_sub(offset).min(len),
        ByteRange::From(offset) => info.size.saturating_sub(offset),
        _ => return Err(io::Error::from(io::ErrorKind::Unsupported).into()),
    };
    if requested > max {
        return Err(RemoteError::TooLarge);
    }
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    if proxy.is_some()
        && !device.capabilities().supports_partial_download
        && info.size > 16 * 1024 * 1024
    {
        return Err(RemoteError::TooLarge);
    }
    let mut download = if proxy.is_some() {
        storage
            .download_with_pacing(
                info.handle,
                range,
                mtp_rs::DownloadPacing::FixedWindow(image_capture::WINDOW),
            )
            .await
    } else {
        storage.download(info.handle, range).await
    }
    .map_err(remote_error)?;
    let result = copy_download(&mut download, out, requested, sink).await;
    if result.is_err() {
        let _ = download.cancel(mtp_rs::DEFAULT_CANCEL_TIMEOUT).await;
    }
    result
}

async fn copy_download(
    download: &mut FileDownload,
    out: &mut dyn Write,
    expected: u64,
    sink: &dyn TransferSink,
) -> RemoteResult<u64> {
    let mut copied = 0_u64;
    loop {
        let chunk = {
            let next = download.next_chunk();
            let mut next = std::pin::pin!(next);
            loop {
                if sink.cancelled() {
                    return Err(RemoteError::Cancelled);
                }
                let item = future::race(async { Some(next.as_mut().await) }, async {
                    Delay::new(CANCEL_POLL).await;
                    None
                })
                .await;
                if let Some(item) = item {
                    break item;
                }
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        let chunk = chunk.map_err(remote_error)?;
        let count = chunk.len() as u64;
        if count > expected.saturating_sub(copied) {
            return Err(invalid_data());
        }
        out.write_all(&chunk)?;
        copied += count;
        sink.add_bytes(count);
    }
    if copied != expected {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(copied)
}

fn invalid_data() -> RemoteError {
    io::Error::from(io::ErrorKind::InvalidData).into()
}

fn remote_error(error: mtp_rs::Error) -> RemoteError {
    match error {
        mtp_rs::Error::NotFound | mtp_rs::Error::StaleHandle => RemoteError::NotFound,
        mtp_rs::Error::AccessDenied => RemoteError::Locked,
        mtp_rs::Error::PermissionDenied => RemoteError::Denied,
        mtp_rs::Error::ExclusiveAccess | mtp_rs::Error::Busy => RemoteError::DeviceBusy,
        mtp_rs::Error::Disconnected | mtp_rs::Error::NoDevice => RemoteError::DeviceGone,
        mtp_rs::Error::DeviceReset | mtp_rs::Error::Io { .. } => RemoteError::Lost,
        mtp_rs::Error::NoAnswer | mtp_rs::Error::NoAnswerAfterData | mtp_rs::Error::Timeout => {
            RemoteError::Timeout
        }
        mtp_rs::Error::Cancelled => RemoteError::Cancelled,
        mtp_rs::Error::AlreadyExists => RemoteError::Exists,
        mtp_rs::Error::StorageFull => io::Error::from(io::ErrorKind::StorageFull).into(),
        mtp_rs::Error::Unsupported => io::Error::from(io::ErrorKind::Unsupported).into(),
        _ => invalid_data(),
    }
}

/// Adds USB arrival/departure notifications to the existing native drive event stream.
pub(super) fn watch_devices(sender: flume::Sender<crate::DriveEvent>) {
    crate::spawn_thread("macos-mtp-watch", move || {
        future::block_on(async move {
            let watch = match mtp_rs::watch_devices() {
                Ok(watch) => watch,
                Err(error) => {
                    log::warn!(
                        "MTP device notifications unavailable: {}",
                        remote_error(error)
                    );
                    return;
                }
            };
            forward_device_events(watch, &sender).await;
        });
    });
}

async fn forward_device_events(
    mut watch: impl futures_lite::Stream + Unpin,
    sender: &flume::Sender<crate::DriveEvent>,
) {
    while !sender.is_disconnected() {
        let event = future::race(async { Some(watch.next().await) }, async {
            Delay::new(Duration::from_secs(1)).await;
            None
        })
        .await;
        match event {
            Some(Some(_)) => {
                if sender.send(crate::DriveEvent::Phones).is_err() {
                    break;
                }
            }
            Some(None) => break,
            None => {}
        }
    }
}

#[cfg(test)]
mod tests;

mod mutations;

mod image_capture;
mod protocol;

#[cfg(feature = "test-support")]
pub use image_capture::run_with_main_loop;

#[cfg(feature = "test-support")]
impl Mtp {
    /// Whether acceptance work is exercising the system proxy rather than direct USB.
    pub fn uses_image_capture(&self, key: &str) -> bool {
        self.sessions
            .lock()
            .get(key)
            .is_some_and(|session| session.proxy.is_some())
    }

    /// Closes acceptance sessions while the caller still serves the main event loop.
    pub fn close_sessions(&self) {
        let sessions: Vec<_> = self
            .sessions
            .lock()
            .drain()
            .map(|(_, session)| session)
            .collect();
        for session in sessions {
            close(session);
        }
    }
}

mod devices;
pub use devices::Devices;
