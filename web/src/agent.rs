// SPDX-License-Identifier: GPL-3.0-or-later
//! Pi processes in RPC mode (JSON lines on stdin/stdout). A project has one for each of its
//! conversations at work, and one for each conversation a page looks at: each holds one
//! conversation, shared by every page that has it open (commands from any of them go to its
//! stdin, every record it prints goes to all of them). They run in the project's one
//! container and folder, and take turns on the box's model. A page's socket is on one of them
//! at a time, and goes to another conversation's with `llmbox_open`.

use std::{
    collections::{HashMap, VecDeque},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Notify, broadcast, mpsc, oneshot},
};

use crate::{App, chatfiles, history, llama, projects::is_chat, search, sessions};

/// What a page may ask Pi. Anything else (bash, extension UI answers, session files) is refused;
/// the model is the box's, changed through PUT /api/model.
pub const ALLOWED: &[&str] = &[
    "prompt",
    "steer",
    "follow_up",
    "abort",
    "clear_queue",
    "get_messages",
    "get_state",
    "set_thinking_level",
    "get_available_models",
    "new_session",
    "compact",
    "get_session_stats",
    "switch_session",
];

/// The page's own command for one waiting message (edit it, cancel it): `kind` ("steer" or
/// "followUp"), `pos` in the list of that kind and `text`, as the page showed it. Pi has no
/// command for it: the server does it with what Pi has, see `Agent::take_queued`.
pub const TAKE_QUEUED: &str = "take_queued";
/// The ids of the server's own commands for it; `MODEL_CMD_ID` has the same start.
const TAKE_ID: &str = "llmbox-take-";
const REQUEUE_ID: &str = "llmbox-requeue-";

/// A page's command as it goes to Pi. `switch_session` names a file of the project's sessions
/// folder (`session`), never a path: Pi would open any file it is given.
pub fn check(text: &str, sessions_dir: &str) -> Result<Value, String> {
    let mut v: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == TAKE_QUEUED {
        let ok = matches!(v["kind"].as_str(), Some("steer" | "followUp"))
            && v["pos"].is_u64()
            && v["text"].as_str().is_some_and(|t| !t.is_empty());
        return if ok {
            Ok(v)
        } else {
            Err("take_queued needs the kind, pos and text of a waiting message".to_string())
        };
    }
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

/// The Pi processes one project may have at a time: each takes memory in its container. The
/// chats, which everybody shares, have a number of their own (`people`).
pub const MAX_CHATS: usize = 4;

/// The conversations of a space that may be open, and those that may be at work.
pub fn most(app: &App, space: &str) -> (usize, usize) {
    if is_chat(space) {
        (
            app.people.open(),
            app.people.working().max(app.working_chats),
        )
    } else {
        (MAX_CHATS, app.working_chats)
    }
}

/// What Pi is told in the chat space, in place of its long instructions for work on code.
/// No double quote in it: the tests read it back from a command line.
pub const CHAT_PROMPT: &str = "You are a helpful assistant running on the user's own computer. Answer clearly and to the point, in the language the user writes in. You cannot look anything up online and cannot open files: say so when it matters.";

/// Pi's options for the chat space: a plain conversation with the model. No tools at all (so
/// nothing is run, read or written, and the model gets no tool definitions), none of what Pi
/// would find and load by itself (extensions, MCP servers, skills, prompt templates, AGENTS.md
/// and CLAUDE.md), and the short instructions above.
///
/// With the online search (`search`) or files and code (`chatfiles`): `tools` are the options
/// that name the server's extension and its tools, in place of `--no-tools`; Pi's own tools
/// stay out. Whether a message gets them is asked of the server by the extension before each
/// answer.
pub fn chat_flags(tools: Option<Vec<String>>) -> Vec<String> {
    let mut flags = tools.unwrap_or_else(|| vec!["--no-tools".to_string()]);
    flags.extend(
        [
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "--no-prompt-templates",
            "--no-context-files",
            "--no-approve",
            "--system-prompt",
            CHAT_PROMPT,
        ]
        .map(String::from),
    );
    flags
}

/// "One conversation of this project is", "3 chats are": the start of what is said about
/// the conversations of a space that are open or at work.
fn conversations(space: &str, n: usize) -> String {
    match (is_chat(space), n) {
        (true, 1) => "One chat is".to_string(),
        (true, n) => format!("{n} chats are"),
        (false, 1) => "One conversation of this project is".to_string(),
        (false, n) => format!("{n} conversations of this project are"),
    }
}

/// What a new Pi opens.
enum Start {
    /// The project's most recent conversation.
    Continue,
    New,
    /// A file of the project's sessions folder.
    Session(String),
}

/// The conversation a page's `switch_session` asks for, if the command is one.
pub fn switch_target(text: &str) -> Option<String> {
    if !text.contains("switch_session") {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    (v["type"] == "switch_session").then(|| v["session"].as_str().unwrap_or("").to_string())
}

/// The page's own command to put its socket on another conversation of the project:
/// `{"type":"llmbox_open","chat":"<file>"|"new","id":..}`. Its id (as JSON) and the conversation.
pub fn open_request(text: &str) -> Option<(Value, String)> {
    if !text.contains(OPEN) {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    (v["type"] == OPEN).then(|| {
        (
            v["id"].clone(),
            v["chat"].as_str().unwrap_or("").to_string(),
        )
    })
}
pub const OPEN: &str = "llmbox_open";

/// A page's command that makes an idle agent work: its id (as JSON), if the command is one.
pub fn starts_work(text: &str) -> Option<Value> {
    if !text.contains(r#""prompt""#) {
        return None;
    }
    let v: Value = serde_json::from_str(text).ok()?;
    (v["type"] == "prompt").then(|| v["id"].clone())
}

/// How long a message just sent counts as work before Pi says that it started.
const CLAIM: Duration = Duration::from_secs(15);

/// What a Pi is in the middle of, as the records the page draws it from: the message being
/// written (its start and every piece since) and the commands that run. A page that opens the
/// conversation gets them after the messages Pi holds (`llmbox_replay`), which have neither.
#[derive(Default)]
struct Underway {
    message: Vec<String>,
    bytes: usize,
    /// (toolCallId, its start, its last update: each update holds the whole output so far)
    tools: Vec<(String, String, Option<String>)>,
}

/// More of one message than this is not kept: the page then shows it from where it came in.
const UNDERWAY_MAX: usize = 8 * 1024 * 1024;

impl Underway {
    /// Follows one of Pi's records: `raw` as Pi wrote it (its type first), `line` as the pages
    /// get it (a piece of a message without the whole message, its keys in another order).
    fn note(&mut self, raw: &str, line: &str) {
        let Some(kind) = raw
            .strip_prefix(r#"{"type":""#)
            .and_then(|l| l.split('"').next())
        else {
            return;
        };
        match kind {
            "message_start" => {
                self.message.clear();
                self.bytes = line.len();
                self.message.push(line.to_string());
            }
            "message_update" if !self.message.is_empty() => {
                self.bytes += line.len();
                if self.bytes > UNDERWAY_MAX {
                    self.message.clear();
                } else {
                    self.message.push(line.to_string());
                }
            }
            "message_end" => self.message.clear(),
            "tool_execution_start" | "tool_execution_update" | "tool_execution_end" => {
                let Some(id) = raw
                    .split_once(r#""toolCallId":""#)
                    .and_then(|(_, l)| l.split('"').next())
                else {
                    return;
                };
                match kind {
                    "tool_execution_start" => {
                        self.tools.push((id.to_string(), line.to_string(), None))
                    }
                    "tool_execution_update" => {
                        if let Some(t) = self.tools.iter_mut().find(|t| t.0 == id) {
                            t.2 = Some(line.to_string());
                        }
                    }
                    _ => self.tools.retain(|t| t.0 != id),
                }
            }
            "agent_settled" => {
                self.message.clear();
                self.tools.clear();
            }
            _ => {}
        }
    }

    /// The record that follows Pi's answer to the `get_messages` of id `for_id` (as JSON).
    fn replay(&self, for_id: &str) -> String {
        let events: Vec<&str> = self
            .message
            .iter()
            .map(String::as_str)
            .chain(
                self.tools
                    .iter()
                    .flat_map(|t| std::iter::once(t.1.as_str()).chain(t.2.as_deref())),
            )
            .collect();
        format!(
            r#"{{"type":"llmbox_replay","for":{for_id},"events":[{}]}}"#,
            events.join(",")
        )
    }
}

/// The id (as JSON) of the `get_messages` that this record of Pi's answers, if it does. Pi
/// writes the id, the type and the command first; the messages make the line long.
fn messages_answer(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(r#"{"id":"#)?;
    let (id, rest) = rest.split_once(r#","type":"response","command":""#)?;
    rest.starts_with(r#"get_messages","success":true"#)
        .then_some(id)
}

pub struct Agent {
    pub events: broadcast::Sender<String>,
    input: mpsc::Sender<String>,
    project: String,
    /// The conversation it holds (a file of the sessions folder), once Pi has said it.
    file: Mutex<Option<String>>,
    /// Pi's sessions folder as Pi sees it (in the container, or on this machine).
    sessions_dir: String,
    status: Mutex<String>,
    /// Said with every status while this agent lives: its container was made anew.
    note: Mutex<Option<String>>,
    kill: Notify,
    /// A run (prompt, follow-ups, retries) or a compaction is going on: it uses the model.
    running: AtomicBool,
    compacting: AtomicBool,
    /// The models written in Pi's models.json when it started: the only ones it can switch to.
    models: Mutex<Vec<String>>,
    /// Why the server stopped it, said to the pages instead of the exit code.
    stopped_for: Mutex<Option<String>>,
    /// One page's command at a time goes to Pi; taking a waiting message holds it from the
    /// clearing of Pi's queue until the others are queued again, so that no other page's
    /// message or cancellation falls in between.
    turn: tokio::sync::Mutex<()>,
    /// The clearing of the queue that `take_queued` waits for: its id, and where Pi's answer goes.
    clearing: Mutex<Option<(String, oneshot::Sender<Value>)>>,
    /// The waiting messages being queued again, by the id of their command, until Pi took them.
    requeued: Mutex<HashMap<String, String>>,
    requeue_answered: Notify,
    take_count: AtomicU64,
    /// When a page last asked it something, opened it, or it finished a run.
    last_used: Mutex<Instant>,
    /// A message was just sent to it while idle: it counts as at work until Pi says so.
    claimed: Mutex<Option<Instant>>,
    /// The online search of a chat: its switch, what one answer used, the addresses it may open.
    pub web: search::Conversation,
    /// Pi was started with the tools for a chat's files (`chatfiles`): without them there
    /// are none, whatever is asked.
    pub files_loaded: bool,
    /// The person's switch for files and code, as the last message said it.
    files_on: AtomicBool,
}

impl Agent {
    /// A page's link to it: every record from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.used();
        self.events.subscribe()
    }

    fn used(&self) {
        *self.last_used.lock().unwrap() = Instant::now();
    }

    /// At work, or about to be: what the limit of conversations at work counts.
    pub fn working(&self) -> bool {
        self.busy()
            || self
                .claimed
                .lock()
                .unwrap()
                .is_some_and(|t| t.elapsed() < CLAIM)
    }

    pub fn status(&self) -> String {
        self.status.lock().unwrap().clone()
    }

    fn set_status(&self, pi: &str, detail: &str) {
        let line = status_with_note(pi, detail, self.note.lock().unwrap().as_deref());
        *self.status.lock().unwrap() = line.clone();
        let _ = self.events.send(line);
    }

    /// Checks a page's command and queues it for Pi. The error is for that page only.
    pub async fn send(&self, text: &str) -> Result<(), String> {
        let mut v = check(text, &self.sessions_dir)?;
        if is_chat(&self.project) {
            self.web.user_wrote(&v);
            // A message that does not say so has no files and no code.
            if v["type"] == "prompt" {
                self.files_on
                    .store(v["files"].as_bool().unwrap_or(false), Ordering::SeqCst);
            }
        }
        // The page's own words on a message (its two switches), not Pi's.
        if let Some(o) = v.as_object_mut() {
            o.remove("search");
            o.remove("files");
        }
        self.used();
        let _turn = self.turn.lock().await;
        if v["type"] == TAKE_QUEUED {
            return self.take_queued(&v).await;
        }
        self.to_pi(&v).await
    }

    async fn to_pi(&self, cmd: &Value) -> Result<(), String> {
        self.input
            .send(cmd.to_string())
            .await
            .map_err(|_| "the agent has stopped".to_string())
    }

    /// Takes one waiting message out of Pi's queue. Pi can only clear the whole queue, and its
    /// answer holds what was really still waiting then (the agent may have taken some since the
    /// page drew its list): the server clears it, leaves the one message out and queues the
    /// others again, in their order and kind. Every page is told how it went (`llmbox_taken`):
    /// `taken` is false when the agent already had the message, and nothing was changed.
    async fn take_queued(&self, v: &Value) -> Result<(), String> {
        let n = self.take_count.fetch_add(1, Ordering::SeqCst);
        let id = format!("{TAKE_ID}{n}");
        let (tx, rx) = oneshot::channel();
        *self.clearing.lock().unwrap() = Some((id.clone(), tx));
        let sent = self.to_pi(&json!({"id": id, "type": "clear_queue"})).await;
        let answer = match sent {
            Ok(()) => tokio::time::timeout(CLEAR_WAIT, rx).await.ok(),
            Err(_) => None,
        };
        self.clearing.lock().unwrap().take();
        let mut told =
            json!({"type": "llmbox_taken", "id": v["id"], "text": v["text"], "taken": false});
        match answer {
            Some(Ok(a)) if a["success"] == true => {
                let (taken, rest) = without(
                    &a["data"],
                    v["kind"].as_str().unwrap_or(""),
                    v["pos"].as_u64().unwrap_or(0) as usize,
                    v["text"].as_str().unwrap_or(""),
                );
                // While the agent works a prompt is queued, and starts a run if the agent has
                // just finished; a bare follow_up would then wait for nothing. When the agent is
                // idle (after Stop) the messages wait for the next one sent: they go on waiting.
                // During a compaction Pi refuses prompts.
                let queue_only =
                    !self.running.load(Ordering::SeqCst) || self.compacting.load(Ordering::SeqCst);
                // One after the other, each when Pi has answered for the one before: Pi queues a
                // message a moment after it reads it, and neither their order nor the next page's
                // command may depend on that.
                for (i, (kind, text)) in rest.iter().enumerate() {
                    let id = format!("{REQUEUE_ID}{n}-{i}");
                    self.requeued
                        .lock()
                        .unwrap()
                        .insert(id.clone(), text.clone());
                    let cmd = requeue(kind, text, queue_only, &id);
                    if self.to_pi(&cmd).await.is_err() {
                        self.requeue_failed(&id, "the agent has stopped");
                        continue;
                    }
                    let _ = tokio::time::timeout(CLEAR_WAIT, async {
                        while self.requeued.lock().unwrap().contains_key(&id) {
                            self.requeue_answered.notified().await;
                        }
                    })
                    .await;
                }
                told["taken"] = json!(taken);
                told["left"] = json!(rest.len());
            }
            Some(Ok(a)) => told["error"] = a["error"].clone(),
            _ => told["error"] = json!("the agent did not answer"),
        }
        let _ = self.events.send(told.to_string());
        Ok(())
    }

    /// A waiting message Pi did not take back: the pages show its text, it is not lost unseen.
    fn requeue_failed(&self, id: &str, error: &str) {
        if let Some(text) = self.requeued.lock().unwrap().remove(id) {
            let _ = self.events.send(
                json!({"type": "llmbox_requeue_failed", "text": text, "error": error}).to_string(),
            );
        }
    }

    /// Pi's answers to the server's own commands for a waiting message.
    fn watch_take(&self, line: &str) {
        if !line.contains(TAKE_ID) && !line.contains(REQUEUE_ID) {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let (Some("response"), Some(id)) = (v["type"].as_str(), v["id"].as_str()) else {
            return;
        };
        if id.starts_with(REQUEUE_ID) {
            if v["success"] == true {
                self.requeued.lock().unwrap().remove(id);
            } else {
                self.requeue_failed(id, v["error"].as_str().unwrap_or("unknown error"));
            }
            self.requeue_answered.notify_one();
        } else if id.starts_with(TAKE_ID) {
            let mut slot = self.clearing.lock().unwrap();
            if slot.as_ref().is_some_and(|(want, _)| want == id) {
                if let Some((_, tx)) = slot.take() {
                    let _ = tx.send(v);
                }
            } else {
                // Nobody waits for this answer any more: what Pi took out is shown, not lost.
                drop(slot);
                for (_, text) in without(&v["data"], "", 0, "").1 {
                    let _ = self.events.send(
                        json!({"type": "llmbox_requeue_failed", "text": text, "error": "the agent answered too late"})
                            .to_string(),
                    );
                }
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.running.load(Ordering::SeqCst) || self.compacting.load(Ordering::SeqCst)
    }

    /// Whether the person's last message left files and code switched on.
    pub fn files_on(&self) -> bool {
        self.files_on.load(Ordering::SeqCst)
    }

    pub fn knows(&self, model: &str) -> bool {
        self.models.lock().unwrap().iter().any(|m| m == model)
    }

    /// Puts Pi on the box's model (a command of the server's own, not checked like a page's).
    pub fn use_model(&self, model: &str) {
        let cmd = json!({"id": MODEL_CMD_ID, "type": "set_model", "provider": llama::PROVIDER, "modelId": model});
        let _ = self.input.try_send(cmd.to_string());
    }

    /// The conversation it holds, as far as the server knows.
    pub fn file(&self) -> Option<String> {
        self.file.lock().unwrap().clone()
    }

    /// Asks Pi which conversation it holds: the answer is watched.
    fn ask_state(&self) {
        let cmd = json!({"id": STATE_CMD_ID, "type": "get_state"});
        let _ = self.input.try_send(cmd.to_string());
    }

    /// Nobody looks at it and it does nothing: it can take another conversation, or go.
    pub fn spare(&self) -> bool {
        !self.working() && self.events.receiver_count() == 0
    }

    /// Gives a spare Pi another conversation (`None`: a new one).
    fn take(&self, file: Option<&str>) {
        let cmd = match file {
            Some(f) => json!({"id": SWITCH_CMD_ID, "type": "switch_session",
                "sessionPath": format!("{}/{f}", self.sessions_dir)}),
            None => json!({"id": SWITCH_CMD_ID, "type": "new_session"}),
        };
        *self.file.lock().unwrap() = file.map(String::from);
        self.web.holds(file);
        let _ = self.input.try_send(cmd.to_string());
    }

    /// Names the conversation it holds (a command of the server's own; Pi tells the pages).
    pub fn name(&self, name: &str) {
        let cmd = json!({"id": NAME_CMD_ID, "type": "set_session_name", "name": name});
        let _ = self.input.try_send(cmd.to_string());
    }

    /// Leaves the conversation it holds for a new one: its pages follow it there.
    pub fn leave(&self) {
        self.take(None);
    }

    /// Keeps track of what Pi does, from one of its records, before the pages get it.
    fn watch(&self, line: &str, app: &Arc<App>) {
        self.watch_take(line);
        match watched(line) {
            Some(Watched::Running(on)) => {
                if on {
                    self.web.new_answer();
                }
                self.running.store(on, Ordering::SeqCst);
                self.claimed.lock().unwrap().take();
                self.used();
                app.agents.tell_chats(app, &self.project);
                if !on {
                    app.agents.tidy(&self.project);
                    // What the run changed in the project's folder becomes one commit.
                    history::answered(
                        app,
                        &self.project,
                        self as *const Agent as usize,
                        self.file(),
                    );
                }
            }
            Some(Watched::Compacting(on)) => self.compacting.store(on, Ordering::SeqCst),
            // Pi takes back the model saved in a conversation it opens: put it on the box's.
            Some(Watched::ConversationChanged) => {
                if let Some(m) = app.model.current() {
                    if self.knows(&m) {
                        self.use_model(&m);
                    }
                }
                self.ask_state();
            }
            Some(Watched::Holds(file)) => {
                let changed = {
                    let mut held = self.file.lock().unwrap();
                    let changed = *held != file;
                    *held = file;
                    self.web.holds(held.as_deref());
                    changed
                };
                if changed {
                    app.agents.tell_chats(app, &self.project);
                }
            }
            None => {}
        }
    }
}

/// How long Pi may take to answer the clearing of its queue (it answers at once).
const CLEAR_WAIT: Duration = Duration::from_secs(30);

/// Pi's answer to `clear_queue` (`{steering: [..], followUp: [..]}`) without one message: whether
/// it was there, and the others as (kind, text) in Pi's order. The message is the one of that
/// kind with that text; of several with the same text, the nearest to `pos` (the agent takes
/// messages from the front, so the page's position may be too high).
fn without(
    data: &Value,
    kind: &str,
    pos: usize,
    text: &str,
) -> (bool, Vec<(&'static str, String)>) {
    let mut all = Vec::new();
    let mut found: Option<(usize, usize)> = None;
    for (k, key) in [("steer", "steering"), ("followUp", "followUp")] {
        let texts = data[key].as_array().map(Vec::as_slice).unwrap_or_default();
        for (i, t) in texts.iter().filter_map(Value::as_str).enumerate() {
            if k == kind
                && t == text
                && found.is_none_or(|(_, at)| i.abs_diff(pos) < at.abs_diff(pos))
            {
                found = Some((all.len(), i));
            }
            all.push((k, t.to_string()));
        }
    }
    if let Some((at, _)) = found {
        all.remove(at);
    }
    (found.is_some(), all)
}

/// The command that puts a waiting message back in Pi's queue.
fn requeue(kind: &str, text: &str, queue_only: bool, id: &str) -> Value {
    if queue_only {
        let cmd = if kind == "steer" {
            "steer"
        } else {
            "follow_up"
        };
        json!({"id": id, "type": cmd, "message": text})
    } else {
        json!({"id": id, "type": "prompt", "message": text, "streamingBehavior": kind})
    }
}

/// Why an agent left unused was stopped, as its pages are told (they start it again when the
/// person comes back, without a word of error).
pub const UNUSED: &str = "stopped after a while without use";
/// The same for a chat whose Pi goes because the box turned the online search, or files and
/// code, on or off.
const RESTARTING: &str = "what the chats may use changed, restarting";

/// The id of the server's own set_model commands; pages ignore responses to ids they did not send.
pub const MODEL_CMD_ID: &str = "llmbox-model";
/// The server's own questions about the conversation a Pi holds, and its own switches.
pub const STATE_CMD_ID: &str = "llmbox-state";
pub const SWITCH_CMD_ID: &str = "llmbox-switch";
pub const NAME_CMD_ID: &str = "llmbox-name";

#[derive(Debug, PartialEq)]
enum Watched {
    Running(bool),
    Compacting(bool),
    ConversationChanged,
    /// Pi said which conversation it holds (the file's name), in an answer to get_state.
    Holds(Option<String>),
}

/// Pi's records the server follows. Most lines are message updates, often long: only short
/// lines or ones starting with a watched type are parsed.
fn watched(line: &str) -> Option<Watched> {
    for (prefix, w) in [
        (r#"{"type":"agent_start""#, Watched::Running(true)),
        (r#"{"type":"agent_settled""#, Watched::Running(false)),
        (r#"{"type":"compaction_start""#, Watched::Compacting(true)),
        (r#"{"type":"compaction_end""#, Watched::Compacting(false)),
    ] {
        if line.starts_with(prefix) {
            return Some(w);
        }
    }
    if line.len() > 16384 || !line.contains(r#""type":"response""#) {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    if v["command"] == "get_state" && v["success"] == true {
        let file = v["data"]["sessionFile"]
            .as_str()
            .and_then(|p| p.rsplit('/').next())
            .filter(|f| sessions::valid_file(f))
            .map(String::from);
        return Some(Watched::Holds(file));
    }
    let changed = matches!(
        v["command"].as_str(),
        Some("new_session" | "switch_session")
    ) && v["success"] == true
        && v["data"]["cancelled"] != true;
    changed.then_some(Watched::ConversationChanged)
}

/// Pi sends the whole message so far with every token, twice (`message` and the event's
/// `partial`): a long file written by a tool would cross the network again at each token. The
/// page uses only the token itself.
pub fn slim(line: String) -> String {
    if !line.starts_with(r#"{"type":"message_update""#) {
        return line;
    }
    let Ok(mut v) = serde_json::from_str::<Value>(&line) else {
        return line;
    };
    if let Some(o) = v.as_object_mut() {
        o.remove("message");
    }
    if let Some(e) = v
        .get_mut("assistantMessageEvent")
        .and_then(Value::as_object_mut)
    {
        e.remove("partial");
    }
    v.to_string()
}

pub fn status_line(pi: &str, detail: &str) -> String {
    status_with_note(pi, detail, None)
}

/// `note` is something the person must read once, whatever the agent does next: the page
/// shows it again under the conversation it loads.
fn status_with_note(pi: &str, detail: &str, note: Option<&str>) -> String {
    let mut v = json!({"type": "llmbox_status", "pi": pi, "detail": detail});
    if let Some(n) = note {
        v["note"] = json!(n);
    }
    v.to_string()
}

/// serde_json writes keys sorted, not in the order of `status_line`: parse, never match a prefix.
pub fn is_exit_status(line: &str) -> bool {
    line.len() < 4096
        && line.contains(r#""llmbox_status""#)
        && serde_json::from_str::<Value>(line)
            .is_ok_and(|v| v["type"] == "llmbox_status" && v["pi"] == "exited")
}

#[derive(Default)]
pub struct Agents {
    /// The Pi processes of each project, the oldest first.
    running: Mutex<HashMap<String, Vec<Arc<Agent>>>>,
}

/// The agents that count for the limits of a space: its own, and for a chat those of all
/// chats, which share what the box gives them.
fn counted<'a>(
    map: &'a HashMap<String, Vec<Arc<Agent>>>,
    space: &str,
) -> impl Iterator<Item = &'a Arc<Agent>> {
    let chat = is_chat(space);
    let space = space.to_string();
    map.iter()
        .filter(move |(name, _)| **name == space || chat && is_chat(name))
        .flat_map(|(_, seats)| seats)
}

impl Agents {
    /// The project's agent, started if none is running: its first one, on the most recent
    /// conversation.
    pub fn get_or_start(&self, app: &Arc<App>, project: &str) -> Arc<Agent> {
        let mut map = self.running.lock().unwrap();
        if let Some(a) = map.get(project).and_then(|seats| seats.first()) {
            return a.clone();
        }
        Self::start(&mut map, app, project, Start::Continue)
    }

    /// The agent that holds a conversation of the project (`new`: a new one), for a page that
    /// opens it: the one that has it, else a spare one, which takes it, else a new one.
    /// `leaving`: the agent the page's socket is on and leaves for it; it is spare too when it
    /// does nothing and no other page looks at it.
    pub fn open(
        &self,
        app: &Arc<App>,
        project: &str,
        chat: &str,
        leaving: Option<&Arc<Agent>>,
    ) -> Result<Arc<Agent>, String> {
        let file = match chat {
            "new" => None,
            f if sessions::valid_file(f) => Some(f),
            f => return Err(format!("'{f}' is not a conversation of this project")),
        };
        let mut map = self.running.lock().unwrap();
        // A chat's Pi started before the online search, or files and code, was turned on (or
        // off) is of no use any more once it rests: the conversation opens in a new one.
        if is_chat(project) {
            let offered = (search::offered(app), chatfiles::offered(app));
            if let Some(seats) = map.get_mut(project) {
                seats.retain(|a| {
                    let stale = (a.web.loaded, a.files_loaded) != offered && !a.working();
                    if stale {
                        *a.stopped_for.lock().unwrap() = Some(RESTARTING.to_string());
                        a.kill.notify_one();
                    }
                    !stale
                });
            }
        }
        let seats = map.get(project).map(Vec::as_slice).unwrap_or(&[]);
        if let Some(f) = file {
            if let Some(a) = seats.iter().find(|a| a.file().as_deref() == Some(f)) {
                return Ok(a.clone());
            }
        }
        let spare = |a: &&Arc<Agent>| {
            let own = usize::from(leaving.is_some_and(|l| Arc::ptr_eq(l, a)));
            !a.working() && a.events.receiver_count() == own
        };
        if let Some(a) = seats.iter().find(spare) {
            a.take(file);
            a.used();
            return Ok(a.clone());
        }
        let (open, _) = most(app, project);
        if is_chat(project) && counted(&map, project).count() >= open {
            // The place of another person's chat that nobody looks at and that does nothing.
            let idle = map
                .iter()
                .filter(|(name, _)| is_chat(name) && *name != project)
                .flat_map(|(name, seats)| seats.iter().map(move |a| (name.clone(), a.clone())))
                .find(|(_, a)| a.spare());
            if let Some((name, a)) = idle {
                if let Some(seats) = map.get_mut(&name) {
                    seats.retain(|s| !Arc::ptr_eq(s, &a));
                }
                a.kill.notify_one();
            }
        }
        if counted(&map, project).count() >= open {
            return Err(format!(
                "{} open or at work, the most at a time: close one in another window, or wait until one has finished.",
                conversations(project, open)
            ));
        }
        // A conversation that is not on the disk (never written to, or deleted) is a new one.
        let on_disk = |f: &str| {
            app.store
                .agent_dir(project)
                .join("sessions")
                .join(f)
                .is_file()
        };
        let start = match file {
            Some(f) if on_disk(f) => Start::Session(f.to_string()),
            _ => Start::New,
        };
        Ok(Self::start(&mut map, app, project, start))
    }

    fn start(
        map: &mut HashMap<String, Vec<Arc<Agent>>>,
        app: &Arc<App>,
        project: &str,
        start: Start,
    ) -> Arc<Agent> {
        let (events, _) = broadcast::channel(8192);
        let (input, rx) = mpsc::channel(256);
        let agent = Arc::new(Agent {
            events,
            input,
            project: project.to_string(),
            file: Mutex::new(match &start {
                Start::Session(f) => Some(f.clone()),
                _ => None,
            }),
            sessions_dir: format!("{}/sessions", app.runtime.agent_dir(&app.store, project)),
            status: Mutex::new(status_line("starting", "")),
            note: Mutex::new(None),
            kill: Notify::new(),
            running: AtomicBool::new(false),
            compacting: AtomicBool::new(false),
            models: Mutex::new(Vec::new()),
            stopped_for: Mutex::new(None),
            turn: tokio::sync::Mutex::new(()),
            clearing: Mutex::new(None),
            requeued: Mutex::new(HashMap::new()),
            requeue_answered: Notify::new(),
            take_count: AtomicU64::new(0),
            last_used: Mutex::new(Instant::now()),
            claimed: Mutex::new(None),
            web: search::Conversation::new(
                search::seen_dir(&app.store.state_dir(project)),
                is_chat(project) && search::offered(app),
                match &start {
                    Start::Session(f) => Some(f.as_str()),
                    _ => None,
                },
            ),
            files_loaded: is_chat(project) && chatfiles::offered(app),
            files_on: AtomicBool::new(false),
        });
        map.entry(project.to_string())
            .or_default()
            .push(agent.clone());
        tokio::spawn(run(
            app.clone(),
            project.to_string(),
            agent.clone(),
            start,
            rx,
        ));
        agent
    }

    pub fn all(&self) -> Vec<(String, Arc<Agent>)> {
        let map = self.running.lock().unwrap();
        map.iter()
            .flat_map(|(k, seats)| seats.iter().map(move |a| (k.clone(), a.clone())))
            .collect()
    }

    /// The conversations the project's agents hold, and whether each is at work: a record for
    /// the pages. `max_working`: how many of a project may work at a time.
    pub fn chats(&self, app: &App, project: &str) -> Value {
        let map = self.running.lock().unwrap();
        let chats: Vec<Value> = map
            .get(project)
            .into_iter()
            .flatten()
            .filter_map(|a| Some(json!({"file": a.file()?, "working": a.busy()})))
            .collect();
        json!({"type": "llmbox_chats", "chats": chats, "max_working": most(app, project).1})
    }

    /// Lets an idle agent start to work on a message, unless the project already has as many
    /// conversations at work as it may. One that works takes every message (it waits its turn).
    pub fn claim_work(&self, app: &App, project: &str, agent: &Arc<Agent>) -> Result<(), String> {
        let map = self.running.lock().unwrap();
        if agent.busy() {
            return Ok(());
        }
        let others = counted(&map, project)
            .filter(|a| !Arc::ptr_eq(a, agent) && a.working())
            .count();
        if others >= most(app, project).1 {
            return Err(format!(
                "{} already working, the most at a time: this message was not sent. Wait until one has finished, or stop one, then send it again.",
                conversations(project, others)
            ));
        }
        *agent.claimed.lock().unwrap() = Some(Instant::now());
        Ok(())
    }

    /// Stops the agents that nothing was asked of for `idle`, in the projects that have
    /// several: first those nobody looks at, and never a project's last one. The page of one
    /// that is looked at is told why, and starts it again when the person comes back to it.
    pub fn sweep(&self, idle: Duration) {
        let mut map = self.running.lock().unwrap();
        for (space, seats) in map.iter_mut() {
            // The last one of a project stays; of a person's chats too, but only when they are
            // the box's first, or many people would each keep one.
            let last = usize::from(!is_chat(space) || space == crate::projects::CHAT);
            let mut old: Vec<Arc<Agent>> = seats
                .iter()
                .filter(|a| !a.working() && a.last_used.lock().unwrap().elapsed() >= idle)
                .cloned()
                .collect();
            old.sort_by_key(|a| a.events.receiver_count());
            for a in old {
                if seats.len() <= last || last == 0 && seats.len() == 1 && !a.spare() {
                    break;
                }
                seats.retain(|s| !Arc::ptr_eq(s, &a));
                *a.stopped_for.lock().unwrap() = Some(UNUSED.to_string());
                a.kill.notify_one();
            }
        }
    }

    /// Says to every page of the project which of its conversations are at work.
    fn tell_chats(&self, app: &App, project: &str) {
        let line = self.chats(app, project).to_string();
        let map = self.running.lock().unwrap();
        for a in map.get(project).into_iter().flatten() {
            let _ = a.events.send(line.clone());
        }
    }

    /// Whether another agent of the project than `but` holds this conversation: two Pi on one
    /// file would each write it.
    pub fn held_elsewhere(&self, project: &str, file: &str, but: &Arc<Agent>) -> bool {
        let map = self.running.lock().unwrap();
        map.get(project)
            .into_iter()
            .flatten()
            .any(|a| !Arc::ptr_eq(a, but) && a.file().as_deref() == Some(file))
    }

    /// The agent of the project that holds this conversation, if one does.
    pub fn holder(&self, project: &str, file: &str) -> Option<Arc<Agent>> {
        let map = self.running.lock().unwrap();
        map.get(project)
            .into_iter()
            .flatten()
            .find(|a| a.file().as_deref() == Some(file))
            .cloned()
    }

    /// Keeps one agent that nobody looks at and that does nothing (the next conversation
    /// opens in it without a start), and stops the others like it.
    pub fn tidy(&self, project: &str) {
        let mut map = self.running.lock().unwrap();
        let Some(seats) = map.get_mut(project) else {
            return;
        };
        let mut kept = false;
        seats.retain(|a| {
            if !a.spare() || !std::mem::replace(&mut kept, true) {
                return true;
            }
            a.kill.notify_one();
            false
        });
    }

    /// Stops the project's agents so that the pages, reconnecting, start a new one.
    pub fn restart(&self, project: &str, why: &str) {
        for a in self
            .running
            .lock()
            .unwrap()
            .remove(project)
            .unwrap_or_default()
        {
            *a.stopped_for.lock().unwrap() = Some(why.to_string());
            a.kill.notify_one();
        }
    }

    pub fn stop(&self, project: &str) {
        for a in self
            .running
            .lock()
            .unwrap()
            .remove(project)
            .unwrap_or_default()
        {
            a.kill.notify_one();
        }
    }

    fn forget(&self, project: &str, agent: &Arc<Agent>) {
        let mut map = self.running.lock().unwrap();
        if let Some(seats) = map.get_mut(project) {
            seats.retain(|a| !Arc::ptr_eq(a, agent));
            if seats.is_empty() {
                map.remove(project);
            }
        }
    }
}

async fn run(
    app: Arc<App>,
    project: String,
    agent: Arc<Agent>,
    start: Start,
    rx: mpsc::Receiver<String>,
) {
    let detail = match run_pi(&app, &project, &agent, start, rx).await {
        Ok(d) => d,
        Err(e) => e.to_string(),
    };
    let detail = agent.stopped_for.lock().unwrap().take().unwrap_or(detail);
    if agent.running.load(Ordering::SeqCst) {
        // It went in the middle of a run: what it had changed by then is committed too.
        history::answered(&app, &project, Arc::as_ptr(&agent) as usize, agent.file());
    }
    agent.set_status("exited", &detail);
    app.agents.forget(&project, &agent);
    app.agents.tell_chats(&app, &project);
}

async fn run_pi(
    app: &Arc<App>,
    project: &str,
    agent: &Arc<Agent>,
    start: Start,
    mut rx: mpsc::Receiver<String>,
) -> std::io::Result<String> {
    agent.set_status("starting", "starting the container");
    app.runtime.ensure_running(&app.store, project).await?;
    *agent.note.lock().unwrap() = app.runtime.remade_note(project);
    let models = llama::models(&app.router).await.unwrap_or_else(|e| {
        eprintln!("[{project}] router model list failed: {e}");
        vec![]
    });
    let chosen = app.model.resolve(&models, app.default_model.as_deref());
    *agent.models.lock().unwrap() = models.iter().map(|m| m.id.clone()).collect();
    llama::write_agent_config(
        &app.store.agent_dir(project),
        &app.runtime.router_for_agent(),
        &models,
        chosen.as_deref(),
    )?;
    let agent_dir = app.runtime.agent_dir(&app.store, project);
    let mut argv = app.runtime.pi_command(&app.pi);
    argv.extend(["--mode", "rpc"].map(String::from));
    match start {
        Start::Continue => argv.push("--continue".into()),
        Start::New => {}
        Start::Session(file) => {
            argv.extend(["--session".into(), format!("{agent_dir}/sessions/{file}")])
        }
    }
    argv.extend(["--session-dir".into(), format!("{agent_dir}/sessions")]);
    let mut env = vec![
        ("PI_CODING_AGENT_DIR".to_string(), agent_dir.clone()),
        ("PI_OFFLINE".to_string(), "1".to_string()),
    ];
    if is_chat(project) {
        search::serve(app, project)?;
        let tools = if agent.web.loaded || agent.files_loaded {
            let o = search::pi_options(
                &app.store.agent_dir(project),
                &agent_dir,
                agent.web.loaded,
                agent.files_loaded,
            )?;
            env.push(o.env);
            Some(o.flags)
        } else {
            None
        };
        argv.extend(chat_flags(tools));
    }
    let spec = app.runtime.exec(&app.store, project, &argv, &env, false)?;
    let mut child = spec
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    agent.set_status("running", "");
    // --continue reopens the last conversation on its own model.
    if let Some(m) = chosen {
        agent.use_model(&m);
    }
    agent.ask_state();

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
    let watcher = agent.clone();
    let app2 = app.clone();
    let reader = tokio::spawn(async move {
        // Records end with LF only: a line reader that also splits on U+2028 would break JSON.
        let mut r = BufReader::new(stdout);
        let mut buf = Vec::new();
        let mut underway = Underway::default();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while matches!(buf.last(), Some(b'\n' | b'\r')) {
                        buf.pop();
                    }
                    if !buf.is_empty() {
                        let line = String::from_utf8_lossy(&buf).into_owned();
                        watcher.watch(&line, &app2);
                        let kind: String = line.chars().take(40).collect();
                        let tool = kind.starts_with(r#"{"type":"tool_execution_"#);
                        let line = slim(line);
                        underway.note(if tool { &line } else { &kind }, &line);
                        let replay = messages_answer(&line).map(|id| underway.replay(id));
                        let _ = watcher.events.send(line);
                        // Right behind the messages Pi holds: what it is in the middle of.
                        if let Some(replay) = replay {
                            let _ = watcher.events.send(replay);
                        }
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
    fn exit_status_is_recognised() {
        assert!(is_exit_status(&status_line("exited", "signal: 9")));
        assert!(is_exit_status(&status_with_note(
            "exited",
            "",
            Some("made anew")
        )));
        let v: Value =
            serde_json::from_str(&status_with_note("running", "", Some("made anew"))).unwrap();
        assert_eq!(v["note"], "made anew");
        let v: Value = serde_json::from_str(&status_line("running", "")).unwrap();
        assert!(v.get("note").is_none(), "no note, no field");
        assert!(!is_exit_status(&status_line("running", "")));
        assert!(!is_exit_status(
            r#"{"type":"message_update","text":"\"llmbox_status\" \"pi\":\"exited\""}"#
        ));
    }

    #[test]
    fn token_updates_lose_the_whole_message_but_keep_the_token() {
        // As Pi writes it: "type" first.
        let line = r#"{"type":"message_update","assistantMessageEvent":{"type":"toolcall_delta","contentIndex":1,"delta":"lo","partial":{"content":["big"]}},"message":{"content":["big"]}}"#
            .to_string();
        let v: Value = serde_json::from_str(&slim(line)).unwrap();
        assert_eq!(
            v,
            json!({"type": "message_update", "assistantMessageEvent": {"type": "toolcall_delta", "contentIndex": 1, "delta": "lo"}})
        );
        let end = r#"{"type":"message_end","message":{"content":["big"]}}"#;
        assert_eq!(slim(end.to_string()), end, "other records pass as they are");
        assert_eq!(
            slim("{\"type\":\"message_update\" broken".into()),
            "{\"type\":\"message_update\" broken"
        );
    }

    #[test]
    fn follows_runs_and_conversation_changes() {
        assert_eq!(
            watched(r#"{"type":"agent_start"}"#),
            Some(Watched::Running(true))
        );
        assert_eq!(
            watched(r#"{"type":"agent_settled","aborted":false}"#),
            Some(Watched::Running(false))
        );
        assert_eq!(
            watched(r#"{"type":"compaction_end","reason":"manual"}"#),
            Some(Watched::Compacting(false))
        );
        for changed in [
            r#"{"id":"r1","type":"response","command":"new_session","success":true,"data":{"cancelled":false}}"#,
            r#"{"id":"r2","type":"response","command":"switch_session","success":true}"#,
        ] {
            assert_eq!(
                watched(changed),
                Some(Watched::ConversationChanged),
                "{changed}"
            );
        }
        assert_eq!(
            watched(
                r#"{"id":"x","type":"response","command":"get_state","success":true,"data":{"sessionFile":"/agent/sessions/2026_a.jsonl","isStreaming":false}}"#
            ),
            Some(Watched::Holds(Some("2026_a.jsonl".into())))
        );
        assert_eq!(
            watched(
                r#"{"id":"x","type":"response","command":"get_state","success":true,"data":{}}"#
            ),
            Some(Watched::Holds(None))
        );
        for not in [
            r#"{"id":"r3","type":"response","command":"new_session","success":true,"data":{"cancelled":true}}"#,
            r#"{"id":"r4","type":"response","command":"switch_session","success":false,"error":"x"}"#,
            r#"{"id":"r5","type":"response","command":"get_messages","success":true}"#,
            r#"{"type":"message_update","text":"{\"type\":\"agent_start\"}"}"#,
        ] {
            assert_eq!(watched(not), None, "{not}");
        }
    }

    #[test]
    fn what_pi_is_in_the_middle_of_follows_its_list_of_messages() {
        let mut u = Underway::default();
        for line in [
            r#"{"type":"message_start","message":{"role":"assistant"}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"old"}}"#,
            r#"{"type":"message_end","message":{"role":"assistant"}}"#,
            r#"{"type":"tool_execution_start","toolCallId":"t1","toolName":"bash","args":{}}"#,
            r#"{"type":"tool_execution_update","toolCallId":"t1","partialResult":"a"}"#,
            r#"{"type":"tool_execution_update","toolCallId":"t1","partialResult":"ab"}"#,
            r#"{"type":"tool_execution_start","toolCallId":"t0","toolName":"read","args":{}}"#,
            r#"{"type":"tool_execution_end","toolCallId":"t0","result":"x"}"#,
            r#"{"type":"message_start","message":{"role":"assistant"}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"He"}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"llo"}}"#,
            r#"{"id":"x","type":"response","command":"get_state","success":true}"#,
        ] {
            u.note(line, &slim(line.to_string()));
        }
        let id = messages_answer(
            r#"{"id":"c1-7","type":"response","command":"get_messages","success":true,"data":{"messages":[]}}"#,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&u.replay(id)).unwrap();
        assert_eq!(
            (&v["type"], &v["for"]),
            (&json!("llmbox_replay"), &json!("c1-7"))
        );
        let events = v["events"].as_array().unwrap();
        // The message being written, then the command that runs with its output so far.
        assert_eq!(events.len(), 5);
        assert_eq!(events[0]["type"], "message_start");
        assert_eq!(events[2]["assistantMessageEvent"]["delta"], "llo");
        assert_eq!(events[3]["type"], "tool_execution_start");
        assert_eq!(events[4]["partialResult"], "ab");
        // Finished or stopped: nothing is in the middle.
        for line in [
            r#"{"type":"message_end","message":{}}"#,
            r#"{"type":"agent_settled","aborted":true}"#,
        ] {
            u.note(line, line);
        }
        let v: Value = serde_json::from_str(&u.replay("7")).unwrap();
        assert_eq!(v, json!({"type": "llmbox_replay", "for": 7, "events": []}));
        for not in [
            r#"{"id":"c1","type":"response","command":"get_messages","success":false,"error":"x"}"#,
            r#"{"id":"c1","type":"response","command":"get_state","success":true}"#,
            r#"{"type":"message_update","text":"\"command\":\"get_messages\",\"success\":true"}"#,
        ] {
            assert_eq!(messages_answer(not), None, "{not}");
        }
    }

    #[test]
    fn the_page_s_own_commands_are_told_apart() {
        assert_eq!(
            open_request(r#"{"type":"llmbox_open","chat":"2026_a.jsonl","id":"c-1"}"#),
            Some((json!("c-1"), "2026_a.jsonl".to_string()))
        );
        assert_eq!(
            open_request(r#"{"type":"prompt","message":"llmbox_open"}"#),
            None
        );
        assert_eq!(
            starts_work(r#"{"type":"prompt","message":"x","id":"c-2"}"#),
            Some(json!("c-2"))
        );
        assert_eq!(
            starts_work(r#"{"type":"steer","message":"\"prompt\""}"#),
            None
        );
    }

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
            r#"{"type":"set_model","provider":"llm-box","modelId":"big"}"#,
        ] {
            assert!(check(bad, "/agent/sessions").is_err(), "{bad}");
        }
        assert_eq!(
            check(r#"{"type":"abort"}"#, "/s").unwrap(),
            json!({"type": "abort"})
        );
        // Taking waiting messages back.
        assert!(check(r#"{"type":"clear_queue"}"#, "/s").is_ok());
    }

    #[test]
    fn one_waiting_message_is_named_by_kind_place_and_text() {
        let ok = r#"{"type":"take_queued","id":"c1","kind":"followUp","pos":1,"text":"b"}"#;
        assert_eq!(check(ok, "/s").unwrap()["text"], "b");
        for bad in [
            r#"{"type":"take_queued","kind":"other","pos":1,"text":"b"}"#,
            r#"{"type":"take_queued","kind":"steer","pos":-1,"text":"b"}"#,
            r#"{"type":"take_queued","kind":"steer","pos":0,"text":""}"#,
            r#"{"type":"take_queued","kind":"steer","pos":0}"#,
        ] {
            assert!(check(bad, "/s").is_err(), "{bad}");
        }
    }

    #[test]
    fn the_other_waiting_messages_keep_their_order_and_kind() {
        let rest = |v: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
            v.iter().map(|(k, t)| (*k, t.to_string())).collect()
        };
        let data = json!({"steering": ["s1", "a"], "followUp": ["a", "b", "a", "c"]});
        assert_eq!(
            without(&data, "followUp", 1, "b"),
            (
                true,
                rest(&[
                    ("steer", "s1"),
                    ("steer", "a"),
                    ("followUp", "a"),
                    ("followUp", "a"),
                    ("followUp", "c")
                ])
            )
        );
        // The same text several times: the one of that kind nearest to the page's place.
        assert_eq!(
            without(&data, "followUp", 2, "a").1,
            rest(&[
                ("steer", "s1"),
                ("steer", "a"),
                ("followUp", "a"),
                ("followUp", "b"),
                ("followUp", "c")
            ])
        );
        assert_eq!(
            without(&data, "steer", 1, "a").1,
            rest(&[
                ("steer", "s1"),
                ("followUp", "a"),
                ("followUp", "b"),
                ("followUp", "a"),
                ("followUp", "c")
            ])
        );
        // The agent took two messages meanwhile: the page's place is too high, the text decides.
        let later = json!({"steering": [], "followUp": ["c", "d"]});
        assert_eq!(
            without(&later, "followUp", 3, "d"),
            (true, rest(&[("followUp", "c")]))
        );
        // The agent took that very message: nothing is left out, nothing is sent in its place.
        assert_eq!(
            without(&later, "followUp", 0, "a"),
            (false, rest(&[("followUp", "c"), ("followUp", "d")]))
        );
        assert_eq!(without(&json!({}), "steer", 0, "a"), (false, vec![]));

        // While the agent works: a prompt that Pi queues, or starts with if the agent just ended.
        assert_eq!(
            requeue("followUp", "c", false, "x"),
            json!({"id": "x", "type": "prompt", "message": "c", "streamingBehavior": "followUp"})
        );
        // Idle (after Stop) or compacting: only queued.
        assert_eq!(
            requeue("followUp", "c", true, "x"),
            json!({"id": "x", "type": "follow_up", "message": "c"})
        );
        assert_eq!(
            requeue("steer", "c", true, "x"),
            json!({"id": "x", "type": "steer", "message": "c"})
        );
    }
}
