//! The user's calendar, read from a feed address they gave the app.
//!
//! The address is a secret (anyone who has it can read the calendar), so
//! it is kept where the model keys are kept, in the system keychain, and
//! never in the vault, in a log or in an error message. What the feed
//! returns is held in memory only and is gone when the app closes.
//!
//! Reading the text is `brain_core::calendar`; this file fetches it,
//! remembers it for a while and answers the app's screens.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use brain_core::calendar::{events_between, looks_like_calendar, Event};
use once_cell::sync::Lazy;
use serde::Serialize;

use super::ai_keystore;

/// The name the address is stored under in the keychain.
const KEY_NAME: &str = "calendar-feed";
/// A copy this fresh is used without asking again.
const FRESH: Duration = Duration::from_secs(30 * 60);
/// After a failed read, wait this long before trying again.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);
/// A copy older than this is not shown at all.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ADDRESS_CHARS: usize = 2000;

struct Held {
    text: String,
    fetched: Instant,
    /// Unix seconds, for the screen.
    fetched_at: i64,
}

#[derive(Default)]
struct State {
    copy: Option<Held>,
    last_try: Option<Instant>,
    last_error: Option<String>,
}

static STATE: Lazy<Mutex<State>> = Lazy::new(|| Mutex::new(State::default()));

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1") || host.ends_with(".localhost")
}

/// The address as it will be fetched, or why it cannot be used. `webcal:`
/// is the same thing as `https:`. Plain `http:` is only allowed for an
/// address on this machine.
pub fn normalise(address: &str) -> Result<String, String> {
    let a = address.trim();
    if a.is_empty() {
        return Err("Paste the address of your calendar feed.".into());
    }
    if a.chars().count() > MAX_ADDRESS_CHARS || a.chars().any(char::is_whitespace) {
        return Err("That does not look like one address.".into());
    }
    let a = match a.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("webcal") || scheme.eq_ignore_ascii_case("webcals") => {
            format!("https://{rest}")
        }
        _ => a.to_string(),
    };
    let url = reqwest::Url::parse(&a).map_err(|_| "That does not look like an address.".to_string())?;
    let host = url.host_str().unwrap_or("").to_lowercase();
    match url.scheme() {
        "https" if !host.is_empty() => Ok(url.to_string()),
        "http" if is_loopback(&host) => Ok(url.to_string()),
        "http" => Err("The address must start with https:// so the calendar is read over a protected connection.".into()),
        _ => Err("The address must start with https:// or webcal://.".into()),
    }
}

/// The site the feed is read from, for showing. Never the whole address.
fn host_of(address: &str) -> Option<String> {
    reqwest::Url::parse(address).ok()?.host_str().map(str::to_string)
}

fn stored_address() -> Option<String> {
    match ai_keystore::has_key(KEY_NAME) {
        Ok(true) => ai_keystore::read_key(KEY_NAME).ok().filter(|a| !a.trim().is_empty()),
        _ => None,
    }
}

/// Read the feed. Errors are worded for the user and never contain the
/// address.
async fn fetch(address: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .build()
        .map_err(|_| "The calendar could not be read.".to_string())?;
    let response = client
        .get(address)
        .header("Accept", "text/calendar, text/plain;q=0.8")
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "The calendar did not answer in time.".to_string()
            } else {
                "The calendar could not be reached.".to_string()
            }
        })?;
    if !response.status().is_success() {
        return Err(format!("The calendar answered with an error ({}).", response.status().as_u16()));
    }
    if response.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
        return Err("The calendar is too large to read.".into());
    }
    let bytes = response.bytes().await.map_err(|_| "The calendar could not be read.".to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("The calendar is too large to read.".into());
    }
    let text = String::from_utf8_lossy(&bytes).to_string();
    if !looks_like_calendar(&text) {
        return Err("That address did not return a calendar. Use the private iCal address of the calendar.".into());
    }
    Ok(text)
}

fn keep(text: String) {
    let mut s = state();
    s.copy = Some(Held { text, fetched: Instant::now(), fetched_at: chrono::Utc::now().timestamp() });
    s.last_error = None;
}

/// Read the feed again if the copy in memory is old. Quiet: a failure is
/// remembered for the status line and the old copy stays in use.
pub async fn refresh_if_stale() {
    let Some(address) = stored_address() else {
        let mut s = state();
        s.copy = None;
        s.last_error = None;
        return;
    };
    {
        let mut s = state();
        if s.copy.as_ref().is_some_and(|c| c.fetched.elapsed() < FRESH) {
            return;
        }
        if s.last_try.is_some_and(|t| t.elapsed() < RETRY_AFTER) && s.last_error.is_some() {
            return;
        }
        s.last_try = Some(Instant::now());
    }
    match fetch(&address).await {
        Ok(text) => keep(text),
        Err(e) => state().last_error = Some(e),
    }
}

fn utc_offset_minutes() -> i64 {
    (chrono::Local::now().offset().local_minus_utc() / 60) as i64
}

/// Today's and tomorrow's events from the copy in memory. Empty when no
/// calendar is connected or it has not been read lately.
pub fn events_for_brief(today: i64) -> Vec<Event> {
    let s = state();
    match &s.copy {
        Some(c) if c.fetched.elapsed() < KEEP => events_between(&c.text, today, today + 1, utc_offset_minutes()),
        _ => Vec::new(),
    }
}

/// What the app's screens show about the calendar.
#[derive(Debug, Clone, Serialize)]
pub struct CalendarStatus {
    pub connected: bool,
    /// The site the feed is read from. The address itself is never returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// When the feed was last read, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    /// Why the last read did not work, in plain words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub today: Vec<Event>,
    pub tomorrow: Vec<Event>,
}

fn status() -> CalendarStatus {
    let address = stored_address();
    let today = brain_core::memory::today_days();
    let events = if address.is_some() { events_for_brief(today) } else { Vec::new() };
    let s = state();
    CalendarStatus {
        connected: address.is_some(),
        host: address.as_deref().and_then(host_of),
        fetched_at: s.copy.as_ref().map(|c| c.fetched_at),
        error: s.last_error.clone(),
        today: events.iter().filter(|e| e.day == today).cloned().collect(),
        tomorrow: events.iter().filter(|e| e.day == today + 1).cloned().collect(),
    }
}

/// Whether a calendar is connected and what it has today and tomorrow.
#[tauri::command]
pub async fn calendar_status() -> Result<CalendarStatus, String> {
    refresh_if_stale().await;
    Ok(status())
}

/// Connect a calendar. The address is read once to check that it really
/// returns a calendar, and only then kept.
#[tauri::command]
pub async fn calendar_set_feed(address: String) -> Result<CalendarStatus, String> {
    let address = normalise(&address)?;
    let text = fetch(&address).await?;
    ai_keystore::set_key(KEY_NAME, &address).map_err(|_| "The address could not be saved on this device.".to_string())?;
    keep(text);
    Ok(status())
}

/// Disconnect the calendar: the address is deleted and so is the copy in
/// memory.
#[tauri::command]
pub async fn calendar_remove() -> Result<CalendarStatus, String> {
    ai_keystore::clear_key(KEY_NAME).map_err(|_| "The address could not be removed.".to_string())?;
    *state() = State::default();
    Ok(status())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_must_be_protected_unless_it_is_on_this_machine() {
        assert_eq!(normalise(" webcal://calendar.example.com/private/abc/basic.ics ").unwrap(), "https://calendar.example.com/private/abc/basic.ics");
        assert_eq!(normalise("https://calendar.example.com/a.ics").unwrap(), "https://calendar.example.com/a.ics");
        assert!(normalise("http://127.0.0.1:8123/test.ics").is_ok());
        assert!(normalise("http://localhost:8123/test.ics").is_ok());
        for bad in ["", "   ", "calendar", "http://calendar.example.com/a.ics", "ftp://example.com/a.ics", "file:///C:/a.ics", "https://a.example/x y.ics"] {
            let err = normalise(bad).unwrap_err();
            // The refusal never repeats what was typed: it may be a secret.
            assert!(bad.trim().is_empty() || !err.contains(bad.trim()), "{bad}: {err}");
        }
        assert_eq!(host_of("https://calendar.example.com/private/SECRET/basic.ics").as_deref(), Some("calendar.example.com"));
    }

    #[test]
    fn the_copy_in_memory_answers_for_today_and_tomorrow() {
        let today = brain_core::memory::today_days();
        let d = |offset: i64| brain_core::memory::format_date(today + offset).replace('-', "");
        keep(format!(
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nSUMMARY:Dentist\nDTSTART:{}T150000\nDTEND:{}T160000\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:Conference\nDTSTART;VALUE=DATE:{}\nEND:VEVENT\nBEGIN:VEVENT\nSUMMARY:Next week\nDTSTART:{}T090000\nEND:VEVENT\nEND:VCALENDAR\n",
            d(0), d(0), d(1), d(7)
        ));
        let events = events_for_brief(today);
        assert_eq!(
            events.iter().map(|e| format!("{} {}", e.time_text(), e.title)).collect::<Vec<_>>(),
            vec!["15:00 to 16:00 Dentist", "All day Conference"]
        );
        *state() = State::default();
        assert!(events_for_brief(today).is_empty());
    }
}
