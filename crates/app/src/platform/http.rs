// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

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
pub(crate) fn get_resumed_via(
    url: &str,
    file: &mut std::fs::File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    arke_platform::macos::http::get_resumed_via(&user_agent(), url, file, progress, proxy)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Seek, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn resumed_download_uses_explicit_proxy_and_keeps_partial_on_rejection() {
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = proxy.local_addr().unwrap().to_string();
        let download = std::thread::spawn(move || {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(b"part").unwrap();
            let result = get_resumed_via(
                "https://download.invalid/item",
                &mut file,
                &mut |_, _| true,
                Some(&address),
            );
            file.rewind().unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (result, bytes)
        });
        proxy.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let mut request = String::new();
        while !download.is_finished() && start.elapsed() < Duration::from_secs(5) {
            if let Ok((mut stream, _)) = proxy.accept() {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                stream
                    .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(request.starts_with("CONNECT download.invalid:443 "));
        let (result, bytes) = download.join().unwrap();
        assert!(result.is_err());
        assert_eq!(bytes, b"part");
    }
}
