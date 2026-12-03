// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! File › Print: the message drawn as the reading pane draws it, paged where no line is cut, on
//! the paper, orientation and margins chosen; its page in the File backstage; a PDF of the pages
//! chosen handed to the print service only on its Print button; Print to PDF; nothing for an agent.

use std::sync::{Arc, Mutex};

use mailcraft_engine::Session;
use serde_json::json;

use super::{ColorMode, Margins, Orientation, Paper, PrintJob, Range, Sheet, Sides, page_end, page_list, pages, pdf};
use crate::{MailApp, Services};

/// Wednesday 2026-10-14 16:00 UTC.
const NOW: i64 = 1_791_993_600;

type Printed = Arc<Mutex<Vec<PrintJob>>>;

fn app() -> (MailApp, u64, Printed) {
    let mut app = MailApp::new(Session::at(mailcraft_engine::sample::mailbox(NOW, 0), NOW, 0), Services::default());
    app.autosave = false;
    let id = app.session.rows().first().map(|r| r.id).unwrap();
    app.run("mail.select", json!({"id": id})).unwrap();
    let printed: Printed = Default::default();
    let sink = printed.clone();
    app.services.print_job = Some(Box::new(move |job: PrintJob| {
        sink.lock().unwrap().push(job);
        Ok(())
    }));
    app.services.printers = Some(Box::new(|| Ok((vec!["Desk".to_string(), "Office".to_string()], Some("Office".to_string())))));
    (app, id, printed)
}

fn ink(page: &egui::ColorImage) -> usize {
    page.pixels.iter().filter(|p| p.r() < 200 || p.g() < 200 || p.b() < 200).count()
}

fn long(a: &mut MailApp, id: u64) {
    let body: String = (1..=400).map(|i| format!("<p>Line number {i} of a long message.</p>")).collect();
    a.session.mailbox.message_mut(id).unwrap().body.html = Some(body);
}

fn page_count(pdf: &[u8]) -> usize {
    String::from_utf8_lossy(pdf).matches("/Type /Page ").count()
}

#[test]
fn the_message_is_drawn_on_letter_pages_at_300_dpi() {
    let (mut a, id, _) = app();
    let m = a.session.loaded_message(id).unwrap();
    let drawn = pages(&mut a, &m, &Sheet::LETTER);
    assert!(!drawn.is_empty());
    for page in &drawn {
        assert_eq!(page.size, [2250, 3000]);
    }
    // There is text on the first page: the header and the body.
    assert!(ink(&drawn[0]) > 2_000, "the first page is blank");
    // Saved to look at, when asked.
    if let Ok(dir) = std::env::var("MAILCRAFT_PRINT_SHOTS") {
        for (i, page) in drawn.iter().enumerate() {
            let rgba: Vec<u8> = page.pixels.iter().flat_map(|p| [p.r(), p.g(), p.b(), 255]).collect();
            image::save_buffer(format!("{dir}/page-{}.png", i + 1), &rgba, 2250, 3000, image::ColorType::Rgba8).unwrap();
        }
    }
}

#[test]
fn landscape_and_narrow_margins_draw_wider_pages() {
    let (mut a, id, _) = app();
    let m = a.session.loaded_message(id).unwrap();
    let settings = super::Settings { orientation: Orientation::Landscape, margins: Margins::Narrow, paper: Paper::A4, ..Default::default() };
    let sheet = Sheet::from_settings(&settings);
    assert!(sheet.paper[0] > sheet.paper[1], "landscape lies wide");
    let drawn = pages(&mut a, &m, &sheet);
    // A4 landscape is 11.69 in wide; a quarter inch each side leaves 11.19 in, at 300 dpi.
    assert_eq!(drawn[0].size[0], (((297.0 / 25.4) - 0.5) * 96.0 * 300.0 / 96.0_f32).ceil() as usize);
    assert!(drawn[0].size[0] > drawn[0].size[1]);
}

#[test]
fn a_long_message_takes_more_pages_and_no_line_is_cut() {
    let (mut a, id, _) = app();
    long(&mut a, id);
    let m = a.session.loaded_message(id).unwrap();
    let drawn = pages(&mut a, &m, &Sheet::LETTER);
    assert!(drawn.len() >= 3, "{} pages", drawn.len());
    // Each page ends on white: the last rows of pixels it has are blank, so no line runs off it.
    for page in &drawn {
        let last_row = &page.pixels[page.pixels.len() - 2250..];
        assert!(last_row.iter().all(|p| *p == egui::Color32::WHITE));
    }
}

#[test]
fn a_page_ends_at_a_gap_between_lines() {
    let h = 960.0;
    // A line across the foot of the page: the page ends above it.
    let rows = vec![(h - 30.0, h - 14.0), (h - 10.0, h + 6.0)];
    assert_eq!(page_end(0.0, 3.0 * h, h, &rows), h - 14.0);
    // No line at the foot: the full page.
    assert_eq!(page_end(0.0, 3.0 * h, h, &[(10.0, 20.0)]), h);
    // The last page ends where the drawing does.
    assert_eq!(page_end(h, h + 100.0, h, &rows), h + 100.0);
}

#[test]
fn the_pdf_has_a_page_of_the_paper_each_and_a_good_index() {
    let page = egui::ColorImage::filled([75, 100], egui::Color32::from_rgb(10, 20, 30));
    let doc = pdf::document(&[&page, &page], 10.0, "Quarterly (numbers) \\ test", &Sheet::LETTER, false);
    let text = String::from_utf8_lossy(&doc);
    assert!(doc.starts_with(b"%PDF-1.4\n"));
    assert!(text.ends_with("%%EOF\n"));
    assert_eq!(page_count(&doc), 2);
    assert!(text.contains("/MediaBox [0 0 612.00 792.00]"));
    // The title can't end its string: it is written in hex.
    assert!(!text.contains("(Quarterly"));
    // Every object the index names starts where it says.
    let xref = text.rfind("xref\n").unwrap();
    for line in text[xref..].lines().skip(3).take_while(|l| l.ends_with(" n ")) {
        let at: usize = line[..10].parse().unwrap();
        assert!(text[at..].split_whitespace().nth(2) == Some("obj"), "{line}");
    }
    // Landscape A4: the sheet lies wide.
    let wide = Sheet::from_settings(&super::Settings { orientation: Orientation::Landscape, paper: Paper::A4, ..Default::default() });
    let doc = pdf::document(&[&page], 10.0, "t", &wide, false);
    assert!(String::from_utf8_lossy(&doc).contains("/MediaBox [0 0 841.89 595.28]"));
}

#[test]
fn print_opens_file_print_and_only_its_print_button_prints() {
    let (mut a, _, printed) = app();
    let r = a.run("file.print", json!({})).unwrap();
    assert_eq!(r["page"], "print");
    assert!(a.ui.backstage);
    assert_eq!(a.ui.backstage_page, "print");
    assert!(printed.lock().unwrap().is_empty(), "nothing prints before the owner says so");
    // The system's default printer is chosen.
    let page = a.print_page.as_ref().unwrap();
    assert_eq!(page.printers.get(page.printer).map(String::as_str), Some("Office"));
    a.ui.print.sides = Sides::LongEdge;
    a.ui.print.color = ColorMode::Mono;
    a.ui.print.paper = Paper::A4;
    let said = a.run("ui.printNow", json!({})).unwrap();
    assert_eq!(said["printer"], "Office");
    assert!(!a.ui.backstage, "File closes once it is printed");
    let printed = printed.lock().unwrap();
    let [job] = printed.as_slice() else { panic!("{} jobs", printed.len()) };
    assert_eq!((job.printer.as_str(), job.copies, job.media, job.sides, job.color), ("Office", 1, "A4", "two-sided-long-edge", false));
    assert!(job.pdf.starts_with(b"%PDF-"));
}

#[test]
fn only_the_pages_chosen_are_printed() {
    let (mut a, id, printed) = app();
    long(&mut a, id);
    a.run("file.print", json!({})).unwrap();
    // Drawn on the first print, as the page is on its first frame.
    super::ready(&mut a).unwrap();
    let page = a.print_page.as_mut().unwrap();
    assert!(page.pages.len() >= 3);
    (page.range, page.typed, page.copies) = (Range::Pages, "2".into(), 3);
    a.run("ui.printNow", json!({})).unwrap();
    {
        let printed = printed.lock().unwrap();
        assert_eq!(page_count(&printed[0].pdf), 1);
        assert_eq!(printed[0].copies, 3);
    }
    // A page that isn't there prints nothing, and says why.
    a.run("file.print", json!({})).unwrap();
    let page = a.print_page.as_mut().unwrap();
    (page.range, page.typed) = (Range::Pages, "99".into());
    assert!(a.run("ui.printNow", json!({})).is_err());
    assert_eq!(printed.lock().unwrap().len(), 1);
}

#[test]
fn pages_typed_are_read_as_people_write_them() {
    assert_eq!(page_list("1-3, 5", 6), Some(vec![0, 1, 2, 4]));
    assert_eq!(page_list("2;2;1", 3), Some(vec![1, 0]));
    assert_eq!(page_list("4–5", 5), Some(vec![3, 4]));
    for bad in ["", "0", "3-1", "7", "a", "1-", "1-99999999999999999999999"] {
        assert_eq!(page_list(bad, 6), None, "{bad:?}");
    }
}

#[test]
fn print_to_pdf_writes_the_pages_chosen() {
    let (mut a, _, printed) = app();
    a.run("file.print", json!({})).unwrap();
    let dir = std::env::temp_dir().join(format!("mailcraft-print-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("message.pdf");
    a.run("ui.printToPdf", json!({"path": path.to_string_lossy()})).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
    assert!(page_count(&bytes) >= 1);
    assert!(printed.lock().unwrap().is_empty(), "nothing went to a printer");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_a_printer_print_is_refused_and_nothing_is_sent() {
    let (mut a, _, printed) = app();
    a.services.printers = None;
    a.run("file.print", json!({})).unwrap();
    assert!(a.run("ui.printNow", json!({})).is_err());
    assert!(printed.lock().unwrap().is_empty());
}

#[test]
fn nothing_selected_is_refused() {
    let (mut a, _, _) = app();
    a.session.sel.messages.clear();
    assert!(a.run("file.print", json!({})).is_err());
    assert!(a.print_page.is_none());
}

#[test]
fn the_buttons_need_file_print_open() {
    let (mut a, _, _) = app();
    for id in ["ui.printNow", "ui.printToPdf", "ui.printSystemDialog"] {
        assert!(a.run(id, json!({"path": "/nonexistent/x.pdf"})).is_err(), "{id}");
    }
}

#[test]
fn an_agent_cannot_print() {
    for id in ["file.print", "ui.printNow", "ui.printToPdf", "ui.printSystemDialog"] {
        assert_eq!(mailcraft_engine::agent::access(id), Some(mailcraft_engine::agent::Access::Never), "{id}");
    }
}

#[test]
fn file_has_a_print_page_and_the_ribbon_no_print_tab() {
    let (a, _, _) = app();
    assert!(crate::backstage::PAGES.iter().any(|(code, _, _)| *code == "print"));
    assert!(!crate::ribbon::tabs(&a).contains(&"Print"));
}

#[test]
fn settings_are_kept_and_an_unknown_one_reads_as_the_default() {
    let s = super::Settings {
        color: ColorMode::Mono,
        sides: Sides::ShortEdge,
        paper: Paper::Legal,
        orientation: Orientation::Landscape,
        margins: Margins::Minimum,
    };
    let back: super::Settings = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
    assert_eq!(back, s);
    let odd: super::Settings = serde_json::from_value(json!({"paper": "tabloid", "sides": 7})).unwrap();
    assert_eq!(odd, super::Settings::default());
}

#[test]
fn paper_out_of_reason_from_the_system_dialog_is_taken_as_letter() {
    for paper_mm in [[841.0, 1189.0], [f32::NAN, 279.0], [10.0, 10.0], [f32::INFINITY, 300.0]] {
        let setup = super::Setup { token: 1, paper_mm, edges_mm: [f32::NAN, -5.0, 1e9, 4.2] };
        let sheet = Sheet::of(&setup, Margins::Normal);
        assert_eq!(sheet.paper, Sheet::LETTER.paper, "{paper_mm:?}");
    }
    // A printer's edge never takes more than a fifth of a side, and Normal is never under half an inch.
    let setup = super::Setup { token: 1, paper_mm: [215.9, 279.4], edges_mm: [1e9, 0.0, f32::NAN, 4.2] };
    let sheet = Sheet::of(&setup, Margins::Normal);
    assert!(sheet.margins.iter().all(|m| *m >= 0.5 && *m <= 11.0 * 0.2 + 1e-3), "{:?}", sheet.margins);
}

#[test]
fn a_message_on_the_largest_paper_is_drawn_within_the_memory_cap() {
    let (mut a, id, _) = app();
    long(&mut a, id);
    let m = a.session.loaded_message(id).unwrap();
    let setup = super::Setup { token: 1, paper_mm: [432.0, 432.0], edges_mm: [0.0; 4] };
    let drawn = pages(&mut a, &m, &Sheet::of(&setup, Margins::Minimum));
    let pixels: usize = drawn.iter().map(|p| p.size[0] * p.size[1]).sum();
    assert!(pixels <= super::MAX_PIXELS, "{pixels} pixels");
}

#[test]
fn black_and_white_writes_greys() {
    let page = egui::ColorImage::filled([4, 4], egui::Color32::from_rgb(200, 20, 20));
    let colour = pdf::document(&[&page], 10.0, "t", &Sheet::LETTER, false);
    let grey = pdf::document(&[&page], 10.0, "t", &Sheet::LETTER, true);
    assert_ne!(colour, grey);
    assert_eq!(super::luma(255, 255, 255), 255);
    assert_eq!(super::luma(0, 0, 0), 0);
}

#[test]
fn file_print_follows_the_selected_message_and_lets_its_pages_go_with_file() {
    let (mut a, id, _) = app();
    a.run("file.print", json!({})).unwrap();
    assert_eq!(a.print_page.as_ref().unwrap().message, id);
    a.run("ui.backstage", json!({"value": false})).unwrap();
    assert!(a.print_page.is_none(), "the pages are let go of with File");
}
