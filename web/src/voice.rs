// SPDX-License-Identifier: GPL-3.0-or-later
//! Speaking instead of typing: the page sends what its microphone hears over a WebSocket (binary
//! frames: 16-bit samples, one channel, 16 kHz; the text frame `end` when the person has
//! finished), and gets the words while they are spoken. The work is done by `bin/voice`, one
//! process for each person speaking, on the processor of the box. The sound is kept nowhere.
//!
//! Its answers go to the page as they are, one JSON a frame: `ready`; `text` (stays as it is)
//! with `more` (may still change); `end` with the last; `error` in words for the person.

use std::{io, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::Semaphore,
};

use crate::{
    App,
    accounts::{self, Person, Who},
    permissions::Permission,
    refused, text,
};

/// How many may speak at the same time: each takes four threads of the processor, half of the
/// time on an older one.
fn at_once() -> usize {
    (std::thread::available_parallelism().map_or(4, |n| n.get()) / 4).clamp(1, 3)
}
/// One message is no longer than this; then what was said is written, and it ends.
const LONGEST: Duration = Duration::from_secs(600);
/// For the last words, after the person has finished.
const LAST_WORDS: Duration = Duration::from_secs(20);

pub struct Voice {
    program: PathBuf,
    dir: PathBuf,
    places: Semaphore,
}

impl Voice {
    pub fn new(program: PathBuf, dir: PathBuf) -> Voice {
        Voice {
            program,
            dir,
            places: Semaphore::new(at_once()),
        }
    }

    /// Whether root turned it on (`llm-box voice on`).
    fn on(&self) -> bool {
        self.dir.join("ready").exists()
    }

    #[cfg(test)]
    pub fn free_places(&self) -> usize {
        self.places.available_permits()
    }

    #[cfg(test)]
    pub fn dir_for_tests(&self) -> &std::path::Path {
        &self.dir
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/voice", get(status))
        .route("/api/voice/listen", get(listen))
}

async fn status(State(app): State<Arc<App>>) -> Response {
    Json(json!({"on": app.voice.on()})).into_response()
}

#[derive(Deserialize)]
struct Asked {
    #[serde(default)]
    language: String,
}

async fn listen(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Query(q): Query<Asked>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Voice) {
        return no;
    }
    if !app.voice.on() {
        return text(StatusCode::NOT_FOUND, "voice input is not turned on");
    }
    let language = if q.language.is_empty() {
        "auto".to_string()
    } else {
        q.language
    };
    if language.len() > 8 || !language.bytes().all(|b| b.is_ascii_lowercase()) {
        return text(StatusCode::BAD_REQUEST, "no such language");
    }
    ws.on_upgrade(move |socket| async move {
        serve(&app, &who, &language, socket).await;
    })
}

async fn serve(app: &App, who: &Person, language: &str, socket: WebSocket) {
    let (mut tx, mut rx) = socket.split();
    let problem = |words: &str| Message::Text(json!({"error": words}).to_string().into());
    let Ok(_place) = app.voice.places.try_acquire() else {
        let _ = tx
            .send(problem(
                "Others are speaking to the box right now: try again in a moment.",
            ))
            .await;
        let _ = tx.close().await;
        return;
    };
    // When the page goes away, so does the program.
    let child = tokio::process::Command::new(&app.voice.program)
        .args(["listen", language])
        .env("LLM_BOX_VOICE_DIR", &app.voice.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let words = if e.kind() == io::ErrorKind::NotFound {
                "The voice program is not installed on the box: sudo llm-box update".to_string()
            } else {
                format!("The voice program does not start: {e}")
            };
            let _ = tx.send(problem(&words)).await;
            let _ = tx.close().await;
            return;
        }
    };
    let mut lines = BufReader::new(child.stdout.take().expect("piped")).lines();
    // Written by a task of its own: a program that is behind must not hold up its own answers.
    let mut stdin = child.stdin.take().expect("piped");
    let (sound, mut heard) = tokio::sync::mpsc::channel::<axum::body::Bytes>(64);
    let writer = tokio::spawn(async move {
        while let Some(bytes) = heard.recv().await {
            if stdin.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let mut sound = Some(sound);
    let mut check = tokio::time::interval(Duration::from_secs(5));
    let until = tokio::time::sleep(LONGEST);
    tokio::pin!(until);
    loop {
        let finished = sound.is_none();
        tokio::select! {
            _ = check.tick() => if !accounts::still(app, who, None)
                || !app.permissions.read().allows_to(Permission::Voice, who.admin) { break },
            _ = &mut until => {
                // The time is over: once for the sound, once more for a program that hangs.
                if sound.take().is_none() {
                    let _ = tx.send(problem("The last words did not come: the box is busy.")).await;
                    break;
                }
                until.as_mut().reset(tokio::time::Instant::now() + LAST_WORDS);
            }
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    let last = serde_json::from_str::<serde_json::Value>(&line).is_ok_and(|v| v["end"] == true);
                    if tx.send(Message::Text(line.into())).await.is_err() || last { break }
                }
                _ => {
                    let _ = tx.send(problem("The voice program stopped. The box's log says why: llm-box report")).await;
                    break;
                }
            },
            msg = rx.next() => match msg {
                Some(Ok(Message::Binary(b))) => if let Some(s) = &sound {
                    // Full: the program is seconds behind. The page's sound waits in the socket.
                    if s.send(b).await.is_err() { sound = None }
                },
                Some(Ok(Message::Text(t))) if t.as_str() == "end" && !finished => {
                    sound = None;
                    until.as_mut().reset(tokio::time::Instant::now() + LAST_WORDS);
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    writer.abort();
    let _ = child.kill().await;
    let _ = tx.close().await;
}
