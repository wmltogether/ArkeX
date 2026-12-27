// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Application-facing lifecycle of the bundled per-user indexing LaunchAgent.

use std::io;
use std::time::Duration;

use arke_core::journal::Journal as _;

use arke_platform::macos::index_service::{self, SearchServiceStatus};

use crate::platform::search_service::{Info, State, Version};

fn info(status: SearchServiceStatus) -> Info {
    Info {
        state: match status {
            SearchServiceStatus::NotRegistered => State::NotRegistered,
            SearchServiceStatus::Enabled => State::Enabled,
            SearchServiceStatus::RequiresApproval => State::RequiresApproval,
            SearchServiceStatus::NotFound => State::NotFound,
        },
        version: Version::Bundled,
    }
}

pub(crate) fn journal_ready(info: &Info) -> Option<bool> {
    (info.state == State::Enabled && info.version.is_bundled()).then(home_journal_ready)
}

fn home_journal_ready() -> bool {
    let Ok(config) = arke_indexd::macos::Config::current() else {
        return false;
    };
    arke_indexd::macos::client::ServiceJournal::at(config.socket())
        .cursor(config.home())
        .is_some()
}

pub(crate) fn watch_journal_ready() -> flume::Receiver<bool> {
    let (sender, receiver) = flume::bounded(1);
    crate::platform::spawn_thread("index-journal-ready", move || {
        while !sender.is_disconnected() {
            if sender.send(home_journal_ready()).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    receiver
}

pub(crate) fn query() -> io::Result<Info> {
    index_service::search_service_status()
        .map(info)
        .map_err(io::Error::other)
}

pub(crate) fn set_enabled(enabled: bool) -> io::Result<Info> {
    index_service::set_search_service_enabled(enabled)
        .map(info)
        .map_err(io::Error::other)
}

pub(crate) fn restart() -> io::Result<Info> {
    let before = index_service::search_service_status().map_err(io::Error::other)?;
    restart_from(before, |enabled| {
        index_service::set_search_service_enabled(enabled).map_err(io::Error::other)
    })
}

fn restart_from(
    before: SearchServiceStatus,
    mut set: impl FnMut(bool) -> io::Result<SearchServiceStatus>,
) -> io::Result<Info> {
    if before == SearchServiceStatus::RequiresApproval {
        return Ok(info(before));
    }
    if before == SearchServiceStatus::Enabled {
        // ServiceManagement applies changes to a bundled executable after re-registration.
        set(false)?;
    }
    set(true).map(info)
}

pub(crate) fn open_settings() -> io::Result<()> {
    index_service::open_login_items_settings().map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_restart_unregisters_before_registering_but_keeps_pending_approval() {
        for (before, expected) in [
            (SearchServiceStatus::Enabled, vec![false, true]),
            (SearchServiceStatus::RequiresApproval, vec![]),
            (SearchServiceStatus::NotRegistered, vec![true]),
        ] {
            let mut calls = Vec::new();
            let result = restart_from(before, |enabled| {
                calls.push(enabled);
                Ok(if enabled {
                    SearchServiceStatus::Enabled
                } else {
                    SearchServiceStatus::NotRegistered
                })
            })
            .unwrap();
            assert_eq!(calls, expected);
            assert!(result.version.is_bundled());
        }
    }

    #[test]
    fn a_failed_unregistration_never_continues_to_registration() {
        let mut calls = Vec::new();
        let result = restart_from(SearchServiceStatus::Enabled, |enabled| {
            calls.push(enabled);
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(calls, [false]);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
