// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

use super::*;
use objc2::rc::Retained;
use objc2::{AnyThread, ClassType, Message, define_class};
use objc2_foundation::{
    NSArray, NSDictionary, NSURLCacheStoragePolicy, NSURLProtocol, NSURLProtocolClient,
    NSURLRequest, NSURLSessionConfiguration,
};
use std::io::{Read, Seek, Write};

define_class!(
    // SAFETY: Stateless protocol installed only in the private test configuration.
    #[unsafe(super(NSURLProtocol))]
    struct DownloadFixture;

    impl DownloadFixture {
        #[unsafe(method(canInitWithRequest:))]
        fn accepts(request: &NSURLRequest) -> bool {
            request.URL().and_then(|url| url.host()).is_some_and(|host| host.to_string() == "download.invalid")
        }

        #[unsafe(method_id(canonicalRequestForRequest:))]
        fn canonical(request: &NSURLRequest) -> Retained<NSURLRequest> {
            request.retain()
        }

        #[unsafe(method(startLoading))]
        fn start(&self) {
            self.serve();
        }

        #[unsafe(method(stopLoading))]
        fn stop(&self) {}
    }
);

impl DownloadFixture {
    fn serve(&self) {
        let Some(client) = self.client() else { return };
        let request = self.request();
        let Some(url) = request.URL() else { return };
        let path = url.path().map_or_default(|p| p.to_string());
        let header = |name| {
            request
                .valueForHTTPHeaderField(&NSString::from_str(name))
                .map(|s| s.to_string())
        };
        let expected_range = (path != "/fresh").then_some("bytes=3-");
        let valid = header("User-Agent").as_deref() == Some("ArkeX/test")
            && header("Accept-Encoding").as_deref() == Some("identity")
            && header("Range").as_deref() == expected_range;
        if path == "/idle" && valid {
            return;
        }
        let (status, field, value) = if valid {
            match path.as_str() {
                "/append" => (206, "Content-Range", "bytes 3-5/6"),
                "/wrong" => (206, "Content-Range", "bytes 2-4/5"),
                "/unknown" => (206, "Content-Range", "bytes 3-5/*"),
                "/segment" => (206, "Content-Range", "bytes 3-5/7"),
                "/complete" => (416, "Content-Range", "bytes */3"),
                "/mismatch" => (416, "Content-Range", "bytes */4"),
                "/encoded" => (200, "Content-Encoding", "gzip"),
                "/empty" => (200, "Content-Length", "0"),
                "/short" => (200, "Content-Length", "8"),
                "/large" => (200, "Content-Length", "1048576"),
                _ => (200, "Content-Encoding", "identity"),
            }
        } else {
            (400, "Content-Length", "3")
        };
        let fields = NSDictionary::from_slices(
            &[&*NSString::from_str(field)],
            &[&*NSString::from_str(value)],
        );
        let Some(response) = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &url,
            status,
            None,
            Some(&fields),
        ) else {
            return;
        };
        client.URLProtocol_didReceiveResponse_cacheStoragePolicy(
            self,
            &response,
            NSURLCacheStoragePolicy::NotAllowed,
        );
        if path != "/empty" {
            let data = if path == "/large" {
                NSData::from_vec(vec![1; 1_048_576])
            } else {
                NSData::with_bytes(b"def")
            };
            client.URLProtocol_didLoadData(self, &data);
        }
        client.URLProtocolDidFinishLoading(self);
    }
}

fn download(
    path: &str,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> (Result<(), HttpError>, Vec<u8>) {
    autoreleasepool(|_| {
        let mut file = tempfile::tempfile().unwrap();
        if path != "fresh" {
            file.write_all(b"abc").unwrap();
            file.rewind().unwrap();
        }
        let config = NSURLSessionConfiguration::ephemeralSessionConfiguration();
        let classes = NSArray::from_slice(&[DownloadFixture::class()]);
        // SAFETY: DownloadFixture is a concrete NSURLProtocol subclass.
        unsafe { config.setProtocolClasses(Some(&classes)) };
        let result = download_native(
            "ArkeX/test",
            &format!("https://download.invalid/{path}"),
            &mut file,
            progress,
            &config,
            Duration::from_secs(2),
        );
        let mut bytes = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut bytes).unwrap();
        (result, bytes)
    })
}

#[test]
fn verified_range_appends_to_actual_end_with_whole_file_progress() {
    let mut last = None;
    let (result, bytes) = download("append", &mut |done, total| {
        last = Some((done, total));
        true
    });
    result.unwrap();
    assert_eq!(bytes, b"abcdef");
    assert_eq!(last, Some((6, Some(6))));
}

#[test]
fn full_response_restarts_even_when_empty_or_length_is_unknown() {
    for path in ["restart", "fresh"] {
        let mut last = None;
        let (result, bytes) = download(path, &mut |done, total| {
            last = Some((done, total));
            true
        });
        result.unwrap();
        assert_eq!(bytes, b"def");
        assert_eq!(last, Some((3, None)));
    }
    let (result, bytes) = download("empty", &mut |_, _| true);
    result.unwrap();
    assert!(bytes.is_empty());
}

#[test]
fn invalid_range_or_encoding_preserves_prefix() {
    for path in ["wrong", "unknown", "segment", "mismatch", "encoded"] {
        let (result, bytes) = download(path, &mut |_, _| true);
        if path == "mismatch" {
            assert!(matches!(result, Err(HttpError::Status(416))));
        } else {
            assert!(
                matches!(result, Err(HttpError::System(_))),
                "{path}: {result:?}"
            );
        }
        assert_eq!(bytes, b"abc", "{path}");
    }
}

#[test]
fn matching_unsatisfied_range_skips_error_body() {
    let (result, bytes) = download("complete", &mut |_, _| true);
    result.unwrap();
    assert_eq!(bytes, b"abc");
}

#[test]
fn truncated_response_fails_and_keeps_written_bytes() {
    let (result, bytes) = download("short", &mut |_, _| true);
    assert!(result.is_err());
    assert_eq!(bytes, b"def");
}

#[test]
fn cancellation_stops_a_large_callback_before_queued_data_or_completion() {
    let mut written = 0;
    let (result, bytes) = download("large", &mut |done, total| {
        if done > 0 && total == Some(1_048_576) {
            written = done;
            return false;
        }
        true
    });
    assert!(matches!(result, Err(HttpError::Stopped)));
    assert!((1..=65_536).contains(&written));
    assert_eq!(bytes, vec![1; usize::try_from(written).unwrap()]);
}

#[test]
fn idle_request_can_be_stopped_before_response() {
    let (result, bytes) = download("idle", &mut |_, _| false);
    assert!(matches!(result, Err(HttpError::Stopped)));
    assert_eq!(bytes, b"abc");
}

#[test]
fn complete_response_rechecks_partial_file_length() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abc").unwrap();
    let other = file.try_clone().unwrap();
    let mut progress = |_, _| true;
    let mut download = Download::new(&mut file, &mut progress).unwrap();
    other.set_len(2).unwrap();
    let action = download::validate(416, 3, None, Some("bytes */3"), None).unwrap();
    assert!(
        download
            .start(action)
            .and_then(|_| download.finish())
            .is_err()
    );
}

#[test]
fn proxy_range_metadata_must_match_the_whole_remaining_body() {
    let response = |length: &str| {
        ureq::http::Response::builder()
            .status(206)
            .header("content-range", "Bytes 3-5/6")
            .header("content-length", length)
            .body(ureq::Body::builder().data(b"def"))
            .unwrap()
    };
    let mut valid = response("3");
    assert!(download::proxy_response(&valid, 3).is_ok());
    assert!(download::proxy_response(&valid, 0).is_err());
    for length in ["2", "+3", "3, 3", "18446744073709551616"] {
        assert!(download::proxy_response(&response(length), 3).is_err());
    }
    valid
        .headers_mut()
        .append("content-range", "bytes 3-5/6".parse().unwrap());
    assert!(download::proxy_response(&valid, 3).is_err());
}

#[test]
fn overlong_chunk_is_rejected_before_appending() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abc").unwrap();
    let mut progress = |_, _| true;
    let mut download = Download::new(&mut file, &mut progress).unwrap();
    let action = download::validate(206, 3, None, Some("bytes 3-5/6"), None).unwrap();
    download.start(action).unwrap();
    assert!(download.write(b"defg").is_err());
    assert_eq!(file.metadata().unwrap().len(), 3);
}

#[test]
fn cloned_handle_growth_prevents_restart_truncation() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abc").unwrap();
    let mut other = file.try_clone().unwrap();
    let mut progress = |_, _| true;
    let mut download = Download::new(&mut file, &mut progress).unwrap();
    other.write_all(b"d").unwrap();
    let action = download::validate(200, 3, Some("2"), None, None).unwrap();
    let result = download.start(action);
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"abcd");
    assert!(result.is_err());
}

fn resume_with_cloned_handle(
    mut change: impl FnMut(&mut File),
) -> (Result<(), HttpError>, Vec<u8>) {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abc").unwrap();
    let mut other = file.try_clone().unwrap();
    let mut progress = |done, total| {
        if (done, total) == (4, Some(6)) {
            change(&mut other);
        }
        true
    };
    let mut download = Download::new(&mut file, &mut progress).unwrap();
    let action = download::validate(206, 3, None, Some("bytes 3-5/6"), None).unwrap();
    download.start(action).unwrap();
    download.write(b"d").unwrap();
    let result = download.write(b"ef").and_then(|()| download.finish());
    let mut bytes = Vec::new();
    file.rewind().unwrap();
    file.read_to_end(&mut bytes).unwrap();
    (result, bytes)
}

#[test]
fn cloned_handle_shrink_between_chunks_cannot_leave_a_hole() {
    let (result, bytes) = resume_with_cloned_handle(|other| other.set_len(2).unwrap());
    assert_eq!(bytes, b"ab");
    assert!(result.is_err());
}

#[test]
fn cloned_handle_seek_between_chunks_cannot_overwrite_prefix() {
    let (result, bytes) = resume_with_cloned_handle(|other| other.rewind().unwrap());
    result.unwrap();
    assert_eq!(bytes, b"abcdef");
}
