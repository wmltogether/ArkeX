// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! POSIX word quoting and splitting without expansion or shell execution.

use std::io;

/// The quotes surrounding part of a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quote {
    /// Single quotes keep every character literal.
    Single,
    /// Double quotes allow escaped quotes and backslashes.
    Double,
}

/// Quote state across literal fragments of an argument template.
#[derive(Default)]
pub struct Quotes {
    active: Option<Quote>,
    escaped: bool,
}

impl Quotes {
    /// The quotes open after the literal fragments read so far.
    pub const fn active(&self) -> Option<Quote> {
        self.active
    }

    /// Reads another literal fragment; inserted values are quoted separately.
    pub fn text(&mut self, text: &str) {
        for ch in text.chars() {
            let _ = self.character(ch);
        }
    }

    fn complete(&self) -> bool {
        self.active.is_none() && !self.escaped
    }

    fn character(&mut self, ch: char) -> Option<(bool, char)> {
        if self.active == Some(Quote::Single) {
            if ch == '\'' {
                self.active = None;
                return None;
            }
            return Some((false, ch));
        }
        if self.escaped {
            self.escaped = false;
            let slash = self.active == Some(Quote::Double) && !matches!(ch, '"' | '\\' | '$' | '`');
            return Some((slash, ch));
        }
        if ch == '\\' {
            self.escaped = true;
            return None;
        }
        match (self.active, ch) {
            (Some(Quote::Double), '"') => self.active = None,
            (None, '"') => self.active = Some(Quote::Double),
            (None, '\'') => self.active = Some(Quote::Single),
            _ => return Some((false, ch)),
        }
        None
    }
}

/// Escapes a value inside quotes the template already opened.
pub fn contents(word: &str, quote: Quote) -> String {
    if quote == Quote::Single {
        return word.replace('\'', "'\\''");
    }
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Encodes one literal argument, including empty values and shell metacharacters.
pub fn quote(word: &str) -> String {
    format!("\"{}\"", contents(word, Quote::Double))
}

/// Reads one word and leaves the following template text untouched.
pub fn first_word(line: &str) -> io::Result<(String, &str)> {
    let line = line.trim_start();
    if line.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing command word",
        ));
    }
    let mut quotes = Quotes::default();
    let mut word = String::new();
    for (at, ch) in line.char_indices() {
        if ch.is_whitespace() && quotes.complete() {
            return Ok((word, &line[at..]));
        }
        if let Some((slash, literal)) = quotes.character(ch) {
            if slash {
                word.push('\\');
            }
            word.push(literal);
        }
    }
    if !quotes.complete() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "incomplete command quoting",
        ));
    }
    Ok((word, ""))
}

/// Splits literal command arguments; variables and command substitutions are never expanded.
pub fn words(mut line: &str) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    while !line.trim_start().is_empty() {
        let (word, rest) = first_word(line)?;
        out.push(word);
        line = rest;
    }
    Ok(out)
}
