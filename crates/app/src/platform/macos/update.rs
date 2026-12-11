use serde::Deserialize;

use crate::build_info::{self, Channel};
use crate::update::{UpdateError, Version};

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
    let json = crate::platform::http::get_text(
        &build_info::releases_api_url(repo),
        &["Accept: application/vnd.github+json"],
    )?;
    let releases = serde_json::from_str(&json)
        .map_err(|error| crate::platform::http::HttpError::System(error.to_string()))?;
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    Ok(pick_dmg(
        releases,
        repo,
        build_info::built_channel().unwrap_or_default(),
        &current,
        arch,
    ))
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
            let number = release
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&release.tag_name);
            let asset = [arch, "universal"].into_iter().find_map(|target| {
                let name = format!("arkex-{number}-macos-{target}.dmg");
                let url = build_info::release_asset_url(repo, &release.tag_name, &name);
                release
                    .assets
                    .iter()
                    .find(|asset| asset.name == name && asset.browser_download_url == url)
            })?;
            Some((
                version,
                DmgRelease {
                    version: number.to_owned(),
                    url: asset.browser_download_url.clone(),
                },
            ))
        })
        .max_by(|(left, _), (right, _)| left.cmp(right))
        .map(|(_, release)| release)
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
