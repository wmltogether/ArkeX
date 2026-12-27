// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! HTTPS requests through Foundation.

mod download;
mod session;

use std::fs::File;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURL,
    NSURLRequestCachePolicy, NSURLResponse, NSURLSession, NSURLSessionConfiguration,
};

use self::download::Download;
use self::session::download_native;
use crate::http::{HttpError, blocking};

/// Fetches a UTF-8 response over HTTPS. Call from a background thread.
///
/// # Errors
/// Returns the transport error or HTTP status when the request cannot be completed.
pub fn get_text(user_agent: &str, url: &str, headers: &[&str]) -> Result<String, HttpError> {
    autoreleasepool(|_| {
        crate::http::check_https(url)?;
        let url = NSURL::URLWithString(&NSString::from_str(url))
            .ok_or_else(|| HttpError::BadUrl { url: url.into() })?;
        let request = NSMutableURLRequest::requestWithURL_cachePolicy_timeoutInterval(
            &url,
            NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData,
            15.0,
        );
        request.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(user_agent)),
            &NSString::from_str("User-Agent"),
        );
        for (name, value) in headers
            .iter()
            .filter_map(|header| crate::http::split_header(header))
        {
            request.setValue_forHTTPHeaderField(
                Some(&NSString::from_str(value)),
                &NSString::from_str(name),
            );
        }

        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let done = RcBlock::new(
            move |data: *mut NSData, response: *mut NSURLResponse, error: *mut NSError| {
                // SAFETY: Foundation keeps a non-null data argument alive during this callback.
                let data = unsafe { data.as_ref() };
                // SAFETY: Foundation keeps a non-null response argument alive during this callback.
                let response = unsafe { response.as_ref() };
                // SAFETY: Foundation keeps a non-null error argument alive during this callback.
                let error = unsafe { error.as_ref() };
                let _ = send.try_send(response_text(data, response, error));
            },
        );
        // SAFETY: The completion block captures only a thread-safe sender.
        let task = unsafe {
            NSURLSession::sharedSession().dataTaskWithRequest_completionHandler(&request, &done)
        };
        task.resume();
        receive
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|error| {
                task.cancel();
                Err(HttpError::System(error.to_string()))
            })
    })
}

fn response_text(
    data: Option<&NSData>,
    response: Option<&NSURLResponse>,
    error: Option<&NSError>,
) -> Result<String, HttpError> {
    if let Some(error) = error {
        return Err(HttpError::System(error.localizedDescription().to_string()));
    }
    let response = response
        .and_then(|response| response.downcast_ref::<NSHTTPURLResponse>())
        .ok_or_else(|| HttpError::System("Missing HTTP response".into()))?;
    if response
        .URL()
        .and_then(|url| url.scheme())
        .is_none_or(|scheme| scheme.to_string() != "https")
    {
        return Err(HttpError::System(
            "The server redirected the request away from HTTPS".into(),
        ));
    }
    let status = u32::try_from(response.statusCode())
        .map_err(|error| HttpError::System(error.to_string()))?;
    if status != 200 {
        return Err(HttpError::Status(status));
    }
    let data = data.ok_or_else(|| HttpError::System("Missing HTTP response body".into()))?;
    Ok(String::from_utf8(data.to_vec())?)
}

/// Resumes an HTTPS download on the calling worker. Progress counts the entire file and
/// returning false cancels the request. An explicit proxy overrides system proxy selection.
///
/// # Errors
/// Returns a transport, response validation, write or cancellation error. A successfully
/// written prefix can be resumed on the next attempt.
pub fn get_resumed_via(
    agent: &str,
    url: &str,
    file: &mut File,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    proxy: Option<&str>,
) -> Result<(), HttpError> {
    if let Some(proxy) = proxy {
        let mut download = Download::new(file, progress)?;
        let range = format!("Range: bytes={}-", download.done);
        let identity = "Accept-Encoding: identity";
        let headers: &[&str] = if download.done > 0 {
            &[identity, &range]
        } else {
            &[identity]
        };
        let mut response = blocking::request(agent, url, headers, Some(proxy))?;
        let action = download::proxy_response(&response, download.done)?;
        if download.start(action)? {
            blocking::read_body(&mut response, |chunk| download.write(chunk))?;
        }
        return download.finish();
    }
    autoreleasepool(|_| {
        download_native(
            agent,
            url,
            file,
            progress,
            &NSURLSessionConfiguration::ephemeralSessionConfiguration(),
            Duration::from_secs(30),
        )
    })
}

#[cfg(test)]
mod tests;
