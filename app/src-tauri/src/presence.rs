//! Background presence: the decisions, with no Tauri in sight.
//!
//! The product's promise is that a brief comes to the user. That needs the
//! app to be running when its window is closed, and a way to say "it is
//! ready" without the user looking. `presence_tray.rs` does the tray icon,
//! the window and the system notification; this file holds what can be
//! decided and tested without them:
//!
//!   - the settings, kept in the app's data folder (per device, never in
//!     the vault);
//!   - quiet hours: no notification inside them, and a notification that
//!     comes up during them waits until they end rather than being lost;
//!   - what "quit" means once closing the window no longer quits;
//!   - a small queue of things to announce, filled by the recipe runner.
//!
//! Depends only on std, serde and serde_json so its tests run in a small
//! standalone crate.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const DEFAULT_QUIET_FROM: &str = "22:00";
pub const DEFAULT_QUIET_TO: &str = "07:00";
/// A quit asked for through the menu or the tray is honoured for this long.
/// If the user then cancels (an unsaved-changes prompt), a later click on
/// the window's close button goes back to meaning "hide".
pub const QUIT_VALID_SECS: i64 = 30;
/// Announcements kept while they cannot be shown.
const MAX_WAITING: usize = 10;

fn yes() -> bool {
    true
}
fn default_from() -> String {
    DEFAULT_QUIET_FROM.to_string()
}
fn default_to() -> String {
    DEFAULT_QUIET_TO.to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Closing the main window hides it; the app stays in the tray and
    /// recipes keep running.
    #[serde(default = "yes")]
    pub keep_running: bool,
    /// Show a system notification when a scheduled brief has been written.
    #[serde(default = "yes")]
    pub notify: bool,
    /// Hold notifications between `quiet_from` and `quiet_to`.
    #[serde(default = "yes")]
    pub quiet_hours: bool,
    /// `HH:MM`, local time.
    #[serde(default = "default_from")]
    pub quiet_from: String,
    #[serde(default = "default_to")]
    pub quiet_to: String,
    /// The one-time "still running in the tray" notice has been shown.
    #[serde(default)]
    pub tray_notice_shown: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            keep_running: true,
            notify: true,
            quiet_hours: true,
            quiet_from: default_from(),
            quiet_to: default_to(),
            tray_notice_shown: false,
        }
    }
}

/// `HH:MM` as minutes since midnight. Accepts `7:30` and `07:30`.
pub fn parse_hhmm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn hhmm(minutes: u32) -> String {
    format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60)
}

impl Settings {
    /// The same settings with any unreadable time put back to its default,
    /// and times written as `HH:MM`.
    pub fn sanitized(mut self) -> Self {
        let from = parse_hhmm(&self.quiet_from).or_else(|| parse_hhmm(DEFAULT_QUIET_FROM));
        let to = parse_hhmm(&self.quiet_to).or_else(|| parse_hhmm(DEFAULT_QUIET_TO));
        self.quiet_from = hhmm(from.unwrap_or(22 * 60));
        self.quiet_to = hhmm(to.unwrap_or(7 * 60));
        self
    }

    fn quiet_window(&self) -> Option<(u32, u32)> {
        if !self.quiet_hours {
            return None;
        }
        let from = parse_hhmm(&self.quiet_from)?;
        let to = parse_hhmm(&self.quiet_to)?;
        // The same time twice is an empty window, not a whole day.
        (from != to).then_some((from, to))
    }

    /// Is this minute of the day (local time) inside quiet hours? The
    /// window may run over midnight: 22:00 to 07:00 includes 23:30 and
    /// 06:59 and excludes 07:00.
    pub fn in_quiet_hours(&self, minute_of_day: u32) -> bool {
        let Some((from, to)) = self.quiet_window() else {
            return false;
        };
        let now = minute_of_day % 1_440;
        if from < to {
            (from..to).contains(&now)
        } else {
            now >= from || now < to
        }
    }
}

/// Read the settings. A missing or unreadable file gives the defaults.
pub fn load(path: &Path) -> Settings {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .unwrap_or_default()
        .sanitized()
}

pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// Quit
// ---------------------------------------------------------------------------

/// When a real quit was last asked for (Unix seconds), or 0.
static QUIT_ASKED_AT: AtomicI64 = AtomicI64::new(0);

/// The user chose Exit in the menu or Quit in the tray: the next close of
/// the main window is a real one.
pub fn request_quit(now: i64) {
    QUIT_ASKED_AT.store(now, Ordering::SeqCst);
}

/// Was a quit asked for recently? Reading it uses it up.
pub fn take_quit(now: i64) -> bool {
    let asked = QUIT_ASKED_AT.swap(0, Ordering::SeqCst);
    asked != 0 && (0..=QUIT_VALID_SECS).contains(&(now - asked))
}

/// Should closing this window hide it instead? Only the main window, only
/// when the app is set to keep running, and not when the user asked to quit.
pub fn hide_instead_of_close(settings: &Settings, is_main: bool, quitting: bool) -> bool {
    is_main && settings.keep_running && !quitting
}

// ---------------------------------------------------------------------------
// Announcements
// ---------------------------------------------------------------------------

/// Something to tell the user with a system notification.
#[derive(Debug, Clone, PartialEq)]
pub struct Announcement {
    pub title: String,
    pub body: String,
}

static WAITING: Mutex<VecDeque<Announcement>> = Mutex::new(VecDeque::new());

/// Queue an announcement. It is shown by the presence loop as soon as
/// notifications are allowed; until then it waits (through quiet hours).
pub fn announce(a: Announcement) {
    if let Ok(mut waiting) = WAITING.lock() {
        // The same thing said twice (a brief written again) is shown once.
        waiting.retain(|w| w.title != a.title);
        if waiting.len() >= MAX_WAITING {
            waiting.pop_front();
        }
        waiting.push_back(a);
    }
}

/// What the presence loop should do with the queue at this minute: show
/// everything, keep it for later, or drop it because notifications are off.
pub fn take_announcements(settings: &Settings, minute_of_day: u32) -> Vec<Announcement> {
    let Ok(mut waiting) = WAITING.lock() else {
        return Vec::new();
    };
    if !settings.notify {
        waiting.clear();
        return Vec::new();
    }
    if settings.in_quiet_hours(minute_of_day) {
        return Vec::new();
    }
    waiting.drain(..).collect()
}

/// One line for the notification of a brief that was just written: its
/// first item, and how many more there are.
pub fn brief_summary(markdown: &str) -> String {
    let sections = markdown.lines().filter(|l| l.starts_with("## ")).count();
    let first = markdown.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("**")?;
        let end = rest.find("**")?;
        Some(rest[..end].trim().to_string()).filter(|t| !t.is_empty())
    });
    match (first, sections) {
        (Some(title), n) if n > 1 => format!("{title}, and {} more.", n - 1),
        (Some(title), _) => format!("{title}."),
        (None, _) => "Nothing is pressing today.".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // The queue and the quit flag are process-wide; tests that use them
    // take this lock so they do not see each other's entries.
    static SHARED: Mutex<()> = Mutex::new(());

    #[test]
    fn times_are_read_strictly() {
        assert_eq!(parse_hhmm("07:30"), Some(450));
        assert_eq!(parse_hhmm(" 7:30 "), Some(450));
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("23:59"), Some(1_439));
        for bad in ["", "7", "24:00", "12:60", "7:5", "a:bc", "07:30:00", "123:00", "-1:00"] {
            assert_eq!(parse_hhmm(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn quiet_hours_can_run_over_midnight() {
        let s = Settings::default(); // 22:00 to 07:00
        for (time, quiet) in [
            ("21:59", false),
            ("22:00", true),
            ("23:30", true),
            ("00:00", true),
            ("06:59", true),
            ("07:00", false),
            ("07:30", false),
            ("12:00", false),
        ] {
            assert_eq!(s.in_quiet_hours(parse_hhmm(time).unwrap()), quiet, "{time}");
        }

        // A window inside one day.
        let nap = Settings { quiet_from: "13:00".into(), quiet_to: "14:30".into(), ..Settings::default() };
        assert!(!nap.in_quiet_hours(12 * 60 + 59));
        assert!(nap.in_quiet_hours(13 * 60));
        assert!(nap.in_quiet_hours(14 * 60 + 29));
        assert!(!nap.in_quiet_hours(14 * 60 + 30));

        // Switched off, or an empty window: never quiet.
        let off = Settings { quiet_hours: false, ..Settings::default() };
        assert!(!off.in_quiet_hours(23 * 60));
        let empty = Settings { quiet_from: "08:00".into(), quiet_to: "08:00".into(), ..Settings::default() };
        assert!(!empty.in_quiet_hours(8 * 60));

    }

    #[test]
    fn settings_load_with_defaults_and_repair_bad_times() {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-presence-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file = dir.join("presence.json");
        assert_eq!(load(&file), Settings::default(), "missing file");
        assert!(Settings::default().keep_running && Settings::default().notify);

        let mine = Settings {
            keep_running: false,
            notify: true,
            quiet_hours: true,
            quiet_from: "23:15".into(),
            quiet_to: "6:45".into(),
            tray_notice_shown: true,
        };
        save(&file, &mine).unwrap();
        assert!(!file.with_extension("json.tmp").exists());
        let back = load(&file);
        assert_eq!(back.quiet_to, "06:45", "times are written as HH:MM");
        assert_eq!(back, Settings { quiet_to: "06:45".into(), ..mine });

        // A file from an older version, or edited by hand.
        std::fs::write(&file, r#"{"keep_running":false,"quiet_from":"late","quiet_to":"25:00"}"#).unwrap();
        let old = load(&file);
        assert!(!old.keep_running);
        assert!(old.notify, "a missing field takes its default");
        assert_eq!((old.quiet_from.as_str(), old.quiet_to.as_str()), ("22:00", "07:00"));

        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(load(&file), Settings::default(), "corrupt file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_the_main_window_hides_it_unless_the_user_quit() {
        let _guard = SHARED.lock().unwrap_or_else(|p| p.into_inner());
        let on = Settings::default();
        let off = Settings { keep_running: false, ..Settings::default() };
        assert!(hide_instead_of_close(&on, true, false));
        assert!(!hide_instead_of_close(&on, false, false), "other windows close as before");
        assert!(!hide_instead_of_close(&on, true, true), "Exit and tray Quit really quit");
        assert!(!hide_instead_of_close(&off, true, false), "the old behaviour when switched off");

        let t = 1_796_000_000;
        assert!(!take_quit(t), "nobody asked");
        request_quit(t);
        assert!(take_quit(t + 3));
        assert!(!take_quit(t + 4), "one request is one quit");
        // Asked, then cancelled at the unsaved-changes prompt: it lapses.
        request_quit(t);
        assert!(!take_quit(t + QUIT_VALID_SECS + 1));
        request_quit(t);
        assert!(take_quit(t + QUIT_VALID_SECS));
    }

    #[test]
    fn announcements_wait_through_quiet_hours() {
        let _guard = SHARED.lock().unwrap_or_else(|p| p.into_inner());
        let s = Settings::default();
        let night = 6 * 60 + 30;
        let morning = 7 * 60;
        let _ = take_announcements(&Settings { quiet_hours: false, ..Settings::default() }, 0);

        announce(Announcement { title: "Daily brief is ready".into(), body: "old".into() });
        announce(Announcement { title: "Daily brief is ready".into(), body: "new".into() });
        announce(Announcement { title: "Prodigy Brain is still running".into(), body: "x".into() });
        assert!(take_announcements(&s, night).is_empty(), "held during quiet hours");
        let shown = take_announcements(&s, morning);
        assert_eq!(
            shown.iter().map(|a| (a.title.as_str(), a.body.as_str())).collect::<Vec<_>>(),
            vec![("Daily brief is ready", "new"), ("Prodigy Brain is still running", "x")]
        );
        assert!(take_announcements(&s, morning).is_empty(), "shown once");

        // Notifications off: dropped, not saved up for later.
        announce(Announcement { title: "t".into(), body: "b".into() });
        assert!(take_announcements(&Settings { notify: false, ..Settings::default() }, morning).is_empty());
        assert!(take_announcements(&s, morning).is_empty());

        // The queue is bounded.
        for i in 0..(MAX_WAITING + 5) {
            announce(Announcement { title: format!("t{i}"), body: String::new() });
        }
        let shown = take_announcements(&s, morning);
        assert_eq!(shown.len(), MAX_WAITING);
        assert_eq!(shown[0].title, "t5");
    }

    #[test]
    fn a_brief_is_summed_up_in_one_line() {
        let md = "# Brief for Tuesday 1 Dec 2026\n\n## One thing not to miss\n\n**Send the deck to Anna** (inferred)\n2 days past its date.\n\n## A promise you made\n\n**Introduce Dee to Sam**\nDue in 5 days.\n\n## Closing soon\n\n**Founder grant**\n";
        assert_eq!(brief_summary(md), "Send the deck to Anna, and 2 more.");
        assert_eq!(
            brief_summary("# Brief\n\n## One thing not to miss\n\n**Call Ben**\nDue today.\n"),
            "Call Ben."
        );
        assert_eq!(
            brief_summary("# Brief for Tuesday\n\nNothing is pressing today. No commitment is close.\n"),
            "Nothing is pressing today."
        );
        assert_eq!(brief_summary(""), "Nothing is pressing today.");
    }
}
