// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Read-only USB iPhone photos through usbmuxd/lockdown and standard AFC, independently of PTP.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use arke_remote::error::{RemoteError, RemoteResult};
use arke_remote::mtp::{Device, Object, Portable, device_key};
use arke_remote::{NoProgress, TransferSink};
use futures_lite::StreamExt as _;
use idevice::afc::{
    AfcClient,
    errors::AfcError,
    opcode::{AfcFopenMode, AfcOpcode},
};
use idevice::lockdown::LockdownClient;
use idevice::usbmuxd::{
    Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice, UsbmuxdListenEvent,
};
use idevice::{IdeviceError, IdeviceService};

const TIMEOUT: Duration = Duration::from_secs(30);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
const CHUNK: usize = 256 * 1024;
const THUMB_MAX: u64 = 8 * 1024 * 1024;
const KEY_PREFIX: &str = "iphone-afc-";

#[derive(Clone, Default)]
pub(super) struct Iphone {
    bound: Option<(String, String)>,
}

pub(super) fn owns(key: &str) -> bool {
    key.starts_with(KEY_PREFIX)
}

fn key(udid: &str) -> String {
    device_key("iPhone AFC", udid)
}

fn invalid_data() -> RemoteError {
    io::Error::from(io::ErrorKind::InvalidData).into()
}

fn error(error: IdeviceError) -> RemoteError {
    match error {
        IdeviceError::DeviceLocked
        | IdeviceError::PasswordProtected
        | IdeviceError::InvalidHostID
        | IdeviceError::SessionInactive
        | IdeviceError::PairingDialogResponsePending
        | IdeviceError::UserDeniedPairing
        | IdeviceError::ServiceNotFound
        | IdeviceError::Afc(AfcError::PermDenied) => RemoteError::IPhonePhotosRestricted,
        IdeviceError::NotFound | IdeviceError::Afc(AfcError::ObjectNotFound) => {
            RemoteError::NotFound
        }
        IdeviceError::DeviceNotFound
        | IdeviceError::Usbmuxd(idevice::usbmuxd::errors::UsbmuxdError::BadDevice) => {
            RemoteError::DeviceGone
        }
        IdeviceError::Timeout | IdeviceError::Afc(AfcError::OpTimeout) => RemoteError::Timeout,
        IdeviceError::Afc(
            AfcError::ObjectBusy | AfcError::OpWouldBlock | AfcError::OpInProgress,
        ) => RemoteError::DeviceBusy,
        IdeviceError::Afc(AfcError::ServiceNotConnected)
        | IdeviceError::NoEstablishedConnection => RemoteError::Lost,
        IdeviceError::Socket(error) => match error.kind() {
            io::ErrorKind::NotFound => RemoteError::DeviceGone,
            io::ErrorKind::TimedOut => RemoteError::Timeout,
            io::ErrorKind::PermissionDenied => RemoteError::Denied,
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof => RemoteError::Lost,
            kind => io::Error::from(kind).into(),
        },
        _ => invalid_data(),
    }
}

async fn usb_devices() -> RemoteResult<Vec<UsbmuxdDevice>> {
    let mut mux = UsbmuxdConnection::default().await.map_err(error)?;
    Ok(mux
        .get_devices()
        .await
        .map_err(error)?
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb)
        .collect())
}

async fn identify(device: &UsbmuxdDevice) -> RemoteResult<Option<String>> {
    let provider = device.to_provider(UsbmuxdAddr::default(), "ArkeX");
    let mut client = LockdownClient::connect(&provider).await.map_err(error)?;
    let product = client
        .get_value(Some("ProductType"), None)
        .await
        .map_err(error)?;
    if !product.as_string().is_some_and(|p| p.starts_with("iPhone")) {
        return Ok(None);
    }
    let name = client
        .get_value(Some("DeviceName"), None)
        .await
        .map_err(error)?;
    Ok(Some(
        name.as_string()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("iPhone")
            .to_owned(),
    ))
}

fn attachment_identity(device: &UsbmuxdDevice) -> String {
    format!("afc:{}:{}", device.udid, device.device_id)
}

fn require_attachment(
    host: &str,
    bound: Option<&(String, String)>,
    device: &UsbmuxdDevice,
) -> RemoteResult<()> {
    if bound.is_some_and(|(expected_host, expected)| {
        expected_host != host || *expected != attachment_identity(device)
    }) {
        return Err(RemoteError::DeviceGone);
    }
    Ok(())
}

struct Connected {
    client: AfcClient,
    device: UsbmuxdDevice,
}

impl Connected {
    async fn open(host: &str, bound: Option<&(String, String)>) -> RemoteResult<Self> {
        let mut devices = usb_devices()
            .await?
            .into_iter()
            .filter(|d| key(&d.udid) == host);
        let device = devices.next().ok_or(RemoteError::DeviceGone)?;
        if devices.next().is_some() {
            return Err(invalid_data());
        }
        require_attachment(host, bound, &device)?;
        if identify(&device).await?.is_none() {
            return Err(RemoteError::DeviceGone);
        }
        let provider = device.to_provider(UsbmuxdAddr::default(), "ArkeX");
        let client = AfcClient::connect(&provider).await.map_err(|e| {
            if matches!(e, IdeviceError::NotFound) {
                RemoteError::IPhonePhotosRestricted
            } else {
                error(e)
            }
        })?;
        Ok(Self { client, device })
    }

    async fn finish<T>(&self, value: T) -> RemoteResult<T> {
        if !usb_devices()
            .await?
            .iter()
            .any(|d| d.udid == self.device.udid && d.device_id == self.device.device_id)
        {
            return Err(RemoteError::DeviceGone);
        }
        Ok(value)
    }
}

// AFC has no directory-relative no-follow open. Verify each path component and reject links
// before operations; never expose the rest of the AFC media root as a virtual directory.
fn parts(path: &str) -> RemoteResult<Vec<&str>> {
    if path.contains(['\\', '\0']) {
        return Err(RemoteError::Denied);
    }
    let parts: Vec<_> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == "." || *p == "..") || parts.first().is_some_and(|p| *p != "DCIM")
    {
        return Err(RemoteError::Denied);
    }
    Ok(parts)
}

#[derive(Debug, PartialEq, Eq)]
struct Metadata {
    folder: bool,
    size: u64,
    modified: Option<SystemTime>,
}

impl Metadata {
    fn parse(values: &HashMap<String, String>) -> RemoteResult<Self> {
        if values.contains_key("st_link_target") {
            return Err(RemoteError::Denied);
        }
        let folder = match values.get("st_ifmt").map(String::as_str) {
            Some("S_IFDIR") => true,
            Some("S_IFREG") => false,
            Some("S_IFLNK") => return Err(RemoteError::Denied),
            _ => return Err(invalid_data()),
        };
        let size = values
            .get("st_size")
            .and_then(|v| v.parse().ok())
            .ok_or_else(invalid_data)?;
        let modified = values
            .get("st_mtime")
            .map(|v| {
                let nanos: u64 = v.parse().map_err(|_invalid| invalid_data())?;
                SystemTime::UNIX_EPOCH
                    .checked_add(Duration::from_nanos(nanos))
                    .ok_or_else(invalid_data)
            })
            .transpose()?;
        Ok(Self {
            folder,
            size,
            modified,
        })
    }

    fn object(&self, name: String) -> Object {
        Object {
            name,
            is_folder: self.folder,
            size: if self.folder { 0 } else { self.size },
            modified: self.modified,
        }
    }
}

async fn metadata(client: &mut AfcClient, path: &str) -> RemoteResult<Metadata> {
    let parts = parts(path)?;
    if parts.is_empty() {
        return Ok(Metadata {
            folder: true,
            size: 0,
            modified: None,
        });
    }
    let mut current = String::new();
    let mut found = None;
    for (index, part) in parts.iter().enumerate() {
        current.push('/');
        current.push_str(part);
        let values = client.get_file_info_raw(&current).await.map_err(error)?;
        let info = Metadata::parse(&values)?;
        if index + 1 < parts.len() && !info.folder {
            return Err(RemoteError::NotFound);
        }
        found = Some(info);
    }
    found.ok_or_else(invalid_data)
}

fn photo(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            arke_core::filetype::kind_for_extension(&ext.to_ascii_lowercase())
                == arke_core::filetype::FileKind::Image
        })
}

fn folder(name: &str) -> Object {
    Object {
        name: name.into(),
        is_folder: true,
        size: 0,
        modified: None,
    }
}

async fn listing(client: &mut AfcClient, path: &str) -> RemoteResult<Vec<Object>> {
    if parts(path)?.is_empty() {
        return Ok(vec![folder("DCIM")]);
    }
    if !metadata(client, path).await?.folder {
        return Err(RemoteError::NotFound);
    }
    let names = client.list_dir(path).await.map_err(error)?;
    let mut entries = Vec::new();
    for name in names {
        if name == "." || name == ".." {
            continue;
        }
        if !arke_remote::hub::plain_name(&name) {
            return Err(invalid_data());
        }
        let full = format!("{}/{name}", path.trim_end_matches('/'));
        let values = client.get_file_info_raw(&full).await.map_err(error)?;
        // A symlink is outside this adapter's photo scope, not an accessible folder/file.
        if values.get("st_ifmt").is_some_and(|v| v == "S_IFLNK")
            || values.contains_key("st_link_target")
        {
            continue;
        }
        let info = Metadata::parse(&values)?;
        if info.folder || photo(&name) {
            entries.push(info.object(name));
        }
    }
    Ok(entries)
}

async fn copy(
    client: &mut AfcClient,
    path: &str,
    out: &mut dyn Write,
    max: u64,
    prefix: bool,
    sink: &dyn TransferSink,
) -> RemoteResult<u64> {
    let before = metadata(client, path).await?;
    if before.folder || !photo(path) {
        return Err(RemoteError::Denied);
    }
    let expected = if prefix {
        before.size.min(max)
    } else {
        before.size
    };
    if expected > max {
        return Err(RemoteError::TooLarge);
    }
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    // The library descriptor panics in debug builds when a pending read future is dropped.
    // Use its public read-only operations instead: cancellation drops this request's entire
    // AFC connection, releasing any open file at the service rather than reusing its stream.
    let mut open = (AfcFopenMode::RdOnly as u64).to_le_bytes().to_vec();
    open.extend_from_slice(path.as_bytes());
    let response = client
        .send_op(AfcOpcode::FileOpen, open, Vec::new())
        .await
        .map_err(error)?;
    if response.header.operation != AfcOpcode::FileOpenRes {
        return Err(invalid_data());
    }
    let fd: [u8; 8] = response
        .header_payload
        .try_into()
        .map_err(|_invalid| invalid_data())?;
    let mut count = 0;
    let result = async {
        while count < expected {
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let len = usize::try_from((expected - count).min(CHUNK as u64))
                .map_err(|_invalid| invalid_data())?;
            let args = [fd.as_slice(), &(len as u64).to_le_bytes()].concat();
            let response = client
                .send_op(AfcOpcode::Read, args, Vec::new())
                .await
                .map_err(|e| {
                    if matches!(e, IdeviceError::Afc(AfcError::EndOfData)) {
                        io::Error::from(io::ErrorKind::UnexpectedEof).into()
                    } else {
                        error(e)
                    }
                })?;
            if response.header.operation != AfcOpcode::Data {
                return Err(invalid_data());
            }
            let part = response.payload;
            if part.is_empty() {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            if part.len() > len {
                return Err(invalid_data());
            }
            if sink.cancelled() {
                return Err(RemoteError::Cancelled);
            }
            out.write_all(&part)?;
            count += part.len() as u64;
            sink.add_bytes(part.len() as u64);
        }
        Ok(count)
    }
    .await;
    let close = client
        .send_op(AfcOpcode::FileClose, fd.to_vec(), Vec::new())
        .await
        .map_err(error);
    let copied = result?;
    close?;
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    if metadata(client, path).await? != before {
        return Err(RemoteError::Lost);
    }
    Ok(copied)
}

async fn cancellable<T>(
    work: impl Future<Output = RemoteResult<T>>,
    sink: &dyn TransferSink,
) -> RemoteResult<T> {
    tokio::pin!(work);
    loop {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        tokio::select! {
            result = &mut work => return result,
            () = tokio::time::sleep(Duration::from_millis(100)) => {},
        }
    }
}

impl Iphone {
    fn run<T>(wait: Duration, work: impl Future<Output = RemoteResult<T>>) -> RemoteResult<T> {
        debug_assert!(!arke_core::fs::is_ui_thread());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        // Request-scoped connections are dropped after timeout/error, so framing is never reused.
        // idevice's protocol tracing includes raw plists and photo bytes. Suppress it even if
        // the application installs a subscriber; all AFC work stays on this current-thread runtime.
        tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
            runtime.block_on(async {
                tokio::time::timeout(wait, work)
                    .await
                    .unwrap_or(Err(RemoteError::Timeout))
            })
        })
    }
}

impl Portable for Iphone {
    fn scheme(&self, _host: &str) -> arke_core::remote::Scheme {
        arke_core::remote::Scheme::Afc
    }

    fn devices(&self) -> RemoteResult<Vec<Device>> {
        Self::run(DISCOVERY_TIMEOUT, async {
            let mut result = Vec::new();
            for device in usb_devices().await? {
                if let Some(name) = identify(&device).await? {
                    result.push(Device {
                        scheme: arke_core::remote::Scheme::Afc,
                        key: key(&device.udid),
                        name,
                    });
                }
            }
            Ok(result)
        })
    }

    fn attachment_identity(&self, host: &str) -> RemoteResult<Option<String>> {
        Self::run(DISCOVERY_TIMEOUT, async {
            let mut matching = usb_devices()
                .await?
                .into_iter()
                .filter(|device| key(&device.udid) == host);
            let device = matching.next().ok_or(RemoteError::DeviceGone)?;
            if matching.next().is_some() {
                return Err(invalid_data());
            }
            let identity = attachment_identity(&device);
            require_attachment(host, self.bound.as_ref(), &device)?;
            Ok(Some(identity))
        })
    }

    fn bind_attachment(&self, host: &str) -> RemoteResult<Option<Arc<dyn Portable>>> {
        let identity = self
            .attachment_identity(host)?
            .ok_or(RemoteError::DeviceGone)?;
        Ok(Some(Arc::new(Self {
            bound: Some((host.to_owned(), identity)),
        })))
    }

    fn list(&self, host: &str, path: &str) -> RemoteResult<Vec<Object>> {
        parts(path)?;
        Self::run(TIMEOUT, async {
            let mut c = Connected::open(host, self.bound.as_ref()).await?;
            let entries = listing(&mut c.client, path).await?;
            c.finish(entries).await
        })
    }

    fn stat(&self, host: &str, path: &str) -> RemoteResult<Object> {
        let parts = parts(path)?;
        let name = parts.last().copied().unwrap_or("iPhone").to_owned();
        Self::run(TIMEOUT, async {
            let mut c = Connected::open(host, self.bound.as_ref()).await?;
            let info = metadata(&mut c.client, path).await?;
            if !info.folder && !photo(path) {
                return Err(RemoteError::NotFound);
            }
            c.finish(info.object(name)).await
        })
    }

    fn supports_preview(&self, path: &str, is_folder: bool) -> bool {
        !is_folder && parts(path).is_ok_and(|p| p.len() > 1) && photo(path)
    }

    fn requires_local_preview(&self, _host: &str, path: &str) -> bool {
        std::path::Path::new(path)
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("heic") || s.eq_ignore_ascii_case("heif"))
    }

    fn read(
        &self,
        host: &str,
        path: &str,
        out: &mut dyn Write,
        max: u64,
        sink: &dyn TransferSink,
    ) -> RemoteResult<u64> {
        parts(path)?;
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        Self::run(
            TIMEOUT,
            cancellable(
                async {
                    let mut c = Connected::open(host, self.bound.as_ref()).await?;
                    let count = copy(&mut c.client, path, out, max, false, sink).await?;
                    c.finish(count).await
                },
                sink,
            ),
        )
    }

    fn read_head(&self, host: &str, path: &str, len: u64) -> RemoteResult<Vec<u8>> {
        parts(path)?;
        if len == 0 {
            return Ok(Vec::new());
        }
        Self::run(TIMEOUT, async {
            let mut c = Connected::open(host, self.bound.as_ref()).await?;
            let mut bytes = Vec::new();
            copy(&mut c.client, path, &mut bytes, len, true, &NoProgress).await?;
            c.finish(bytes).await
        })
    }

    fn thumbnail(&self, host: &str, path: &str) -> RemoteResult<Option<Vec<u8>>> {
        if !self.supports_preview(path, false) {
            return Ok(None);
        }
        Self::run(TIMEOUT, async {
            let mut c = Connected::open(host, self.bound.as_ref()).await?;
            let picture = thumbnail(&mut c.client, path).await?;
            c.finish(picture).await
        })
    }
}

async fn thumbnail(client: &mut AfcClient, path: &str) -> RemoteResult<Option<Vec<u8>>> {
    let mut head = Vec::new();
    copy(
        client,
        path,
        &mut head,
        arke_core::thumbs::PICTURE_HEAD,
        true,
        &NoProgress,
    )
    .await?;
    if let Some(thumb) = arke_core::thumbs::exif_preview_unscaled(&head) {
        return super::portable::encode_thumbnail(thumb).map(Some);
    }
    if metadata(client, path).await?.size > THUMB_MAX {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    copy(client, path, &mut bytes, THUMB_MAX, false, &NoProgress).await?;
    if let Ok(thumb) = arke_core::thumbs::decode_thumbnail(&bytes, 384) {
        return super::portable::encode_thumbnail(thumb).map(Some);
    }
    if !Iphone::default().requires_local_preview("", path) {
        return Ok(None);
    }
    let mut file = tempfile::Builder::new().suffix(".heic").tempfile()?;
    file.write_all(&bytes)?;
    let (width, height, rgba) = super::images::load_rgba(file.path(), 384, &|| false)?;
    super::portable::encode_thumbnail(arke_core::thumbs::Thumbnail {
        width,
        height,
        rgba,
    })
    .map(Some)
}

/// Refresh portable places when usbmuxd, rather than the PTP stack, reports an attachment.
pub(super) fn watch_devices(sender: flume::Sender<crate::DriveEvent>) {
    crate::spawn_thread("macos-iphone-watch", move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                log::warn!("iPhone notifications unavailable: {error}");
                return;
            }
        };
        tracing::dispatcher::with_default(&tracing::Dispatch::none(), || {
            runtime.block_on(async {
                while !sender.is_disconnected() {
                    let result = watch_once(&sender).await;
                    if let Err(error) = result {
                        log::debug!("iPhone notification connection ended: {error}");
                    }
                    if !sender.is_disconnected() {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
            });
        });
    });
}

async fn watch_once(sender: &flume::Sender<crate::DriveEvent>) -> RemoteResult<()> {
    let (mut mux, ids) = tokio::time::timeout(DISCOVERY_TIMEOUT, async {
        let mut mux = UsbmuxdConnection::default().await.map_err(error)?;
        let ids = mux
            .get_devices()
            .await
            .map_err(error)?
            .into_iter()
            .filter(|d| d.connection_type == Connection::Usb)
            .map(|d| d.device_id)
            .collect();
        Ok::<_, RemoteError>((mux, ids))
    })
    .await
    .map_err(|_elapsed| RemoteError::Timeout)??;
    let events = tokio::time::timeout(DISCOVERY_TIMEOUT, mux.listen())
        .await
        .map_err(|_elapsed| RemoteError::Timeout)?
        .map_err(error)?;
    // Initial USB notifications may precede usbmuxd readiness. Scan again after its handshake.
    sender
        .send(crate::DriveEvent::Phones)
        .map_err(|_closed| RemoteError::Cancelled)?;
    forward_events(events, ids, sender).await
}

async fn forward_events(
    mut events: impl futures_lite::Stream<Item = Result<UsbmuxdListenEvent, IdeviceError>> + Unpin,
    mut usb: HashSet<u32>,
    sender: &flume::Sender<crate::DriveEvent>,
) -> RemoteResult<()> {
    while !sender.is_disconnected() {
        let event = tokio::select! {
            event = events.next() => event,
            () = tokio::time::sleep(Duration::from_secs(1)) => continue,
        };
        let changed = match event {
            Some(Ok(UsbmuxdListenEvent::Connected(device))) => {
                device.connection_type == Connection::Usb && usb.insert(device.device_id)
            }
            Some(Ok(UsbmuxdListenEvent::Disconnected(id))) => usb.remove(&id),
            Some(Err(failure)) => return Err(error(failure)),
            None => return Err(RemoteError::Lost),
        };
        if changed {
            sender
                .send(crate::DriveEvent::Phones)
                .map_err(|_closed| RemoteError::Cancelled)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
