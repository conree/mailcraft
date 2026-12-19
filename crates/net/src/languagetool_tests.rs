// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The LanguageTool client against stand-in servers on this computer: never a real one.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use mailcraft_model::grammar::{Failure, GrammarJob, MAX_PROBLEMS, MAX_REPLACEMENTS};
use proptest::prelude::*;

use crate::languagetool::{check_on, check_within, parse};

/// A server that takes one request, hands it back through the channel, and answers `answer`
/// (the whole of what it writes, status line and headers too).
fn stand_in(answer: Vec<u8>) -> (u16, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut got = Vec::new();
        let mut chunk = [0u8; 4096];
        // The head, then as much body as it says.
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            got.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0);
                if body.len() >= length {
                    break;
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&got).to_string());
        let _ = stream.write_all(&answer);
        let _ = stream.flush();
    });
    (port, rx)
}

fn ok(json: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}", json.len()).into_bytes()
}

fn job(text: &str) -> GrammarJob {
    GrammarJob { text: text.into(), language: "en-GB".into() }
}

#[test]
fn a_check_goes_to_this_computer_with_the_text_and_its_language_and_nothing_else() {
    let (port, request) = stand_in(ok(r#"{"matches":[]}"#));
    let found = check_on(port, &GrammarJob { text: "It's a cat & a dog.".into(), language: "en-GB".into() }).unwrap();
    assert!(found.problems.is_empty());
    let request = request.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(request.starts_with("POST /v2/check HTTP/1.1\r\n"), "{request}");
    assert!(request.contains(&format!("Host: 127.0.0.1:{port}\r\n")), "{request}");
    assert!(request.contains("Content-Type: application/x-www-form-urlencoded\r\n"));
    assert!(request.ends_with("text=It%27s%20a%20cat%20%26%20a%20dog.&language=en-GB") || request.contains("text=It%27s+a+cat"), "{request}");
    let lower = request.to_ascii_lowercase();
    for header in ["authorization:", "cookie:", "referer:", "proxy-", "x-api-key"] {
        assert!(!lower.contains(header), "{header} sent: {request}");
    }
}

#[test]
fn offsets_in_utf16_units_become_whole_characters() {
    // "😀" is two UTF-16 units and one character; "é" one of each.
    let text = "😀 Thiss is é tst.";
    let json = r#"{"matches":[
        {"message":"Possible spelling mistake","offset":3,"length":5,"replacements":[{"value":"This"}],"rule":{"id":"MORFOLOGIK_RULE_EN_GB"}},
        {"message":"Spelling","offset":14,"length":3,"replacements":[{"value":"test"},{"value":"tat"}],"rule":{"id":"R2"}}
    ]}"#;
    let found = parse(json.as_bytes(), text).unwrap();
    let chars: Vec<char> = text.chars().collect();
    let words: Vec<String> = found.problems.iter().map(|p| chars[p.from..p.to].iter().collect()).collect();
    assert_eq!(words, ["Thiss", "tst"]);
    assert_eq!(found.problems[0].replacements, ["This"]);
    assert_eq!(found.problems[0].rule, "MORFOLOGIK_RULE_EN_GB");
    assert!(!found.partial);
}

#[test]
fn a_place_inside_an_emoji_takes_the_whole_emoji() {
    let text = "a😀b";
    // Unit 2 is the second half of the emoji: the match starts with it whole.
    let found = parse(br#"{"matches":[{"message":"m","offset":2,"length":1}]}"#, text).unwrap();
    assert_eq!((found.problems[0].from, found.problems[0].to), (1, 2));
    // From inside it to the end of `b`.
    let found = parse(br#"{"matches":[{"message":"m","offset":2,"length":2}]}"#, text).unwrap();
    assert_eq!((found.problems[0].from, found.problems[0].to), (1, 3));
}

#[test]
fn a_match_past_the_end_empty_or_overlapping_is_left_out() {
    let text = "abc def";
    let json = r#"{"matches":[
        {"message":"past","offset":5,"length":9},
        {"message":"empty","offset":1,"length":0},
        {"message":"huge","offset":18446744073709551615,"length":18446744073709551615},
        {"message":"negative","offset":-1,"length":2},
        {"message":"first","offset":0,"length":3},
        {"message":"overlaps","offset":2,"length":3},
        {"message":"","shortMessage":"short","offset":4,"length":3}
    ]}"#;
    let found = parse(json.as_bytes(), text).unwrap();
    let kept: Vec<(&str, usize, usize)> = found.problems.iter().map(|p| (p.message.as_str(), p.from, p.to)).collect();
    assert_eq!(kept, [("first", 0, 3), ("short", 4, 7)]);
}

#[test]
fn an_answer_is_capped() {
    let one = r#"{"message":"m","offset":0,"length":1,"replacements":[RS]}"#;
    let replacements = (0..100).map(|i| format!(r#"{{"value":"w{i}"}}"#)).collect::<Vec<_>>().join(",");
    let text = "x".repeat(2 * MAX_PROBLEMS);
    let matches: Vec<String> =
        (0..2 * MAX_PROBLEMS).map(|i| one.replace("RS", &replacements).replace(r#""offset":0"#, &format!(r#""offset":{i}"#))).collect();
    let json = format!(r#"{{"matches":[{}]}}"#, matches.join(","));
    let found = parse(json.as_bytes(), &text).unwrap();
    assert_eq!(found.problems.len(), MAX_PROBLEMS);
    assert!(found.partial);
    assert!(found.problems.iter().all(|p| p.replacements.len() == MAX_REPLACEMENTS));
    let long = format!(
        r#"{{"matches":[{{"message":"{}","offset":0,"length":1,"replacements":[{{"value":"a\nb"}},{{"value":"{}"}},{{"value":""}}],"rule":{{"id":"<script>"}}}}]}}"#,
        "m".repeat(5000),
        "v".repeat(500)
    );
    let found = parse(long.as_bytes(), "x").unwrap();
    let p = &found.problems[0];
    assert_eq!(p.message.chars().count(), 401, "400 and the ellipsis");
    assert_eq!(p.replacements, [""], "a suggestion of two lines or too long is refused; one that removes is kept");
    assert_eq!(p.rule, "");
}

#[test]
fn what_is_not_languagetools_answer_is_unreadable() {
    for body in [&b"not json"[..], b"[]", b"{}", br#"{"matches":{}}"#, b"\xff\xfe", b""] {
        assert_eq!(parse(body, "text"), None, "{body:?}");
    }
    assert_eq!(parse(&vec![b' '; super::languagetool::MAX_ANSWER + 1], "text"), None);
}

#[test]
fn a_malformed_answer_from_the_server_is_an_error() {
    let (port, _request) = stand_in(ok("<html>hello</html>"));
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::Unreadable));
    let (port, _request) = stand_in(b"NOT HTTP AT ALL\r\n\r\n".to_vec());
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::Unreadable));
}

#[test]
fn an_oversized_answer_is_an_error() {
    let big = format!(r#"{{"matches":[],"pad":"{}"}}"#, "x".repeat(super::languagetool::MAX_ANSWER + 10));
    let (port, _request) = stand_in(ok(&big));
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::Unreadable));
}

#[test]
fn a_redirect_is_never_followed() {
    // Where it points has its own listener: nothing must arrive there.
    let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let to = elsewhere.local_addr().unwrap().port();
    let answer = format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{to}/v2/check\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let (port, _request) = stand_in(answer.into_bytes());
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::Redirect));
    thread::sleep(Duration::from_millis(100));
    assert!(elsewhere.accept().is_err(), "the redirect was followed");
}

#[test]
fn an_error_status_is_said() {
    let (port, _request) = stand_in(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops".to_vec());
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::Status(500)));
}

#[test]
fn nothing_listening_is_no_server() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    assert_eq!(check_on(port, &job("Hello")), Err(Failure::NoServer));
}

#[test]
fn a_server_that_never_answers_is_too_slow() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let held = thread::spawn(move || {
        let accepted = listener.accept();
        thread::sleep(Duration::from_millis(800));
        drop(accepted);
    });
    assert_eq!(check_within(port, &job("Hello"), Duration::from_millis(200)), Err(Failure::TooSlow));
    let _ = held.join();
}

#[test]
fn a_language_that_is_no_tag_is_never_sent() {
    let (port, request) = stand_in(ok(r#"{"matches":[]}"#));
    let bad = GrammarJob { text: "Hello".into(), language: "en&x=1".into() };
    assert_eq!(check_on(port, &bad), Err(Failure::Unreadable));
    assert!(request.recv_timeout(Duration::from_millis(200)).is_err(), "nothing was asked");
}

proptest! {
    #[test]
    fn any_answer_never_panics(body in proptest::collection::vec(any::<u8>(), 0..2048), text in ".{0,40}") {
        let _ = parse(&body, &text);
    }

    #[test]
    fn any_offsets_land_on_whole_characters(text in ".{0,40}", offset in 0u64..200, length in 0u64..200) {
        let json = format!(r#"{{"matches":[{{"message":"m","offset":{offset},"length":{length}}}]}}"#);
        let found = parse(json.as_bytes(), &text).unwrap();
        let count = text.chars().count();
        for p in found.problems {
            prop_assert!(p.from < p.to && p.to <= count);
        }
    }
}

#[test]
fn the_answer_has_one_deadline_however_it_drips_in() {
    // The head comes inside the time allowed and the body after it, while each read on its own
    // would still be within the time allowed: not taken.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else { return };
        let mut chunk = [0u8; 4096];
        let _ = stream.read(&mut chunk);
        let body = r#"{"matches":[]}"#;
        thread::sleep(Duration::from_millis(300));
        let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes());
        thread::sleep(Duration::from_millis(400));
        let _ = stream.write_all(body.as_bytes());
        thread::sleep(Duration::from_millis(200));
    });
    let started = std::time::Instant::now();
    assert_eq!(check_within(port, &job("Hello"), Duration::from_millis(500)), Err(Failure::TooSlow));
    assert!(started.elapsed() < Duration::from_millis(680), "{:?}", started.elapsed());
    let _ = server.join();
}
