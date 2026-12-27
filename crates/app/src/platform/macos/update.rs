// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use serde::Deserialize;

use crate::build_info::{self, Channel};
use crate::platform::http::HttpError;
use crate::update::{
    ReleaseSource, UpdateError, Version, release_feed_entries, release_source, release_version,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DmgRelease {
    pub(crate) version: String,
    pub(crate) page: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

pub(crate) fn releases_page() -> String {
    build_info::releases_url(build_info::RELEASES_REPO)
}

pub(crate) fn check() -> Result<Option<DmgRelease>, UpdateError> {
    let repo = build_info::RELEASES_REPO;
    if repo.is_empty() {
        return Err(UpdateError::NoSource);
    }
    let current = Version::parse(build_info::VERSION).ok_or(UpdateError::BadVersion)?;
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    check_with(
        repo,
        build_info::built_channel().unwrap_or_default(),
        &current,
        arch,
        crate::update::routed_text,
    )
}

fn check_with(
    repo: &str,
    channel: Channel,
    current: &Version,
    arch: &str,
    mut get: impl FnMut(&str, &[&str]) -> Result<String, HttpError>,
) -> Result<Option<DmgRelease>, UpdateError> {
    match release_source(repo, &mut get)? {
        ReleaseSource::Api(json) => {
            let releases = serde_json::from_str(&json)
                .map_err(|error| HttpError::System(error.to_string()))?;
            Ok(pick_dmg(releases, repo, channel, current, arch))
        }
        ReleaseSource::Feed(feed) => {
            if !feed.contains("<feed") {
                return Err(
                    HttpError::System("GitHub did not return a releases feed".into()).into(),
                );
            }
            let page = build_info::releases_url(repo);
            pick_dmg_from_feed(&feed, repo, channel, current, arch, |tag| {
                get(
                    &format!("{page}/expanded_assets/{tag}"),
                    &["Accept: text/html"],
                )
            })
        }
    }
}

fn pick_dmg(
    releases: Vec<Release>,
    repo: &str,
    channel: Channel,
    current: &Version,
    arch: &str,
) -> Option<DmgRelease> {
    releases
        .into_iter()
        .filter_map(|release| {
            let version = release_version(&release.tag_name, channel, current)?;
            if release.draft || (release.prerelease && channel == Channel::Stable) {
                return None;
            }
            let dmg = dmg_for_release(repo, &release.tag_name, arch, |name, url| {
                release
                    .assets
                    .iter()
                    .any(|asset| asset.name == name && asset.browser_download_url == url)
            })?;
            Some((version, dmg))
        })
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, release)| release)
}

fn dmg_for_release(
    repo: &str,
    tag: &str,
    arch: &str,
    available: impl Fn(&str, &str) -> bool,
) -> Option<DmgRelease> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    [arch, "universal"].into_iter().find_map(|target| {
        let name = format!("arkex-{version}-macos-{target}.dmg");
        let url = build_info::release_asset_url(repo, tag, &name);
        available(&name, &url).then(|| DmgRelease {
            version: version.to_owned(),
            page: format!("{}/tag/{tag}", build_info::releases_url(repo)),
        })
    })
}

fn pick_dmg_from_feed(
    feed: &str,
    repo: &str,
    channel: Channel,
    current: &Version,
    arch: &str,
    mut assets_for: impl FnMut(&str) -> Result<String, HttpError>,
) -> Result<Option<DmgRelease>, UpdateError> {
    let mut candidates: Vec<_> = release_feed_entries(feed, repo)
        .filter_map(|(tag, _)| release_version(tag, channel, current).map(|version| (version, tag)))
        .collect();
    candidates.sort_unstable_by(|(left, _), (right, _)| right.cmp(left));
    for (_, tag) in candidates {
        let assets = match assets_for(tag) {
            Ok(assets) => assets,
            Err(HttpError::Status(404)) => continue,
            Err(error) => return Err(error.into()),
        };
        if let Some(dmg) = dmg_for_release(repo, tag, arch, |_, url| assets_link_to(&assets, url)) {
            return Ok(Some(dmg));
        }
    }
    Ok(None)
}

fn assets_link_to(html: &str, url: &str) -> bool {
    let path = url
        .strip_prefix("https://")
        .and_then(|rest| rest.find('/').map(|slash| &rest[slash..]));
    html.split("<a ")
        .skip(1)
        .filter_map(|anchor| anchor.split_once('>').map(|(attrs, _)| attrs))
        .flat_map(str::split_ascii_whitespace)
        .filter_map(|attr| attr.strip_prefix("href=\"")?.strip_suffix('"'))
        .any(|href| href == url || Some(href) == path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_REPO: &str = "test-owner/arkex";

    fn release(tag: &str, targets: &[&str]) -> Release {
        let version = tag.trim_start_matches('v');
        Release {
            tag_name: tag.to_owned(),
            draft: false,
            prerelease: version.contains('-'),
            assets: targets
                .iter()
                .map(|target| {
                    let name = format!("arkex-{version}-macos-{target}.dmg");
                    Asset {
                        browser_download_url: build_info::release_asset_url(TEST_REPO, tag, &name),
                        name,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn macos_update_picks_the_newest_compatible_dmg_on_the_fork() {
        let mut off_repo = release("v0.16.0", &["arm64"]);
        off_repo.assets[0].browser_download_url = off_repo.assets[0]
            .browser_download_url
            .replace(TEST_REPO, "another-owner/arkex");
        let mut draft = release("v0.17.0", &["arm64"]);
        draft.draft = true;
        let found = pick_dmg(
            vec![
                release("v0.13.0", &["arm64"]),
                release("v0.14.0", &["universal", "arm64"]),
                release("v0.15.0", &["x64"]),
                off_repo,
                draft,
                release("v0.18.0-rc.1", &["arm64"]),
            ],
            TEST_REPO,
            Channel::Stable,
            &Version::parse("0.12.2").unwrap(),
            "arm64",
        )
        .unwrap();
        assert_eq!(found.version, "0.14.0");
        assert_eq!(
            found.page,
            format!("{}/tag/v0.14.0", build_info::releases_url(TEST_REPO))
        );
    }

    #[test]
    fn macos_update_uses_universal_dmg_for_either_architecture() {
        for arch in ["arm64", "x64"] {
            let found = pick_dmg(
                vec![release("v0.13.0", &["universal"])],
                TEST_REPO,
                Channel::Stable,
                &Version::parse("0.12.2").unwrap(),
                arch,
            )
            .unwrap();
            assert_eq!(
                found.page,
                format!("{}/tag/v0.13.0", build_info::releases_url(TEST_REPO))
            );
        }
    }

    #[test]
    fn macos_update_leaves_current_builds_and_releases_without_a_dmg_alone() {
        assert!(
            pick_dmg(
                vec![release("v0.12.2", &["arm64"]), release("v0.13.0", &[])],
                TEST_REPO,
                Channel::Stable,
                &Version::parse("0.12.2").unwrap(),
                "arm64",
            )
            .is_none()
        );
    }

    #[test]
    fn macos_update_checks_published_dmg_links_when_api_is_rate_limited() {
        let page = build_info::releases_url(TEST_REPO);
        let entry = |tag: &str| format!("<entry><link href=\"{page}/tag/{tag}\"/></entry>");
        let feed = format!(
            "<feed>{}{}{}{}{}{}</feed>",
            entry("v0.13.0"),
            entry("v0.15.0"),
            entry("v0.16.0-rc.1"),
            entry("v0.14.0"),
            entry("v0.12.2"),
            entry("v0.16.0"),
        );
        let path = format!("/{TEST_REPO}/releases/download/v0.14.0/arkex-0.14.0-macos-arm64.dmg");
        let universal =
            build_info::release_asset_url(TEST_REPO, "v0.14.0", "arkex-0.14.0-macos-universal.dmg");

        for status in [403, 429] {
            let mut requests = Vec::new();
            let found = check_with(
                TEST_REPO,
                Channel::Stable,
                &Version::parse("0.12.2").unwrap(),
                "arm64",
                |url, _| {
                    requests.push(url.to_owned());
                    if url == build_info::releases_api_url(TEST_REPO) {
                        return Err(HttpError::Status(status));
                    }
                    if url == format!("{page}.atom") {
                        return Ok(feed.clone());
                    }
                    if url.ends_with("/v0.16.0") {
                        return Err(HttpError::Status(404));
                    }
                    if url.ends_with("/v0.15.0") {
                        return Ok(format!(
                            "<a href=\"/wrong-owner/arkex/releases/download/v0.15.0/arkex-0.15.0-macos-arm64.dmg\">Other repository</a>\
                             <a data-href=\"/{TEST_REPO}/releases/download/v0.15.0/arkex-0.15.0-macos-arm64.dmg\">No download</a>\
                             <a href=\"/{TEST_REPO}/releases/download/v0.15.0/arkex-0.15.0-macos-x64.dmg\">Intel</a>"
                        ));
                    }
                    assert_eq!(url, format!("{page}/expanded_assets/v0.14.0"));
                    Ok(format!("<a href=\"{universal}\">Universal</a><a class=\"asset\" href=\"{path}\">Apple Silicon</a>"))
                },
            ).unwrap().unwrap();
            assert_eq!(
                found,
                DmgRelease {
                    version: "0.14.0".into(),
                    page: format!("{page}/tag/v0.14.0")
                }
            );
            assert_eq!(
                requests,
                [
                    build_info::releases_api_url(TEST_REPO),
                    format!("{page}.atom"),
                    format!("{page}/expanded_assets/v0.16.0"),
                    format!("{page}/expanded_assets/v0.15.0"),
                    format!("{page}/expanded_assets/v0.14.0"),
                ]
            );
        }
    }

    #[test]
    fn macos_update_does_not_offer_a_guessed_dmg_from_the_feed() {
        let page = build_info::releases_url(TEST_REPO);
        let feed = format!("<feed><entry><link href=\"{page}/tag/v0.13.0\"/></entry></feed>");
        let result = pick_dmg_from_feed(
            &feed,
            TEST_REPO,
            Channel::Stable,
            &Version::parse("0.12.2").unwrap(),
            "arm64",
            |_| Ok("<a href=\"/test-owner/arkex/archive/refs/tags/v0.13.0.zip\">Source</a>".into()),
        );
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn macos_update_reports_invalid_catalog_responses() {
        for limited in [false, true] {
            let mut calls = 0;
            let result = check_with(
                TEST_REPO,
                Channel::Stable,
                &Version::parse("0.12.2").unwrap(),
                "arm64",
                |_, _| {
                    calls += 1;
                    if limited && calls == 1 {
                        Err(HttpError::Status(429))
                    } else {
                        Ok("<html>Not a release catalog</html>".into())
                    }
                },
            );
            assert!(matches!(
                result,
                Err(UpdateError::Http(HttpError::System(_)))
            ));
            assert_eq!(calls, if limited { 2 } else { 1 });
        }
    }

    #[test]
    #[ignore = "requires GitHub access"]
    fn macos_update_can_read_the_fork_release_feed() {
        let feed = crate::platform::http::get_text(
            &format!("{}.atom", releases_page()),
            &["Accept: application/atom+xml"],
        )
        .unwrap();
        assert!(feed.contains("<feed"));
        assert!(feed.contains(&releases_page()));
    }
}
