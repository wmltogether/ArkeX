// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Per-user indexing LaunchAgent registration through macOS 13's ServiceManagement API.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSError, NSString};

use crate::error::PlatformError;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const PLIST_NAME: &str = "com.arkex.app.indexd.plist";
// Compare the framework's domain text instead of linking its exported symbol, whose SDK
// availability starts at macOS 15.
const APP_SERVICE_ERROR_DOMAIN: &str = "SMAppServiceErrorDomain";
// SMErrors.h: registerAndReturnError: reports this when the user has not approved the service.
const LAUNCH_DENIED_BY_USER: isize = 11;
const UNREGISTER_TIMEOUT: Duration = Duration::from_secs(30);

/// The user's registration and approval of the indexing LaunchAgent, independent of its process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchServiceStatus {
    /// The service has not been registered, or was unregistered.
    NotRegistered,
    /// Registered and eligible to run; this does not imply its process is currently running.
    Enabled,
    /// Registered, but the user must allow it in System Settings before it can run.
    RequiresApproval,
    /// ServiceManagement could not find the bundled service.
    NotFound,
}

impl SearchServiceStatus {
    fn from_raw(value: isize) -> Result<Self, PlatformError> {
        match value {
            0 => Ok(Self::NotRegistered),
            1 => Ok(Self::Enabled),
            2 => Ok(Self::RequiresApproval),
            3 => Ok(Self::NotFound),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unrecognized SMAppService status: {value}"),
            )
            .into()),
        }
    }
}

trait Registration {
    fn status(&self) -> Result<SearchServiceStatus, PlatformError>;
    fn register(&self) -> Result<(), PlatformError>;
    fn unregister(&self, mutation: ServiceMutation) -> Result<(), PlatformError>;
}

struct AppService(Retained<AnyObject>);

struct ServiceMutation {
    pending: Arc<AtomicBool>,
    release_on_drop: bool,
}

impl ServiceMutation {
    fn begin(pending: &Arc<AtomicBool>) -> Result<Self, PlatformError> {
        if pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the indexing agent's previous change has not finished",
            )
            .into());
        }
        Ok(Self {
            pending: Arc::clone(pending),
            release_on_drop: true,
        })
    }

    fn defer_until_completion(mut self) -> Arc<AtomicBool> {
        self.release_on_drop = false;
        Arc::clone(&self.pending)
    }
}

impl Drop for ServiceMutation {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.pending.store(false, Ordering::Release);
        }
    }
}

// Dropping a callback cannot prove the native operation ended. Only an actual completion may
// release the operation, including after its caller stopped waiting.
struct UnregistrationCompletion {
    pending: Arc<AtomicBool>,
    send: flume::Sender<Result<(), PlatformError>>,
}

impl UnregistrationCompletion {
    fn new(mutation: ServiceMutation, send: flume::Sender<Result<(), PlatformError>>) -> Self {
        Self {
            pending: mutation.defer_until_completion(),
            send,
        }
    }

    fn finish(&self, result: Result<(), PlatformError>) {
        self.pending.store(false, Ordering::Release);
        let _ = self.send.try_send(result);
    }
}

fn pending_mutation() -> &'static Arc<AtomicBool> {
    static PENDING: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    PENDING.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

fn app_service_class() -> Result<&'static AnyClass, PlatformError> {
    AnyClass::get(c"SMAppService").ok_or(PlatformError::Unsupported)
}

impl AppService {
    fn new() -> Result<Self, PlatformError> {
        let class = app_service_class()?;
        let name = NSString::from_str(PLIST_NAME);
        // SAFETY: SMAppService.h declares this nonnull factory with an NSString argument on
        // macOS 13. The linked framework owns the class, and objc2 retains its returned object.
        let service = unsafe { msg_send![class, agentServiceWithPlistName: &*name] };
        Ok(Self(service))
    }
}

fn service_error(error: &NSError) -> PlatformError {
    io::Error::other(format!(
        "{} ({}): {}",
        error.domain(),
        error.code(),
        error.localizedDescription()
    ))
    .into()
}

fn is_approval_error(error: &NSError) -> bool {
    error.code() == LAUNCH_DENIED_BY_USER && error.domain().to_string() == APP_SERVICE_ERROR_DOMAIN
}

fn wait_for_unregistration(
    receive: &flume::Receiver<Result<(), PlatformError>>,
    timeout: Duration,
) -> Result<(), PlatformError> {
    match receive.recv_timeout(timeout) {
        Ok(result) => result,
        Err(flume::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "ServiceManagement did not finish unregistering the indexing agent",
        )
        .into()),
        Err(flume::RecvTimeoutError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "ServiceManagement dropped the indexing agent's unregister completion",
        )
        .into()),
    }
}

impl Registration for AppService {
    fn status(&self) -> Result<SearchServiceStatus, PlatformError> {
        // SAFETY: self.0 is an SMAppService; its macOS 13 status property returns NSInteger.
        let value: isize = unsafe { msg_send![&*self.0, status] };
        SearchServiceStatus::from_raw(value)
    }

    fn register(&self) -> Result<(), PlatformError> {
        // SAFETY: SMAppService.h declares BOOL registerAndReturnError:(NSError **). objc2's
        // error out-parameter conversion retains the NSError only when the method returns NO.
        let result: Result<(), Retained<NSError>> =
            unsafe { msg_send![&*self.0, registerAndReturnError: _] };
        match result {
            Ok(()) => Ok(()),
            Err(error)
                if is_approval_error(&error)
                    && self.status()? == SearchServiceStatus::RequiresApproval =>
            {
                Ok(())
            }
            Err(error) => Err(service_error(&error)),
        }
    }

    fn unregister(&self, mutation: ServiceMutation) -> Result<(), PlatformError> {
        let (send, receive) = flume::bounded(1);
        let completion = UnregistrationCompletion::new(mutation, send);
        let done = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: SMAppService keeps a non-null NSError alive during its completion.
            let error = unsafe { error.as_ref() };
            let result = error.map_or(Ok(()), |error| Err(service_error(error)));
            completion.finish(result);
        });
        // SAFETY: SMAppService.h declares this macOS 13 method with a copied completion block
        // receiving NSError*. Its completion runs on libdispatch's default target queue, after
        // the process has stopped and re-registration is safe; it needs no caller run loop.
        let _: () = unsafe { msg_send![&*self.0, unregisterWithCompletionHandler: &*done] };
        wait_for_unregistration(&receive, UNREGISTER_TIMEOUT)
    }
}

/// Queries ServiceManagement without registering, launching or removing anything.
/// Call on a background thread; the status can change independently in System Settings.
pub fn search_service_status() -> Result<SearchServiceStatus, PlatformError> {
    autoreleasepool(|_| AppService::new()?.status())
}

fn set_enabled(
    service: &impl Registration,
    enabled: bool,
    pending: &Arc<AtomicBool>,
) -> Result<SearchServiceStatus, PlatformError> {
    let mutation = ServiceMutation::begin(pending)?;
    let before = service.status()?;
    match (enabled, before) {
        (true, SearchServiceStatus::NotRegistered | SearchServiceStatus::NotFound) => {
            service.register()?;
        }
        (false, SearchServiceStatus::Enabled | SearchServiceStatus::RequiresApproval) => {
            service.unregister(mutation)?;
            return service.status();
        }
        _ => return Ok(before),
    }
    service.status()
}

/// Registers or unregisters the bundled per-user LaunchAgent after an explicit user action.
/// Call on a background thread. Registration can require approval. Unregistering waits at most
/// 30 seconds for process termination. A timed-out native operation still blocks further changes
/// with WouldBlock until its completion arrives; queries remain available.
pub fn set_search_service_enabled(enabled: bool) -> Result<SearchServiceStatus, PlatformError> {
    autoreleasepool(|_| set_enabled(&AppService::new()?, enabled, pending_mutation()))
}

/// Opens the Login Items panel after the user asks to review the agent's approval.
pub fn open_login_items_settings() -> Result<(), PlatformError> {
    autoreleasepool(|_| {
        let class = app_service_class()?;
        // SAFETY: SMAppService.h declares this no-argument class method returning void on
        // macOS 13. It opens System Settings and does not register or approve any service.
        let _: () = unsafe { msg_send![class, openSystemSettingsLoginItems] };
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::Path;
    use std::process::Command;

    use super::*;

    #[test]
    fn macos_search_management_api_is_available_without_registering_a_service() {
        let class = app_service_class().unwrap();
        for selector in [
            objc2::sel!(agentServiceWithPlistName:),
            objc2::sel!(openSystemSettingsLoginItems),
        ] {
            assert!(class.class_method(selector).is_some());
        }
        for selector in [
            objc2::sel!(status),
            objc2::sel!(registerAndReturnError:),
            objc2::sel!(unregisterWithCompletionHandler:),
        ] {
            assert!(class.instance_method(selector).is_some());
        }
    }

    #[test]
    fn macos_search_approval_error_checks_its_domain_and_code() {
        for (domain, code, expected) in [
            (APP_SERVICE_ERROR_DOMAIN, LAUNCH_DENIED_BY_USER, true),
            ("UnrelatedDomain", LAUNCH_DENIED_BY_USER, false),
            (APP_SERVICE_ERROR_DOMAIN, 3, false),
        ] {
            // SAFETY: No userInfo dictionary is supplied; the owned domain has the required type.
            let error = unsafe {
                NSError::errorWithDomain_code_userInfo(&NSString::from_str(domain), code, None)
            };
            assert_eq!(is_approval_error(&error), expected, "{domain} ({code})");
        }
    }

    #[test]
    fn macos_search_unregister_wait_propagates_completion_error_and_missing_results() {
        let (send, receive) = flume::bounded(1);
        send.send(Ok(())).unwrap();
        assert!(wait_for_unregistration(&receive, Duration::ZERO).is_ok());
        send.send(Err(io::Error::other("unregister failed").into()))
            .unwrap();
        assert_eq!(
            wait_for_unregistration(&receive, Duration::ZERO)
                .unwrap_err()
                .to_string(),
            "unregister failed"
        );
        assert!(matches!(
            wait_for_unregistration(&receive, Duration::ZERO),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::TimedOut
        ));
        drop(send);
        assert!(matches!(
            wait_for_unregistration(&receive, Duration::ZERO),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe
        ));
    }

    struct FakeRegistration {
        status: Cell<SearchServiceStatus>,
        registered: SearchServiceStatus,
        calls: RefCell<Vec<&'static str>>,
        fail_register: bool,
        fail_unregister: bool,
    }

    impl FakeRegistration {
        fn new(status: SearchServiceStatus) -> Self {
            Self {
                status: Cell::new(status),
                registered: SearchServiceStatus::Enabled,
                calls: RefCell::new(Vec::new()),
                fail_register: false,
                fail_unregister: false,
            }
        }
    }

    impl Registration for FakeRegistration {
        fn status(&self) -> Result<SearchServiceStatus, PlatformError> {
            self.calls.borrow_mut().push("status");
            Ok(self.status.get())
        }

        fn register(&self) -> Result<(), PlatformError> {
            self.calls.borrow_mut().push("register");
            if self.fail_register {
                return Err(io::Error::other("registration refused").into());
            }
            self.status.set(self.registered);
            Ok(())
        }

        fn unregister(&self, _mutation: ServiceMutation) -> Result<(), PlatformError> {
            self.calls.borrow_mut().push("unregister");
            if self.fail_unregister {
                return Err(io::Error::other("unregistration refused").into());
            }
            self.status.set(SearchServiceStatus::NotRegistered);
            Ok(())
        }
    }

    struct DelayedUnregistration {
        service: FakeRegistration,
        completion: RefCell<Option<UnregistrationCompletion>>,
    }

    impl DelayedUnregistration {
        fn new() -> Self {
            Self {
                service: FakeRegistration::new(SearchServiceStatus::Enabled),
                completion: RefCell::new(None),
            }
        }
    }

    impl Registration for DelayedUnregistration {
        fn status(&self) -> Result<SearchServiceStatus, PlatformError> {
            self.service.status()
        }

        fn register(&self) -> Result<(), PlatformError> {
            self.service.register()
        }

        fn unregister(&self, mutation: ServiceMutation) -> Result<(), PlatformError> {
            let (send, receive) = flume::bounded(1);
            let previous = self
                .completion
                .replace(Some(UnregistrationCompletion::new(mutation, send)));
            assert!(previous.is_none());
            self.service.status.set(SearchServiceStatus::NotRegistered);
            wait_for_unregistration(&receive, Duration::ZERO)
        }
    }

    #[test]
    fn macos_search_timed_out_unregister_blocks_retry_until_actual_completion() {
        let pending = Arc::new(AtomicBool::new(false));
        let service = DelayedUnregistration::new();
        assert!(matches!(
            set_enabled(&service, false, &pending),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::TimedOut
        ));
        assert_eq!(
            service.status().unwrap(),
            SearchServiceStatus::NotRegistered
        );
        for enabled in [false, true] {
            assert!(matches!(
                set_enabled(&service, enabled, &pending),
                Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock
            ));
        }
        service
            .completion
            .borrow_mut()
            .take()
            .unwrap()
            .finish(Ok(()));
        assert_eq!(
            set_enabled(&service, true, &pending).unwrap(),
            SearchServiceStatus::Enabled
        );
    }

    #[test]
    fn macos_search_unregister_error_completion_releases_only_its_own_operation() {
        let pending = Arc::new(AtomicBool::new(false));
        let (send, receive) = flume::bounded(1);
        let mutation = ServiceMutation::begin(&pending).unwrap();
        let completion = UnregistrationCompletion::new(mutation, send);
        completion.finish(Err(io::Error::other("native unregister refused").into()));
        assert_eq!(
            wait_for_unregistration(&receive, Duration::ZERO)
                .unwrap_err()
                .to_string(),
            "native unregister refused"
        );
        let next = ServiceMutation::begin(&pending).unwrap();
        drop(completion);
        assert!(ServiceMutation::begin(&pending).is_err());
        drop(next);
        assert!(ServiceMutation::begin(&pending).is_ok());
    }

    #[test]
    fn macos_search_discarded_unregister_callback_keeps_unknown_native_work_busy() {
        let pending = Arc::new(AtomicBool::new(false));
        let mutation = ServiceMutation::begin(&pending).unwrap();
        drop(mutation);
        let mutation = ServiceMutation::begin(&pending).unwrap();
        let (send, receive) = flume::bounded(1);
        let completion = UnregistrationCompletion::new(mutation, send);
        drop(completion);
        assert!(matches!(
            wait_for_unregistration(&receive, Duration::ZERO),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe
        ));
        assert!(matches!(
            ServiceMutation::begin(&pending),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn macos_search_registration_preserves_every_sdk_status() {
        for (raw, expected) in [
            (0, SearchServiceStatus::NotRegistered),
            (1, SearchServiceStatus::Enabled),
            (2, SearchServiceStatus::RequiresApproval),
            (3, SearchServiceStatus::NotFound),
        ] {
            assert_eq!(SearchServiceStatus::from_raw(raw).unwrap(), expected);
        }
        assert!(matches!(
            SearchServiceStatus::from_raw(4),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::InvalidData
        ));
    }

    #[test]
    fn macos_search_registration_switch_is_idempotent_for_actual_status() {
        let pending = Arc::new(AtomicBool::new(false));
        for (enabled, before) in [
            (true, SearchServiceStatus::Enabled),
            (true, SearchServiceStatus::RequiresApproval),
            (false, SearchServiceStatus::NotRegistered),
            (false, SearchServiceStatus::NotFound),
        ] {
            let service = FakeRegistration::new(before);
            assert_eq!(set_enabled(&service, enabled, &pending).unwrap(), before);
            assert_eq!(*service.calls.borrow(), ["status"]);
        }
    }

    #[test]
    fn macos_search_registration_starts_and_stops_after_user_opt_in() {
        let pending = Arc::new(AtomicBool::new(false));
        let service = FakeRegistration::new(SearchServiceStatus::NotRegistered);
        assert_eq!(
            set_enabled(&service, true, &pending).unwrap(),
            SearchServiceStatus::Enabled
        );
        assert_eq!(
            set_enabled(&service, false, &pending).unwrap(),
            SearchServiceStatus::NotRegistered
        );
        assert_eq!(
            *service.calls.borrow(),
            [
                "status",
                "register",
                "status",
                "status",
                "unregister",
                "status"
            ]
        );
    }

    #[test]
    fn macos_search_registration_reports_pending_approval_and_removes_it() {
        let pending = Arc::new(AtomicBool::new(false));
        let service = FakeRegistration {
            registered: SearchServiceStatus::RequiresApproval,
            ..FakeRegistration::new(SearchServiceStatus::NotRegistered)
        };
        assert_eq!(
            set_enabled(&service, true, &pending).unwrap(),
            SearchServiceStatus::RequiresApproval
        );
        assert_eq!(*service.calls.borrow(), ["status", "register", "status"]);
        service.calls.borrow_mut().clear();
        assert_eq!(
            set_enabled(&service, false, &pending).unwrap(),
            SearchServiceStatus::NotRegistered
        );
        assert_eq!(*service.calls.borrow(), ["status", "unregister", "status"]);
    }

    #[test]
    fn macos_search_registration_propagates_failed_changes() {
        let pending = Arc::new(AtomicBool::new(false));
        for (enabled, before, expected) in [
            (true, SearchServiceStatus::NotFound, "registration refused"),
            (
                false,
                SearchServiceStatus::Enabled,
                "unregistration refused",
            ),
        ] {
            let service = FakeRegistration {
                fail_register: enabled,
                fail_unregister: !enabled,
                ..FakeRegistration::new(before)
            };
            assert_eq!(
                set_enabled(&service, enabled, &pending)
                    .unwrap_err()
                    .to_string(),
                expected
            );
            assert_eq!(service.status.get(), before);
        }
    }

    #[test]
    fn macos_search_launch_agent_uses_only_the_containing_app_and_user_session() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../script/macos")
            .join(PLIST_NAME);
        let output = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "--"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let plist: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(plist["Label"], "com.arkex.app.indexd");
        assert_eq!(plist["BundleProgram"], "Contents/MacOS/arkex");
        assert_eq!(
            plist["ProgramArguments"],
            serde_json::json!(["arkex", "--indexd", "run"])
        );
        assert_eq!(plist["RunAtLoad"], true);
        assert_eq!(plist["KeepAlive"]["SuccessfulExit"], false);
        for root_key in ["UserName", "GroupName", "RootDirectory"] {
            assert!(plist.get(root_key).is_none());
        }
    }
}
