// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use mtp_rs::{NewObjectInfo, ObjectHandle, UploadPacing};

use super::*;

async fn parent(
    device: &MtpDevice,
    path: &str,
) -> RemoteResult<(Storage, Option<ObjectHandle>, String)> {
    let parts = segments(path);
    if parts.len() < 2 || parts.iter().any(|part| !valid_name(part)) {
        return Err(RemoteError::ReadOnly);
    }
    let name = parts[parts.len() - 1].to_owned();
    let path = format!("/{}", parts[..parts.len() - 1].join("/"));
    match resolve(device, &path).await? {
        Resolved::Storage(storage, _) => Ok((storage, None, name)),
        Resolved::Object(storage, info) if info.is_folder() => {
            Ok((storage, Some(info.handle), name))
        }
        _ => Err(RemoteError::NotFound),
    }
}

async fn require_free(
    storage: &Storage,
    parent: Option<ObjectHandle>,
    name: &str,
) -> RemoteResult<()> {
    require_free_except(storage, parent, name, None).await
}

async fn require_free_except(
    storage: &Storage,
    parent: Option<ObjectHandle>,
    name: &str,
    source: Option<ObjectHandle>,
) -> RemoteResult<()> {
    if !storage.info().is_writable {
        return Err(RemoteError::ReadOnly);
    }
    if children(storage, parent)
        .await?
        .iter()
        .any(|info| Some(info.handle) != source && info.filename.eq_ignore_ascii_case(name))
    {
        return Err(RemoteError::Exists);
    }
    Ok(())
}

pub(super) async fn mkdir(device: &MtpDevice, path: &str) -> RemoteResult<()> {
    let (storage, parent, name) = parent(device, path).await?;
    require_free(&storage, parent, &name).await?;
    storage
        .create_folder(parent, &name)
        .await
        .map_err(remote_error)?;
    Ok(())
}

fn staging_name() -> String {
    let mut bytes = [0_u8; 16];
    // SAFETY: arc4random_buf fills exactly the length of this initialized, writable array.
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    format!(".arkex-mtp-{}", arke_core::format::hex(&bytes))
}

async fn remove_staging(
    storage: &Storage,
    parent: Option<ObjectHandle>,
    handle: Option<ObjectHandle>,
    name: &str,
) {
    let handle = match handle {
        Some(handle) => Some(handle),
        None => children(storage, parent).await.ok().and_then(|items| {
            items
                .into_iter()
                .find(|info| info.filename == name && !info.is_folder())
                .map(|info| info.handle)
        }),
    };
    if let Some(handle) = handle
        && let Ok(info) = storage.get_object_info(handle).await
        && info.filename == name
        && storage.delete(handle).await.is_err()
    {
        log::warn!("MTP upload staging cleanup failed");
    }
}

fn mtp_date(modified: std::time::SystemTime) -> Option<mtp_rs::DateTime> {
    let secs = match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok()?,
        Err(err) => -i64::try_from(err.duration().as_secs()).ok()?,
    };
    let local = crate::posix::local_time(secs)?;
    let year = u16::try_from(local.year).ok()?;
    let month = u8::try_from(local.month).ok()?;
    let day = u8::try_from(local.day).ok()?;
    let hour = u8::try_from(local.hour).ok()?;
    let minute = u8::try_from(local.minute).ok()?;
    let second = u8::try_from(local.second.min(59)).ok()?;
    mtp_rs::DateTime::new(year, month, day, hour, minute, second)
}

#[cfg(test)]
pub(super) async fn upload(
    device: &MtpDevice,
    path: &str,
    input: &mut dyn io::Read,
    len: u64,
    sink: &dyn TransferSink,
) -> RemoteResult<()> {
    upload_with_proxy(
        device,
        path,
        input,
        arke_remote::mtp::NewFile {
            len,
            modified: None,
        },
        sink,
        None,
    )
    .await
}

pub(super) async fn upload_with_proxy(
    device: &MtpDevice,
    path: &str,
    input: &mut dyn io::Read,
    file: arke_remote::mtp::NewFile,
    sink: &dyn TransferSink,
    proxy: Option<&super::image_capture::ImageCapture>,
) -> RemoteResult<()> {
    let len = file.len;
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    let (storage, parent, name) = parent(device, path).await?;
    require_free(&storage, parent, &name).await?;
    if !device.capabilities().can_rename {
        return Err(io::Error::from(io::ErrorKind::Unsupported).into());
    }
    if proxy.is_some()
        && !device.capabilities().supports_windowed_upload
        && (len == 0 || len > u64::from(super::image_capture::WINDOW))
    {
        return Err(io::Error::from(io::ErrorKind::Unsupported).into());
    }
    let wire_len = if proxy.is_some() && len == 0 { 1 } else { len };
    let staging = staging_name();
    require_free(&storage, parent, &staging).await?;
    let mut info = NewObjectInfo::file(&staging, wire_len);
    info.modified = file.modified.and_then(mtp_date);
    let mut transfer = match storage
        .start_upload(
            parent,
            info,
            if proxy.is_some() {
                UploadPacing::FixedWindow(super::image_capture::WINDOW)
            } else {
                UploadPacing::default()
            },
        )
        .await
    {
        Ok(transfer) => transfer,
        Err(error) => {
            remove_staging(&storage, parent, error.partial, &staging).await;
            return Err(remote_error(error.source));
        }
    };
    let chunk_size = if proxy.is_some() {
        u64::from(super::image_capture::WINDOW)
    } else {
        256 * 1024
    };
    let result = feed_upload(&mut transfer, input, len, wire_len, chunk_size, sink).await;
    if let Err(error) = result {
        let handle = transfer.cancel().await;
        remove_staging(&storage, parent, handle, &staging).await;
        return Err(error);
    }
    let handle = match transfer.finish().await {
        Ok(handle) => handle,
        Err(error) => {
            remove_staging(&storage, parent, error.partial, &staging).await;
            return Err(remote_error(error.source));
        }
    };
    let commit = async {
        if len == 0
            && let Some(proxy) = proxy
        {
            proxy
                .truncate_empty(handle.0)
                .map_err(|error| remote_error(error.into()))?;
        }
        let info = storage
            .get_object_info(handle)
            .await
            .map_err(remote_error)?;
        if info.size != len || info.filename != staging {
            return Err(invalid_data());
        }
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        require_free(&storage, parent, &name).await?;
        storage.rename(handle, &name).await.map_err(remote_error)
    }
    .await;
    if commit.is_err() {
        remove_staging(&storage, parent, Some(handle), &staging).await;
    }
    commit
}

pub(super) async fn rename(device: &MtpDevice, from: &str, to: &str) -> RemoteResult<()> {
    let Resolved::Object(storage, info) = resolve(device, from).await? else {
        return Err(RemoteError::ReadOnly);
    };
    let (target, target_parent, name) = parent(device, to).await?;
    let parent = target_parent.unwrap_or(ObjectHandle::ROOT);
    let same_parent = storage.id() == target.id() && info.parent == parent;
    if same_parent && info.filename == name {
        return Ok(());
    }
    require_free_except(
        &target,
        target_parent,
        &name,
        same_parent.then_some(info.handle),
    )
    .await?;
    if storage.id() != target.id() || info.parent != parent {
        if info.filename == name && device.capabilities().can_move {
            return storage
                .move_object(info.handle, parent, Some(target.id()))
                .await
                .map_err(remote_error);
        }
        return Err(io::Error::from(io::ErrorKind::Unsupported).into());
    }
    if info.filename.eq_ignore_ascii_case(&name) {
        return rename_case(&storage, target_parent, &info, &name).await;
    }
    storage
        .rename(info.handle, &name)
        .await
        .map_err(remote_error)
}

async fn rename_case(
    storage: &Storage,
    parent: Option<ObjectHandle>,
    info: &ObjectInfo,
    name: &str,
) -> RemoteResult<()> {
    // Android responders can acknowledge a case-only SetObjectPropValue without changing
    // anything. A distinct intermediate name forces a real rename; keep it visible if a
    // disconnect prevents a verified rollback.
    let intermediate = staging_name().replace(".arkex-mtp-", "ArkeX-Rename-");
    require_free(storage, parent, &intermediate).await?;
    storage
        .rename(info.handle, &intermediate)
        .await
        .map_err(remote_error)?;
    let result = storage.rename(info.handle, name).await;
    if result.is_err()
        && let Ok(current) = storage.get_object_info(info.handle).await
        && current.filename == intermediate
        && current.parent == info.parent
        && current.storage_id == info.storage_id
    {
        let _ = storage.rename(info.handle, &info.filename).await;
    }
    result.map_err(remote_error)?;
    let current = storage
        .get_object_info(info.handle)
        .await
        .map_err(remote_error)?;
    if current.filename != name {
        return Err(invalid_data());
    }
    Ok(())
}

pub(super) async fn remove_one(device: &MtpDevice, path: &str) -> RemoteResult<()> {
    let Resolved::Object(storage, info) = resolve(device, path).await? else {
        return Err(RemoteError::ReadOnly);
    };
    if !storage.info().is_writable {
        return Err(RemoteError::ReadOnly);
    }
    if info.is_folder() && !children(&storage, Some(info.handle)).await?.is_empty() {
        return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty).into());
    }
    let current = storage
        .get_object_info(info.handle)
        .await
        .map_err(remote_error)?;
    if current.filename != info.filename
        || current.parent != info.parent
        || current.storage_id != info.storage_id
    {
        return Err(RemoteError::NotFound);
    }
    storage.delete(info.handle).await.map_err(remote_error)
}

pub(super) async fn delete(
    device: &MtpDevice,
    path: &str,
    sink: &dyn TransferSink,
) -> RemoteResult<()> {
    let Resolved::Object(storage, info) = resolve(device, path).await? else {
        return Err(RemoteError::ReadOnly);
    };
    if !storage.info().is_writable {
        return Err(RemoteError::ReadOnly);
    }
    delete_item(&storage, info, sink).await
}

fn delete_item<'a>(
    storage: &'a Storage,
    info: ObjectInfo,
    sink: &'a dyn TransferSink,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = RemoteResult<()>> + 'a>> {
    Box::pin(async move {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let current = storage
            .get_object_info(info.handle)
            .await
            .map_err(remote_error)?;
        if current.filename != info.filename
            || current.parent != info.parent
            || current.storage_id != info.storage_id
        {
            return Err(RemoteError::NotFound);
        }
        if info.is_folder() {
            for child in children(storage, Some(info.handle)).await? {
                delete_item(storage, child, sink).await?;
            }
            if !children(storage, Some(info.handle)).await?.is_empty() {
                return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty).into());
            }
        }
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        storage.delete(info.handle).await.map_err(remote_error)
    })
}

async fn feed_upload(
    transfer: &mut mtp_rs::FileUpload,
    input: &mut dyn io::Read,
    len: u64,
    wire_len: u64,
    chunk_size: u64,
    sink: &dyn TransferSink,
) -> RemoteResult<()> {
    let mut sent = 0_u64;
    while sent < wire_len {
        if sink.cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let remaining = usize::try_from((wire_len - sent).min(chunk_size))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let mut bytes = vec![0_u8; remaining];
        let count = if len == 0 {
            bytes[0] = 0;
            1
        } else {
            input.read(&mut bytes)?
        };
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        bytes.truncate(count);
        transfer
            .write_chunk(bytes.into())
            .await
            .map_err(|error| remote_error(error.source))?;
        sent += count as u64;
        if len > 0 {
            sink.add_bytes(count as u64);
        }
    }
    if sink.cancelled() {
        return Err(RemoteError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::mtp_date;

    #[test]
    fn mtp_date_converts_system_time_to_local_mtp_datetime() {
        let secs = 1_700_000_000_u64;
        let expected =
            crate::posix::local_time(i64::try_from(secs).unwrap()).expect("valid local time");
        let converted = mtp_date(UNIX_EPOCH + Duration::from_secs(secs)).expect("valid MTP date");
        assert_eq!(i32::from(converted.year), expected.year);
        assert_eq!(u32::from(converted.month), expected.month);
        assert_eq!(u32::from(converted.day), expected.day);
        assert_eq!(u32::from(converted.hour), expected.hour);
        assert_eq!(u32::from(converted.minute), expected.minute);
        assert_eq!(u32::from(converted.second), expected.second.min(59));
    }
}
