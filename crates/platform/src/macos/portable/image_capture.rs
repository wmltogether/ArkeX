// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! ImageCaptureCore client transactions adapted to mtp-rs's existing protocol engine. The
//! daemon owns the physical session and transaction IDs; only client-local framing is synthesized.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_lite::StreamExt as _;
use mtp_rs::MtpDeviceInfo;
use mtp_rs::ptp::PtpError;
use mtp_rs::transport::{BulkStream, Transport};
use parking_lot::Mutex;

pub(super) const WINDOW: u32 = 8 * 1024 * 1024;
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
const HEADER: usize = 12;

#[repr(C)]
struct NativeReply {
    data: *mut c_void,
    data_size: usize,
    response: *mut c_void,
    response_size: usize,
    error: *mut c_char,
    error_code: libc::c_int,
}

unsafe extern "C" {
    fn arkex_ic_open(
        vendor: u32,
        product: u32,
        location: u32,
        error: *mut *mut c_char,
    ) -> *mut c_void;
    fn arkex_ic_command(
        session: *mut c_void,
        command: *const c_void,
        command_size: usize,
        out: *const c_void,
        out_size: usize,
    ) -> NativeReply;
    fn arkex_ic_close(session: *mut c_void) -> *mut c_char;
    fn arkex_ic_is_open(session: *mut c_void) -> libc::c_int;
    #[cfg(feature = "test-support")]
    fn arkex_ic_run_loop();
    #[cfg(feature = "test-support")]
    fn arkex_ic_stop_loop();
}

struct NativeHandle(NonNull<c_void>);
// SAFETY: the bridge retains the native session, dispatches framework state to the main thread,
// and every handle call below is serialized. Rust never dereferences the Objective-C object.
unsafe impl Send for NativeHandle {}

#[derive(Default)]
struct Framing {
    command: Option<Vec<u8>>,
    outgoing: Vec<u8>,
    incoming: VecDeque<Bytes>,
}

pub(super) struct ImageCapture {
    handle: Mutex<Option<NativeHandle>>,
    framing: Mutex<Framing>,
}

fn malformed() -> PtpError {
    PtpError::invalid_data("Invalid ImageCaptureCore PTP framing")
}

fn u16_at(data: &[u8], offset: usize) -> Result<u16, PtpError> {
    let bytes = data.get(offset..offset + 2).ok_or_else(malformed)?;
    Ok(u16::from_le_bytes(
        bytes.try_into().map_err(|_length| malformed())?,
    ))
}

fn u32_at(data: &[u8], offset: usize) -> Result<u32, PtpError> {
    let bytes = data.get(offset..offset + 4).ok_or_else(malformed)?;
    Ok(u32::from_le_bytes(
        bytes.try_into().map_err(|_length| malformed())?,
    ))
}

fn validate_command(command: &[u8]) -> Result<(), PtpError> {
    if !(HEADER..=32).contains(&command.len())
        || !command.len().is_multiple_of(4)
        || u32_at(command, 0)? as usize != command.len()
        || u16_at(command, 4)? != 1
    {
        return Err(malformed());
    }
    Ok(())
}

fn takes_data(operation: u16) -> bool {
    matches!(
        operation.into(),
        mtp_rs::ptp::OperationCode::SendObjectInfo
            | mtp_rs::ptp::OperationCode::SendObject
            | mtp_rs::ptp::OperationCode::SetObjectPropValue
            | mtp_rs::ptp::OperationCode::SendPartialObject
    )
}

fn system_payload(operation: u16, outgoing: &[u8]) -> Cow<'_, [u8]> {
    use mtp_rs::ptp::OperationCode;

    // ImageCaptureCore treats empty outData as a command without a data phase. Android edit
    // uploads start with an empty object; seed it with one byte, overwritten by the first window.
    // The caller explicitly truncates logical empty files before committing their staged names.
    match operation.into() {
        OperationCode::SendObjectInfo
            if outgoing.len() >= 12
                && outgoing[4..6] != 0x3001_u16.to_le_bytes()
                && outgoing[8..12] == [0; 4] =>
        {
            let mut seeded = outgoing.to_vec();
            seeded[8..12].copy_from_slice(&1_u32.to_le_bytes());
            Cow::Owned(seeded)
        }
        OperationCode::SendObject if outgoing.is_empty() => Cow::Owned(vec![0]),
        _ => Cow::Borrowed(outgoing),
    }
}

fn frame(kind: u16, code: u16, transaction: u32, payload: &[u8]) -> Result<Bytes, PtpError> {
    let len = u32::try_from(HEADER + payload.len()).map_err(|_length| malformed())?;
    let mut data = Vec::with_capacity(len as usize);
    data.extend_from_slice(&len.to_le_bytes());
    data.extend_from_slice(&kind.to_le_bytes());
    data.extend_from_slice(&code.to_le_bytes());
    data.extend_from_slice(&transaction.to_le_bytes());
    data.extend_from_slice(payload);
    Ok(data.into())
}

fn reply_frames(command: &[u8], data: &[u8], response: &[u8]) -> Result<VecDeque<Bytes>, PtpError> {
    validate_command(command)?;
    if data.len() > MAX_PAYLOAD
        || !(HEADER..=32).contains(&response.len())
        || !response.len().is_multiple_of(4)
        || u32_at(response, 0)? as usize != response.len()
        || u16_at(response, 4)? != 3
    {
        return Err(malformed());
    }
    let transaction = u32_at(command, 8)?;
    let mut frames = VecDeque::new();
    if !data.is_empty() {
        frames.push_back(frame(2, u16_at(command, 6)?, transaction, data)?);
    }
    // ImageCaptureCore assigns the physical transaction ID. The callback belongs to this one
    // serialized request; preserve its response code/parameters and restore the engine's local ID.
    frames.push_back(frame(
        3,
        u16_at(response, 6)?,
        transaction,
        &response[HEADER..],
    )?);
    Ok(frames)
}

impl ImageCapture {
    #[cfg(test)]
    pub(super) fn closed_for_test() -> Arc<Self> {
        Arc::new(Self {
            handle: Mutex::new(None),
            framing: Mutex::default(),
        })
    }

    pub(super) fn is_open(&self) -> bool {
        let guard = self.handle.lock();
        guard.as_ref().is_some_and(|handle| {
            // SAFETY: the guard retains this session while the bridge reads its atomic state.
            unsafe { arkex_ic_is_open(handle.0.as_ptr()) != 0 }
        })
    }

    pub(super) fn open(info: &MtpDeviceInfo) -> Result<Arc<Self>, PtpError> {
        let devices = mtp_rs::transport::NusbTransport::list_mtp_devices()?;
        let usb = devices
            .iter()
            .find(|device| device.location_id == info.location_id)
            .ok_or(PtpError::NoDevice)?;
        let mut error = std::ptr::null_mut();
        let started = std::time::Instant::now();
        log::debug!("MTP system session opening");
        // SAFETY: target values come from the selected USB discovery record; the bridge writes
        // one optional malloc-owned error pointer and returns one retained native session.
        let raw = unsafe {
            arkex_ic_open(
                u32::from(info.vendor_id),
                u32::from(info.product_id),
                usb.native_info().location_id(),
                &raw mut error,
            )
        };
        log::debug!(
            "MTP system session opened: {}, elapsed: {:?}",
            !raw.is_null(),
            started.elapsed()
        );
        if !error.is_null() {
            // SAFETY: the bridge transfers ownership of a malloc-allocated error string.
            unsafe { libc::free(error.cast()) };
        }
        let handle = NonNull::new(raw).ok_or(PtpError::NoDevice)?;
        Ok(Arc::new(Self {
            handle: Mutex::new(Some(NativeHandle(handle))),
            framing: Mutex::new(Framing::default()),
        }))
    }

    fn close(&self) {
        let handle = self.handle.lock().take();
        if let Some(handle) = handle {
            // SAFETY: this consumes the one retained handle, only once. Native close retains its
            // pending callbacks and completes on the main thread before reuse.
            let error = unsafe { arkex_ic_close(handle.0.as_ptr()) };
            // SAFETY: free accepts null or the malloc-owned error returned by the bridge.
            unsafe { libc::free(error.cast()) };
        }
    }

    pub(super) fn command(
        &self,
        command: &[u8],
        out: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>), PtpError> {
        validate_command(command)?;
        if out.len() > MAX_PAYLOAD {
            return Err(malformed());
        }
        let operation = u16_at(command, 6)?;
        let out = system_payload(operation, out);
        let started = std::time::Instant::now();
        log::debug!(
            "MTP system command {operation:#06x}, outgoing bytes: {}",
            out.len()
        );
        let reply = {
            let guard = self.handle.lock();
            let handle = guard.as_ref().ok_or(PtpError::Disconnected)?;
            // SAFETY: buffers are valid throughout this blocking call. The bridge copies input
            // before dispatch and returns owned buffers; it never retains Rust pointers.
            let reply = unsafe {
                arkex_ic_command(
                    handle.0.as_ptr(),
                    command.as_ptr().cast(),
                    command.len(),
                    out.as_ptr().cast(),
                    out.len(),
                )
            };
            drop(guard);
            reply
        };
        let result = if !reply.error.is_null() {
            Err(if reply.error_code == libc::ETIMEDOUT {
                PtpError::Timeout
            } else {
                PtpError::Disconnected
            })
        } else if reply.data_size > MAX_PAYLOAD
            || reply.response_size > 32
            || (reply.data_size > 0 && reply.data.is_null())
            || reply.response_size < HEADER
            || reply.response.is_null()
        {
            Err(malformed())
        } else {
            let data = if reply.data_size == 0 {
                Vec::new()
            } else {
                // SAFETY: the bridge returned this non-null allocation with the validated length.
                unsafe { std::slice::from_raw_parts(reply.data.cast::<u8>(), reply.data_size) }
                    .to_vec()
            };
            // SAFETY: the non-null response allocation holds response_size bytes, checked above.
            let response = unsafe {
                std::slice::from_raw_parts(reply.response.cast::<u8>(), reply.response_size)
            }
            .to_vec();
            Ok((data, response))
        };
        // SAFETY: each pointer is null or an independent malloc allocation transferred by C.
        unsafe { libc::free(reply.data) };
        // SAFETY: the response has the same malloc ownership contract as data.
        unsafe { libc::free(reply.response) };
        // SAFETY: free also accepts a null error pointer.
        unsafe { libc::free(reply.error.cast()) };
        log::debug!(
            "MTP system command {operation:#06x}: {:?}, elapsed: {:?}",
            result.as_ref().map(|(data, _)| data.len()),
            started.elapsed()
        );
        if result.is_err() {
            self.close();
        }
        result
    }

    fn send(&self, bytes: &[u8]) -> Result<(), PtpError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut state = self.framing.lock();
        if let Some(command) = state.command.take() {
            if state.outgoing.len() + bytes.len() > MAX_PAYLOAD + HEADER {
                return Err(malformed());
            }
            state.outgoing.extend_from_slice(bytes);
            if state.outgoing.len() < HEADER {
                return Err(malformed());
            }
            let wanted = u32_at(&state.outgoing, 0)? as usize;
            if state.outgoing.len() < wanted {
                state.command = Some(command);
                return Ok(());
            }
            if state.outgoing.len() != wanted
                || u16_at(&state.outgoing, 4)? != 2
                || u16_at(&state.outgoing, 6)? != u16_at(&command, 6)?
                || u32_at(&state.outgoing, 8)? != u32_at(&command, 8)?
            {
                return Err(malformed());
            }
            let outgoing = std::mem::take(&mut state.outgoing);
            let (data, response) = self.command(&command, &outgoing[HEADER..])?;
            state.incoming = reply_frames(&command, &data, &response)?;
            drop(state);
            return Ok(());
        }
        validate_command(bytes)?;
        let operation = u16_at(bytes, 6)?;
        if matches!(operation, 0x1002 | 0x1003) {
            if operation == 0x1003 {
                self.close();
            }
            state
                .incoming
                .push_back(frame(3, 0x2001, u32_at(bytes, 8)?, &[])?);
        } else if matches!(operation, 0x1010 | 0x1011) {
            return Err(PtpError::Io(std::io::ErrorKind::Unsupported.into()));
        } else if takes_data(operation) {
            state.command = Some(bytes.to_vec());
        } else {
            let (data, response) = self.command(bytes, &[])?;
            state.incoming = reply_frames(bytes, &data, &response)?;
        }
        drop(state);
        Ok(())
    }

    pub(super) fn truncate_empty(&self, handle: u64) -> Result<(), PtpError> {
        let handle = u32::try_from(handle).map_err(|_length| malformed())?;
        for (operation, parameters) in [
            (
                u16::from(mtp_rs::ptp::OperationCode::BeginEditObject),
                vec![handle],
            ),
            (
                u16::from(mtp_rs::ptp::OperationCode::TruncateObject),
                vec![handle, 0, 0],
            ),
            (
                u16::from(mtp_rs::ptp::OperationCode::EndEditObject),
                vec![handle],
            ),
        ] {
            let mut payload = Vec::new();
            for parameter in parameters {
                payload.extend_from_slice(&parameter.to_le_bytes());
            }
            let packet = frame(1, operation, 0, &payload)?;
            let (_, response) = self.command(&packet, &[])?;
            let frames = reply_frames(&packet, &[], &response)?;
            let response = frames.front().ok_or_else(malformed)?;
            let code = u16_at(response, 6)?;
            if code != 0x2001 {
                return Err(PtpError::Protocol {
                    code: code.into(),
                    operation: operation.into(),
                });
            }
        }
        Ok(())
    }
}

impl Drop for ImageCapture {
    fn drop(&mut self) {
        self.close();
    }
}

#[async_trait]
impl Transport for ImageCapture {
    async fn send_bulk(&self, data: &[u8]) -> Result<(), PtpError> {
        self.send(data)
    }

    async fn send_bulk_streaming(&self, mut chunks: BulkStream<'_>) -> Result<(), PtpError> {
        let mut data = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(PtpError::Io)?;
            if data.len() + chunk.len() > MAX_PAYLOAD + HEADER {
                return Err(malformed());
            }
            data.extend_from_slice(&chunk);
        }
        self.send(&data)
    }

    async fn receive_bulk(&self, max_size: usize) -> Result<Vec<u8>, PtpError> {
        if max_size == 0 {
            return Err(malformed());
        }
        let mut state = self.framing.lock();
        let next = state.incoming.front_mut().ok_or_else(malformed)?;
        let data = next.split_to(max_size.min(next.len())).to_vec();
        if next.is_empty() {
            state.incoming.pop_front();
        }
        drop(state);
        Ok(data)
    }

    async fn receive_interrupt(&self) -> Result<Vec<u8>, PtpError> {
        std::future::pending().await
    }

    async fn cancel_transfer(&self, _: u32, _: Duration) -> Result<(), PtpError> {
        // Native commands have already completed when their buffered data reaches the engine.
        // Dropping unread buffers does not send a USB cancel or reset into the daemon's session.
        *self.framing.lock() = Framing::default();
        Ok(())
    }

    async fn end_send_phase(&self) -> Result<(), PtpError> {
        self.framing.lock().outgoing.clear();
        Ok(())
    }

    async fn reset_device(&self) -> Result<(), PtpError> {
        Err(PtpError::Io(std::io::ErrorKind::Unsupported.into()))
    }
}

/// Runs native device acceptance work with the main-thread event loop ImageCaptureCore requires.
#[cfg(feature = "test-support")]
pub fn run_with_main_loop(work: fn()) {
    let worker = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(work);
        // SAFETY: the bridge schedules a stop on its own main-thread run loop.
        unsafe { arkex_ic_stop_loop() };
        result
    });
    // SAFETY: standalone acceptance binaries invoke this on their process main thread.
    unsafe { arkex_ic_run_loop() };
    match worker.join() {
        Ok(Ok(())) => {}
        Ok(Err(panic)) | Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_responses_restore_only_the_client_transaction_id() {
        let command = frame(1, 0x1009, 7, &[]).unwrap();
        let response = frame(3, 0x2001, 981, &42_u32.to_le_bytes()).unwrap();
        let frames = reply_frames(&command, b"fixture", &response).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(u32_at(&frames[0], 8).unwrap(), 7);
        assert_eq!(&frames[0][HEADER..], b"fixture");
        assert_eq!(u32_at(&frames[1], 8).unwrap(), 7);
        assert_eq!(&frames[1][HEADER..], &42_u32.to_le_bytes());
    }

    #[test]
    fn malformed_or_oversized_system_replies_are_rejected() {
        let command = frame(1, 0x1009, 1, &[]).unwrap();
        let response = frame(3, 0x2001, 0, &[]).unwrap();
        for size in 0..HEADER {
            assert!(reply_frames(&command, &[], &response[..size]).is_err());
        }
        assert!(reply_frames(&command, &vec![0; MAX_PAYLOAD + 1], &response).is_err());
        let data_instead = frame(2, 0x1009, 0, &[]).unwrap();
        assert!(reply_frames(&command, &[], &data_instead).is_err());
        let mut wrong_length = response.to_vec();
        wrong_length[0] = 0;
        assert!(reply_frames(&command, &[], &wrong_length).is_err());
    }

    #[test]
    fn empty_upload_seeding_changes_neither_folders_nor_nonempty_payloads() {
        let mut info = vec![0; 52];
        info[4..6].copy_from_slice(&0x3000_u16.to_le_bytes());
        let seeded = system_payload(0x100c, &info);
        assert_eq!(u32_at(&seeded, 8).unwrap(), 1);
        assert_eq!(u32_at(&info, 8).unwrap(), 0);
        assert_eq!(&*system_payload(0x100d, &[]), &[0]);
        assert_eq!(&*system_payload(0x100d, b"data"), b"data");
        info[4..6].copy_from_slice(&0x3001_u16.to_le_bytes());
        assert_eq!(&*system_payload(0x100c, &info), &info);
    }

    #[test]
    fn client_sessions_and_cancellation_never_require_native_usb_commands() {
        let adapter = ImageCapture {
            handle: Mutex::new(None),
            framing: Mutex::new(Framing::default()),
        };
        futures_lite::future::block_on(async {
            for code in [0x1002, 0x1003] {
                adapter.send(&frame(1, code, 1, &[]).unwrap()).unwrap();
                let response = adapter.receive_bulk(32).await.unwrap();
                assert_eq!(u16_at(&response, 6).unwrap(), 0x2001);
            }
            assert!(adapter.reset_device().await.is_err());
            for code in [0x1010, 0x1011] {
                assert!(adapter.send(&frame(1, code, 2, &[]).unwrap()).is_err());
            }
            adapter.send(&frame(1, 0x100d, 3, &[]).unwrap()).unwrap();
            assert!(adapter.framing.lock().command.is_some());
            adapter.cancel_transfer(3, Duration::ZERO).await.unwrap();
            assert!(adapter.framing.lock().command.is_none());
            assert!(adapter.receive_bulk(0).await.is_err());
        });
    }
}
