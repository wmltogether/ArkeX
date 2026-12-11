//! HTTPS requests through Foundation.

use std::time::Duration;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURL,
    NSURLRequestCachePolicy, NSURLResponse, NSURLSession,
};

use crate::http::HttpError;

/// Fetches a UTF-8 response over HTTPS. Call from a background thread.
///
/// # Errors
/// Returns the transport error or HTTP status when the request cannot be completed.
pub fn get_text(user_agent: &str, url: &str, headers: &[&str]) -> Result<String, HttpError> {
    autoreleasepool(|_| {
        if !url.starts_with("https://") {
            return Err(HttpError::NotHttps { url: url.into() });
        }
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
        for (name, value) in headers.iter().filter_map(|header| header.split_once(':')) {
            request.setValue_forHTTPHeaderField(
                Some(&NSString::from_str(value.trim())),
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
    if !response
        .URL()
        .and_then(|url| url.scheme())
        .is_some_and(|scheme| scheme.to_string() == "https")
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
