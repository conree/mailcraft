// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Grammar and style from a LanguageTool server on this computer (#954), once the owner has turned
//! it on in File › Options › Spelling: one `POST /v2/check` of the owner's own words and their
//! language (LanguageTool's public HTTP API), and its answer read.
//!
//! - **Only to this computer.** The address is the loopback literal `127.0.0.1`, written here:
//!   no name is looked up, no proxy is asked, nothing is redirected to (a `3xx` is an error and
//!   is never followed), and no credential, cookie or key goes with it. A LanguageTool server
//!   anywhere else, LanguageTool Premium among them, is never spoken to.
//! - **What goes** is what the engine says may (`mailcraft_engine::grammar`): the text the owner
//!   wrote above the signature, never a quoted original, and its language. It is never logged.
//! - **The answer is hostile**: at most [`MAX_ANSWER`] bytes in [`PATIENCE`], read by [`parse`],
//!   which takes LanguageTool's own shape and calls anything else unreadable. Its offsets count
//!   UTF-16 code units: they are turned into whole characters of the text that was sent, a place
//!   inside a character widened to the whole of it, and one past the end dropped. Matches,
//!   suggestions and every piece of text are capped (`mailcraft_model::grammar`).

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use mailcraft_model::grammar::{
    Failure, Found, GrammarJob, MAX_MESSAGE_CHARS, MAX_PROBLEMS, MAX_REPLACEMENTS, MAX_RULE_BYTES, Problem, clean_replacement, shown_text,
};
use serde_json::Value;

use crate::NetError;
use crate::http::{self, Request, Url};

/// The port LanguageTool's own server listens on unless it is told otherwise.
pub const PORT: u16 = 8081;
/// How long connecting may take: a server on this computer answers at once or not at all.
pub const CONNECT_PATIENCE: Duration = Duration::from_secs(2);
/// How long the answer may take. A long message on a slow computer takes a few seconds.
pub const PATIENCE: Duration = Duration::from_secs(20);
/// Most bytes of an answer read. LanguageTool's are a few hundred bytes a match.
pub const MAX_ANSWER: usize = 1024 * 1024;
/// Most matches looked at, kept or not: an answer can list millions.
const MAX_LOOKED: usize = 4 * MAX_PROBLEMS;
/// Most suggestions looked at for one match, kept or not.
const MAX_LOOKED_REPLACEMENTS: usize = 64;
/// Longest text sent, in bytes, whatever the caller gives: more is refused, never cut here (the
/// engine cuts at a character's edge before it asks).
const MAX_TEXT_BYTES: usize = 256 * 1024;

/// Ask the LanguageTool server on this computer, on its usual port ([`PORT`]). Blocks for
/// [`CONNECT_PATIENCE`] and [`PATIENCE`] at most: call it on a background thread.
pub fn check(job: &GrammarJob) -> Result<Found, Failure> {
    check_on(PORT, job)
}

/// [`check`] on `port` of `127.0.0.1` (the tests' stand-in servers listen on one of their own).
pub fn check_on(port: u16, job: &GrammarJob) -> Result<Found, Failure> {
    check_within(port, job, PATIENCE)
}

pub(crate) fn check_within(port: u16, job: &GrammarJob, patience: Duration) -> Result<Found, Failure> {
    if job.text.len() > MAX_TEXT_BYTES || mailcraft_model::grammar::languagetool_language(&job.language).as_deref() != Some(job.language.as_str()) {
        return Err(Failure::Unreadable);
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let stream = TcpStream::connect_timeout(&address, CONNECT_PATIENCE).map_err(|_| Failure::NoServer)?;
    let _ = stream.set_nodelay(true);
    // One deadline for the request and the whole answer: each read and write waits only what is
    // left of it, so an answer that drips in can't take longer than `patience` together.
    let mut stream = Deadline { stream, until: Instant::now() + patience };
    let url = Url { host: Ipv4Addr::LOCALHOST.to_string(), port, secure: false, path: "/v2/check".into() };
    let body = http::form(&[("text", job.text.as_str()), ("language", job.language.as_str())]);
    let headers = [("Content-Type", "application/x-www-form-urlencoded"), ("Accept", "application/json")];
    let request = Request { method: "POST", headers: &headers, body: Some(body.as_bytes()), patience, max_body: MAX_ANSWER };
    let answer = http::exchange(&mut stream, &url, &request, false);
    let _ = stream.stream.shutdown(std::net::Shutdown::Both);
    let (reply, _) = answer.map_err(|e| failure(&e))?;
    // (Whole only if it came in its time: the last read may have ended at the deadline.)
    if Instant::now() > stream.until {
        return Err(Failure::TooSlow);
    }
    // Only what was checked, never what: the text is the owner's.
    log::debug!("LanguageTool answered {} ({} bytes)", reply.status, reply.body.len());
    match reply.status {
        200 => {
            let asked = job.text.as_str();
            parse(reply.body.as_slice(), asked).ok_or(Failure::Unreadable)
        }
        300..=399 => Err(Failure::Redirect),
        status => Err(Failure::Status(status)),
    }
}

fn failure(error: &NetError) -> Failure {
    if http::is_too_slow(error) {
        return Failure::TooSlow;
    }
    // (Hung up before answering: what is there is no server that checks.)
    if http::is_closed(error) { Failure::NoServer } else { Failure::Unreadable }
}

/// Read LanguageTool's answer to a check of `text`: `None` when it is not its shape (not JSON, no
/// `matches` list). A match whose place isn't within `text`, or that overlaps one before it, is
/// left out; so is a suggestion that isn't one plain line. Never panics, whatever `body` holds.
pub fn parse(body: &[u8], text: &str) -> Option<Found> {
    if body.len() > MAX_ANSWER {
        return None;
    }
    let json: Value = serde_json::from_slice(body).ok()?;
    let matches = json.get("matches")?.as_array()?;
    let units = Units::of(text);
    let mut found = Found::default();
    for item in matches.iter().take(MAX_LOOKED) {
        let Some(problem) = problem(item, &units) else { continue };
        if found.problems.len() >= MAX_PROBLEMS {
            found.partial = true;
            break;
        }
        found.problems.push(problem);
    }
    found.partial |= matches.len() > MAX_LOOKED;
    found.problems.sort_by_key(|p| (p.from, p.to));
    let mut end = 0usize;
    found.problems.retain(|p| {
        let keep = p.from >= end;
        if keep {
            end = p.to;
        }
        keep
    });
    Some(found)
}

fn problem(item: &Value, units: &Units) -> Option<Problem> {
    let offset = usize::try_from(item.get("offset")?.as_u64()?).ok()?;
    let length = usize::try_from(item.get("length")?.as_u64()?).ok()?;
    let (from, to) = units.chars(offset, offset.checked_add(length)?)?;
    let message = item.get("message").and_then(Value::as_str).filter(|m| !m.trim().is_empty());
    let message = message.or_else(|| item.get("shortMessage").and_then(Value::as_str)).unwrap_or_default();
    let replacements = item
        .get("replacements")
        .and_then(Value::as_array)
        .map(|list| {
            let mut kept: Vec<String> = Vec::new();
            for value in list.iter().take(MAX_LOOKED_REPLACEMENTS) {
                if kept.len() >= MAX_REPLACEMENTS {
                    break;
                }
                let Some(word) = value.get("value").and_then(Value::as_str).and_then(clean_replacement) else { continue };
                if !kept.contains(&word) {
                    kept.push(word);
                }
            }
            kept
        })
        .unwrap_or_default();
    let rule = item.get("rule").and_then(|r| r.get("id")).and_then(Value::as_str).unwrap_or_default();
    let rule = if rule.len() <= MAX_RULE_BYTES && rule.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') { rule } else { "" };
    Some(Problem { from, to, message: shown_text(message.trim(), MAX_MESSAGE_CHARS), replacements, rule: rule.to_string() })
}

/// Where each character of a text begins, counted in UTF-16 code units, and where the text ends.
struct Units {
    starts: Vec<usize>,
    end: usize,
}

impl Units {
    fn of(text: &str) -> Units {
        let mut starts = Vec::with_capacity(text.len().min(MAX_TEXT_BYTES));
        let mut at = 0usize;
        for c in text.chars() {
            starts.push(at);
            at = at.saturating_add(c.len_utf16());
        }
        Units { starts, end: at }
    }

    /// The characters `from..to` in UTF-16 code units cover: a place inside a character (half of
    /// a surrogate pair) takes the whole of it. `None` when it is empty or goes past the end.
    fn chars(&self, from: usize, to: usize) -> Option<(usize, usize)> {
        if to <= from || to > self.end {
            return None;
        }
        // The last character that begins at or before `from`; the first that begins at or after `to`.
        let first = self.starts.partition_point(|start| *start <= from).checked_sub(1)?;
        let last = self.starts.partition_point(|start| *start < to);
        (last > first).then_some((first, last))
    }
}

/// A connection whose every read and write waits no longer than what is left until `until`; past
/// it, each says it timed out (which the HTTP reader calls too slow).
struct Deadline {
    stream: TcpStream,
    until: Instant,
}

impl Deadline {
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(std::io::Error::from(ErrorKind::TimedOut)) } else { Ok(left) }
    }
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.left()?;
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let left = self.left()?;
        self.stream.set_write_timeout(Some(left))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}
