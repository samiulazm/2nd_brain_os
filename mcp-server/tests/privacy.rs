//! Private notes, driven through the real binary over stdio.
//!
//! A note marked `ai: never`, or inside a folder listed in
//! `.solomd/privacy.json`, must not appear in any reply: not listed, not
//! searched, not read, not linked from, not written over.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("solomd-mcp-private-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn put(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, content).unwrap();
}

/// `initialize`, then one `tools/call` per `(name, args)`; the response
/// frames in order.
fn call(workspace: &Path, calls: &[(&str, serde_json::Value)]) -> Vec<serde_json::Value> {
    let mut child = Command::new(PathBuf::from(env!("CARGO_BIN_EXE_solomd-mcp")))
        .arg("--workspace")
        .arg(workspace)
        .arg("--allow-write")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn solomd-mcp");
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{"protocolVersion":"2025-11-25","capabilities":{{}},"clientInfo":{{"name":"privacy","version":"0"}}}}}}"#).unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#).unwrap();
    for (i, (name, args)) in calls.iter().enumerate() {
        let req = serde_json::json!({
            "jsonrpc": "2.0", "id": i + 1, "method": "tools/call",
            "params": { "name": name, "arguments": args }
        });
        writeln!(stdin, "{req}").unwrap();
    }
    drop(stdin);
    let mut by_id = std::collections::HashMap::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            if let Some(id) = v.get("id").and_then(|i| i.as_i64()) {
                by_id.insert(id, v);
            }
        }
    }
    let _ = child.wait();
    (1..=calls.len() as i64)
        .map(|id| by_id.remove(&id).unwrap_or_else(|| panic!("no response for id {id}")))
        .collect()
}

/// A reply as text, whether it is a result or an error.
fn text(frame: &serde_json::Value) -> String {
    frame.to_string()
}

fn is_error(frame: &serde_json::Value) -> bool {
    frame.get("error").is_some() || frame.pointer("/result/isError").and_then(|b| b.as_bool()) == Some(true)
}

#[test]
fn private_notes_never_appear_in_a_reply() {
    let ws = fresh_dir("all");
    put(&ws, "Daily/monday.md", "# Monday\n\nZebracorn meeting with [[diary]] and [[checkup]].\n- [ ] Call the bank\n#work\n");
    put(&ws, "Daily/diary.md", "---\nai: never\n---\n# Diary\n\nZebracorn is what I call my fear. See [[monday]].\n- [ ] Book the clinic\n#secret-tag\n");
    put(&ws, "Health/checkup.md", "# Checkup\n\nZebracorn results came back. See [[monday]].\n- [ ] Refill the prescription\n#health-tag\n");
    put(&ws, ".solomd/privacy.json", r#"{"exclude": ["Health"]}"#);

    use serde_json::json as j;
    let frames = call(&ws, &[
        ("list_notes", j!({})),
        ("search", j!({"query": "Zebracorn"})),
        ("get_backlinks", j!({"note_name": "monday"})),
        ("list_tags", j!({})),
        ("list_tasks", j!({})),
        ("list_open_loops", j!({"include_tasks": true})),
        ("build_context_pack", j!({"topic": "Zebracorn"})),
        ("read_note", j!({"path": "Daily/monday.md"})),
    ]);
    for (i, frame) in frames.iter().enumerate() {
        let t = text(frame);
        assert!(!is_error(frame), "call {i} failed: {t}");
        for leak in ["diary.md", "checkup.md", "my fear", "results came back", "Book the clinic", "Refill the prescription", "secret-tag", "health-tag"] {
            assert!(!t.contains(leak), "call {i} leaked {leak:?}: {t}");
        }
    }
    // The open note is still fully there.
    assert!(text(&frames[0]).contains("monday.md"));
    assert!(text(&frames[1]).contains("Zebracorn meeting"));
    assert!(text(&frames[4]).contains("Call the bank"));

    // Asked for by name, a private note is refused, whichever tool asks.
    let frames = call(&ws, &[
        ("read_note", j!({"path": "Daily/diary.md"})),
        ("read_note", j!({"path": "Health/checkup.md"})),
        ("get_outline", j!({"path": "Daily/diary.md"})),
        ("append_to_note", j!({"path": "Daily/diary.md", "content": "x"})),
        ("write_note", j!({"path": "Daily/diary.md", "content": "x", "allow_overwrite": true})),
        ("write_note", j!({"path": "Health/new.md", "content": "x"})),
        ("list_notes", j!({"folder": "Health"})),
    ]);
    for (i, frame) in frames.iter().take(6).enumerate() {
        let t = text(frame);
        assert!(is_error(frame), "call {i} should have been refused: {t}");
        assert!(t.contains("private"), "call {i}: {t}");
        assert!(!t.contains("my fear") && !t.contains("results came back"), "call {i} leaked: {t}");
    }
    assert!(!text(&frames[6]).contains("checkup"), "{}", text(&frames[6]));
    assert_eq!(std::fs::read_to_string(ws.join("Daily/diary.md")).unwrap().matches("my fear").count(), 1, "the private note was not touched");
    assert!(!ws.join("Health/new.md").exists());
    let _ = std::fs::remove_dir_all(&ws);
}

/// People, through the binary: a commitment that names someone new makes
/// their note, and a brief about them never draws on a private note.
#[test]
fn a_person_gets_a_note_and_a_brief() {
    let ws = fresh_dir("people");
    put(&ws, "Daily/monday.md", "# Monday\n\nBen said he will send the contract.\n");
    put(&ws, "Daily/diary.md", "---\nai: never\n---\n# Diary\n\nBen worries me, between us.\n");

    use serde_json::json as j;
    let frames = call(&ws, &[
        ("create_commitment", j!({
            "title": "Ben sends the contract", "person": "Ben", "waiting": true,
            "source": "Daily/monday.md", "source_quote": "Ben said he will send the contract."
        })),
    ]);
    // The server answers calls as they come in, so the reads go in a second
    // session, after the note exists.
    let created = frames[0].clone();
    let mut frames = vec![created];
    frames.extend(call(&ws, &[
        ("list_people", j!({})),
        ("get_person_brief", j!({"name": "Ben"})),
        ("get_person_brief", j!({"name": "Zed"})),
    ]));
    assert!(!is_error(&frames[0]), "{}", text(&frames[0]));
    assert!(text(&frames[0]).contains("brain/people/ben.md"), "{}", text(&frames[0]));
    let raw = std::fs::read_to_string(ws.join("brain/people/ben.md")).unwrap();
    assert!(raw.contains("type: person") && raw.contains("# Ben"), "{raw}");

    assert!(text(&frames[1]).contains("they_owe"), "{}", text(&frames[1]));
    let brief = text(&frames[2]);
    assert!(!is_error(&frames[2]), "{brief}");
    assert!(brief.contains("Ben owes you") && brief.contains("Ben sends the contract") && brief.contains("Daily/monday.md"), "{brief}");
    assert!(!brief.contains("worries me") && !brief.contains("diary"), "a private note leaked: {brief}");
    assert!(is_error(&frames[3]) && text(&frames[3]).contains("nothing on record about Zed"), "{}", text(&frames[3]));
    let _ = std::fs::remove_dir_all(&ws);
}
