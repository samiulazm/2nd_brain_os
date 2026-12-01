//! The weekly review, assembled by code, and the goal-drift question.
//!
//! The same split as the brief: everything that is a fact (what was made,
//! closed, lost; which goal moved and which got no attention; what to do
//! next week) is decided here from the memory notes, with no model. A
//! recipe may hand the result to a model to reword. With no model at all,
//! what is written here is still a complete review.
//!
//! A goal that looks like it is drifting is never changed and never
//! scolded. It gets a question, and only the user's answer changes
//! anything (`answer_goal`).

use std::path::Path;

use serde::Serialize;

use crate::brief::plain_date;
use crate::memory::{
    self, fm_num, fm_str, load_objects, open_loops, opportunities, parse_date, LoopFilter, MemoryObject,
    OpportunityFilter,
};

/// Where reviews are saved, one note per week.
pub const REVIEWS_DIR: &str = "brain/reviews";
/// A review looks back this many days, today included.
pub const WEEK_DAYS: i64 = 7;
/// A goal with nothing recorded for it in this many days gets a question.
pub const QUIET_DAYS: i64 = 14;
/// So does one whose open items have been put off this many times.
pub const POSTPONED_TIMES: i64 = 3;
/// An undated, goal-less commitment this old is offered as the thing to drop.
const DROP_AFTER_DAYS: i64 = 14;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Line {
    pub title: String,
    /// The memory note (vault-relative).
    pub path: String,
    /// One plain sentence: why it is on the list.
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoalWeek {
    pub title: String,
    pub path: String,
    pub open: usize,
    pub made_this_week: usize,
    pub closed_this_week: usize,
    /// Days since anything was recorded for the goal, or since the user
    /// last answered a question about it. `None`: nothing ever was.
    pub quiet_days: Option<i64>,
    /// How often its open items were put off ("Later").
    pub postponed: i64,
    /// Set when the goal looks like it is drifting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Plan {
    pub priorities: Vec<Line>,
    pub follow_ups: Vec<Line>,
    pub opportunity: Option<Line>,
    pub drop: Option<Line>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WeeklyReview {
    /// The last day covered, `YYYY-MM-DD`, and the first.
    pub to: String,
    pub from: String,
    /// For example `Tuesday 1 Dec 2026`.
    pub day: String,
    /// Notes outside `brain/` that changed this week (vault-relative).
    pub captured: Vec<String>,
    pub captured_more: usize,
    pub made: Vec<Line>,
    pub closed: Vec<Line>,
    pub past_their_date: Vec<Line>,
    pub open_commitments: usize,
    pub found: Vec<Line>,
    pub acted: Vec<Line>,
    pub lost: Vec<Line>,
    pub goals_moved: Vec<GoalWeek>,
    pub goals_quiet: Vec<GoalWeek>,
    /// People the user owes something that has passed its date.
    pub waiting_on_you: Vec<Line>,
    pub plan: Plan,
}

fn day_of(o: &MemoryObject, key: &str) -> Option<i64> {
    fm_str(&o.frontmatter, key).as_deref().and_then(parse_date)
}

/// The day an object was recorded: `created`, else the file's last change.
pub(crate) fn created(o: &MemoryObject) -> i64 {
    day_of(o, "created").unwrap_or((o.mtime / 86_400) as i64)
}

/// The day an object last changed: `updated`, else `created`, else the file.
pub(crate) fn changed(o: &MemoryObject) -> i64 {
    day_of(o, "updated").unwrap_or_else(|| created(o))
}

fn links_goal(o: &MemoryObject, goal: &MemoryObject) -> bool {
    fm_str(&o.frontmatter, "goal").is_some_and(|g| {
        let n = memory::norm(&memory::strip_link(&g));
        n == memory::norm(&goal.stem) || n == memory::norm(&goal.title)
    })
}

pub(crate) fn plural(n: i64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn line(o: &MemoryObject, note: String) -> Line {
    Line { title: o.title.clone(), path: o.rel_path.clone(), note }
}

/// How each active goal fared, with the question for one that is drifting.
pub fn goal_weeks(workspace: &Path, today: i64) -> Vec<GoalWeek> {
    let objects = load_objects(workspace, None);
    goal_weeks_from(&objects, today)
}

fn goal_weeks_from(objects: &[MemoryObject], today: i64) -> Vec<GoalWeek> {
    let since = today - WEEK_DAYS;
    let mut out: Vec<GoalWeek> = Vec::new();
    for goal in objects.iter().filter(|o| o.kind == "goal" && matches!(o.status.as_str(), "" | "active")) {
        let linked: Vec<&MemoryObject> = objects
            .iter()
            .filter(|o| matches!(o.kind.as_str(), "commitment" | "opportunity") && links_goal(o, goal))
            .collect();
        let is_open = |o: &MemoryObject| matches!(o.status.as_str(), "" | "open" | "waiting" | "snoozed" | "active" | "new");
        let made_this_week = linked.iter().filter(|o| created(o) > since).count();
        let closed_this_week = linked
            .iter()
            .filter(|o| matches!(o.status.as_str(), "done" | "acted") && changed(o) > since)
            .count();
        let postponed: i64 = linked
            .iter()
            .filter(|o| is_open(o))
            .map(|o| fm_num(&o.frontmatter, "snoozed_times").unwrap_or(0.0) as i64)
            .sum();
        // The user's own answer counts as attention: the question does not
        // come back the day after it was answered.
        let last = linked.iter().map(|o| changed(o)).chain(day_of(goal, "reviewed")).max();
        let quiet_days = last.map(|d| (today - d).max(0));
        let age = (today - created(goal)).max(0);
        let asked_recently = day_of(goal, "reviewed").is_some_and(|d| today - d < QUIET_DAYS);

        let question = if asked_recently {
            None
        } else if postponed >= POSTPONED_TIMES {
            Some(format!(
                "Work for \"{}\" has been put off {postponed} times. Is it still the right goal, or is the next step too big?",
                goal.title
            ))
        } else {
            match quiet_days {
                Some(n) if n >= QUIET_DAYS => Some(format!(
                    "Nothing has been recorded for \"{}\" in {n} days. Is the direction changing on purpose?",
                    goal.title
                )),
                None if age >= QUIET_DAYS => Some(format!(
                    "Nothing has been recorded for \"{}\" since it was set {age} days ago. Is it still a goal?",
                    goal.title
                )),
                _ => None,
            }
        };
        out.push(GoalWeek {
            title: goal.title.clone(),
            path: goal.rel_path.clone(),
            open: linked.iter().filter(|o| is_open(o)).count(),
            made_this_week,
            closed_this_week,
            quiet_days,
            postponed,
            question,
        });
    }
    out.sort_by(|a, b| a.title.cmp(&b.title));
    out
}

/// The goals that have a question waiting, for Home.
pub fn goal_questions(workspace: &Path, today: i64) -> Vec<GoalWeek> {
    goal_weeks(workspace, today).into_iter().filter(|g| g.question.is_some()).collect()
}

/// The user's answer to a drift question, written into the goal note:
/// `keep` (still a goal; do not ask again for a while), `pause`, or
/// `let_go`. Nothing but this ever changes a goal.
pub fn answer_goal(workspace: &Path, path: &Path, answer: &str) -> Result<serde_json::Value, String> {
    // The caller may hand over the path in its canonical form.
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let want = canon(path);
    let goal = load_objects(workspace, Some("goal"))
        .into_iter()
        .find(|g| canon(Path::new(&g.path)) == want)
        .ok_or_else(|| "not a goal note (front matter needs `type: goal`)".to_string())?;
    let today = memory::format_date(memory::today_days());
    let status = match answer.trim() {
        "keep" => None,
        "pause" => Some("paused"),
        "let_go" => Some("dropped"),
        other => return Err(format!("unknown answer {other:?}. Use one of: keep, pause, let_go")),
    };
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut changes: Vec<(&str, Option<&str>)> = vec![("reviewed", Some(&today)), ("updated", Some(&today))];
    if let Some(s) = status {
        changes.push(("status", Some(s)));
    }
    memory::update_fm(path, &raw, &changes)?;
    Ok(serde_json::json!({
        "ok": true,
        "path": goal.rel_path,
        "answer": answer.trim(),
        "status": status.unwrap_or("active"),
    }))
}

/// Assemble the review of the 7 days ending today. `now_secs` is only for
/// the file times of captured notes.
pub fn weekly_review(workspace: &Path, today: i64, now_secs: i64) -> WeeklyReview {
    let objects = load_objects(workspace, None);
    let since = today - WEEK_DAYS;
    let this_week = |d: i64| d > since && d <= today;
    let commitments: Vec<&MemoryObject> = objects.iter().filter(|o| o.kind == "commitment").collect();
    let opps: Vec<&MemoryObject> = objects.iter().filter(|o| o.kind == "opportunity").collect();

    let made = commitments
        .iter()
        .filter(|o| this_week(created(o)))
        .map(|o| line(o, format!("Recorded {}.", plain_date(created(o)))))
        .collect();
    let closed = commitments
        .iter()
        .filter(|o| o.status == "done" && this_week(changed(o)))
        .map(|o| line(o, format!("Done {}.", plain_date(changed(o)))))
        .collect();

    // Soonest first, undated last; commitment notes only.
    let loops = open_loops(workspace, today, &LoopFilter::default());
    let late: Vec<&memory::OpenLoop> = loops.iter().filter(|l| l.overdue && l.status != "waiting").collect();
    let past_line = |l: &memory::OpenLoop| Line {
        title: l.title.clone(),
        path: l.path.clone(),
        note: {
            let days = -l.days_until_due.unwrap_or(0);
            format!(
                "{} past its date (was due {}). Still recoverable.",
                plural(days, "day", "days"),
                plain_date(today - days)
            )
        },
    };
    let past_their_date: Vec<Line> = late.iter().map(|l| past_line(l)).collect();
    let waiting_on_you: Vec<Line> = late
        .iter()
        .filter(|l| l.person.is_some())
        .map(|l| {
            let mut item = past_line(l);
            item.note = format!("{} is waiting for this. {}", l.person.as_deref().unwrap_or("Someone"), item.note);
            item
        })
        .collect();

    let found = opps
        .iter()
        .filter(|o| this_week(created(o)))
        .map(|o| line(o, format!("Found {}.", plain_date(created(o)))))
        .collect();
    let acted = opps
        .iter()
        .filter(|o| o.status == "acted" && this_week(changed(o)))
        .map(|o| line(o, format!("Acted on {}.", plain_date(changed(o)))))
        .collect();
    // Still marked live, with a deadline that passed this week.
    let live = opportunities(workspace, today, &OpportunityFilter { include_expired: true, ..Default::default() });
    let lost = live
        .iter()
        .filter(|o| o.days_left.is_some_and(|d| d < 0 && d >= -WEEK_DAYS))
        .map(|o| Line {
            title: o.title.clone(),
            path: o.path.clone(),
            note: format!("Closed {}.", plain_date(today + o.days_left.unwrap_or(0))),
        })
        .collect();

    let goals = goal_weeks_from(&objects, today);
    let (goals_moved, goals_rest): (Vec<GoalWeek>, Vec<GoalWeek>) =
        goals.into_iter().partition(|g| g.made_this_week + g.closed_this_week > 0);
    let goals_quiet: Vec<GoalWeek> = goals_rest.into_iter().filter(|g| g.question.is_some()).collect();

    // The plan: three priorities (what has passed its date first, then what
    // is due soonest), three follow-ups, one opportunity, one thing to drop.
    let by_path = |p: &str| objects.iter().find(|o| o.rel_path == p);
    let drop = loops
        .iter()
        .filter(|l| l.due.is_none() && l.goal.is_none() && l.status != "waiting")
        .filter_map(|l| by_path(&l.path).map(|o| (today - created(o), l)))
        .filter(|(age, _)| *age >= DROP_AFTER_DAYS)
        .max_by_key(|(age, _)| *age)
        .map(|(age, l)| Line {
            title: l.title.clone(),
            path: l.path.clone(),
            note: format!("Open for {age} days with no date and no goal. Decide whether it still matters."),
        });
    let priorities = loops
        .iter()
        .filter(|l| l.status != "waiting" && drop.as_ref().is_none_or(|d| d.path != l.path))
        .take(3)
        .map(|l| Line {
            title: l.title.clone(),
            path: l.path.clone(),
            note: match l.days_until_due {
                Some(d) if d < 0 => format!("{} past its date.", plural(-d, "day", "days")),
                Some(0) => "Due today.".into(),
                Some(d) => format!("Due in {}, {}.", plural(d, "day", "days"), plain_date(today + d)),
                None => "No date set.".into(),
            },
        })
        .collect();
    let mut owed: Vec<(i64, &memory::OpenLoop)> = loops
        .iter()
        .filter(|l| l.status == "waiting")
        .map(|l| (by_path(&l.path).map(|o| today - created(o)).unwrap_or(0), l))
        .collect();
    owed.sort_by(|a, b| b.0.cmp(&a.0));
    let follow_ups = owed
        .iter()
        .take(3)
        .map(|(age, l)| Line {
            title: l.title.clone(),
            path: l.path.clone(),
            note: format!(
                "{} owes you this, recorded {} ago. Send a one-line reminder.",
                l.person.as_deref().unwrap_or("Someone"),
                plural(*age, "day", "days")
            ),
        })
        .collect();
    let opportunity = live.iter().find(|o| !o.expired).map(|o| Line {
        title: o.title.clone(),
        path: o.path.clone(),
        note: match o.days_left {
            Some(d) => format!("Closes in {}, {}.", plural(d, "day", "days"), plain_date(today + d)),
            None => "No deadline.".into(),
        },
    });

    let recent = crate::recent::recent_notes(workspace, now_secs, WEEK_DAYS, 12);
    let (y, _, _) = memory::civil_from_days(today);
    WeeklyReview {
        to: memory::format_date(today),
        from: memory::format_date(since + 1),
        day: format!("{} {y}", plain_date(today)),
        captured: recent.notes.iter().map(|n| n.path.clone()).collect(),
        captured_more: recent.more,
        made,
        closed,
        past_their_date,
        open_commitments: loops.len(),
        found,
        acted,
        lost,
        goals_moved,
        goals_quiet,
        waiting_on_you,
        plan: Plan { priorities, follow_ups, opportunity, drop },
    }
}

pub(crate) fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name)
}

fn push_lines(out: &mut String, label: &str, lines: &[Line]) {
    if lines.is_empty() {
        return;
    }
    if !label.is_empty() {
        out.push_str(&format!("{label}\n"));
    }
    for l in lines {
        out.push_str(&format!("- **{}**: {} Source: [[{}]]\n", l.title, l.note, stem(&l.path)));
    }
    out.push('\n');
}

/// The review as Markdown: what is saved to `brain/reviews/`, and what a
/// model is given to reword. Every item carries its source.
pub fn review_markdown(r: &WeeklyReview) -> String {
    let mut out = format!("# Weekly review, the 7 days to {}\n\n", r.day);
    let nothing = r.captured.is_empty()
        && r.made.is_empty()
        && r.closed.is_empty()
        && r.open_commitments == 0
        && r.found.is_empty()
        && r.acted.is_empty()
        && r.lost.is_empty()
        && r.goals_moved.is_empty()
        && r.goals_quiet.is_empty();
    if nothing {
        out.push_str("Nothing was recorded this week, and nothing is open.\n");
        return out;
    }

    if !r.captured.is_empty() {
        out.push_str("## Captured this week\n\n");
        let names: Vec<String> = r.captured.iter().map(|p| format!("[[{}]]", stem(p))).collect();
        out.push_str(&format!(
            "{} changed: {}{}\n\n",
            plural((r.captured.len() + r.captured_more) as i64, "note", "notes"),
            names.join(", "),
            if r.captured_more > 0 { format!(", and {} more", r.captured_more) } else { String::new() }
        ));
    }

    out.push_str("## Commitments\n\n");
    out.push_str(&format!(
        "Made {} · closed {} · still open {} · past their date {}\n\n",
        r.made.len(),
        r.closed.len(),
        r.open_commitments,
        r.past_their_date.len()
    ));
    push_lines(&mut out, "Closed:", &r.closed);
    push_lines(&mut out, "Made:", &r.made);
    push_lines(&mut out, "Past their date:", &r.past_their_date);

    if !(r.found.is_empty() && r.acted.is_empty() && r.lost.is_empty()) {
        out.push_str("## Opportunities\n\n");
        push_lines(&mut out, "Found:", &r.found);
        push_lines(&mut out, "Acted on:", &r.acted);
        push_lines(&mut out, "Closed without a decision:", &r.lost);
    }

    if !r.goals_moved.is_empty() {
        out.push_str("## Goals that moved\n\n");
        for g in &r.goals_moved {
            out.push_str(&format!(
                "- **{}**: {} made, {} closed, {} open. Source: [[{}]]\n",
                g.title,
                g.made_this_week,
                g.closed_this_week,
                g.open,
                stem(&g.path)
            ));
        }
        out.push('\n');
    }
    if !r.goals_quiet.is_empty() {
        out.push_str("## Goals that got no attention\n\n");
        for g in &r.goals_quiet {
            out.push_str(&format!(
                "- **{}**: {} Source: [[{}]]\n",
                g.title,
                g.question.as_deref().unwrap_or_default(),
                stem(&g.path)
            ));
        }
        out.push('\n');
    }
    if !r.waiting_on_you.is_empty() {
        out.push_str("## People waiting on a reply\n\n");
        push_lines(&mut out, "", &r.waiting_on_you);
    }

    let p = &r.plan;
    if !(p.priorities.is_empty() && p.follow_ups.is_empty() && p.opportunity.is_none() && p.drop.is_none()) {
        out.push_str("## Plan for next week\n\n");
        push_lines(&mut out, "Priorities:", &p.priorities);
        push_lines(&mut out, "Follow-ups:", &p.follow_ups);
        if let Some(o) = &p.opportunity {
            push_lines(&mut out, "One opportunity to act on:", std::slice::from_ref(o));
        }
        if let Some(d) = &p.drop {
            push_lines(&mut out, "One thing you could drop:", std::slice::from_ref(d));
        }
    }
    out.trim_end().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // Tuesday 1 Dec 2026.
    fn today() -> i64 {
        parse_date("2026-12-01").unwrap()
    }
    fn day(offset: i64) -> String {
        memory::format_date(today() + offset)
    }
    fn vault(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "prodigy-review-{label}-{}-{}",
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
    fn note(kind: &str, title: &str, fields: &str) -> String {
        format!("---\ntype: {kind}\ntitle: \"{title}\"\n{fields}\n---\n# {title}\n")
    }

    fn week_vault() -> PathBuf {
        let v = vault("week");
        put(&v, "brain/goals/launch-the-beta.md", &note("goal", "Launch the beta", &format!("status: active\ncreated: {}", day(-60))));
        put(&v, "brain/goals/publish-the-guide.md", &note("goal", "Publish the guide", &format!("status: active\ncreated: {}", day(-60))));
        put(&v, "brain/goals/learn-piano.md", &note("goal", "Learn piano", &format!("status: active\ncreated: {}", day(-3))));
        // Made and closed this week, for the beta.
        put(&v, "brain/commitments/pricing.md", &note("commitment", "Draft the pricing page",
            &format!("status: done\ngoal: \"[[Launch the beta]]\"\ncreated: {}\nupdated: {}", day(-5), day(-1))));
        // Past its date, to a person.
        put(&v, "brain/commitments/deck.md", &note("commitment", "Send Anna the deck",
            &format!("status: open\ndue: {}\nperson: \"[[Anna]]\"\ncreated: {}", day(-12), day(-15))));
        // Due soon.
        put(&v, "brain/commitments/jonas.md", &note("commitment", "Reply to Jonas",
            &format!("status: open\ndue: {}\ncreated: {}", day(1), day(-1))));
        // Someone owes the user.
        put(&v, "brain/commitments/contract.md", &note("commitment", "Ben sends the contract",
            &format!("status: waiting\nperson: \"[[Ben]]\"\ncreated: {}", day(-9))));
        // Old and attached to nothing.
        put(&v, "brain/commitments/bookshelf.md", &note("commitment", "Reorganise the bookshelf",
            &format!("status: open\ncreated: {}", day(-40))));
        // The guide: one open item, untouched for 23 days.
        put(&v, "brain/commitments/outline.md", &note("commitment", "Outline chapter two",
            &format!("status: open\ngoal: \"[[publish-the-guide]]\"\ncreated: {}", day(-23))));
        put(&v, "brain/opportunities/grant.md", &note("opportunity", "Founder grant",
            &format!("status: active\ndeadline: {}\nvalue: 8\neffort: 4\ncreated: {}", day(5), day(-2))));
        put(&v, "brain/opportunities/fair.md", &note("opportunity", "Small press fair",
            &format!("status: active\ndeadline: {}\ncreated: {}", day(-2), day(-20))));
        v
    }

    #[test]
    fn the_week_is_counted_from_the_notes() {
        let v = week_vault();
        let r = weekly_review(&v, today(), 0);
        fn titles(ls: &[Line]) -> Vec<&str> {
            ls.iter().map(|l| l.title.as_str()).collect()
        }
        assert_eq!((r.from.as_str(), r.to.as_str(), r.day.as_str()), ("2026-11-25", "2026-12-01", "Tuesday 1 Dec 2026"));
        let mut made = titles(&r.made);
        made.sort();
        assert_eq!(made, vec!["Draft the pricing page", "Reply to Jonas"]);
        assert_eq!(titles(&r.closed), vec!["Draft the pricing page"]);
        assert_eq!(r.open_commitments, 5);
        assert_eq!(titles(&r.past_their_date), vec!["Send Anna the deck"]);
        assert_eq!(r.past_their_date[0].note, "12 days past its date (was due Thursday 19 Nov). Still recoverable.");
        assert_eq!(r.waiting_on_you[0].note, "Anna is waiting for this. 12 days past its date (was due Thursday 19 Nov). Still recoverable.");
        assert_eq!(titles(&r.found), vec!["Founder grant"]);
        assert_eq!(titles(&r.lost), vec!["Small press fair"]);
        assert_eq!(r.lost[0].note, "Closed Sunday 29 Nov.");

        // The plan: what has passed its date first, then the soonest; the
        // one to drop is not also a priority.
        assert_eq!(titles(&r.plan.priorities), vec!["Send Anna the deck", "Reply to Jonas", "Outline chapter two"]);
        assert_eq!(r.plan.follow_ups[0].note, "Ben owes you this, recorded 9 days ago. Send a one-line reminder.");
        assert_eq!(r.plan.opportunity.as_ref().unwrap().note, "Closes in 5 days, Sunday 6 Dec.");
        assert_eq!(r.plan.drop.as_ref().unwrap().title, "Reorganise the bookshelf");
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn a_drifting_goal_gets_a_question_and_only_the_answer_changes_it() {
        let v = week_vault();
        let r = weekly_review(&v, today(), 0);
        assert_eq!(r.goals_moved.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), vec!["Launch the beta"]);
        assert_eq!((r.goals_moved[0].made_this_week, r.goals_moved[0].closed_this_week), (1, 1));
        // The guide is asked about. The piano goal is three days old: too soon.
        assert_eq!(r.goals_quiet.len(), 1);
        assert_eq!(
            r.goals_quiet[0].question.as_deref(),
            Some("Nothing has been recorded for \"Publish the guide\" in 23 days. Is the direction changing on purpose?")
        );
        assert_eq!(goal_questions(&v, today()).len(), 1);

        // Put off three times: a different question.
        put(&v, "brain/commitments/outline.md", &note("commitment", "Outline chapter two",
            &format!("status: snoozed\nsnooze_until: {}\nsnoozed_times: 3\ngoal: \"[[publish-the-guide]]\"\ncreated: {}\nupdated: {}", day(1), day(-23), day(0))));
        let q = goal_questions(&v, today());
        assert_eq!(
            q[0].question.as_deref(),
            Some("Work for \"Publish the guide\" has been put off 3 times. Is it still the right goal, or is the next step too big?")
        );

        // "Still a goal": nothing but a date is written, and the question rests.
        let path = v.join("brain/goals/publish-the-guide.md");
        let out = answer_goal(&v, &path, "keep").unwrap();
        assert_eq!(out["status"], "active");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("status: active") && raw.contains("reviewed: "), "{raw}");
        assert!(goal_questions(&v, memory::today_days()).is_empty());

        // "Let it go" takes it out of the active goals.
        answer_goal(&v, &path, "let_go").unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("status: dropped"));
        assert!(weekly_review(&v, today(), 0).goals_quiet.is_empty());
        assert!(answer_goal(&v, &path, "delete").is_err());
        assert!(answer_goal(&v, &v.join("brain/commitments/deck.md"), "keep").is_err());
        let _ = std::fs::remove_dir_all(&v);
    }

    #[test]
    fn the_note_cites_every_item_and_never_blames() {
        let v = week_vault();
        let md = review_markdown(&weekly_review(&v, today(), 0));
        assert!(md.starts_with("# Weekly review, the 7 days to Tuesday 1 Dec 2026\n"), "{md}");
        for heading in [
            "## Commitments",
            "## Opportunities",
            "## Goals that moved",
            "## Goals that got no attention",
            "## People waiting on a reply",
            "## Plan for next week",
        ] {
            assert!(md.contains(heading), "missing {heading}: {md}");
        }
        assert!(md.contains("Made 2 · closed 1 · still open 5 · past their date 1"), "{md}");
        assert!(md.contains("- **Launch the beta**: 1 made, 1 closed, 0 open. Source: [[launch-the-beta]]"), "{md}");
        assert!(md.contains("One thing you could drop:\n- **Reorganise the bookshelf**: Open for 40 days"), "{md}");
        let items = md.lines().filter(|l| l.starts_with("- **")).count();
        assert_eq!(md.matches("Source: [[").count(), items, "every item cites its note: {md}");
        let lower = md.to_lowercase();
        for banned in ["overdue", "you failed", "behind", "forgot", "ignored", "!"] {
            assert!(!lower.contains(banned), "the review must not say {banned:?}: {md}");
        }

        let empty = vault("empty");
        assert_eq!(
            review_markdown(&weekly_review(&empty, today(), 0)),
            "# Weekly review, the 7 days to Tuesday 1 Dec 2026\n\nNothing was recorded this week, and nothing is open.\n"
        );
        let _ = std::fs::remove_dir_all(&v);
        let _ = std::fs::remove_dir_all(&empty);
    }
}
