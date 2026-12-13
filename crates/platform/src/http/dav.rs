//! Blocking WebDAV HTTP for macOS and Linux over ureq. Uses the system certificate trust
//! and environment proxy settings; it does not resolve macOS system proxies or PAC scripts.
//! Plain HTTP is allowed only when the protocol layer permits it for the location.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use arke_remote::dav::{Body, Progress, Request, Transport};
use arke_remote::{RemoteError, RemoteResult};
use ureq::SendBody;

use super::blocking::{Options, agent, error_text, host_of, is_certificate_text};

/// The size of the pieces a download is read in.
const CHUNK: usize = 256 * 1024;

/// Redirects one request follows at most, as on Windows.
const MAX_REDIRECTS: usize = 5;

/// Where a redirect from `from` to `location` (a URL, `//host/path` or a path on the server)
/// goes, when it is followed: only within the same scheme, host and port, with the request as it
/// was, login and all (Windows' `arke_remote::http::redirect_target`). `None` for another server,
/// another scheme (https to http included) or a relative path.
fn same_server_redirect(from: &str, location: &str) -> Option<String> {
    use ureq::http::Uri;
    let origin: Uri = from.parse().ok()?;
    let scheme = origin.scheme_str()?;
    let authority = origin.authority()?;
    let location = location.trim();
    let target = if location.starts_with("https://") || location.starts_with("http://") {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        format!("{scheme}://{authority}{location}")
    } else {
        return None;
    };
    let next: Uri = target.parse().ok()?;
    let port = |uri: &Uri| {
        uri.port_u16().or_else(|| match uri.scheme_str() {
            Some("https") => Some(443),
            Some("http") => Some(80),
            _ => None,
        })
    };
    let same = next.scheme_str() == Some(scheme)
        && next
            .host()
            .zip(origin.host())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && port(&next).is_some()
        && port(&next) == port(&origin);
    same.then_some(target)
}

/// HTTP for WebDAV, one client (and its connections) for the app's lifetime.
struct UreqTransport {
    /// Shared by every request.
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Makes the client (no network access yet).
    fn new() -> RemoteResult<Self> {
        let agent = agent(
            "ArkeX",
            None,
            Options {
                https_only: false,
                follow_redirects: false,
                connect: Duration::from_secs(10),
            },
        )
        .map_err(|e| RemoteError::Server(error_text(&e)))?;
        Ok(Self { agent })
    }

    /// Sends `builder` with `body` and returns the response.
    fn run(
        &self,
        builder: ureq::http::request::Builder,
        body: SendBody<'_>,
    ) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = builder.body(body)?;
        self.agent.run(request)
    }
}

/// An upload's source: counts what goes out for the progress callback, which can stop it, and
/// remembers why it stopped, as ureq only reports "I/O error" for what a reader fails with.
struct Upload<'a> {
    /// The caller's bytes.
    reader: &'a mut dyn Read,
    /// Bytes still to send (the `Content-Length` promised them, no more).
    left: u64,
    /// Bytes sent so far.
    sent: u64,
    /// The caller's progress callback; `false` stops.
    progress: &'a mut dyn FnMut(u64) -> bool,
    /// Why reading stopped: the user's cancel, or the source's own failure.
    stopped: Option<RemoteError>,
}

impl Read for Upload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = usize::try_from(self.left).map_or(buf.len(), |left| left.min(buf.len()));
        let read = match self.reader.read(&mut buf[..want]) {
            Ok(0) => {
                // The source ended before the length it promised: sending on would corrupt
                // the file on the server.
                self.stopped = Some(RemoteError::Lost);
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok(read) => read,
            Err(err) => {
                self.stopped = Some(RemoteError::Local(io::Error::new(
                    err.kind(),
                    err.to_string(),
                )));
                return Err(err);
            }
        };
        self.left -= read as u64;
        self.sent += read as u64;
        if (self.progress)(self.sent) {
            Ok(read)
        } else {
            self.stopped = Some(RemoteError::Cancelled);
            Err(io::Error::other("cancelled"))
        }
    }
}

impl Transport for UreqTransport {
    /// Follows redirects within the same server itself ([`same_server_redirect`]); one to another
    /// server is the caller's to decide on (its status comes back), and an upload's isn't
    /// followed, its body being sent already. As WinHTTP's transport does on Windows.
    fn send(
        &self,
        request: Request<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<u16> {
        let Request {
            method,
            mut url,
            headers,
            mut body,
        } = request;
        let mut redirects = 0;
        loop {
            let (status, location) =
                self.once(method, &url, &headers, &mut body, out, &mut *progress)?;
            let again = !matches!(body, Body::Stream { .. }) && redirects < MAX_REDIRECTS;
            let next = location
                .filter(|_| again && (300..400).contains(&status))
                .and_then(|location| same_server_redirect(&url, &location));
            let Some(next) = next else {
                return Ok(status);
            };
            url = next;
            redirects += 1;
        }
    }
}

impl UreqTransport {
    /// One request without following a redirect: its status, and where a redirect points.
    fn once(
        &self,
        method: &'static str,
        url: &str,
        headers: &[(&'static str, String)],
        body: &mut Body<'_>,
        out: &mut dyn Write,
        progress: Progress<'_>,
    ) -> RemoteResult<(u16, Option<String>)> {
        let host = host_of(url).to_owned();
        let mut builder = ureq::http::Request::builder().method(method).uri(url);
        for (name, value) in headers {
            builder = builder.header(*name, value.as_str());
        }
        // Each arm sends the whole request. What stopped an upload is known only there.
        let (sent, stopped) = match body {
            Body::Empty => (self.run(builder, SendBody::none()), None),
            Body::Bytes(bytes) => {
                let mut rest: &[u8] = bytes;
                builder = builder.header("Content-Length", bytes.len());
                (self.run(builder, SendBody::from_reader(&mut rest)), None)
            }
            Body::Stream { reader, len } => {
                builder = builder.header("Content-Length", *len);
                let mut upload = Upload {
                    reader: &mut **reader,
                    left: *len,
                    sent: 0,
                    progress: &mut *progress,
                    stopped: None,
                };
                let sent = self.run(builder, SendBody::from_reader(&mut upload));
                (sent, upload.stopped.take())
            }
        };
        let mut response = match sent {
            Ok(response) => response,
            Err(err) => return Err(stopped.unwrap_or_else(|| describe(&err, &host))),
        };
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Ok((status, location));
        }
        // Error bodies are HTML pages: not worth reading.
        if !(200..300).contains(&status) {
            return Ok((status, None));
        }
        let mut reader = response.body_mut().as_reader();
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        loop {
            let read = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(read) => read,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(describe_io(&err, &host)),
            };
            out.write_all(&buf[..read])?;
            done += read as u64;
            if !progress(done) {
                return Err(RemoteError::Cancelled);
            }
        }
        Ok((status, None))
    }
}

/// The HTTP transport WebDAV uses: ureq with the system's certificates. `None` when it can't be
/// had (logged).
#[must_use]
pub fn webdav_transport() -> Option<Arc<dyn Transport>> {
    match UreqTransport::new() {
        Ok(http) => Some(Arc::new(http)),
        Err(err) => {
            log::error!("HTTP unavailable, WebDAV disabled: {err}");
            None
        }
    }
}

/// What a failed WebDAV request means for the user. `host` is the server's name.
fn describe(error: &ureq::Error, host: &str) -> RemoteError {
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
fn describe_io(error: &io::Error, host: &str) -> RemoteError {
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
mod tests;
