use serde::Deserialize;

use crate::build_info::{self, Channel};
use crate::platform::http::{self, HttpError};
use crate::update::{UpdateError, Version, release_feed_entries};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DmgRelease {
    pub(crate) version: String,
    pub(crate) url: String,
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
        http::get_text,
    )
}

fn check_with(
    repo: &str,
    channel: Channel,
    current: &Version,
    arch: &str,
    mut get: impl FnMut(&str, &[&str]) -> Result<String, HttpError>,
) -> Result<Option<DmgRelease>, UpdateError> {
    match get(
        &build_info::releases_api_url(repo),
        &["Accept: application/vnd.github+json"],
    ) {
        Ok(json) => {
            let releases = serde_json::from_str(&json)
                .map_err(|error| HttpError::System(error.to_string()))?;
            Ok(pick_dmg(releases, repo, channel, current, arch))
        }
        Err(HttpError::Status(403 | 429)) => {
            log::info!("macOS update check: GitHub API limited access, reading the releases feed");
            let page = build_info::releases_url(repo);
            let feed = get(&format!("{page}.atom"), &["Accept: application/atom+xml"])?;
            if !feed.contains("<feed") {
                return Err(
                    HttpError::System("GitHub did not return a releases feed".into()).into(),
                );
            }
            pick_dmg_from_feed(&feed, repo, channel, current, arch, |tag| {
                get(
                    &format!("{page}/expanded_assets/{tag}"),
                    &["Accept: text/html"],
                )
            })
        }
        Err(error) => Err(error.into()),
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
            let version = Version::parse(&release.tag_name)?;
            if release.draft
                || (release.prerelease && channel == Channel::Stable)
                || version.channel() > channel
                || &version <= current
            {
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
            url,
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
        .filter_map(|(tag, _)| {
            let version = Version::parse(tag)?;
            (version.channel() <= channel && &version > current).then_some((version, tag))
        })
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
        assert!(found.url.ends_with("/v0.14.0/arkex-0.14.0-macos-arm64.dmg"));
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
            assert!(found.url.ends_with("-universal.dmg"));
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
        let expected =
            build_info::release_asset_url(TEST_REPO, "v0.14.0", "arkex-0.14.0-macos-arm64.dmg");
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
                    url: expected.clone()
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
