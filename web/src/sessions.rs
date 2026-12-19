// SPDX-License-Identifier: GPL-3.0-or-later
//! A project's earlier conversations: Pi's session files (JSON lines), listed for the page so it
//! can reopen one. The page names a file; only a plain file name in the sessions folder is taken.

use std::{io, path::Path, time::UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;

#[derive(Debug, PartialEq, Serialize)]
pub struct Session {
    /// File name in the sessions folder, what the page sends back to reopen it.
    pub file: String,
    /// Name given with set_session_name, if any.
    pub name: Option<String>,
    /// The first thing the human wrote, cut to 120 characters.
    pub first: String,
    /// Start of the conversation, as Pi wrote it (ISO 8601).
    pub started: String,
    /// Last change, seconds since 1970.
    pub modified: u64,
    /// Messages from the human.
    pub messages: usize,
}

/// A session file name as Pi makes them (`<time>_<uuid>.jsonl`): no folder, no hidden file.
pub fn valid_file(name: &str) -> bool {
    name.len() <= 200
        && name.ends_with(".jsonl")
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn read_one(path: &Path, cwd: &str) -> io::Result<Option<Session>> {
    let text = std::fs::read_to_string(path)?;
    let mut s = Session {
        file: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        name: None,
        first: String::new(),
        started: String::new(),
        modified: std::fs::metadata(path)?
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        messages: 0,
    };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("session") => {
                // Pi refuses to reopen a conversation held in another folder.
                if v["cwd"].as_str().is_some_and(|c| c != cwd) {
                    return Ok(None);
                }
                s.started = v["timestamp"].as_str().unwrap_or("").to_string();
            }
            Some("session_info") => {
                s.name = v["name"].as_str().map(String::from);
            }
            Some("message") if v["message"]["role"] == "user" => {
                s.messages += 1;
                if s.first.is_empty() {
                    let t = text_of(&v["message"]["content"]);
                    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
                    s.first = t.chars().take(120).collect();
                }
            }
            _ => {}
        }
    }
    // A conversation opened and left without a message is not worth listing.
    Ok((s.messages > 0).then_some(s))
}

/// The conversations in `dir` held in the folder `cwd` (as Pi sees it), the most recent first.
/// A missing folder is an empty list.
pub fn list(dir: &Path, cwd: &str) -> io::Result<Vec<Session>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !valid_file(&name) || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(Some(s)) = read_one(&e.path(), cwd) {
            out.push(s);
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.file.cmp(&a.file)));
    Ok(out)
}

/// After the project's folder moved (a rename with the local runtime): the conversations held
/// in `from` are rewritten to say `to`, or Pi would refuse to reopen them.
pub fn move_cwd(dir: &Path, from: &str, to: &str) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !valid_file(&name) || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let path = e.path();
        let text = std::fs::read_to_string(&path)?;
        let (first, rest) = text.split_once('\n').unwrap_or((&text, ""));
        let Ok(mut header) = serde_json::from_str::<Value>(first) else {
            continue;
        };
        if header["type"] != "session" || header["cwd"] != from {
            continue;
        }
        header["cwd"] = to.into();
        let tmp = dir.join(format!(".{name}.tmp"));
        std::fs::write(&tmp, format!("{header}\n{rest}"))?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_folder_keeps_its_conversations() {
        let dir = tempfile::tempdir().unwrap();
        let msg = r#"{"type":"message","message":{"role":"user","content":"hi /old"}}"#;
        let held = |cwd: &str| {
            format!(
                "{{\"type\":\"session\",\"version\":3,\"id\":\"a\",\"timestamp\":\"t\",\"cwd\":\"{cwd}\"}}\n{msg}\n"
            )
        };
        std::fs::write(dir.path().join("a.jsonl"), held("/old")).unwrap();
        std::fs::write(dir.path().join("b.jsonl"), held("/elsewhere")).unwrap();
        move_cwd(dir.path(), "/old", "/new").unwrap();
        assert_eq!(list(dir.path(), "/new").unwrap().len(), 1);
        let a = std::fs::read_to_string(dir.path().join("a.jsonl")).unwrap();
        assert!(a.ends_with(&format!("\n{msg}\n")), "rest kept: {a}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("b.jsonl")).unwrap(),
            held("/elsewhere")
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            2,
            "no temp file left"
        );
        move_cwd(&dir.path().join("missing"), "/old", "/new").unwrap();
    }

    #[test]
    fn file_names() {
        assert!(valid_file(
            "2026-12-18T11-03-01-150Z_01a288d1-cf1a-74dd-9805-a8472613a7ff.jsonl"
        ));
        for bad in [
            "../x.jsonl",
            "a/b.jsonl",
            ".hidden.jsonl",
            "x.json",
            "x .jsonl",
            "",
        ] {
            assert!(!valid_file(bad), "{bad}");
        }
    }

    #[test]
    fn lists_conversations_with_their_first_message() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(
            t.path().join("2026-01-01T10-00-00-000Z_a.jsonl"),
            concat!(
                r#"{"type":"session","version":3,"id":"a","timestamp":"2026-01-01T10:00:00.000Z","cwd":"/work"}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":[{"type":"text","text":"Make  a\nweb page"}]}}"#,
                "\n",
                r#"{"type":"message","message":{"role":"assistant","content":[]}}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":"thanks"}}"#,
                "\n",
                r#"{"type":"session_info","name":"Site"}"#,
                "\nnot json\n"
            ),
        )
        .unwrap();
        std::fs::write(
            t.path().join("2026-01-02T10-00-00-000Z_b.jsonl"),
            r#"{"type":"session","version":3,"id":"b","timestamp":"2026-01-02T10:00:00.000Z"}"#,
        )
        .unwrap();
        std::fs::write(
            t.path().join("2026-01-03T10-00-00-000Z_c.jsonl"),
            concat!(
                r#"{"type":"session","version":3,"id":"c","timestamp":"2026-01-03T10:00:00.000Z","cwd":"/elsewhere"}"#,
                "\n",
                r#"{"type":"message","message":{"role":"user","content":"hi"}}"#,
            ),
        )
        .unwrap();
        std::fs::write(t.path().join("notes.txt"), "x").unwrap();
        let l = list(t.path(), "/work").unwrap();
        assert_eq!(
            l.len(),
            1,
            "the empty conversation, one held in another folder and other files are left out"
        );
        assert_eq!(l[0].file, "2026-01-01T10-00-00-000Z_a.jsonl");
        assert_eq!(l[0].first, "Make a web page");
        assert_eq!(l[0].name.as_deref(), Some("Site"));
        assert_eq!(l[0].started, "2026-01-01T10:00:00.000Z");
        assert_eq!(l[0].messages, 2);
        assert!(list(&t.path().join("missing"), "/work").unwrap().is_empty());
    }
}
