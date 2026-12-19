// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Which words of the message being written a grammar check may be asked about (#954): only the
//! owner's own, the text above the signature, and never an original quoted in a reply or forward.
//! The check itself is a LanguageTool server on this computer, asked by a host with sockets
//! (`mailcraft_net::languagetool`); the engine does no I/O and builds for the browser.
//!
//! Where the owner's words end can't always be known for sure: an original quoted in the text (a
//! reply or forward in plain text, or Edit Original), or a message made again from one saved
//! before whose signature was not marked (a draft opened, Resend). Then nothing at all is asked
//! about ([`Withheld`]), and the window says checking is paused. The text is the owner's: it is
//! never logged here.

use mailcraft_model::rich::{LINE_BREAK, OBJECT};

use crate::{Compose, ComposeMode, Session};

/// Most characters asked about at once: a long message is checked from its start, this far.
pub const MAX_CHARS: usize = 20_000;
/// Most bytes asked about at once, whatever the characters.
pub const MAX_BYTES: usize = 64 * 1024;

/// What may be asked about: the text, its positions the body's own (character `n` of it is
/// character `n` of the body, as `compose.select` and `compose.replaceText` count), and whether it
/// was cut short at [`MAX_CHARS`] or [`MAX_BYTES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToCheck {
    pub text: String,
    pub cut: bool,
}

/// Why nothing of a message may be asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Withheld {
    /// An original is quoted in the text, as a reply or forward in plain text carries it.
    OriginalInText,
    /// Edit Original put the original into the text, or the text carries lines quoted with `>`:
    /// the owner's words and someone else's are one text.
    QuoteInText,
    /// Made again from a saved message whose signature isn't marked: where the owner's words end
    /// isn't known.
    SignatureUnmarked,
}

/// What of the message being written may be asked about: `Ok(None)` when there is nothing to ask
/// (no message, or no words yet), `Err` when none of it may be.
pub fn to_check(s: &Session) -> Result<Option<ToCheck>, Withheld> {
    match s.compose.as_ref() {
        Some(c) => to_check_in(s, c),
        None => Ok(None),
    }
}

/// [`to_check`] of `c`, one of the messages being written.
pub fn to_check_in(s: &Session, c: &Compose) -> Result<Option<ToCheck>, Withheld> {
    if c.quote_away.in_text && c.quote_away.quote.is_some() {
        return Err(Withheld::QuoteInText);
    }
    let reopened = c.reopened || c.mode == ComposeMode::Draft;
    let answers = match c.mode {
        ComposeMode::Reply | ComposeMode::ReplyAll | ComposeMode::Forward => true,
        ComposeMode::Draft => crate::cmd::format::draft_continues_reply_or_forward(s, c),
        ComposeMode::New => false,
    };
    let text = c.body.text();
    // (Marked when the original was written in, so that it stays withheld once its opening line
    // is deleted.)
    if c.original_in_text || ((answers || reopened) && crate::cmd::compose::plain_quote_start(&c.body.plain()).is_some()) {
        return Err(Withheld::OriginalInText);
    }
    let paragraphs = text.paragraphs();
    let own = match paragraphs.iter().position(|p| p.signature) {
        Some(at) => paragraphs.get(..at).unwrap_or_default(),
        None if reopened => return Err(Withheld::SignatureUnmarked),
        None => paragraphs,
    };
    // A line quoted with `>`, in any message: every line, those after a manual line break too.
    if own.iter().any(|p| p.text().split(LINE_BREAK).any(|line| line.trim_start().starts_with('>'))) {
        return Err(Withheld::QuoteInText);
    }
    let mut out = String::new();
    let (mut chars, mut cut) = (0usize, false);
    'paragraphs: for (index, p) in own.iter().enumerate() {
        let separator = (index > 0).then_some('\n');
        for c in separator.into_iter().chain(p.runs.iter().flat_map(|run| run.text.chars())) {
            if chars >= MAX_CHARS || out.len().saturating_add(c.len_utf8()) > MAX_BYTES {
                cut = true;
                break 'paragraphs;
            }
            // One character for one: a picture or a table is a space, a line break a new line.
            out.push(match c {
                OBJECT => ' ',
                LINE_BREAK => '\n',
                '\n' => '\n',
                c if c.is_control() => ' ',
                c => c,
            });
            chars = chars.saturating_add(1);
        }
    }
    if out.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(ToCheck { text: out, cut }))
}
