// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! The pages to print as a PDF (ISO 32000-1): one sheet of the paper the print dialog chose each,
//! as it lies (landscape: wider than tall), the page's picture inside the margins at the
//! resolution it was drawn at. Nothing but the
//! pictures and a title goes in: no fonts, no scripts, no links.

use std::io::Write as _;

use egui::ColorImage;

use super::Sheet;

/// A PDF of `pages`, each drawn at `dpi` for `sheet`, with `title` as the document's title.
/// In black and white (`mono`), each page's colours are turned to greys as it is written.
pub(crate) fn document(pages: &[&ColorImage], dpi: f32, title: &str, sheet: &Sheet, mono: bool) -> Vec<u8> {
    // PDF points are 1/72 inch.
    let page = [sheet.paper[0] * 72.0, sheet.paper[1] * 72.0];
    let [top, right, bottom, left] = sheet.margins.map(|m| m * 72.0);
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    // Objects: 1 catalog, 2 page tree, 3 info, then three per page (page, contents, picture).
    let count = 3 + 3 * pages.len();
    let mut object = |out: &mut Vec<u8>, number: usize, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    object(&mut out, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 4 + 3 * i)).collect();
    object(&mut out, 2, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), pages.len()).as_bytes());
    object(&mut out, 3, format!("<< /Title {} /Producer (MailCraft) >>", text_string(title)).as_bytes());
    for (i, picture) in pages.iter().enumerate() {
        let (page_no, contents_no, picture_no) = (4 + 3 * i, 5 + 3 * i, 6 + 3 * i);
        let [w, h] = picture.size;
        // The picture's size on paper, shrunk if needed to fit inside the margins.
        let (mut pw, mut ph) = (w as f32 * 72.0 / dpi, h as f32 * 72.0 / dpi);
        let room = [(page[0] - left - right).max(1.0), (page[1] - top - bottom).max(1.0)];
        let shrink = (room[0] / pw).min(room[1] / ph).min(1.0);
        if shrink.is_finite() && shrink > 0.0 {
            (pw, ph) = (pw * shrink, ph * shrink);
        }
        let (x, y) = (left, page[1] - top - ph);
        object(
            &mut out,
            page_no,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /XObject << /P{i} {picture_no} 0 R >> >> /Contents {contents_no} 0 R >>",
                page[0], page[1]
            )
            .as_bytes(),
        );
        let draw = format!("q {pw:.3} 0 0 {ph:.3} {x:.3} {y:.3} cm /P{i} Do Q");
        object(&mut out, contents_no, format!("<< /Length {} >>\nstream\n{draw}\nendstream", draw.len()).as_bytes());
        let rgb = deflate(&rgb(picture, mono));
        let mut body = format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n", rgb.len()).into_bytes();
        body.extend_from_slice(&rgb);
        body.extend_from_slice(b"\nendstream");
        object(&mut out, picture_no, &body);
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", count + 1).as_bytes());
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref}\n%%EOF\n", count + 1).as_bytes());
    out
}

/// The page's colours over white (the page is opaque; any alpha left is laid on white).
fn rgb(page: &ColorImage, mono: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(page.pixels.len().saturating_mul(3));
    for p in &page.pixels {
        let keep = 255 - u16::from(p.a());
        let over = |c: u8| (u16::from(c) + keep).min(255) as u8;
        let (r, g, b) = (over(p.r()), over(p.g()), over(p.b()));
        if mono {
            let y = super::luma(r, g, b);
            out.extend_from_slice(&[y, y, y]);
        } else {
            out.extend_from_slice(&[r, g, b]);
        }
    }
    out
}

fn deflate(bytes: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing into memory doesn't fail; were it to, the page would be left blank, not the program.
    if z.write_all(bytes).is_err() {
        return Vec::new();
    }
    z.finish().unwrap_or_default()
}

/// A PDF text string: as UTF-16BE with its byte-order mark, every byte written in hex, so that no
/// character of the title can end the string or start anything.
fn text_string(text: &str) -> String {
    let mut hex = String::from("<FEFF");
    for unit in text.chars().take(200).collect::<String>().encode_utf16() {
        hex.push_str(&format!("{unit:04X}"));
    }
    hex.push('>');
    hex
}
