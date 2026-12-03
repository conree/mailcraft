// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! File › Print (`file.print`, Ctrl+P, the Print button in the tab row beside Search commands): the message
//! printed as the reading pane shows it.
//!
//! - **File › Print** is a page of the File backstage: printer, colour, pages, copies, one or two
//!   sides, paper, orientation and margins on the left, and every page as it will print on the
//!   right. Print hands the pages to the system's print service ([`Services::print_job`],
//!   CUPS on Linux); Print to PDF saves them as a PDF; "Print using the system dialog" opens the
//!   desktop's own print dialog ([`Services::print`], GTK's through the XDG desktop portal) and
//!   prints with what it is told.
//! - **Drawn as the reading pane draws it.** The message (its header and its body) is laid out by
//!   the reading pane's own code ([`crate::reading::show_message`]) on a page of its own: a second
//!   egui context, never shown, as wide as the paper inside the margins, at 300 dots an inch, so
//!   that its letters are drawn for the paper and not enlarged from the screen. It has the
//!   window's fonts, the light theme's colours (paper is white), and the pictures the window
//!   already holds; nothing is downloaded for printing.
//! - **Paged where no line is cut**: a page ends at the last gap between lines that fits on it.
//! - **Drawn in memory** ([`raster`]), with no GPU and no other program, and put in a PDF
//!   ([`pdf`]) of one picture a page.
//! - Nothing is printed but on the owner's click, and agents can't ask for any of it
//!   (`agent::access`).
//!
//! [`Services::print_job`]: crate::Services::print_job
//! [`Services::print`]: crate::Services::print

mod pdf;
mod raster;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use egui::epaint::{ClippedShape, Shape};
use egui::{Color32, ColorImage, Pos2, Rect, Sense, Ui, pos2, vec2};
use mailcraft_model::{Id, Message};
use serde_json::{Value, json};

use crate::MailApp;
use crate::reading::Place;
use crate::reading::images::Pictures;
use crate::theme::Tokens;
use crate::widgets::primary_button;

pub(crate) const PRINT: &str = "file.print";
pub(crate) const SYSTEM_DIALOG: &str = "ui.printSystemDialog";
pub(crate) const TO_PDF: &str = "ui.printToPdf";
pub(crate) const SEND: &str = "ui.printNow";

/// Dots an inch the pages are drawn at.
pub(crate) const DPI: f32 = 300.0;
/// egui points an inch (the window's scale at 100 %).
const POINTS_PER_INCH: f32 = 96.0;
const MM_PER_INCH: f32 = 25.4;
/// Most pages printed of one message.
pub(crate) const MAX_PAGES: usize = 40;
/// The window number the page is drawn as: no window has it.
const PRINT_WINDOW: u64 = u64::MAX - 1;
/// Most passes the page is laid out in (a long message is laid out a part at a pass).
const MAX_PASSES: usize = 400;
/// Most pixels of all the pages of one message together (four bytes each): about 640 MB.
const MAX_PIXELS: usize = 160_000_000;
/// Paper sizes believed, in millimetres: from a business card to tabloid (17 inches).
const PAPER_MM: std::ops::RangeInclusive<f32> = 50.0..=432.0;
/// The most of a side a printer's edge may take, as a fraction of the paper.
const MAX_EDGE: f32 = 0.2;

/// A setting of File › Print: its values, the code each is kept under in `ui.json`, and its
/// English name (translated with `tl!` where shown). An unknown saved value reads as the default.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $code:literal, $label:literal;)+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            #[default]
            $($(#[$vdoc])* $variant,)+
        }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub fn code(self) -> &'static str {
                match self { $($name::$variant => $code,)+ }
            }
            pub fn from_code(code: &str) -> Option<$name> {
                $name::ALL.iter().copied().find(|v| v.code().eq_ignore_ascii_case(code.trim()))
            }
            pub fn label(self) -> &'static str {
                match self { $($name::$variant => tl_later!($label),)+ }
            }
        }
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = <serde_json::Value as serde::Deserialize>::deserialize(d)?;
                Ok(v.as_str().and_then($name::from_code).unwrap_or_default())
            }
        }
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.code())
            }
        }
    };
}

choice!(
    /// In colour, or in black and white.
    ColorMode {
        Color = "color", "Color printing";
        Mono = "blackAndWhite", "Black and white printing";
    }
);

choice!(
    /// One side of the paper, or both.
    Sides {
        One = "oneSided", "Print one sided";
        LongEdge = "longEdge", "Both sides, flip on long edge";
        ShortEdge = "shortEdge", "Both sides, flip on short edge";
    }
);

choice!(
    /// The paper.
    Paper {
        Letter = "letter", "Letter (8.5 × 11 in)";
        Legal = "legal", "Legal (8.5 × 14 in)";
        A4 = "a4", "A4 (210 × 297 mm)";
        A5 = "a5", "A5 (148 × 210 mm)";
    }
);

choice!(
    /// How the paper lies.
    Orientation {
        Portrait = "portrait", "Portrait";
        Landscape = "landscape", "Landscape";
    }
);

choice!(
    /// The margins round the message.
    Margins {
        Normal = "normal", "Normal (½ in)";
        Narrow = "narrow", "Narrow (¼ in)";
        Minimum = "minimum", "Minimum (⅙ in)";
    }
);

impl Sides {
    /// Its name for the print service (IPP `sides`).
    pub fn ipp(self) -> &'static str {
        match self {
            Sides::One => "one-sided",
            Sides::LongEdge => "two-sided-long-edge",
            Sides::ShortEdge => "two-sided-short-edge",
        }
    }
}

impl Paper {
    /// Upright, in inches.
    pub fn inches(self) -> [f32; 2] {
        match self {
            Paper::Letter => [8.5, 11.0],
            Paper::Legal => [8.5, 14.0],
            Paper::A4 => [210.0 / MM_PER_INCH, 297.0 / MM_PER_INCH],
            Paper::A5 => [148.0 / MM_PER_INCH, 210.0 / MM_PER_INCH],
        }
    }

    /// Its name for the print service (`media`).
    pub fn media(self) -> &'static str {
        match self {
            Paper::Letter => "Letter",
            Paper::Legal => "Legal",
            Paper::A4 => "A4",
            Paper::A5 => "A5",
        }
    }
}

impl Margins {
    pub fn inches(self) -> f32 {
        match self {
            Margins::Normal => 0.5,
            Margins::Narrow => 0.25,
            Margins::Minimum => 1.0 / 6.0,
        }
    }
}

/// File › Print's choices that are kept between runs (`ui.json`, `print`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub color: ColorMode,
    pub sides: Sides,
    pub paper: Paper,
    pub orientation: Orientation,
    pub margins: Margins,
}

/// Which pages are printed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Range {
    #[default]
    All,
    /// The page in view.
    Current,
    /// The pages typed: `1-3, 5`.
    Pages,
}

/// What the print service is handed for File › Print's Print button.
pub struct PrintJob {
    pub printer: String,
    pub copies: u32,
    pub title: String,
    pub pdf: Vec<u8>,
    /// `media`: the paper's name for the print service.
    pub media: &'static str,
    /// `sides`.
    pub sides: &'static str,
    pub color: bool,
}

/// What the host is asked: the print dialog, or the pages printed as that dialog said.
pub enum Request {
    /// Show the system's print dialog for a document called `title`.
    Prepare { title: String },
    /// Print `pdf` with what the dialog that answered `token` was told.
    Print { token: u32, title: String, pdf: Vec<u8> },
}

/// The paper and the printer's edges, as the print dialog was left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Setup {
    /// The dialog's answer, handed back with the pages.
    pub token: u32,
    /// The paper as it lies when printed (landscape: wider than tall), in millimetres.
    pub paper_mm: [f32; 2],
    /// How near each edge the printer prints, as the paper lies: top, right, bottom, left, in millimetres.
    pub edges_mm: [f32; 4],
}

/// The host's answer to a [`Request`].
#[derive(Debug)]
pub enum Answer {
    /// The dialog's Print button was pressed: the pages are to be drawn for this.
    Ready(Setup),
    /// The pages were handed to the printer.
    Printed,
    /// The owner closed the dialog without printing.
    Cancelled,
    /// Nothing was printed, and why.
    Failed(String),
}

/// A print under way: its message and the host's answer still to come.
pub struct Pending {
    message: Id,
    title: String,
    answer: Receiver<Answer>,
}

/// `file.print` and File › Print's buttons from the window, the control channel or a test.
pub(crate) fn ui_command(app: &mut MailApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    match id {
        PRINT => Some(open(app, p)),
        SYSTEM_DIALOG => Some(system_dialog(app)),
        TO_PDF => Some(to_pdf(app, p)),
        SEND => Some(send_now(app)),
        _ => None,
    }
}

/// File › Print for the message: its page, with the printers the system knows.
fn open(app: &mut MailApp, p: &Value) -> Result<Value, String> {
    let id = target(app, p)?;
    let m = app.session.loaded_message(id).map_err(|e| e.to_string())?;
    let title = if m.subject.trim().is_empty() { tl!("Message").to_string() } else { m.subject.clone() };
    let (printers, default) = match &app.services.printers {
        Some(list) => list().unwrap_or_default(),
        None => (Vec::new(), None),
    };
    app.print_page = Some(PrintPage::new(id, title, printers, default));
    app.run("ui.backstage", json!({"value": true, "page": "print"}))?;
    Ok(json!({"page": "print"}))
}

/// The page under way, drawn for the settings in force when they changed.
fn ready(app: &mut MailApp) -> Result<(), String> {
    let mut page = app.print_page.take().ok_or_else(|| tl!("Open File › Print first.").to_string())?;
    let drawn = page.draw(app);
    app.print_page = Some(page);
    drawn
}

/// The pages chosen, as a PDF for the settings in force.
fn chosen_pdf(app: &mut MailApp) -> Result<(Vec<u8>, String), String> {
    ready(app)?;
    let page = app.print_page.as_ref().ok_or_else(|| tl!("Open File › Print first.").to_string())?;
    let chosen = page.chosen()?;
    let mono = app.ui.print.color == ColorMode::Mono;
    let pages: Vec<&ColorImage> = chosen.iter().filter_map(|i| page.pages.get(*i)).collect();
    if pages.is_empty() {
        return Err(tl!("No page is chosen.").to_string());
    }
    let sheet = Sheet::from_settings(&app.ui.print);
    Ok((pdf::document(&pages, DPI, &page.title, &sheet, mono), page.title.clone()))
}

/// File › Print's Print button: the pages chosen to the printer chosen.
fn send_now(app: &mut MailApp) -> Result<Value, String> {
    let (pdf, title) = chosen_pdf(app)?;
    let page = app.print_page.as_ref().ok_or_else(|| tl!("Open File › Print first.").to_string())?;
    let printer = page.printers.get(page.printer).cloned().ok_or_else(|| tl!("No printer was found.").to_string())?;
    let copies = page.copies.clamp(1, 99);
    let settings = app.ui.print;
    let host = app.services.print_job.as_ref().ok_or_else(|| tl!("Printing isn't available here.").to_string())?;
    host(PrintJob {
        printer: printer.clone(),
        copies,
        title,
        pdf,
        media: settings.paper.media(),
        sides: settings.sides.ipp(),
        color: settings.color == ColorMode::Color,
    })?;
    let said = crate::i18n::fmt(tl!("Sent to {printer}"), &[("printer", &printer)]);
    app.status(said.clone());
    app.run("ui.backstage", json!({"value": false}))?;
    Ok(json!({"printer": printer, "copies": copies, "said": said}))
}

/// Print to PDF: the pages chosen, saved where the owner says (`path`; asked for first by the
/// window), or downloaded in the browser.
fn to_pdf(app: &mut MailApp, p: &Value) -> Result<Value, String> {
    let (pdf, title) = chosen_pdf(app)?;
    let name = mailcraft_engine::opening::export_name(&title, "pdf");
    if let Some(download) = &app.services.download {
        download(&name, &pdf)?;
        return Ok(json!({"downloaded": name}));
    }
    let path = p.get("path").and_then(Value::as_str).ok_or_else(|| "`path` is where the PDF goes".to_string())?;
    std::fs::write(path, &pdf).map_err(|e| e.to_string())?;
    app.status(crate::i18n::fmt(tl!("Saved {name}"), &[("name", &name)]));
    Ok(json!({"path": path, "bytes": pdf.len()}))
}

/// The name Print to PDF suggests.
pub(crate) fn pdf_name(app: &MailApp) -> Option<String> {
    app.print_page.as_ref().map(|p| mailcraft_engine::opening::export_name(&p.title, "pdf"))
}

fn target(app: &MailApp, p: &Value) -> Result<Id, String> {
    // Read as the engine reads it: named wrongly, it is refused, never taken for the selection.
    let id = mailcraft_engine::p::message_strict(p)
        .map_err(|e| e.to_string())?
        .or(app.session.sel.focus())
        .ok_or_else(|| tl!("Select a message first").to_string())?;
    if app.session.mailbox.message(id).is_none() {
        return Err(tl!("The message isn't there any more").to_string());
    }
    Ok(id)
}

/// "Print using the system dialog": the desktop's own print dialog for the message on File › Print.
fn system_dialog(app: &mut MailApp) -> Result<Value, String> {
    let id = app.print_page.as_ref().map(|p| p.message).ok_or_else(|| tl!("Open File › Print first.").to_string())?;
    // (One under way is let go of: its answer, if it ever comes, is no longer waited for, so a
    // print service that never answers can't keep the system dialog from being asked for again.)
    let Some(host) = &app.services.print else {
        return Err(tl!("Printing isn't available here.").to_string());
    };
    let m = app.session.loaded_message(id).map_err(|e| e.to_string())?;
    let title = if m.subject.trim().is_empty() { tl!("Message").to_string() } else { m.subject.clone() };
    let answer = host(Request::Prepare { title: title.clone() });
    app.printing = Some(Pending { message: id, title, answer });
    Ok(json!({"dialog": "system"}))
}

/// Every frame: the host's answer, when it has come.
pub(crate) fn poll(app: &mut MailApp, ctx: &egui::Context) {
    let Some(pending) = &app.printing else { return };
    let answer = match pending.answer.try_recv() {
        Ok(answer) => answer,
        Err(TryRecvError::Empty) => {
            // The dialog is another program's: look again soon.
            ctx.request_repaint_after(std::time::Duration::from_millis(400));
            return;
        }
        Err(TryRecvError::Disconnected) => Answer::Failed(tl!("The print service stopped answering.").to_string()),
    };
    let Some(pending) = app.printing.take() else { return };
    match answer {
        Answer::Ready(setup) => {
            if let Err(e) = send(app, pending, setup) {
                app.status(crate::i18n::fmt(tl!("Nothing was printed: {why}"), &[("why", &e)]));
            }
        }
        Answer::Printed => {
            app.status(tl!("Sent to the printer"));
            let _ = app.run("ui.backstage", json!({"value": false}));
        }
        Answer::Cancelled => {}
        Answer::Failed(e) => app.status(crate::i18n::fmt(tl!("Nothing was printed: {why}"), &[("why", &e)])),
    }
}

/// The pages drawn for `setup` and handed to the host to print; its answer is waited for as the dialog's was.
fn send(app: &mut MailApp, pending: Pending, setup: Setup) -> Result<(), String> {
    let m = app.session.loaded_message(pending.message).map_err(|_| tl!("The message isn't there any more").to_string())?;
    let sheet = Sheet::of(&setup, app.ui.print.margins);
    let (drawn, cut) = drawn(app, &m, &sheet);
    if drawn.is_empty() {
        return Err(tl!("The message has nothing to print.").to_string());
    }
    if cut {
        app.status(crate::i18n::fmt(tl!("Only the first {count} pages of the message are printed."), &[("count", &drawn.len().to_string())]));
    }
    let drawn: Vec<&ColorImage> = drawn.iter().collect();
    let pdf = pdf::document(&drawn, DPI, &pending.title, &sheet, false);
    let host = app.services.print.as_ref().ok_or_else(|| tl!("Printing isn't available here.").to_string())?;
    let answer = host(Request::Print { token: setup.token, title: pending.title.clone(), pdf });
    app.printing = Some(Pending { answer, ..pending });
    Ok(())
}

/// A sheet of paper and where the message goes on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sheet {
    /// The paper as it lies, in inches.
    pub paper: [f32; 2],
    /// The margins: top, right, bottom, left, in inches.
    pub margins: [f32; 4],
}

impl Sheet {
    /// US Letter, portrait, half an inch all round: for tests and for a setup that says nothing.
    pub(crate) const LETTER: Sheet = Sheet { paper: [8.5, 11.0], margins: [0.5; 4] };

    /// The sheet File › Print's settings say.
    pub(crate) fn from_settings(settings: &Settings) -> Sheet {
        let [w, h] = settings.paper.inches();
        let paper = if settings.orientation == Orientation::Landscape { [h, w] } else { [w, h] };
        Sheet { paper, margins: [settings.margins.inches(); 4] }
    }

    /// The sheet the system's dialog chose, with the owner's margins (never inside the printer's
    /// own edge). Sizes out of reason are taken as US Letter.
    pub(crate) fn of(setup: &Setup, margins: Margins) -> Sheet {
        let [w, h] = setup.paper_mm;
        if !(PAPER_MM.contains(&w) && PAPER_MM.contains(&h)) {
            return Sheet::LETTER;
        }
        let side = |i: usize| -> f32 {
            let room = if i.is_multiple_of(2) { h } else { w } * MAX_EDGE;
            let edge = setup.edges_mm.get(i).copied().filter(|e| e.is_finite()).unwrap_or(0.0).clamp(0.0, room);
            (edge / MM_PER_INCH).max(margins.inches())
        };
        Sheet { paper: [w / MM_PER_INCH, h / MM_PER_INCH], margins: [side(0), side(1), side(2), side(3)] }
    }

    /// The room for the message, in egui points.
    fn room(&self) -> [f32; 2] {
        let [t, r, b, l] = self.margins;
        [((self.paper[0] - l - r) * POINTS_PER_INCH).max(72.0), ((self.paper[1] - t - b) * POINTS_PER_INCH).max(72.0)]
    }
}

/// Whether `place` is a page being drawn for printing.
pub(crate) fn is_page(place: Place) -> bool {
    place == Place::Window(PRINT_WINDOW)
}

fn ppp() -> f32 {
    DPI / POINTS_PER_INCH
}

/// The message drawn as the reading pane draws it, page by page, for `sheet`.
#[cfg(test)]
pub(crate) fn pages(app: &mut MailApp, m: &Arc<Message>, sheet: &Sheet) -> Vec<ColorImage> {
    drawn(app, m, sheet).0
}

/// [`pages`], and whether the message goes on past the last of them (more pages than are drawn
/// of one message: [`MAX_PAGES`], fewer on large paper).
pub(crate) fn drawn(app: &mut MailApp, m: &Arc<Message>, sheet: &Sheet) -> (Vec<ColorImage>, bool) {
    let ppp = ppp();
    let room = sheet.room();
    let page_ctx = egui::Context::default();
    // The window's own fonts (the owner's choice of face among them), when the window has drawn once.
    let fonts = app.ctx.as_ref().filter(|c| c.cumulative_pass_nr() > 0).map(|c| c.fonts(|f| f.definitions().clone()));
    page_ctx.set_fonts(fonts.unwrap_or_else(crate::theme::font_definitions));
    // Paper is white: the light palette (with the owner's accent).
    let choice = app.applied_theme.map(|(_, choice)| choice).unwrap_or_default();
    crate::theme::apply(&page_ctx, egui::ThemePreference::Light, &choice);
    // The pictures from the web the window holds: drawn here as there, none fetched.
    if let Some(main) = &app.ctx {
        let held = Pictures::of(main).lock().unwrap_or_else(|e| e.into_inner()).remote_ready();
        let here = Pictures::of(&page_ctx);
        let mut here = here.lock().unwrap_or_else(|e| e.into_inner());
        for (url, bytes) in held {
            here.set_remote(url, crate::reading::images::Remote::Ready(bytes), 0);
        }
    }
    let tall = room[1] * MAX_PAGES as f32;
    let mut textures = raster::Textures::default();
    let mut shapes: Vec<ClippedShape> = Vec::new();
    for pass in 0..MAX_PASSES {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(room[0], tall))),
            max_texture_side: Some(raster::MAX_SIDE),
            ..Default::default()
        };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
        let mut out = page_ctx.run_ui(input, |ui| {
            // Paper is white: no fill of the window's own is printed behind the message.
            egui::Frame::NONE.fill(Color32::WHITE).show(ui, |ui| crate::reading::show_message(app, ui, m, Place::Window(PRINT_WINDOW)));
        });
        textures.apply(&out.textures_delta);
        // Taken in: egui asks that what it hands out be marked as handled.
        out.textures_delta.clear();
        shapes = out.shapes;
        // Done once nothing asks to be drawn again at once (the layout is whole); a repaint
        // asked for later is a timer's, which a page that is never shown has no use for.
        let again = out.viewport_output.get(&egui::ViewportId::ROOT).is_some_and(|v| v.repaint_delay.is_zero());
        if pass >= 2 && !again {
            break;
        }
    }
    let (bottom, rows) = extent(&shapes);
    let primitives = page_ctx.tessellate(shapes, ppp);
    let size = [(room[0] * ppp).ceil() as usize, (room[1] * ppp).ceil() as usize];
    let most = (MAX_PIXELS / size[0].saturating_mul(size[1]).max(1)).clamp(1, MAX_PAGES);
    let mut out = Vec::new();
    let mut start = 0.0f32;
    while start < bottom && out.len() < most {
        let end = page_end(start, bottom, room[1], &rows);
        let mut page = raster::page(&primitives, &textures, ppp, start * ppp, size);
        // What is below the end of the page goes on the next one.
        let cut = (((end - start) * ppp).ceil().max(0.0) as usize).min(size[1]);
        for pixel in page.pixels.iter_mut().skip(cut.saturating_mul(size[0])) {
            *pixel = Color32::WHITE;
        }
        out.push(page);
        start = end;
    }
    (out, start < bottom)
}

/// How far down the drawing goes (its text and pictures), and where each line of text is, in points.
fn extent(shapes: &[ClippedShape]) -> (f32, Vec<(f32, f32)>) {
    let mut bottom = 0.0f32;
    let mut rows = Vec::new();
    fn walk(shape: &Shape, clip: Rect, bottom: &mut f32, rows: &mut Vec<(f32, f32)>) {
        match shape {
            Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, bottom, rows)),
            Shape::Text(text) => {
                for row in &text.galley.rows {
                    let r = row.rect().translate(text.pos.to_vec2()).intersect(clip);
                    if r.is_positive() {
                        rows.push((r.min.y, r.max.y));
                        *bottom = bottom.max(r.max.y);
                    }
                }
            }
            Shape::Rect(rect) if rect.brush.is_some() => {
                let r = rect.rect.intersect(clip);
                if r.is_positive() {
                    *bottom = bottom.max(r.max.y);
                }
            }
            Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => {
                let r = mesh.calc_bounds().intersect(clip);
                if r.is_positive() {
                    *bottom = bottom.max(r.max.y);
                }
            }
            _ => {}
        }
    }
    for s in shapes {
        walk(&s.shape, s.clip_rect, &mut bottom, &mut rows);
    }
    (bottom, rows)
}

/// Where a page `height` tall that starts at `start` ends: the lowest gap between lines that fits
/// on it, and not above half of it; the full page where no line meets its foot.
fn page_end(start: f32, bottom: f32, height: f32, rows: &[(f32, f32)]) -> f32 {
    let limit = start + height;
    if bottom <= limit {
        return bottom.max(start + 1.0);
    }
    let cuts = |y: f32| rows.iter().any(|(top, foot)| *top < y - 0.5 && y + 0.5 < *foot);
    if !cuts(limit) {
        return limit;
    }
    let floor = start + height * 0.5;
    rows.iter()
        .map(|(_, foot)| *foot)
        .filter(|y| *y > floor && *y <= limit && !cuts(*y))
        .fold(None, |best: Option<f32>, y| Some(best.map_or(y, |b| b.max(y))))
        .unwrap_or(limit)
}

/// File › Print as it stands: the message, its pages as last drawn, and what is chosen that is
/// not kept between runs (the printer, the pages, the copies).
pub struct PrintPage {
    message: Id,
    title: String,
    /// The settings and the sheet the pages were drawn for.
    drawn_for: Option<Sheet>,
    pages: Vec<ColorImage>,
    /// The pages' pictures for the preview, made when first shown (grey ones in black and white).
    thumbs: Vec<Option<(bool, egui::TextureHandle)>>,
    /// The page in view, from 0.
    shown: usize,
    printers: Vec<String>,
    printer: usize,
    range: Range,
    typed: String,
    copies: u32,
    said: Option<String>,
    /// The message goes on past the last page drawn.
    cut: bool,
}

impl PrintPage {
    pub(crate) fn new(message: Id, title: String, printers: Vec<String>, default: Option<String>) -> PrintPage {
        let printer = default.and_then(|d| printers.iter().position(|p| *p == d)).unwrap_or(0);
        PrintPage {
            message,
            title,
            drawn_for: None,
            pages: Vec::new(),
            thumbs: Vec::new(),
            shown: 0,
            printers,
            printer,
            range: Range::All,
            typed: String::new(),
            copies: 1,
            said: None,
            cut: false,
        }
    }

    /// The pages drawn again when the sheet changed since they were.
    fn draw(&mut self, app: &mut MailApp) -> Result<(), String> {
        let sheet = Sheet::from_settings(&app.ui.print);
        if self.drawn_for == Some(sheet) {
            return Ok(());
        }
        let m = app.session.loaded_message(self.message).map_err(|_| tl!("The message isn't there any more").to_string())?;
        let (pages, cut) = drawn(app, &m, &sheet);
        self.pages = pages;
        self.cut = cut;
        self.thumbs = vec![None; self.pages.len()];
        self.shown = self.shown.min(self.pages.len().saturating_sub(1));
        self.drawn_for = Some(sheet);
        Ok(())
    }

    /// The pages chosen, from 0, in order, each once.
    fn chosen(&self) -> Result<Vec<usize>, String> {
        let n = self.pages.len();
        match self.range {
            Range::All => Ok((0..n).collect()),
            Range::Current => Ok(vec![self.shown.min(n.saturating_sub(1))]),
            Range::Pages => page_list(&self.typed, n)
                .ok_or_else(|| crate::i18n::fmt(tl!("Pages are numbers from 1 to {count}, such as 1-3, 5."), &[("count", &n.to_string())])),
        }
    }

    /// The page's picture for the preview.
    fn thumb(&mut self, ctx: &egui::Context, i: usize, mono: bool) -> Option<egui::TextureHandle> {
        if let Some(Some((was, t))) = self.thumbs.get(i)
            && *was == mono
        {
            return Some(t.clone());
        }
        let page = self.pages.get(i)?;
        let small = shrink(page, 2);
        let small = if mono { gray(&small) } else { small };
        let texture = ctx.load_texture(format!("print-page-{i}"), small, egui::TextureOptions::LINEAR);
        if let Some(slot) = self.thumbs.get_mut(i) {
            *slot = Some((mono, texture.clone()));
        }
        Some(texture)
    }
}

/// `1-3, 5` as pages from 0 (in order, each once); `None` when it names none or one past `count`.
pub(crate) fn page_list(text: &str, count: usize) -> Option<Vec<usize>> {
    let mut out: Vec<usize> = Vec::new();
    for part in text.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once(['-', '–']) {
            Some((a, b)) => (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?),
            None => {
                let n = part.parse::<usize>().ok()?;
                (n, n)
            }
        };
        if a == 0 || b < a || b > count {
            return None;
        }
        for n in a..=b {
            if !out.contains(&(n - 1)) {
                out.push(n - 1);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The grey of a colour (Rec. 709).
pub(crate) fn luma(r: u8, g: u8, b: u8) -> u8 {
    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)).round().clamp(0.0, 255.0) as u8
}

/// `page` in greys.
fn gray(page: &ColorImage) -> ColorImage {
    let pixels = page
        .pixels
        .iter()
        .map(|p| {
            let y = luma(p.r(), p.g(), p.b());
            Color32::from_rgba_premultiplied(y, y, y, p.a())
        })
        .collect();
    ColorImage::new(page.size, pixels)
}

/// `page` made `factor` times smaller each way, each pixel the average of those it stands for.
fn shrink(page: &ColorImage, factor: usize) -> ColorImage {
    let factor = factor.max(1);
    let [w, h] = page.size;
    let (sw, sh) = ((w / factor).max(1), (h / factor).max(1));
    let mut pixels = Vec::with_capacity(sw * sh);
    for y in 0..sh {
        for x in 0..sw {
            let mut sum = [0u32; 4];
            let mut count = 0u32;
            for dy in 0..factor {
                for dx in 0..factor {
                    if let Some(p) = page.pixels.get((y * factor + dy) * w + x * factor + dx) {
                        for (s, c) in sum.iter_mut().zip([p.r(), p.g(), p.b(), p.a()]) {
                            *s += u32::from(c);
                        }
                        count += 1;
                    }
                }
            }
            let avg = |s: u32| (s / count.max(1)) as u8;
            pixels.push(Color32::from_rgba_premultiplied(avg(sum[0]), avg(sum[1]), avg(sum[2]), avg(sum[3])));
        }
    }
    ColorImage::new([sw, sh], pixels)
}

/// The width of File › Print's column of settings.
const COLUMN: f32 = 340.0;

/// File › Print, in the File backstage: the settings on the left, the page in view on the right.
pub(crate) fn page(app: &mut MailApp, ui: &mut Ui, t: &Tokens) {
    // Always the message selected: File › Print opened from File's own list, or a selection
    // changed since, starts again for it.
    let focus = app.session.sel.focus();
    if focus.is_some() && app.print_page.as_ref().map(|p| p.message) != focus {
        app.print_page = None;
        let _ = open(app, &json!({}));
    }
    let Some(mut page) = app.print_page.take() else {
        ui.label(egui::RichText::new(tl!("Print")).font(crate::theme::semibold(22.0)).color(t.text));
        ui.label(egui::RichText::new(tl!("Select a message, then choose Print.")).color(t.text_dim));
        return;
    };
    if let Err(e) = page.draw(app) {
        page.said = Some(e);
    }
    let before = app.ui.print;
    let mut action: Option<&'static str> = None;
    let full = ui.available_rect_before_wrap();
    let left = Rect::from_min_size(full.min, vec2(COLUMN, full.height()));
    let right = Rect::from_min_max(pos2(left.max.x + 28.0, full.min.y), full.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
        egui::ScrollArea::vertical().id_salt("print-settings").auto_shrink([false, false]).show(ui, |ui| {
            settings(app, ui, t, &mut page, &mut action);
        });
    });
    ui.painter().vline(left.max.x + 14.0, full.y_range(), egui::Stroke::new(1.0, t.border));
    ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| preview(app, ui, t, &mut page));
    ui.allocate_rect(full, Sense::hover());
    // A setting that changes the sheet draws the pages again on the next frame.
    if app.ui.print != before {
        ui.ctx().request_repaint();
    }
    app.print_page = Some(page);
    if let Some(id) = action {
        let result = app.run(id, json!({}));
        if let (Err(e), Some(page)) = (result, app.print_page.as_mut()) {
            page.said = Some(e);
        }
    }
}

/// A heading over a setting.
fn label(ui: &mut Ui, text: &str, t: &Tokens) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(text).font(crate::theme::semibold(13.0)).color(t.text));
}

/// A drop-down of a setting's values.
fn pick<T: Copy + PartialEq>(ui: &mut Ui, salt: &str, value: &mut T, all: &[T], name: impl Fn(T) -> String) {
    egui::ComboBox::from_id_salt(salt).width(COLUMN - 16.0).selected_text(name(*value)).show_ui(ui, |ui| {
        for v in all {
            ui.selectable_value(value, *v, name(*v));
        }
    });
}

fn settings(app: &mut MailApp, ui: &mut Ui, t: &Tokens, page: &mut PrintPage, action: &mut Option<&'static str>) {
    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
    ui.label(egui::RichText::new(tl!("Print")).font(crate::theme::semibold(22.0)).color(t.text));
    label(ui, tl!("Printer"), t);
    if page.printers.is_empty() {
        ui.label(egui::RichText::new(tl!("No printer was found.")).color(t.text_dim));
    } else {
        let names = page.printers.clone();
        let mut i = page.printer;
        egui::ComboBox::from_id_salt("print-printer").width(COLUMN - 16.0).selected_text(names.get(i).cloned().unwrap_or_default()).show_ui(
            ui,
            |ui| {
                for (n, name) in names.iter().enumerate() {
                    ui.selectable_value(&mut i, n, name);
                }
            },
        );
        page.printer = i;
    }
    let s = &mut app.ui.print;
    label(ui, tl!("Color printing"), t);
    pick(ui, "print-color", &mut s.color, ColorMode::ALL, |v| tl!(v.label()).to_string());
    label(ui, tl!("Print range"), t);
    let ranges = [(Range::All, tl!("All pages")), (Range::Current, tl!("Current page")), (Range::Pages, tl!("Pages"))];
    let name = |r: Range| ranges.iter().find(|(v, _)| *v == r).map(|(_, n)| n.to_string()).unwrap_or_default();
    pick(ui, "print-range", &mut page.range, &[Range::All, Range::Current, Range::Pages], name);
    ui.horizontal(|ui| {
        ui.label(tl!("Pages:"));
        let edit = egui::TextEdit::singleline(&mut page.typed).hint_text("1-3, 5").desired_width(COLUMN - 70.0);
        if ui.add(edit).changed() && !page.typed.trim().is_empty() {
            page.range = Range::Pages;
        }
    });
    ui.horizontal(|ui| {
        ui.label(tl!("Copies:"));
        ui.add(egui::DragValue::new(&mut page.copies).range(1..=99));
    });
    label(ui, tl!("Print sides"), t);
    pick(ui, "print-sides", &mut s.sides, Sides::ALL, |v| tl!(v.label()).to_string());
    label(ui, tl!("Page size"), t);
    pick(ui, "print-paper", &mut s.paper, Paper::ALL, |v| tl!(v.label()).to_string());
    label(ui, tl!("Page orientation"), t);
    pick(ui, "print-orientation", &mut s.orientation, Orientation::ALL, |v| tl!(v.label()).to_string());
    label(ui, tl!("Margins"), t);
    pick(ui, "print-margins", &mut s.margins, Margins::ALL, |v| tl!(v.label()).to_string());
    ui.add_space(14.0);
    if app.services.print.is_some() && ui.link(tl!("Print using the system dialog")).clicked() {
        *action = Some(SYSTEM_DIALOG);
    }
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        if primary_button(ui, tl!("Print"), !page.printers.is_empty() && !page.pages.is_empty()).clicked() {
            *action = Some(SEND);
        }
        if ui.add_enabled(!page.pages.is_empty(), egui::Button::new(tl!("Print to PDF"))).clicked() {
            *action = Some(TO_PDF);
        }
    });
    if page.cut {
        ui.add_space(8.0);
        let note = crate::i18n::fmt(
            tl!("This message is longer than {count} pages: only the first {count} are printed."),
            &[("count", &page.pages.len().to_string())],
        );
        ui.label(egui::RichText::new(note).color(t.text_dim));
    }
    if let Some(said) = &page.said {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(said.as_str()).color(t.red));
    }
}

/// The page in view, as it will print, and the arrows to the others.
fn preview(app: &mut MailApp, ui: &mut Ui, t: &Tokens, page: &mut PrintPage) {
    let n = page.pages.len();
    let area = ui.available_rect_before_wrap();
    let bar = 40.0;
    let room = Rect::from_min_max(area.min, pos2(area.max.x, area.max.y - bar));
    if let (Some(sheet), Some(texture)) = (page.drawn_for, page.thumb(ui.ctx(), page.shown, app.ui.print.color == ColorMode::Mono)) {
        // The sheet, as large as fits, the page's drawing inside its margins.
        let scale = ((room.width() - 8.0) / sheet.paper[0]).min((room.height() - 8.0) / sheet.paper[1]).max(1.0);
        let paper = Rect::from_center_size(room.center(), vec2(sheet.paper[0] * scale, sheet.paper[1] * scale));
        ui.painter().rect_filled(paper, 0.0, Color32::WHITE);
        ui.painter().rect_stroke(paper, 0.0, egui::Stroke::new(1.0, t.border), egui::StrokeKind::Outside);
        let [top, right, bottom, left] = sheet.margins;
        let inside = Rect::from_min_max(paper.min + vec2(left * scale, top * scale), paper.max - vec2(right * scale, bottom * scale));
        ui.painter().image(texture.id(), inside, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        ui.painter().text(
            room.center(),
            egui::Align2::CENTER_CENTER,
            tl!("The message has nothing to print."),
            crate::theme::regular(13.0),
            t.text_dim,
        );
    }
    let nav = Rect::from_min_max(pos2(area.min.x, area.max.y - bar), area.max);
    ui.scope_builder(egui::UiBuilder::new().max_rect(nav).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        if crate::widgets::icon_button(ui, "previous", tl!("Previous page"), 16.0, page.shown > 0).clicked() {
            page.shown = page.shown.saturating_sub(1);
        }
        if crate::widgets::icon_button(ui, "next", tl!("Next page"), 16.0, page.shown + 1 < n).clicked() {
            page.shown = (page.shown + 1).min(n.saturating_sub(1));
        }
        ui.label(crate::i18n::fmt(tl!("Page {n} of {count}"), &[("n", &(page.shown + 1).min(n).to_string()), ("count", &n.to_string())]));
    });
}

#[cfg(test)]
#[path = "print_tests.rs"]
mod tests;
