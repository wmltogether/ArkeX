// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Additional explicit search scopes outside the default local index.
//!
//! macOS owns verified external folder scopes in [`super::macos::external_search`]; other targets
//! index fixed drives and network shares through the shared local/network paths and use a
//! zero-sized no-op stand-in here.

#[cfg(target_os = "macos")]
pub(crate) use super::macos::external_search::*;

#[cfg(not(target_os = "macos"))]
mod unported {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use arke_core::Fs;
    use arke_core::index_service::{IndexService, IndexStatus, OpenSearches};
    use gpui::{App, Context};

    use crate::global_search::GlobalSearch;
    use crate::settings::Settings;

    pub(crate) const OWNS_ADDITIONAL_SCOPES: bool = false;

    #[derive(Default)]
    pub(crate) struct External;

    #[expect(
        clippy::unused_self,
        reason = "zero-sized stand-in matching the macOS External facade"
    )]
    impl External {
        pub(crate) fn services(&self) -> impl Iterator<Item = &Arc<IndexService>> {
            std::iter::empty()
        }

        pub(crate) const fn revision(&self) -> u64 {
            0
        }

        pub(crate) const fn building(&self) -> bool {
            false
        }

        pub(crate) const fn coverage(&self, _status: &mut IndexStatus) -> bool {
            false
        }

        pub(crate) fn sync_from_settings(
            &mut self,
            _want: bool,
            _fs: &Arc<dyn Fs>,
            _searches: &Arc<OpenSearches>,
            _cx: &mut Context<GlobalSearch>,
        ) {
        }

        pub(crate) fn rebuild(&mut self, _cx: &mut Context<GlobalSearch>) {}
    }

    pub(crate) const fn menu_state(_settings: &Settings, _path: &Path) -> Option<bool> {
        None
    }

    pub(crate) fn apply_menu(_path: PathBuf, _add: bool, _cx: &mut App) {}
}

#[cfg(not(target_os = "macos"))]
pub(crate) use unported::*;
