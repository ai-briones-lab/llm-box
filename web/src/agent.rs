// SPDX-License-Identifier: GPL-3.0-or-later
//! One Pi process per project in RPC mode (JSON lines on stdin/stdout), shared by every open
//! page: commands from any page go to its stdin, every record it prints goes to all pages.

use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Notify, broadcast, mpsc},
};

use crate::{App, llama, sessions};

/// What a page may ask Pi. Anything else (bash, extension UI answers, session files) is refused.
pub const ALLOWED: &[&str] = &[
    "prompt",
    "steer",
    "follow_up",
    "abort",
    "get_messages",
    "get_state",
    "set_model",
    "set_thinking_level",
    "get_available_models",
    "new_session",
    "compact",
    "get_session_stats",
    "switch_session",
];

/// A page's command as it goes to Pi. `switch_session` names a file of the project's sessions
/// folder (`session`), never a path: Pi would open any file it is given.
pub fn check(text: &str, sessions_dir: &str) -> Result<Value, String> {
    let mut v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    if !ALLOWED.contains(&kind) {
        return Err(format!("command '{kind}' is not allowed from the page"));
    }
    if kind == "switch_session" {
        let file = v.get("session").and_then(Value::as_str).unwrap_or("");
        if !sessions::valid_file(file) {
            return Err(format!("'{file}' is not a conversation of this project"));
        }
        let mut cmd = json!({"type": kind, "sessionPath": format!("{sessions_dir}/{file}")});
        if let Some(id) = v.get("id") {
            cmd["id"] = id.clone();
        }
        v = cmd;
    }
    Ok(v)
}

pub struct Agent {
    pub events: broadcast::Sender<String>,
    input: mpsc::Sender<String>,
    /// Pi's sessions folder as Pi sees it (in the container, or on this machine).
    sessions_dir: String,
    status: Mutex<String>,
    kill: Notify,
}

impl Agent {
    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, pi: &str, detail: &str) {
        let line = status_line(pi, detail);
        *self.status.lock().unwrap() = line.clone();
        let _ = self.events.send(line);
    }

    /// Checks a page's command and queues it for Pi. The error is for that page only.
    pub async fn send(&self, text: &str) -> Result<(), String> {
        let v = check(text, &self.sessions_dir)?;
        self.input
            .send(v.to_string())
            .await
            .map_err(|_| "the agent has stopped".to_string())
    }
}

pub fn status_line(pi: &str, detail: &str) -> String {
    json!({"type": "llmbox_status", "pi": pi, "detail": detail}).to_string()
}

pub fn is_exit_status(line: &str) -> bool {
    line.starts_with(r#"{"type":"llmbox_status""#) && line.contains(r#""pi":"exited""#)
}

#[derive(Default)]
pub struct Agents {
    running: Mutex<HashMap<String, Arc<Agent>>>,
}

impl Agents {
    /// The project's agent, started if it is not running.
    pub fn get_or_start(&self, app: &Arc<App>, project: &str) -> Arc<Agent> {
        let mut map = self.running.lock().unwrap();
        if let Some(a) = map.get(project) {
            return a.clone();
        }
        let (events, _) = broadcast::channel(8192);
        let (input, rx) = mpsc::channel(256);
        let agent = Arc::new(Agent {
            events,
            input,
            sessions_dir: format!("{}/sessions", app.runtime.agent_dir(&app.store, project)),
            status: Mutex::new(status_line("starting", "")),
            kill: Notify::new(),
        });
        map.insert(project.to_string(), agent.clone());
        tokio::spawn(run(app.clone(), project.to_string(), agent.clone(), rx));
        agent
    }

    pub fn stop(&self, project: &str) {
        if let Some(a) = self.running.lock().unwrap().remove(project) {
            a.kill.notify_one();
        }
    }

    fn forget(&self, project: &str, agent: &Arc<Agent>) {
        let mut map = self.running.lock().unwrap();
        if map.get(project).is_some_and(|a| Arc::ptr_eq(a, agent)) {
            map.remove(project);
        }
    }
}

async fn run(app: Arc<App>, project: String, agent: Arc<Agent>, rx: mpsc::Receiver<String>) {
    let detail = match run_pi(&app, &project, &agent, rx).await {
        Ok(d) => d,
        Err(e) => e.to_string(),
    };
    agent.set_status("exited", &detail);
    app.agents.forget(&project, &agent);
}

async fn run_pi(
    app: &Arc<App>,
    project: &str,
    agent: &Arc<Agent>,
    mut rx: mpsc::Receiver<String>,
) -> std::io::Result<String> {
    agent.set_status("starting", "starting the container");
    app.runtime.ensure_running(&app.store, project).await?;
    let models = llama::models(&app.router).await.unwrap_or_else(|e| {
        eprintln!("[{project}] router model list failed: {e}");
        vec![]
    });
    llama::write_agent_config(
        &app.store.agent_dir(project),
        &app.runtime.router_for_agent(),
        &models,
        app.default_model.as_deref(),
    )?;
    let agent_dir = app.runtime.agent_dir(&app.store, project);
    let mut argv = app.pi.clone();
    argv.extend(
        ["--mode", "rpc", "--continue", "--session-dir"]
            .map(String::from)
            .into_iter()
            .chain([format!("{agent_dir}/sessions")]),
    );
    let env = vec![
        ("PI_CODING_AGENT_DIR".to_string(), agent_dir),
        ("PI_OFFLINE".to_string(), "1".to_string()),
    ];
    let spec = app.runtime.exec(&app.store, project, &argv, &env, false)?;
    let mut child = spec
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    agent.set_status("running", "");

    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");

    let writer = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if stdin
                .write_all(format!("{line}\n").as_bytes())
                .await
                .is_err()
                || stdin.flush().await.is_err()
            {
                break;
            }
        }
    });
    let events = agent.events.clone();
    let reader = tokio::spawn(async move {
        // Records end with LF only: a line reader that also splits on U+2028 would break JSON.
        let mut r = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while matches!(buf.last(), Some(b'\n' | b'\r')) {
                        buf.pop();
                    }
                    if !buf.is_empty() {
                        let _ = events.send(String::from_utf8_lossy(&buf).into_owned());
                    }
                }
            }
        }
    });
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let tail2 = tail.clone();
    let name = project.to_string();
    let errors = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            eprintln!("[{name}] pi: {line}");
            let mut t = tail2.lock().unwrap();
            t.push_back(line);
            if t.len() > 5 {
                t.pop_front();
            }
        }
    });

    let status = tokio::select! {
        s = child.wait() => s?,
        _ = agent.kill.notified() => {
            let _ = child.start_kill();
            child.wait().await?
        }
    };
    writer.abort();
    let _ = reader.await;
    let _ = errors.await;
    let tail: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
    Ok(format!(
        "{status}{}{}",
        if tail.is_empty() { "" } else { ": " },
        tail.join(" | ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_session_takes_a_file_of_the_sessions_folder() {
        let v = check(
            r#"{"type":"switch_session","id":"r1","session":"2026_x.jsonl","sessionPath":"/etc/passwd"}"#,
            "/agent/sessions",
        )
        .unwrap();
        assert_eq!(
            v,
            json!({"type": "switch_session", "id": "r1", "sessionPath": "/agent/sessions/2026_x.jsonl"})
        );
        for bad in [
            r#"{"type":"switch_session","session":"../key.jsonl"}"#,
            r#"{"type":"switch_session","sessionPath":"/etc/passwd"}"#,
            r#"{"type":"bash","command":"ls"}"#,
        ] {
            assert!(check(bad, "/agent/sessions").is_err(), "{bad}");
        }
        assert_eq!(
            check(r#"{"type":"abort"}"#, "/s").unwrap(),
            json!({"type": "abort"})
        );
    }
}
