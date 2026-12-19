// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::grammar::{clean_replacement, languagetool_language, shown_text};

#[test]
fn spelling_tags_become_languagetool_languages() {
    assert_eq!(languagetool_language("en_GB").as_deref(), Some("en-GB"));
    assert_eq!(languagetool_language("en-GB").as_deref(), Some("en-GB"));
    assert_eq!(languagetool_language("en-US-x-builtin").as_deref(), Some("en-US"));
    assert_eq!(languagetool_language("de_DE.UTF-8").as_deref(), Some("de-DE"));
    assert_eq!(languagetool_language("sr_RS@latin").as_deref(), Some("sr-RS"));
    assert_eq!(languagetool_language("FR").as_deref(), Some("fr"));
    assert_eq!(languagetool_language("pt_br").as_deref(), Some("pt-BR"));
    assert_eq!(languagetool_language("ca-ES-valencia").as_deref(), Some("ca-ES-valencia"));
}

#[test]
fn what_is_no_language_tag_is_refused() {
    for tag in ["", " ", "-", "e", "english", "en GB", "en/GB", "en&x=1", "en-", "1n-GB", "en-GB-a-b-c", "en-toolongsubtag", "é"] {
        assert_eq!(languagetool_language(tag), None, "{tag:?}");
    }
}

#[test]
fn a_servers_text_is_cut_and_has_no_controls() {
    assert_eq!(shown_text("one\ntwo\u{7}", 100), "one two ");
    assert_eq!(shown_text("abcdef", 3), "abc…");
    assert_eq!(shown_text("😀😀😀", 2), "😀😀…");
}

#[test]
fn a_suggestion_is_one_plain_line() {
    assert_eq!(clean_replacement("their").as_deref(), Some("their"));
    assert_eq!(clean_replacement("").as_deref(), Some(""));
    assert_eq!(clean_replacement("two\nlines"), None);
    assert_eq!(clean_replacement("right\u{202E}left"), None);
    assert_eq!(clean_replacement("zero\u{200B}width"), None);
    assert_eq!(clean_replacement("\u{061C}word"), None, "the Arabic Letter Mark is invisible");
    assert_eq!(clean_replacement("كلمة").as_deref(), Some("كلمة"), "Arabic itself is welcome");
    assert_eq!(clean_replacement("\u{fffc}"), None);
    assert_eq!(clean_replacement(&"a".repeat(121)), None);
    assert_eq!(clean_replacement(&"a".repeat(120)).map(|s| s.len()), Some(120));
}
