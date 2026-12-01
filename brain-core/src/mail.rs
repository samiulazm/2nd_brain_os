//! Email in, by file: turn a saved message (`.eml`) or a mailbox export
//! (`.mbox`) into notes in the inbox.
//!
//! No account, no sign-in and no server: the user saves or exports mail
//! from their own mail program and hands the file to the app. Each message
//! becomes a plain note under `inbox/mail/` that says who sent it, so the
//! same agents that read every other inbox note can read it.
//!
//! Only what is needed to read ordinary mail is understood: headers (with
//! encoded words), plain and HTML bodies, multipart messages, base64 and
//! quoted-printable. Attachments are named, never opened.

use std::path::Path;

use serde::Serialize;

use crate::brief::plain_date;
use crate::memory::{self, fm_str, parse_date};
use crate::vault as workspace;

/// Where imported mail lands.
pub const MAIL_DIR: &str = "inbox/mail";
/// One import takes at most this many messages, the newest first.
pub const MAX_PER_IMPORT: usize = 200;
/// A message body is kept up to this many characters.
pub const MAX_BODY_CHARS: usize = 20_000;
const MAX_HEADER_CHARS: usize = 200;
const MAX_DEPTH: usize = 6;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mail {
    /// As written: `Anna Lindqvist <anna@example.com>`.
    pub from: String,
    /// The sender's name without the address, or the address if no name.
    pub from_name: String,
    pub to: String,
    pub subject: String,
    /// The day it was sent, days since the epoch, if the date could be read.
    pub day: Option<i64>,
    pub message_id: String,
    pub body: String,
    /// File names of attachments. They are not opened.
    pub attachments: Vec<String>,
}

// ---------------------------------------------------------------------------
// Decoding
// ---------------------------------------------------------------------------

fn base64(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u8);
    for &b in input {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Quoted-printable. `header` is the variant used in encoded words, where
/// an underscore stands for a space.
fn quoted_printable(input: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        match input[i] {
            b'=' => {
                if let (Some(a), Some(b)) = (input.get(i + 1).and_then(|c| hex(*c)), input.get(i + 2).and_then(|c| hex(*c))) {
                    out.push(a * 16 + b);
                    i += 3;
                } else if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
                    i += 3; // soft line break
                } else if input.get(i + 1) == Some(&b'\n') {
                    i += 2;
                } else {
                    out.push(b'=');
                    i += 1;
                }
            }
            b'_' if header => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Bytes in a named character set as text. UTF-8 and the Western single-byte
/// sets are read exactly; anything else is read as UTF-8 as far as it goes.
fn text_in(bytes: &[u8], charset: &str) -> String {
    let c = charset.trim().trim_matches('"').to_lowercase();
    if matches!(c.as_str(), "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" | "iso-8859-15") {
        bytes.iter().map(|&b| b as char).collect()
    } else {
        String::from_utf8_lossy(bytes).to_string()
    }
}

/// Decode `=?charset?B?...?=` and `=?charset?Q?...?=` in a header value.
fn decode_words(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    let mut last_was_word = false;
    while let Some(start) = rest.find("=?") {
        let between = &rest[..start];
        let after = &rest[start + 2..];
        let mut parts = after.splitn(3, '?');
        let (Some(charset), Some(enc), Some(tail)) = (parts.next(), parts.next(), parts.next()) else {
            break;
        };
        let Some(end) = tail.find("?=") else { break };
        // White space between two encoded words is not part of the text.
        if !(last_was_word && between.trim().is_empty()) {
            out.push_str(between);
        }
        let data = tail[..end].as_bytes();
        let bytes = match enc {
            "B" | "b" => base64(data),
            "Q" | "q" => quoted_printable(data, true),
            _ => data.to_vec(),
        };
        out.push_str(&text_in(&bytes, charset));
        rest = &tail[end + 2..];
        last_was_word = true;
    }
    out.push_str(rest);
    out
}

/// A header value made safe to show on one line.
fn one_line(value: &str) -> String {
    let decoded = decode_words(value);
    let clean: String = decoded.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let joined = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > MAX_HEADER_CHARS {
        joined.chars().take(MAX_HEADER_CHARS - 1).collect::<String>() + "…"
    } else {
        joined
    }
}

// ---------------------------------------------------------------------------
// Structure
// ---------------------------------------------------------------------------

/// Headers (lower-case names, unfolded values) and the body that follows.
fn split_message(raw: &[u8]) -> (Vec<(String, String)>, &[u8]) {
    let mut end = raw.len();
    let mut body_at = raw.len();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            if raw.get(i + 1) == Some(&b'\n') {
                end = i;
                body_at = i + 2;
                break;
            }
            if raw.get(i + 1) == Some(&b'\r') && raw.get(i + 2) == Some(&b'\n') {
                end = i;
                body_at = i + 3;
                break;
            }
        }
        i += 1;
    }
    let head = String::from_utf8_lossy(&raw[..end]).replace("\r\n", "\n");
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.split('\n') {
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = headers.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_lowercase(), value.trim().to_string()));
        }
    }
    (headers, &raw[body_at.min(raw.len())..])
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// A parameter of a header value: `boundary` in `multipart/mixed; boundary="x"`.
fn param(value: &str, name: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k.trim().eq_ignore_ascii_case(name)).then(|| v.trim().trim_matches('"').to_string())
    })
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// The parts of a multipart body.
fn parts<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let marker = format!("--{boundary}").into_bytes();
    let mut out = Vec::new();
    let mut at = match find(body, &marker, 0) {
        Some(p) => p + marker.len(),
        None => return out,
    };
    loop {
        if body[at..].starts_with(b"--") {
            break; // the closing marker
        }
        // Skip to the end of the marker line.
        let start = find(body, b"\n", at).map(|p| p + 1).unwrap_or(body.len());
        let Some(next) = find(body, &marker, start) else {
            out.push(&body[start..]);
            break;
        };
        // The line break before a marker belongs to the marker.
        let mut stop = next;
        if stop > start && body[stop - 1] == b'\n' {
            stop -= 1;
        }
        if stop > start && body[stop - 1] == b'\r' {
            stop -= 1;
        }
        out.push(&body[start..stop]);
        at = next + marker.len();
    }
    out
}

/// HTML reduced to its text.
fn html_text(html: &str) -> String {
    // ASCII only, so every position in it is a position in `html` too.
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let tail = &lower[i..];
            // Whole elements whose content is not text.
            let skipped = ["<style", "<script", "<head"].iter().find_map(|open| {
                tail.starts_with(open).then(|| {
                    let close = format!("</{}>", &open[1..]);
                    tail.find(&close).map(|p| p + close.len()).unwrap_or(tail.len())
                })
            });
            if let Some(n) = skipped {
                i += n;
                continue;
            }
            let end = tail.find('>').map(|p| p + 1).unwrap_or(tail.len());
            let tag = &tail[..end];
            if ["<br", "</p", "</div", "</tr", "</li", "</h1", "</h2", "</h3", "</table", "</blockquote"]
                .iter()
                .any(|t| tag.starts_with(t))
            {
                out.push('\n');
            }
            i += end;
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    for (entity, text) in [("&nbsp;", " "), ("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&apos;", "'")] {
        out = out.replace(entity, text);
    }
    out
}

#[derive(Default)]
struct Found {
    plain: Option<String>,
    html: Option<String>,
    attachments: Vec<String>,
}

fn walk(headers: &[(String, String)], body: &[u8], depth: usize, found: &mut Found) {
    let ctype = header(headers, "content-type").unwrap_or("text/plain");
    let kind = ctype.split(';').next().unwrap_or("").trim().to_lowercase();
    if kind.starts_with("multipart/") {
        if depth >= MAX_DEPTH {
            return;
        }
        if let Some(boundary) = param(ctype, "boundary") {
            for part in parts(body, &boundary) {
                let (h, b) = split_message(part);
                walk(&h, b, depth + 1, found);
            }
        }
        return;
    }
    let disposition = header(headers, "content-disposition").unwrap_or("");
    let name = param(disposition, "filename").or_else(|| param(ctype, "name"));
    if disposition.trim().to_lowercase().starts_with("attachment") || (name.is_some() && !kind.starts_with("text/")) {
        found.attachments.push(one_line(&name.unwrap_or_else(|| "(unnamed)".into())));
        return;
    }
    if kind != "text/plain" && kind != "text/html" {
        return;
    }
    let encoding = header(headers, "content-transfer-encoding").unwrap_or("").trim().to_lowercase();
    let bytes = match encoding.as_str() {
        "base64" => base64(body),
        "quoted-printable" => quoted_printable(body, false),
        _ => body.to_vec(),
    };
    let text = text_in(&bytes, &param(ctype, "charset").unwrap_or_default());
    if kind == "text/plain" {
        found.plain.get_or_insert(text);
    } else {
        found.html.get_or_insert(text);
    }
}

/// The body as the note keeps it: the sender's own words. Earlier messages
/// quoted underneath are dropped, so a promise is not read twice.
fn tidy(body: &str) -> String {
    let unix = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = unix
        .split('\n')
        .map(str::trim_end)
        .filter(|line| !line.trim_start().starts_with('>'))
        .collect();
    // "On Tue, 1 Dec 2026, Anna wrote:" with nothing left under it.
    while let Some(last) = lines.last() {
        let t = last.trim();
        if t.is_empty() || (t.ends_with("wrote:") && t.len() < 200) || t.starts_with("-----Original Message") {
            lines.pop();
        } else {
            break;
        }
    }
    let mut out = String::new();
    let mut blank = 0;
    for line in lines {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim().to_string();
    if out.chars().count() > MAX_BODY_CHARS {
        out.chars().take(MAX_BODY_CHARS).collect::<String>() + "\n\n(The rest of this message was left out: it is very long.)"
    } else {
        out
    }
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// The day in `Tue, 1 Dec 2026 09:14:00 +0600`, as the sender wrote it.
fn mail_day(value: &str) -> Option<i64> {
    let words: Vec<&str> = value.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()).collect();
    for w in words.windows(3) {
        let (Ok(d), Some(m), Ok(y)) = (
            w[0].parse::<u32>(),
            MONTHS.iter().position(|m| w[1].to_lowercase().starts_with(m)),
            w[2].parse::<i64>(),
        ) else {
            continue;
        };
        let y = if y < 100 { y + 2000 } else { y };
        return parse_date(&format!("{y:04}-{:02}-{d:02}", m + 1));
    }
    None
}

/// Read one message. `None` when it has neither a sender nor a subject nor
/// any text: not a message.
pub fn parse(raw: &[u8]) -> Option<Mail> {
    let (headers, body) = split_message(raw);
    let mut found = Found::default();
    walk(&headers, body, 0, &mut found);
    let text = found.plain.filter(|p| !p.trim().is_empty()).or_else(|| found.html.map(|h| html_text(&h)));
    let from = one_line(header(&headers, "from").unwrap_or(""));
    let subject = one_line(header(&headers, "subject").unwrap_or(""));
    let body = tidy(&text.unwrap_or_default());
    if from.is_empty() && subject.is_empty() && body.is_empty() {
        return None;
    }
    let from_name = match from.split_once('<') {
        Some((name, _)) if !name.trim().trim_matches('"').trim().is_empty() => name.trim().trim_matches('"').trim().to_string(),
        Some((_, addr)) => addr.trim_end_matches('>').trim().to_string(),
        None => from.clone(),
    };
    Some(Mail {
        from_name,
        to: one_line(header(&headers, "to").unwrap_or("")),
        subject: if subject.is_empty() { "(no subject)".into() } else { subject },
        day: header(&headers, "date").and_then(mail_day),
        message_id: one_line(header(&headers, "message-id").unwrap_or("")),
        body,
        attachments: found.attachments,
        from,
    })
}

/// Is this line a mailbox separator (`From anna@example.com Mon Nov 30
/// 16:20:00 2026`) and not a sentence that happens to start with "From"?
/// A separator carries a time of day.
fn is_separator(line: &[u8]) -> bool {
    line.starts_with(b"From ")
        && line.windows(8).any(|w| {
            w[2] == b':' && w[5] == b':' && [0, 1, 3, 4, 6, 7].iter().all(|&i| w[i].is_ascii_digit())
        })
}

/// The messages in a mailbox export: each starts with a separator line.
/// A single saved message is returned as it is.
pub fn messages(raw: &[u8]) -> Vec<&[u8]> {
    let line_at = |start: usize| &raw[start..find(raw, b"\n", start).unwrap_or(raw.len())];
    if !is_separator(line_at(0)) {
        return vec![raw];
    }
    let mut starts = vec![0usize];
    let mut at = 0;
    while let Some(p) = find(raw, b"\nFrom ", at) {
        if is_separator(line_at(p + 1)) {
            starts.push(p + 1);
        }
        at = p + 1;
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| {
            let end = starts.get(i + 1).copied().unwrap_or(raw.len());
            // Drop the `From ...` separator line itself.
            let body_start = find(raw, b"\n", s).map(|p| p + 1).unwrap_or(end).min(end);
            &raw[body_start..end]
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Into the inbox
// ---------------------------------------------------------------------------

/// A stand-in id for a message that has none, so it is still imported once.
fn stable_id(mail: &Mail) -> String {
    if !mail.message_id.is_empty() {
        return mail.message_id.clone();
    }
    // FNV-1a over what identifies the message.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{}|{}|{:?}|{}", mail.from, mail.subject, mail.day, mail.body.len()).bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("no-id-{h:016x}")
}

/// The note a message becomes. The first line under the title says who
/// wrote it, in words: an agent reading the note must not take the
/// sender's "I" for the user.
pub fn note_for(mail: &Mail, today: i64) -> String {
    let day = mail.day.unwrap_or(today);
    let mut fm = format!(
        "---\ntitle: {}\ninbox: true\nsource: email\nfrom: {}\n",
        memory::yaml_str(&mail.subject),
        memory::yaml_str(&mail.from)
    );
    if !mail.to.is_empty() {
        fm.push_str(&format!("to: {}\n", memory::yaml_str(&mail.to)));
    }
    fm.push_str(&format!(
        "date: {}\nmessage_id: {}\ncreated: {}\n---\n\n",
        memory::format_date(day),
        memory::yaml_str(&stable_id(mail)),
        memory::format_date(today)
    ));
    let mut out = format!(
        "{fm}# {}\n\nThis is an email from {}, sent on {}. It was written by them, not by you.\n\n{}\n",
        mail.subject,
        if mail.from_name.is_empty() { "an unknown sender" } else { &mail.from_name },
        plain_date(day),
        mail.body
    );
    if !mail.attachments.is_empty() {
        out.push_str(&format!("\nAttachments (not imported): {}\n", mail.attachments.join(", ")));
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Imported {
    /// Notes written, vault-relative.
    pub added: Vec<String>,
    /// Messages that were already in the inbox.
    pub already_there: usize,
    /// Parts of the file that were not a message.
    pub unreadable: usize,
    /// Messages left out because the file had more than `MAX_PER_IMPORT`.
    pub left_out: usize,
}

/// Ids of the messages already imported.
fn known_ids(workspace: &Path) -> Vec<String> {
    let dir = workspace.join(MAIL_DIR);
    workspace::walk_markdown_files(&dir)
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .filter_map(|raw| {
            let (fm, _) = workspace::split_front_matter(&raw);
            let fm: serde_json::Value = serde_yaml::from_str(&fm?).ok()?;
            fm_str(&fm, "message_id")
        })
        .collect()
}

/// Import a saved message or a mailbox export into `inbox/mail/`. A
/// message that is already there is not written again. Nothing is ever
/// deleted or changed: not the file handed over, not an earlier note.
pub fn import(workspace: &Path, raw: &[u8], today: i64) -> Result<Imported, String> {
    let mut out = Imported::default();
    let mut mails: Vec<Mail> = Vec::new();
    for piece in messages(raw) {
        match parse(piece) {
            Some(m) => mails.push(m),
            None => out.unreadable += 1,
        }
    }
    // Newest first, so a large export gives its recent mail.
    mails.sort_by(|a, b| b.day.unwrap_or(0).cmp(&a.day.unwrap_or(0)));
    let mut known = known_ids(workspace);
    for mail in mails {
        let id = stable_id(&mail);
        if known.contains(&id) {
            out.already_there += 1;
            continue;
        }
        if out.added.len() >= MAX_PER_IMPORT {
            out.left_out += 1;
            continue;
        }
        let day = mail.day.unwrap_or(today);
        let slug = format!("{}-{}", memory::format_date(day), memory::slugify(&mail.subject));
        out.added.push(memory::write_new(workspace, MAIL_DIR, &slug, &note_for(&mail, today))?);
        known.push(id);
    }
    Ok(out)
}

impl Imported {
    /// Add another import's counts to this one.
    pub fn absorb(&mut self, other: Imported) {
        self.added.extend(other.added);
        self.already_there += other.already_there;
        self.unreadable += other.unreadable;
        self.left_out += other.left_out;
    }
}

/// A file the app will read as mail, by its name.
pub fn is_mail_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_lowercase().as_str(), "eml" | "mbox" | "mbx"))
}

/// A sweep reads at most this many saved messages.
const MAX_SWEEP_FILES: usize = 500;
/// A file larger than this is not read as mail.
pub const MAX_FILE_BYTES: u64 = 200 * 1024 * 1024;

/// Turn every saved message lying in the inbox folder into a note. This is
/// how mail arrives without the app being open on a dialog: save or drag
/// a message into `inbox/`, from any program. The saved file stays where
/// it is; a message that already has its note is skipped.
pub fn sweep(workspace: &Path, today: i64) -> Imported {
    let mut total = Imported::default();
    let guard = crate::privacy::Guard::new(workspace);
    let Ok(entries) = std::fs::read_dir(workspace) else {
        return total;
    };
    let mut seen = 0usize;
    for inbox in entries.flatten().map(|e| e.path()).filter(|p| {
        p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(memory::INBOX_DIR))
    }) {
        for entry in walkdir::WalkDir::new(&inbox).follow_links(false).into_iter().filter_map(|e| e.ok()) {
            let path = entry.path();
            if !entry.file_type().is_file() || !is_mail_file(path) {
                continue;
            }
            if path.parent().is_some_and(|dir| guard.folder_blocked(dir)) {
                continue;
            }
            seen += 1;
            if seen > MAX_SWEEP_FILES {
                total.left_out += 1;
                continue;
            }
            if entry.metadata().map(|m| m.len() > MAX_FILE_BYTES).unwrap_or(true) {
                total.unreadable += 1;
                continue;
            }
            match std::fs::read(path).map_err(|e| e.to_string()).and_then(|raw| import(workspace, &raw, today)) {
                Ok(one) => total.absorb(one),
                Err(_) => total.unreadable += 1,
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-mail-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn today() -> i64 {
        parse_date("2026-12-01").unwrap()
    }

    const PLAIN: &str = "From: Anna Lindqvist <anna@example.com>\r\nTo: me@example.com\r\nSubject: Contract and next steps\r\nDate: Mon, 30 Nov 2026 16:20:00 +0100\r\nMessage-ID: <abc123@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHi,\r\n\r\nI will send you the signed contract by Friday.\r\nCould you send me the invoice before then?\r\n\r\nAnna\r\n\r\nOn Sun, 29 Nov 2026, you wrote:\r\n> I'll get the draft to you tomorrow.\r\n> Thanks\r\n";

    #[test]
    fn a_plain_message_becomes_a_note_that_says_who_wrote_it() {
        let m = parse(PLAIN.as_bytes()).unwrap();
        assert_eq!(m.from_name, "Anna Lindqvist");
        assert_eq!(m.subject, "Contract and next steps");
        assert_eq!(m.day, parse_date("2026-11-30"));
        // The quoted earlier message, and the line that introduces it, are gone.
        assert_eq!(m.body, "Hi,\n\nI will send you the signed contract by Friday.\nCould you send me the invoice before then?\n\nAnna");

        let note = note_for(&m, today());
        for part in [
            "---\ntitle: \"Contract and next steps\"\ninbox: true\nsource: email\nfrom: \"Anna Lindqvist <anna@example.com>\"\nto: \"me@example.com\"\ndate: 2026-11-30\nmessage_id: \"<abc123@example.com>\"\ncreated: 2026-12-01\n---\n",
            "# Contract and next steps\n\nThis is an email from Anna Lindqvist, sent on Monday 30 Nov. It was written by them, not by you.\n\nHi,",
            "I will send you the signed contract by Friday.",
        ] {
            assert!(note.contains(part), "missing {part:?} in\n{note}");
        }
        assert!(!note.contains("I'll get the draft"), "{note}");
    }

    #[test]
    fn encoded_and_multipart_messages_are_read() {
        // An encoded subject and sender, an HTML-only body in quoted-printable.
        let html = "From: =?UTF-8?B?SsO8cmdlbiBNw7xsbGVy?= <j@example.com>\nSubject: =?utf-8?Q?Angebot_f=C3=BCr?=\n =?utf-8?Q?_Dezember?=\nDate: 1 Dec 2026 08:00:00 +0000\nContent-Type: text/html; charset=\"utf-8\"\nContent-Transfer-Encoding: quoted-printable\n\n<html><head><style>p{color:red}</style></head><body><p>Gr=C3=BC=C3=9Fe,</p><p>the offer is attached &amp; valid until Friday.<br>J=\n=C3=BCrgen</p><script>alert(1)</script></body></html>\n";
        let m = parse(html.as_bytes()).unwrap();
        assert_eq!(m.from_name, "Jürgen Müller");
        assert_eq!(m.subject, "Angebot für Dezember");
        assert_eq!(m.body, "Grüße,\nthe offer is attached & valid until Friday.\nJürgen");

        // Plain and HTML alternatives inside a mixed message with an attachment.
        let multi = "From: ben@example.com\nSubject: Report\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=\"OUT\"\n\npreamble\n--OUT\nContent-Type: multipart/alternative; boundary=IN\n\n--IN\nContent-Type: text/plain; charset=iso-8859-1\nContent-Transfer-Encoding: base64\n\nVGhlIHJlcG9ydCBpcyBkdWUgb24gdGhlIDEwdGgu\n--IN\nContent-Type: text/html\n\n<b>HTML version</b>\n--IN--\n--OUT\nContent-Type: application/pdf; name=\"report.pdf\"\nContent-Disposition: attachment; filename=\"report.pdf\"\nContent-Transfer-Encoding: base64\n\nJVBERi0xLjQK\n--OUT--\n";
        let m = parse(multi.as_bytes()).unwrap();
        assert_eq!(m.from_name, "ben@example.com");
        assert_eq!(m.body, "The report is due on the 10th.");
        assert_eq!(m.attachments, vec!["report.pdf"]);
        assert!(note_for(&m, today()).contains("Attachments (not imported): report.pdf"));

        assert!(parse(b"").is_none());
        assert!(parse(b"\n\n").is_none());
    }

    #[test]
    fn an_import_never_writes_a_message_twice() {
        let v = vault("import");
        let first = import(&v, PLAIN.as_bytes(), today()).unwrap();
        assert_eq!(first.added, vec!["inbox/mail/2026-11-30-contract-and-next-steps.md"]);
        let again = import(&v, PLAIN.as_bytes(), today()).unwrap();
        assert_eq!((again.added.len(), again.already_there), (0, 1));

        // A mailbox export: three messages, one of them the one above, one with no id.
        let mbox = format!(
            "From anna@example.com Mon Nov 30 16:20:00 2026\n{}\nFrom carla@example.com Tue Dec  1 09:00:00 2026\nFrom: Carla <carla@example.com>\nSubject: Venue\nDate: Tue, 1 Dec 2026 09:00:00 +0000\n\nThe venue is confirmed.\n\nFrom dana@example.com Sat Nov 28 10:00:00 2026\nFrom: Dana <dana@example.com>\nSubject: Invoice\nDate: Sat, 28 Nov 2026 10:00:00 +0000\nMessage-ID: <inv1@example.com>\n\nFrom my side the invoice is ready.\n",
            PLAIN.replace("\r\n", "\n")
        );
        let out = import(&v, mbox.as_bytes(), today()).unwrap();
        assert_eq!(out.already_there, 1);
        assert_eq!(out.added, vec!["inbox/mail/2026-12-01-venue.md", "inbox/mail/2026-11-28-invoice.md"]);
        // A body line that starts with "From " did not split the message.
        let invoice = std::fs::read_to_string(v.join("inbox/mail/2026-11-28-invoice.md")).unwrap();
        assert!(invoice.contains("From my side the invoice is ready."), "{invoice}");
        // The message without an id is still imported only once.
        let third = import(&v, mbox.as_bytes(), today()).unwrap();
        assert_eq!((third.added.len(), third.already_there), (0, 3));
        assert_eq!(std::fs::read_dir(v.join(MAIL_DIR)).unwrap().count(), 3);
    }

    #[test]
    fn a_message_saved_into_the_inbox_becomes_a_note() {
        let v = vault("sweep");
        std::fs::create_dir_all(v.join("inbox/from-phone")).unwrap();
        std::fs::create_dir_all(v.join("Health")).unwrap();
        std::fs::write(v.join("inbox/from-phone/contract.eml"), PLAIN).unwrap();
        std::fs::write(v.join("inbox/not-mail.txt"), "From: nobody\n\nNot looked at.\n").unwrap();
        // Outside the inbox nothing is picked up.
        std::fs::write(v.join("Health/result.eml"), PLAIN.replace("abc123", "other")).unwrap();

        let out = sweep(&v, today());
        assert_eq!(out.added, vec!["inbox/mail/2026-11-30-contract-and-next-steps.md"]);
        // The saved file is still there, and a second sweep adds nothing.
        assert!(v.join("inbox/from-phone/contract.eml").exists());
        let again = sweep(&v, today());
        assert_eq!((again.added.len(), again.already_there), (0, 1));

        // A folder the user keeps private is not read, even inside the inbox.
        std::fs::create_dir_all(v.join("inbox/private")).unwrap();
        std::fs::write(v.join("inbox/private/secret.eml"), PLAIN.replace("abc123", "secret")).unwrap();
        std::fs::create_dir_all(v.join(".solomd")).unwrap();
        std::fs::write(v.join(".solomd/privacy.json"), r#"{"exclude": ["inbox/private"]}"#).unwrap();
        assert_eq!(sweep(&v, today()).added.len(), 0);
        assert!(is_mail_file(Path::new("a/B.EML")) && is_mail_file(Path::new("all.mbox")) && !is_mail_file(Path::new("note.md")));
    }
}
