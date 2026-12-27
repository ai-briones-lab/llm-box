// SPDX-License-Identifier: GPL-3.0-or-later
//! Mail in the page: each person connects a mailbox of their own, reads what a mail says and
//! asks, and puts a reply among its drafts. The work is done by `bin/mail`, the same program as
//! `llm-box mail`: one process for each request, told what to do on stdin. It holds no code that
//! sends, and opens the mailbox for reading only.
//!
//! The mailbox and its password stand in a file of the person's own under `STATE/mail`, which
//! only the server's user and root can read, and go with the account. The password is taken over
//! an encrypted connection only, or from this machine.

use std::{io, path::PathBuf, process::Stdio, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::{
    App,
    accounts::{Person, Who},
    https, io_error,
    permissions::Permission,
    refused, text,
};

/// Set by `https::on_encrypted`: this request came over the encrypted port.
#[derive(Clone, Copy)]
pub struct Encrypted;

pub struct Mail {
    program: PathBuf,
    dir: PathBuf,
    /// A mail takes the model a while: two at a time, the others wait their turn.
    reading: tokio::sync::Semaphore,
    /// Connections to mail servers at the same time, for everybody together.
    open: tokio::sync::Semaphore,
}

const LOOK: Duration = Duration::from_secs(120);
const READ: Duration = Duration::from_secs(900);

impl Mail {
    pub fn new(program: PathBuf, state: &std::path::Path) -> Mail {
        Mail {
            program,
            dir: state.join("mail"),
            reading: tokio::sync::Semaphore::new(2),
            open: tokio::sync::Semaphore::new(8),
        }
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.json", file_name(id)))
    }
}

/// The first account has an empty id; the others' are letters and digits.
fn file_name(id: &str) -> &str {
    if id.is_empty() { "first" } else { id }
}

/// Takes away the mailbox of an account that goes: its password has no use any more.
pub fn forget(state: &std::path::Path, id: &str) -> io::Result<()> {
    match std::fs::remove_file(state.join("mail").join(format!("{}.json", file_name(id)))) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/mail", get(status).put(setup).delete(remove))
        .route("/api/mail/list", get(list))
        .route("/api/mail/{id}", get(open))
        .route("/api/mail/{id}/read", post(read))
        .route("/api/mail/{id}/draft", post(draft))
}

/// Whether what the browser sends is safe from others on the network.
fn private(encrypted: Option<Extension<Encrypted>>, headers: &HeaderMap) -> bool {
    encrypted.is_some() || https::host(headers).is_some_and(https::is_this_machine)
}

fn not_allowed(app: &App, who: &Person) -> Option<Response> {
    if who.all {
        return Some(text(
            StatusCode::FORBIDDEN,
            "a mailbox belongs to a person: sign in with an account",
        ));
    }
    refused(app, who, Permission::Mail)
}

async fn status(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    encrypted: Option<Extension<Encrypted>>,
    headers: HeaderMap,
) -> Response {
    if let Some(r) = not_allowed(&app, &who) {
        return r;
    }
    let address = std::fs::read(app.mail.file(&who.id))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|c| c["address"].as_str().map(String::from));
    Json(json!({"address": address, "private": private(encrypted, &headers)})).into_response()
}

#[derive(Deserialize)]
struct Setup {
    address: String,
    password: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    user: String,
}

async fn setup(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    encrypted: Option<Extension<Encrypted>>,
    headers: HeaderMap,
    Json(s): Json<Setup>,
) -> Response {
    if let Some(r) = not_allowed(&app, &who) {
        return r;
    }
    if !private(encrypted, &headers) {
        return text(
            StatusCode::FORBIDDEN,
            "The password of a mailbox is taken over an encrypted connection only. Whoever looks after the box can turn it on: sudo llm-box https on",
        );
    }
    let ask = json!({"do": "setup", "address": s.address, "password": s.password, "host": s.host, "port": s.port, "user": s.user});
    run(&app, &who, ask, LOOK).await
}

async fn remove(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    // Also when mail was forbidden since: giving a password back is always possible.
    if who.all {
        return text(StatusCode::FORBIDDEN, "a mailbox belongs to a person");
    }
    match forget(&app.store.state, &who.id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => io_error(e),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    n: Option<u16>,
}

async fn list(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Query(q): Query<ListQuery>,
) -> Response {
    run(
        &app,
        &who,
        json!({"do": "list", "n": q.n.unwrap_or(30)}),
        LOOK,
    )
    .await
}

async fn open(State(app): State<Arc<App>>, Extension(who): Who, Path(id): Path<u32>) -> Response {
    run(&app, &who, json!({"do": "open", "id": id}), LOOK).await
}

#[derive(Deserialize)]
struct Read {
    /// What the person wants to answer, in their own words.
    #[serde(default)]
    hint: String,
}

async fn read(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(id): Path<u32>,
    Json(r): Json<Read>,
) -> Response {
    let Ok(_turn) = app.mail.reading.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    run(
        &app,
        &who,
        json!({"do": "read", "id": id, "hint": r.hint}),
        READ,
    )
    .await
}

#[derive(Deserialize)]
struct Draft {
    text: String,
}

async fn draft(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(id): Path<u32>,
    Json(d): Json<Draft>,
) -> Response {
    run(
        &app,
        &who,
        json!({"do": "draft", "id": id, "text": d.text}),
        LOOK,
    )
    .await
}

/// One run of the program for this person. When the browser goes away, so does the program.
async fn run(app: &App, who: &Person, ask: Value, most: Duration) -> Response {
    if let Some(r) = not_allowed(app, who) {
        return r;
    }
    let file = app.mail.file(&who.id);
    if ask["do"] != "setup" && !file.exists() {
        return text(StatusCode::NOT_FOUND, "no mailbox is connected");
    }
    let Ok(_place) = app.mail.open.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut c = tokio::process::Command::new(&app.mail.program);
    c.arg("page")
        .env("LLM_BOX_MAIL_CONF", &file)
        .env("LLAMA_BASE_URL", &app.router)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    if let Some(model) = app.model.current() {
        c.env("LLM_BOX_MAIL_MODEL", model);
    }
    let work = async {
        let mut child = c.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(ask.to_string().as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    let out = match tokio::time::timeout(most, work).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) if e.kind() == io::ErrorKind::NotFound => {
            return text(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the mail program is not installed on the box: sudo llm-box web",
            );
        }
        Ok(Err(e)) => return io_error(e),
        Err(_) => return text(StatusCode::GATEWAY_TIMEOUT, "this took too long: try again"),
    };
    match serde_json::from_slice::<Value>(&out.stdout) {
        Ok(v) if out.status.success() => Json(v).into_response(),
        Ok(v) => text(
            StatusCode::BAD_GATEWAY,
            v["error"].as_str().unwrap_or("the mail program failed"),
        ),
        Err(_) => text(StatusCode::BAD_GATEWAY, "the mail program failed"),
    }
}
