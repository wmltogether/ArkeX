// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared presentation of native package metadata in Properties and previews.

use crate::shell::BundleInfo;
use rust_i18n::t;

pub(crate) fn kind(entry: &arke_core::Entry, info: Option<&BundleInfo>) -> String {
    if !entry.is_package() {
        return arke_core::format::type_label(entry);
    }
    let kind = info
        .and_then(|info| info.kind.clone())
        .unwrap_or_else(|| t!("bundle.kind").into_owned());
    match info.filter(|info| !info.architectures.is_empty()) {
        Some(info) => format!("{kind} ({})", info.architectures.join(", ")),
        None => kind,
    }
}

pub(crate) fn rows(info: &BundleInfo) -> Vec<(&'static str, String, String)> {
    let version = match (&info.version, &info.build) {
        (Some(version), Some(build)) if version != build => Some(format!("{version} ({build})")),
        (Some(version), _) => Some(version.clone()),
        (_, build) => build.clone(),
    };
    [
        ("bundle.name", "props-bundle-name", info.name.clone()),
        ("bundle.version", "props-bundle-version", version),
        (
            "bundle.copyright",
            "props-bundle-copyright",
            info.copyright.clone(),
        ),
        (
            "bundle.identifier",
            "props-bundle-identifier",
            info.identifier.clone(),
        ),
    ]
    .into_iter()
    .filter_map(|(key, id, value)| value.map(|value| (id, t!(key).into_owned(), value)))
    .collect()
}
