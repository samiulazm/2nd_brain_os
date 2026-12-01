//! People: a note per person, made the first time a commitment names
//! them, and a brief about one person assembled from the memory notes.
//!
//! Nothing here asks a model anything. A person brief is three lists the
//! notes already hold (what the user owes them, what they owe the user,
//! what was closed lately) and where their name last appeared.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::brief::plain_date;
use crate::memory::{self, fm_str, load_objects, norm, open_loops, parse_date, strip_link, LoopFilter, MemoryObject};
use crate::review::{changed, created, plural, stem, Line};
use crate::vault as workspace;

/// Where person notes are made.
pub const PEOPLE_DIR: &str = "brain/people";
/// "Closed lately" looks back this many days.
pub const CLOSED_DAYS: i64 = 30;
/// A brief lists at most this many notes that mention the person.
pub const MAX_MENTIONS: usize = 5;
const MAX_NAME_CHARS: usize = 60;
/// Words a model sometimes puts in the `person` field that name nobody.
const NOT_A_PERSON: &[&str] = &[
    "me", "myself", "i", "you", "self", "someone", "somebody", "nobody", "anyone", "everyone", "unknown",
    "none", "na", "tbd", "team", "us", "we", "them", "they", "user", "theuser",
];

/// A name worth making a note for: one line, not too long, and not a
/// pronoun. A link or a path is reduced to the name itself.
pub fn usable_name(name: &str) -> Option<String> {
    let plain = strip_link(name).replace('\\', "/");
    let last = plain.rsplit('/').next().unwrap_or(&plain);
    let last = last.strip_suffix(".md").unwrap_or(last);
    let name = last.split_whitespace().collect::<Vec<_>>().join(" ");
    let key = norm(&name);
    if key.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || !name.chars().any(|c| c.is_alphabetic())
        || NOT_A_PERSON.contains(&key.as_str())
    {
        return None;
    }
    Some(name)
}

/// Other names a person note answers to (`aliases:` in its front matter).
fn aliases(o: &MemoryObject) -> Vec<String> {
    match o.frontmatter.get("aliases") {
        Some(serde_json::Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect(),
        Some(serde_json::Value::String(s)) => s.split(',').map(|p| p.trim().to_string()).collect(),
        _ => Vec::new(),
    }
}

/// Every spelling a person note is known by, normalised.
fn keys_of(o: &MemoryObject) -> Vec<String> {
    let mut keys = vec![norm(&o.stem), norm(&o.title)];
    keys.extend(aliases(o).iter().map(|a| norm(a)));
    keys.retain(|k| !k.is_empty());
    keys
}

fn find_person<'a>(objects: &'a [MemoryObject], key: &str) -> Option<&'a MemoryObject> {
    objects.iter().find(|o| o.kind == "person" && keys_of(o).iter().any(|k| k == key))
}

/// Make a note for a person who has none. Returns the new note's path, or
/// `None` when nothing was made: the name is not usable, they already have
/// a person note, or the user already keeps a note under their name.
/// `origin` is the agent run that named them, if one did.
pub fn ensure_person(workspace: &Path, name: &str, origin: Option<&str>) -> Result<Option<String>, String> {
    let Some(name) = usable_name(name) else {
        return Ok(None);
    };
    let key = norm(&name);
    let objects = load_objects(workspace, Some("person"));
    if find_person(&objects, &key).is_some() {
        return Ok(None);
    }
    // A note the user already keeps under that name, typed or not.
    let taken = crate::privacy::walk(workspace).iter().any(|p| {
        p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| norm(s) == key)
    });
    if taken {
        return Ok(None);
    }
    let mut fm = format!(
        "---\ntype: person\ntitle: {}\ncreated: {}\n",
        memory::yaml_str(&name),
        memory::format_date(memory::today_days())
    );
    memory::push_origin(&mut fm, origin);
    fm.push_str("---\n\n");
    let body = format!("{fm}# {name}\n");
    memory::write_new(workspace, PEOPLE_DIR, &memory::slugify(&name), &body).map(Some)
}

/// A note in which the person's name appears.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mention {
    /// Vault-relative.
    pub path: String,
    /// For example `Saturday 28 Nov`.
    pub day: String,
    pub days_ago: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PersonBrief {
    pub name: String,
    /// Their person note, if they have one (vault-relative).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The first lines of their note, in the user's own words.
    pub about: String,
    pub you_owe: Vec<Line>,
    pub they_owe: Vec<Line>,
    /// Closed in the last `CLOSED_DAYS` days.
    pub closed: Vec<Line>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_mentioned: Option<Mention>,
    /// The most recent notes that mention them, newest first.
    pub mentioned_in: Vec<Mention>,
    /// How many notes mention them in all.
    pub mentions: usize,
}

/// Does `text` (already lower case) hold `name` (lower case) as whole words?
fn mentions(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric) {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// The day a note is about: a date its file name starts with (a daily
/// note), else the day it last changed.
fn note_day(path: &Path) -> i64 {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if let Some(d) = stem.get(..10).and_then(parse_date) {
        return d;
    }
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0)
}

fn ago(days: i64) -> String {
    match days {
        n if n <= 0 => "today".into(),
        1 => "yesterday".into(),
        n => format!("{n} days ago"),
    }
}

/// Everything on record about one person. `Err` when nothing is: the
/// message lists the people there is something about.
pub fn person_brief(workspace: &Path, today: i64, wanted: &str) -> Result<PersonBrief, String> {
    let given = usable_name(wanted).ok_or_else(|| format!("{wanted:?} is not a name"))?;
    let objects = load_objects(workspace, None);
    let note = find_person(&objects, &norm(&given));
    let name = note.map(|o| o.title.clone()).unwrap_or_else(|| given.clone());
    let mut keys = vec![norm(&given), norm(&name)];
    let mut spellings = vec![given.to_lowercase(), name.to_lowercase()];
    if let Some(o) = note {
        keys.extend(keys_of(o));
        spellings.extend(aliases(o).iter().map(|a| a.to_lowercase()));
    }
    keys.sort();
    keys.dedup();
    spellings.sort();
    spellings.dedup();
    let is_them = |person: Option<&str>| person.is_some_and(|p| keys.contains(&norm(&strip_link(p))));
    let by_path = |p: &str| objects.iter().find(|o| o.rel_path == p);

    let mut you_owe = Vec::new();
    let mut they_owe = Vec::new();
    for l in open_loops(workspace, today, &LoopFilter::default()) {
        if !is_them(l.person.as_deref()) {
            continue;
        }
        if l.status == "waiting" {
            let age = by_path(&l.path).map(|o| (today - created(o)).max(0)).unwrap_or(0);
            let expected = match l.days_until_due {
                Some(d) if d < 0 => format!(" Expected by {}, {} ago.", plain_date(today + d), plural(-d, "day", "days")),
                Some(d) => format!(" Expected by {}.", plain_date(today + d)),
                None => String::new(),
            };
            they_owe.push(Line {
                title: l.title,
                path: l.path,
                note: format!("Recorded {}.{expected}", ago(age)),
            });
        } else {
            you_owe.push(Line {
                note: match l.days_until_due {
                    Some(d) if d < 0 => format!(
                        "{} past its date (was due {}). Still recoverable.",
                        plural(-d, "day", "days"),
                        plain_date(today + d)
                    ),
                    Some(0) => "Due today.".into(),
                    Some(d) => format!("Due in {}, {}.", plural(d, "day", "days"), plain_date(today + d)),
                    None => "No date set.".into(),
                },
                title: l.title,
                path: l.path,
            });
        }
    }

    let mut closed: Vec<(i64, Line)> = objects
        .iter()
        .filter(|o| o.kind == "commitment" && o.status == "done")
        .filter(|o| is_them(fm_str(&o.frontmatter, "person").as_deref()))
        .map(|o| (changed(o), o))
        .filter(|(day, _)| today - day <= CLOSED_DAYS)
        .map(|(day, o)| {
            (day, Line { title: o.title.clone(), path: o.rel_path.clone(), note: format!("Closed {}.", plain_date(day)) })
        })
        .collect();
    closed.sort_by(|a, b| b.0.cmp(&a.0));

    // Where their name appears in the user's own notes. The memory notes
    // under brain/ are left out: they are the lists above.
    let mut found: Vec<(i64, String)> = Vec::new();
    for path in crate::privacy::walk(workspace) {
        let rel = crate::privacy::rel_path(workspace, &path);
        if rel.to_lowercase().starts_with("brain/") || note.is_some_and(|o| o.rel_path == rel) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else { continue };
        let (_, body) = workspace::split_front_matter(&raw);
        let text = body.to_lowercase();
        if spellings.iter().any(|s| mentions(&text, s)) {
            found.push((note_day(&path).min(today), rel));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mentioned_in: Vec<Mention> = found
        .iter()
        .take(MAX_MENTIONS)
        .map(|(day, path)| Mention { path: path.clone(), day: plain_date(*day), days_ago: today - day })
        .collect();

    if note.is_none() && you_owe.is_empty() && they_owe.is_empty() && closed.is_empty() && found.is_empty() {
        let known: Vec<String> = people(workspace, today).into_iter().map(|p| p.name).collect();
        return Err(if known.is_empty() {
            format!("nothing on record about {given}, and no people are on record yet")
        } else {
            format!("nothing on record about {given}. People on record: {}", known.join(", "))
        });
    }
    Ok(PersonBrief {
        name,
        path: note.map(|o| o.rel_path.clone()),
        about: note.map(|o| o.summary.clone()).unwrap_or_default(),
        you_owe,
        they_owe,
        closed: closed.into_iter().map(|(_, l)| l).collect(),
        last_mentioned: mentioned_in.first().cloned(),
        mentions: found.len(),
        mentioned_in,
    })
}

fn push(out: &mut String, heading: &str, lines: &[Line]) {
    if lines.is_empty() {
        return;
    }
    out.push_str(&format!("## {heading}\n\n"));
    for l in lines {
        out.push_str(&format!("- **{}**: {} Source: [[{}]]\n", l.title, l.note, stem(&l.path)));
    }
    out.push('\n');
}

/// A person brief as a note. Every line carries its source.
pub fn person_brief_markdown(b: &PersonBrief) -> String {
    let mut out = format!("# {}\n\n", b.name);
    if !b.about.trim().is_empty() {
        out.push_str(&format!("{}\n\n", b.about.trim()));
    }
    match &b.last_mentioned {
        Some(m) => out.push_str(&format!(
            "Last mentioned {}, in [[{}]]. Mentioned in {}.\n\n",
            ago(m.days_ago),
            stem(&m.path),
            plural(b.mentions as i64, "note", "notes")
        )),
        None => out.push_str("Not mentioned in your notes outside the memory folder.\n\n"),
    }
    if b.you_owe.is_empty() && b.they_owe.is_empty() {
        out.push_str(&format!("Nothing is open between you and {}.\n\n", b.name));
    }
    push(&mut out, &format!("You owe {}", b.name), &b.you_owe);
    push(&mut out, &format!("{} owes you", b.name), &b.they_owe);
    push(&mut out, &format!("Closed in the last {CLOSED_DAYS} days"), &b.closed);
    if !b.mentioned_in.is_empty() {
        out.push_str("## Mentioned in\n\n");
        for m in &b.mentioned_in {
            out.push_str(&format!("- [[{}]] ({})\n", stem(&m.path), m.day));
        }
        out.push('\n');
    }
    out.trim_end().to_string() + "\n"
}

/// One person, with how much is open between them and the user.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PersonSummary {
    pub name: String,
    /// Their person note, if they have one (vault-relative).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub you_owe: usize,
    pub they_owe: usize,
    /// How many of the things the user owes them have passed their date.
    pub past_date: usize,
}

/// Everyone with a person note or named in an open commitment. Those with
/// something past its date come first, then those with the most open.
pub fn people(workspace: &Path, today: i64) -> Vec<PersonSummary> {
    let notes = load_objects(workspace, Some("person"));
    // Normalised name -> summary. A person note's spellings all lead to it.
    let mut by_key: BTreeMap<String, PersonSummary> = BTreeMap::new();
    let mut alias_of: BTreeMap<String, String> = BTreeMap::new();
    for o in &notes {
        let main = norm(&o.title);
        if main.is_empty() {
            continue;
        }
        for k in keys_of(o) {
            alias_of.insert(k, main.clone());
        }
        by_key.insert(
            main,
            PersonSummary { name: o.title.clone(), path: Some(o.rel_path.clone()), you_owe: 0, they_owe: 0, past_date: 0 },
        );
    }
    for l in open_loops(workspace, today, &LoopFilter::default()) {
        let Some(name) = l.person.as_deref().and_then(usable_name) else { continue };
        let key = norm(&name);
        let key = alias_of.get(&key).cloned().unwrap_or(key);
        let entry = by_key
            .entry(key)
            .or_insert(PersonSummary { name, path: None, you_owe: 0, they_owe: 0, past_date: 0 });
        if l.status == "waiting" {
            entry.they_owe += 1;
        } else {
            entry.you_owe += 1;
            if l.overdue {
                entry.past_date += 1;
            }
        }
    }
    let mut out: Vec<PersonSummary> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        b.past_date
            .cmp(&a.past_date)
            .then_with(|| (b.you_owe + b.they_owe).cmp(&(a.you_owe + a.they_owe)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{create_commitment, format_date, NewCommitment};
    use std::path::PathBuf;

    fn today() -> i64 {
        memory::today_days()
    }
    fn day(offset: i64) -> String {
        format_date(today() + offset)
    }
    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-people-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn put(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }
    fn promise<'a>(title: &'a str, person: Option<&'a str>) -> NewCommitment<'a> {
        NewCommitment {
            title,
            due: None,
            person,
            goal: None,
            source: None,
            source_quote: None,
            notes: None,
            confidence: None,
            waiting: false,
            origin: None,
        }
    }

    #[test]
    fn a_commitment_that_names_a_new_person_makes_their_note() {
        let v = vault("new");
        let made = create_commitment(&v, &promise("Send Anna the deck", Some("[[Anna Lindqvist]]"))).unwrap();
        assert_eq!(made.person_note.as_deref(), Some("brain/people/anna-lindqvist.md"));
        let raw = std::fs::read_to_string(v.join("brain/people/anna-lindqvist.md")).unwrap();
        assert!(raw.contains("type: person") && raw.contains("title: \"Anna Lindqvist\"") && raw.contains("# Anna Lindqvist"), "{raw}");
        // An agent run that names someone leaves its mark on the note.
        let by_run = create_commitment(&v, &NewCommitment { origin: Some("run-7"), ..promise("Ben sends the contract", Some("Ben")) }).unwrap();
        let raw = std::fs::read_to_string(v.join(by_run.person_note.unwrap())).unwrap();
        assert!(raw.contains("origin: \"run-7\"") && raw.contains("confirmed: false"), "{raw}");

        // Named again, in another spelling: no second note.
        let again = create_commitment(&v, &promise("Call Anna about the venue", Some("anna lindqvist"))).unwrap();
        assert_eq!(again.person_note, None);
        // Nobody is not somebody, and a commitment with no person makes nothing.
        for (title, person) in [("Tidy the desk", None), ("Ask about parking", Some("someone")), ("Pay the invoice", Some("me"))] {
            assert_eq!(create_commitment(&v, &promise(title, person)).unwrap().person_note, None, "{title}");
        }
        assert_eq!(std::fs::read_dir(v.join("brain/people")).unwrap().count(), 2);
    }

    #[test]
    fn a_note_the_user_already_keeps_is_left_alone() {
        let v = vault("kept");
        // An untyped note under the person's name, and a typed one with an alias.
        put(&v, "People/Carla.md", "# Carla\n\nMet at the fair.\n");
        put(&v, "People/jonas.md", "---\ntype: person\ntitle: \"Jonas Berg\"\naliases: [JB, Jonas]\n---\n# Jonas Berg\n\nRuns the print shop.\n");
        for person in ["Carla", "Jonas", "JB", "[[Jonas Berg]]"] {
            assert_eq!(ensure_person(&v, person, None).unwrap(), None, "{person}");
        }
        assert!(!v.join("brain/people").exists());
        assert_eq!(usable_name("People/Carla.md").as_deref(), Some("Carla"));
        assert_eq!(usable_name("  the   landlord "), Some("the landlord".into()));
        assert_eq!(usable_name("2026"), None);
        assert_eq!(usable_name(&"x".repeat(80)), None);
    }

    #[test]
    fn a_person_brief_is_what_the_notes_say() {
        let v = vault("brief");
        put(&v, "People/jonas.md", "---\ntype: person\ntitle: \"Jonas Berg\"\naliases: [Jonas]\n---\n# Jonas Berg\n\nRuns the print shop.\n");
        let c = |title: &str, fields: &str| format!("---\ntype: commitment\ntitle: \"{title}\"\n{fields}\n---\n# {title}\n");
        put(&v, "brain/commitments/proofs.md", &c("Send Jonas the proofs", &format!("status: open\nperson: \"[[Jonas]]\"\ndue: {}\ncreated: {}", day(-2), day(-9))));
        put(&v, "brain/commitments/quote.md", &c("Jonas sends the print quote", &format!("status: waiting\nperson: \"[[Jonas Berg]]\"\ndue: {}\ncreated: {}", day(-1), day(-6))));
        put(&v, "brain/commitments/paper.md", &c("Pick the paper stock with Jonas", &format!("status: done\nperson: \"[[Jonas]]\"\ncreated: {}\nupdated: {}", day(-12), day(-3))));
        put(&v, "brain/commitments/old.md", &c("Old favour for Jonas", &format!("status: done\nperson: \"[[Jonas]]\"\ncreated: {}\nupdated: {}", day(-90), day(-80))));
        put(&v, "brain/commitments/other.md", &c("Send Anna the deck", "status: open\nperson: \"[[Anna]]\""));
        put(&v, &format!("Daily/{}.md", day(-4)), "# Thursday\n\nCalled jonas about the cover. He will send a quote.\n");
        put(&v, &format!("Daily/{}.md", day(-20)), "# Earlier\n\nJonas Berg showed me the shop.\n");
        put(&v, "Daily/unrelated.md", "# Other\n\nJonasson is someone else entirely.\n");
        put(&v, "Private/letter.md", "---\nai: never\n---\n# Letter\n\nA word about Jonas that stays here.\n");

        let b = person_brief(&v, today(), "jonas").unwrap();
        assert_eq!(b.name, "Jonas Berg");
        assert_eq!(b.path.as_deref(), Some("People/jonas.md"));
        assert_eq!(b.about, "Runs the print shop.");
        assert_eq!(b.you_owe.len(), 1);
        assert_eq!(b.you_owe[0].title, "Send Jonas the proofs");
        assert!(b.you_owe[0].note.starts_with("2 days past its date (was due ") && b.you_owe[0].note.ends_with("Still recoverable."), "{}", b.you_owe[0].note);
        assert_eq!(b.they_owe.len(), 1);
        assert!(b.they_owe[0].note.starts_with("Recorded 6 days ago. Expected by ") && b.they_owe[0].note.ends_with(", 1 day ago."), "{}", b.they_owe[0].note);
        assert_eq!(b.closed.iter().map(|l| l.title.as_str()).collect::<Vec<_>>(), vec!["Pick the paper stock with Jonas"]);
        // Two notes mention them: the private one and the near miss do not count.
        assert_eq!(b.mentions, 2);
        assert_eq!(b.last_mentioned.as_ref().map(|m| m.days_ago), Some(4));
        assert_eq!(b.mentioned_in.len(), 2);

        let md = person_brief_markdown(&b);
        for part in [
            "# Jonas Berg\n\nRuns the print shop.\n\nLast mentioned 4 days ago, in [[",
            "Mentioned in 2 notes.",
            "## You owe Jonas Berg\n\n- **Send Jonas the proofs**: 2 days past its date",
            "Source: [[proofs]]",
            "## Jonas Berg owes you\n\n- **Jonas sends the print quote**: Recorded 6 days ago.",
            "## Closed in the last 30 days",
            "## Mentioned in\n\n- [[",
        ] {
            assert!(md.contains(part), "missing {part:?} in\n{md}");
        }
        assert!(!md.to_lowercase().contains("overdue") && !md.contains("stays here"), "{md}");

        // Someone with no note at all still gets a brief from what is open.
        let anna = person_brief(&v, today(), "Anna").unwrap();
        assert_eq!((anna.path, anna.you_owe.len(), anna.mentions), (None, 1, 0));
        // Nobody on record: the refusal says who is.
        let err = person_brief(&v, today(), "Zed").unwrap_err();
        assert!(err.contains("nothing on record about Zed") && err.contains("Jonas Berg") && err.contains("Anna"), "{err}");

        let list = people(&v, today());
        assert_eq!(
            list.iter().map(|p| (p.name.as_str(), p.you_owe, p.they_owe, p.past_date)).collect::<Vec<_>>(),
            vec![("Jonas Berg", 1, 1, 1), ("Anna", 1, 0, 0)]
        );
    }
}
