// SPDX-License-Identifier: GPL-3.0-or-later
//! History and rewind: every project is a Git repository. After each answer that changed
//! something in the project's folder the server makes one commit, named after the person's
//! message; what changed outside an answer (the terminal, by hand) is committed before the
//! next answer starts. The page lists the commits, shows what each changed, and puts the
//! folder back as it was at any of them: as a new commit, so that nothing is ever lost and
//! going forward again is one more step back. Conversations are not part of it.
//!
//! The project's agent writes anything it likes into the project's folder, so nothing there
//! is trusted, and Git's own data is kept where the project cannot reach it:
//! - The repository is `history/git` in the server's folder for the project, beside its
//!   settings: never inside the project's folder, never mounted in the project's container.
//!   A bare repository with one branch, `main`.
//! - With containers, Git never runs on the box itself. It runs in a second container of the
//!   project (`llmbox-_history-NAME`, made from the box's image, which holds Git): no network,
//!   and nothing mounted but the project's folder and its history. A link in the project
//!   that points outside it points nowhere there, also when it is swapped in while Git reads
//!   or writes. The worst a project could do is spoil its own history.
//! - Git is run by `history.sh` with the repository and the work tree given by name, no
//!   configuration but the repository's own and fixed options, no hooks, no filters, no
//!   conversion of file contents, no external diff, no pager and no prompt. A `.git` in the
//!   project (the person's clone, the agent's `git init`) is never read, used or changed;
//!   the files around it are saved as plain files.
//! - One call at a time for a project, and a time limit on each: an answer never waits for
//!   its commit, and a message waits a few seconds at most for the commit before it.

use std::{
    collections::{HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{io::AsyncReadExt, process::Command};

use crate::{
    App,
    accounts::{Person, Who},
    agent::Agent,
    io_error,
    permissions::Permission,
    projects::is_chat,
    refused,
    runtime::{Podman, Runtime, WORK_DIR_IN_CONTAINER},
    text, to_the_end,
};

const SCRIPT: &str = include_str!("history.sh");

/// With more files than this outside its `.gitignore`, a project's history is not saved.
const MAX_FILES: u64 = 100_000;
/// How long a message waits for the commit of what changed before it; the commit goes on.
const BEFORE_WAIT: Duration = Duration::from_secs(8);
const SAVE_LIMIT: Duration = Duration::from_secs(120);
const READ_LIMIT: Duration = Duration::from_secs(60);
const REWIND_LIMIT: Duration = Duration::from_secs(300);
/// The most of one commit's changes the page is given, in bytes.
const MAX_DIFF: usize = 400_000;
/// The commits of one page of the list.
const PAGE: u64 = 50;
/// With this many loose objects the history is packed.
const PACK_AT: u64 = 2000;
/// The most a call may answer.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;

const HISTORY_IN_CONTAINER: &str = "/history";
const KEEP_IN_CONTAINER: &str = "/tmp/used";
/// `_` is in no project's name: no project's container has this name.
const KEEPER_PREFIX: &str = "llmbox-_history-";
/// The history container goes by itself after this many minutes without a call.
const KEEPER_MINUTES: u32 = 20;

const OUTSIDE: &str = "Changes made outside the conversations\n\nLlm-Box: outside";
const FIRST: &str = "The project as it was when its history started\n\nLlm-Box: start";
/// What the model is told with the person's next message in a conversation that does not
/// know of a step back: it still believes its changes are there.
pub const NOTE: &str = "(Note added by the page: since your last answer here, the person put the files of this project back to an earlier state. They may differ from what you remember: read a file again before you change it.)";

pub fn keeper_name(project: &str) -> String {
    format!("{KEEPER_PREFIX}{project}")
}

/// Why the history did not do what was asked, in words for the person.
#[derive(Debug, PartialEq)]
pub enum Problem {
    /// No Git where it is run: the history is switched off, and nobody is told at each answer.
    NoGit,
    /// The history container could not be made.
    Unavailable(String),
    TimedOut,
    Failed(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::NoGit => write!(f, "History is not available: git is not installed."),
            Problem::Unavailable(e) => write!(f, "History is not available: {e}"),
            Problem::TimedOut => write!(f, "it took too long"),
            Problem::Failed(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Default)]
struct Gate {
    /// One call at a time for a project.
    one: Arc<tokio::sync::Mutex<()>>,
    /// A step back is on its way: no answer starts meanwhile.
    rewinding: AtomicBool,
}

pub struct History {
    git: String,
    max_file_bytes: u64,
    gates: Mutex<HashMap<String, Arc<Gate>>>,
    /// The message that started the run of an agent, by the agent's address.
    asked: Mutex<HashMap<usize, String>>,
    /// The history containers this server made.
    keepers: Mutex<HashSet<String>>,
}

/// What a save did.
#[derive(Debug, PartialEq)]
pub enum Saved {
    Commit { id: String, files: u64 },
    Unchanged,
}

struct Answer {
    /// The words after `llmbox:`.
    said: Vec<String>,
    rest: Vec<u8>,
}

/// The title of an answer's commit: the first words of the person's message, on one line.
pub fn title(message: &str) -> String {
    let mut out = String::new();
    for word in message.split(|c: char| c.is_whitespace() || c.is_control()) {
        let word: String = word.chars().filter(|c| !c.is_control()).collect();
        if word.is_empty() {
            continue;
        }
        if out.chars().count() + word.chars().count() + 1 > 72 {
            if out.is_empty() {
                out = word.chars().take(71).collect();
            }
            out.push('…');
            return out;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&word);
    }
    if out.is_empty() {
        out.push_str("An answer");
    }
    out
}

/// One line of a commit's message without what would break it.
fn one_line(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn is_id(s: &str) -> bool {
    (40..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A commit's message as the page gets it: its first line, and what the server wrote under it.
fn message_json(message: &str) -> Value {
    let mut v = json!({"title": message.lines().next().unwrap_or(""), "kind": "other"});
    for line in message.lines().skip(1) {
        let Some((key, value)) = line.split_once(": ") else {
            continue;
        };
        match key {
            "Llm-Box" => v["kind"] = json!(value),
            "Conversation" => v["conversation"] = json!(value),
            "Model" => v["model"] = json!(value),
            "To" => v["to"] = json!(value),
            _ => {}
        }
    }
    v
}

/// The number before `word` in Git's line ` 3 files changed, 2 insertions(+), 1 deletion(-)`.
fn stat(line: &str, word: &str) -> u64 {
    line.split(',')
        .find(|part| part.contains(word))
        .and_then(|part| part.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// The commits of `history.sh log`. What is not a commit as the server writes them is left out.
fn parse_log(log: &[u8]) -> Vec<Value> {
    let log = String::from_utf8_lossy(log);
    log.split('\u{1e}')
        .filter_map(|record| {
            let mut fields = record.splitn(4, '\u{1f}');
            let (id, time, message, stats) = (
                fields.next()?,
                fields.next()?,
                fields.next()?,
                fields.next()?,
            );
            if !is_id(id) {
                return None;
            }
            let mut v = message_json(message);
            v["id"] = json!(id);
            v["time"] = json!(time.parse::<u64>().unwrap_or(0));
            v["files"] = json!(stat(stats, "file"));
            v["added"] = json!(stat(stats, "insertion"));
            v["removed"] = json!(stat(stats, "deletion"));
            Some(v)
        })
        .collect()
}

/// The files left out of the last save: `SIZE NAME`, each ended by a zero byte.
fn parse_skipped(bytes: &[u8]) -> Vec<Value> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let (size, path) = record.split_once(' ')?;
            Some(json!({"path": path, "size": size.parse::<u64>().ok()?}))
        })
        .take(200)
        .collect()
}

/// The files one commit changed, from Git's `--numstat -z` and `--name-status -z`.
fn parse_files(numbers: &[u8], names: &[u8]) -> Vec<Value> {
    let mut kinds: HashMap<String, &str> = HashMap::new();
    let mut parts = names.split(|b| *b == 0);
    while let (Some(kind), Some(path)) = (parts.next(), parts.next()) {
        let kind = match kind.first() {
            Some(b'A') => "added",
            Some(b'D') => "deleted",
            _ => "changed",
        };
        kinds.insert(String::from_utf8_lossy(path).into_owned(), kind);
    }
    numbers
        .split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut f = record.splitn(3, '\t');
            let (added, removed, path) = (f.next()?, f.next()?, f.next()?);
            Some(json!({
                "path": path,
                "change": kinds.get(path).copied().unwrap_or("changed"),
                "added": added.parse::<u64>().ok(),
                "removed": removed.parse::<u64>().ok(),
                // Git counts no lines in a file it takes for binary, or too large.
                "binary": added == "-",
            }))
        })
        .take(2000)
        .collect()
}

/// Reads what a call answers, up to `MAX_ANSWER`, and waits for its end.
async fn answer_of(mut child: tokio::process::Child) -> Option<(bool, Vec<u8>, String)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut stdout = child.stdout.take()?.take(MAX_ANSWER);
    let mut stderr = child.stderr.take()?.take(64 * 1024);
    let (a, b) = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
    if a.is_err() || b.is_err() || out.len() as u64 >= MAX_ANSWER {
        let _ = child.start_kill();
        return None;
    }
    let status = child.wait().await.ok()?;
    Some((
        status.success(),
        out,
        String::from_utf8_lossy(&err).trim().to_string(),
    ))
}

impl History {
    pub fn new(git: String, max_file_mb: u64) -> History {
        History {
            git,
            max_file_bytes: max_file_mb.saturating_mul(1024 * 1024),
            gates: Mutex::default(),
            asked: Mutex::default(),
            keepers: Mutex::default(),
        }
    }

    /// A test stands in for a step back that is on its way.
    #[cfg(test)]
    pub fn hold_for_test(&self, project: &str, on: bool) {
        self.gate(project).rewinding.store(on, Ordering::SeqCst);
    }

    fn gate(&self, project: &str) -> Arc<Gate> {
        self.gates
            .lock()
            .unwrap()
            .entry(project.to_string())
            .or_default()
            .clone()
    }

    /// The project's history folder: in the server's folder for it, so that it is renamed
    /// and deleted with the project, and no backup holds it.
    pub fn dir(app: &App, project: &str) -> PathBuf {
        app.store.state_dir(project).join("history")
    }

    /// `podman run` for a project's history container: Git and nothing of the project runs
    /// in it. It sees the project's folder and its history, has no network, cannot become
    /// more than it is, and ends by itself when nothing was asked of it for a while.
    pub fn keeper_args(p: &Podman, work: &FsPath, history: &FsPath, project: &str) -> Vec<String> {
        let mut a: Vec<String> = [
            "run",
            "-d",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            "--read-only",
            "--cap-drop",
            "all",
            // What other users of the project's container wrote is read and replaced too.
            "--cap-add",
            "dac_override",
            "--cap-add",
            "fowner",
            "--security-opt",
            "no-new-privileges",
            // The folder keeps the label of the project's own container.
            "--security-opt",
            "label=disable",
            "--label",
            "llm-box=history",
        ]
        .map(String::from)
        .to_vec();
        a.extend(["--name".into(), keeper_name(project)]);
        a.extend([
            "-v".into(),
            format!("{}:{WORK_DIR_IN_CONTAINER}", work.display()),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:{HISTORY_IN_CONTAINER}", history.display()),
        ]);
        a.extend(["-w".into(), WORK_DIR_IN_CONTAINER.into(), p.image.clone()]);
        a.extend(["sh".into(), "-c".into()]);
        a.push(format!(
            "touch {KEEP_IN_CONTAINER}; while [ -n \"$(find {KEEP_IN_CONTAINER} -mmin -{KEEPER_MINUTES})\" ]; do sleep 30; done"
        ));
        a
    }

    async fn make_keeper(&self, app: &App, p: &Podman, project: &str) -> Result<(), Problem> {
        let name = keeper_name(project);
        let work = app
            .store
            .project_dir(project)
            .map_err(|e| Problem::Failed(e.to_string()))?;
        let _ = p.podman(&["rm", "-f", "-t", "0", &name]).await;
        self.keepers.lock().unwrap().insert(project.to_string());
        let args = Self::keeper_args(p, &work, &Self::dir(app, project), project);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match p.podman(&args).await {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(Problem::Unavailable(format!(
                "its container was not started ({})",
                one_line(String::from_utf8_lossy(&o.stderr).trim())
            ))),
            Err(e) => Err(Problem::Unavailable(format!("podman: {e}"))),
        }
    }

    /// Removes the project's history container: it mounts the project's folders, which are
    /// about to be renamed or deleted. The history itself stays where it is.
    pub async fn release(&self, app: &App, project: &str) {
        let gate = self.gate(project);
        let _one = gate.one.lock().await;
        self.remove_keeper(app, project).await;
        self.gates.lock().unwrap().remove(project);
    }

    async fn remove_keeper(&self, app: &App, project: &str) {
        if let Runtime::Podman(p) = &app.runtime {
            if self.keepers.lock().unwrap().remove(project) {
                let _ = p
                    .podman(&["rm", "-f", "-t", "0", &keeper_name(project)])
                    .await;
            }
        }
    }

    /// When the server starts: the history containers an earlier server left are of the
    /// image and the folders of then.
    pub async fn remove_keepers(runtime: &Runtime) {
        let Runtime::Podman(p) = runtime else {
            return;
        };
        let listed = p
            .podman(&[
                "ps",
                "-a",
                "--filter",
                "label=llm-box=history",
                "--format",
                "{{.Names}}",
            ])
            .await;
        let Ok(listed) = listed else {
            return;
        };
        for name in String::from_utf8_lossy(&listed.stdout).lines() {
            let name = name.trim();
            if name.starts_with(KEEPER_PREFIX) {
                let _ = p.podman(&["rm", "-f", "-t", "0", name]).await;
            }
        }
    }

    /// One call of `history.sh` for a project. The caller holds the project's gate.
    async fn call(
        &self,
        app: &App,
        project: &str,
        op: &str,
        vars: &[(&str, String)],
        limit: Duration,
    ) -> Result<Answer, Problem> {
        let work = app
            .store
            .project_dir(project)
            .map_err(|e| Problem::Failed(e.to_string()))?;
        let dir = Self::dir(app, project);
        std::fs::create_dir_all(&dir).map_err(|e| Problem::Failed(e.to_string()))?;
        let mut env: Vec<(&str, String)> = vec![
            ("OP", op.to_string()),
            ("GIT", self.git.clone()),
            ("MAXB", self.max_file_bytes.to_string()),
            ("MAXN", MAX_FILES.to_string()),
        ];
        env.extend(vars.iter().cloned());
        let Runtime::Podman(p) = &app.runtime else {
            env.push(("W", work.display().to_string()));
            env.push(("H", dir.display().to_string()));
            let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
            let mut c = Command::new("sh");
            c.args(["-c", SCRIPT])
                .env_clear()
                .env("PATH", path)
                .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
                .current_dir(&work)
                .process_group(0);
            return match self.run(c, limit).await {
                Ok(Some((_, out, err))) => parse_answer(out, &err),
                Ok(None) => Err(Problem::Failed("it answered too much".into())),
                Err(Some(group)) => {
                    // The shell and the Git it started.
                    let _ = Command::new("kill")
                        .args(["-KILL", "--", &format!("-{group}")])
                        .status()
                        .await;
                    Err(Problem::TimedOut)
                }
                Err(None) => Err(Problem::Failed("sh could not be run".into())),
            };
        };
        env.push(("W", WORK_DIR_IN_CONTAINER.to_string()));
        env.push(("H", HISTORY_IN_CONTAINER.to_string()));
        env.push(("KEEP", KEEP_IN_CONTAINER.to_string()));
        let name = keeper_name(project);
        // The container is there from the call before, most of the time: asked first, made
        // when Podman says it is not.
        for made in [false, true] {
            if made {
                self.make_keeper(app, p, project).await?;
            }
            let mut c = Command::new(&p.program);
            c.arg("exec");
            for (k, v) in &env {
                c.args(["-e", &format!("{k}={v}")]);
            }
            c.args(["-w", WORK_DIR_IN_CONTAINER, &name, "sh", "-c", SCRIPT]);
            match self.run(c, limit).await {
                Ok(Some((true, out, err))) => return parse_answer(out, &err),
                Ok(Some((false, _, err))) if made => {
                    return Err(Problem::Unavailable(format!(
                        "its container did not answer ({})",
                        one_line(&err)
                    )));
                }
                Ok(Some((false, _, _))) => {}
                Ok(None) => {
                    self.remove_keeper(app, project).await;
                    return Err(Problem::Failed("it answered too much".into()));
                }
                Err(Some(_)) => {
                    // Whatever still runs in it ends with it; the next call makes it anew.
                    self.keepers.lock().unwrap().insert(project.to_string());
                    self.remove_keeper(app, project).await;
                    return Err(Problem::TimedOut);
                }
                Err(None) => return Err(Problem::Unavailable("podman could not be run".into())),
            }
        }
        Err(Problem::Unavailable("its container did not answer".into()))
    }

    /// Runs a call to its end or to the limit: its answer (None: too long), or, when it was
    /// cut or never started, the process group to end.
    async fn run(
        &self,
        mut c: Command,
        limit: Duration,
    ) -> Result<Option<(bool, Vec<u8>, String)>, Option<u32>> {
        let child = c
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| None)?;
        let id = child.id();
        tokio::time::timeout(limit, answer_of(child))
            .await
            .map_err(|_| Some(id.unwrap_or(0)))
    }

    /// Saves the folder as it is now, when it differs from the last commit. `first`: the
    /// message when this commit starts the history.
    async fn save(
        &self,
        app: &App,
        project: &str,
        message: &str,
        first: &str,
    ) -> Result<Saved, Problem> {
        let vars = [("MSG", message.to_string()), ("FIRST", first.to_string())];
        let a = self.call(app, project, "save", &vars, SAVE_LIMIT).await?;
        let word = |i: usize| a.said.get(i).map(String::as_str).unwrap_or("");
        let saved = match word(0) {
            "saved" if is_id(word(1)) => Saved::Commit {
                id: word(1).to_string(),
                files: word(2).parse().unwrap_or(0),
            },
            "unchanged" | "empty" => Saved::Unchanged,
            "toomany" => {
                return Err(Problem::Failed(format!(
                    "the project has {} files outside its .gitignore, and the history takes {MAX_FILES} at most. Name the folders that need no history in a .gitignore file.",
                    word(1)
                )));
            }
            _ => return Err(Problem::Failed(one_line(&a.said[1..].join(" ")))),
        };
        let loose = a
            .said
            .iter()
            .find_map(|w| w.strip_prefix("loose=")?.parse::<u64>().ok());
        if loose.is_some_and(|n| n >= PACK_AT) {
            let _ = self.call(app, project, "pack", &[], SAVE_LIMIT).await;
        }
        Ok(saved)
    }
}

fn parse_answer(out: Vec<u8>, err: &str) -> Result<Answer, Problem> {
    let end = out.iter().position(|b| *b == b'\n').unwrap_or(out.len());
    let line = String::from_utf8_lossy(&out[..end]);
    let Some(said) = line.strip_prefix("llmbox:") else {
        return Err(Problem::Failed(format!(
            "git did not answer as expected ({})",
            one_line(err)
        )));
    };
    let said: Vec<String> = said.split_whitespace().map(String::from).collect();
    match said.first().map(String::as_str) {
        Some("nogit") => Err(Problem::NoGit),
        Some(_) => Ok(Answer {
            said,
            rest: out.get(end + 1..).unwrap_or_default().to_vec(),
        }),
        None => Err(Problem::Failed("git did not answer".into())),
    }
}

/// Says something about the project's history to every page that has the project open.
fn tell(app: &App, project: &str, mut record: Value) {
    record["type"] = json!("llmbox_history");
    let line = record.to_string();
    for (name, agent) in app.agents.all() {
        if name == project {
            let _ = agent.events.send(line.clone());
        }
    }
}

/// Before a message makes an idle agent work. Refused while the project goes back to an
/// earlier state. What changed in the folder since the last commit (in the terminal, by hand)
/// is committed first, unless another conversation of the project is at work: then nobody
/// can tell whose the changes are, and its commit takes them. The message as it goes to Pi:
/// with a note when the files were put back since this conversation's last answer.
pub async fn before(
    app: &Arc<App>,
    project: &str,
    agent: &Arc<Agent>,
    command: &str,
) -> Result<String, String> {
    if is_chat(project) || agent.busy() {
        return Ok(command.to_string());
    }
    let gate = app.history.gate(project);
    if gate.rewinding.load(Ordering::SeqCst) {
        return Err(
            "The project is going back to an earlier state: this message was not sent. Send it again in a moment."
                .to_string(),
        );
    }
    let Ok(mut v) = serde_json::from_str::<Value>(command) else {
        return Ok(command.to_string());
    };
    let message = v["message"].as_str().unwrap_or("").to_string();
    app.history
        .asked
        .lock()
        .unwrap()
        .insert(Arc::as_ptr(agent) as usize, title(&message));
    let others = app
        .agents
        .all()
        .iter()
        .any(|(name, a)| name == project && !Arc::ptr_eq(a, agent) && a.busy());
    if !others {
        let (app2, name) = (app.clone(), project.to_string());
        let saving = tokio::spawn(async move {
            let gate = app2.history.gate(&name);
            let _one = gate.one.lock().await;
            match app2.history.save(&app2, &name, OUTSIDE, FIRST).await {
                Ok(Saved::Commit { id, files }) => tell(
                    &app2,
                    &name,
                    json!({"kind": "outside", "commit": id, "files": files}),
                ),
                Ok(Saved::Unchanged) | Err(Problem::NoGit) => {}
                Err(e) => eprintln!("[{name}] history: {e}"),
            }
        });
        let _ = tokio::time::timeout(BEFORE_WAIT, saving).await;
    }
    // A conversation whose last word is older than the last step back does not know of it.
    let rewound = std::fs::read_to_string(History::dir(app, project).join("rewound"))
        .ok()
        .and_then(|t| t.trim().parse::<u64>().ok());
    let last_word = agent.file().and_then(|file| {
        let path = app.store.agent_dir(project).join("sessions").join(file);
        let at = std::fs::metadata(path).ok()?.modified().ok()?;
        Some(at.duration_since(UNIX_EPOCH).ok()?.as_secs())
    });
    if let (Some(rewound), Some(last_word)) = (rewound, last_word) {
        if last_word <= rewound && !message.is_empty() {
            v["message"] = json!(format!("{message}\n\n{NOTE}"));
            return Ok(v.to_string());
        }
    }
    Ok(command.to_string())
}

/// A page opened a conversation of the project: its history container is started now, so
/// that the first message does not wait for it. Nothing is waited for and nothing is said.
pub fn warm(app: &Arc<App>, project: &str) {
    if is_chat(project) || !matches!(app.runtime, Runtime::Podman(_)) {
        return;
    }
    let Ok(one) = app.history.gate(project).one.clone().try_lock_owned() else {
        return;
    };
    let (app, project) = (app.clone(), project.to_string());
    tokio::spawn(async move {
        let _one = one;
        let vars = [("LIMIT", "1".to_string()), ("SKIP", "0".to_string())];
        let _ = app
            .history
            .call(&app, &project, "log", &vars, READ_LIMIT)
            .await;
    });
}

/// An agent of the project has finished a run: what it changed becomes one commit, named
/// after the message that started it. Not waited for: the answer is there already, and the
/// pages are told how it went.
pub fn answered(app: &Arc<App>, project: &str, agent: usize, conversation: Option<String>) {
    if is_chat(project) {
        return;
    }
    let asked = app.history.asked.lock().unwrap().remove(&agent);
    let gate = app.history.gate(project);
    // Taken now when it is free: what is done to the folder from here on is not this answer's.
    let held = gate.one.clone().try_lock_owned().ok();
    let (app, project) = (app.clone(), project.to_string());
    tokio::spawn(async move {
        let mut message = asked.unwrap_or_else(|| "An answer".to_string());
        message.push_str("\n\nLlm-Box: answer");
        if let Some(c) = &conversation {
            message.push_str(&format!("\nConversation: {}", one_line(c)));
        }
        if let Some(m) = app.model.current() {
            message.push_str(&format!("\nModel: {}", one_line(&m)));
        }
        let _one = match held {
            Some(held) => held,
            None => gate.one.clone().lock_owned().await,
        };
        match app.history.save(&app, &project, &message, &message).await {
            Ok(Saved::Commit { id, files }) => tell(
                &app,
                &project,
                json!({"kind": "answer", "commit": id, "files": files, "conversation": conversation}),
            ),
            Ok(Saved::Unchanged) | Err(Problem::NoGit) => {}
            Err(e) => {
                eprintln!("[{project}] history: {e}");
                let error = match e {
                    Problem::Unavailable(_) => e.to_string(),
                    _ => format!("The history of this answer could not be saved: {e}"),
                };
                tell(
                    &app,
                    &project,
                    json!({"kind": "answer", "conversation": conversation, "error": error}),
                );
            }
        }
    });
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/api/projects/{name}/history",
            get(list).delete(clear_history),
        )
        .route("/api/projects/{name}/history/rewind", post(rewind))
        .route("/api/projects/{name}/history/{id}", get(show))
}

#[derive(Deserialize)]
struct ListQuery {
    #[serde(default)]
    skip: u64,
}

fn unavailable(e: &Problem) -> Response {
    Json(json!({"available": false, "reason": e.to_string()})).into_response()
}

fn failed(what: &str, e: &Problem) -> Response {
    text(StatusCode::INTERNAL_SERVER_ERROR, format!("{what}: {e}"))
}

/// The project's history, the newest commit first, a page of them from `skip` on. `bytes`:
/// what the history takes on disk; `skipped`: the files the last save left out, too large for
/// it (more than `max_file_mb`). `available` is false, with the `reason`, where there is no Git.
async fn list(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    let gate = app.history.gate(&name);
    let _one = gate.one.lock().await;
    let vars = [("LIMIT", PAGE.to_string()), ("SKIP", q.skip.to_string())];
    let a = match app
        .history
        .call(&app, &name, "log", &vars, READ_LIMIT)
        .await
    {
        Ok(a) => a,
        Err(e @ (Problem::NoGit | Problem::Unavailable(_))) => return unavailable(&e),
        Err(e) => return failed("The history could not be read", &e),
    };
    let max_file_mb = app.history.max_file_bytes / (1024 * 1024);
    if a.said[0] != "log" {
        return Json(
            json!({"available": true, "commits": [], "total": 0, "bytes": 0,
            "skipped": [], "max_file_mb": max_file_mb, "more": false}),
        )
        .into_response();
    }
    let number = |i: usize| {
        a.said
            .get(i)
            .and_then(|w| w.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let log_len = (number(4) as usize).min(a.rest.len());
    let (log, skipped) = a.rest.split_at(log_len);
    let commits = parse_log(log);
    let total = number(3);
    Json(json!({
        "available": true,
        "head": a.said.get(2),
        "total": total,
        "more": q.skip + (commits.len() as u64) < total,
        "commits": commits,
        "bytes": number(1) * 1024,
        "skipped": parse_skipped(skipped),
        "max_file_mb": max_file_mb,
    }))
    .into_response()
}

/// One commit: its message as in the list, the `files` it changed (`change`: added, changed
/// or deleted; lines `added` and `removed`, null for a `binary` one) and `diff`, the changes
/// as Git writes them, `cut` when there was more than the page is given.
async fn show(State(app): State<Arc<App>>, Path((name, id)): Path<(String, String)>) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    if !is_id(&id) {
        return text(StatusCode::NOT_FOUND, "no such entry in the history");
    }
    let gate = app.history.gate(&name);
    let _one = gate.one.lock().await;
    let vars = [("ID", id), ("MAXDIFF", MAX_DIFF.to_string())];
    let a = match app
        .history
        .call(&app, &name, "show", &vars, READ_LIMIT)
        .await
    {
        Ok(a) => a,
        Err(e) => return failed("The history could not be read", &e),
    };
    if a.said[0] != "show" {
        return text(StatusCode::NOT_FOUND, "no such entry in the history");
    }
    let mut rest = a.rest.as_slice();
    let mut part = |i: usize| {
        let n = a
            .said
            .get(i)
            .and_then(|w| w.parse::<usize>().ok())
            .unwrap_or(0);
        let (part, after) = rest.split_at(n.min(rest.len()));
        rest = after;
        part
    };
    let (head, numbers, names, patch) = (part(1), part(2), part(3), part(4));
    let head = String::from_utf8_lossy(head);
    let mut fields = head.splitn(4, '\u{1f}');
    let (id, parents, time, message) = (
        fields.next().unwrap_or(""),
        fields.next().unwrap_or(""),
        fields.next().unwrap_or(""),
        fields.next().unwrap_or(""),
    );
    let mut v = message_json(message);
    v["id"] = json!(id);
    v["first"] = json!(parents.is_empty());
    v["time"] = json!(time.trim().parse::<u64>().unwrap_or(0));
    v["files"] = json!(parse_files(numbers, names));
    v["diff"] = json!(String::from_utf8_lossy(patch));
    v["cut"] = json!(patch.len() >= MAX_DIFF);
    Json(v).into_response()
}

/// `to`: the commit whose state comes back. `undo`: the commit whose changes go, when it is
/// still the last one.
#[derive(Deserialize)]
struct Rewind {
    to: Option<String>,
    undo: Option<String>,
}

/// Clears the flag when the step back is over, however it ends.
struct Rewinding(Arc<Gate>);

impl Drop for Rewinding {
    fn drop(&mut self) {
        self.0.rewinding.store(false, Ordering::SeqCst);
    }
}

/// Puts the project's folder back as it was at a commit. Refused while a conversation of the
/// project works. What is in the folder now is committed first, and the old state becomes a
/// new commit on top: nothing goes, and the step is undone by going back to the commit that
/// was the last. The conversations are not changed.
async fn rewind(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
    Json(r): Json<Rewind>,
) -> Response {
    to_the_end(rewind_now(app, who, name, r)).await
}

async fn rewind_now(app: Arc<App>, who: Arc<Person>, name: String, r: Rewind) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Rewind) {
        return no;
    }
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    let (key, id) = match (r.to, r.undo) {
        (Some(id), None) => ("TO", id),
        (None, Some(id)) => ("UNDO", id),
        _ => return text(StatusCode::BAD_REQUEST, "name one entry of the history"),
    };
    if !is_id(&id) {
        return text(StatusCode::NOT_FOUND, "no such entry in the history");
    }
    let gate = app.history.gate(&name);
    if gate.rewinding.swap(true, Ordering::SeqCst) {
        return text(
            StatusCode::CONFLICT,
            "This project is already going back to an earlier state.",
        );
    }
    let _rewinding = Rewinding(gate.clone());
    // After the flag: a message sent from now on is refused, one sent before shows here.
    if app
        .agents
        .all()
        .iter()
        .any(|(project, a)| *project == name && a.working())
    {
        return text(
            StatusCode::CONFLICT,
            "A conversation of this project is working: wait until it is done, or stop it, then go back.",
        );
    }
    let _one = gate.one.lock().await;
    let vars = [(key, id), ("MSG", OUTSIDE.to_string())];
    let a = match app
        .history
        .call(&app, &name, "rewind", &vars, REWIND_LIMIT)
        .await
    {
        Ok(a) => a,
        Err(e @ (Problem::NoGit | Problem::Unavailable(_))) => {
            return text(StatusCode::SERVICE_UNAVAILABLE, e.to_string());
        }
        Err(e) => return failed("The files were not put back", &e),
    };
    let word = |i: usize| a.said.get(i).map(String::as_str).unwrap_or("");
    match word(0) {
        "rewound" => {
            let dir = History::dir(&app, &name);
            if let Err(e) = std::fs::write(dir.join("rewound"), now().to_string()) {
                eprintln!("[{name}] history: the time of the step back was not kept: {e}");
            }
            let files = word(2).parse::<u64>().unwrap_or(0);
            tell(
                &app,
                &name,
                json!({"kind": "rewind", "commit": word(1), "files": files}),
            );
            Json(json!({"commit": word(1), "files": files})).into_response()
        }
        "same" => Json(json!({"same": true})).into_response(),
        "moved" => text(
            StatusCode::CONFLICT,
            "The files have changed since this answer: nothing was undone. Open the history to go back to an earlier state.",
        ),
        "first" => text(
            StatusCode::CONFLICT,
            "This is the first entry of the history: there is no state before it.",
        ),
        "blocked" => {
            // Git names each file that is in the way: `error: ... file 'NAME' would be ...`.
            let said = String::from_utf8_lossy(&a.rest);
            let files: Vec<&str> = said
                .lines()
                .filter_map(|l| l.split_once('\'')?.1.rsplit_once('\'').map(|(f, _)| f))
                .take(5)
                .collect();
            text(
                StatusCode::CONFLICT,
                if files.is_empty() {
                    format!(
                        "The files were not put back: {}",
                        one_line(said.lines().next().unwrap_or("git refused"))
                    )
                } else {
                    format!(
                        "Nothing was changed: going back would overwrite files that are not in the history ({}). Move or delete them first.",
                        files.join(", ")
                    )
                },
            )
        }
        "unknown" => text(StatusCode::NOT_FOUND, "no such entry in the history"),
        _ => failed(
            "The files were not put back",
            &Problem::Failed(one_line(&a.said[1..].join(" "))),
        ),
    }
}

/// Forgets the project's whole history: its files stay as they are, and a new history starts
/// with the next answer. Under the same permission as going back: it takes the way back away.
async fn clear_history(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
) -> Response {
    to_the_end(async move {
        if let Some(no) = refused(&app, &who, Permission::Rewind) {
            return no;
        }
        if let Err(e) = app.store.project_dir(&name) {
            return io_error(e);
        }
        let gate = app.history.gate(&name);
        let _one = gate.one.lock().await;
        match app
            .history
            .call(&app, &name, "clear", &[], READ_LIMIT)
            .await
        {
            Ok(_) => {
                let _ = std::fs::remove_file(History::dir(&app, &name).join("rewound"));
                tell(&app, &name, json!({"kind": "cleared"}));
                StatusCode::NO_CONTENT.into_response()
            }
            Err(e @ (Problem::NoGit | Problem::Unavailable(_))) => {
                text(StatusCode::SERVICE_UNAVAILABLE, e.to_string())
            }
            Err(e) => failed("The history was not cleared", &e),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_is_named_after_the_first_words_of_the_message() {
        assert_eq!(title("  Make the\ttitle\n\nblue  "), "Make the title blue");
        assert_eq!(title(""), "An answer");
        assert_eq!(title("\u{1e}\u{1f}\0"), "An answer");
        let long = title(&"word ".repeat(40));
        assert!(
            long.ends_with("word…") && long.chars().count() <= 73,
            "{long}"
        );
        let one = title(&"x".repeat(300));
        assert_eq!(one.chars().count(), 72);
        // Nothing of a message ends a line of the commit or a field of the log.
        assert_eq!(title("a\u{1f}b\rc\u{2028}d"), "a b c d");
    }

    #[test]
    fn the_page_knows_the_note_word_for_word() {
        // The page takes the note out of what it shows as the person's words.
        assert!(include_str!("../static/history.js").contains(&format!("NOTE: '{NOTE}',")));
    }

    #[test]
    fn ids_are_whole_hashes() {
        assert!(is_id(&"a1".repeat(20)) && is_id(&"0f".repeat(32)));
        for bad in [
            "",
            "main",
            "HEAD~1",
            "--help",
            &"a".repeat(39),
            &"A".repeat(40),
        ] {
            assert!(!is_id(bad), "{bad}");
        }
    }

    #[test]
    fn the_log_is_read_commit_by_commit() {
        let id = "5a77f75f30f4e28c55233477e21ecbc472b6db5f";
        let log = format!(
            "\u{1e}{id}\u{1f}1798158002\u{1f}Make it say more\n\nLlm-Box: answer\nConversation: 2026_a.jsonl\nModel: qwen4\n\u{1f}\n\n 3 files changed, 2 insertions(+), 1 deletion(-)\n\u{1e}{id}\u{1f}17\u{1f}Went back to: x: y\n\nLlm-Box: rewind\nTo: {id}\n\u{1f}\n 1 file changed, 5 deletions(-)\n\u{1e}nope\u{1f}1\u{1f}x\u{1f}"
        );
        let commits = parse_log(log.as_bytes());
        assert_eq!(commits.len(), 2, "what has no id is no commit");
        assert_eq!(
            commits[0],
            json!({"id": id, "time": 1798158002u64, "title": "Make it say more", "kind": "answer",
                "conversation": "2026_a.jsonl", "model": "qwen4", "files": 3, "added": 2, "removed": 1})
        );
        assert_eq!(commits[1]["title"], "Went back to: x: y");
        assert_eq!(commits[1]["to"], id);
        assert_eq!(
            (
                &commits[1]["files"],
                &commits[1]["added"],
                &commits[1]["removed"]
            ),
            (&json!(1), &json!(0), &json!(5))
        );
        assert!(parse_log(b"").is_empty() && parse_log(&[0xff, 0x1e, 0x1f]).is_empty());
    }

    #[test]
    fn the_files_of_a_commit_and_the_files_left_out() {
        let files = parse_files(
            b"1\t0\ta.txt\x000\t1\td/x y\x00-\t-\tpic.png\x00",
            b"M\x00a.txt\x00D\x00d/x y\x00A\x00pic.png\x00",
        );
        assert_eq!(
            files,
            vec![
                json!({"path": "a.txt", "change": "changed", "added": 1, "removed": 0, "binary": false}),
                json!({"path": "d/x y", "change": "deleted", "added": 0, "removed": 1, "binary": false}),
                json!({"path": "pic.png", "change": "added", "added": null, "removed": null, "binary": true}),
            ]
        );
        assert_eq!(
            parse_skipped(b"3000 big one.bin\x0012 x\x00junk\x00"),
            vec![
                json!({"path": "big one.bin", "size": 3000}),
                json!({"path": "x", "size": 12})
            ]
        );
    }

    #[test]
    fn an_answer_starts_with_its_own_word() {
        let a = parse_answer(b"llmbox:saved abc 3 loose=9\nrest\n".to_vec(), "").unwrap();
        assert_eq!(a.said, ["saved", "abc", "3", "loose=9"]);
        assert_eq!(a.rest, b"rest\n");
        assert_eq!(
            parse_answer(b"llmbox:nogit\n".to_vec(), "").err(),
            Some(Problem::NoGit)
        );
        assert!(matches!(
            parse_answer(b"fatal: not a git repository\n".to_vec(), "x"),
            Err(Problem::Failed(_))
        ));
        assert!(
            parse_answer(Vec::new(), "").is_err()
                && parse_answer(b"llmbox:\n".to_vec(), "").is_err()
        );
    }
}
