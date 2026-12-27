// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared HTTP failures and request validation.

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod blocking;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod dav;

/// Why an HTTPS GET failed. Display is the text shown in Settings > About.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The URL is not `https://`.
    #[error("only https is supported: {url}")]
    NotHttps {
        /// The rejected URL.
        url: String,
    },
    /// The URL has no usable host or port.
    #[error("not a valid URL: {url}")]
    BadUrl {
        /// The rejected URL.
        url: String,
    },
    /// The system's HTTP stack failed (no network, TLS, proxy, timeout, ...): its text.
    #[error("{0}")]
    System(String),
    /// The server answered with a status other than 200.
    #[error("HTTP {0}")]
    Status(u32),
    /// The body could not be written to the destination.
    #[error("{0}")]
    Write(#[source] std::io::Error),
    /// The body is not UTF-8 text.
    #[error("{0}")]
    NotText(#[from] std::string::FromUtf8Error),
    /// The caller stopped the download.
    #[error("stopped")]
    Stopped,
}

/// A WinHTTP call failed (no network, TLS, proxy, timeout, ...): its text, which the system
/// message table doesn't have for WinHTTP's own codes.
#[cfg(windows)]
impl From<windows::core::Error> for HttpError {
    fn from(error: windows::core::Error) -> Self {
        Self::System(arke_remote::http::error_text(&error))
    }
}

/// `url` has to be an `https://` URL with a host and, if it names one, a valid port.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn check_https(url: &str) -> Result<(), HttpError> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(if url.starts_with("http://") {
            HttpError::NotHttps {
                url: url.to_owned(),
            }
        } else {
            HttpError::BadUrl {
                url: url.to_owned(),
            }
        });
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        match v6.split_once(']') {
            Some((host, tail)) => match tail.strip_prefix(':') {
                Some(port) => (host, Some(port)),
                None if tail.is_empty() => (host, None),
                None => ("", None),
            },
            None => ("", None),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port_ok = port.is_none_or(|port| port.parse::<u16>().is_ok());
    if host.is_empty() || !port_ok {
        return Err(HttpError::BadUrl {
            url: url.to_owned(),
        });
    }
    Ok(())
}

/// A `Name: value` header line taken apart.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn split_header(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.split_once(':')?;
    let name = name.trim();
    (!name.is_empty()).then_some((name, value.trim()))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;

    /// Only `https://` URLs are fetched, and the ones that can't be taken apart are refused.
    #[test]
    fn only_https_urls_are_fetched() {
        assert!(check_https("https://api.github.com/repos/a/b/releases?per_page=30").is_ok());
        assert!(check_https("https://[::1]:8443/x").is_ok());
        assert!(check_https("https://user@host?q=1").is_ok());
        assert!(matches!(
            check_https("http://example.com/x"),
            Err(HttpError::NotHttps { .. })
        ));
        assert!(matches!(
            check_https("ftp://example.com/x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https://example.com:port/x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https:///x"),
            Err(HttpError::BadUrl { .. })
        ));
        assert!(matches!(
            check_https("https://[::1"),
            Err(HttpError::BadUrl { .. })
        ));
    }

    /// Header lines are split at the first colon.
    #[test]
    fn header_lines_are_split() {
        assert_eq!(
            split_header("Accept: application/vnd.github+json"),
            Some(("Accept", "application/vnd.github+json"))
        );
        assert_eq!(
            split_header("Range: bytes=10-"),
            Some(("Range", "bytes=10-"))
        );
        assert_eq!(split_header("no colon"), None);
        assert_eq!(split_header(": value"), None);
    }
}
