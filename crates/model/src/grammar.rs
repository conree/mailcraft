// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Grammar and style from a LanguageTool server on this computer (#954): what is asked, and what
//! comes back, as plain data. The engine says which text may be asked about
//! (`mailcraft_engine::grammar`), a host with sockets asks the server (`mailcraft_net::languagetool`),
//! and the window shows the answer. Nothing here does any I/O, so it builds for the browser too.
//!
//! What a server answers is hostile: by the time it is one of these, its offsets are whole
//! characters within the text that was sent and every piece of text in it is capped. The
//! messages and the suggestions are still data, never instructions.

/// Most problems kept of one answer; the rest are dropped and the answer is partial.
pub const MAX_PROBLEMS: usize = 256;
/// Most suggestions kept for one problem.
pub const MAX_REPLACEMENTS: usize = 6;
/// Longest message kept for a problem, in characters.
pub const MAX_MESSAGE_CHARS: usize = 400;
/// Longest suggestion kept, in characters.
pub const MAX_REPLACEMENT_CHARS: usize = 120;
/// Longest rule name kept, in bytes (LanguageTool's are short ASCII ids).
pub const MAX_RULE_BYTES: usize = 100;

/// One check to ask for: the owner's own words, and the language they are written in, as
/// LanguageTool names it (`en-GB`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrammarJob {
    pub text: String,
    pub language: String,
}

/// Something the server found: characters `from..to` of the text that was sent (never empty,
/// never past its end), what it says about them, and what it offers in their place (an empty
/// suggestion takes them out).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub from: usize,
    pub to: usize,
    pub message: String,
    pub replacements: Vec<String>,
    /// The server's name for the rule, for whoever wants to know which one it was.
    pub rule: String,
}

/// What a check found: the problems in order, none overlapping another, and whether there were
/// more than were kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub problems: Vec<Problem>,
    pub partial: bool,
}

/// Why a check found nothing to show. The window says so quietly and asks again later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing answers on the port (no server running, or it refused the connection).
    NoServer,
    /// The server took too long to answer.
    TooSlow,
    /// It answered with an error status (`HTTP 400`, `500`…).
    Status(u16),
    /// It tried to send the check elsewhere. A redirect is never followed.
    Redirect,
    /// Its answer couldn't be read: not JSON, too large, or not LanguageTool's shape.
    Unreadable,
}

/// Keep a server's text fit to show: control characters become spaces, and it is cut to `max`
/// characters (`…` added when cut). Lines are joined: a message is shown on its own lines.
pub fn shown_text(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (count, c) in text.chars().enumerate() {
        if count >= max {
            out.push('…');
            break;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

/// A suggestion fit to put in the text: one line, no control or format character a message could
/// hide something with, and no longer than [`MAX_REPLACEMENT_CHARS`]. `None` refuses it.
pub fn clean_replacement(text: &str) -> Option<String> {
    let mut count = 0usize;
    for c in text.chars() {
        count = count.saturating_add(1);
        if count > MAX_REPLACEMENT_CHARS || c.is_control() || crate::rich::OBJECT == c || hidden(c) {
            return None;
        }
    }
    Some(text.to_string())
}

/// Characters that change how text around them reads without being seen: bidirectional
/// controls (the Arabic Letter Mark among them), zero-width marks, the line and paragraph
/// separators.
fn hidden(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
}

/// The language LanguageTool is told, from a spelling language tag: `en_GB` and `en-GB` are both
/// `en-GB`; the built-in US English dictionary (`en-US-x-builtin`) is `en-US`; anything after a
/// `.` or `@` (`de_DE.UTF-8`) is left off. `None` when the tag is no language tag at all: up to
/// four subtags of one to eight letters or digits.
pub fn languagetool_language(tag: &str) -> Option<String> {
    let tag = tag.trim();
    let tag = tag.split(['.', '@']).next().unwrap_or_default();
    let tag = tag.strip_suffix("-x-builtin").unwrap_or(tag);
    let mut parts = Vec::new();
    for (index, part) in tag.split(['_', '-']).enumerate() {
        if index >= 4 || part.is_empty() || part.len() > 8 || !part.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        parts.push(match index {
            0 => part.to_ascii_lowercase(),
            _ if part.len() == 2 => part.to_ascii_uppercase(),
            _ => part.to_string(),
        });
    }
    let first = parts.first()?;
    if first.len() < 2 || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some(parts.join("-"))
}
