// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! File › Print's host on Linux and the BSDs.
//!
//! **Print** (File › Print's own button): the system's printers (CUPS `lpstat`), and the PDF
//! handed to its print service (`lp`) with the paper, sides and colour chosen. Both are started
//! as programs, never through a shell; the printer is one `lpstat` named (never a name that could
//! be read as an option); the PDF goes on `lp`'s standard input (`-`, with no `--` before it,
//! after which `lp` could take `-` for a file of that name), so no file of the message's is left.
//!
//! **Print using the system dialog**: the XDG desktop portal's print dialog
//! (`org.freedesktop.portal.Print`, GTK's on most desktops), over the session's D-Bus.
//!
//! `PreparePrint` shows the dialog: printer, copies, pages, one or two sides, portrait or
//! landscape, paper. Its answer says the paper and the printer's edges, which the window draws the
//! pages for; `Print` then hands the PDF to the printer the dialog chose, with the dialog's
//! settings. Nothing is printed unless the owner pressed the dialog's Print button.
//!
//! Each request runs on a thread of its own (the dialog waits for the owner) and answers on a
//! channel. The PDF goes to the portal as an open file that has no name any more: it is written
//! to a file only the owner can read, opened, and the name removed before it is handed over.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

use std::process::{Command, Stdio};

use mailcraft_ui_egui::print::{Answer, PrintJob, Request, Setup};
use zbus::zvariant::{OwnedValue, Value};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PORTAL: &str = "/org/freedesktop/portal/desktop";
const PRINT: &str = "org.freedesktop.portal.Print";
const REQUEST: &str = "org.freedesktop.portal.Request";
/// The most bytes of a title handed to the print service (IPP's `job-name` holds 255).
const MAX_TITLE: usize = 255;
/// How long `lpstat` is waited for: a print service that doesn't answer never holds the window.
const WAIT: std::time::Duration = std::time::Duration::from_secs(4);

/// Requests numbered for their portal handles.
static NEXT: AtomicU32 = AtomicU32::new(1);

/// Runs `request` on a thread of its own; its answer comes on the receiver.
pub fn service(request: Request) -> Receiver<Answer> {
    let (tx, rx) = channel();
    let started = std::thread::Builder::new().name("print".into()).spawn({
        let tx = tx.clone();
        move || {
            let answer = match request {
                Request::Prepare { title } => prepare(&title),
                Request::Print { token, title, pdf } => print(token, &title, &pdf),
            }
            .unwrap_or_else(Answer::Failed);
            let _ = tx.send(answer);
        }
    });
    if let Err(e) = started {
        let _ = tx.send(Answer::Failed(format!("the print service couldn't be started: {e}")));
    }
    rx
}

/// The title as the print service is given it: no control or format characters (nothing that
/// turns text round), cut to [`MAX_TITLE`] bytes between characters.
fn clean(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars().filter(|c| !c.is_control() && !mailcraft_names::is_format(*c)) {
        if out.len() + c.len_utf8() > MAX_TITLE {
            break;
        }
        out.push(c);
    }
    if out.trim().is_empty() { "Message".into() } else { out }
}

/// `command`'s output, once it has finished, or why not (`Err(None)`: it didn't finish within
/// `wait` and was stopped).
fn run(mut command: Command, input: Option<&[u8]>, wait: std::time::Duration) -> Result<std::process::Output, Option<String>> {
    let mut child = command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Some(format!("the print service couldn't be started: {e}")))?;
    // Written from a thread of its own, so a program that stops reading can't hold this one.
    let writer = match (input, child.stdin.take()) {
        (Some(bytes), Some(mut stdin)) => {
            let bytes = bytes.to_vec();
            Some(std::thread::spawn(move || stdin.write_all(&bytes)))
        }
        _ => None,
    };
    let deadline = std::time::Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(None);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Some(format!("the print service didn't answer: {e}")));
            }
        }
    }
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    child.wait_with_output().map_err(|e| Some(format!("the print service didn't answer: {e}")))
}

/// Why `lpstat` gave nothing.
fn said(e: Option<String>) -> String {
    e.unwrap_or_else(|| "the print service didn't answer in time".into())
}

/// Calls `method` with `body` on the portal and waits for its Response: the code (0 done,
/// 1 cancelled, 2 failed) and what it brought.
fn ask<B>(method: &str, body: &B, handle: &str) -> Result<(u32, HashMap<String, OwnedValue>), String>
where
    B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
{
    let failed = |e: zbus::Error| format!("the print dialog couldn't be asked for: {e}");
    let bus = zbus::blocking::Connection::session().map_err(failed)?;
    let sender = bus.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).ok_or_else(|| "no name on the session bus".to_string())?;
    let path = format!("{PORTAL}/request/{sender}/{handle}");
    // Listened for before asking, so the answer can't come first.
    let request: zbus::blocking::Proxy<'_> = zbus::blocking::proxy::Builder::new(&bus)
        .destination(DESTINATION)
        .and_then(|b| b.path(path.as_str()))
        .and_then(|b| b.interface(REQUEST))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
        .map_err(failed)?;
    let mut responses = request.receive_signal("Response").map_err(failed)?;
    let portal: zbus::blocking::Proxy<'_> = zbus::blocking::proxy::Builder::new(&bus)
        .destination(DESTINATION)
        .and_then(|b| b.path(PORTAL))
        .and_then(|b| b.interface(PRINT))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
        .map_err(failed)?;
    let _: zbus::zvariant::OwnedObjectPath = portal.call(method, body).map_err(failed)?;
    let message = responses.next().ok_or_else(|| "the print dialog didn't answer".to_string())?;
    message.body().deserialize::<(u32, HashMap<String, OwnedValue>)>().map_err(|e| format!("the print dialog's answer couldn't be read: {e}"))
}

fn handle() -> String {
    format!("mailcraft_print_{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Shows the print dialog; on its Print button, the paper and the printer's edges it said.
fn prepare(title: &str) -> Result<Answer, String> {
    let handle = handle();
    let empty: HashMap<&str, Value<'_>> = HashMap::new();
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(handle.as_str()));
    options.insert("modal", Value::from(true));
    let (code, results) = ask("PreparePrint", &("", clean(title), &empty, &empty, &options), &handle)?;
    match code {
        0 => {}
        1 => return Ok(Answer::Cancelled),
        _ => return Err("the print dialog closed without printing".into()),
    }
    let token =
        results.get("token").and_then(|v| u32::try_from(v).ok()).ok_or_else(|| "the print dialog gave no answer to print with".to_string())?;
    let setup =
        results.get("page-setup").and_then(|v| v.try_clone().ok()).and_then(|v| HashMap::<String, OwnedValue>::try_from(v).ok()).unwrap_or_default();
    let mm = |key: &str| setup.get(key).and_then(|v| f64::try_from(v).ok()).map(|v| v as f32);
    let landscape = setup.get("Orientation").and_then(|v| <&str>::try_from(v).ok()).is_some_and(|o| o.ends_with("landscape"));
    // The paper's size is given upright; its edges as the paper lies (GTK's page setup).
    let (w, h) = (mm("Width").unwrap_or(215.9), mm("Height").unwrap_or(279.4));
    let paper_mm = if landscape { [w.max(h), w.min(h)] } else { [w.min(h), w.max(h)] };
    let edges_mm = [mm("MarginTop"), mm("MarginRight"), mm("MarginBottom"), mm("MarginLeft")].map(|m| m.unwrap_or(0.0));
    Ok(Answer::Ready(Setup { token, paper_mm, edges_mm }))
}

/// Prints `pdf` with the settings of the dialog that answered `token`.
fn print(token: u32, title: &str, pdf: &[u8]) -> Result<Answer, String> {
    let file = unnamed(pdf)?;
    let handle = handle();
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(handle.as_str()));
    options.insert("token", Value::from(token));
    options.insert("modal", Value::from(true));
    let fd = zbus::zvariant::Fd::from(&file);
    let (code, _) = ask("Print", &("", clean(title), fd, &options), &handle)?;
    match code {
        0 => Ok(Answer::Printed),
        1 => Ok(Answer::Cancelled),
        _ => Err("the printer didn't take the pages".into()),
    }
}

/// `bytes` in a file only the owner can read, opened for reading, its name already removed.
fn unnamed(bytes: &[u8]) -> Result<std::fs::File, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("mailcraft-print-{}-{}.pdf", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let failed = |e: std::io::Error| format!("the pages couldn't be readied for the printer: {e}");
    let written = (|| -> std::io::Result<std::fs::File> {
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        std::fs::File::open(&path)
    })();
    let _ = std::fs::remove_file(&path);
    written.map_err(failed)
}

/// The printers CUPS knows, and its default one.
pub fn printers() -> Result<(Vec<String>, Option<String>), String> {
    let mut list = Command::new("lpstat");
    list.arg("-e");
    let listed = run(list, None, WAIT).map_err(|e| format!("the system's printers couldn't be listed: {}", said(e)))?;
    let names: Vec<String> = String::from_utf8_lossy(&listed.stdout).lines().map(str::trim).filter(|n| plain_name(n)).map(str::to_string).collect();
    let mut ask = Command::new("lpstat");
    ask.arg("-d");
    let default = run(ask, None, WAIT)
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).rsplit_once(": ").map(|(_, name)| name.trim().to_string()))
        .filter(|n| names.contains(n));
    Ok((names, default))
}

/// A printer's name as CUPS gives one: printable, no space, never starting like an option.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 127 && !name.starts_with('-') && name.chars().all(|c| c.is_ascii_graphic() && c != '/' && c != '#')
}

/// Hands `job` to the print service.
pub fn print_job(job: PrintJob) -> Result<(), String> {
    if !plain_name(&job.printer) {
        return Err("that printer can't be used".into());
    }
    let copies = job.copies.clamp(1, 99).to_string();
    let media = format!("media={}", job.media);
    let sides = format!("sides={}", job.sides);
    let color = format!("print-color-mode={}", if job.color { "color" } else { "monochrome" });
    let mut lp = Command::new("lp");
    lp.args(["-d", &job.printer, "-n", &copies, "-t", &clean(&job.title), "-o", &media, "-o", &sides, "-o", &color, "-"]);
    // Long enough for a large PDF to reach a slow print service: 10 s, and a second a megabyte.
    let wait = std::time::Duration::from_secs(10 + (job.pdf.len() / 1_000_000) as u64).min(std::time::Duration::from_secs(120));
    let out = run(lp, Some(&job.pdf), wait).map_err(|e| {
        e.unwrap_or_else(|| {
            "the print service took too long and was stopped: the pages may have been sent, so look at the printer's queue before printing again"
                .into()
        })
    })?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect::<String>();
    Err(if said.is_empty() { "the print service refused the pages".into() } else { said })
}
