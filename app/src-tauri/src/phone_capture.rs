//! Phone capture: a small page the desktop app serves to a phone on the
//! same Wi-Fi, so a thought typed on the phone lands in the inbox.
//!
//! No account and no cloud. The user switches it on, the app shows a link
//! (and a code to scan), the phone opens it in its browser. What is typed
//! there is posted back to this computer and saved as an inbox note, where
//! the same agents read it as any other capture.
//!
//! What protects it:
//!   - it is off until the user switches it on, and off again when they
//!     switch it off;
//!   - the link carries a random key; without it every address answers
//!     "not found", and ten wrong tries lock the page for a minute;
//!   - a capture is plain text of limited size, written through the same
//!     code as every other capture, into the inbox and nowhere else;
//!   - the page loads nothing from anywhere else.
//!
//! What it does not do: encrypt. On the home network the text travels as
//! the phone sent it. The screen says so.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

use super::ai_keystore;
use super::capture_endpoint;

const CONFIG_FILE: &str = "phone-capture.json";
const DEFAULT_PORT: u16 = 7780;
/// One capture is at most this many bytes.
const MAX_BODY: usize = 64 * 1024;
/// Wrong keys allowed before the page locks.
const MAX_WRONG: u32 = 10;
const LOCK_FOR: Duration = Duration::from_secs(60);
/// Captures accepted per minute.
const MAX_PER_MINUTE: usize = 30;
/// Letters and digits that are not mistaken for one another when read aloud
/// or typed from a screen.
const KEY_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
const KEY_CHARS: usize = 16;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    key: String,
    #[serde(default)]
    port: u16,
    /// Serve this computer only. For trying the page before a phone is used.
    #[serde(default)]
    local_only: bool,
}

#[derive(Default)]
struct State {
    loaded: bool,
    saved: Saved,
    running: bool,
    /// Bumped on every change, so an old listener knows to stop.
    generation: u64,
    error: Option<String>,
    wrong: u32,
    locked_until: Option<Instant>,
    recent: Vec<Instant>,
}

static STATE: Lazy<Mutex<State>> = Lazy::new(|| Mutex::new(State::default()));

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

fn new_key() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..KEY_CHARS).map(|_| KEY_ALPHABET[rng.gen_range(0..KEY_ALPHABET.len())] as char).collect()
}

fn config_file() -> Option<PathBuf> {
    ai_keystore::config_dir().map(|d| d.join(CONFIG_FILE))
}

fn load_once() {
    let mut s = state();
    if s.loaded {
        return;
    }
    s.loaded = true;
    if let Some(saved) = config_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|raw| serde_json::from_str::<Saved>(&raw).ok())
    {
        s.saved = saved;
    }
    if s.saved.port == 0 {
        s.saved.port = DEFAULT_PORT;
    }
}

fn persist(saved: &Saved) {
    if let Some(file) = config_file() {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(saved) {
            let _ = std::fs::write(file, text);
        }
    }
}

/// This computer's address on the local network, found without sending
/// anything: ask the system which address it would use to reach outside.
fn lan_ip() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

/// What the screen shows.
#[derive(Debug, Clone, Serialize)]
pub struct PhoneCapture {
    pub enabled: bool,
    pub running: bool,
    /// The link to open on the phone. `None` while it is off, or when this
    /// computer has no address on a local network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub local_only: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn snapshot() -> PhoneCapture {
    let s = state();
    let host = if s.saved.local_only { Some("127.0.0.1".to_string()) } else { lan_ip() };
    PhoneCapture {
        enabled: s.saved.enabled,
        running: s.running,
        url: (s.saved.enabled && !s.saved.key.is_empty())
            .then(|| host.map(|h| format!("http://{h}:{}/p/{}", s.saved.port, s.saved.key)))
            .flatten(),
        local_only: s.saved.local_only,
        error: s.error.clone(),
    }
}

// ---------------------------------------------------------------------------
// The page and the request handling (no network in here, so it is tested)
// ---------------------------------------------------------------------------

const PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Prodigy Brain capture</title>
<style>
  body { margin: 0; padding: 18px; font: 16px/1.5 system-ui, sans-serif; background: #f6f5f1; color: #1c1b19; }
  h1 { font-size: 17px; margin: 0 0 4px; }
  p { margin: 0 0 12px; font-size: 13px; color: #6b6861; }
  textarea { width: 100%; box-sizing: border-box; min-height: 42vh; padding: 12px; font: inherit; border: 1px solid #cfccc4; border-radius: 10px; background: #fff; color: inherit; }
  button { margin-top: 12px; width: 100%; padding: 13px; font: inherit; font-weight: 600; border: 0; border-radius: 10px; background: #1c1b19; color: #fff; }
  button:disabled { opacity: .5; }
  #status { margin-top: 12px; min-height: 1.5em; font-size: 14px; }
  @media (prefers-color-scheme: dark) { body { background: #171614; color: #ecebe7; } textarea { background: #22211e; border-color: #3a3833; } button { background: #ecebe7; color: #171614; } p { color: #9c988f; } }
</style>
</head>
<body>
<h1>Capture</h1>
<p>Goes to the inbox on your computer. Nothing is sent anywhere else.</p>
<form id="f">
<textarea id="t" name="text" placeholder="A thought, a promise, something to follow up" autofocus></textarea>
<button id="b" type="submit">Save to inbox</button>
</form>
<div id="status" role="status"></div>
<script>
  const f = document.getElementById('f'), t = document.getElementById('t'), b = document.getElementById('b'), s = document.getElementById('status');
  f.addEventListener('submit', async (e) => {
    e.preventDefault();
    const text = t.value.trim();
    if (!text) return;
    b.disabled = true; s.textContent = 'Saving';
    try {
      const r = await fetch(location.pathname, { method: 'POST', headers: { 'Content-Type': 'text/plain; charset=utf-8' }, body: text });
      if (r.ok) { t.value = ''; s.textContent = 'Saved to your inbox.'; }
      else if (r.status === 503) s.textContent = 'No notes folder is open on your computer.';
      else if (r.status === 413) s.textContent = 'That is too long for one capture.';
      else if (r.status === 429) s.textContent = 'Too many at once. Try again in a minute.';
      else s.textContent = 'Not saved. Open the link from the app again.';
    } catch { s.textContent = 'Your computer could not be reached. Is the app open, on the same Wi-Fi?'; }
    b.disabled = false; t.focus();
  });
</script>
</body>
</html>
"#;

/// What to answer: status, content type, body.
#[derive(Debug, PartialEq)]
struct Reply(u16, &'static str, String);

fn not_found() -> Reply {
    Reply(404, "text/plain; charset=utf-8", "Not found.\n".into())
}

/// The text of a capture from a request body: plain text as the page sends
/// it, or the `text` field of a form or of JSON.
fn body_text(content_type: &str, body: &[u8]) -> String {
    let raw = String::from_utf8_lossy(body).to_string();
    let kind = content_type.to_ascii_lowercase();
    if kind.starts_with("application/json") {
        return serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
            .unwrap_or_default();
    }
    if kind.starts_with("application/x-www-form-urlencoded") {
        return raw
            .split('&')
            .find_map(|pair| pair.strip_prefix("text="))
            .map(|v| percent_decode(&v.replace('+', " ")))
            .unwrap_or_default();
    }
    raw
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// A title for the note: the first line, shortened.
fn title_of(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Capture from phone");
    let first = first.trim_start_matches('#').trim();
    if first.chars().count() > 60 {
        first.chars().take(59).collect::<String>() + "…"
    } else {
        first.to_string()
    }
}

/// Decide the answer to one request. `save` writes the capture and returns
/// whether a notes folder was open.
fn answer(
    method: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
    now: Instant,
    save: impl FnOnce(&str, &str) -> Result<(), String>,
) -> Reply {
    let mut s = state();
    if s.locked_until.is_some_and(|until| now < until) {
        return Reply(429, "text/plain; charset=utf-8", "Locked for a minute.\n".into());
    }
    let path = path.split('?').next().unwrap_or("");
    let key_ok = !s.saved.key.is_empty() && path.strip_prefix("/p/") == Some(s.saved.key.as_str());
    if !key_ok {
        // Only something that looks like a try at the key counts.
        if path.starts_with("/p/") {
            s.wrong += 1;
            if s.wrong >= MAX_WRONG {
                s.wrong = 0;
                s.locked_until = Some(now + LOCK_FOR);
            }
        }
        return not_found();
    }
    s.wrong = 0;
    match method {
        "GET" => Reply(200, "text/html; charset=utf-8", PAGE.to_string()),
        "POST" => {
            if body.len() > MAX_BODY {
                return Reply(413, "text/plain; charset=utf-8", "Too long.\n".into());
            }
            s.recent.retain(|at| now.duration_since(*at) < Duration::from_secs(60));
            if s.recent.len() >= MAX_PER_MINUTE {
                return Reply(429, "text/plain; charset=utf-8", "Too many at once.\n".into());
            }
            let text = body_text(content_type, body);
            let text = text.trim();
            if text.is_empty() {
                return Reply(400, "text/plain; charset=utf-8", "Nothing to save.\n".into());
            }
            s.recent.push(now);
            drop(s);
            match save(&title_of(text), text) {
                Ok(()) => Reply(200, "application/json", "{\"ok\":true}".into()),
                Err(e) if e == "no folder" => Reply(503, "text/plain; charset=utf-8", "No notes folder is open.\n".into()),
                Err(_) => Reply(500, "text/plain; charset=utf-8", "Not saved.\n".into()),
            }
        }
        _ => Reply(405, "text/plain; charset=utf-8", "Not allowed.\n".into()),
    }
}

/// Write a capture into the open folder's inbox, like any other capture.
fn save_capture(title: &str, text: &str) -> Result<(), String> {
    let (workspace, inbox) = capture_endpoint::current_target().ok_or("no folder")?;
    let tags = vec!["phone".to_string()];
    capture_endpoint::capture_write_inner(
        &workspace,
        &inbox,
        Some(title),
        text,
        None,
        Some(&tags),
        true,
        capture_endpoint::local_iso8601_now(),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// The listener
// ---------------------------------------------------------------------------

async fn respond(stream: &mut TcpStream, reply: Reply) {
    let reason = match reply.0 {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'self'\r\n\r\n",
        reply.0,
        reply.1,
        reply.2.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(reply.2.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn serve(generation: u64, bind: String, port: u16) -> Result<(), String> {
    let listener = TcpListener::bind((bind.as_str(), port))
        .await
        .map_err(|_| format!("Port {port} is in use by another program."))?;
    {
        let mut s = state();
        if s.generation != generation {
            return Ok(());
        }
        s.running = true;
        s.error = None;
    }
    loop {
        if state().generation != generation {
            break;
        }
        // Wake up regularly to notice being switched off.
        let accepted = tokio::time::timeout(Duration::from_millis(500), listener.accept()).await;
        let Ok(Ok((mut stream, _))) = accepted else { continue };
        tokio::spawn(async move {
            let request = tokio::time::timeout(Duration::from_secs(10), capture_endpoint::read_request(&mut stream)).await;
            let reply = match request {
                Ok(Ok(req)) => {
                    let content_type = req.headers.get("content-type").cloned().unwrap_or_default();
                    answer(&req.method, &req.path, &content_type, &req.body, Instant::now(), save_capture)
                }
                _ => Reply(400, "text/plain; charset=utf-8", "Bad request.\n".into()),
            };
            respond(&mut stream, reply).await;
        });
    }
    Ok(())
}

/// Start or stop the listener to match what is saved.
fn apply() {
    let (generation, enabled, bind, port) = {
        let mut s = state();
        s.generation += 1;
        s.running = false;
        s.error = None;
        if s.saved.enabled && s.saved.key.is_empty() {
            s.saved.key = new_key();
        }
        let bind = if s.saved.local_only { "127.0.0.1" } else { "0.0.0.0" };
        (s.generation, s.saved.enabled, bind.to_string(), s.saved.port)
    };
    if !enabled {
        return;
    }
    tauri::async_runtime::spawn(async move {
        if let Err(e) = serve(generation, bind, port).await {
            let mut s = state();
            if s.generation == generation {
                s.error = Some(e);
            }
        }
        let mut s = state();
        if s.generation == generation {
            s.running = false;
        }
    });
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// Whether phone capture is on, and the link for the phone. The first call
/// after the app starts also brings the page back up if it was left on.
#[tauri::command]
pub async fn phone_capture_state(app: AppHandle) -> Result<PhoneCapture, String> {
    ai_keystore::prime_config_dir(&app);
    let first = !state().loaded;
    load_once();
    if first && state().saved.enabled {
        apply();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Ok(snapshot())
}

/// Switch phone capture on or off. `local_only` serves this computer only,
/// for trying the page before a phone is involved.
#[tauri::command]
pub async fn phone_capture_set_enabled(app: AppHandle, enabled: bool, local_only: Option<bool>) -> Result<PhoneCapture, String> {
    ai_keystore::prime_config_dir(&app);
    load_once();
    let saved = {
        let mut s = state();
        s.saved.enabled = enabled;
        s.saved.local_only = local_only.unwrap_or(false);
        if enabled && s.saved.key.is_empty() {
            s.saved.key = new_key();
        }
        s.saved.clone()
    };
    persist(&saved);
    apply();
    // Give the listener a moment to come up (or to report the port is taken).
    tokio::time::sleep(Duration::from_millis(250)).await;
    Ok(snapshot())
}

/// A new link. The old one stops working at once.
#[tauri::command]
pub async fn phone_capture_new_link(app: AppHandle) -> Result<PhoneCapture, String> {
    ai_keystore::prime_config_dir(&app);
    load_once();
    let saved = {
        let mut s = state();
        s.saved.key = new_key();
        s.wrong = 0;
        s.locked_until = None;
        s.saved.clone()
    };
    persist(&saved);
    Ok(snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_link_reaches_the_page_and_the_inbox() {
        {
            let mut s = state();
            *s = State::default();
            s.loaded = true;
            s.saved = Saved { enabled: true, key: "goodkey234567abc".into(), port: DEFAULT_PORT, local_only: true };
        }
        let now = Instant::now();
        let saved = std::cell::RefCell::new(Vec::<(String, String)>::new());
        let save = |title: &str, text: &str| {
            saved.borrow_mut().push((title.to_string(), text.to_string()));
            Ok(())
        };
        let never = |_: &str, _: &str| -> Result<(), String> { panic!("must not be saved") };

        // The page, for the right link only.
        let page = answer("GET", "/p/goodkey234567abc", "", b"", now, never);
        assert_eq!((page.0, page.1), (200, "text/html; charset=utf-8"));
        assert!(page.2.contains("Save to inbox") && !page.2.contains("http://") && !page.2.contains("https://"), "the page loads nothing from elsewhere");
        for path in ["/", "/p/", "/p/wrong", "/capture", "/p/goodkey234567abc/extra"] {
            assert_eq!(answer("GET", path, "", b"", now, never), not_found(), "{path}");
        }

        // A capture, in the three shapes a phone might send.
        assert_eq!(answer("POST", "/p/goodkey234567abc", "text/plain; charset=utf-8", "  Call Jonas about the quote\nby Friday ".as_bytes(), now, save).0, 200);
        assert_eq!(answer("POST", "/p/goodkey234567abc?x=1", "application/x-www-form-urlencoded", b"text=Buy+milk+%26+bread", now, save).0, 200);
        assert_eq!(answer("POST", "/p/goodkey234567abc", "application/json", r#"{"text":"Idea: a café guide"}"#.as_bytes(), now, save).0, 200);
        assert_eq!(
            *saved.borrow(),
            vec![
                ("Call Jonas about the quote".to_string(), "Call Jonas about the quote\nby Friday".to_string()),
                ("Buy milk & bread".to_string(), "Buy milk & bread".to_string()),
                ("Idea: a café guide".to_string(), "Idea: a café guide".to_string()),
            ]
        );

        // Refused: empty, too long, the wrong method, no folder open.
        assert_eq!(answer("POST", "/p/goodkey234567abc", "text/plain", b"   ", now, never).0, 400);
        assert_eq!(answer("POST", "/p/goodkey234567abc", "text/plain", &vec![b'x'; MAX_BODY + 1], now, never).0, 413);
        assert_eq!(answer("DELETE", "/p/goodkey234567abc", "", b"", now, never).0, 405);
        assert_eq!(answer("POST", "/p/goodkey234567abc", "text/plain", b"x", now, |_, _| Err("no folder".into())).0, 503);
        // The same text with the wrong link saves nothing.
        assert_eq!(answer("POST", "/p/nope", "text/plain", b"x", now, never), not_found());

        // Ten wrong tries lock the page, even for the right link, for a minute.
        state().wrong = 0;
        for _ in 0..MAX_WRONG {
            assert_eq!(answer("GET", "/p/guess", "", b"", now, never).0, 404);
        }
        assert_eq!(answer("GET", "/p/goodkey234567abc", "", b"", now, never).0, 429);
        assert_eq!(answer("GET", "/p/goodkey234567abc", "", b"", now + LOCK_FOR + Duration::from_secs(1), never).0, 200);

        // No more than a handful a minute.
        state().recent = vec![now; MAX_PER_MINUTE];
        let later = now + LOCK_FOR + Duration::from_secs(2);
        state().recent = vec![later; MAX_PER_MINUTE];
        assert_eq!(answer("POST", "/p/goodkey234567abc", "text/plain", b"x", later, never).0, 429);

        // A new key is long, and made of characters that are easy to type.
        let key = new_key();
        assert_eq!(key.len(), KEY_CHARS);
        assert!(key.bytes().all(|b| KEY_ALPHABET.contains(&b)) && key != new_key());
        assert_eq!(title_of(&format!("# {}", "x".repeat(100))).chars().count(), 60);
        *state() = State::default();
    }
}
