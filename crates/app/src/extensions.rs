// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Bundled extensions known to the normal application process.
//!
//! Each extension package owns its manifest, locale table and target matchers in a compile-time
//! metadata package. This registry parses those packages generically; menus, double-click and
//! Settings never hardcode an extension's name, description, label or file-type rules. The normal
//! process never loads an extension dynamic library: enabling a contribution only makes it
//! possible to start a host process.

#![expect(
    clippy::expect_used,
    clippy::panic,
    reason = "bundled extension manifests and locale tables are compile-time release invariants; an invalid bundled package must abort registry startup"
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::time::Duration;

use arke_extension_api::ExtensionPackage;
use gpui::{App, AppContext, BorrowAppContext, Global};
use serde_json::Value;

use crate::extension_host::HOST_ARG;
use crate::settings::{Settings, SettingsStore};

/// Bundled extension packages compiled into this release. Each package owns its manifest and
/// localization files; adding an extension adds its metadata package here and its dynamic library
/// to the bundle.
pub(crate) const PACKAGES: &[ExtensionPackage] = &[arkex_plugin_archiver_metadata::PACKAGE];

pub(crate) struct Contribution {
    pub(crate) id: &'static str,
    pub(crate) label_key: &'static str,
    pub(crate) default_open: bool,
    pub(crate) priority: u16,
    matches: fn(&Path) -> bool,
}

pub(crate) struct BundledExtension {
    pub(crate) id: &'static str,
    pub(crate) name_key: &'static str,
    pub(crate) description_key: &'static str,
    pub(crate) default_enabled: bool,
    pub(crate) contributions: Vec<Contribution>,
    locales: Value,
}

/// Health of one bundled extension as last observed by the supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtensionHealth {
    /// The bundled library is present and no host for this extension is running.
    Ready,
    /// At least one host process for this extension is alive.
    Running,
    /// The bundled library is missing beside this build.
    Unavailable,
}

impl ExtensionHealth {
    pub(crate) const fn label_key(self) -> &'static str {
        match self {
            Self::Ready => "extensions.status_ready",
            Self::Running => "extensions.status_running",
            Self::Unavailable => "extensions.status_unavailable",
        }
    }
}

fn classify_health(running: bool, available: bool) -> ExtensionHealth {
    if running {
        ExtensionHealth::Running
    } else if available {
        ExtensionHealth::Ready
    } else {
        ExtensionHealth::Unavailable
    }
}

/// Supervisor snapshot followed by the Extensions settings page. Updated on the UI thread with
/// `cx.set_global`, so the page redraws when a host starts or exits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtensionStatuses {
    statuses: HashMap<&'static str, ExtensionHealth>,
}

impl Global for ExtensionStatuses {}

impl ExtensionStatuses {
    fn snapshot() -> Self {
        let running: std::collections::HashSet<String> = {
            let mut hosts = host_processes().lock();
            hosts.retain(|(_, contribution, _), child| {
                contribution.split(':').next().is_some() && matches!(child.try_wait(), Ok(None))
            });
            hosts
                .keys()
                .filter_map(|(_, contribution, _)| {
                    contribution.split(':').next().map(str::to_owned)
                })
                .collect()
        };
        let mut statuses = HashMap::new();
        for extension in registry() {
            let available = extension_library_path(extension).is_some();
            statuses.insert(
                extension.id,
                classify_health(running.contains(extension.id), available),
            );
        }
        Self { statuses }
    }

    fn set_running(&mut self, id: &'static str) {
        self.statuses.insert(id, ExtensionHealth::Running);
    }
}

/// Starts the process-status observer used by the Extensions settings page.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(ExtensionStatuses::default());
    cx.spawn(async move |cx| {
        loop {
            let snapshot = cx
                .background_spawn(async { ExtensionStatuses::snapshot() })
                .await;
            cx.update(|cx| {
                if cx.try_global::<ExtensionStatuses>() != Some(&snapshot) {
                    cx.set_global(snapshot);
                }
            });
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
        }
    })
    .detach();
}

/// Last supervisor health status for `extension`.
pub(crate) fn extension_health(extension: &BundledExtension, cx: &App) -> ExtensionHealth {
    cx.try_global::<ExtensionStatuses>()
        .and_then(|statuses| statuses.statuses.get(extension.id).copied())
        .unwrap_or(ExtensionHealth::Ready)
}

#[cfg(test)]
pub(crate) fn set_health_for_test(cx: &mut App, id: &'static str, health: ExtensionHealth) {
    let mut statuses = cx
        .try_global::<ExtensionStatuses>()
        .cloned()
        .unwrap_or_default();
    statuses.statuses.insert(id, health);
    cx.set_global(statuses);
}

fn registry() -> &'static [BundledExtension] {
    static REGISTRY: OnceLock<Vec<BundledExtension>> = OnceLock::new();
    REGISTRY.get_or_init(|| PACKAGES.iter().map(parse_package).collect())
}

pub(crate) fn parse_package(package: &ExtensionPackage) -> BundledExtension {
    let manifest: Value = serde_json::from_str(package.manifest_json)
        .expect("bundled extension manifest must be valid JSON");
    let intern = |text: &str| -> &'static str { Box::leak(text.to_owned().into_boxed_str()) };
    let id = intern(
        manifest["id"]
            .as_str()
            .expect("extension manifest has a string id"),
    );
    let name_key = intern(
        manifest["name"]
            .as_str()
            .expect("extension manifest has a name key"),
    );
    let description_key = intern(
        manifest["description"]
            .as_str()
            .expect("extension manifest has a description key"),
    );
    let default_enabled = manifest["default_enabled"].as_bool().unwrap_or(false);
    let contributions = manifest["contributions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entry| {
            let matcher_id = entry["matcher"]
                .as_str()
                .expect("extension contribution has a matcher id");
            let matcher = package
                .matchers
                .iter()
                .find_map(|(id, predicate)| (*id == matcher_id).then_some(*predicate))
                .unwrap_or_else(|| panic!("extension {id} has no matcher {matcher_id}"));
            Contribution {
                id: intern(
                    entry["id"]
                        .as_str()
                        .expect("extension contribution has an id"),
                ),
                label_key: intern(
                    entry["label"]
                        .as_str()
                        .expect("extension contribution has a label key"),
                ),
                default_open: entry["default_open"].as_bool().unwrap_or(false),
                priority: entry["priority"]
                    .as_u64()
                    .and_then(|value| u16::try_from(value).ok())
                    .unwrap_or(0),
                matches: matcher,
            }
        })
        .collect();
    let locales: Value = serde_json::from_str(package.locales_json)
        .expect("bundled extension locales must be valid JSON");
    BundledExtension {
        id,
        name_key,
        description_key,
        default_enabled,
        contributions,
        locales,
    }
}

/// All bundled extensions, in display order.
pub(crate) fn bundled_extensions() -> &'static [BundledExtension] {
    registry()
}

/// One registered bundled extension by package ID.
pub(crate) fn find_extension(id: &str) -> Option<&'static BundledExtension> {
    registry().iter().find(|extension| extension.id == id)
}

pub(crate) fn localized(extension: &BundledExtension, key: &str, locale: &str) -> String {
    extension
        .locales
        .get(locale)
        .and_then(|language| language.get(key))
        .and_then(Value::as_str)
        .or_else(|| {
            extension
                .locales
                .get("en")
                .and_then(|language| language.get(key))
                .and_then(Value::as_str)
        })
        .unwrap_or(key)
        .to_owned()
}

fn active_locale(cx: &App) -> String {
    SettingsStore::try_global(cx).map_or_else(
        || rust_i18n::locale().to_string(),
        |store| store.read(cx).settings.language.locale(),
    )
}

/// The extension's localized display name from its own locale resources.
pub(crate) fn extension_name(extension: &BundledExtension, cx: &App) -> String {
    localized(extension, extension.name_key, &active_locale(cx))
}

/// The extension's localized description from its own locale resources.
pub(crate) fn extension_description(extension: &BundledExtension, cx: &App) -> String {
    localized(extension, extension.description_key, &active_locale(cx))
}

/// A contribution's localized menu label from the extension's own locale resources.
pub(crate) fn contribution_label(
    extension: &BundledExtension,
    contribution: &Contribution,
    cx: &App,
) -> String {
    localized(extension, contribution.label_key, &active_locale(cx))
}

/// Whether `extension` is enabled in explicit settings.
pub(crate) fn is_enabled_in(settings: &Settings, extension: &BundledExtension) -> bool {
    let disabled = settings
        .disabled_extensions
        .iter()
        .any(|id| id == extension.id);
    extension.default_enabled != disabled
}

/// Sets one extension's enabled state in explicit settings without saving them.
pub(crate) fn set_enabled_in(settings: &mut Settings, extension: &BundledExtension, enabled: bool) {
    settings.disabled_extensions.retain(|id| id != extension.id);
    if enabled != extension.default_enabled {
        settings.disabled_extensions.push(extension.id.to_owned());
    }
}

/// Whether `extension` is enabled in the running application.
pub(crate) fn is_enabled(cx: &App, extension: &BundledExtension) -> bool {
    SettingsStore::try_global(cx).is_none_or(|store| {
        let store = store.read(cx);
        is_enabled_in(&store.settings, extension)
    })
}

/// Enabled extension contributions that claim `path` under explicit settings.
pub(crate) fn matching_contributions_in(
    settings: &Settings,
    path: &Path,
) -> Vec<(&'static BundledExtension, &'static Contribution)> {
    matching_contributions_for(registry(), settings, path)
}

/// Enabled contributions that claim `path` in a supplied manifest registry.
pub(crate) fn matching_contributions_for<'a>(
    extensions: &'a [BundledExtension],
    settings: &Settings,
    path: &Path,
) -> Vec<(&'a BundledExtension, &'a Contribution)> {
    let mut matched = Vec::new();
    for extension in extensions {
        if !is_enabled_in(settings, extension) {
            continue;
        }
        for contribution in &extension.contributions {
            if (contribution.matches)(path) {
                matched.push((extension, contribution));
            }
        }
    }
    matched
}

/// Enabled extension contributions that claim `path` in the running app.
pub(crate) fn matching_contributions(
    cx: &App,
    path: &Path,
) -> Vec<(&'static BundledExtension, &'static Contribution)> {
    SettingsStore::try_global(cx).map_or_else(
        || matching_contributions_for(registry(), &Settings::default(), path),
        |store| matching_contributions_in(&store.read(cx).settings, path),
    )
}

/// The extension chosen for ordinary open/double-click on `path`.
pub(crate) fn default_open_contribution(
    cx: &App,
    path: &Path,
) -> Option<(&'static BundledExtension, &'static Contribution)> {
    if let Some(store) = SettingsStore::try_global(cx) {
        return default_open_contribution_in(&store.read(cx).settings, path);
    }
    default_open_contribution_in(&Settings::default(), path)
}

/// The contribution chosen for ordinary open/double-click under explicit settings.
pub(crate) fn default_open_contribution_in(
    settings: &Settings,
    path: &Path,
) -> Option<(&'static BundledExtension, &'static Contribution)> {
    if settings.archives_as_folders && crate::explorer::enter::as_folder(path).is_some() {
        return None;
    }
    default_open_for(registry(), settings, path)
}

/// Highest-priority enabled default-open contribution in a supplied registry.
///
/// Equal highest priorities are ambiguous and fall back to the OS default instead of choosing
/// one extension silently.
pub(crate) fn default_open_for<'a>(
    extensions: &'a [BundledExtension],
    settings: &Settings,
    path: &Path,
) -> Option<(&'a BundledExtension, &'a Contribution)> {
    let mut candidates = matching_contributions_for(extensions, settings, path)
        .into_iter()
        .filter(|(_, contribution)| contribution.default_open);
    let mut best = candidates.next()?;
    let mut tied = false;
    for candidate in candidates {
        if candidate.1.priority > best.1.priority {
            best = candidate;
            tied = false;
        } else if candidate.1.priority == best.1.priority {
            tied = true;
        }
    }
    (!tied).then_some(best)
}

#[cfg(test)]
fn host_command(
    exe: &Path,
    library: &Path,
    path: &Path,
    extension: &BundledExtension,
    contribution: &Contribution,
) -> Command {
    let mut command = Command::new(exe);
    command
        .arg(HOST_ARG)
        .arg(library)
        .arg(format!("{}:{}", extension.id, contribution.id))
        .arg(path);
    command
}

/// The bundled library for `extension`, for this platform and build.
pub(crate) fn extension_library_path(extension: &BundledExtension) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ARKEX_EXTENSION_LIBRARY") {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let stem = extension.id.replace('-', "_");
    let file = format!(
        "{}{}{}",
        std::env::consts::DLL_PREFIX,
        stem,
        std::env::consts::DLL_SUFFIX
    );
    let candidates = [
        dir.join(&file),
        dir.join("Extensions").join(&file),
        dir.join("../Resources/Extensions").join(&file),
        dir.join("../Frameworks").join(&file),
    ];
    candidates.into_iter().find(|path| path.is_file())
}

type HostKey = (PathBuf, String, PathBuf);
type HostTable = parking_lot::Mutex<HashMap<HostKey, Child>>;

#[cfg(test)]
#[derive(Default)]
struct TestLaunches(Vec<PathBuf>);

#[cfg(test)]
impl gpui::Global for TestLaunches {}

/// Records successful extension launches only in tests that explicitly opt in.
#[cfg(test)]
pub(crate) fn record_launches_for_test(cx: &mut App) {
    cx.set_global(TestLaunches::default());
}

#[cfg(test)]
pub(crate) fn take_launches_for_test(cx: &mut App) -> Vec<PathBuf> {
    std::mem::take(&mut cx.global_mut::<TestLaunches>().0)
}

/// Starts one extension contribution's host for an on-disk `path`.
///
/// Virtual paths (such as nested `archive://` entries) must be materialized to local cache
/// before launching a host process.
#[expect(
    clippy::significant_drop_tightening,
    reason = "the process table remains locked across spawn so concurrent launches cannot create duplicate hosts"
)]
pub(crate) fn launch_contribution(
    path: &Path,
    extension: &BundledExtension,
    contribution: &Contribution,
    cx: &mut App,
) -> bool {
    if arke_core::site::off_disk(path) || !is_enabled(cx, extension) {
        return false;
    }
    #[cfg(test)]
    if cx.has_global::<TestLaunches>() {
        cx.global_mut::<TestLaunches>().0.push(path.to_path_buf());
        return true;
    }
    if cfg!(test) {
        return false;
    }
    let Some(library) = extension_library_path(extension) else {
        log::warn!(
            "bundled {} library was not found beside this ArkeX build",
            extension.id
        );
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let contribution = format!("{}:{}", extension.id, contribution.id);
    let target = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let key = (library, contribution, target);
    let started = {
        let mut hosts = host_processes().lock();
        let mut started = false;
        if let Some(child) = hosts.get_mut(&key)
            && let Ok(None) = child.try_wait()
        {
            crate::platform::sys::activate_host_process(child.id());
            started = true;
        }
        if started {
            true
        } else {
            hosts.remove(&key);
            let mut command = Command::new(&exe);
            command.arg(HOST_ARG).arg(&key.0).arg(&key.1).arg(path);
            match command.spawn() {
                Ok(child) => {
                    hosts.insert(key, child);
                    true
                }
                Err(error) => {
                    log::warn!(
                        "cannot start extension host for {}: {error}",
                        path.display()
                    );
                    false
                }
            }
        }
    };
    if started {
        cx.update_global::<ExtensionStatuses, _>(|statuses, _| {
            statuses.set_running(extension.id);
        });
    }
    started
}

fn host_processes() -> &'static HostTable {
    static HOSTS: OnceLock<HostTable> = OnceLock::new();
    HOSTS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

/// Whether an ordinary open can be claimed before a virtual file is staged.
pub(crate) fn claims_default_open(cx: &App, path: &Path) -> bool {
    #[cfg(test)]
    if !cx.has_global::<TestLaunches>() {
        return false;
    }
    default_open_contribution(cx, path).is_some()
}

/// Ordinary file opening for an on-disk `path`, shared by the browser, Home and extension
/// hosts. Explicit folder navigation and an explicitly chosen external application bypass this
/// decision. Virtual paths (such as nested `archive://` entries) are claimed via
/// [`claims_default_open`] and materialized before launching an extension host.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DefaultOpenRoute {
    Extension,
    ArchiveFolder(PathBuf),
    System,
}

pub(crate) fn default_open_route(path: &Path, cx: &App) -> DefaultOpenRoute {
    if !arke_core::site::off_disk(path) && claims_default_open(cx, path) {
        DefaultOpenRoute::Extension
    } else if let Some(folder) = crate::explorer::enter::as_folder(path) {
        DefaultOpenRoute::ArchiveFolder(folder)
    } else {
        DefaultOpenRoute::System
    }
}

/// Starts the default enabled contribution for `path`, if one claims it.
pub(crate) fn open_default(path: &Path, cx: &mut App) -> bool {
    let Some((extension, contribution)) = default_open_contribution(cx, path) else {
        return false;
    };
    launch_contribution(path, extension, contribution, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn archive(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn default_contribution_selection_honors_archive_folder_preference() {
        let path = archive("/fixture/pack.zip");
        let mut settings = Settings::default();
        assert!(default_open_contribution_in(&settings, &path).is_some());
        settings.archives_as_folders = true;
        assert!(default_open_contribution_in(&settings, &path).is_none());
        assert!(
            !matching_contributions_in(&settings, &path).is_empty(),
            "explicit extension actions remain available"
        );
    }

    #[test]
    fn health_classification_prefers_a_live_host_then_library_availability() {
        assert_eq!(
            classify_health(true, false),
            ExtensionHealth::Running,
            "a live host reports running even if the bundle was moved meanwhile"
        );
        assert_eq!(classify_health(false, true), ExtensionHealth::Ready);
        assert_eq!(classify_health(false, false), ExtensionHealth::Unavailable);
    }

    #[cfg(unix)]
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the fixture kills and reaps its child while it still owns the host-table entry, so the next snapshot must remove it"
    )]
    #[test]
    fn snapshot_reports_a_live_host_running_and_reaps_an_exited_one() {
        let extension = find_extension("arkex-plugin-archiver").unwrap();
        let key = (
            PathBuf::from("/nonexistent-extension-health-fixture/library.dylib"),
            format!("{}:archive", extension.id),
            PathBuf::from("/nonexistent-extension-health-fixture/archive.zip"),
        );
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        host_processes().lock().insert(key.clone(), child);

        let snapshot = ExtensionStatuses::snapshot();
        assert_eq!(
            snapshot.statuses.get(extension.id),
            Some(&ExtensionHealth::Running),
            "a live child process is visible as running even without a bundled library path"
        );

        {
            let mut hosts = host_processes().lock();
            let child = hosts.get_mut(&key).unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let snapshot = ExtensionStatuses::snapshot();
        assert_ne!(
            snapshot.statuses.get(extension.id),
            Some(&ExtensionHealth::Running)
        );
        assert!(
            !host_processes().lock().contains_key(&key),
            "the status snapshot reaps exited host children"
        );
    }

    const FIXTURE_MANIFEST: &str = r#"{
        "id": "arkex-plugin-fixture",
        "name": "extension.name",
        "description": "extension.description",
        "default_enabled": true,
        "contributions": [
            {
                "id": "inspect",
                "label": "fixture.inspect",
                "default_open": true,
                "priority": 50,
                "matcher": "fixture"
            },
            {
                "id": "details",
                "label": "fixture.details",
                "default_open": true,
                "priority": 50,
                "matcher": "fixture"
            }
        ]
    }"#;

    const FIXTURE_LOCALES: &str = r#"{
        "en": {
            "extension.name": "Fixture inspector",
            "extension.description": "Inspects fixture documents in its own window.",
            "fixture.inspect": "Inspect fixture",
            "fixture.details": "Open fixture details"
        },
        "de": {
            "extension.name": "Fixture-Prüfer",
            "extension.description": "Prüft Fixture-Dokumente in einem eigenen Fenster.",
            "fixture.inspect": "Fixture prüfen",
            "fixture.details": "Fixture-Details öffnen"
        }
    }"#;

    fn matches_fixture(path: &Path) -> bool {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("fixture"))
    }

    fn fixture_package() -> ExtensionPackage {
        ExtensionPackage {
            manifest_json: FIXTURE_MANIFEST,
            locales_json: FIXTURE_LOCALES,
            matchers: &[("fixture", matches_fixture)],
        }
    }

    #[test]
    fn non_archive_fixture_resolves_custom_contributions_and_priority_ties_fall_back() {
        let mut registry = vec![parse_package(&fixture_package())];
        let mut settings = Settings::default();
        let path = Path::new("C:/notes/guide.fixture");
        let extension = &registry[0];
        assert_eq!(extension.id, "arkex-plugin-fixture");
        assert_eq!(
            localized(extension, extension.name_key, "en"),
            "Fixture inspector"
        );
        assert_eq!(
            localized(extension, extension.name_key, "de"),
            "Fixture-Prüfer"
        );
        let matched = matching_contributions_for(&registry, &settings, path);
        assert_eq!(
            matched
                .iter()
                .map(|(extension, contribution)| (extension.id, contribution.id))
                .collect::<Vec<_>>(),
            [
                ("arkex-plugin-fixture", "inspect"),
                ("arkex-plugin-fixture", "details"),
            ]
        );
        assert_eq!(
            localized(matched[0].0, matched[0].1.label_key, "de"),
            "Fixture prüfen"
        );
        assert!(
            default_open_for(&registry, &settings, path).is_none(),
            "equal highest default-open priorities are ambiguous and leave the OS default"
        );
        assert!(
            matching_contributions_for(&registry, &settings, Path::new("notes.txt")).is_empty()
        );

        registry[0].contributions[1].priority = 60;
        let chosen = default_open_for(&registry, &settings, path).unwrap();
        assert_eq!(chosen.0.id, "arkex-plugin-fixture");
        assert_eq!(chosen.1.id, "details");

        set_enabled_in(&mut settings, &registry[0], false);
        assert!(matching_contributions_for(&registry, &settings, path).is_empty());
        assert!(default_open_for(&registry, &settings, path).is_none());
        set_enabled_in(&mut settings, &registry[0], true);
        assert_eq!(
            matching_contributions_for(&registry, &settings, path).len(),
            2
        );
        assert_eq!(
            default_open_for(&registry, &settings, path).unwrap().1.id,
            "details"
        );
    }

    #[test]
    fn manifest_contributes_localized_label_and_disable_removes_it() {
        let mut settings = Settings::default();
        let path = archive("C:/a/sample.zip");
        let found = matching_contributions_in(&settings, &path);
        assert_eq!(found.len(), 1);
        let (extension, contribution) = found[0];
        assert_eq!(extension.id, "arkex-plugin-archiver");
        assert_eq!(contribution.label_key, "preview.action");
        assert!(contribution.default_open);
        assert_eq!(
            localized(extension, extension.name_key, "en"),
            "Archive previewer"
        );
        assert_eq!(
            localized(extension, extension.name_key, "zh-CN"),
            "压缩包预览器"
        );
        assert_eq!(
            localized(extension, contribution.label_key, "en"),
            "Preview"
        );
        assert_eq!(
            localized(extension, contribution.label_key, "zh-CN"),
            "预览"
        );

        set_enabled_in(&mut settings, extension, false);
        assert!(!is_enabled_in(&settings, extension));
        assert!(matching_contributions_in(&settings, &path).is_empty());

        set_enabled_in(&mut settings, extension, true);
        assert!(is_enabled_in(&settings, extension));
        assert_eq!(matching_contributions_in(&settings, &path).len(), 1);
        assert!(matching_contributions_in(&settings, &archive("C:/a/photo.png")).is_empty());
    }

    #[test]
    fn default_open_and_host_invocation_use_only_resolved_extension_contribution() {
        let settings = Settings::default();
        let file = archive("C:/a/sample.zip");
        let (extension, contribution) = default_open_contribution_in(&settings, &file).unwrap();
        assert_eq!(extension.id, "arkex-plugin-archiver");
        assert_eq!(contribution.id, "archive");
        let command = host_command(
            Path::new("/Applications/ArkeX.app/Contents/MacOS/arkex"),
            Path::new(
                "/Applications/ArkeX.app/Contents/Resources/Extensions/arkex_plugin_archiver.dylib",
            ),
            &file,
            extension,
            contribution,
        );
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--extension-host",
                "/Applications/ArkeX.app/Contents/Resources/Extensions/arkex_plugin_archiver.dylib",
                "arkex-plugin-archiver:archive",
                "C:/a/sample.zip",
            ]
        );
        assert!(default_open_contribution_in(&settings, &archive("C:/a/photo.png")).is_none());
    }

    #[test]
    fn generic_extension_api_and_host_have_no_archive_preview_types() {
        let api = include_str!("../../extension-api/src/lib.rs");
        for forbidden in [
            "PreviewView",
            "PreviewCommand",
            "PreviewSession",
            "ArchiveListing",
            "CodePageOption",
        ] {
            assert!(!api.contains(forbidden), "host API contains {forbidden}");
        }
        let host = include_str!("extension_host.rs");
        for forbidden in [
            "PreviewView",
            "ArchiveListing",
            "archive_kind",
            "extract_archive",
            "arkex-plugin-archiver",
            "t!(\"preview.",
        ] {
            assert!(
                !host.contains(forbidden),
                "extension host contains {forbidden}"
            );
        }
        for line in host.lines() {
            let mut rest = line;
            while let Some(index) = rest.find("t!(\"") {
                let macro_start = rest[..index]
                    .chars()
                    .next_back()
                    .is_none_or(|previous| !previous.is_ascii_alphanumeric() && previous != '_');
                if !macro_start {
                    rest = &rest[index + 4..];
                    continue;
                }
                rest = &rest[index + 4..];
                let key = rest.split('"').next().unwrap();
                assert!(
                    key.starts_with("extensions.") || key.starts_with("toast."),
                    "extension host must use generic host labels, found {key}"
                );
            }
        }
    }

    #[gpui::test]
    fn nested_archive_claims_pre_staging_but_host_launch_requires_an_on_disk_path(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::settings::SettingsStore::init(None, cx);
            record_launches_for_test(cx);
            let local = PathBuf::from("/fixture/outer.zip");
            let nested = arke_core::archive_path::ArchivePath::new(&local, "inner.zip")
                .unwrap()
                .to_path();
            let remote = PathBuf::from("sftp://host/outer.zip");

            // Logical claim covers both on-disk archives and nested `archive://` entries so
            // callers can pre-stage nested archives before launching the host.
            assert!(claims_default_open(cx, &local));
            assert!(claims_default_open(cx, &nested));
            assert!(!claims_default_open(cx, &remote));

            // Direct routing and host launching require a materialized on-disk path.
            assert_eq!(default_open_route(&local, cx), DefaultOpenRoute::Extension);
            assert_ne!(default_open_route(&nested, cx), DefaultOpenRoute::Extension);
            assert!(!open_default(&nested, cx));
            assert!(!open_default(&remote, cx));
            assert!(open_default(&local, cx));
            assert_eq!(take_launches_for_test(cx), vec![local]);
        });
    }
}
