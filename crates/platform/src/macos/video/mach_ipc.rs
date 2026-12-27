// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Public macOS Mach port IPC for isolated per-child IOSurface transfer and lease ACKs.
//!
//! Uses non-deprecated `bootstrap_check_in` / `bootstrap_look_up` for a one-shot ephemeral
//! rendezvous protected by kernel `MACH_RCV_TRAILER_AUDIT` (PID + EUID) and a 128-bit random
//! nonce, then switches to private per-child Mach ports and destroys the rendezvous port.
//! Never mutates task-wide registered ports, never uses private SPI, and never uses deprecated
//! global `IOSurfaceID` lookups.

use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::io;
use std::mem::size_of;
use std::ptr::{self, NonNull};
use std::time::Duration;

use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
    kCVReturnSuccess,
};

const KERN_SUCCESS: c_int = 0;
const MACH_PORT_NULL: u32 = 0;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSGH_BITS_REMOTE_MASK: u32 = 0x0000_001f;
const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
#[cfg(test)]
const MACH_MSG_TYPE_MOVE_SEND: u8 = 17;
const MACH_MSG_TYPE_COPY_SEND: u8 = 19;
const MACH_MSG_TYPE_MAKE_SEND: u8 = 20;
const MACH_MSG_TYPE_MAKE_SEND_ONCE: u8 = 21;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_SEND_MSG: i32 = 0x0000_0001;
const MACH_RCV_MSG: i32 = 0x0000_0002;
const MACH_SEND_TIMEOUT: i32 = 0x0000_0010;
const MACH_RCV_TIMEOUT: i32 = 0x0000_0100;
const MACH_RCV_TRAILER_AUDIT_OPT: i32 = 3 << 24;
const MACH_MSG_TRAILER_FORMAT_0: u32 = 0;
const MACH_NOTIFY_NO_SENDERS: i32 = 70;
const MACH_NO_SENDERS_MSG_SIZE: u32 = 36;
const KERNEL_SECURITY_TOKEN: [u32; 2] = [0, 1];
const MACH_RCV_TIMED_OUT: c_int = 0x1000_4003;
const MACH_RCV_TOO_LARGE: c_int = 0x1000_4004;
const MACH_SEND_INVALID_DEST: c_int = 0x1000_0003;
const BOOTSTRAP_MAX_NAME_LEN: usize = 128;
const MAX_FRAME_DIMENSION: u32 = 4096;
const RECV_BUF_CAP: usize = 256;

const MSG_ID_HANDSHAKE_REQ: i32 = 0x4152_4B01;
const MSG_ID_HANDSHAKE_REPLY: i32 = 0x4152_4B02;
const MSG_ID_SURFACE_FRAME: i32 = 0x4152_4B03;
const MSG_ID_LEASE_ACK: i32 = 0x4152_4B04;

#[repr(C)]
#[derive(Clone, Copy)]
struct MachMsgHeader {
    bits: u32,
    size: u32,
    remote_port: u32,
    local_port: u32,
    voucher_port: u32,
    id: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MachMsgBody {
    descriptor_count: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MachMsgPortDescriptor {
    name: u32,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    desc_type: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AuditToken {
    val: [c_uint; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MachMsgAuditTrailer {
    trailer_type: u32,
    trailer_size: u32,
    seqno: u32,
    sender: [u32; 2],
    audit: AuditToken,
}

const _: () = assert!(size_of::<MachMsgHeader>() == 24);
const _: () = assert!(size_of::<MachMsgBody>() == 4);
const _: () = assert!(size_of::<MachMsgPortDescriptor>() == 12);
const _: () = assert!(size_of::<MachMsgAuditTrailer>() == 52);

unsafe extern "C" {
    static bootstrap_port: u32;
    fn mach_task_self() -> u32;
    fn mach_port_allocate(task: u32, right: u32, name: *mut u32) -> c_int;
    fn mach_port_deallocate(task: u32, name: u32) -> c_int;
    fn mach_port_mod_refs(task: u32, name: u32, right: u32, delta: i32) -> c_int;
    fn mach_port_insert_right(task: u32, name: u32, poly: u32, poly_poly: u32) -> c_int;
    fn mach_port_request_notification(
        task: u32,
        name: u32,
        msgid: i32,
        sync: u32,
        notify: u32,
        notify_poly: u32,
        previous: *mut u32,
    ) -> c_int;
    fn mach_msg(
        msg: *mut MachMsgHeader,
        option: i32,
        send_size: u32,
        rcv_size: u32,
        rcv_name: u32,
        timeout: u32,
        notify: u32,
    ) -> c_int;
    fn mach_msg_destroy(msg: *mut MachMsgHeader);
    fn bootstrap_check_in(bp: u32, service_name: *const c_char, sp: *mut u32) -> c_int;
    fn bootstrap_look_up(bp: u32, service_name: *const c_char, sp: *mut u32) -> c_int;
}

#[link(name = "bsm")]
unsafe extern "C" {
    fn audit_token_to_pid(atoken: AuditToken) -> libc::pid_t;
    fn audit_token_to_euid(atoken: AuditToken) -> libc::uid_t;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreateMachPort(buffer: *const c_void) -> u32;
    fn IOSurfaceLookupFromMachPort(port: u32) -> *mut c_void;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(pixel_buffer: *const CVPixelBuffer) -> *mut c_void;
    fn CVPixelBufferCreateWithIOSurface(
        allocator: *const c_void,
        surface: *const c_void,
        pixel_buffer_attributes: *const c_void,
        pixel_buffer_out: *mut *mut CVPixelBuffer,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

fn task_self() -> u32 {
    // SAFETY: `mach_task_self()` reads the calling process's immutable task port name.
    unsafe { mach_task_self() }
}

const fn msgh_bits(remote: u8, local: u8, complex: bool) -> u32 {
    let base = (remote as u32 & 0x1f) | ((local as u32 & 0x1f) << 8);
    if complex {
        base | MACH_MSGH_BITS_COMPLEX
    } else {
        base
    }
}

fn timeout_ms(duration: Duration) -> u32 {
    u32::try_from(duration.as_micros().div_ceil(1_000)).unwrap_or(u32::MAX)
}

fn deallocate_port(port: u32) {
    if port != MACH_PORT_NULL {
        let task = task_self();
        // SAFETY: `port` is a valid non-null Mach port right owned by this task.
        let _ = unsafe { mach_port_deallocate(task, port) };
    }
}

/// Owned Mach receive right; destroyed via `mach_port_mod_refs(..., -1)` on drop.
pub struct MachReceiveRight(u32);

impl MachReceiveRight {
    /// Allocates a new private Mach receive right in the current task.
    pub fn allocate() -> io::Result<Self> {
        let mut port = MACH_PORT_NULL;
        let task = task_self();
        // SAFETY: `port` is a valid writable out-parameter.
        let kr = unsafe { mach_port_allocate(task, MACH_PORT_RIGHT_RECEIVE, &raw mut port) };
        if kr != KERN_SUCCESS || port == MACH_PORT_NULL {
            return Err(io::Error::other(format!(
                "mach_port_allocate failed ({kr:#x})"
            )));
        }
        Ok(Self(port))
    }

    /// Creates a new owned send right referencing this receive right.
    pub fn make_send_right(&self) -> io::Result<MachSendRight> {
        let task = task_self();
        // SAFETY: `self.0` is a live receive right in `task`.
        let kr = unsafe {
            mach_port_insert_right(task, self.0, self.0, u32::from(MACH_MSG_TYPE_MAKE_SEND))
        };
        if kr != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "mach_port_insert_right failed ({kr:#x})"
            )));
        }
        Ok(MachSendRight(self.0))
    }

    /// Requests a kernel `MACH_NOTIFY_NO_SENDERS` notification on this port once all external send
    /// rights are closed (e.g. peer crash or normal teardown).
    pub fn arm_no_senders(&self, sync: u32) -> io::Result<()> {
        let mut prev = MACH_PORT_NULL;
        let task = task_self();
        // SAFETY: `self.0` is a live receive right in `task` and `prev` is a valid out-parameter.
        let kr = unsafe {
            mach_port_request_notification(
                task,
                self.0,
                MACH_NOTIFY_NO_SENDERS,
                sync,
                self.0,
                u32::from(MACH_MSG_TYPE_MAKE_SEND_ONCE),
                &raw mut prev,
            )
        };
        deallocate_port(prev);
        if kr != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "mach_port_request_notification failed ({kr:#x})"
            )));
        }
        Ok(())
    }

    const fn raw(&self) -> u32 {
        self.0
    }
}

impl Drop for MachReceiveRight {
    fn drop(&mut self) {
        if self.0 != MACH_PORT_NULL {
            let task = task_self();
            // SAFETY: `self.0` is an owned receive right released once here.
            let _ = unsafe { mach_port_mod_refs(task, self.0, MACH_PORT_RIGHT_RECEIVE, -1) };
        }
    }
}

/// Owned Mach send right; deallocated via `mach_port_deallocate` on drop.
pub struct MachSendRight(u32);

impl MachSendRight {
    const fn raw(&self) -> u32 {
        self.0
    }

    #[cfg(test)]
    fn into_raw(mut self) -> u32 {
        let port = self.0;
        self.0 = MACH_PORT_NULL;
        port
    }
}

impl Drop for MachSendRight {
    fn drop(&mut self) {
        deallocate_port(self.0);
    }
}

/// Inline metadata accompanying an IOSurface-backed video frame transfer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameMeta {
    /// Video session identifier assigned by the parent.
    pub session_id: u64,
    /// Producer-assigned monotonic buffer lease identifier.
    pub lease_id: u64,
    /// Playback position attached to the published frame.
    pub position: f64,
    /// Active frame width in pixels.
    pub width: u32,
    /// Active frame height in pixels.
    pub height: u32,
    /// CoreVideo pixel format FourCC (`kCVPixelFormatType_*`).
    pub pixel_format: u32,
    /// Reserved wire field (must be 0).
    pub reserved: u32,
}

// Every transmitted byte belongs to an initialized field; implicit repr(C) padding would
// otherwise copy unspecified stack bytes into the private channel.
const _: () = assert!(size_of::<FrameMeta>() == 40);

/// Expected kernel audit identity (PID + EUID) of the authenticated IPC peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    /// Expected process ID (`audit_token_to_pid`).
    pub pid: u32,
    /// Expected effective user ID (`audit_token_to_euid`).
    pub euid: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HandshakeReqSend {
    header: MachMsgHeader,
    body: MachMsgBody,
    ack_port: MachMsgPortDescriptor,
    nonce: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HandshakeReplySend {
    header: MachMsgHeader,
    body: MachMsgBody,
    frame_port: MachMsgPortDescriptor,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SurfaceFrameSend {
    header: MachMsgHeader,
    body: MachMsgBody,
    surface_port: MachMsgPortDescriptor,
    meta: FrameMeta,
}

const _: () = assert!(size_of::<SurfaceFrameSend>() == 80);

#[repr(C)]
#[derive(Clone, Copy)]
struct LeaseAckSend {
    header: MachMsgHeader,
    session_id: u64,
    lease_id: u64,
}

const _: () =
    assert!(size_of::<SurfaceFrameSend>() + size_of::<MachMsgAuditTrailer>() <= RECV_BUF_CAP);

/// Bounded stack-allocated Mach receive buffer whose `Drop` calls `mach_msg_destroy` on every
/// unclaimed right, descriptor, OOL region, or voucher. Only fully validated, explicitly detached
/// rights are zeroed out to avoid double-closing.
#[repr(C, align(8))]
struct ReceivedMachMsg {
    buf: [u64; RECV_BUF_CAP / 8],
    active: bool,
}

impl ReceivedMachMsg {
    fn receive(port: &MachReceiveRight, timeout: Duration) -> io::Result<Option<Self>> {
        let mut msg = Self {
            buf: [0u64; RECV_BUF_CAP / 8],
            active: false,
        };
        let opts = MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_TRAILER_AUDIT_OPT;
        // SAFETY: `msg.buf` is 8-byte aligned and holds `RECV_BUF_CAP` writable bytes.
        let kr = unsafe {
            mach_msg(
                msg.buf.as_mut_ptr().cast::<MachMsgHeader>(),
                opts,
                0,
                RECV_BUF_CAP as u32,
                port.raw(),
                timeout_ms(timeout),
                MACH_PORT_NULL,
            )
        };
        if kr == MACH_RCV_TIMED_OUT {
            return Ok(None);
        }
        if kr == MACH_RCV_TOO_LARGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized Mach message rejected",
            ));
        }
        if kr != KERN_SUCCESS {
            return Err(io::Error::other(format!("mach_msg recv failed ({kr:#x})")));
        }
        msg.active = true;
        Ok(Some(msg))
    }

    fn header(&self) -> MachMsgHeader {
        // SAFETY: `self.buf` is 8-byte aligned and larger than `MachMsgHeader` (24 bytes).
        unsafe { ptr::read(self.buf.as_ptr().cast::<MachMsgHeader>()) }
    }

    fn audit_trailer(&self) -> Option<MachMsgAuditTrailer> {
        let header = self.header();
        let msg_size = usize::try_from(header.size).ok()?;
        let offset = msg_size.checked_add(3)? & !3;
        if offset < size_of::<MachMsgHeader>()
            || offset.checked_add(size_of::<MachMsgAuditTrailer>())? > RECV_BUF_CAP
        {
            return None;
        }
        // SAFETY: `offset + size_of::<MachMsgAuditTrailer>() <= RECV_BUF_CAP`.
        let trailer = unsafe {
            ptr::read_unaligned(
                self.buf
                    .as_ptr()
                    .wrapping_byte_add(offset)
                    .cast::<MachMsgAuditTrailer>(),
            )
        };
        if trailer.trailer_type != MACH_MSG_TRAILER_FORMAT_0
            || trailer.trailer_size < size_of::<MachMsgAuditTrailer>() as u32
            || offset.checked_add(trailer.trailer_size as usize)? > RECV_BUF_CAP
        {
            return None;
        }
        Some(trailer)
    }

    fn is_kernel_no_senders(&self) -> bool {
        let header = self.header();
        let Some(trailer) = self.audit_trailer() else {
            return false;
        };
        header.id == MACH_NOTIFY_NO_SENDERS
            && (header.bits & MACH_MSGH_BITS_COMPLEX) == 0
            && header.remote_port == MACH_PORT_NULL
            && header.size == MACH_NO_SENDERS_MSG_SIZE
            && trailer.sender == KERNEL_SECURITY_TOKEN
            && trailer.audit.val == [0; 8]
    }

    fn has_valid_single_send_port(&self) -> bool {
        let header = self.header();
        let min_len = size_of::<MachMsgHeader>()
            + size_of::<MachMsgBody>()
            + size_of::<MachMsgPortDescriptor>();
        if (header.bits & MACH_MSGH_BITS_COMPLEX) == 0 || (header.size as usize) < min_len {
            return false;
        }
        // SAFETY: `header.size >= min_len` and `self.buf` holds the full received message.
        let body = unsafe {
            ptr::read_unaligned(
                self.buf
                    .as_ptr()
                    .wrapping_byte_add(size_of::<MachMsgHeader>())
                    .cast::<MachMsgBody>(),
            )
        };
        if body.descriptor_count != 1 {
            return false;
        }
        // SAFETY: `body.descriptor_count == 1` and `header.size >= min_len`.
        let desc = unsafe {
            ptr::read_unaligned(
                self.buf
                    .as_ptr()
                    .wrapping_byte_add(size_of::<MachMsgHeader>() + size_of::<MachMsgBody>())
                    .cast::<MachMsgPortDescriptor>(),
            )
        };
        desc.desc_type == MACH_MSG_PORT_DESCRIPTOR
            && desc.disposition == MACH_MSG_TYPE_PORT_SEND
            && desc.name != MACH_PORT_NULL
    }

    /// Detaches the single validated send-port descriptor, zeroing its name in-place so `Drop`'s
    /// `mach_msg_destroy` does not double-close it while still freeing any other unclaimed fields.
    fn detach_single_send_port(&mut self) -> Option<MachSendRight> {
        if !self.has_valid_single_send_port() {
            return None;
        }
        let desc_offset = size_of::<MachMsgHeader>() + size_of::<MachMsgBody>();
        let desc_ptr = self
            .buf
            .as_mut_ptr()
            .wrapping_byte_add(desc_offset)
            .cast::<MachMsgPortDescriptor>();
        // SAFETY: `desc_ptr` lies within `self.buf` and holds a valid descriptor.
        let mut desc = unsafe { ptr::read_unaligned(desc_ptr) };
        let port = desc.name;
        desc.name = MACH_PORT_NULL;
        // SAFETY: Writing back with `MACH_PORT_NULL` prevents `mach_msg_destroy` double-close.
        unsafe { ptr::write_unaligned(desc_ptr, desc) };
        Some(MachSendRight(port))
    }

    /// Detaches a validated send reply port and clears its header
    /// slot/bits so `Drop`'s `mach_msg_destroy` does not double-close it.
    fn detach_remote_send(&mut self) -> Option<MachSendRight> {
        let mut header = self.header();
        if (header.bits & MACH_MSGH_BITS_REMOTE_MASK) != u32::from(MACH_MSG_TYPE_PORT_SEND)
            || header.remote_port == MACH_PORT_NULL
        {
            return None;
        }
        let port = header.remote_port;
        header.remote_port = MACH_PORT_NULL;
        header.bits &= !MACH_MSGH_BITS_REMOTE_MASK;
        // SAFETY: `self.buf` is 8-byte aligned and starts with `MachMsgHeader`.
        unsafe { ptr::write(self.buf.as_mut_ptr().cast::<MachMsgHeader>(), header) };
        Some(MachSendRight(port))
    }

    /// # Safety
    /// `T` must be a numeric-only repr(C) wire structure accepting every bit pattern.
    unsafe fn read_payload<T: Copy>(&self, exact_size: usize) -> Option<T> {
        if size_of::<T>() != exact_size
            || self.header().size as usize != exact_size
            || exact_size > RECV_BUF_CAP
        {
            return None;
        }
        // SAFETY: `exact_size == size_of::<T>() <= RECV_BUF_CAP`.
        Some(unsafe { ptr::read_unaligned(self.buf.as_ptr().cast::<T>()) })
    }
}

impl Drop for ReceivedMachMsg {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: `self.buf` holds a successfully received Mach message; destroys all
            // remaining unclaimed descriptors, OOL memory, remote ports, and vouchers.
            unsafe { mach_msg_destroy(self.buf.as_mut_ptr().cast::<MachMsgHeader>()) };
        }
    }
}

/// Outcome of receiving on [`ParentChannel::recv_frame`].
pub enum RecvFrameEvent {
    /// A validated IOSurface frame received from the expected child process.
    Frame {
        /// Frame metadata and lease identifier.
        meta: FrameMeta,
        /// Consumer `CVPixelBuffer` referencing the transferred IOSurface.
        pixel_buffer: CFRetained<CVPixelBuffer>,
    },
    /// Receive timed out before a frame arrived.
    Timeout,
    /// Kernel `MACH_NOTIFY_NO_SENDERS` proved all external frame send rights closed (normal
    /// channel teardown or child exit; verify OS process status separately before assuming death).
    PeerDisconnected,
}

/// Outcome of receiving on [`ChildChannel::recv_lease_ack`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvAckEvent {
    /// Consumer acknowledged final use of `lease_id` in `session_id`.
    Ack {
        /// Session identifier.
        session_id: u64,
        /// Lease identifier to release in [`super::lease::FrameLeaseArena`].
        lease_id: u64,
    },
    /// Receive timed out before an ACK arrived.
    Timeout,
    /// Kernel `MACH_NOTIFY_NO_SENDERS` proved all external ACK send rights closed (normal channel
    /// teardown or parent exit; verify OS process status separately before draining leases).
    PeerDisconnected,
}

fn verify_audit_peer(trailer: &MachMsgAuditTrailer, peer: PeerIdentity) -> bool {
    // SAFETY: `trailer.audit` is kernel-populated when `MACH_RCV_TRAILER_AUDIT` is requested.
    let pid = unsafe { audit_token_to_pid(trailer.audit) };
    // SAFETY: `trailer.audit` is kernel-populated when `MACH_RCV_TRAILER_AUDIT` is requested.
    let euid = unsafe { audit_token_to_euid(trailer.audit) };
    pid > 0 && pid as u32 == peer.pid && euid == peer.euid
}

fn validate_frame_meta(meta: FrameMeta, pixel_buffer: &CVPixelBuffer) -> io::Result<()> {
    if meta.session_id == 0
        || meta.lease_id == 0
        || !meta.position.is_finite()
        || meta.position < 0.
        || meta.pixel_format != u32::from_be_bytes(*b"BGRA")
        || meta.reserved != 0
        || meta.width == 0
        || meta.height == 0
        || meta.width > MAX_FRAME_DIMENSION
        || meta.height > MAX_FRAME_DIMENSION
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame metadata bounds check failed",
        ));
    }
    if objc2_core_video::CVPixelBufferGetDataSize(pixel_buffer) > 128 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame storage exceeds budget",
        ));
    }
    let actual_w = CVPixelBufferGetWidth(pixel_buffer);
    let actual_h = CVPixelBufferGetHeight(pixel_buffer);
    let actual_fmt = CVPixelBufferGetPixelFormatType(pixel_buffer);
    if actual_w != meta.width as usize
        || actual_h != meta.height as usize
        || actual_fmt != meta.pixel_format
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame metadata does not match CVPixelBuffer properties",
        ));
    }
    Ok(())
}

/// Expected identity of the process that launched this helper.
#[must_use]
pub fn parent_identity() -> PeerIdentity {
    // SAFETY: getppid reads the kernel-maintained parent identity.
    let pid = unsafe { libc::getppid() } as u32;
    PeerIdentity {
        pid,
        euid: current_identity().euid,
    }
}

/// Kernel audit identity of this process.
#[must_use]
pub fn current_identity() -> PeerIdentity {
    // SAFETY: geteuid has no preconditions and does not mutate process state.
    let euid = unsafe { libc::geteuid() };
    PeerIdentity {
        pid: std::process::id(),
        euid,
    }
}

/// Generates a random 128-bit rendezvous nonce via `getentropy(2)`.
pub fn random_nonce() -> io::Result<[u8; 16]> {
    let mut nonce = [0u8; 16];
    // SAFETY: `nonce` is a valid writable 16-byte buffer (<= 256 bytes limit of `getentropy`).
    let rc = unsafe { libc::getentropy(nonce.as_mut_ptr().cast(), nonce.len()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(nonce)
}

/// One-shot per-child Mach rendezvous server bound in the caller's Aqua bootstrap namespace.
/// Dropping or completing [`Self::accept`] destroys the receive right and unregisters the name.
pub struct RendezvousServer {
    port: MachReceiveRight,
    nonce: [u8; 16],
}

impl RendezvousServer {
    /// Registers an ephemeral bootstrap service name and returns its one-shot rendezvous server.
    pub fn bind(service_name: &str) -> io::Result<Self> {
        if service_name.is_empty() || service_name.len() >= BOOTSTRAP_MAX_NAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "bootstrap service name length out of bounds",
            ));
        }
        let c_name = CString::new(service_name)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
        let nonce = random_nonce()?;
        let mut raw = MACH_PORT_NULL;
        // SAFETY: `bootstrap_port` is the process bootstrap send right provided by libSystem.
        let bp = unsafe { bootstrap_port };
        // SAFETY: `c_name` is NUL-terminated and `raw` is a valid writable out-parameter.
        let kr = unsafe { bootstrap_check_in(bp, c_name.as_ptr(), &raw mut raw) };
        if kr != KERN_SUCCESS || raw == MACH_PORT_NULL {
            return Err(io::Error::other(format!(
                "bootstrap_check_in failed ({kr:#x})"
            )));
        }
        Ok(Self {
            port: MachReceiveRight(raw),
            nonce,
        })
    }

    /// Returns the 128-bit rendezvous nonce to deliver privately to the spawned child (e.g. stdin).
    #[must_use]
    pub const fn nonce(&self) -> [u8; 16] {
        self.nonce
    }

    /// Waits up to `timeout` for a single authenticated handshake from `(peer_pid, peer_euid)`,
    /// replies with a private per-child frame port, and destroys the rendezvous service.
    pub fn accept(
        self,
        peer_pid: u32,
        peer_euid: u32,
        timeout: Duration,
    ) -> io::Result<ParentChannel> {
        let mut message = ReceivedMachMsg::receive(&self.port, timeout)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
        // SAFETY: HandshakeReqSend is repr(C) and contains only integers and byte arrays.
        let request =
            unsafe { message.read_payload::<HandshakeReqSend>(size_of::<HandshakeReqSend>()) }
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid handshake size")
                })?;
        let peer = PeerIdentity {
            pid: peer_pid,
            euid: peer_euid,
        };
        let authenticated = message
            .audit_trailer()
            .is_some_and(|t| verify_audit_peer(&t, peer));
        if request.header.id != MSG_ID_HANDSHAKE_REQ
            || !authenticated
            || request.nonce != self.nonce
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "handshake authentication failed",
            ));
        }
        let reply_port = message.detach_remote_send().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing handshake reply port")
        })?;
        let ack_tx = message.detach_single_send_port().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing handshake ACK port")
        })?;
        let frame_rx = MachReceiveRight::allocate()?;
        let frame_send = frame_rx.make_send_right()?;
        let mut reply = HandshakeReplySend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, true),
                size: size_of::<HandshakeReplySend>() as u32,
                remote_port: reply_port.raw(),
                local_port: 0,
                voucher_port: 0,
                id: MSG_ID_HANDSHAKE_REPLY,
            },
            body: MachMsgBody {
                descriptor_count: 1,
            },
            frame_port: MachMsgPortDescriptor {
                name: frame_send.raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_COPY_SEND,
                desc_type: MACH_MSG_PORT_DESCRIPTOR,
            },
        };
        // SAFETY: The initialized packet borrows COPY_SEND rights retained through this call.
        let result = unsafe {
            mach_msg(
                &raw mut reply.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<HandshakeReplySend>() as u32,
                0,
                0,
                timeout_ms(timeout),
                0,
            )
        };
        if result != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "handshake reply send failed ({result:#x})"
            )));
        }
        frame_rx.arm_no_senders(1)?;
        Ok(ParentChannel {
            frame_rx,
            ack_tx,
            peer_pid,
            peer_euid,
        })
    }
}

/// Parent side of an established private per-child Mach IOSurface/ACK channel.
pub struct ParentChannel {
    frame_rx: MachReceiveRight,
    ack_tx: MachSendRight,
    peer_pid: u32,
    peer_euid: u32,
}

impl ParentChannel {
    /// Creates an in-process pair for deterministic protocol/audit/error tests without bootstrap.
    #[cfg(test)]
    fn in_process_pair(peer_pid: u32, peer_euid: u32) -> io::Result<(Self, ChildChannel)> {
        let frame_rx = MachReceiveRight::allocate()?;
        let frame_tx = frame_rx.make_send_right()?;
        frame_rx.arm_no_senders(1)?;
        let ack_rx = MachReceiveRight::allocate()?;
        let ack_tx = ack_rx.make_send_right()?;
        ack_rx.arm_no_senders(1)?;
        Ok((
            Self {
                frame_rx,
                ack_tx,
                peer_pid,
                peer_euid,
            },
            ChildChannel {
                frame_tx,
                ack_rx,
                peer: current_identity(),
            },
        ))
    }

    /// Receives the next IOSurface frame, timeout, or peer exit (`MACH_NOTIFY_NO_SENDERS`).
    /// Rejects malformed, oversized, or wrong-PID/UID messages without leaking Mach rights.
    pub fn recv_frame(&self, timeout: Duration) -> io::Result<RecvFrameEvent> {
        let Some(mut message) = ReceivedMachMsg::receive(&self.frame_rx, timeout)? else {
            return Ok(RecvFrameEvent::Timeout);
        };
        if message.is_kernel_no_senders() {
            return Ok(RecvFrameEvent::PeerDisconnected);
        }
        // SAFETY: SurfaceFrameSend is repr(C) with only integer-valued wire fields.
        let frame =
            unsafe { message.read_payload::<SurfaceFrameSend>(size_of::<SurfaceFrameSend>()) }
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid frame size"))?;
        if frame.header.id != MSG_ID_SURFACE_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame message",
            ));
        }
        let peer = PeerIdentity {
            pid: self.peer_pid,
            euid: self.peer_euid,
        };
        if !message
            .audit_trailer()
            .is_some_and(|t| verify_audit_peer(&t, peer))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "frame sender audit mismatch",
            ));
        }
        let surface = message.detach_single_send_port().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid surface descriptor")
        })?;
        let pixel_buffer = lookup_surface_as_pixel_buffer(&surface)?;
        validate_frame_meta(frame.meta, &pixel_buffer)?;
        Ok(RecvFrameEvent::Frame {
            meta: frame.meta,
            pixel_buffer,
        })
    }

    /// Sends an explicit producer lease release ACK back to the child after final consumer use.
    pub fn send_lease_ack(
        &self,
        session_id: u64,
        lease_id: u64,
        timeout: Duration,
    ) -> io::Result<()> {
        let mut msg = LeaseAckSend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, false),
                size: size_of::<LeaseAckSend>() as u32,
                remote_port: self.ack_tx.raw(),
                local_port: MACH_PORT_NULL,
                voucher_port: MACH_PORT_NULL,
                id: MSG_ID_LEASE_ACK,
            },
            session_id,
            lease_id,
        };
        // SAFETY: `msg` is a valid simple Mach message targeting `ack_tx`.
        let kr = unsafe {
            mach_msg(
                &raw mut msg.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<LeaseAckSend>() as u32,
                0,
                MACH_PORT_NULL,
                timeout_ms(timeout),
                MACH_PORT_NULL,
            )
        };
        if kr == MACH_SEND_INVALID_DEST {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        if kr != KERN_SUCCESS {
            return Err(io::Error::other(format!("lease ack send failed ({kr:#x})")));
        }
        Ok(())
    }
}

fn lookup_surface_as_pixel_buffer(port: &MachSendRight) -> io::Result<CFRetained<CVPixelBuffer>> {
    // SAFETY: `port` is a valid Mach send right produced by `IOSurfaceCreateMachPort`.
    let surface = unsafe { IOSurfaceLookupFromMachPort(port.raw()) };
    if surface.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IOSurfaceLookupFromMachPort returned null",
        ));
    }
    let mut raw_pb = ptr::null_mut();
    // SAFETY: `surface` is a retained `IOSurfaceRef`; CoreVideo retains it inside the new buffer.
    let status = unsafe {
        CVPixelBufferCreateWithIOSurface(ptr::null(), surface, ptr::null(), &raw mut raw_pb)
    };
    // SAFETY: Release our temporary `IOSurfaceLookupFromMachPort` retain regardless of status.
    unsafe { CFRelease(surface) };
    if status != kCVReturnSuccess {
        return Err(io::Error::other(format!(
            "CVPixelBufferCreateWithIOSurface failed ({status})"
        )));
    }
    let non_null = NonNull::new(raw_pb)
        .ok_or_else(|| io::Error::other("CVPixelBufferCreateWithIOSurface returned null"))?;
    // SAFETY: `CVPixelBufferCreateWithIOSurface` transferred one owned retain in `raw_pb`.
    Ok(unsafe { CFRetained::from_raw(non_null) })
}

fn create_surface_mach_port(buffer: &CVPixelBuffer) -> io::Result<MachSendRight> {
    // SAFETY: `buffer` is a valid `CVPixelBuffer` reference.
    let surface = unsafe { CVPixelBufferGetIOSurface(buffer) };
    if surface.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "CVPixelBuffer is not IOSurface-backed",
        ));
    }
    // SAFETY: `surface` is a non-null `IOSurfaceRef` owned by `buffer`.
    let port = unsafe { IOSurfaceCreateMachPort(surface) };
    if port == MACH_PORT_NULL {
        return Err(io::Error::other("IOSurfaceCreateMachPort failed"));
    }
    Ok(MachSendRight(port))
}

/// Child side of an established private per-child Mach IOSurface/ACK channel.
pub struct ChildChannel {
    frame_tx: MachSendRight,
    ack_rx: MachReceiveRight,
    peer: PeerIdentity,
}

impl ChildChannel {
    /// Connects to parent's ephemeral bootstrap rendezvous using `nonce`, exchanges private ports,
    /// and discards the rendezvous port.
    pub fn connect(
        service_name: &str,
        nonce: [u8; 16],
        peer: PeerIdentity,
        timeout: Duration,
    ) -> io::Result<Self> {
        if service_name.is_empty() || service_name.len() >= BOOTSTRAP_MAX_NAME_LEN || peer.pid == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid video rendezvous",
            ));
        }
        let name = CString::new(service_name)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let mut raw = MACH_PORT_NULL;
        // SAFETY: libSystem owns the immutable bootstrap send-right global.
        let bootstrap = unsafe { bootstrap_port };
        // SAFETY: name is NUL terminated and raw is a writable result slot.
        let result = unsafe { bootstrap_look_up(bootstrap, name.as_ptr(), &raw mut raw) };
        if result != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "video rendezvous lookup failed ({result:#x})"
            )));
        }
        let server = MachSendRight(raw);
        let reply_rx = MachReceiveRight::allocate()?;
        let ack_rx = MachReceiveRight::allocate()?;
        let ack_send = ack_rx.make_send_right()?;
        let mut request = HandshakeReqSend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND, true),
                size: size_of::<HandshakeReqSend>() as u32,
                remote_port: server.raw(),
                local_port: reply_rx.raw(),
                voucher_port: 0,
                id: MSG_ID_HANDSHAKE_REQ,
            },
            body: MachMsgBody {
                descriptor_count: 1,
            },
            ack_port: MachMsgPortDescriptor {
                name: ack_send.raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_COPY_SEND,
                desc_type: MACH_MSG_PORT_DESCRIPTOR,
            },
            nonce,
        };
        // SAFETY: COPY_SEND borrows the send rights; MAKE_SEND borrows the live receive right.
        let result = unsafe {
            mach_msg(
                &raw mut request.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<HandshakeReqSend>() as u32,
                0,
                0,
                timeout_ms(timeout),
                0,
            )
        };
        if result != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "video handshake send failed ({result:#x})"
            )));
        }
        let mut message = ReceivedMachMsg::receive(&reply_rx, timeout)?
            .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
        // SAFETY: HandshakeReplySend is repr(C) with only integer-valued wire fields.
        let reply =
            unsafe { message.read_payload::<HandshakeReplySend>(size_of::<HandshakeReplySend>()) }
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid handshake reply")
                })?;
        if reply.header.id != MSG_ID_HANDSHAKE_REPLY
            || !message
                .audit_trailer()
                .is_some_and(|t| verify_audit_peer(&t, peer))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "handshake reply audit mismatch",
            ));
        }
        let frame_tx = message
            .detach_single_send_port()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing frame port"))?;
        ack_rx.arm_no_senders(1)?;
        Ok(Self {
            frame_tx,
            ack_rx,
            peer,
        })
    }
}

impl ChildChannel {
    /// Transfers `buffer`'s IOSurface Mach send right (`MACH_MSG_TYPE_COPY_SEND`) plus `meta` to
    /// the parent. On send failure the temporary send right is deallocated immediately.
    pub fn send_surface_frame(
        &self,
        meta: FrameMeta,
        buffer: &CVPixelBuffer,
        timeout: Duration,
    ) -> io::Result<()> {
        validate_frame_meta(meta, buffer)?;
        let surface_port = create_surface_mach_port(buffer)?;
        let mut msg = SurfaceFrameSend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, true),
                size: size_of::<SurfaceFrameSend>() as u32,
                remote_port: self.frame_tx.raw(),
                local_port: MACH_PORT_NULL,
                voucher_port: MACH_PORT_NULL,
                id: MSG_ID_SURFACE_FRAME,
            },
            body: MachMsgBody {
                descriptor_count: 1,
            },
            surface_port: MachMsgPortDescriptor {
                name: surface_port.raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_COPY_SEND,
                desc_type: MACH_MSG_PORT_DESCRIPTOR,
            },
            meta,
        };
        // SAFETY: `msg` is a valid complex Mach message; `COPY_SEND` borrows the retained IOSurface right through this call.
        let kr = unsafe {
            mach_msg(
                &raw mut msg.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<SurfaceFrameSend>() as u32,
                0,
                MACH_PORT_NULL,
                timeout_ms(timeout),
                MACH_PORT_NULL,
            )
        };
        if kr != KERN_SUCCESS {
            if kr == MACH_SEND_INVALID_DEST {
                return Err(io::Error::from(io::ErrorKind::BrokenPipe));
            }
            return Err(io::Error::other(format!("frame send failed ({kr:#x})")));
        }
        Ok(())
    }

    /// Waits for a lease release ACK, timeout, or parent exit (`MACH_NOTIFY_NO_SENDERS`).
    pub fn recv_lease_ack(&self, timeout: Duration) -> io::Result<RecvAckEvent> {
        let Some(message) = ReceivedMachMsg::receive(&self.ack_rx, timeout)? else {
            return Ok(RecvAckEvent::Timeout);
        };
        if message.is_kernel_no_senders() {
            return Ok(RecvAckEvent::PeerDisconnected);
        }
        // SAFETY: LeaseAckSend is repr(C) with only integer-valued wire fields.
        let ack = unsafe { message.read_payload::<LeaseAckSend>(size_of::<LeaseAckSend>()) }
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid ACK size"))?;
        if ack.header.id != MSG_ID_LEASE_ACK || ack.header.bits & MACH_MSGH_BITS_COMPLEX != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ACK message",
            ));
        }
        if !message
            .audit_trailer()
            .is_some_and(|t| verify_audit_peer(&t, self.peer))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "ACK sender audit mismatch",
            ));
        }
        if ack.session_id == 0 || ack.lease_id == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid ACK identifiers",
            ));
        }
        Ok(RecvAckEvent::Ack {
            session_id: ack.session_id,
            lease_id: ack.lease_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, Write as _};
    use std::process::{Command, Stdio};

    use objc2_core_foundation::{CFDictionary, CFType};
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
        CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
        CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
        kCVPixelBufferIOSurfacePropertiesKey, kCVPixelFormatType_32BGRA,
    };

    use super::*;
    use crate::macos::video::lease::FrameLeaseArena;

    fn send_fixture(header: &mut MachMsgHeader) {
        // SAFETY: Each caller supplies a fully initialized repr(C) packet of header.size bytes.
        let result = unsafe {
            mach_msg(
                header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                header.size,
                0,
                0,
                1000,
                0,
            )
        };
        assert_eq!(result, KERN_SUCCESS);
    }

    #[test]
    fn malformed_multi_descriptor_message_releases_every_right() {
        #[repr(C)]
        struct Packet {
            header: MachMsgHeader,
            body: MachMsgBody,
            ports: [MachMsgPortDescriptor; 2],
        }
        let identity = current_identity();
        let (parent, child) = ParentChannel::in_process_pair(identity.pid, identity.euid).unwrap();
        let receivers = [
            MachReceiveRight::allocate().unwrap(),
            MachReceiveRight::allocate().unwrap(),
        ];
        let mut ports = Vec::new();
        for receiver in &receivers {
            let right = receiver.make_send_right().unwrap();
            receiver.arm_no_senders(1).unwrap();
            ports.push(MachMsgPortDescriptor {
                name: right.into_raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_MOVE_SEND,
                desc_type: MACH_MSG_PORT_DESCRIPTOR,
            });
        }
        let mut packet = Packet {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, true),
                size: size_of::<Packet>() as u32,
                remote_port: child.frame_tx.raw(),
                local_port: 0,
                voucher_port: 0,
                id: MSG_ID_SURFACE_FRAME,
            },
            body: MachMsgBody {
                descriptor_count: 2,
            },
            ports: ports.try_into().ok().unwrap(),
        };
        send_fixture(&mut packet.header);
        assert!(parent.recv_frame(Duration::from_secs(1)).is_err());
        for receiver in &receivers {
            let notification = ReceivedMachMsg::receive(receiver, Duration::from_secs(1))
                .unwrap()
                .expect("all rejected message rights must be destroyed");
            assert!(notification.is_kernel_no_senders());
        }
    }

    #[test]
    fn acknowledgements_require_parent_identity_and_notifications_require_kernel_origin() {
        #[repr(C)]
        struct Notification {
            header: MachMsgHeader,
            ndr: [u8; 8],
            count: u32,
        }
        let identity = current_identity();
        let (parent, mut child) =
            ParentChannel::in_process_pair(identity.pid, identity.euid).unwrap();
        child.peer.pid = identity.pid.wrapping_add(1);
        parent.send_lease_ack(1, 1, Duration::from_secs(1)).unwrap();
        assert_eq!(
            child
                .recv_lease_ack(Duration::from_secs(1))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        child.peer = identity;
        for (port, is_frame) in [(child.frame_tx.raw(), true), (parent.ack_tx.raw(), false)] {
            let mut fake = Notification {
                header: MachMsgHeader {
                    bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, false),
                    size: size_of::<Notification>() as u32,
                    remote_port: port,
                    local_port: 0,
                    voucher_port: 0,
                    id: MACH_NOTIFY_NO_SENDERS,
                },
                ndr: [0; 8],
                count: 1,
            };
            send_fixture(&mut fake.header);
            let error = if is_frame {
                parent.recv_frame(Duration::from_secs(1)).err()
            } else {
                child.recv_lease_ack(Duration::from_secs(1)).err()
            };
            assert_eq!(error.unwrap().kind(), io::ErrorKind::InvalidData);
        }
    }

    fn make_iosurface_bgra_buffer(
        width: usize,
        height: usize,
        bgra: [u8; 4],
    ) -> CFRetained<CVPixelBuffer> {
        // SAFETY: Immutable CoreVideo key constant available on macOS 13.
        let key = unsafe { kCVPixelBufferIOSurfacePropertiesKey };
        let attrs = CFDictionary::from_slices(&[key], &[&*CFDictionary::<CFType, CFType>::empty()]);
        let mut raw = ptr::null_mut();
        // SAFETY: Output slot is writable and CoreVideo allocates IOSurface-backed BGRA storage.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                width,
                height,
                kCVPixelFormatType_32BGRA,
                Some(attrs.as_opaque()),
                NonNull::from(&mut raw),
            )
        };
        assert_eq!(status, kCVReturnSuccess);
        // SAFETY: `CVPixelBufferCreate` transferred one owned retain in `raw`.
        let pb = unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) };
        let flags = CVPixelBufferLockFlags::empty();
        // SAFETY: Exclusive CPU write lock before sharing.
        let lock_status = unsafe { CVPixelBufferLockBaseAddress(&pb, flags) };
        assert_eq!(lock_status, kCVReturnSuccess);
        let base = CVPixelBufferGetBaseAddress(&pb).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(&pb);
        for y in 0..height {
            for x in 0..width {
                // SAFETY: `y * stride + x * 4` lies within the locked BGRA pixel buffer.
                let dst = unsafe { base.add(y * stride + x * 4) };
                // SAFETY: `dst` points to 4 writable bytes inside the locked pixel buffer.
                unsafe { ptr::copy_nonoverlapping(bgra.as_ptr(), dst, 4) };
            }
        }
        // SAFETY: Matches the lock above before any cross-process transfer.
        let unlock_status = unsafe { CVPixelBufferUnlockBaseAddress(&pb, flags) };
        assert_eq!(unlock_status, kCVReturnSuccess);
        pb
    }

    fn read_first_pixel(pb: &CVPixelBuffer) -> [u8; 4] {
        let flags = CVPixelBufferLockFlags::ReadOnly;
        // SAFETY: Read-only CPU lock for test verification.
        let lock_status = unsafe { CVPixelBufferLockBaseAddress(pb, flags) };
        assert_eq!(lock_status, kCVReturnSuccess);
        let base = CVPixelBufferGetBaseAddress(pb).cast::<u8>();
        let mut out = [0u8; 4];
        // SAFETY: Buffer is at least 1x1 BGRA8 (4 bytes).
        unsafe { ptr::copy_nonoverlapping(base, out.as_mut_ptr(), 4) };
        // SAFETY: Matches the read-only lock above.
        let unlock_status = unsafe { CVPixelBufferUnlockBaseAddress(pb, flags) };
        assert_eq!(unlock_status, kCVReturnSuccess);
        out
    }

    #[repr(C)]
    struct OversizeMsg {
        header: MachMsgHeader,
        pad: [u8; 256],
    }

    fn send_oversize_msg(remote_port: u32) -> c_int {
        let mut big = OversizeMsg {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, false),
                size: size_of::<OversizeMsg>() as u32,
                remote_port,
                local_port: MACH_PORT_NULL,
                voucher_port: MACH_PORT_NULL,
                id: MSG_ID_SURFACE_FRAME,
            },
            pad: [0u8; 256],
        };
        // SAFETY: Valid oversized simple Mach message sent to verify `MACH_RCV_TOO_LARGE` rejection.
        unsafe {
            mach_msg(
                &raw mut big.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<OversizeMsg>() as u32,
                0,
                MACH_PORT_NULL,
                1000,
                MACH_PORT_NULL,
            )
        }
    }

    #[test]
    fn mach_ipc_protocol_audit_oversize_timeout_ack_and_peer_exit() {
        let pid = std::process::id();
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        let (parent, child) = ParentChannel::in_process_pair(pid, uid).unwrap();

        // 1. Timeout when queues are empty.
        assert!(matches!(
            parent.recv_frame(Duration::from_millis(20)).unwrap(),
            RecvFrameEvent::Timeout
        ));
        assert_eq!(
            child.recv_lease_ack(Duration::from_millis(20)).unwrap(),
            RecvAckEvent::Timeout
        );

        // 2. Lease ACK roundtrip over private Mach port.
        parent
            .send_lease_ack(7, 42, Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            child.recv_lease_ack(Duration::from_secs(1)).unwrap(),
            RecvAckEvent::Ack {
                session_id: 7,
                lease_id: 42
            }
        );

        // 3. Oversized message rejected cleanly (`MACH_RCV_TOO_LARGE`) without wedging queue.
        assert_eq!(send_oversize_msg(child.frame_tx.raw()), KERN_SUCCESS);
        assert_eq!(
            parent
                .recv_frame(Duration::from_secs(1))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );

        // 4. Malformed frame message (wrong ID / missing descriptor) rejected cleanly.
        let mut bad_ack = LeaseAckSend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, false),
                size: size_of::<LeaseAckSend>() as u32,
                remote_port: child.frame_tx.raw(),
                local_port: MACH_PORT_NULL,
                voucher_port: MACH_PORT_NULL,
                id: MSG_ID_LEASE_ACK,
            },
            session_id: 1,
            lease_id: 2,
        };
        // SAFETY: Valid simple Mach message sent to `frame_rx` to verify shape rejection.
        let kr = unsafe {
            mach_msg(
                &raw mut bad_ack.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<LeaseAckSend>() as u32,
                0,
                MACH_PORT_NULL,
                1000,
                MACH_PORT_NULL,
            )
        };
        assert_eq!(kr, KERN_SUCCESS);
        assert_eq!(
            parent
                .recv_frame(Duration::from_secs(1))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );

        // 5. Peer teardown delivers deterministic `PeerExited` via `MACH_NOTIFY_NO_SENDERS`.
        drop(child);
        assert!(matches!(
            parent.recv_frame(Duration::from_secs(1)).unwrap(),
            RecvFrameEvent::PeerDisconnected
        ));
    }

    #[test]
    fn mach_ipc_rejects_audit_pid_mismatch_without_leaking_port() {
        let pid = std::process::id();
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        let (bad_parent, bad_child) =
            ParentChannel::in_process_pair(pid.wrapping_add(1), uid).unwrap();
        let dummy_rx = MachReceiveRight::allocate().unwrap();
        let dummy_tx = dummy_rx.make_send_right().unwrap();
        dummy_rx.arm_no_senders(1).unwrap();
        let mut spoofed = SurfaceFrameSend {
            header: MachMsgHeader {
                bits: msgh_bits(MACH_MSG_TYPE_COPY_SEND, 0, true),
                size: size_of::<SurfaceFrameSend>() as u32,
                remote_port: bad_child.frame_tx.raw(),
                local_port: MACH_PORT_NULL,
                voucher_port: MACH_PORT_NULL,
                id: MSG_ID_SURFACE_FRAME,
            },
            body: MachMsgBody {
                descriptor_count: 1,
            },
            surface_port: MachMsgPortDescriptor {
                name: dummy_tx.into_raw(),
                pad1: 0,
                pad2: 0,
                disposition: MACH_MSG_TYPE_MOVE_SEND,
                desc_type: MACH_MSG_PORT_DESCRIPTOR,
            },
            meta: FrameMeta {
                session_id: 1,
                lease_id: 1,
                width: 8,
                height: 6,
                pixel_format: kCVPixelFormatType_32BGRA,
                position: 0.,
                reserved: 0,
            },
        };
        // SAFETY: Valid complex Mach message transferring `dummy_tx` (`MOVE_SEND`).
        let kr = unsafe {
            mach_msg(
                &raw mut spoofed.header,
                MACH_SEND_MSG | MACH_SEND_TIMEOUT,
                size_of::<SurfaceFrameSend>() as u32,
                0,
                MACH_PORT_NULL,
                1000,
                MACH_PORT_NULL,
            )
        };
        assert_eq!(kr, KERN_SUCCESS);
        assert_eq!(
            bad_parent
                .recv_frame(Duration::from_secs(1))
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        let notification = ReceivedMachMsg::receive(&dummy_rx, Duration::from_secs(1))
            .unwrap()
            .expect("kernel no-senders notification");
        assert!(notification.is_kernel_no_senders());
    }

    #[test]
    fn mach_ipc_iosurface_in_process_roundtrip() {
        let pid = std::process::id();
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        let (parent, child) = ParentChannel::in_process_pair(pid, uid).unwrap();
        let src = make_iosurface_bgra_buffer(8, 6, [0x11, 0x22, 0x33, 0xFF]);
        let meta = FrameMeta {
            session_id: 7,
            lease_id: 42,
            width: 8,
            height: 6,
            pixel_format: kCVPixelFormatType_32BGRA,
            position: 0.,
            reserved: 0,
        };
        child
            .send_surface_frame(meta, &src, Duration::from_secs(1))
            .unwrap();
        match parent.recv_frame(Duration::from_secs(1)).unwrap() {
            RecvFrameEvent::Frame {
                meta: got,
                pixel_buffer,
            } => {
                assert_eq!(got, meta);
                assert_eq!(
                    (
                        CVPixelBufferGetWidth(&pixel_buffer),
                        CVPixelBufferGetHeight(&pixel_buffer)
                    ),
                    (8, 6)
                );
                assert_eq!(read_first_pixel(&pixel_buffer), [0x11, 0x22, 0x33, 0xFF]);
            }
            _ => panic!("expected IOSurface frame"),
        }
    }

    fn encode_hex(bytes: &[u8; 16]) -> String {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(32);
        for b in bytes {
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    fn decode_hex(s: &str) -> Option<[u8; 16]> {
        if s.len() != 32 {
            return None;
        }
        let mut out = [0u8; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(out)
    }

    #[test]
    #[ignore = "spawned helper invoked by mach_rendezvous_self_spawn_child_roundtrip_and_exit"]
    fn mach_rendezvous_child_helper() {
        if std::env::var_os("ARKE_MACH_IPC_CHILD").is_none() {
            return;
        }
        let stdin = io::stdin();
        let mut lines = stdin.lock().lines();
        let service_name = lines.next().expect("service name").expect("read name");
        let nonce_hex = lines.next().expect("nonce").expect("read nonce");
        drop(lines);
        let nonce = decode_hex(nonce_hex.trim()).expect("valid hex nonce");

        // SAFETY: getppid reads the calling process parent identity.
        let parent_pid = unsafe { libc::getppid() };
        let channel = ChildChannel::connect(
            service_name.trim(),
            nonce,
            PeerIdentity {
                pid: parent_pid as u32,
                euid: current_identity().euid,
            },
            Duration::from_secs(5),
        )
        .unwrap();
        let mut arena = FrameLeaseArena::new();
        let pb = make_iosurface_bgra_buffer(16, 12, [0x44, 0x55, 0x66, 0xFF]);
        let send_ref = pb.clone();
        let lease_id = arena.try_acquire(9, pb).unwrap();
        let meta = FrameMeta {
            session_id: 9,
            lease_id,
            width: 16,
            height: 12,
            pixel_format: kCVPixelFormatType_32BGRA,
            position: 0.,
            reserved: 0,
        };
        channel
            .send_surface_frame(meta, &send_ref, Duration::from_secs(5))
            .unwrap();
        drop(send_ref);
        assert_eq!(arena.in_flight(), 1);

        let ack = channel.recv_lease_ack(Duration::from_secs(5)).unwrap();
        assert_eq!(
            ack,
            RecvAckEvent::Ack {
                session_id: 9,
                lease_id
            }
        );
        assert!(arena.release(9, lease_id));
        assert_eq!(arena.in_flight(), 0);
    }

    #[test]
    fn mach_rendezvous_self_spawn_child_roundtrip_and_exit() {
        let rand = random_nonce().unwrap();
        let tag = u64::from_le_bytes(rand[..8].try_into().unwrap());
        let service_name = format!("com.arkex.video.test.{}.{tag:016x}", std::process::id());
        let server = RendezvousServer::bind(&service_name).expect("bootstrap_check_in");
        let nonce = server.nonce();

        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args([
                "macos::video::mach_ipc::tests::mach_rendezvous_child_helper",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env("ARKE_MACH_IPC_CHILD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn child test");
        let child_pid = child.id();
        {
            let stdin = child.stdin.as_mut().unwrap();
            writeln!(stdin, "{service_name}").unwrap();
            writeln!(stdin, "{}", encode_hex(&nonce)).unwrap();
            stdin.flush().unwrap();
        }
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        let parent = server
            .accept(child_pid, uid, Duration::from_secs(5))
            .expect("accept child handshake");

        match parent.recv_frame(Duration::from_secs(5)).unwrap() {
            RecvFrameEvent::Frame { meta, pixel_buffer } => {
                assert_eq!((meta.session_id, meta.width, meta.height), (9, 16, 12));
                assert_eq!(read_first_pixel(&pixel_buffer), [0x44, 0x55, 0x66, 0xFF]);
                drop(pixel_buffer);
                parent
                    .send_lease_ack(meta.session_id, meta.lease_id, Duration::from_secs(5))
                    .unwrap();
            }
            _ => panic!("expected cross-process IOSurface frame"),
        }

        assert!(matches!(
            parent.recv_frame(Duration::from_secs(5)).unwrap(),
            RecvFrameEvent::PeerDisconnected
        ));
        let status = child.wait().unwrap();
        assert!(status.success(), "child helper failed: {status}");
    }
}
