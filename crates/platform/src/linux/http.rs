//! Linux WebDAV error mapping over the shared blocking HTTP implementation.

pub use crate::http::blocking::*;
use arke_remote::RemoteError;
use std::io;

/// What a failed WebDAV request means for the user. `host` is the server's name.
#[must_use]
pub fn describe(error: &ureq::Error, host: &str) -> RemoteError {
    match error {
        ureq::Error::HostNotFound => RemoteError::NoSuchHost(host.to_owned()),
        ureq::Error::ConnectionFailed => RemoteError::Unreachable(host.to_owned()),
        ureq::Error::Timeout(_) => RemoteError::Timeout,
        ureq::Error::Io(io) => describe_io(io, host),
        other if is_certificate_text(&other.to_string()) => RemoteError::Certificate,
        other => RemoteError::Server(error_text(other)),
    }
}

/// [`describe`] for an I/O failure.
#[must_use]
pub fn describe_io(error: &io::Error, host: &str) -> RemoteError {
    use io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset, HostUnreachable,
        NetworkUnreachable, TimedOut, UnexpectedEof,
    };
    if let Some(inner) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
    {
        return describe(inner, host);
    }
    match error.kind() {
        ConnectionRefused | HostUnreachable | NetworkUnreachable => {
            RemoteError::Unreachable(host.to_owned())
        }
        TimedOut => RemoteError::Timeout,
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof => RemoteError::Lost,
        _ if is_certificate_text(&error.to_string()) => RemoteError::Certificate,
        _ => RemoteError::Server(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Network failures map to the same user-facing errors as on Windows.
    #[test]
    fn failures_map_to_remote_errors() {
        assert!(matches!(
            describe(&ureq::Error::HostNotFound, "h"),
            RemoteError::NoSuchHost(host) if host == "h"
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::ConnectionRefused.into(), "h"),
            RemoteError::Unreachable(_)
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::ConnectionReset.into(), "h"),
            RemoteError::Lost
        ));
        assert!(matches!(
            describe_io(&io::ErrorKind::TimedOut.into(), "h"),
            RemoteError::Timeout
        ));
        assert!(matches!(
            describe_io(
                &io::Error::other("invalid peer certificate: UnknownIssuer"),
                "h"
            ),
            RemoteError::Certificate
        ));
    }
}
