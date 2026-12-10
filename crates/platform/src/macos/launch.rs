use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSFileManager, NSString, NSURL};

use crate::error::PlatformError;
use crate::types::TypeApp;

enum Destination<'a> {
    DefaultApp,
    Finder,
    FinderSelection,
    Application(&'a Path),
}

/// Opens a local item with its default application through Launch Services.
pub fn open_file(path: &Path) -> Result<(), PlatformError> {
    run(command(&[path], Destination::DefaultApp)?)
}

/// Opens an HTTP or HTTPS URL with the default browser.
pub fn open_web_url(url: &str) -> Result<(), PlatformError> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    let mut launch = Command::new("/usr/bin/open");
    launch.args(["--", url]);
    run(launch)
}

/// The applications Launch Services offers for a local file, in system order.
pub fn associated_apps(path: &Path) -> Vec<TypeApp> {
    if !path.is_absolute() {
        return Vec::new();
    }
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_file_path(path) else {
            return Vec::new();
        };
        let files = NSFileManager::defaultManager();
        NSWorkspace::sharedWorkspace()
            .URLsForApplicationsToOpenURL(&url)
            .iter()
            .filter_map(|url| {
                let path = url.to_file_path()?;
                if !is_application_bundle_path(&path) {
                    return None;
                }
                let id = path.into_os_string().into_string().ok()?;
                let name = files
                    .displayNameAtPath(&NSString::from_str(&id))
                    .to_string();
                Some(TypeApp {
                    id,
                    name,
                    icon: None,
                })
            })
            .collect()
    })
}

/// Opens local files with a particular application bundle without setting a default handler.
pub fn open_with_application(application: &Path, files: &[PathBuf]) -> Result<(), PlatformError> {
    let launch = command(files, Destination::Application(application))?;
    if !application.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The application bundle is not a directory",
        )
        .into());
    }
    run(launch)
}

/// Opens a location in Finder, or selects the item there.
pub fn show_in_finder(path: &Path, select: bool) -> Result<(), PlatformError> {
    let destination = if select {
        Destination::FinderSelection
    } else {
        Destination::Finder
    };
    run(command(&[path], destination)?)
}

fn is_application_bundle_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
}

fn command(paths: &[impl AsRef<Path>], destination: Destination<'_>) -> io::Result<Command> {
    if paths.is_empty() || paths.iter().any(|path| !path.as_ref().is_absolute()) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut open = Command::new("/usr/bin/open");
    match destination {
        Destination::DefaultApp => {}
        Destination::Finder => {
            open.args(["-b", "com.apple.finder"]);
        }
        Destination::FinderSelection => {
            open.arg("-R");
        }
        Destination::Application(app) => {
            if !is_application_bundle_path(app) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "An absolute macOS application bundle path is required",
                ));
            }
            open.arg("-a").arg(app);
        }
    }
    open.arg("--").args(paths.iter().map(AsRef::as_ref));
    Ok(open)
}

fn run(mut launch: Command) -> Result<(), PlatformError> {
    let result = launch.output()?;
    if result.status.success() {
        return Ok(());
    }
    let details = String::from_utf8_lossy(&result.stderr);
    let details = details.trim();
    let message = if details.is_empty() {
        format!("Launch Services returned {}", result.status)
    } else {
        details.into()
    };
    Err(io::Error::other(message).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_web_link_rejects_other_schemes_and_arguments() {
        for value in ["file:///tmp/example", "--help", "/tmp/example"] {
            assert!(
                matches!(open_web_url(value), Err(PlatformError::Io(err)) if err.kind() == io::ErrorKind::InvalidInput)
            );
        }
    }

    #[test]
    fn open_with_targets_one_exact_bundle_and_preserves_document_paths() {
        let app = Path::new("/Applications/Example Editor.app");
        let files = [
            Path::new("/tmp/-notes #1.txt"),
            Path::new(r"/tmp/資料\1.txt"),
        ];
        let launch = command(&files, Destination::Application(app)).unwrap();
        assert_eq!(launch.get_program(), "/usr/bin/open");
        assert_eq!(
            launch.get_args().collect::<Vec<_>>(),
            [
                std::ffi::OsStr::new("-a"),
                app.as_os_str(),
                std::ffi::OsStr::new("--"),
                files[0].as_os_str(),
                files[1].as_os_str()
            ]
        );
    }

    #[test]
    fn open_with_rejects_non_applications_and_a_vanished_bundle() {
        let temp = tempfile::tempdir().unwrap();
        let files = [temp.path().join("README.txt")];
        assert_eq!(
            command(&files, Destination::Application(Path::new("Editor.app")))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            command(
                &files,
                Destination::Application(Path::new("/Applications/editor.exe"))
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(
            matches!(open_with_application(&temp.path().join("Gone.app"), &files), Err(PlatformError::Io(err)) if err.kind() == io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn launch_services_keeps_the_native_path_as_one_argument() {
        let path = Path::new(r"/tmp/-file name\with-backslash.txt");
        for (destination, options) in [
            (Destination::DefaultApp, &[][..]),
            (Destination::Finder, &["-b", "com.apple.finder"]),
            (Destination::FinderSelection, &["-R"]),
        ] {
            let launch = command(&[path], destination).unwrap();
            assert_eq!(launch.get_program(), "/usr/bin/open");
            let mut expected: Vec<&std::ffi::OsStr> =
                options.iter().map(std::ffi::OsStr::new).collect();
            expected.extend([std::ffi::OsStr::new("--"), path.as_os_str()]);
            assert_eq!(launch.get_args().collect::<Vec<_>>(), expected);
        }
        assert_eq!(
            command(&[Path::new("sftp://host/file")], Destination::DefaultApp)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn launch_services_propagates_a_missing_target() {
        let temp = tempfile::tempdir().unwrap();
        let absent = temp.path().join("gone.txt");
        assert!(matches!(open_file(&absent), Err(PlatformError::Io(_))));
        assert!(matches!(
            show_in_finder(&absent, true),
            Err(PlatformError::Io(_))
        ));
    }
}
