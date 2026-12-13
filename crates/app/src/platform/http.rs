//! HTTPS GETs for update checks and downloads, through the system's own HTTP stack so its
//! certificate store and proxy settings apply (WinHTTP on Windows, URLSession on macOS).
//! Call from a background thread.

pub(crate) use arke_platform::http::HttpError;

/// The fork's product identity in HTTP requests.
pub(super) fn user_agent() -> String {
    format!("ArkeX/{}", crate::build_info::VERSION)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) use super::port::http::get_text;
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) use super::port::http::{get_resumed_via, get_text_via};

/// GETs `url` and returns the body as text.
#[cfg(windows)]
pub(crate) fn get_text(url: &str, headers: &[&str]) -> Result<String, HttpError> {
    super::windows::http::get_text(&user_agent(), url, headers)
}

#[cfg(target_os = "macos")]
pub(crate) fn get_text(url: &str, headers: &[&str]) -> Result<String, HttpError> {
    arke_platform::macos::http::get_text(&user_agent(), url, headers)
}

/// [`get_text`] through the HTTP proxy `proxy` (`host:port`) when given.
#[cfg(windows)]
pub(crate) fn get_text_via(
    url: &str,
    headers: &[&str],
    proxy: Option<&str>,
) -> Result<String, HttpError> {
    super::windows::http::get_text_via(&user_agent(), url, headers, proxy)
}

/// GETs `url` into `file`, continuing after what the file already holds (a download stopped
/// earlier). `progress(done, total)` counts the whole file and returns `false` to stop
/// ([`HttpError::Stopped`]). Through the HTTP proxy `proxy` (`host:port`) when given.
#[cfg(windows)]
pub(crate) fn get_resumed_via(
    url: &str,
    file: &mut std::fs::File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    super::windows::http::get_resumed_via(&user_agent(), url, file, progress, proxy)
}

/// Uses URLSession's system proxy configuration unless an explicit proxy is provided.
#[cfg(target_os = "macos")]
pub(crate) fn get_text_via(
    url: &str,
    headers: &[&str],
    proxy: Option<&str>,
) -> Result<String, HttpError> {
    match proxy {
        None => get_text(url, headers),
        Some(proxy) => {
            arke_platform::http::blocking::get_text_via(&user_agent(), url, headers, Some(proxy))
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use super::unported::http::get_resumed_via;
