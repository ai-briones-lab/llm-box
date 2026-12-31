// SPDX-License-Identifier: GPL-3.0-or-later
//! Code completion in the editor of a person's own computer: whoever can sign in to the page
//! makes a key there for their editor, and the suggestions come through the page's address. The
//! work is done by the small model of `llm-box complete`, which answers on this machine only.
//!
//! The key opens these two addresses and nothing else, and neither the page's cookie nor the
//! box's own key opens them. It is shown once; the box keeps its hash, beside a mark of the
//! account as it was: a new password, another role or the end of the account ends the key too.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::{
    App, accounts,
    accounts::{Person, Who},
    auth::{self, Account},
    https, llama,
    mailbox::{self, Encrypted},
    permissions::Permission,
    refused, same_origin, text,
};

/// The text around the cursor, and pieces of other files that an editor adds.
const MOST_ASKED: usize = 256 * 1024;
/// Tokens of one suggestion: a few lines.
const LONGEST: i64 = 128;
/// An editor asks again at each pause of the typing, often before the last answer is there: one
/// person has no more than this at work, and the model has four places.
const AT_ONCE: usize = 2;
const WAIT: Duration = Duration::from_secs(2);

/// What an editor may say to the model, of all that llama.cpp takes.
const FIELDS: [&str; 16] = [
    "prompt",
    "suffix",
    "input_prefix",
    "input_suffix",
    "input_extra",
    "n_indent",
    "temperature",
    "top_k",
    "top_p",
    "samplers",
    "seed",
    "stop",
    "cache_prompt",
    "t_max_prompt_ms",
    "t_max_predict_ms",
    "response_fields",
];

pub struct Complete {
    dir: PathBuf,
    url: String,
    /// The places of each person, by the account's id.
    places: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Complete {
    pub fn new(dir: PathBuf, url: String) -> Complete {
        Complete {
            dir,
            url,
            places: Mutex::default(),
        }
    }

    /// Whether root turned it on (`llm-box complete on`).
    fn on(&self) -> bool {
        self.dir.join("model.gguf").exists()
    }

    #[cfg(test)]
    pub fn dir_for_tests(&self) -> &Path {
        &self.dir
    }

    fn places_of(&self, id: &str) -> Arc<Semaphore> {
        let mut all = self.places.lock().unwrap_or_else(|e| e.into_inner());
        all.entry(id.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(AT_ONCE)))
            .clone()
    }
}

fn key_file(state: &Path, id: &str) -> PathBuf {
    state.join("complete").join(mailbox::file_name(id))
}

/// Ends the key of an account, if it has one.
pub fn forget(state: &Path, id: &str) -> io::Result<()> {
    match std::fs::remove_file(key_file(state, id)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// The hash of this account's key, unless the account has changed since the key was made.
fn kept(app: &App, a: &Account) -> Option<String> {
    let line = std::fs::read_to_string(key_file(&app.store.state, &a.id)).ok()?;
    let (hash, mark) = line.trim().split_once(' ')?;
    auth::same(mark.as_bytes(), app.keys.editor_mark(a).as_bytes()).then(|| hash.to_string())
}

fn account(app: &App, id: &str) -> Option<Account> {
    let all = accounts::read(&app.account_file);
    all.into_iter().find(|a| a.id == id)
}

/// What the page asks, for the person who is signed in.
pub fn page_routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/complete", get(status))
        .route("/api/complete/key", post(new_key).delete(end_key))
}

/// What the editors ask, with the key of a person.
pub fn editor_routes() -> Router<Arc<App>> {
    Router::new()
        .route("/complete/v1/completions", post(completions))
        .route("/complete/infill", post(infill))
}

fn not_allowed(app: &App, who: &Person) -> Option<Response> {
    if who.all {
        return Some(text(
            StatusCode::FORBIDDEN,
            "a key for an editor belongs to a person: sign in with an account",
        ));
    }
    refused(app, who, Permission::Complete)
}

async fn status(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    encrypted: Option<Extension<Encrypted>>,
    headers: HeaderMap,
) -> Response {
    if let Some(no) = not_allowed(&app, &who) {
        return no;
    }
    let key = account(&app, &who.id).is_some_and(|a| kept(&app, &a).is_some());
    Json(json!({
        "on": app.complete.on(),
        "key": key,
        "private": https::private(encrypted.is_some(), &headers),
    }))
    .into_response()
}

/// A new key; the one before ends.
async fn new_key(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    if let Some(no) = not_allowed(&app, &who) {
        return no;
    }
    if !app.complete.on() {
        return not_on();
    }
    let Some(a) = account(&app, &who.id) else {
        return text(StatusCode::FORBIDDEN, "this account is gone");
    };
    let made = auth::random_key().and_then(|key| {
        let file = key_file(&app.store.state, &a.id);
        std::fs::create_dir_all(app.store.state.join("complete"))?;
        auth::write_whole(
            &file,
            &format!("{} {}\n", hash(&key), app.keys.editor_mark(&a)),
        )?;
        Ok(key)
    });
    match made {
        Ok(key) => (
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({"key": key})),
        )
            .into_response(),
        Err(e) => crate::io_error(e),
    }
}

/// Always allowed: it only takes away.
async fn end_key(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    if who.all {
        return text(StatusCode::FORBIDDEN, "the box's key has no key of its own");
    }
    match forget(&app.store.state, &who.id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => crate::io_error(e),
    }
}

fn not_on() -> Response {
    text(
        StatusCode::NOT_FOUND,
        "code completion is not turned on: sudo llm-box complete on",
    )
}

async fn completions(State(app): State<Arc<App>>, req: Request) -> Response {
    ask(&app, "/v1/completions", req).await
}

async fn infill(State(app): State<Arc<App>>, req: Request) -> Response {
    ask(&app, "/infill", req).await
}

/// Whose key it is.
fn editor_of(app: &App, headers: &HeaderMap) -> Option<Person> {
    let key = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?
        .trim();
    let asked = hash(key);
    accounts::read(&app.account_file)
        .iter()
        .find(|a| kept(app, a).is_some_and(|h| auth::same(h.as_bytes(), asked.as_bytes())))
        .map(Person::of)
}

/// The request as the model gets it: only the known fields, a short answer, in one piece.
fn cleaned(asked: &Value) -> Option<Value> {
    let asked = asked.as_object()?;
    // A list would be many texts at once.
    if asked.get("prompt").is_some_and(|p| !p.is_string()) {
        return None;
    }
    let mut out: serde_json::Map<String, Value> = FIELDS
        .iter()
        .filter_map(|f| Some((f.to_string(), asked.get(*f)?.clone())))
        .collect();
    let length = ["n_predict", "max_tokens"]
        .iter()
        .find_map(|f| asked.get(*f)?.as_i64())
        .filter(|n| (0..=LONGEST).contains(n))
        .unwrap_or(LONGEST);
    out.insert("n_predict".into(), json!(length));
    out.insert("max_tokens".into(), json!(length));
    out.insert("stream".into(), json!(false));
    Some(Value::Object(out))
}

async fn ask(app: &App, path: &str, req: Request) -> Response {
    let Some(who) = editor_of(app, req.headers()) else {
        return text(
            StatusCode::UNAUTHORIZED,
            "this box does not know this key: make a new one in the page, under your name",
        );
    };
    if !same_origin(req.headers()) {
        return text(StatusCode::FORBIDDEN, "request from another site");
    }
    if let Some(no) = refused(app, &who, Permission::Complete) {
        return no;
    }
    if !app.complete.on() {
        return not_on();
    }
    let Ok(body) = to_bytes(req.into_body(), MOST_ASKED).await else {
        return text(StatusCode::PAYLOAD_TOO_LARGE, "this is too much text");
    };
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let Some(clean) = cleaned(&asked) else {
        return text(StatusCode::BAD_REQUEST, "this is not a request for code");
    };
    let places = app.complete.places_of(&who.id);
    let Ok(Ok(_place)) = tokio::time::timeout(WAIT, places.acquire()).await else {
        return text(
            StatusCode::TOO_MANY_REQUESTS,
            "your editor asks faster than the model answers",
        );
    };
    match llama::post_json(&app.complete.url, path, &clean).await {
        // An editor that wants the words as they come gets them in one piece.
        Ok(v) if asked["stream"] == true => (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {v}\n\ndata: [DONE]\n\n"),
        )
            .into_response(),
        Ok(v) => Json(v).into_response(),
        Err(e) if e.to_string().contains(" 400 ") => text(
            StatusCode::BAD_REQUEST,
            "the model does not take this request: the text may be too long for it",
        ),
        Err(e) => {
            eprintln!("llm-box-web: code completion: {e}");
            text(
                StatusCode::BAD_GATEWAY,
                "the model for code does not answer: llm-box complete",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_gets_known_fields_and_a_short_answer_to_give() {
        let c = cleaned(
            &json!({"prompt": "x", "n_predict": -1, "stream": true, "grammar": "g", "id_slot": 2, "n": 50}),
        );
        assert_eq!(
            c,
            Some(json!({"prompt": "x", "n_predict": 128, "max_tokens": 128, "stream": false}))
        );
        let long = cleaned(&json!({"max_tokens": 100000})).unwrap();
        assert_eq!(long["max_tokens"], 128);
        // Zero: an editor that only lets the model read ahead.
        assert_eq!(cleaned(&json!({"n_predict": 0})).unwrap()["n_predict"], 0);
        assert_eq!(cleaned(&json!({"prompt": ["a", "b"]})), None);
        assert_eq!(cleaned(&json!([1])), None);
    }
}
