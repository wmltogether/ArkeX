// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared response validation and file ownership for system and explicit proxy downloads.
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};

use super::HttpError;

pub(super) enum Action {
    Restart(Option<u64>),
    Append(u64),
    Complete,
}

fn invalid_response() -> HttpError {
    HttpError::System("Invalid HTTP response metadata".into())
}

fn decimal(value: &str) -> Result<u64, HttpError> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_response());
    }
    value.parse().map_err(|_error| invalid_response())
}

pub(super) fn validate(
    status: u32,
    offset: u64,
    length: Option<&str>,
    range: Option<&str>,
    encoding: Option<&str>,
) -> Result<Action, HttpError> {
    if !matches!(status, 200 | 206 | 416) {
        return Err(HttpError::Status(status));
    }
    if encoding.is_some_and(|value| !value.trim().eq_ignore_ascii_case("identity")) {
        return Err(HttpError::System(
            "Unsupported HTTP content encoding".into(),
        ));
    }
    let length = length.map(|value| decimal(value.trim())).transpose()?;
    if status == 200 && range.is_none() {
        return Ok(Action::Restart(length));
    }
    let bytes = range
        .and_then(|value| value.trim().split_once(' '))
        .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
        .map(|(_, bytes)| bytes);
    if status == 416 {
        let size = bytes.and_then(|value| value.strip_prefix("*/"));
        return if offset > 0 && size.and_then(|size| decimal(size).ok()) == Some(offset) {
            Ok(Action::Complete)
        } else {
            Err(HttpError::Status(416))
        };
    }
    if status != 206 || offset == 0 {
        return Err(invalid_response());
    }
    let (interval, size) = bytes
        .and_then(|value| value.split_once('/'))
        .ok_or_else(invalid_response)?;
    let (start, end) = interval.split_once('-').ok_or_else(invalid_response)?;
    let total = decimal(size)?;
    // One request must prove that the entire remainder of the resource was returned.
    if decimal(start)? != offset
        || total <= offset
        || decimal(end)? != total - 1
        || length.is_some_and(|n| n != total - offset)
    {
        return Err(invalid_response());
    }
    Ok(Action::Append(total))
}

pub(super) fn proxy_response(
    response: &ureq::http::Response<ureq::Body>,
    offset: u64,
) -> Result<Action, HttpError> {
    let field = |name: &str| {
        let mut values = response.headers().get_all(name).iter();
        let first = values
            .next()
            .map(|v| v.to_str())
            .transpose()
            .map_err(|_error| invalid_response())?;
        if values.next().is_some() {
            return Err(invalid_response());
        }
        Ok(first)
    };
    validate(
        u32::from(response.status().as_u16()),
        offset,
        field("content-length")?,
        field("content-range")?,
        field("content-encoding")?,
    )
}

pub(super) struct Download<'a> {
    file: &'a mut File,
    progress: &'a mut dyn FnMut(u64, Option<u64>) -> bool,
    pub(super) done: u64,
    total: Option<u64>,
}

impl<'a> Download<'a> {
    pub(super) fn new(
        file: &'a mut File,
        progress: &'a mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> Result<Self, HttpError> {
        let done = file.metadata().map_err(HttpError::Write)?.len();
        Ok(Self {
            file,
            progress,
            done,
            total: None,
        })
    }

    // A cloned handle can move the shared cursor or shrink the file without moving it.
    fn seek_verified_end(&mut self) -> Result<(), HttpError> {
        if self.file.seek(SeekFrom::End(0)).map_err(HttpError::Write)? != self.done {
            return Err(HttpError::System(
                "Partial file changed during download".into(),
            ));
        }
        Ok(())
    }

    /// Whether the response has a body to write.
    pub(super) fn start(&mut self, action: Action) -> Result<bool, HttpError> {
        match action {
            Action::Restart(length) => {
                self.seek_verified_end()?;
                self.file.rewind().map_err(HttpError::Write)?;
                self.file.set_len(0).map_err(HttpError::Write)?;
                self.done = 0;
                self.total = length;
            }
            Action::Append(total) => {
                self.seek_verified_end()?;
                self.total = Some(total);
            }
            Action::Complete => {
                self.total = Some(self.done);
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn write(&mut self, chunk: &[u8]) -> Result<(), HttpError> {
        let done = self
            .done
            .checked_add(chunk.len() as u64)
            .ok_or_else(invalid_response)?;
        if self.total.is_some_and(|total| done > total) {
            return Err(invalid_response());
        }
        self.seek_verified_end()?;
        self.file.write_all(chunk).map_err(HttpError::Write)?;
        self.done = done;
        self.poll()
    }

    pub(super) fn poll(&mut self) -> Result<(), HttpError> {
        if (self.progress)(self.done, self.total) {
            Ok(())
        } else {
            Err(HttpError::Stopped)
        }
    }

    pub(super) fn finish(&self) -> Result<(), HttpError> {
        if self.total.is_some_and(|total| self.done != total)
            || self.file.metadata().map_err(HttpError::Write)?.len() != self.done
        {
            return Err(HttpError::System("Incomplete HTTP response body".into()));
        }
        Ok(())
    }
}
