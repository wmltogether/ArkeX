// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Native macOS system services: memory accounting, OS version, I/O priority, Low Power Mode,
//! and an async-signal-safe crash-log hook that preserves native `.ips` crash reports.

use std::ffi::{CStr, CString, c_int, c_void};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

use objc2::rc::autoreleasepool;
use objc2_foundation::NSProcessInfo;

const IOPOL_TYPE_DISK: c_int = 0;
const IOPOL_SCOPE_THREAD: c_int = 1;
const IOPOL_THROTTLE: c_int = 3;

/// Defer background index rebuilds when available physical memory falls below 256 MiB.
const BACKGROUND_MEMORY_FLOOR: usize = 256 << 20;

/// Returns the effective user ID of the current process.
pub fn current_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Plays the user's system alert sound without overriding system sound preferences.
pub fn beep() {
    objc2_app_kit::NSBeep();
}

unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn mach_host_self() -> libc::mach_port_t;
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn setiopolicy_np(iotype: c_int, scope: c_int, policy: c_int) -> c_int;
}

fn current_task_port() -> libc::mach_port_t {
    // SAFETY: `mach_task_self_` is initialized by libSystem before `main` and stays constant.
    unsafe { mach_task_self_ }
}

/// Owned Mach send right that is always released when dropped.
struct OwnedMachPort(libc::mach_port_t);

impl OwnedMachPort {
    fn host_self() -> Option<Self> {
        // SAFETY: `mach_host_self` takes no arguments and returns a new send right to the host port.
        let port = unsafe { mach_host_self() };
        (port != 0).then_some(Self(port))
    }

    const fn raw(&self) -> libc::mach_port_t {
        self.0
    }
}

impl Drop for OwnedMachPort {
    fn drop(&mut self) {
        if self.0 == 0 {
            return;
        }
        let task = current_task_port();
        // SAFETY: `self.0` is an owned send right acquired by `OwnedMachPort` and released once here.
        let _ = unsafe { mach_port_deallocate(task, self.0) };
    }
}

/// Installed physical RAM in bytes from `hw.memsize`, or `None` when unavailable.
fn total_memory_bytes() -> Option<u64> {
    sysctl_u64(c"hw.memsize")
}

fn sysctl_u64(name: &CStr) -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = size_of::<u64>();
    // SAFETY: `name` is NUL-terminated, `value` is writable storage of `len` bytes, and no new value is written.
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == size_of::<u64>() && value > 0).then_some(value)
}

fn page_size_bytes() -> Option<u64> {
    // SAFETY: `_SC_PAGESIZE` is a valid POSIX sysconf selector.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size).ok().filter(|&n| n > 0)
}

/// Computes available physical memory (free pages excluding speculative overlap, plus reclaimable
/// file-backed and purgeable pages), clamped to installed RAM when known.
fn available_bytes_from_vm_stats(
    stats: &libc::vm_statistics64,
    page_size: u64,
    total_ram: Option<u64>,
) -> Option<usize> {
    if page_size == 0 {
        return None;
    }
    // XNU accounts speculative pages in both `free_count` and `external_page_count`.
    let free_only = u64::from(stats.free_count).saturating_sub(u64::from(stats.speculative_count));
    let reclaimable_pages = free_only
        .saturating_add(u64::from(stats.external_page_count))
        .saturating_add(u64::from(stats.purgeable_count));
    let mut bytes = reclaimable_pages.saturating_mul(page_size);
    if let Some(total) = total_ram {
        bytes = bytes.min(total);
    }
    (bytes > 0).then(|| usize::try_from(bytes).unwrap_or(usize::MAX))
}

/// Physical memory currently available without swapping (free + file-backed cache + purgeable),
/// in bytes. Returns `None` when Darwin VM statistics cannot be read.
pub fn available_memory() -> Option<usize> {
    let host = OwnedMachPort::host_self()?;
    let page_size = page_size_bytes()?;
    // SAFETY: `vm_statistics64` is a plain C struct of integer counters; zeroing is valid.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `host` is a live host port right, `stats` has capacity for `HOST_VM_INFO64_COUNT`
    // natural_t words, and `count` is a valid in/out length pointer.
    let kr = unsafe {
        libc::host_statistics64(
            host.raw(),
            libc::HOST_VM_INFO64,
            (&raw mut stats).cast(),
            &raw mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    available_bytes_from_vm_stats(&stats, page_size, total_memory_bytes())
}

/// Total and used physical memory in bytes. Used memory follows neofetch's macOS accounting:
/// app pages (`vm.page_pageable_internal_count` less purgeable pages), wired pages, and pages
/// occupied by the compressor.
pub fn memory_usage() -> Option<(u64, u64)> {
    let total = total_memory_bytes()?;
    let page_size = page_size_bytes()?;
    let host = OwnedMachPort::host_self()?;
    // SAFETY: `vm_statistics64` is a plain C struct of integer counters; zeroing is valid.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `host` is a live host port right, `stats` has capacity for `HOST_VM_INFO64_COUNT`
    // natural_t words, and `count` is a valid in/out length pointer.
    let kr = unsafe {
        libc::host_statistics64(
            host.raw(),
            libc::HOST_VM_INFO64,
            (&raw mut stats).cast(),
            &raw mut count,
        )
    };
    if kr != libc::KERN_SUCCESS {
        return None;
    }
    let internal = sysctl_u64(c"vm.page_pageable_internal_count")
        .unwrap_or_else(|| u64::from(stats.internal_page_count));
    let purgeable =
        sysctl_u64(c"vm.page_purgeable_count").unwrap_or_else(|| u64::from(stats.purgeable_count));
    let app = internal.saturating_sub(purgeable);
    let used_pages = app
        .saturating_add(u64::from(stats.wire_count))
        .saturating_add(u64::from(stats.compressor_page_count));
    let used = used_pages.saturating_mul(page_size).min(total);
    Some((used, total))
}

/// Current process memory use as `(peak_working_set, working_set, peak_commit, commit)` in bytes,
/// from `proc_pid_rusage(RUSAGE_INFO_V4)` and `getrusage(RUSAGE_SELF)`.
pub fn memory_use() -> Option<(u64, u64, u64, u64)> {
    // SAFETY: `rusage_info_v4` contains only integer/UUID counters; zeroing is valid.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: `getpid` is always safe and returns this process's PID.
    let pid = unsafe { libc::getpid() };
    // SAFETY: `info` matches `RUSAGE_INFO_V4` layout and is writable for the call.
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) } != 0 {
        return None;
    }
    // SAFETY: `rusage` is a plain C struct; zeroing is valid.
    let mut rusage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `RUSAGE_SELF` writes into the valid local `rusage`.
    let max_rss = if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut rusage) } == 0 {
        // On Darwin, `ru_maxrss` is reported in bytes.
        u64::try_from(rusage.ru_maxrss).unwrap_or(0)
    } else {
        0
    };
    let working_set = info.ri_resident_size;
    let peak_working_set = max_rss.max(working_set);
    let commit = info.ri_phys_footprint;
    let peak_commit = info.ri_lifetime_max_phys_footprint.max(commit);
    Some((peak_working_set, working_set, peak_commit, commit))
}

/// Current process resource counts: open file descriptors (`PROC_PIDLISTFDS`) and live threads
/// (`PROC_PIDTASKINFO.pti_threadnum`). GDI/USER counters are Windows-only.
pub fn resource_counts() -> crate::types::ResourceCounts {
    // SAFETY: `getpid` is always safe and returns this process's PID.
    let pid = unsafe { libc::getpid() };
    // Calling `proc_pidinfo(PROC_PIDLISTFDS)` with a null buffer returns the kernel table's
    // high-water capacity (including empty slots), not the live FD count. Allocate a buffer of
    // that size and read the actual populated `proc_fdinfo` entries to get the true open count.
    let handles = (|| -> Option<u32> {
        let entry_size = size_of::<libc::proc_fdinfo>();
        // SAFETY: Null buffer queries the required buffer size without writing to memory.
        let required =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        if required <= 0 {
            return None;
        }
        let cap_entries = usize::try_from(required)
            .ok()?
            .div_ceil(entry_size)
            .saturating_add(16);
        let cap_bytes = cap_entries.checked_mul(entry_size)?;
        let cap_len = c_int::try_from(cap_bytes).ok()?;
        let mut buf: Vec<std::mem::MaybeUninit<libc::proc_fdinfo>> =
            vec![std::mem::MaybeUninit::uninit(); cap_entries];
        // SAFETY: `buf` is writable for `cap_len` bytes and aligned to `proc_fdinfo`.
        let filled = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                buf.as_mut_ptr().cast(),
                cap_len,
            )
        };
        let filled = usize::try_from(filled).ok()?;
        u32::try_from(filled / entry_size).ok()
    })();

    // SAFETY: `proc_taskinfo` is a plain C struct of integer counters; zeroing is valid.
    let mut task_info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let task_size = c_int::try_from(size_of::<libc::proc_taskinfo>()).unwrap_or(0);
    // SAFETY: `task_info` matches `PROC_PIDTASKINFO` layout and `task_size` is its exact byte size.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut task_info).cast(),
            task_size,
        )
    };
    let threads = (written == task_size)
        .then(|| u32::try_from(task_info.pti_threadnum).ok())
        .flatten();

    crate::types::ResourceCounts {
        handles,
        gdi: None,
        user: None,
        threads,
    }
}

/// Operating system version description for problem reports (e.g. `macOS Version 15.4 (Build ...)`).
pub fn os_version() -> String {
    autoreleasepool(|_| {
        let info = NSProcessInfo::processInfo();
        let detail = info.operatingSystemVersionString().to_string();
        let detail = detail.trim();
        if detail.is_empty() {
            "macOS".to_owned()
        } else {
            format!("macOS {detail}")
        }
    })
}

/// Lowers this thread's disk I/O priority to `IOPOL_THROTTLE` so background index walks do not
/// starve interactive filesystem requests.
pub fn lower_io_priority() {
    // SAFETY: Setting thread-scoped disk I/O throttling affects only the calling thread.
    let _ = unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE) };
}

/// Whether background index work may run now: macOS Low Power Mode is off and available memory
/// is above [`BACKGROUND_MEMORY_FLOOR`].
pub fn background_work_ok() -> bool {
    let low_power = autoreleasepool(|_| NSProcessInfo::processInfo().isLowPowerModeEnabled());
    if low_power {
        return false;
    }
    available_memory().is_none_or(|free| free >= BACKGROUND_MEMORY_FLOOR)
}

// ─── Crash hook

/// What the crash hook calls with `(signal, address, module_with_offset)`.
static CRASH_HANDLER: OnceLock<fn(u32, usize, &str)> = OnceLock::new();
static TRIGGER_WRITE: AtomicI32 = AtomicI32::new(-1);
static ACK_READ: AtomicI32 = AtomicI32::new(-1);
static CRASHING: AtomicBool = AtomicBool::new(false);

const CRASH_SIGNALS: [c_int; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
];
static OLD_HANDLER: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
static OLD_FLAGS: [AtomicI32; 5] = [const { AtomicI32::new(0) }; 5];
static OLD_MASK: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

/// Wait bound for the watcher thread so a deadlocked crash report never hangs process termination.
const CRASH_WAIT_MS: c_int = 3000;

/// Installs an async-signal-safe crash hook that notifies `handler` from a dedicated watcher
/// thread before restoring the prior signal disposition so macOS still writes its native `.ips`
/// crash report.
pub fn on_crash(handler: fn(u32, usize, &str)) {
    if CRASH_HANDLER.set(handler).is_err() {
        return;
    }
    let Some(trigger) = cloexec_pipe() else {
        return;
    };
    let Some(ack) = cloexec_pipe() else {
        close_fd(trigger[0]);
        close_fd(trigger[1]);
        return;
    };
    let (trigger_read, ack_write) = (trigger[0], ack[1]);
    let started = std::thread::Builder::new()
        .name("crash-watch".into())
        .spawn(move || watch_crashes(trigger_read, ack_write, handler));
    if let Err(err) = started {
        log::warn!("no macOS crash hook: {err}");
        close_fd(trigger[0]);
        close_fd(trigger[1]);
        close_fd(ack[0]);
        close_fd(ack[1]);
        return;
    }
    TRIGGER_WRITE.store(trigger[1], Ordering::Release);
    ACK_READ.store(ack[0], Ordering::Release);
    for (at, signal) in CRASH_SIGNALS.iter().enumerate() {
        install_crash_signal(at, *signal);
    }
}

fn cloexec_pipe() -> Option<[c_int; 2]> {
    let mut ends = [-1; 2];
    // SAFETY: `ends` is a two-int array as `pipe` expects.
    if unsafe { libc::pipe(ends.as_mut_ptr()) } != 0 {
        log::warn!("no macOS crash hook: {}", io::Error::last_os_error());
        return None;
    }
    for fd in ends {
        // SAFETY: `fd` is a newly created open pipe descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            log::warn!("no macOS crash hook: {}", io::Error::last_os_error());
            close_fd(ends[0]);
            close_fd(ends[1]);
            return None;
        }
    }
    Some(ends)
}

fn close_fd(fd: c_int) {
    if fd >= 0 {
        // SAFETY: `fd` is an owned descriptor not closed elsewhere.
        let _ = unsafe { libc::close(fd) };
    }
}

fn install_crash_signal(at: usize, signal: c_int) {
    let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_signal;
    // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler as *const () as usize;
    action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
    // SAFETY: `action.sa_mask` is valid out storage.
    unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
    // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
    let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: `action` and `old` are valid and `on_signal` matches `SA_SIGINFO`.
    if unsafe { libc::sigaction(signal, &raw const action, &raw mut old) } != 0 {
        log::warn!(
            "cannot take signal {signal}: {}",
            io::Error::last_os_error()
        );
        return;
    }
    OLD_HANDLER[at].store(old.sa_sigaction, Ordering::Release);
    OLD_FLAGS[at].store(old.sa_flags, Ordering::Release);
    OLD_MASK[at].store(old.sa_mask, Ordering::Release);
}

/// Whether `(signal, info)` is a synchronous hardware fault with a non-null faulting address whose
/// instruction will re-execute when `on_signal` returns. On Darwin, `raise()` and `kill()` pass
/// `si_addr == NULL` even with non-zero `si_code`, so any null-address signal (as well as
/// `SIGABRT`) must be explicitly re-raised after restoring the prior disposition.
fn reexecutes_on_return(signal: c_int, info: *mut libc::siginfo_t) -> bool {
    if !matches!(
        signal,
        libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGFPE
    ) {
        return false;
    }
    // SAFETY: Kernel passes a valid `siginfo_t` pointer or null.
    let Some(info) = (unsafe { info.as_ref() }) else {
        return false;
    };
    !info.si_addr.is_null()
}

/// Async-signal-safe crash handler: uses only atomics, `write`, `poll`, `sigaction`,
/// `pthread_sigmask`, and `raise`.
extern "C" fn on_signal(signal: c_int, info: *mut libc::siginfo_t, _context: *mut c_void) {
    // SAFETY: `__error` returns the calling thread's errno slot.
    let errno_at = unsafe { libc::__error() };
    // SAFETY: `errno_at` is valid for this thread's lifetime.
    let errno = unsafe { *errno_at };
    if CRASHING.swap(true, Ordering::AcqRel) {
        wait_for_ack();
    } else {
        let words = [usize::try_from(signal).unwrap_or(0), fault_address(info)];
        tell_watcher(&words);
        wait_for_ack();
    }
    restore_signal(signal);
    let reexecutes = reexecutes_on_return(signal, info);
    // SAFETY: Restore the interrupted thread's errno before re-raising or returning.
    unsafe { *errno_at = errno };
    if !reexecutes {
        // Unblock `signal` so `raise` delivers immediately to the restored disposition (either
        // terminating with the signal under `SIG_DFL` or invoking a prior custom handler with its
        // restored `sa_mask` and `sa_flags`).
        unblock_signal(signal);
        // SAFETY: `raise` is async-signal-safe and `signal` was restored and unblocked above.
        unsafe { libc::raise(signal) };
        // If a chained handler (such as Rust's stack-overflow handler on SIGSEGV/SIGBUS) reset
        // the disposition to `SIG_DFL` and returned expecting a hardware trap to re-execute,
        // re-raise once more so software-delivered fatal signals still terminate with `signal`.
        // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
        let mut after: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: Inspecting the current disposition is async-signal-safe.
        if unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut after) } == 0
            && after.sa_sigaction == libc::SIG_DFL
        {
            unblock_signal(signal);
            // SAFETY: `raise` is async-signal-safe and `signal` is now `SIG_DFL` and unblocked.
            unsafe { libc::raise(signal) };
        }
    }
}

fn unblock_signal(signal: c_int) {
    let mut unblock: libc::sigset_t = 0;
    // SAFETY: `unblock` is valid local storage for a signal set.
    unsafe { libc::sigemptyset(&raw mut unblock) };
    // SAFETY: `unblock` is initialized and `signal` is a valid signal number.
    unsafe { libc::sigaddset(&raw mut unblock, signal) };
    // SAFETY: `pthread_sigmask` is async-signal-safe and `unblock` is live.
    unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const unblock, std::ptr::null_mut()) };
}

fn fault_address(info: *mut libc::siginfo_t) -> usize {
    // SAFETY: Kernel passes a valid `siginfo_t` pointer or null.
    let Some(info) = (unsafe { info.as_ref() }) else {
        return 0;
    };
    info.si_addr.addr()
}

fn tell_watcher(words: &[usize; 2]) {
    let fd = TRIGGER_WRITE.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    // SAFETY: `words` lives across the call and its byte length fits in an atomic pipe write.
    unsafe { libc::write(fd, words.as_ptr().cast(), size_of_val(words)) };
}

fn wait_for_ack() {
    let fd = ACK_READ.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll` is valid for one `pollfd`.
    unsafe { libc::poll(&raw mut poll, 1, CRASH_WAIT_MS) };
}

fn restore_signal(signal: c_int) {
    let Some(at) = CRASH_SIGNALS.iter().position(|s| *s == signal) else {
        return;
    };
    // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = OLD_HANDLER[at].load(Ordering::Acquire);
    action.sa_flags = OLD_FLAGS[at].load(Ordering::Acquire);
    action.sa_mask = OLD_MASK[at].load(Ordering::Acquire);
    // SAFETY: Restores the complete previously installed disposition (handler, flags and mask).
    unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) };
}

fn watch_crashes(trigger_read: c_int, ack_write: c_int, handler: fn(u32, usize, &str)) {
    loop {
        let mut words = [0usize; 2];
        // SAFETY: `words` is writable for `size_of_val(&words)` bytes.
        let read =
            unsafe { libc::read(trigger_read, words.as_mut_ptr().cast(), size_of_val(&words)) };
        if read < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if usize::try_from(read) != Ok(size_of_val(&words)) {
            return;
        }
        let [signal, address] = words;
        handler(
            u32::try_from(signal).unwrap_or(0),
            address,
            &module_at(address),
        );
        let byte = 1u8;
        // SAFETY: Writes one byte from a live stack variable.
        unsafe { libc::write(ack_write, (&raw const byte).cast(), 1) };
    }
}

/// Resolves the loaded Mach-O image containing `address` as `path+0xOFFSET`, or `?` when unknown.
fn module_at(address: usize) -> String {
    if address == 0 {
        return "?".into();
    }
    // SAFETY: `Dl_info` is a plain C struct; zeroing is valid.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: `dladdr` inspects the dynamic loader tables without dereferencing `address`.
    let found = unsafe { libc::dladdr(address as *const c_void, &raw mut info) };
    if found == 0 || info.dli_fname.is_null() {
        return "?".into();
    }
    // SAFETY: `dli_fname` is a NUL-terminated path kept alive by the loaded image.
    let name = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
    format!("{name}+0x{:X}", address.wrapping_sub(info.dli_fbase.addr()))
}

/// Returns whether creating a new file or folder in `folder` is refused by POSIX permissions.
/// Call on a background thread.
pub fn refuses_new(folder: &Path) -> Option<io::Error> {
    let c_path = CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c_path` is NUL-terminated.
    let rc = unsafe { libc::access(c_path.as_ptr(), libc::W_OK | libc::X_OK) };
    if rc == 0 {
        return None;
    }
    let err = io::Error::last_os_error();
    matches!(
        err.raw_os_error(),
        Some(libc::EACCES | libc::EROFS | libc::EPERM)
    )
    .then_some(err)
}

/// Returns whether the user's `~/.Trash` contains any visible items. Call on a background thread.
pub fn trash_holds_any() -> bool {
    let Some(home) = crate::paths::home_dir() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(home.join(".Trash")) else {
        return false;
    };
    for entry in entries.flatten() {
        if entry.file_name() != ".DS_Store" {
            return true;
        }
    }
    false
}

/// Lists available upright normal-width weights for `family` using CoreText, as `(css_weight, style_name)`
/// sorted ascending by weight. Safe to call on a background thread.
pub fn font_weights(family: &str) -> Vec<(u16, String)> {
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};
    use std::collections::BTreeMap;

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        static kCTFontFamilyNameAttribute: &'static CFString;
        static kCTFontStyleNameAttribute: &'static CFString;
        static kCTFontTraitsAttribute: &'static CFString;
        static kCTFontWeightTrait: &'static CFString;
        static kCTFontSymbolicTrait: &'static CFString;
        fn CTFontDescriptorCreateWithAttributes(
            attributes: &CFDictionary<CFString, CFType>,
        ) -> *const CFType;
        fn CTFontDescriptorCreateMatchingFontDescriptors(
            descriptor: &CFType,
            mandatory_attributes: *const c_void,
        ) -> *const CFArray<CFType>;
        fn CTFontDescriptorCopyAttribute(
            descriptor: &CFType,
            attribute: &CFString,
        ) -> *const CFType;
    }

    const ITALIC: u32 = 1 << 0;
    const EXPANDED: u32 = 1 << 5;
    const CONDENSED: u32 = 1 << 6;

    if family.is_empty() {
        return Vec::new();
    }
    let family_cf = CFString::from_str(family);
    // SAFETY: CoreText attribute keys are immutable framework constants.
    let attrs = CFDictionary::<CFString, CFType>::from_slices(
        &[unsafe { kCTFontFamilyNameAttribute }],
        &[family_cf.as_ref()],
    );
    // SAFETY: `attrs` is a valid CFDictionary; Create rule transfers ownership to `CFRetained`.
    let query_ptr = unsafe { CTFontDescriptorCreateWithAttributes(&attrs) }.cast_mut();
    let Some(query_ptr) = std::ptr::NonNull::new(query_ptr) else {
        return Vec::new();
    };
    // SAFETY: Non-null return from a Create-rule CoreText API.
    let query: CFRetained<CFType> = unsafe { CFRetained::from_raw(query_ptr) };
    // SAFETY: `query` is a valid CTFontDescriptor; Create rule transfers ownership.
    let Some(matches_ptr) = std::ptr::NonNull::new(
        unsafe { CTFontDescriptorCreateMatchingFontDescriptors(&query, std::ptr::null()) }
            .cast_mut(),
    ) else {
        return Vec::new();
    };
    // SAFETY: Non-null return from a Create-rule CoreText API.
    let matches: CFRetained<CFArray<CFType>> = unsafe { CFRetained::from_raw(matches_ptr) };

    let mut by_weight: BTreeMap<u16, String> = BTreeMap::new();
    for ix in 0..matches.len() {
        let Some(desc) = matches.get(ix) else {
            continue;
        };
        // SAFETY: `desc` is a valid CTFontDescriptor; Copy rule transfers ownership.
        let traits_ptr = unsafe { CTFontDescriptorCopyAttribute(&desc, kCTFontTraitsAttribute) };
        let Some(traits_ptr) = std::ptr::NonNull::new(traits_ptr.cast_mut()) else {
            continue;
        };
        // SAFETY: Non-null return from a Copy-rule CoreText API.
        let traits_type: CFRetained<CFType> = unsafe { CFRetained::from_raw(traits_ptr) };
        let Ok(traits) = traits_type.downcast::<CFDictionary>() else {
            continue;
        };
        // SAFETY: CoreText traits dictionaries use CFString keys and CFType values.
        let traits: &CFDictionary<CFString, CFType> = unsafe { traits.cast_unchecked() };
        // SAFETY: CoreText dictionary keys are immutable CFString framework constants.
        let symbolic = traits
            .get(unsafe { kCTFontSymbolicTrait })
            .and_then(|v| v.downcast::<CFNumber>().ok())
            .and_then(|n| n.as_i64())
            .map_or(0u32, |v| v as u32);
        if symbolic & (ITALIC | EXPANDED | CONDENSED) != 0 {
            continue;
        }
        // SAFETY: CoreText dictionary keys are immutable CFString framework constants.
        let Some(weight_f) = traits
            .get(unsafe { kCTFontWeightTrait })
            .and_then(|v| v.downcast::<CFNumber>().ok())
            .and_then(|n| n.as_f64())
        else {
            continue;
        };
        let css = coretext_weight_to_css(weight_f);
        // SAFETY: `desc` is a valid CTFontDescriptor; Copy rule transfers ownership.
        let style_ptr = unsafe { CTFontDescriptorCopyAttribute(&desc, kCTFontStyleNameAttribute) };
        let style_name = std::ptr::NonNull::new(style_ptr.cast_mut())
            // SAFETY: Non-null return from a Copy-rule CoreText API.
            .map(|ptr| unsafe { CFRetained::<CFType>::from_raw(ptr) })
            .and_then(|v| v.downcast::<CFString>().ok())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| css.to_string());
        by_weight.entry(css).or_insert(style_name);
    }
    by_weight.into_iter().collect()
}

/// Maps CoreText's `kCTFontWeightTrait` (`-1.0..=1.0`) to the nearest standard CSS weight
/// (`100..=900`).
fn coretext_weight_to_css(weight: f64) -> u16 {
    const STOPS: [(f64, u16); 9] = [
        (-0.80, 100),
        (-0.60, 200),
        (-0.40, 300),
        (0.00, 400),
        (0.23, 500),
        (0.30, 600),
        (0.40, 700),
        (0.56, 800),
        (0.62, 900),
    ];
    STOPS
        .iter()
        .min_by(|(a, _), (b, _)| (weight - a).abs().total_cmp(&(weight - b).abs()))
        .map_or(400, |(_, css)| *css)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn mach_port_get_refs(
            task: libc::mach_port_t,
            name: libc::mach_port_t,
            right: u32,
            refs: *mut u32,
        ) -> libc::kern_return_t;
    }

    const MACH_PORT_RIGHT_SEND: u32 = 0;

    #[test]
    fn available_bytes_excludes_speculative_overlap_and_clamps_to_total_ram() {
        // SAFETY: plain integer counters; zeroing is valid.
        let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        assert_eq!(available_bytes_from_vm_stats(&stats, 16_384, None), None);

        stats.free_count = 100;
        stats.speculative_count = 40;
        stats.external_page_count = 500;
        stats.purgeable_count = 60;
        assert_eq!(
            available_bytes_from_vm_stats(&stats, 16_384, Some(1 << 30)),
            Some(620 * 16_384)
        );
        assert_eq!(
            available_bytes_from_vm_stats(&stats, 16_384, Some(100 * 16_384)),
            Some(100 * 16_384)
        );
        stats.free_count = 10;
        stats.speculative_count = 25;
        assert_eq!(
            available_bytes_from_vm_stats(&stats, 4096, None),
            Some((500 + 60) * 4096)
        );
    }

    #[test]
    fn available_memory_reads_positive_bounded_value_without_leaking_mach_send_rights() {
        let total = total_memory_bytes().expect("hw.memsize available on macOS");
        let probe = OwnedMachPort::host_self().expect("host port available");
        let task = current_task_port();
        let mut refs_before: u32 = 0;
        // SAFETY: `probe.raw()` is a live send right and `refs_before` is valid out storage.
        let kr_before = unsafe {
            mach_port_get_refs(
                task,
                probe.raw(),
                MACH_PORT_RIGHT_SEND,
                &raw mut refs_before,
            )
        };
        assert_eq!(kr_before, libc::KERN_SUCCESS);

        for _ in 0..256 {
            let avail = available_memory().expect("Darwin VM stats readable");
            assert!(avail > 0);
            assert!(avail as u64 <= total, "available {avail} > total {total}");
        }

        let mut refs_after: u32 = 0;
        // SAFETY: `probe.raw()` is still live and `refs_after` is valid out storage.
        let kr_after = unsafe {
            mach_port_get_refs(task, probe.raw(), MACH_PORT_RIGHT_SEND, &raw mut refs_after)
        };
        assert_eq!(kr_after, libc::KERN_SUCCESS);
        // Under `cargo test`, a sibling thread may initialize Foundation once (adding 1 ref),
        // whereas leaking a send right per call would grow refs by 256.
        assert!(
            refs_after <= refs_before + 4,
            "available_memory leaked Mach host send rights: before={refs_before}, after={refs_after}"
        );
    }

    #[test]
    fn memory_use_os_version_and_io_priority_work_on_macos() {
        let (peak_ws, ws, peak_commit, commit) =
            memory_use().expect("proc_pid_rusage readable on macOS");
        assert!(ws > 0);
        assert!(peak_ws >= ws);
        assert!(commit > 0);
        assert!(peak_commit >= commit);

        let version = os_version();
        assert!(version.starts_with("macOS "), "{version}");
        assert!(version.chars().any(|c| c.is_ascii_digit()), "{version}");

        let own = module_at(memory_use as *const () as usize);
        assert!(own.contains("+0x"), "{own}");
        assert_eq!(module_at(0), "?");

        // Runs on a worker thread so this test thread's default I/O policy stays untouched.
        std::thread::spawn(lower_io_priority).join().unwrap();

        let weights = font_weights("Helvetica");
        assert!(
            weights.iter().any(|(w, _)| *w == 400) && weights.iter().any(|(w, _)| *w == 700),
            "expected Helvetica weights, got {weights:?}"
        );
        let dir = tempfile::tempdir().unwrap();
        assert!(refuses_new(dir.path()).is_none());
    }

    fn wait_bounded(mut child: std::process::Child, label: &str) -> std::process::ExitStatus {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{label} child did not terminate within 10s"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn install_prior_mask_handler() {
        extern "C" fn prior_handler(signal: c_int, _info: *mut libc::siginfo_t, _ctx: *mut c_void) {
            // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
            let mut restored: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: Reading current disposition is async-signal-safe.
            let rc = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut restored) };
            let mut current_mask: libc::sigset_t = 0;
            // SAFETY: Reading thread signal mask is async-signal-safe.
            unsafe {
                libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &raw mut current_mask)
            };
            // SAFETY: `sigismember` inspects local signal sets.
            let has_usr1_sa =
                unsafe { libc::sigismember(&raw const restored.sa_mask, libc::SIGUSR1) } == 1;
            // SAFETY: `sigismember` inspects local signal sets.
            let has_usr2_sa =
                unsafe { libc::sigismember(&raw const restored.sa_mask, libc::SIGUSR2) } == 1;
            // SAFETY: `sigismember` inspects local signal sets.
            let blocked_usr1 =
                unsafe { libc::sigismember(&raw const current_mask, libc::SIGUSR1) } == 1;
            // SAFETY: `sigismember` inspects local signal sets.
            let blocked_usr2 =
                unsafe { libc::sigismember(&raw const current_mask, libc::SIGUSR2) } == 1;
            let code = if rc == 0 && has_usr1_sa && has_usr2_sa && blocked_usr1 && blocked_usr2 {
                42
            } else {
                99
            };
            // SAFETY: `_exit` is async-signal-safe.
            unsafe { libc::_exit(code) };
        }

        // SAFETY: `sigaction` is a plain C struct; zeroing is valid.
        let mut prior: libc::sigaction = unsafe { std::mem::zeroed() };
        prior.sa_sigaction = prior_handler as *const () as usize;
        prior.sa_flags = libc::SA_SIGINFO;
        // SAFETY: Initializes local `sa_mask`.
        unsafe { libc::sigemptyset(&raw mut prior.sa_mask) };
        // SAFETY: Adds `SIGUSR1` to local `sa_mask`.
        unsafe { libc::sigaddset(&raw mut prior.sa_mask, libc::SIGUSR1) };
        // SAFETY: Adds `SIGUSR2` to local `sa_mask`.
        unsafe { libc::sigaddset(&raw mut prior.sa_mask, libc::SIGUSR2) };
        // SAFETY: Installs prior `SA_SIGINFO` handler before `on_crash`.
        let rc = unsafe { libc::sigaction(libc::SIGSEGV, &raw const prior, std::ptr::null_mut()) };
        assert_eq!(rc, 0);
    }

    fn run_crash_probe_child(case: &str) -> ! {
        static OUT: OnceLock<String> = OnceLock::new();
        let out = std::env::var("ARKEX_TEST_MACOS_CRASH_OUT").unwrap();
        let _ = OUT.set(out);

        if case == "prior-mask" {
            install_prior_mask_handler();
        }

        on_crash(|signal, address, module| {
            if let Some(out) = OUT.get() {
                let _ = std::fs::write(out, format!("{signal}:{address:#x}:{module}"));
            }
        });

        match case {
            "raise-sigabrt" => {
                // SAFETY: Disposable child verifies fatal SIGABRT delivery.
                unsafe { libc::raise(libc::SIGABRT) };
            }
            "raise-sigsegv" | "prior-mask" => {
                // SAFETY: Disposable child verifies user-delivered SIGSEGV forwarding.
                unsafe { libc::raise(libc::SIGSEGV) };
            }
            "raise-sigbus" => {
                // SAFETY: Disposable child verifies user-delivered SIGBUS forwarding.
                unsafe { libc::raise(libc::SIGBUS) };
            }
            "hw-sigsegv" => {
                // SAFETY: Anonymous PROT_NONE page yields a deterministic hardware fault.
                let page = unsafe {
                    libc::mmap(
                        std::ptr::null_mut(),
                        4096,
                        libc::PROT_NONE,
                        libc::MAP_PRIVATE | libc::MAP_ANON,
                        -1,
                        0,
                    )
                };
                assert_ne!(page, libc::MAP_FAILED);
                let addr = page.addr();
                let _ = std::fs::write(
                    format!("{}.expected", OUT.get().unwrap()),
                    format!("{addr:#x}"),
                );
                // SAFETY: Intentional read from PROT_NONE page in disposable child process.
                let _ = unsafe { std::ptr::read_volatile(page.cast::<u8>()) };
            }
            other => panic!("unexpected crash test case: {other}"),
        }
        std::process::exit(77);
    }

    #[test]
    fn crash_hook_preserves_fatal_termination_hardware_faults_and_prior_signal_mask() {
        use std::os::unix::process::ExitStatusExt as _;

        if let Ok(case) = std::env::var("ARKEX_TEST_MACOS_CRASH_CASE") {
            run_crash_probe_child(&case);
        }

        let dir = tempfile::tempdir().unwrap();
        let test_name = "macos::system::tests::crash_hook_preserves_fatal_termination_hardware_faults_and_prior_signal_mask";

        for (case, expected_sigs) in [
            ("raise-sigabrt", &[libc::SIGABRT][..]),
            ("raise-sigsegv", &[libc::SIGSEGV][..]),
            ("raise-sigbus", &[libc::SIGBUS][..]),
            // On Apple Silicon macOS, reading a PROT_NONE page delivers SIGBUS; x86_64 may deliver SIGSEGV.
            ("hw-sigsegv", &[libc::SIGBUS, libc::SIGSEGV][..]),
        ] {
            let out = dir.path().join(format!("{case}.txt"));
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test_name])
                .env("ARKEX_TEST_MACOS_CRASH_CASE", case)
                .env("ARKEX_TEST_MACOS_CRASH_OUT", &out)
                .spawn()
                .unwrap();
            let status = wait_bounded(child, case);
            let got_sig = status.signal().unwrap_or_else(|| {
                panic!(
                    "{case}: expected fatal signal in {expected_sigs:?}, got exit={:?}, signal=None",
                    status.code()
                )
            });
            assert!(
                expected_sigs.contains(&got_sig),
                "{case}: expected signal in {expected_sigs:?}, got {got_sig}"
            );
            let recorded = std::fs::read_to_string(&out).expect("crash hook wrote report");
            assert!(
                recorded.starts_with(&format!("{got_sig}:")),
                "{case}: {recorded}"
            );
            if case == "hw-sigsegv" {
                let expected_addr =
                    std::fs::read_to_string(format!("{}.expected", out.display())).unwrap();
                assert!(
                    recorded.contains(&format!(":{expected_addr}:")),
                    "hardware fault should record faulting address {expected_addr}, got {recorded}"
                );
            }
        }

        let out = dir.path().join("prior-mask.txt");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test_name])
            .env("ARKEX_TEST_MACOS_CRASH_CASE", "prior-mask")
            .env("ARKEX_TEST_MACOS_CRASH_OUT", &out)
            .spawn()
            .unwrap();
        let status = wait_bounded(child, "prior-mask");
        assert_eq!(
            status.code(),
            Some(42),
            "prior handler with nonempty sa_mask must be restored intact (exit={:?}, signal={:?})",
            status.code(),
            status.signal()
        );
        let recorded = std::fs::read_to_string(&out).expect("crash hook ran before prior handler");
        assert!(
            recorded.starts_with(&format!("{}:", libc::SIGSEGV)),
            "{recorded}"
        );
    }

    #[test]
    fn resource_counts_reports_open_fds_and_threads() {
        let before = resource_counts();
        let before_fds = before.handles.expect("open FD count should be reported");
        let threads = before.threads.expect("thread count should be reported");
        assert!(before_fds > 0, "process must have open FDs: {before:?}");
        assert!(
            threads >= 1,
            "process must have at least one thread: {before:?}"
        );
        let file = tempfile::tempfile().expect("create temp file");
        let after = resource_counts();
        let after_fds = after.handles.expect("open FD count after open");
        assert!(
            after_fds > before_fds,
            "opening a file should raise open FD count: before={before:?}, after={after:?}"
        );
        drop(file);
    }
}
