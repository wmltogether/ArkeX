use std::io;
use std::path::Path;
use std::process::Command;

use crate::error::PlatformError;

enum Destination {
    DefaultApp,
    Finder,
    FinderSelection,
}

/// Opens a local item with its default application through Launch Services.
pub fn open_file(path: &Path) -> Result<(), PlatformError> {
    run(path, Destination::DefaultApp)
}

/// Opens a location in Finder, or selects the item there.
pub fn show_in_finder(path: &Path, select: bool) -> Result<(), PlatformError> {
    let destination = if select {
        Destination::FinderSelection
    } else {
        Destination::Finder
    };
    run(path, destination)
}

fn command(path: &Path, destination: Destination) -> io::Result<Command> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let args = match destination {
        Destination::DefaultApp => &[][..],
        Destination::Finder => &["-b", "com.apple.finder"],
        Destination::FinderSelection => &["-R"],
    };
    let mut open = Command::new("/usr/bin/open");
    open.args(args).arg("--").arg(path);
    Ok(open)
}

fn run(path: &Path, destination: Destination) -> Result<(), PlatformError> {
    let result = command(path, destination)?.output()?;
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
    fn launch_services_keeps_the_native_path_as_one_argument() {
        let path = Path::new(r"/tmp/-file name\with-backslash.txt");
        for (destination, options) in [
            (Destination::DefaultApp, &[][..]),
            (Destination::Finder, &["-b", "com.apple.finder"]),
            (Destination::FinderSelection, &["-R"]),
        ] {
            let launch = command(path, destination).unwrap();
            assert_eq!(launch.get_program(), "/usr/bin/open");
            let mut expected: Vec<&std::ffi::OsStr> =
                options.iter().map(std::ffi::OsStr::new).collect();
            expected.extend([std::ffi::OsStr::new("--"), path.as_os_str()]);
            assert_eq!(launch.get_args().collect::<Vec<_>>(), expected);
        }
        assert_eq!(
            command(Path::new("sftp://host/file"), Destination::DefaultApp)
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
