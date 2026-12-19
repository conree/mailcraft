// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Which words a grammar check may be asked about (#954): the owner's own, above the signature,
//! never an original; and nothing at all where that boundary isn't known for sure.

use mailcraft_model::{Address, Attachment, FolderKind, Id, Message};
use mailcraft_time::{Date, DateTime};
use serde_json::{Value, json};

use crate::grammar::{MAX_BYTES, MAX_CHARS, ToCheck, Withheld, to_check};
use crate::{Session, sample};

fn now() -> i64 {
    DateTime::new(Date::new(2026, 10, 14).unwrap(), 16, 0, 0).unwrap().to_timestamp(0)
}

fn session() -> Session {
    Session::at(sample::mailbox(now(), 0), now(), 0)
}

fn run(s: &mut Session, id: &str, params: Value) -> Value {
    s.run(id, &params).unwrap_or_else(|e| panic!("{id} {params}: {e}"))
}

/// Type `text` at the very start of the body.
fn write(s: &mut Session, text: &str) {
    run(s, "compose.select", json!({"from": 0}));
    run(s, "compose.type", json!({"text": text}));
}

fn checked(s: &Session) -> ToCheck {
    to_check(s).unwrap().unwrap()
}

fn in_folder(s: &Session, kind: FolderKind, subject: &str) -> Id {
    let folder = s.mailbox.folders.iter().find(|f| f.kind == kind).unwrap().id;
    s.mailbox.messages.values().find(|m| m.folder == folder && m.subject == subject).unwrap().id
}

/// A message in HTML, as most mail is.
fn html_message(s: &mut Session) -> Id {
    let m = Message {
        account: s.mailbox.accounts[0].id,
        folder: s.mailbox.inbox().unwrap(),
        message_id: "plans.1@plans.example".into(),
        from: Address::new("Rowan Vale", "rowan@plans.example"),
        to: vec![Address::new("Avery Quinn", "avery@lumen.example")],
        subject: "Plans".into(),
        date: 1_791_000_000,
        body: mailcraft_model::Body {
            text: "Their secret plans are below.".into(),
            html: Some("<html><body><p>Their secret plans are below.</p></body></html>".into()),
        },
        attachments: vec![Attachment::new("plans.pdf", "application/pdf", vec![1, 2, 3])],
        ..Default::default()
    };
    s.mailbox.add_message(m).unwrap()
}

/// Character offsets of `words` in the body, as `compose.select` counts them.
fn place(s: &Session, words: &str) -> (usize, usize) {
    let plain = s.compose.as_ref().unwrap().body.text().text();
    let at = plain.find(words).unwrap_or_else(|| panic!("{words}: {plain}"));
    let from = plain[..at].chars().count();
    (from, from + words.chars().count())
}

#[test]
fn a_new_message_sends_the_owners_words_and_not_the_signature() {
    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    assert_eq!(to_check(&s), Ok(None), "nothing written yet");
    write(&mut s, "Thiss is my text.");
    let c = s.compose.as_ref().unwrap();
    assert!(c.body.text().signature().is_some(), "the sample account puts its signature in");
    let sent = checked(&s);
    assert!(sent.text.starts_with("Thiss is my text."), "{:?}", sent.text);
    assert!(!sent.text.contains("Avery Quinn") && !sent.text.contains("Lumen Studio"), "the signature stays here: {:?}", sent.text);
    assert!(!sent.cut);
    // Its positions are the body's.
    let (from, to) = place(&s, "Thiss");
    assert_eq!(sent.text.chars().skip(from).take(to - from).collect::<String>(), "Thiss");
}

#[test]
fn a_reply_in_html_sends_the_owners_words_and_never_the_original() {
    let mut s = session();
    let id = html_message(&mut s);
    run(&mut s, "mail.reply", json!({"id": id}));
    assert!(s.compose.as_ref().unwrap().quote.is_some());
    write(&mut s, "I has read it.");
    let sent = checked(&s);
    assert!(sent.text.starts_with("I has read it."), "{:?}", sent.text);
    for theirs in ["secret plans", "Rowan Vale", "Original Message", "Avery Quinn"] {
        assert!(!sent.text.contains(theirs), "{theirs}: {:?}", sent.text);
    }
}

#[test]
fn a_forward_in_html_and_a_forward_as_attachment_send_only_the_owners_words() {
    let mut s = session();
    let id = html_message(&mut s);
    run(&mut s, "mail.forward", json!({"id": id}));
    write(&mut s, "See below.");
    assert!(checked(&s).text.starts_with("See below.") && !checked(&s).text.contains("secret"));
    run(&mut s, "compose.discard", json!({}));
    run(&mut s, "mail.forwardAsAttachment", json!({"id": id}));
    write(&mut s, "Attached is they're message.");
    let sent = checked(&s);
    assert!(sent.text.starts_with("Attached is they're message.") && !sent.text.contains("secret"), "{:?}", sent.text);
}

#[test]
fn a_reply_with_the_original_in_its_text_sends_nothing() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Inbox, "RE: Release checklist");
    run(&mut s, "mail.reply", json!({"id": id}));
    let c = s.compose.as_ref().unwrap();
    assert!(c.quote.is_none() && c.body.plain().contains("-----Original Message-----"), "the sample's is a plain-text original");
    write(&mut s, "Looks good to me.");
    assert_eq!(to_check(&s), Err(Withheld::OriginalInText), "the signature is above the original, but the owner may write under it too");
}

#[test]
fn a_plain_forward_with_the_original_in_its_text_sends_nothing() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Inbox, "RE: Release checklist");
    run(&mut s, "mail.forward", json!({"id": id}));
    write(&mut s, "FYI");
    assert_eq!(to_check(&s), Err(Withheld::OriginalInText));
}

#[test]
fn an_original_edited_into_the_text_pauses_checking_until_it_is_put_back() {
    let mut s = session();
    let id = html_message(&mut s);
    run(&mut s, "mail.reply", json!({"id": id}));
    write(&mut s, "Thanks.");
    assert!(to_check(&s).is_ok());
    run(&mut s, "compose.editQuote", json!({}));
    assert!(s.compose.as_ref().unwrap().body.plain().contains("secret plans"));
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText));
    // Edited there, it is still someone else's text in the owner's.
    let (from, to) = place(&s, "secret");
    run(&mut s, "compose.replaceText", json!({"from": from, "to": to, "expected": "secret", "text": "open"}));
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText));
    run(&mut s, "compose.undo", json!({}));
    run(&mut s, "compose.undo", json!({}));
    assert!(s.compose.as_ref().unwrap().quote.is_some(), "the original is carried again");
    assert!(checked(&s).text.starts_with("Thanks."));
    run(&mut s, "compose.redo", json!({}));
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText), "and in the text again");
}

#[test]
fn an_original_removed_leaves_the_owners_words_to_check() {
    let mut s = session();
    let id = html_message(&mut s);
    run(&mut s, "mail.reply", json!({"id": id}));
    write(&mut s, "Thanks.");
    run(&mut s, "compose.removeQuote", json!({}));
    let sent = checked(&s);
    assert!(sent.text.starts_with("Thanks.") && !sent.text.contains("secret"));
}

#[test]
fn a_draft_reopened_without_a_marked_signature_sends_nothing() {
    let mut s = session();
    let draft = in_folder(&s, FolderKind::Drafts, "RE: Feedback on the onboarding flow");
    run(&mut s, "mail.editDraft", json!({"id": draft}));
    let c = s.compose.as_ref().unwrap();
    assert!(c.reopened);
    assert!(c.body.text().signature().is_none(), "a draft from elsewhere marks no signature");
    assert!(to_check(&s).is_err());
}

#[test]
fn a_draft_saved_here_with_a_plain_signature_opens_again_unmarked_and_sends_nothing() {
    let mut s = session();
    run(&mut s, "mail.new", json!({"to": "maya@lumen.example", "subject": "Draft"}));
    write(&mut s, "My own words.");
    assert!(to_check(&s).unwrap().is_some());
    run(&mut s, "compose.saveDraft", json!({}));
    let draft = s.compose.as_ref().unwrap().draft.unwrap();
    assert!(to_check(&s).unwrap().is_some(), "saved, it is still the message written here");
    run(&mut s, "compose.close", json!({}));
    run(&mut s, "mail.editDraft", json!({"id": draft}));
    // (Only a signature with pictures is marked in the saved HTML; the sample's has none.)
    assert!(s.compose.as_ref().unwrap().body.text().signature().is_none());
    assert_eq!(to_check(&s), Err(Withheld::SignatureUnmarked));
}

#[test]
fn a_message_sent_again_is_made_again_and_sends_nothing_while_its_signature_is_unmarked() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Sent, "Lisbon conference travel");
    run(&mut s, "mail.resend", json!({"id": id}));
    let c = s.compose.as_ref().unwrap();
    assert!(c.reopened, "made again, though it is a new message");
    assert!(c.body.text().signature().is_none());
    assert_eq!(to_check(&s), Err(Withheld::SignatureUnmarked));
}

#[test]
fn the_reopened_flag_is_kept_with_the_message_being_written() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Sent, "Lisbon conference travel");
    run(&mut s, "mail.resend", json!({"id": id}));
    let c = s.compose.clone().unwrap();
    let saved = serde_json::to_value(&c).unwrap();
    assert_eq!(saved["reopened"], json!(true));
    let back: crate::Compose = serde_json::from_value(saved).unwrap();
    assert!(back.reopened);
    // One saved before the flag existed is a new message.
    let mut older = serde_json::to_value(crate::Compose::default()).unwrap();
    older.as_object_mut().unwrap().remove("reopened");
    assert!(!serde_json::from_value::<crate::Compose>(older).unwrap().reopened);
}

#[test]
fn lines_quoted_with_a_mark_in_a_reopened_message_send_nothing() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Sent, "Lisbon conference travel");
    run(&mut s, "mail.resend", json!({"id": id}));
    // Marked as a signature, so only the quote can stop it.
    let c = s.compose.as_mut().unwrap();
    let mut paragraphs = c.body.text().paragraphs().to_vec();
    paragraphs.insert(0, mailcraft_model::rich::Paragraph::new(vec![mailcraft_model::rich::Run::plain("> what they wrote")], Default::default()));
    paragraphs.push(mailcraft_model::rich::Paragraph {
        signature: true,
        ..mailcraft_model::rich::Paragraph::new(vec![mailcraft_model::rich::Run::plain("Avery")], Default::default())
    });
    c.body = mailcraft_model::RichBody::new(mailcraft_model::RichText::from_paragraphs(paragraphs));
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText));
}

#[test]
fn a_long_text_is_cut_at_a_characters_edge() {
    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    write(&mut s, &"é".repeat(MAX_CHARS + 50));
    let sent = checked(&s);
    assert!(sent.cut);
    assert_eq!(sent.text.chars().count(), MAX_CHARS);

    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    // Four bytes each: the byte cap comes first, and never inside one.
    write(&mut s, &"😀".repeat(MAX_BYTES / 4 + 10));
    let sent = checked(&s);
    assert!(sent.cut && sent.text.len() <= MAX_BYTES);
    assert_eq!(sent.text.len() % 4, 0, "whole emoji only");
}

#[test]
fn a_picture_and_a_line_break_keep_the_positions_of_the_body() {
    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    let c = s.compose.as_mut().unwrap();
    let mut paragraphs = c.body.text().paragraphs().to_vec();
    let picture = mailcraft_model::rich::Run { picture: Some(7), ..mailcraft_model::rich::Run::plain(mailcraft_model::rich::OBJECT.to_string()) };
    let first = mailcraft_model::rich::Paragraph::new(
        vec![mailcraft_model::rich::Run::plain("One\u{2028}two "), picture, mailcraft_model::rich::Run::plain(" thre")],
        Default::default(),
    );
    paragraphs.insert(0, first);
    c.body = mailcraft_model::RichBody::new(mailcraft_model::RichText::from_paragraphs(paragraphs));
    let sent = checked(&s);
    let (from, to) = place(&s, "thre");
    assert_eq!(sent.text.chars().skip(from).take(to - from).collect::<String>(), "thre");
    assert!(sent.text.starts_with("One\ntwo   thre"), "{:?}", sent.text);
}

#[test]
fn no_message_nothing_to_check() {
    let s = session();
    assert_eq!(to_check(&s), Ok(None));
}

#[test]
fn a_reopened_message_with_its_signature_marked_sends_the_words_above_it() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Sent, "Lisbon conference travel");
    run(&mut s, "mail.resend", json!({"id": id}));
    let c = s.compose.as_mut().unwrap();
    let mut paragraphs = c.body.text().paragraphs().to_vec();
    paragraphs.push(mailcraft_model::rich::Paragraph {
        signature: true,
        ..mailcraft_model::rich::Paragraph::new(vec![mailcraft_model::rich::Run::plain("Marked Signature")], Default::default())
    });
    c.body = mailcraft_model::RichBody::new(mailcraft_model::RichText::from_paragraphs(paragraphs));
    let sent = checked(&s);
    assert!(sent.text.contains("Lisbon conference") && !sent.text.contains("Marked Signature"), "{:?}", sent.text);
}

#[test]
fn a_replys_original_stays_withheld_once_its_opening_line_is_deleted() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Inbox, "RE: Release checklist");
    run(&mut s, "mail.reply", json!({"id": id}));
    // Without a signature, so nothing but the opening line marked where the original began.
    let c = s.compose.as_mut().unwrap();
    let paragraphs: Vec<_> = c.body.text().paragraphs().iter().filter(|p| !p.signature).cloned().collect();
    c.body = mailcraft_model::RichBody::new(mailcraft_model::RichText::from_paragraphs(paragraphs));
    let (from, to) = place(&s, "-----Original Message-----");
    run(&mut s, "compose.replaceText", json!({"from": from, "to": to, "expected": "-----Original Message-----", "text": ""}));
    assert!(!s.compose.as_ref().unwrap().body.plain().contains("Original Message"));
    assert!(s.compose.as_ref().unwrap().body.plain().contains("Tomás"), "the original is still there");
    assert_eq!(to_check(&s), Err(Withheld::OriginalInText));
}

#[test]
fn a_reply_without_its_original_is_still_checked() {
    let mut s = session();
    s.prefs.quote_on_reply = false;
    let id = in_folder(&s, FolderKind::Inbox, "RE: Release checklist");
    run(&mut s, "mail.reply", json!({"id": id}));
    assert!(!s.compose.as_ref().unwrap().original_in_text);
    write(&mut s, "Looks good to me.");
    assert!(checked(&s).text.starts_with("Looks good to me."));
}

#[test]
fn a_draft_saved_with_its_original_in_the_text_keeps_it_withheld() {
    let mut s = session();
    let id = in_folder(&s, FolderKind::Sent, "RE: Release checklist");
    run(&mut s, "mail.resend", json!({"id": id}));
    assert!(s.compose.as_ref().unwrap().original_in_text);
    let saved = serde_json::to_value(s.compose.as_ref().unwrap()).unwrap();
    assert_eq!(saved["originalInText"], json!(true));
}

#[test]
fn lines_quoted_with_a_mark_in_any_message_send_nothing() {
    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    write(&mut s, "> their quoted words\nMine.");
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText), "a new message too");

    let mut s = session();
    run(&mut s, "mail.new", json!({}));
    write(&mut s, "Mine.");
    // After a manual line break, inside the paragraph.
    run(&mut s, "compose.select", json!({"from": 5}));
    run(&mut s, "compose.type", json!({"text": "\u{2028}  > theirs"}));
    assert!(s.compose.as_ref().unwrap().body.text().paragraphs()[0].text().contains('\u{2028}'));
    assert_eq!(to_check(&s), Err(Withheld::QuoteInText));
}
