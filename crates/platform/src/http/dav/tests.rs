// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use std::io::{BufRead as _, BufReader};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

struct Server {
    base: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn start(handle: impl Fn(ureq::http::Request<Vec<u8>>) -> Vec<u8> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stopped.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing HTTP request");
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(error) => panic!("accept: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let reply = handle(read_request(&stream));
                let _ = stream.write_all(&reply);
            }
        });
        Self {
            base,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.worker.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

fn read_request(stream: &TcpStream) -> ureq::http::Request<Vec<u8>> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let mut request = ureq::http::Request::builder()
        .method(parts.next().unwrap())
        .uri(parts.next().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(
            reader.read_line(&mut line).unwrap(),
            0,
            "incomplete HTTP headers"
        );
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        request = request.header(name, value.trim());
    }
    let len: u64 = request
        .headers_ref()
        .unwrap()
        .get("content-length")
        .map_or(0, |value| value.to_str().unwrap().parse().unwrap());
    let mut body = Vec::new();
    reader.take(len).read_to_end(&mut body).unwrap();
    request.body(body).unwrap()
}

fn response(status: u16, body: &[u8]) -> Vec<u8> {
    let mut reply = format!(
        "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    reply.extend_from_slice(body);
    reply
}

#[test]
fn streams_uploads_and_downloads_with_progress() {
    let payload = vec![b'x'; CHUNK * 3 + 17];
    let expected = payload.clone();
    let server = Server::start(move |request| match request.method().as_str() {
        "PUT" => {
            assert_eq!(request.body(), &expected);
            assert_eq!(
                request.headers()["content-length"],
                expected.len().to_string()
            );
            response(201, b"")
        }
        "GET" => response(200, &expected),
        method => panic!("unexpected method: {method}"),
    });
    let http = webdav_transport().unwrap();
    let mut uploaded = Vec::new();
    assert_eq!(
        http.send(
            Request {
                method: "PUT",
                url: server.base.clone(),
                headers: Vec::new(),
                body: Body::Stream {
                    reader: &mut payload.as_slice(),
                    len: payload.len() as u64
                },
                elsewhere: Vec::new(),
            },
            &mut Vec::new(),
            &mut |n| {
                uploaded.push(n);
                true
            }
        )
        .unwrap(),
        201
    );
    assert_eq!(uploaded.last(), Some(&(payload.len() as u64)));
    let mut out = Vec::new();
    let mut downloaded = Vec::new();
    assert_eq!(
        http.send(
            Request {
                method: "GET",
                url: server.base.clone(),
                headers: Vec::new(),
                body: Body::Empty,
                elsewhere: Vec::new(),
            },
            &mut out,
            &mut |n| {
                downloaded.push(n);
                true
            }
        )
        .unwrap(),
        200
    );
    assert_eq!(out, payload);
    assert_eq!(downloaded.last(), Some(&(payload.len() as u64)));
}

#[test]
fn cancelled_downloads_and_local_write_failures_are_reported() {
    struct Denied;
    impl Write for Denied {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let server = Server::start(|_| response(200, &vec![b'x'; CHUNK * 4]));
    let http = webdav_transport().unwrap();
    let request = || Request {
        method: "GET",
        url: server.base.clone(),
        headers: Vec::new(),
        body: Body::Empty,
        elsewhere: Vec::new(),
    };
    let mut out = Vec::new();
    assert!(matches!(
        http.send(request(), &mut out, &mut |_| false),
        Err(RemoteError::Cancelled)
    ));
    assert!(out.len() < CHUNK * 4);
    assert!(
        matches!(http.send(request(), &mut Denied, &mut |_| true), Err(RemoteError::Local(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
}

#[test]
fn truncated_downloads_are_not_successful() {
    let server = Server::start(|_| {
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\npartial".to_vec()
    });
    assert!(matches!(
        webdav_transport().unwrap().send(
            Request {
                method: "GET",
                url: server.base.clone(),
                headers: Vec::new(),
                body: Body::Empty,
                elsewhere: Vec::new(),
            },
            &mut Vec::new(),
            &mut |_| true
        ),
        Err(RemoteError::Lost)
    ));
}

#[test]
fn upload_cancellation_and_truncated_sources_are_reported() {
    let server = Server::start(|_| response(201, b""));
    let http = webdav_transport().unwrap();
    let send = |reader: &mut dyn Read, len, progress: Progress<'_>| {
        http.send(
            Request {
                method: "PUT",
                url: server.base.clone(),
                headers: Vec::new(),
                body: Body::Stream { reader, len },
                elsewhere: Vec::new(),
            },
            &mut Vec::new(),
            progress,
        )
    };
    let data = vec![b'x'; CHUNK * 3];
    assert!(matches!(
        send(&mut data.as_slice(), data.len() as u64, &mut |_| false),
        Err(RemoteError::Cancelled)
    ));
    assert!(matches!(
        send(&mut b"short".as_slice(), 100, &mut |_| true),
        Err(RemoteError::Lost)
    ));
}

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

fn redirect(status: u16, location: &str) -> String {
    format!(
        "HTTP/1.1 {status} Moved\r\nLocation: {location}\r\nContent-Length: 0\r\n\
         Connection: close\r\n\r\n"
    )
}

/// Against a real server: a redirect on the same server is followed with the login; one to
/// another server, and an upload's, come back as their status; a loop stops after
/// [`MAX_REDIRECTS`].
#[test]
fn a_webdav_request_follows_redirects_on_its_own_server() {
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let server = Server::start(move |request| {
        let method = request.method().as_str();
        let path = request.uri().path();
        let auth = request.headers()["authorization"].to_str().unwrap();
        log.lock().push(format!("{method} {path} {auth}"));
        match path {
            "/a" => {
                assert_eq!(request.body(), b"<x/>");
                redirect(301, "/b").into_bytes()
            }
            "/b" if method == "PROPFIND" => {
                assert_eq!(request.body(), b"<x/>");
                response(200, b"ok")
            }
            "/away" => redirect(302, "http://127.0.0.1:9/x").into_bytes(),
            "/up" => redirect(307, "/b").into_bytes(),
            "/loop" => redirect(302, "/loop").into_bytes(),
            _ => response(200, b"ok"),
        }
    });
    let http = UreqTransport::new().unwrap();
    let ask = |method: &'static str, path: &str, body: Body<'_>, out: &mut Vec<u8>| {
        http.send(
            Request {
                method,
                url: format!("{}{path}", server.base),
                headers: vec![("Authorization", "Basic dTpw".into())],
                body,
                elsewhere: Vec::new(),
            },
            out,
            &mut |_| true,
        )
    };
    let send = |method: &'static str, path: &str, body: Body<'_>, out: &mut Vec<u8>| {
        ask(method, path, body, out).unwrap()
    };

    let mut out = Vec::new();
    assert_eq!(send("PROPFIND", "/a", Body::Bytes(b"<x/>"), &mut out), 200);
    assert_eq!(out, b"ok");
    assert_eq!(
        *seen.lock(),
        ["PROPFIND /a Basic dTpw", "PROPFIND /b Basic dTpw"],
        "the same request again, login and all"
    );

    seen.lock().clear();
    assert!(matches!(
        ask("GET", "/away", Body::Empty, &mut Vec::new()),
        Err(RemoteError::Elsewhere(other)) if other == "http://127.0.0.1:9"
    ));
    assert_eq!(*seen.lock(), ["GET /away Basic dTpw"]);

    seen.lock().clear();
    let mut data: &[u8] = b"data";
    let upload = Body::Stream {
        reader: &mut data,
        len: 4,
    };
    assert_eq!(send("PUT", "/up", upload, &mut Vec::new()), 307);
    assert_eq!(*seen.lock(), ["PUT /up Basic dTpw"]);

    seen.lock().clear();
    assert_eq!(send("GET", "/loop", Body::Empty, &mut Vec::new()), 302);
    assert_eq!(seen.lock().len(), MAX_REDIRECTS + 1);
}

#[test]
fn cross_server_redirect_asks_then_follows_without_credentials() {
    let storage_auth = Arc::new(parking_lot::Mutex::new(Vec::<Option<String>>::new()));
    let storage_seen = Arc::clone(&storage_auth);
    let storage = Server::start(move |request| {
        let auth = request
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        storage_seen.lock().push(auth);
        assert_eq!(request.uri().path(), "/blob/file.bin");
        response(200, b"payload")
    });
    let target = format!("{}/blob/file.bin", storage.base);
    let origin = Server::start(move |request| {
        assert_eq!(request.headers()["authorization"], "Basic dTpw");
        redirect(302, &target).into_bytes()
    });
    let http = UreqTransport::new().unwrap();
    let mut out = Vec::new();
    let denied = http.send(
        Request {
            method: "GET",
            url: format!("{}/files/file.bin", origin.base),
            headers: vec![("Authorization", "Basic dTpw".into())],
            body: Body::Empty,
            elsewhere: Vec::new(),
        },
        &mut out,
        &mut |_| true,
    );
    assert!(matches!(
        denied,
        Err(RemoteError::Elsewhere(server)) if server == storage.base
    ));
    assert!(storage_auth.lock().is_empty());

    let status = http
        .send(
            Request {
                method: "GET",
                url: format!("{}/files/file.bin", origin.base),
                headers: vec![("Authorization", "Basic dTpw".into())],
                body: Body::Empty,
                elsewhere: vec![storage.base.clone()],
            },
            &mut out,
            &mut |_| true,
        )
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(out, b"payload");
    assert_eq!(*storage_auth.lock(), [None]);
}
