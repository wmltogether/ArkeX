// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Manifest, locale resources and target matchers owned by the bundled archive extension.
//!
//! The normal ArkeX process may read this metadata without loading the extension's dynamic
//! library. The application registry parses [`PACKAGE`]'s manifest and locale table generically;
//! it never hardcodes this extension's name, description, labels or matcher.

use std::path::Path;
use std::sync::OnceLock;

use arke_extension_api::ExtensionPackage;
use serde_json::Value;

/// The extension's own manifest.
pub const MANIFEST_JSON: &str = include_str!("../../archiver/manifest.json");

/// The extension's own localization table.
pub const LOCALES_JSON: &str = include_str!("../../archiver/locales.json");

/// Package metadata consumed by the generic application registry and by the extension itself.
pub const PACKAGE: ExtensionPackage = ExtensionPackage {
    manifest_json: MANIFEST_JSON,
    locales_json: LOCALES_JSON,
    matchers: &[("local_archive", matches_local_archive)],
};

/// Matches eligible non-remote archive names, including nested `archive://` paths that the
/// application pre-stages to local cache before launching an extension host.
fn matches_local_archive(path: &Path) -> bool {
    if arke_core::remote::is_remote(path) {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| arke_core::archive::archive_kind(name).is_some())
}

fn locales() -> &'static Value {
    static LOCALES: OnceLock<Value> = OnceLock::new();
    LOCALES.get_or_init(|| serde_json::from_str(LOCALES_JSON).unwrap_or(Value::Null))
}

/// Looks up this extension's localized message, falling back to English and then the key.
pub fn text(locale: &str, key: &str) -> String {
    let table = locales();
    table
        .get(locale)
        .and_then(|language| language.get(key))
        .and_then(Value::as_str)
        .or_else(|| {
            table
                .get("en")
                .and_then(|language| language.get(key))
                .and_then(Value::as_str)
        })
        .unwrap_or(key)
        .to_owned()
}

/// Looks up a localized template and replaces `%{name}` placeholders.
pub fn text_with(locale: &str, key: &str, args: &[(&str, String)]) -> String {
    let mut message = text(locale, key);
    for (name, value) in args {
        message = message.replace(&format!("%{{{name}}}"), value);
    }
    message
}

#[cfg(test)]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "compile-time manifest and locale assertions are test fixtures"
)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn manifest_and_locales_are_extension_owned() {
        let manifest: Value = serde_json::from_str(MANIFEST_JSON).unwrap();
        assert_eq!(manifest["id"], "arkex-plugin-archiver");
        let contribution = &manifest["contributions"][0];
        assert_eq!(contribution["label"], "preview.action");
        assert_eq!(contribution["default_open"], true);
        assert_eq!(text("en", "preview.action"), "Preview");
        assert_eq!(text("zh-CN", "preview.action"), "预览");
        assert_eq!(text("de", "extension.name"), "Archivvorschau");
        assert_eq!(text("de", "preview.extract"), "Extrahieren");
        assert_eq!(
            text_with("zh-CN", "preview.extracted", &[("count", "3".into())]),
            "已解压 3 个文件"
        );
    }

    #[expect(
        clippy::expect_used,
        reason = "a malformed fixture placeholder must fail the locale test"
    )]
    fn placeholders(message: &str) -> BTreeSet<&str> {
        message
            .split("%{")
            .skip(1)
            .map(|part| part.split_once('}').expect("closed placeholder").0)
            .collect()
    }

    #[test]
    fn locales_cover_the_language_registry_with_matching_placeholders() {
        let locales = locales().as_object().unwrap();
        let supported: BTreeSet<_> = arke_lang::codes().collect();
        assert_eq!(
            locales.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            supported,
            "extension locales follow the application's supported-language registry"
        );
        let english = locales.get("en").and_then(Value::as_object).unwrap();
        for locale in arke_lang::codes() {
            let table = locales
                .get(locale)
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("missing locale {locale}"));
            assert_eq!(table.len(), english.len(), "{locale} has different keys");
            for key in english.keys() {
                let value = table
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{locale} is missing {key}"));
                assert!(!value.trim().is_empty(), "{locale} has an empty {key}");
                assert_eq!(
                    placeholders(value),
                    placeholders(english[key].as_str().unwrap()),
                    "{locale} has different placeholders in {key}"
                );
            }
        }
    }

    #[test]
    fn extension_declares_its_own_archive_matcher() {
        let matches = PACKAGE
            .matchers
            .iter()
            .find(|(id, _)| *id == "local_archive")
            .unwrap()
            .1;
        assert!(matches(Path::new("sample.zip")));
        assert!(!matches(Path::new("notes.txt")));
    }
}
