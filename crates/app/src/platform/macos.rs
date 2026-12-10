//! The macOS shell shares the unsupported-operation defaults until each native operation lands.

pub(super) mod material;

use std::path::Path;

use crate::shell::{KnownFolder, Place, PlaceKind};

#[derive(Default)]
pub(crate) struct MacShell;

impl MacShell {
    pub(super) fn places() -> Vec<Place> {
        let mut places = vec![Place {
            label: "/".to_owned(),
            path: "/".into(),
            kind: PlaceKind::Drive {
                remote: false,
                space: None,
            },
        }];
        if let Some(home) = std::env::home_dir() {
            places.push(Place {
                label: home
                    .file_name()
                    .unwrap_or(home.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                path: home,
                kind: PlaceKind::Folder(KnownFolder::Profile),
            });
        }
        places
    }

    pub(super) fn expand_path(input: &str) -> String {
        let Ok(rest) = Path::new(input).strip_prefix("~") else {
            return input.to_owned();
        };
        std::env::home_dir().map_or_else(
            || input.to_owned(),
            |home| home.join(rest).to_string_lossy().into_owned(),
        )
    }
}
