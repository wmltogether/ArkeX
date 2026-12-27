// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! One private serial delegate queue per request, with bounded delivery to the calling worker.
use std::fs::File;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use block2::DynBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSObject, NSObjectProtocol, NSString,
    NSURL, NSURLRequest, NSURLRequestCachePolicy, NSURLResponse, NSURLSession,
    NSURLSessionConfiguration, NSURLSessionDataDelegate, NSURLSessionDataTask,
    NSURLSessionDelegate, NSURLSessionResponseDisposition, NSURLSessionTask,
    NSURLSessionTaskDelegate,
};

use super::download::{Action, Download, validate};
use super::{HttpError, blocking};

enum Event {
    Redirect,
    Start(Action),
    Data(Vec<u8>),
    Finish(Result<(), HttpError>),
}

struct State {
    offset: u64,
    events: SyncSender<Event>,
}

fn https(url: Option<&NSURL>) -> bool {
    url.is_some_and(|url| {
        url.scheme()
            .is_some_and(|scheme| scheme.to_string().eq_ignore_ascii_case("https"))
            && url.host().is_some_and(|host| host.length() > 0)
    })
}

fn insecure_redirect() -> HttpError {
    HttpError::System("The server redirected the request away from HTTPS".into())
}

fn response_action(response: &NSURLResponse, offset: u64) -> Result<Action, HttpError> {
    let response = response
        .downcast_ref::<NSHTTPURLResponse>()
        .ok_or_else(|| HttpError::System("Missing HTTP response".into()))?;
    if !https(response.URL().as_deref()) {
        return Err(insecure_redirect());
    }
    let status = u32::try_from(response.statusCode())
        .map_err(|error| HttpError::System(error.to_string()))?;
    let field = |name| {
        response
            .valueForHTTPHeaderField(&NSString::from_str(name))
            .map(|s| s.to_string())
    };
    validate(
        status,
        offset,
        field("Content-Length").as_deref(),
        field("Content-Range").as_deref(),
        field("Content-Encoding").as_deref(),
    )
}

define_class!(
    // SAFETY: NSObject has no subclass invariants. Only the channel and offset are shared.
    #[unsafe(super(NSObject))]
    #[ivars = State]
    struct DownloadDelegate;

    unsafe impl NSObjectProtocol for DownloadDelegate {}
    unsafe impl NSURLSessionDelegate for DownloadDelegate {}
    unsafe impl NSURLSessionTaskDelegate for DownloadDelegate {
        #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
        fn redirect(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            _response: &NSHTTPURLResponse,
            request: &NSURLRequest,
            complete: &DynBlock<dyn Fn(*mut NSURLRequest)>,
        ) {
            let events = &self.ivars().events;
            let follow = if https(request.URL().as_deref()) {
                events.send(Event::Redirect).is_ok()
            } else {
                let _ = events.send(Event::Finish(Err(insecure_redirect())));
                false
            };
            complete.call((if follow {
                std::ptr::from_ref(request).cast_mut()
            } else {
                std::ptr::null_mut()
            },));
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn finished(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            let result = error.map_or(Ok(()), |error| {
                Err(HttpError::System(error.localizedDescription().to_string()))
            });
            let _ = self.ivars().events.send(Event::Finish(result));
        }
    }

    unsafe impl NSURLSessionDataDelegate for DownloadDelegate {
        #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
        fn response(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionDataTask,
            response: &NSURLResponse,
            complete: &DynBlock<dyn Fn(NSURLSessionResponseDisposition)>,
        ) {
            let state = self.ivars();
            let action = response_action(response, state.offset);
            let read = matches!(action, Ok(Action::Restart(_) | Action::Append(_)));
            let event = action.map_or_else(|e| Event::Finish(Err(e)), Event::Start);
            let delivered = state.events.send(event).is_ok();
            complete.call((if read && delivered {
                NSURLSessionResponseDisposition::Allow
            } else {
                NSURLSessionResponseDisposition::Cancel
            },));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn data(&self, _session: &NSURLSession, _task: &NSURLSessionDataTask, data: &NSData) {
            // SAFETY: Foundation supplies immutable bytes for the lifetime of this delegate call.
            let bytes = unsafe { data.as_bytes_unchecked() };
            for chunk in bytes.chunks(blocking::CHUNK) {
                if self
                    .ivars()
                    .events
                    .send(Event::Data(chunk.to_vec()))
                    .is_err()
                {
                    break;
                }
            }
        }
    }
);

// SAFETY: The delegate has no thread-affine state and owns only a SyncSender and integer.
unsafe impl Send for DownloadDelegate {}
// SAFETY: Its immutable state is Sync and the sender synchronizes across queues.
unsafe impl Sync for DownloadDelegate {}

fn delegate(offset: u64, events: SyncSender<Event>) -> Retained<DownloadDelegate> {
    let allocated = DownloadDelegate::alloc().set_ivars(State { offset, events });
    // SAFETY: The allocated delegate has initialized ivars and inherits NSObject's initializer.
    unsafe { msg_send![super(allocated), init] }
}

struct Session(Retained<NSURLSession>);

impl Drop for Session {
    fn drop(&mut self) {
        self.0.invalidateAndCancel();
    }
}

pub(super) fn download_native(
    agent: &str,
    url: &str,
    file: &mut File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    configuration: &NSURLSessionConfiguration,
    idle: Duration,
) -> Result<(), HttpError> {
    crate::http::check_https(url)?;
    let url = NSURL::URLWithString(&NSString::from_str(url))
        .filter(|url| https(Some(url)))
        .ok_or_else(|| HttpError::BadUrl { url: url.into() })?;
    let mut download = Download::new(file, progress)?;
    let request = NSMutableURLRequest::requestWithURL_cachePolicy_timeoutInterval(
        &url,
        NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData,
        idle.as_secs_f64(),
    );
    let set = |key, value| {
        request.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(value)),
            &NSString::from_str(key),
        );
    };
    set("User-Agent", agent);
    set("Accept-Encoding", "identity");
    if download.done > 0 {
        set("Range", &format!("bytes={}-", download.done));
    }

    let (events, receive) = sync_channel(4);
    let delegate = delegate(download.done, events);
    // SAFETY: A nil queue creates a private serial queue for this thread-safe delegate.
    let session = Session(unsafe {
        NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
            configuration,
            Some(ProtocolObject::from_ref(&*delegate)),
            None,
        )
    });
    session.0.dataTaskWithRequest(&request).resume();
    // Drop the receiver first on every exit, waking any blocked delegate before invalidation.
    consume(receive, &mut download, idle)
}

fn consume(
    events: Receiver<Event>,
    download: &mut Download<'_>,
    idle: Duration,
) -> Result<(), HttpError> {
    let mut started = false;
    let mut last = Instant::now();
    loop {
        let wait = idle
            .saturating_sub(last.elapsed())
            .min(Duration::from_millis(200));
        match events.recv_timeout(wait) {
            Ok(Event::Redirect) if !started => {}
            Ok(Event::Start(action)) if !started => {
                if !download.start(action)? {
                    return download.finish();
                }
                started = true;
            }
            Ok(Event::Data(chunk)) if started => download.write(&chunk)?,
            Ok(Event::Finish(Err(error))) => return Err(error),
            Ok(Event::Finish(Ok(()))) if started => return download.finish(),
            Err(RecvTimeoutError::Timeout) if last.elapsed() < idle => {
                download.poll()?;
                continue;
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(HttpError::System("HTTP request timed out".into()));
            }
            _ => {
                return Err(HttpError::System(
                    "Unexpected HTTP response sequence".into(),
                ));
            }
        }
        last = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_and_response_must_stay_on_https() {
        for (address, allowed) in [
            ("https://cdn.invalid/download", true),
            ("http://cdn.invalid/download", false),
            ("file:///tmp/item", false),
        ] {
            let url = NSURL::URLWithString(&NSString::from_str(address)).unwrap();
            assert_eq!(https(Some(&url)), allowed);
            let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                NSHTTPURLResponse::alloc(),
                &url,
                200,
                None,
                None,
            )
            .unwrap();
            assert_eq!(response_action(&response, 0).is_ok(), allowed);
        }
    }

    #[test]
    fn delegate_rejects_downgrades_and_late_redirects_after_receiver_closes() {
        let (events, receive) = sync_channel(4);
        let delegate = delegate(0, events);
        let session = NSURLSession::sharedSession();
        let url =
            NSURL::URLWithString(&NSString::from_str("https://download.invalid/item")).unwrap();
        let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &url,
            302,
            None,
            None,
        )
        .unwrap();
        let task = session.dataTaskWithURL(&url);
        let approved = |address| {
            let url = NSURL::URLWithString(&NSString::from_str(address)).unwrap();
            let request = NSURLRequest::requestWithURL(&url);
            let (send, result) = sync_channel(1);
            let complete = block2::RcBlock::new(move |new: *mut NSURLRequest| {
                let _ = send.try_send(!new.is_null());
            });
            // SAFETY: The completion block captures only a thread-safe sender.
            unsafe {
                delegate.URLSession_task_willPerformHTTPRedirection_newRequest_completionHandler(
                    &session, &task, &response, &request, &complete,
                );
            }
            result.recv_timeout(Duration::from_secs(1)).unwrap()
        };
        assert!(approved("https://cdn.invalid/item"));
        assert!(!approved("http://cdn.invalid/item"));
        drop(receive);
        delegate.URLSession_task_didCompleteWithError(&session, &task, None);
        assert!(!approved("https://cdn.invalid/item"));
        task.cancel();
    }

    #[test]
    fn idle_timeout_drops_receiver_and_rejects_late_completion() {
        let mut file = tempfile::tempfile().unwrap();
        let mut progress = |_, _| true;
        let mut download = Download::new(&mut file, &mut progress).unwrap();
        let (events, receive) = sync_channel(1);
        let result = consume(receive, &mut download, Duration::from_millis(20));
        assert!(matches!(result, Err(HttpError::System(_))));
        assert!(events.send(Event::Finish(Ok(()))).is_err());
    }

    #[test]
    fn missing_response_or_disconnected_producer_cannot_report_success() {
        for event in [
            Event::Start(Action::Restart(None)),
            Event::Finish(Ok(())),
            Event::Data(vec![1]),
        ] {
            let mut file = tempfile::tempfile().unwrap();
            let mut progress = |_, _| true;
            let mut download = Download::new(&mut file, &mut progress).unwrap();
            let (events, receive) = sync_channel(1);
            events.send(event).unwrap();
            drop(events);
            assert!(consume(receive, &mut download, Duration::from_secs(1)).is_err());
            assert_eq!(file.metadata().unwrap().len(), 0);
        }
    }

    #[test]
    fn cancellation_releases_blocked_producer_and_rejects_late_completion() {
        let mut file = tempfile::tempfile().unwrap();
        let (events, receive) = sync_channel(1);
        let (full, blocked) = sync_channel(1);
        let (done, finished) = sync_channel(1);
        let producer = std::thread::spawn(move || {
            events.send(Event::Start(Action::Restart(None))).unwrap();
            events.send(Event::Data(vec![1])).unwrap();
            events.send(Event::Data(vec![2])).unwrap();
            assert!(matches!(
                events.try_send(Event::Data(vec![3])),
                Err(std::sync::mpsc::TrySendError::Full(_))
            ));
            full.send(()).unwrap();
            assert!(events.send(Event::Data(vec![3])).is_err());
            assert!(events.send(Event::Finish(Ok(()))).is_err());
            done.send(()).unwrap();
        });
        let mut progress = |done, _| {
            if done == 0 {
                return true;
            }
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
            false
        };
        let mut download = Download::new(&mut file, &mut progress).unwrap();
        download.poll().unwrap();
        let result = consume(receive, &mut download, Duration::from_secs(2));
        assert!(matches!(result, Err(HttpError::Stopped)));
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
        producer.join().unwrap();
        assert_eq!(file.metadata().unwrap().len(), 1);
    }
}
