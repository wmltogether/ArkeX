// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use std::io;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSBundle, NSError, NSFileManager, NSString, NSURL};

use crate::error::PlatformError;
use crate::types::TypeApp;

/// Decodes a local file URL without resolving aliases or authorizing its destination.
/// Callers retain their own serialized input limit and filesystem policy.
pub fn local_file_url_path(url: &NSURL, max_serialized: usize) -> Option<PathBuf> {
    if !url.isFileURL() {
        return None;
    }
    let serialized = url.absoluteString()?;
    if serialized.len() > max_serialized {
        return None;
    }
    let text = serialized.to_string();
    if text.contains('\0')
        || text.contains("%00")
        || url.host().is_some_and(|host| {
            let host = host.to_string();
            !host.is_empty() && !host.eq_ignore_ascii_case("localhost")
        })
    {
        return None;
    }
    let path = url.filePathURL()?.to_file_path()?;
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return None;
    }
    Some(path.components().collect())
}

enum Destination<'a> {
    DefaultApp,
    Finder,
    FinderSelection,
    Terminal,
    Application(&'a Path),
}

/// Opens a local item with its default application through Launch Services.
pub fn open_file(path: &Path) -> Result<(), PlatformError> {
    run(file_command(path)?)
}

fn file_command(path: &Path) -> io::Result<Command> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("url"))
    {
        return url_command(&internet_shortcut(path)?);
    }
    command(&[path], Destination::DefaultApp)
}

fn internet_shortcut(path: &Path) -> io::Result<String> {
    use std::io::Read as _;

    const MAX_SIZE: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_SIZE + 1)
        .read_to_end(&mut bytes)?;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid Internet Shortcut URL");
    if bytes.len() as u64 > MAX_SIZE {
        return Err(invalid());
    }
    let text = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let little_endian = bytes[0] == 0xff;
        let (pairs, remainder) = bytes[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(invalid());
        }
        let units: Vec<_> = pairs
            .iter()
            .map(|pair| {
                if little_endian {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect();
        String::from_utf16(&units)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
    } else {
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        std::str::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?
            .to_owned()
    };
    if text.contains('\0') {
        return Err(invalid());
    }
    let mut in_shortcut = false;
    for line in text.lines().map(str::trim) {
        if let Some(section) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            in_shortcut = section.trim().eq_ignore_ascii_case("InternetShortcut");
        } else if in_shortcut
            && let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("URL")
        {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            if value.is_empty() {
                return Err(invalid());
            }
            return Ok(value.to_owned());
        }
    }
    Err(invalid())
}

fn url_command(url: &str) -> io::Result<Command> {
    if url.chars().any(char::is_control)
        || NSURL::URLWithString(&NSString::from_str(url))
            .and_then(|url| url.scheme())
            .is_none()
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut launch = Command::new("/usr/bin/open");
    launch.args(["--", url]);
    Ok(launch)
}

/// Opens an HTTP or HTTPS URL with the default browser.
pub fn open_web_url(url: &str) -> Result<(), PlatformError> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    run(url_command(url)?)
}

/// Available applications in visible locations, in Launch Services order.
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
                if !recommended_application(&path) {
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

fn recommended_application(path: &Path) -> bool {
    is_application_bundle_path(path)
        && !path.components().any(|part| {
            matches!(part, std::path::Component::Normal(name) if name.as_encoded_bytes().starts_with(b"."))
        })
        && path.is_dir()
}

/// The path of the default application bundle for an existing local item.
/// Call on a background thread.
pub fn default_application_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    path.metadata().ok()?;
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(path)?;
        let application = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
        application.to_file_path()
    })
}

/// Whether the system's archive handler is the default, or no application handles the item.
/// Only protected CoreServices bundles with a verified bundle identifier qualify. Call off UI.
pub fn opens_archive_as_folder(path: &Path) -> bool {
    let Some(handler) = default_application_path(path) else {
        return true;
    };
    let Ok(handler) = std::fs::canonicalize(handler) else {
        return false;
    };
    let system = Path::new("/System/Library/CoreServices");
    if !handler.starts_with(system) {
        return false;
    }
    autoreleasepool(|_| {
        let Some(bundle) =
            NSBundle::bundleWithPath(&NSString::from_str(&handler.to_string_lossy()))
        else {
            return false;
        };
        bundle
            .bundleIdentifier()
            .is_some_and(|id| system_archive_handler(&handler, &id.to_string()))
    })
}

fn system_archive_handler(bundle: &Path, identifier: &str) -> bool {
    bundle.starts_with("/System/Library/CoreServices")
        && matches!(identifier, "com.apple.archiveutility" | "com.apple.finder")
}

/// The display name of the default application for an existing local item.
/// Call on a background thread.
pub fn default_application_name(path: &Path) -> Option<String> {
    let application_path = default_application_path(path)?;
    autoreleasepool(|_| {
        let path_str = NSString::from_str(&application_path.to_string_lossy());
        Some(
            NSFileManager::defaultManager()
                .displayNameAtPath(&path_str)
                .to_string(),
        )
    })
}

/// Whether opening `path` launches an item by itself (an application, installer, script, web
/// shortcut, or executable binary) rather than handing it to a document viewer: these open
/// individually instead of being batched into one `open_many` call.
pub fn opens_individually(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    if !path.is_absolute() || is_application_bundle_path(path) {
        return true;
    }
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        return [
            "url",
            "webloc",
            "inetloc",
            "command",
            "tool",
            "pkg",
            "mpkg",
            "dmg",
            "workflow",
            "action",
            "scpt",
            "scptd",
            "applescript",
            "sh",
            "zsh",
            "bash",
            "osa",
            "prefpane",
            "saver",
            "plugin",
            "qlgenerator",
            "mdimporter",
        ]
        .iter()
        .any(|item| ext.eq_ignore_ascii_case(item));
    }
    // Extensionless regular files with an execute bit run on their own.
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Whether `path`'s default handler is this running ArkeX application bundle.
/// Call on a background thread.
pub fn opens_with_current_app(path: &Path) -> bool {
    let Some(own_bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| enclosing_app_bundle(&exe))
    else {
        return false;
    };
    let Some(handler) = default_application_path(path) else {
        return false;
    };
    same_bundle_path(&own_bundle, &handler)
}

fn enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str() != Some("MacOS") {
        return None;
    }
    let contents = macos_dir.parent()?;
    if contents.file_name()?.to_str() != Some("Contents") {
        return None;
    }
    let bundle = contents.parent()?;
    is_application_bundle_path(bundle).then(|| bundle.to_path_buf())
}

fn same_bundle_path(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}

/// Changes the default application for files of this existing local file's content type.
/// Call on a background thread after an explicit user choice. This waits for the system's
/// completion, including any consent prompt; dismissing that prompt can return an error.
pub fn set_default_application(path: &Path, application: &Path) -> Result<(), PlatformError> {
    if !path.is_absolute() || !is_application_bundle_path(application) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "An absolute file path and macOS application bundle path are required",
        )
        .into());
    }
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The default application target is not a file",
        )
        .into());
    }
    if !application.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The application bundle is not a directory",
        )
        .into());
    }
    autoreleasepool(|_| {
        let url = NSURL::from_file_path(path)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let application_url = NSURL::from_directory_path(application)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let (send, receive) = flume::bounded(1);
        let completion = association_completion(send);
        NSWorkspace::sharedWorkspace()
            .setDefaultApplicationAtURL_toOpenContentTypeOfFileAtURL_completionHandler(
                &application_url,
                &url,
                Some(&completion),
            );
        // NSWorkspace copies the completion. Release our sender so a discarded system block
        // disconnects the channel instead of leaving the background caller waiting forever.
        drop(completion);
        wait_for_association(&receive)
    })
}

fn association_completion(
    send: flume::Sender<Result<(), PlatformError>>,
) -> RcBlock<dyn Fn(*mut NSError)> {
    RcBlock::new(move |error: *mut NSError| {
        // SAFETY: NSWorkspace keeps a non-null NSError alive during this completion.
        let error = unsafe { error.as_ref() };
        let result = error.map_or(Ok(()), |error| {
            Err(io::Error::other(format!(
                "{} ({}): {}",
                error.domain(),
                error.code(),
                error.localizedDescription()
            ))
            .into())
        });
        let _ = send.try_send(result);
    })
}

fn wait_for_association(
    receive: &flume::Receiver<Result<(), PlatformError>>,
) -> Result<(), PlatformError> {
    match receive.recv() {
        Ok(result) => result,
        Err(flume::RecvError::Disconnected) => Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "Launch Services dropped the default application completion",
        )
        .into()),
    }
}

/// Maximum files per batched `/usr/bin/open` invocation.
pub const OPEN_BATCH_MAX_FILES: usize = 256;
/// Maximum combined path bytes per batched `/usr/bin/open` invocation (well under `ARG_MAX`).
const OPEN_BATCH_MAX_BYTES: usize = 128 * 1024;

/// Splits `files` into command-line-safe chunks preserving order so callers can preserve partial
/// completion across chunks instead of retrying already-opened batches.
pub fn open_batch_chunks(files: &[PathBuf]) -> Vec<&[PathBuf]> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < files.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < files.len() && end - start < OPEN_BATCH_MAX_FILES {
            let item_bytes = files[end].as_os_str().len().saturating_add(1);
            if end > start && bytes.saturating_add(item_bytes) > OPEN_BATCH_MAX_BYTES {
                break;
            }
            bytes = bytes.saturating_add(item_bytes);
            end += 1;
        }
        chunks.push(&files[start..end]);
        start = end;
    }
    chunks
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

/// Opens Terminal at an existing local directory without interpreting the path as shell input.
/// Call on a background thread.
pub fn open_terminal(path: &Path) -> Result<(), PlatformError> {
    run(terminal_command(path)?)
}

/// Opens Terminal in the script's folder and runs the local `.sh` file.
///
/// A shebang chooses the interpreter (including `#!/usr/bin/env bash`); otherwise the user's
/// login shell (`$SHELL`), or the first of `/bin/zsh`, `/bin/bash`, `/bin/sh`, runs the file.
/// The path is quoted for the shell and passed to AppleScript as an argv item, never interpolated
/// into the script source. Call on a background thread.
pub fn run_shell_script(path: &Path) -> Result<(), PlatformError> {
    run(script_terminal_command(path)?)
}

fn script_terminal_command(path: &Path) -> io::Result<Command> {
    script_terminal_command_using(path, std::env::var("SHELL").ok().as_deref(), &|path| {
        path.is_file()
    })
}

#[cfg(test)]
fn script_terminal_command_with_shell(
    path: &Path,
    user_shell: Option<&str>,
) -> io::Result<Command> {
    script_terminal_command_using(path, user_shell, &|_| true)
}

fn script_terminal_command_using(
    path: &Path,
    user_shell: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> io::Result<Command> {
    let inner = script_command_line_using(path, user_shell, exists)?;
    let outer = format!("exec /bin/sh -c {}", shell_quote(&inner));
    let mut osascript = Command::new("/usr/bin/osascript");
    osascript.args([
        "-e",
        "on run argv",
        "-e",
        "set commandText to item 1 of argv",
        "-e",
        "tell application \"Terminal\"",
        "-e",
        "activate",
        "-e",
        "do script commandText",
        "-e",
        "end tell",
        "-e",
        "end run",
        "--",
        &outer,
    ]);
    Ok(osascript)
}

fn script_command_line_using(
    path: &Path,
    user_shell: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("sh"))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let metadata = path.metadata()?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let script = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let folder = path
        .parent()
        .and_then(Path::to_str)
        .ok_or(io::ErrorKind::InvalidInput)?;
    if script.contains(['\n', '\r']) || folder.contains(['\n', '\r']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let fallback_shell = default_script_shell(user_shell, exists);
    let interpreter = match shebang(path)? {
        Some(tokens) => tokens,
        None => vec![fallback_shell.clone()],
    };
    let mut line = format!("cd -- {} &&", shell_quote(folder));
    for token in interpreter {
        line.push(' ');
        line.push_str(&shell_quote(&token));
    }
    line.push(' ');
    line.push_str(&shell_quote(script));
    line.push_str(
        "; rc=$?; printf '\\n[Script finished with status %d. Close this window or press Control-D to exit.]\\n' \"$rc\"; exec ",
    );
    line.push_str(&shell_quote(&fallback_shell));
    Ok(line)
}

fn shebang(path: &Path) -> io::Result<Option<Vec<String>>> {
    let mut file = std::fs::File::open(path)?;
    let mut buffer = [0u8; 512];
    let read = file.read(&mut buffer)?;
    let line = buffer[..read]
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    let Some(rest) = line.strip_prefix(b"#!") else {
        return Ok(None);
    };
    let rest = std::str::from_utf8(rest)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let tokens = rest
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if tokens.is_empty()
        || !tokens[0].starts_with('/')
        || tokens.iter().any(|token| token.contains('\0'))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(tokens))
}

fn default_script_shell(user_shell: Option<&str>, exists: &dyn Fn(&Path) -> bool) -> String {
    if let Some(shell) = user_shell
        && Path::new(shell).is_absolute()
        && !shell.contains(['\n', '\r', '\0'])
        && exists(Path::new(shell))
    {
        return shell.to_owned();
    }
    for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
        if exists(Path::new(candidate)) {
            return candidate.to_owned();
        }
    }
    "/bin/sh".to_owned()
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn terminal_command(path: &Path) -> io::Result<Command> {
    let launch = command(&[path], Destination::Terminal)?;
    if !path.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The Terminal target is not a directory",
        ));
    }
    Ok(launch)
}

/// Recognizes an absolute application bundle path without reading the filesystem.
/// Launch Services validates the bundle when it is opened.
pub fn is_application_bundle_path(path: &Path) -> bool {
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
        Destination::Terminal => {
            open.args(["-b", "com.apple.Terminal"]);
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

/// Runs a custom command directly without invoking a shell, starting in `dir`.
///
/// `.app` bundles launch through `/usr/bin/open -a`; other programs are resolved either directly
/// (when containing a path separator) or via `PATH`. Executables return after spawning, with a
/// worker waiting for their exit; bundles return after Launch Services accepts the request.
pub fn run_command(
    program: &Path,
    args: &std::ffi::OsStr,
    dir: &Path,
) -> Result<(), PlatformError> {
    let text = args.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "command arguments are not valid Unicode",
        )
    })?;
    let words = crate::posix::command_line::words(text)?;
    if program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    {
        let mut launch = Command::new("/usr/bin/open");
        launch.arg("-a").arg(program).current_dir(dir);
        if !words.is_empty() {
            launch.arg("--args").args(words);
        }
        return run(launch);
    }
    let mut cmd = Command::new(program);
    cmd.args(words).current_dir(dir);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let (started, result) = std::sync::mpsc::sync_channel(1);
    // Create the waiter first: a thread-creation failure must not leave an unowned child.
    std::thread::Builder::new()
        .name("custom-command".into())
        .spawn(move || match cmd.spawn() {
            Ok(mut child) => {
                let _ = started.send(Ok(()));
                let _ = child.wait();
            }
            Err(error) => {
                let _ = started.send(Err(error));
            }
        })?;
    result.recv().map_err(io::Error::other)??;
    Ok(())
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
    fn custom_command_rejects_a_vanished_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let gone = root.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        std::fs::remove_dir(&gone).unwrap();
        let output = root.path().join("should-not-exist");
        let args = crate::posix::command_line::quote(output.to_str().unwrap());
        let result = run_command(Path::new("/usr/bin/touch"), args.as_ref(), &gone);
        assert!(
            matches!(result, Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::NotFound)
        );
        assert!(!output.exists());
    }

    #[test]
    fn custom_command_reports_launch_services_rejection() {
        let root = tempfile::tempdir().unwrap();
        let invalid = root.path().join("Invalid.app");
        std::fs::create_dir(&invalid).unwrap();
        assert!(run_command(&invalid, std::ffi::OsStr::new(""), root.path()).is_err());
    }

    #[test]
    fn custom_command_returns_after_start_and_reaps_the_child() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("child");
        let pid_file = root.path().join("pid");
        let release = root.path().join("release");
        std::fs::write(&program, b"#!/bin/sh\nprintf '%s' \"$$\" > \"$1.part\"\n/bin/mv \"$1.part\" \"$1\"\nwhile [ ! -f \"$2\" ]; do /bin/sleep 0.02; done\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let args = format!(
            "{} {}",
            crate::posix::command_line::quote(pid_file.to_str().unwrap()),
            crate::posix::command_line::quote(release.to_str().unwrap())
        );
        run_command(&program, args.as_ref(), root.path()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pid_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid: libc::pid_t = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
        std::fs::write(release, b"release").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: Signal zero only probes the PID published by the owned fixture.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut status = 0;
        // SAFETY: The PID belongs to this fixture and status points to writable storage.
        let waited = unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) };
        assert_eq!(waited, -1, "the launcher must reap its child");
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }

    #[test]
    fn directory_packages_follow_native_workspace_classification() {
        use arke_core::{Entry, EntryKind};

        let root = tempfile::tempdir().unwrap();
        let workspace = NSWorkspace::sharedWorkspace();
        for name in [
            "Editor.app",
            "工具 Box.APP",
            "Project.xcodeproj",
            "Workspace.xcworkspace",
            "Module.framework",
            "Resources.bundle",
            "Extension.plugin",
            "Photos.photoslibrary",
            "Music.musiclibrary",
            "Music",
            "ordinary",
            "Project.xcodeproj.backup",
        ] {
            let path = root.path().join(name);
            std::fs::create_dir(&path).unwrap();
            let entry = Entry::new(name, EntryKind::Dir, 0, None, 0);
            entry.read_package(|| path.clone());
            assert_eq!(
                entry.is_package(),
                workspace.isFilePackageAtPath(&NSString::from_str(path.to_str().unwrap())),
                "{name}"
            );
            assert_eq!(entry.kind, EntryKind::Dir);
        }
        let file = root.path().join("file.app");
        std::fs::write(&file, b"fixture").unwrap();
        let entry = Entry::new("file.app", EntryKind::File, 7, None, 0);
        entry.read_package(|| file.clone());
        assert!(!entry.is_package());
    }

    #[test]
    fn recommendations_exclude_hidden_tools_and_missing_bundles() {
        let root = tempfile::Builder::new()
            .prefix("arkex-open-with-")
            .tempdir()
            .unwrap();
        for name in [
            "Applications/Editor.app",
            "Downloads/Editor Dev.app",
            "mounted/Editor.app",
            ".cache/runtime/LibreOfficeDev.app",
            "Applications/.Tools/Editor.app",
            "Applications/.Hidden.app",
        ] {
            let app = root.path().join(name);
            std::fs::create_dir_all(&app).unwrap();
            let hidden = name.split('/').any(|part| part.starts_with('.'));
            assert_eq!(recommended_application(&app), !hidden, "{name}");
        }
        assert!(!recommended_application(&root.path().join("Gone.app")));
        let file = root.path().join("not-a-bundle.app");
        std::fs::write(&file, b"fixture").unwrap();
        assert!(!recommended_application(&file));
        assert!(!recommended_application(Path::new("relative.app")));

        let hidden = root.path().join(".cache/runtime/LibreOfficeDev.app");
        let document = root.path().join("document.txt");
        assert!(command(&[&document], Destination::Application(&hidden)).is_ok());
    }

    #[test]
    fn launch_services_recommendations_retain_visible_text_editors() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("notes.txt");
        std::fs::write(&path, b"fixture").unwrap();
        let apps = associated_apps(&path);
        assert!(!apps.is_empty());
        for app in apps {
            assert!(recommended_application(Path::new(&app.id)), "{}", app.id);
        }
    }

    #[test]
    fn opening_a_web_link_rejects_other_schemes_and_arguments() {
        for value in ["file:///tmp/example", "--help", "/tmp/example"] {
            assert!(
                matches!(open_web_url(value), Err(PlatformError::Io(err)) if err.kind() == io::ErrorKind::InvalidInput)
            );
        }
    }

    #[test]
    fn internet_shortcuts_open_the_target_url_with_native_argument_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("-資料.URL");
        let target = "https://example.org/資料?q=a=b&other=%20#part";
        let text =
            format!("[Other]\nURL=https://wrong.example/\n[InternetShortcut]\r\nURL={target}\r\n");
        let utf16 = |little: bool| {
            let mut bytes = if little {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            bytes.extend(text.encode_utf16().flat_map(|unit| {
                if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                }
            }));
            bytes
        };
        for bytes in [
            text.as_bytes().to_vec(),
            [vec![0xef, 0xbb, 0xbf], text.as_bytes().to_vec()].concat(),
            utf16(true),
            utf16(false),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(internet_shortcut(&path).unwrap(), target);
            let launch = file_command(&path).unwrap();
            assert_eq!(launch.get_program(), "/usr/bin/open");
            assert_eq!(launch.get_args().collect::<Vec<_>>(), ["--", target]);
        }
        std::fs::write(
            &path,
            "[ internetshortcut ]\n url = \"https://example.org/\"\n",
        )
        .unwrap();
        assert_eq!(internet_shortcut(&path).unwrap(), "https://example.org/");
    }

    #[test]
    fn invalid_shortcuts_fail_before_launching_an_application() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("invalid.url");
        for text in [
            "",
            "URL=https://example.org/",
            "[Other]\nURL=https://example.org/",
            "[InternetShortcut]\nURL=",
            "[InternetShortcut]\nURL=--help",
            "[InternetShortcut]\nURL=/tmp/file",
            "[InternetShortcut]\nURL=https://example.org/\0hidden",
            "[InternetShortcut]\n[Other]\nURL=https://example.org/",
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                file_command(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        for bytes in [
            vec![0xff, 0xfe, 1],
            vec![0xff, 0xfe, 0, 0xd8],
            vec![b'a'; 64 * 1024 + 1],
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(
                file_command(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert_eq!(
            file_command(&root.path().join("missing.url"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            file_command(Path::new("relative.url")).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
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

    #[test]
    fn terminal_preserves_the_directory_as_one_document_argument() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("-資料 'quoted' $() `literal` \\folder");
        std::fs::create_dir(&directory).unwrap();
        let launch = terminal_command(&directory).unwrap();
        assert_eq!(launch.get_program(), "/usr/bin/open");
        assert_eq!(
            launch.get_args().collect::<Vec<_>>(),
            [
                std::ffi::OsStr::new("-b"),
                std::ffi::OsStr::new("com.apple.Terminal"),
                std::ffi::OsStr::new("--"),
                directory.as_os_str(),
            ]
        );
    }

    #[test]
    fn terminal_rejects_relative_missing_and_non_directory_targets() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("script.command");
        std::fs::write(&file, "exit 1").unwrap();
        for (path, kind) in [
            (Path::new("relative"), io::ErrorKind::InvalidInput),
            (file.as_path(), io::ErrorKind::InvalidInput),
            (&temp.path().join("missing"), io::ErrorKind::NotFound),
        ] {
            assert_eq!(terminal_command(path).unwrap_err().kind(), kind);
            assert!(
                matches!(open_terminal(path), Err(PlatformError::Io(error)) if error.kind() == kind)
            );
        }
    }

    #[test]
    fn terminal_scripts_are_shell_quoted_and_passed_as_one_osascript_argument() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("-資料 'quoted' $() `literal`");
        std::fs::create_dir(&folder).unwrap();
        let script = folder.join("run 'me' $(echo bad) `id`.SH");
        std::fs::write(&script, "echo safe\n").unwrap();
        let launch = script_terminal_command_with_shell(&script, Some("/bin/bash")).unwrap();
        assert_eq!(launch.get_program(), "/usr/bin/osascript");
        let args = launch.get_args().collect::<Vec<_>>();
        let expected_folder = folder.to_string_lossy().replace('\'', "'\\''");
        let expected_script = script.to_string_lossy().replace('\'', "'\\''");
        let finish = |shell: &str| {
            format!(
                "; rc=$?; printf '\\n[Script finished with status %d. Close this window or press Control-D to exit.]\\n' \"$rc\"; exec '{shell}'"
            )
        };
        let inner = format!(
            "cd -- '{expected_folder}' && '/bin/bash' '{expected_script}'{}",
            finish("/bin/bash")
        );
        let expected = format!("exec /bin/sh -c {}", shell_quote(&inner));
        assert_eq!(args.last().copied(), Some(expected.as_ref()));
        assert!(!args.iter().any(|arg| *arg == script.as_os_str()));

        std::fs::write(&script, "#!/bin/zsh\necho safe\n").unwrap();
        let zsh = script_command_line_using(&script, Some("/bin/zsh"), &|path| {
            path == Path::new("/bin/zsh")
        })
        .unwrap();
        assert!(zsh.ends_with(&format!(
            " && '/bin/zsh' '{expected_script}'{}",
            finish("/bin/zsh")
        )));

        std::fs::write(&script, "#!/opt/homebrew/bin/fish\necho safe\n").unwrap();
        let fish = script_command_line_using(&script, Some("/bin/zsh"), &|path| {
            path == Path::new("/bin/zsh")
        })
        .unwrap();
        assert!(fish.ends_with(&format!(
            " && '/opt/homebrew/bin/fish' '{expected_script}'{}",
            finish("/bin/zsh")
        )));

        std::fs::write(&script, "#!/usr/bin/env bash -e\necho safe\n").unwrap();
        let env = script_command_line_using(&script, Some("/bin/zsh"), &|path| {
            path == Path::new("/bin/zsh")
        })
        .unwrap();
        assert!(env.ends_with(&format!(
            " && '/usr/bin/env' 'bash' '-e' '{expected_script}'{}",
            finish("/bin/zsh")
        )));

        std::fs::write(&script, "echo safe\n").unwrap();
        let fallback = script_command_line_using(&script, Some("/opt/bin/fish"), &|path| {
            path == Path::new("/opt/bin/fish")
        })
        .unwrap();
        assert!(fallback.ends_with(&format!(
            " && '/opt/bin/fish' '{expected_script}'{}",
            finish("/opt/bin/fish")
        )));

        let missing_shell =
            script_command_line_using(&script, Some("/opt/bin/fish"), &|_| false).unwrap();
        assert!(missing_shell.ends_with(&format!(
            " && '/bin/sh' '{expected_script}'{}",
            finish("/bin/sh")
        )));

        let bash_only =
            script_command_line_using(&script, None, &|path| path == Path::new("/bin/bash"))
                .unwrap();
        assert!(bash_only.ends_with(&format!(
            " && '/bin/bash' '{expected_script}'{}",
            finish("/bin/bash")
        )));

        let no_shell =
            script_command_line_using(&script, None, &|path| path == Path::new("/bin/zsh"))
                .unwrap();
        assert!(no_shell.ends_with(&format!(
            " && '/bin/zsh' '{expected_script}'{}",
            finish("/bin/zsh")
        )));

        let wrapped = script_terminal_command_using(&script, Some("/bin/zsh"), &|path| {
            path == Path::new("/bin/zsh")
        })
        .unwrap()
        .get_args()
        .last()
        .unwrap()
        .to_string_lossy()
        .into_owned();
        assert_eq!(
            wrapped,
            format!("exec /bin/sh -c {}", shell_quote(&no_shell))
        );
    }

    #[test]
    fn terminal_script_commands_run_in_folder_and_keep_the_shell_alive_in_real_posix_shells() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("script folder");
        std::fs::create_dir(&folder).unwrap();
        let marker = temp.path().join("cwd.txt");
        let script = folder.join("probe.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\npwd > '{}'\nexit 7\n", marker.display()),
        )
        .unwrap();
        // `/usr/bin/true` stands in for the interactive shell that would keep Terminal open.
        let launch =
            script_terminal_command_using(&script, Some("/usr/bin/true"), &|path| path.is_file())
                .unwrap();
        let outer = launch
            .get_args()
            .last()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for shell in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            if !Path::new(shell).is_file() {
                continue;
            }
            let output = Command::new(shell).arg("-c").arg(&outer).output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "{shell}: stdout={stdout:?} stderr={stderr:?}"
            );
            assert!(
                stdout.contains("Script finished with status 7."),
                "{shell}: {stdout:?} {stderr:?}"
            );
            let cwd = std::fs::read_to_string(&marker).unwrap();
            assert_eq!(
                std::fs::canonicalize(cwd.trim()).unwrap(),
                std::fs::canonicalize(&folder).unwrap(),
                "{shell} did not run the script from its own folder"
            );
        }
    }

    #[test]
    fn terminal_scripts_reject_relative_directories_and_non_shell_names() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("run.sh");
        std::fs::write(&script, "exit 0\n").unwrap();
        let other = temp.path().join("run.command");
        std::fs::write(&other, "exit 0\n").unwrap();
        let newline = temp.path().join("line\nbreak.sh");
        std::fs::write(&newline, "exit 0\n").unwrap();
        for (path, kind) in [
            (Path::new("relative.sh"), io::ErrorKind::InvalidInput),
            (temp.path(), io::ErrorKind::InvalidInput),
            (other.as_path(), io::ErrorKind::InvalidInput),
            (&temp.path().join("missing.sh"), io::ErrorKind::NotFound),
            (newline.as_path(), io::ErrorKind::InvalidInput),
        ] {
            assert_eq!(script_terminal_command(path).unwrap_err().kind(), kind);
        }
    }

    #[test]
    fn association_change_rejects_unavailable_or_non_file_targets_before_the_system_call() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("Editor.app");
        std::fs::create_dir(&app).unwrap();
        for (path, kind) in [
            (Path::new("relative.txt"), io::ErrorKind::InvalidInput),
            (temp.path(), io::ErrorKind::InvalidInput),
            (&temp.path().join("missing.txt"), io::ErrorKind::NotFound),
        ] {
            assert!(
                matches!(set_default_application(path, &app), Err(PlatformError::Io(error)) if error.kind() == kind)
            );
        }
    }

    #[test]
    fn association_change_rejects_unavailable_or_non_bundle_applications() {
        let temp = tempfile::tempdir().unwrap();
        let document = temp.path().join("notes.txt");
        let file_bundle = temp.path().join("File.app");
        std::fs::write(&document, "notes").unwrap();
        std::fs::write(&file_bundle, "not a bundle").unwrap();
        for (app, kind) in [
            (Path::new("Editor.app"), io::ErrorKind::InvalidInput),
            (temp.path(), io::ErrorKind::InvalidInput),
            (file_bundle.as_path(), io::ErrorKind::InvalidInput),
            (&temp.path().join("Missing.app"), io::ErrorKind::NotFound),
        ] {
            assert!(
                matches!(set_default_application(&document, app), Err(PlatformError::Io(error)) if error.kind() == kind)
            );
        }
    }

    #[test]
    fn archive_handler_policy_requires_protected_scope_and_bundle_identity() {
        let system = Path::new("/System/Library/CoreServices/Applications/Archive Utility.app");
        assert!(system_archive_handler(system, "com.apple.archiveutility"));
        assert!(!system_archive_handler(system, "org.example.viewer"));
        assert!(!system_archive_handler(
            Path::new("/Applications/Archive Utility.app"),
            "com.apple.archiveutility"
        ));
        assert!(!system_archive_handler(
            Path::new("/System/Library/CoreServices-Lookalike/Finder.app"),
            "com.apple.finder"
        ));
    }

    #[test]
    fn default_application_query_rejects_relative_and_missing_paths() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(default_application_name(Path::new("relative.txt")), None);
        assert_eq!(
            default_application_name(&temp.path().join("missing.txt")),
            None
        );
    }

    #[test]
    fn default_application_query_reads_an_existing_directory_without_changing_it() {
        let temp = tempfile::tempdir().unwrap();
        assert!(default_application_name(temp.path()).is_some_and(|name| !name.is_empty()));
    }

    #[test]
    fn association_completion_propagates_success_native_error_and_user_cancellation() {
        let (send, receive) = flume::bounded(1);
        let completion = association_completion(send);
        completion.call((std::ptr::null_mut(),));
        assert!(wait_for_association(&receive).is_ok());

        for (domain, code) in [
            ("AssociationTestDomain", 42),
            ("NSCocoaErrorDomain", objc2_foundation::NSUserCancelledError),
        ] {
            // SAFETY: The domain is owned and no userInfo dictionary is supplied.
            let error = unsafe {
                NSError::errorWithDomain_code_userInfo(&NSString::from_str(domain), code, None)
            };
            completion.call((std::ptr::from_ref(&*error).cast_mut(),));
            let failure = wait_for_association(&receive).unwrap_err().to_string();
            assert!(failure.contains(&format!("{domain} ({code})")), "{failure}");
            assert!(
                failure.contains(&error.localizedDescription().to_string()),
                "{failure}"
            );
        }
    }

    #[test]
    fn association_completion_drop_is_reported_without_success() {
        let (send, receive) = flume::bounded(1);
        drop(association_completion(send));
        assert!(matches!(
            wait_for_association(&receive),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe
        ));
    }

    #[test]
    fn association_completion_survives_the_callers_block_release() {
        let (send, receive) = flume::bounded(1);
        let completion = association_completion(send);
        let system_copy = completion.clone();
        drop(completion);
        assert!(matches!(
            receive.try_recv(),
            Err(flume::TryRecvError::Empty)
        ));
        system_copy.call((std::ptr::null_mut(),));
        assert!(wait_for_association(&receive).is_ok());
    }

    #[test]
    fn association_completion_can_arrive_after_its_receiver_is_gone() {
        let (send, receive) = flume::bounded(1);
        let completion = association_completion(send);
        drop(receive);
        completion.call((std::ptr::null_mut(),));
    }
    #[test]
    fn decodes_local_file_urls_and_rejects_unsafe_or_remote_urls() {
        const MAX_URL_BYTES: usize = 4 * 4096;
        let decode_local_file_url = |url: &NSURL| local_file_url_path(url, MAX_URL_BYTES);
        autoreleasepool(|_| {
            let unicode = NSURL::URLWithString(&NSString::from_str(
                "file:///tmp/%E8%B3%87%E6%96%99%20%231/",
            ))
            .unwrap();
            assert_eq!(
                decode_local_file_url(&unicode),
                Some(PathBuf::from("/tmp/資料 #1"))
            );

            let localhost =
                NSURL::URLWithString(&NSString::from_str("file://localhost/tmp/folder")).unwrap();
            assert_eq!(
                decode_local_file_url(&localhost),
                Some(PathBuf::from("/tmp/folder"))
            );

            let backslash =
                NSURL::URLWithString(&NSString::from_str("file:///tmp/literal%5Cfolder")).unwrap();
            assert_eq!(
                decode_local_file_url(&backslash),
                Some(PathBuf::from(r"/tmp/literal\folder"))
            );

            for rejected in [
                "https://example.test/folder",
                "file://fileserver.local/share/folder",
                "file:///tmp/bad%00name",
                "file:///tmp/a/../b",
            ] {
                let url = NSURL::URLWithString(&NSString::from_str(rejected)).unwrap();
                assert_eq!(
                    decode_local_file_url(&url),
                    None,
                    "expected rejection for {rejected}"
                );
            }

            let oversized = format!("file:///tmp/{}", "a".repeat(MAX_URL_BYTES + 16));
            let url = NSURL::URLWithString(&NSString::from_str(&oversized)).unwrap();
            assert_eq!(decode_local_file_url(&url), None);
        });
    }

    #[test]
    fn batched_opening_separates_self_running_items_and_chunks_large_batches() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = tempfile::tempdir().unwrap();
        let doc = root.path().join("notes.txt");
        std::fs::write(&doc, b"hello").unwrap();
        assert!(!opens_individually(&doc));
        assert_eq!(default_application_path(Path::new("relative.txt")), None);
        assert_eq!(
            default_application_path(&root.path().join("missing.txt")),
            None
        );

        let tool = root.path().join("runme");
        std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(opens_individually(&tool));

        let plain_no_ext = root.path().join("README");
        std::fs::write(&plain_no_ext, b"text").unwrap();
        std::fs::set_permissions(&plain_no_ext, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!opens_individually(&plain_no_ext));

        for individual in [
            "/Applications/Editor.app",
            "/tmp/link.url",
            "/tmp/link.webloc",
            "/tmp/script.command",
            "/tmp/installer.pkg",
            "/tmp/disk.dmg",
            "/tmp/run.sh",
            "relative/notes.txt",
        ] {
            assert!(opens_individually(Path::new(individual)), "{individual}");
        }

        assert_eq!(
            enclosing_app_bundle(Path::new("/Applications/ArkeX.app/Contents/MacOS/arkex")),
            Some(PathBuf::from("/Applications/ArkeX.app"))
        );
        assert_eq!(
            enclosing_app_bundle(Path::new("/usr/local/bin/arkex")),
            None
        );

        let many: Vec<PathBuf> = (0..(OPEN_BATCH_MAX_FILES + 5))
            .map(|i| root.path().join(format!("clip-{i:04}.mp4")))
            .collect();
        let chunks = open_batch_chunks(&many);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), OPEN_BATCH_MAX_FILES);
        assert_eq!(chunks[1].len(), 5);
    }

    #[test]
    fn default_application_path_resolves_a_visible_bundle_for_a_text_file() {
        let root = tempfile::tempdir().unwrap();
        let doc = root.path().join("notes.txt");
        std::fs::write(&doc, b"hello").unwrap();
        let default_app = default_application_path(&doc).expect("text file has a default app");
        assert!(is_application_bundle_path(&default_app), "{default_app:?}");
        assert!(default_application_name(&doc).is_some());
    }

    #[test]
    fn custom_command_resolves_bare_programs_and_reports_missing_ones() {
        let root = tempfile::tempdir().unwrap();
        assert!(run_command(Path::new("true"), std::ffi::OsStr::new(""), root.path()).is_ok());
        assert!(matches!(
            run_command(Path::new("definitely-missing-arkex-binary-12345"), std::ffi::OsStr::new(""), root.path()),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::NotFound
        ));
        assert!(matches!(
            run_command(Path::new("true"), std::ffi::OsStr::new("\"unterminated"), root.path()),
            Err(PlatformError::Io(error)) if error.kind() == io::ErrorKind::InvalidInput
        ));
    }
}
