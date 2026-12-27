// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Search service lifecycle at the application/platform boundary.

use std::io;

pub(crate) const fn supported() -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "macos"))
}

#[cfg(not(target_os = "macos"))]
pub(crate) const fn journal_ready(_info: &Info) -> Option<bool> {
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    NotRegistered,
    Enabled,
    #[cfg(any(target_os = "macos", test))]
    RequiresApproval,
    #[cfg(any(target_os = "macos", test))]
    NotFound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Version {
    #[cfg(any(target_os = "macos", test))]
    Bundled,
    #[cfg(any(not(target_os = "macos"), test))]
    Copied(Option<String>),
}

impl Version {
    pub(crate) const fn is_bundled(&self) -> bool {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Bundled => true,
            #[cfg(any(not(target_os = "macos"), test))]
            Self::Copied(_) => false,
        }
    }

    pub(crate) fn check_copied<R>(
        &self,
        check: impl FnOnce(Option<&str>) -> Option<R>,
    ) -> Option<R> {
        match self {
            #[cfg(any(target_os = "macos", test))]
            Self::Bundled => {
                let _ = check;
                None
            }
            #[cfg(any(not(target_os = "macos"), test))]
            Self::Copied(version) => check(version.as_deref()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Info {
    pub(crate) state: State,
    pub(crate) version: Version,
}

impl Info {
    pub(crate) fn registered(&self) -> bool {
        self.state == State::Enabled || requires_approval(Some(self.state))
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn requires_approval(state: Option<State>) -> bool {
    state == Some(State::RequiresApproval)
}

#[cfg(not(any(target_os = "macos", test)))]
pub(crate) const fn requires_approval(_state: Option<State>) -> bool {
    false
}

#[derive(Clone, Copy)]
enum Operation {
    Probe,
    Setup,
}

/// Registration state and the currently authoritative asynchronous operation.
#[derive(Default)]
pub(crate) struct Registration {
    info: Option<Info>,
    error: Option<String>,
    generation: u64,
    pending: Option<Operation>,
    #[cfg(target_os = "macos")]
    journal_ready: Option<bool>,
}

impl Registration {
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg_attr(
        not(any(target_os = "macos", test)),
        expect(
            clippy::unused_self,
            reason = "inspects bundled registration state on macOS"
        )
    )]
    pub(crate) fn update_action(&self) -> Action {
        #[cfg(any(target_os = "macos", test))]
        if self
            .info
            .as_ref()
            .is_some_and(|info| info.version.is_bundled())
        {
            return Action::Restart;
        }
        Action::SetEnabled(true)
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn journal_enabled(&self, enabled: bool) -> bool {
        enabled
            && !self.busy()
            && self
                .info
                .as_ref()
                .is_some_and(|info| info.state == State::Enabled && info.version.is_bundled())
    }

    #[cfg_attr(
        not(target_os = "macos"),
        expect(clippy::unused_self, reason = "resets macOS journal readiness state")
    )]
    pub(crate) fn reset_journal(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.journal_ready = None;
        }
    }

    #[cfg_attr(
        not(target_os = "macos"),
        expect(
            clippy::unused_self,
            reason = "tracks macOS journal readiness transitions"
        )
    )]
    pub(crate) fn observe_journal(&mut self, enabled: bool, ready: Option<bool>) -> bool {
        #[cfg(target_os = "macos")]
        {
            if !self.journal_enabled(enabled) {
                self.reset_journal();
                return false;
            }
            ready.is_some_and(|ready| self.journal_ready.replace(ready) == Some(false) && ready)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (enabled, ready);
            false
        }
    }

    #[cfg_attr(
        not(target_os = "macos"),
        expect(
            clippy::unused_self,
            reason = "tracks macOS journal readiness on refresh"
        )
    )]
    pub(crate) fn observe_refresh_journal(
        &mut self,
        enabled: bool,
        ready: Option<bool>,
        status: arke_core::index_service::IndexStatus,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            let _ = status;
            self.observe_journal(enabled, ready)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = enabled;
            ready == Some(true)
                && !status.live
                && status.count.is_some()
                && status.scanning.is_none()
        }
    }

    #[cfg(target_os = "macos")]
    fn monitor_journal(&mut self) {
        // A superseded startup probe cannot prove that source selection received a ready journal.
        self.journal_ready.get_or_insert(false);
    }

    pub(crate) fn info(&self) -> Option<&Info> {
        self.info.as_ref()
    }

    pub(crate) fn registered(&self) -> Option<bool> {
        self.info.as_ref().map(Info::registered)
    }

    pub(crate) fn busy(&self) -> bool {
        matches!(self.pending, Some(Operation::Setup))
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    fn begin(&mut self, operation: Operation) -> Option<u64> {
        if self.busy() {
            return None;
        }
        self.generation += 1;
        self.pending = Some(operation);
        Some(self.generation)
    }

    pub(crate) fn begin_probe(&mut self) -> Option<u64> {
        self.begin(Operation::Probe)
    }

    pub(crate) fn begin_setup(&mut self) -> Option<u64> {
        let generation = self.begin(Operation::Setup)?;
        self.error = None;
        Some(generation)
    }

    pub(crate) fn complete(&mut self, generation: u64, result: io::Result<Info>) -> bool {
        self.complete_observed(generation, result, None)
    }

    pub(crate) fn complete_observed(
        &mut self,
        generation: u64,
        result: io::Result<Info>,
        observed_after_failure: Option<Info>,
    ) -> bool {
        if generation != self.generation || self.pending.is_none() {
            return false;
        }
        self.pending = None;
        match result {
            Ok(info) => {
                self.info = Some(info);
                self.error = None;
            }
            Err(err) => {
                if let Some(info) = observed_after_failure {
                    self.info = Some(info);
                }
                self.error = Some(err.to_string());
            }
        }
        true
    }

    /// Whether the accepted user action changed the journal source the index should use.
    pub(crate) fn complete_action(
        &mut self,
        generation: u64,
        action: Action,
        result: io::Result<Info>,
        observed_after_failure: Option<Info>,
    ) -> Option<bool> {
        let explicit_change = result.as_ref().is_ok_and(|info| match action {
            Action::SetEnabled(_) => !info.version.is_bundled(),
            #[cfg(any(target_os = "macos", test))]
            Action::Restart => info.state == State::Enabled,
            Action::OpenSettings => false,
        });
        let before = self.info.clone();
        if !self.complete_observed(generation, result, observed_after_failure) {
            return None;
        }
        Some(explicit_change || before != self.info)
    }
}

/// Owns the background journal-readiness monitor when the platform uses a bundled search daemon.
#[derive(Default)]
pub(crate) struct JournalMonitor {
    #[cfg(target_os = "macos")]
    task: Option<gpui::Task<()>>,
}

impl JournalMonitor {
    #[cfg_attr(
        not(target_os = "macos"),
        expect(clippy::unused_self, reason = "cancels macOS journal readiness task")
    )]
    pub(crate) fn stop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            self.task = None;
        }
    }

    #[cfg_attr(
        not(target_os = "macos"),
        expect(
            clippy::unused_self,
            reason = "synchronizes macOS journal readiness monitor"
        )
    )]
    pub(crate) fn sync<T: 'static>(
        &mut self,
        registration: &mut Registration,
        enabled: bool,
        local_roots: bool,
        cx: &mut gpui::Context<T>,
        state: fn(&mut T) -> (&mut Registration, bool),
        on_ready: fn(&mut T, &mut gpui::Context<T>),
    ) {
        #[cfg(target_os = "macos")]
        {
            self.stop();
            if !local_roots || !registration.journal_enabled(enabled) {
                registration.reset_journal();
                return;
            }
            self.watch_events(registration, watch_journal_ready(), cx, state, on_ready);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (registration, enabled, local_roots, cx, state, on_ready);
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn watch_events<T: 'static>(
        &mut self,
        registration: &mut Registration,
        events: flume::Receiver<bool>,
        cx: &mut gpui::Context<T>,
        state: fn(&mut T) -> (&mut Registration, bool),
        on_ready: fn(&mut T, &mut gpui::Context<T>),
    ) {
        let generation = registration.generation();
        registration.monitor_journal();
        self.task = Some(cx.spawn(async move |this, cx| {
            while let Ok(ready) = events.recv_async().await {
                let keep = this.update(cx, |owner, cx| {
                    let (registration, enabled) = state(owner);
                    if generation != registration.generation()
                        || !registration.journal_enabled(enabled)
                    {
                        return false;
                    }
                    if registration.observe_journal(enabled, Some(ready)) {
                        on_ready(owner, cx);
                    }
                    true
                });
                if !keep.unwrap_or(false) {
                    break;
                }
            }
        }));
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    SetEnabled(bool),
    #[cfg(any(target_os = "macos", test))]
    Restart,
    OpenSettings,
}

pub(crate) fn execute(action: Action) -> io::Result<Info> {
    match action {
        Action::SetEnabled(enabled) => set_enabled(enabled),
        #[cfg(any(target_os = "macos", test))]
        Action::Restart => {
            #[cfg(target_os = "macos")]
            {
                super::macos::index_service::restart()
            }
            #[cfg(not(target_os = "macos"))]
            {
                set_enabled(true)
            }
        }
        Action::OpenSettings => {
            open_settings()?;
            query()
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use super::macos::index_service::{
    journal_ready, open_settings, query, set_enabled, watch_journal_ready,
};

#[cfg(not(target_os = "macos"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "shared query contract propagates ServiceManagement failures on macOS"
)]
pub(crate) fn query() -> io::Result<Info> {
    Ok(Info {
        state: if super::sys::search_service_installed() {
            State::Enabled
        } else {
            State::NotRegistered
        },
        version: Version::Copied(super::sys::search_service_version()),
    })
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn set_enabled(enabled: bool) -> io::Result<Info> {
    let exe = std::env::current_exe()?;
    let args = if enabled {
        let user = super::sys::search_service_user().ok_or(io::ErrorKind::NotFound)?;
        format!("--indexd install --user {user}")
    } else {
        "--indexd uninstall".to_owned()
    };
    match super::sys::run_elevated(&exe, &args)? {
        0 => query(),
        code => Err(io::Error::other(format!(
            "search service setup exited with {code}"
        ))),
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn open_settings() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_approval_is_registered_but_missing_agents_are_not() {
        for (state, registered) in [
            (State::NotRegistered, false),
            (State::Enabled, true),
            (State::RequiresApproval, true),
            (State::NotFound, false),
        ] {
            assert_eq!(
                Info {
                    state,
                    version: Version::Bundled
                }
                .registered(),
                registered
            );
        }
    }

    fn bundled(state: State) -> Info {
        Info {
            state,
            version: Version::Bundled,
        }
    }

    #[test]
    fn bundled_and_copied_executables_have_distinct_update_policies() {
        assert!(Version::Bundled.is_bundled());
        assert!(!Version::Copied(Some("0.0.1".to_owned())).is_bundled());
    }

    #[test]
    fn a_successful_same_state_bundled_enable_keeps_the_existing_index_source() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        registration.complete(probe, Ok(bundled(State::Enabled)));
        let enable = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                enable,
                Action::SetEnabled(true),
                Ok(bundled(State::Enabled)),
                None,
            ),
            Some(false)
        );
    }

    #[test]
    fn a_copied_service_update_still_replaces_an_unchanged_registration() {
        let copied = || Info {
            state: State::Enabled,
            version: Version::Copied(Some("0.12.0".to_owned())),
        };
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        registration.complete(probe, Ok(copied()));
        let update = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(update, Action::SetEnabled(true), Ok(copied()), None,),
            Some(true)
        );
    }

    #[test]
    fn an_explicit_restart_keeps_pending_approval_and_its_index_unchanged() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        registration.complete(probe, Ok(bundled(State::RequiresApproval)));
        let restart = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                restart,
                Action::Restart,
                Ok(bundled(State::RequiresApproval)),
                None,
            ),
            Some(false)
        );
    }

    #[test]
    fn a_late_probe_cannot_replace_a_newer_registration() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        let setup = registration.begin_setup().unwrap();
        assert!(registration.busy());
        assert!(registration.complete(setup, Ok(bundled(State::RequiresApproval))));
        assert!(!registration.complete(probe, Ok(bundled(State::NotRegistered))));
        assert_eq!(registration.info().unwrap().state, State::RequiresApproval);
        assert_eq!(registration.registered(), Some(true));
        assert!(!registration.busy());
    }

    #[test]
    fn failed_setup_remains_visible_without_losing_the_last_registration() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        assert!(registration.complete(probe, Ok(bundled(State::RequiresApproval))));
        let setup = registration.begin_setup().unwrap();
        assert!(registration.complete(setup, Err(io::Error::other("registration refused"))));
        assert_eq!(registration.registered(), Some(true));
        assert_eq!(registration.error(), Some("registration refused"));
        assert!(!registration.busy());
        let retry = registration.begin_setup().unwrap();
        assert!(registration.complete(retry, Ok(bundled(State::NotRegistered))));
        assert_eq!(registration.registered(), Some(false));
        assert_eq!(registration.error(), None);
    }

    #[test]
    fn activation_probes_do_not_interrupt_a_pending_setup() {
        let mut registration = Registration::default();
        let setup = registration.begin_setup().unwrap();
        assert_eq!(registration.begin_probe(), None);
        assert_eq!(registration.begin_setup(), None);
        assert!(registration.complete(setup, Ok(bundled(State::Enabled))));
        assert!(registration.begin_probe().is_some());
    }

    #[test]
    fn failed_restart_observes_removal_and_a_successful_external_fix_clears_the_error() {
        let mut registration = Registration::default();
        let setup = registration.begin_setup().unwrap();
        assert!(registration.complete_observed(
            setup,
            Err(io::Error::other("restart refused")),
            Some(bundled(State::NotRegistered)),
        ));
        assert_eq!(registration.registered(), Some(false));
        assert_eq!(registration.error(), Some("restart refused"));
        let activated = registration.begin_probe().unwrap();
        assert!(registration.complete(activated, Ok(bundled(State::Enabled))));
        assert_eq!(registration.error(), None);
        assert_eq!(registration.registered(), Some(true));
    }

    #[test]
    fn cancelled_setup_and_opening_approval_settings_preserve_the_existing_index() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        registration.complete(probe, Ok(bundled(State::RequiresApproval)));
        let cancelled = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                cancelled,
                Action::SetEnabled(false),
                Err(io::ErrorKind::PermissionDenied.into()),
                Some(bundled(State::RequiresApproval)),
            ),
            Some(false)
        );
        assert_eq!(registration.info().unwrap().state, State::RequiresApproval);
        let settings = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                settings,
                Action::OpenSettings,
                Ok(bundled(State::RequiresApproval)),
                None,
            ),
            Some(false)
        );
    }

    #[test]
    fn explicit_restart_or_a_partially_changed_registration_replaces_the_journal_source() {
        let mut registration = Registration::default();
        let probe = registration.begin_probe().unwrap();
        registration.complete(probe, Ok(bundled(State::Enabled)));
        let restart = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                restart,
                Action::Restart,
                Ok(bundled(State::Enabled)),
                None,
            ),
            Some(true)
        );
        let failed_restart = registration.begin_setup().unwrap();
        assert_eq!(
            registration.complete_action(
                failed_restart,
                Action::Restart,
                Err(io::ErrorKind::PermissionDenied.into()),
                Some(bundled(State::NotRegistered)),
            ),
            Some(true)
        );
        assert_eq!(registration.registered(), Some(false));
    }
}
