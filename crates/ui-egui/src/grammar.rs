// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Grammar and style from a LanguageTool server on this computer (#954), in the message being
//! written. Off until the owner turns it on (File › Options › Spelling, `ui.grammar`).
//!
//! The engine says what may be asked about (`mailcraft_engine::grammar`: the owner's words above
//! the signature, never a quoted original, or nothing while that boundary isn't known); the host
//! asks the server on a thread of its own ([`crate::Services::grammar`]) and wakes the window with
//! the answer. One check of a message is out at a time, asked once its text has rested for
//! [`QUIET`] seconds. An answer is taken only while the message, its text and its language are
//! still what was asked about; a late one is dropped, and the text as it is now is asked about.
//! A failed check is said quietly under the composer and asked again after [`RETRY`] seconds; the
//! composer never waits for one.
//!
//! What the server says, and what it suggests, are data, never instructions. A suggestion goes in
//! only through `compose.replaceText`, which replaces exactly the characters the problem was found
//! in, as long as they still read as they did, as one step of the message's undo.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError};

use egui::{Context, Ui};
use mailcraft_engine::grammar::{self as owned, Withheld};
use mailcraft_model::grammar::{Failure, Found, GrammarJob, Problem, languagetool_language};
use mailcraft_model::rich::{LINE_BREAK, OBJECT};
use serde_json::{Value, json};

use crate::MailApp;

/// What a host does with a check: asks the server and hands back what it said.
pub type Host = Box<dyn Fn(GrammarJob) -> Receiver<Result<Found, Failure>>>;

/// How long the text must stay as it is before it is asked about, in seconds.
pub(crate) const QUIET: f64 = 1.0;
/// How long after a failed check it is asked again, in seconds.
pub(crate) const RETRY: f64 = 30.0;
/// Most messages being written whose checks are kept.
const MAX_KEPT: usize = 16;

/// The checks of the messages being written, by their id ([`mailcraft_engine::Compose::id`]).
#[derive(Default)]
pub(crate) struct Grammar {
    entries: HashMap<u64, Entry>,
}

#[derive(Default)]
struct Entry {
    /// The text and language as they were last seen, and when they last changed.
    seen: Option<(String, String)>,
    changed_at: f64,
    asked: Option<Asked>,
    found: Option<Checked>,
    /// The last check failed: why, when it is asked again, and for which text and language. It
    /// holds only while the text and language are those: other text is asked about once it rests.
    failure: Option<Failed>,
    withheld: Option<Withheld>,
    cut: bool,
}

struct Failed {
    why: Failure,
    retry_at: f64,
    text: String,
    language: String,
}

impl Failed {
    fn of(&self, text: &str, language: &str) -> bool {
        self.text == text && self.language == language
    }
}

impl Entry {
    /// Nothing shown or remembered of it, but a check still out: it stays this message's until
    /// its answer comes (and is dropped then, unless it is for the text as it is), so that no
    /// second check of the same message is ever out beside it.
    fn forget(&mut self) -> Entry {
        Entry { asked: self.asked.take(), ..Default::default() }
    }
}

impl Grammar {
    /// [`Entry::forget`] for every message.
    fn forget(&mut self) {
        for entry in self.entries.values_mut() {
            *entry = entry.forget();
        }
    }
}

struct Asked {
    text: String,
    language: String,
    answer: Receiver<Result<Found, Failure>>,
}

struct Checked {
    text: String,
    language: String,
    found: Found,
}

/// What the line under the composer says, if anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    Paused(Withheld),
    Failed(Failure),
    Cut,
}

/// A problem right-clicked in the body: what was found, the words it was found in as the body has
/// them, and the text that was checked (the suggestion goes in only while it still is the text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Menu {
    problem: Problem,
    words: String,
    checked: String,
    language: String,
}

/// The language a check is asked in: the message's spelling language (`en_GB` is `en-GB`, the
/// built-in dictionary `en-US`), else the interface's.
pub(crate) fn language(app: &MailApp, ctx: &Context) -> String {
    crate::spelling::writing_locale(app, ctx)
        .and_then(|tag| languagetool_language(&tag))
        .or_else(|| languagetool_language(app.language().code()))
        .unwrap_or_else(|| "en-US".to_string())
}

/// Whether checks are asked for at all: the owner turned them on, and the host can ask.
pub(crate) fn on(app: &MailApp) -> bool {
    app.ui.grammar_local && app.services.grammar.is_some()
}

/// Once a frame the message being written is drawn: take in an answer, ask about the text once it
/// has rested, and give the problems found in the text as it is now (none when there is no
/// answer for it yet).
pub(crate) fn tick(app: &mut MailApp, ctx: &Context) -> Vec<Problem> {
    let before = note(app);
    let problems = take_in(app, ctx);
    // The line under the composer is drawn before the body: once more, when what it says changed.
    if note(app) != before {
        ctx.request_repaint();
    }
    problems
}

fn take_in(app: &mut MailApp, ctx: &Context) -> Vec<Problem> {
    let Some(id) = app.session.compose_id() else { return Vec::new() };
    if !on(app) {
        app.grammar.forget();
        return Vec::new();
    }
    let open: Vec<u64> = app.session.all_composing().map(|c| c.id).collect();
    app.grammar.entries.retain(|kept, _| open.contains(kept));
    if app.grammar.entries.len() >= MAX_KEPT && !app.grammar.entries.contains_key(&id) {
        // (Only for messages that have nothing out: one with a check out keeps it.)
        app.grammar.entries.retain(|_, e| e.asked.is_some());
    }
    let now = ctx.input(|i| i.time);
    let language = language(app, ctx);
    let wanted = owned::to_check(&app.session);
    let entry = app.grammar.entries.entry(id).or_default();
    // The answer to a check that is out, taken only for the text and language it was asked about
    // as they are now: a late one is dropped, success or failure alike.
    let now_asked = wanted.as_ref().ok().and_then(Option::as_ref).map(|tc| (tc.text.as_str(), language.as_str()));
    if let Some(asked) = &entry.asked {
        let current = now_asked == Some((asked.text.as_str(), asked.language.as_str()));
        let answer = match asked.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            // A host that went away: as no server.
            Err(TryRecvError::Disconnected) => Some(Err(Failure::NoServer)),
        };
        if let Some(answer) = answer {
            if current {
                match answer {
                    Ok(found) => {
                        let found = in_order(found, asked.text.chars().count());
                        entry.found = Some(Checked { text: asked.text.clone(), language: asked.language.clone(), found });
                        entry.failure = None;
                    }
                    Err(why) => {
                        entry.failure = Some(Failed { why, retry_at: now + RETRY, text: asked.text.clone(), language: asked.language.clone() });
                    }
                }
            }
            entry.asked = None;
        }
    }
    let tc = match wanted {
        Err(why) => {
            *entry = Entry { withheld: Some(why), ..entry.forget() };
            return Vec::new();
        }
        Ok(None) => {
            *entry = entry.forget();
            return Vec::new();
        }
        Ok(Some(tc)) => tc,
    };
    entry.withheld = None;
    entry.cut = tc.cut;
    if entry.seen.as_ref().is_none_or(|(text, lang)| *text != tc.text || *lang != language) {
        entry.seen = Some((tc.text.clone(), language.clone()));
        entry.changed_at = now;
    }
    let current = entry.found.as_ref().filter(|c| c.text == tc.text && c.language == language);
    if let Some(checked) = current {
        return checked.found.problems.clone();
    }
    if entry.asked.is_none() {
        let retry_at = entry.failure.as_ref().filter(|f| f.of(&tc.text, &language)).map_or(0.0, |f| f.retry_at);
        let at = (entry.changed_at + QUIET).max(retry_at);
        if now >= at {
            if let Some(host) = app.services.grammar.as_ref() {
                let answer = host(GrammarJob { text: tc.text.clone(), language: language.clone() });
                entry.asked = Some(Asked { text: tc.text, language, answer });
            }
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((at - now).max(0.0)));
        }
    }
    Vec::new()
}

/// What a host handed back, held to what the composer draws: within the text, not empty, in
/// order and none overlapping another, whoever the host is.
fn in_order(mut found: Found, chars: usize) -> Found {
    found.problems.retain(|p| p.from < p.to && p.to <= chars);
    found.problems.sort_by_key(|p| (p.from, p.to));
    let mut end = 0usize;
    found.problems.retain(|p| {
        let keep = p.from >= end;
        if keep {
            end = p.to;
        }
        keep
    });
    found.problems.truncate(mailcraft_model::grammar::MAX_PROBLEMS);
    found
}

/// What the line under the message being written says about checking, if anything.
pub(crate) fn note(app: &MailApp) -> Option<Note> {
    if !on(app) {
        return None;
    }
    let entry = app.grammar.entries.get(&app.session.compose_id()?)?;
    if let Some(why) = entry.withheld {
        return Some(Note::Paused(why));
    }
    // (Said only of the text it was for: other text hasn't failed yet.)
    if let Some(failed) = &entry.failure
        && entry.seen.as_ref().is_some_and(|(text, language)| failed.of(text, language))
        && entry.found.as_ref().is_none_or(|found| !(found.text == failed.text && found.language == failed.language))
    {
        return Some(Note::Failed(failed.why));
    }
    entry.cut.then_some(Note::Cut)
}

/// The text of [`note`].
pub(crate) fn note_text(note: Note) -> String {
    match note {
        Note::Paused(_) => {
            tl!("Grammar checking is paused: MailCraft can't tell your own words apart from the quoted original or the signature here.").to_string()
        }
        Note::Failed(Failure::NoServer) => {
            tl!("Grammar checking: no LanguageTool server answers on this computer. Trying again shortly.").to_string()
        }
        Note::Failed(Failure::TooSlow) => tl!("Grammar checking: LanguageTool took too long to answer. Trying again shortly.").to_string(),
        Note::Failed(Failure::Status(status)) => crate::i18n::fmt(
            tl!("Grammar checking: LanguageTool answered with an error ({status}). Trying again shortly."),
            &[("status", &status.to_string())],
        ),
        Note::Failed(Failure::Redirect | Failure::Unreadable) => {
            tl!("Grammar checking: LanguageTool's answer couldn't be read. Trying again shortly.").to_string()
        }
        Note::Cut => tl!("Only the start of this long message is checked for grammar.").to_string(),
    }
}

/// The line under the message being written, laid out for the width it has, when there is
/// something to say: measured before the body takes its room, so that a note wrapped onto several
/// lines in a narrow window is given all of their height.
pub(crate) fn note_galley(app: &MailApp, ui: &Ui) -> Option<std::sync::Arc<egui::Galley>> {
    let note = note(app)?;
    let t = crate::theme::Tokens::get(ui.ctx());
    let text = egui::WidgetText::from(egui::RichText::new(note_text(note)).size(11.0).color(t.text_dim));
    let width = (ui.available_width() - 2.0 * NOTE_INDENT).max(40.0);
    Some(text.into_galley(ui, Some(egui::TextWrapMode::Wrap), width, egui::TextStyle::Body))
}

/// How far the note stands in from each side, as the body's text does.
pub(crate) const NOTE_INDENT: f32 = 16.0;

/// The problem at character `at` of the body, among `problems` (those [`tick`] gave this frame).
pub(crate) fn menu_at(app: &MailApp, problems: &[Problem], at: usize) -> Option<Menu> {
    let problem = problems.iter().find(|p| p.from <= at && at < p.to)?.clone();
    let entry = app.grammar.entries.get(&app.session.compose_id()?)?;
    let checked = entry.found.as_ref()?;
    let body = app.session.compose.as_ref()?.body.text().text();
    let words: String = body.chars().skip(problem.from).take(problem.to.saturating_sub(problem.from)).collect();
    Some(Menu { problem, words, checked: checked.text.clone(), language: checked.language.clone() })
}

/// The menu's own items: what the server said, and its suggestions. A suggestion is offered only
/// for words of plain text (not over a picture or a line break). What was chosen comes back.
pub(crate) fn show_menu(menu: &Menu, ui: &mut Ui) -> Option<String> {
    let mut chosen = None;
    let message = if menu.problem.message.is_empty() { tl!("Grammar or style").to_string() } else { menu.problem.message.clone() };
    ui.add(egui::Label::new(egui::RichText::new(message).italics()).wrap());
    let plain = !menu.words.contains([OBJECT, LINE_BREAK, '\n']);
    if plain {
        for word in &menu.problem.replacements {
            let label = if word.is_empty() { tl!("Remove these words").to_string() } else { word.clone() };
            if ui.button(label).clicked() {
                chosen = Some(word.clone());
                ui.close();
            }
        }
    }
    if !plain || menu.problem.replacements.is_empty() {
        ui.label(tl!("No grammar suggestions"));
    }
    ui.separator();
    chosen
}

/// Put `word` in place of the words `menu` was found in, through `compose.replaceText` (one step of
/// undo), only while the text is still the one that was checked: a late choice changes nothing
/// and the status bar says why. `true` when the text changed.
pub(crate) fn apply(app: &mut MailApp, ctx: &Context, menu: &Menu, word: &str) -> bool {
    let now = owned::to_check(&app.session).ok().flatten().map(|tc| tc.text);
    let same = now.as_deref() == Some(menu.checked.as_str()) && language(app, ctx) == menu.language;
    if !same || menu.words.contains([OBJECT, LINE_BREAK, '\n']) {
        app.status(tl!("The message changed since it was checked; the suggestion wasn't used."));
        return false;
    }
    // (A refusal of the command, the words no longer there, is said by the command.)
    app.run("compose.replaceText", json!({"from": menu.problem.from, "to": menu.problem.to, "expected": menu.words, "text": word})).is_ok()
}

/// The state of `ui.grammar`.
fn state(app: &MailApp) -> Value {
    json!({"local": app.ui.grammar_local, "available": app.services.grammar.is_some()})
}

/// `ui.grammar`: turn checking with LanguageTool on this computer on or off. `None` for any other
/// command.
pub(crate) fn command(app: &mut MailApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if id != "ui.grammar" {
        return None;
    }
    Some(match p.get("local") {
        None | Some(Value::Null) => Ok(state(app)),
        Some(Value::Bool(on)) => {
            app.ui.grammar_local = *on;
            if !*on {
                app.grammar.forget();
            }
            Ok(state(app))
        }
        Some(_) => Err("`local` is true or false".into()),
    })
}

/// The wavy blue line under words a check found something in, beside spelling's red one.
pub(crate) fn paint_mark(painter: &egui::Painter, left: f32, right: f32, y: f32, ink: egui::Color32) {
    if left >= right {
        return;
    }
    painter.line_segment([egui::pos2(left, y), egui::pos2(right, y)], egui::Stroke::new(1.0, ink));
    painter.line_segment([egui::pos2(left, y + 2.0), egui::pos2(right, y + 2.0)], egui::Stroke::new(1.0, ink));
}

#[cfg(test)]
pub(crate) fn asked(app: &MailApp) -> bool {
    app.session.compose_id().and_then(|id| app.grammar.entries.get(&id)).is_some_and(|e| e.asked.is_some())
}
