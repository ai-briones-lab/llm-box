// SPDX-License-Identifier: GPL-3.0-or-later
//! llm-box-web: a light web page to work with the Pi coding agent on a local model, one
//! container per project, with a terminal and a frame that shows the pages the agent writes.

mod accounts;
mod addresses;
mod agent;
mod auth;
mod backup;
mod boxmodel;
mod chatfiles;
mod complete;
mod copies;
mod history;
mod hosts;
mod https;
mod limits;
mod live;
mod llama;
mod mailbox;
mod people;
mod permissions;
mod projects;
mod relay;
mod runtime;
mod search;
mod searchbox;
mod sessions;
mod tar;
mod terminal;
mod voice;
mod weburl;

use std::{io, path::PathBuf, sync::Arc};

use axum::{
    Extension, Form, Json, Router,
    body::Body,
    extract::{Path, Query, Request, State, WebSocketUpgrade, ws::Message},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;

use crate::{
    accounts::{Person, Who},
    agent::Agents,
    auth::Keys,
    permissions::{Permission, Permissions},
    projects::{CHAT, Settings, Store, is_chat},
    runtime::{Podman, Runtime},
};

#[derive(Parser, Debug)]
#[command(version, about)]
pub struct Args {
    /// Address to serve the page on; repeat for several (e.g. 127.0.0.1:9932 and the VPN address).
    #[arg(long, default_value = "127.0.0.1:9932")]
    listen: Vec<String>,
    /// Folder holding one folder per project.
    #[arg(long, default_value = "/srv/llm-box/projects")]
    projects: PathBuf,
    /// The server's own folder: key, project settings, Pi's settings and sessions, router socket.
    #[arg(long, default_value = "/var/lib/llm-box-web")]
    state: PathBuf,
    /// The llama.cpp router.
    #[arg(long, default_value = "http://127.0.0.1:9931")]
    router: String,
    /// `podman`: one container per project. `local`: no container, for development only.
    #[arg(long, default_value = "podman", value_parser = ["podman", "local"])]
    runtime: String,
    #[arg(long, default_value = "localhost/llm-box-agent")]
    image: String,
    #[arg(long, default_value = "podman")]
    podman: String,
    /// How many conversations of one project may work at the same time (they take turns on the
    /// model, each one more makes the others slower).
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u64).range(1..))]
    working_chats: u64,
    /// After this many minutes without use, an agent is stopped in a project that has several
    /// (its conversation stays, and opens again when asked); 0: never.
    #[arg(long, default_value_t = 30)]
    idle_minutes: u64,
    /// The Pi command (split on spaces).
    #[arg(long, default_value = "pi")]
    pi: String,
    /// Pi's first model in a new project; else a loaded model, else the router's first.
    #[arg(long)]
    default_model: Option<String>,
    /// What the page's users may do: written by root (`llm-box permissions`), read at each request.
    #[arg(long, default_value = "/etc/llm-box/permissions")]
    permissions: PathBuf,
    /// For how many people at the same time the chats are made, written by root (see `people`).
    #[arg(long, default_value = "/etc/llm-box/people")]
    people: PathBuf,
    /// Further names the page answers to, one a line, written by root (see `hosts`).
    #[arg(long, default_value = "/etc/llm-box/names")]
    names: PathBuf,
    /// Another model service with the same models, on a graphics card of its own, that shares
    /// the work of --router (`llm-box copies`; see `copies`).
    #[arg(long, value_name = "URL")]
    copy: Vec<String>,
    /// Also serve over an encrypted connection here, with the certificate in --https-dir (see
    /// `https`). The other addresses then serve the page to this machine only.
    #[arg(long, value_name = "ADDRESS:PORT")]
    https: Vec<std::net::SocketAddr>,
    #[arg(long, default_value = "/etc/llm-box/https")]
    https_dir: PathBuf,
    /// The port in the encrypted page's address, when the firewall sends another one here.
    #[arg(long, value_name = "PORT")]
    https_port: Option<u16>,
    /// With these two the server loads each project's network rules in its container.
    #[arg(long, default_value = "nsenter")]
    nsenter: String,
    #[arg(long, default_value = "/usr/sbin/nft")]
    nft: String,
    /// Where root's helper says what it did with the projects' local addresses.
    #[arg(long, default_value = "/run/llm-box-web-addresses")]
    addresses_status: PathBuf,
    /// The models that have a newer version, written by the daily check (`llm-box get --check`).
    #[arg(long, default_value = "/var/lib/llm-box-models/newer.json")]
    newer_models: PathBuf,
    /// Root's word that the chats may search online, and with which image (`llm-box search`).
    #[arg(long, default_value = "/etc/llm-box/search")]
    search_file: PathBuf,
    /// A search side that already listens on this Unix socket, in place of the container
    /// (development and tests).
    #[arg(long)]
    search_socket: Option<PathBuf>,
    /// What the files of all chats may take on the disk together, in MiB.
    #[arg(long, default_value_t = 2048, value_parser = clap::value_parser!(u64).range(1..))]
    chat_files_max_mb: u64,
    /// The largest backup the page may upload to restore a project, in MiB.
    #[arg(long, default_value_t = 10240)]
    restore_max_mb: u64,
    /// The most a restored backup may unpack to, in MiB.
    #[arg(long, default_value_t = 20480)]
    restore_max_unpacked_mb: u64,
    /// The most files, folders and links a restored backup may hold.
    #[arg(long, default_value_t = 500_000)]
    restore_max_entries: u64,
    /// What a restore leaves free on the disk of the projects, in MiB.
    #[arg(long, default_value_t = 1024)]
    restore_keep_free_mb: u64,
    /// The program that reads mailboxes (`mailbox`).
    #[arg(long, default_value = "/usr/local/lib/llm-box/mail")]
    mail_program: PathBuf,
    /// The program that writes down what a person says (`voice`), and the folder of its model:
    /// there once root turned it on (`llm-box voice on`).
    #[arg(long, default_value = "/usr/local/lib/llm-box/voice")]
    voice_program: PathBuf,
    #[arg(long, default_value = "/opt/llm-box-voice")]
    voice_dir: PathBuf,
    /// The small model for code (`llm-box complete on`): its folder, there once root turned it
    /// on, and where it answers.
    #[arg(long, default_value = "/opt/llm-box-complete")]
    complete_dir: PathBuf,
    #[arg(long, default_value = "http://127.0.0.1:9934")]
    complete_url: String,
    /// The Git program that keeps the projects' history (with containers: in the box's image).
    #[arg(long, default_value = "git")]
    git: String,
    /// A file larger than this many MiB is left out of a project's history.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..))]
    history_max_file_mb: u64,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
enum Command {
    /// Sets the name and the password of the box's first account: reads the name, then the
    /// password, one per line on stdin. Who was signed in with it is signed out.
    SetAccount,
    /// The accounts, one a line: name, admin or member, id.
    Accounts,
    /// A new account: name and password on stdin, one per line.
    AddAccount {
        /// Looks after the box: may do what the box keeps for admins.
        #[arg(long)]
        admin: bool,
    },
    /// A new password for an account: name and password on stdin.
    AccountPassword,
    /// Makes an account an admin, or a member again.
    AccountRole {
        name: String,
        #[arg(value_parser = ["admin", "member"])]
        role: String,
    },
    /// Takes an account away. Its chats and projects stay on the disk, its mailbox is forgotten.
    RemoveAccount { name: String },
}

pub struct App {
    pub store: Store,
    pub runtime: Runtime,
    /// What a project's limits are checked against and sized from.
    pub machine: limits::Machine,
    pub keys: Keys,
    /// Read at each request, so `set-account` applies without a restart.
    pub account_file: PathBuf,
    /// One sign-in at a time, each failure held for `login_delay`: about one guess a second.
    pub login_gate: tokio::sync::Mutex<()>,
    pub login_delay: std::time::Duration,
    /// One change of a project's settings at a time: the file of all projects' local
    /// addresses is written from what is saved.
    pub settings_gate: tokio::sync::Mutex<()>,
    pub router: String,
    pub pi: Vec<String>,
    pub default_model: Option<String>,
    pub agents: Agents,
    /// How many conversations of one project may work at the same time.
    pub working_chats: usize,
    /// For how many people the chats are made.
    pub people: people::People,
    pub model: Arc<boxmodel::BoxModel>,
    pub permissions: Arc<Permissions>,
    /// The names the page answers to.
    pub hosts: hosts::Hosts,
    pub addresses_status: PathBuf,
    /// The models that have a newer version (see `list_models`).
    pub newer_models: PathBuf,
    /// The last readings of what is in use, for the page's side panel.
    pub live: live::Live,
    /// What a restore of a backup takes, and one restore at a time.
    pub restore: backup::Caps,
    pub restore_gate: tokio::sync::Mutex<()>,
    /// The search container of the chats, when root has turned the online search on.
    pub search: searchbox::SearchBox,
    /// The folders of the chats and the containers their commands run in.
    pub chatfiles: chatfiles::ChatFiles,
    /// The chat spaces whose extension is listened to (`search::serve`).
    pub chat_sockets: std::sync::Mutex<std::collections::HashSet<String>>,
    /// The projects' history: a commit after each answer, and the way back.
    pub history: history::History,
    /// The mailboxes people connected.
    pub mail: mailbox::Mail,
    /// Speaking instead of typing.
    pub voice: voice::Voice,
    pub complete: complete::Complete,
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args = Args::parse();
    if let Some(command) = &args.command {
        if let Err(e) = on_accounts(command, &args.state, io::stdin().lock(), auth::ITERATIONS) {
            eprintln!("llm-box-web: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let app = Arc::new(build_app(&args).await?);
    search::serve(&app, CHAT)?;
    for space in accounts::chat_spaces(&app.store) {
        search::serve(&app, &space)?;
    }
    if app.search.installed() {
        // Made now rather than at the first search, which would wait for it.
        let app = app.clone();
        tokio::spawn(async move {
            let _ = app.search.ensure(&app.runtime).await;
        });
    }
    {
        // No container of a chat is in use yet; later, those unused for a while go.
        let app = app.clone();
        tokio::spawn(async move {
            chatfiles::tidy(&app, true).await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                chatfiles::tidy(&app, false).await;
            }
        });
    }
    if args.idle_minutes > 0 {
        let (app, idle) = (
            app.clone(),
            std::time::Duration::from_secs(args.idle_minutes * 60),
        );
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                app.agents.sweep(idle);
            }
        });
    }
    let router = routes(app.clone());
    let mut servers = Vec::new();
    let mut plain = router.clone();
    if let Some(first) = args.https.first() {
        let certificate = Arc::new(https::Certificate::load(&args.https_dir)?);
        let port = args.https_port.unwrap_or(first.port());
        plain = https::on_plain(plain, app, certificate.clone(), port);
        for addr in &args.https {
            let tcp = tokio::net::TcpListener::bind(addr)
                .await
                .map_err(|e| io::Error::new(e.kind(), format!("{addr}: {e}")))?;
            let listener = https::Encrypted::new(tcp, certificate.clone())?;
            eprintln!("llm-box-web: serving on https://{addr}");
            servers.push(tokio::spawn(
                axum::serve(listener, https::on_encrypted(router.clone())).into_future(),
            ));
        }
    }
    for addr in &args.listen {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| io::Error::new(e.kind(), format!("{addr}: {e}")))?;
        eprintln!("llm-box-web: serving on http://{addr}");
        servers.push(tokio::spawn(
            axum::serve(listener, plain.clone()).into_future(),
        ));
    }
    for s in servers {
        s.await.map_err(io::Error::other)??;
    }
    Ok(())
}

fn on_accounts(
    command: &Command,
    state: &std::path::Path,
    input: impl io::BufRead,
    iterations: u32,
) -> io::Result<()> {
    let file = state.join("account");
    let mut lines = input.lines();
    let mut next = || -> io::Result<String> {
        let line = lines.next().transpose()?.unwrap_or_default();
        Ok(line.trim_end_matches('\r').to_string())
    };
    let taken = |all: &[auth::Account], name: &str, id: &str| match all
        .iter()
        .find(|a| a.is_named(name) && a.id != id)
    {
        Some(a) => Err(format!("there is an account '{}' already", a.name)),
        None => Ok(()),
    };
    match command {
        Command::SetAccount => {
            let (name, password) = (next()?, next()?);
            let name = accounts::change(&file, |all| {
                let mut new = auth::Account::new(&name, &password, iterations)?;
                taken(all, &name, "")?;
                let name = new.name.clone();
                match all.iter_mut().find(|a| a.id.is_empty()) {
                    Some(a) => {
                        new.admin = a.admin;
                        *a = new;
                    }
                    None => all.insert(0, new),
                }
                Ok(name)
            })?;
            eprintln!("llm-box-web: account '{name}' saved");
        }
        Command::Accounts => {
            for a in accounts::read(&file) {
                let role = if a.admin { "admin" } else { "member" };
                let id = if a.id.is_empty() { "-" } else { &a.id };
                println!("{}\t{role}\t{id}", a.name);
            }
        }
        Command::AddAccount { admin } => {
            let (name, password) = (next()?, next()?);
            let id = auth::Account::new_id()?;
            accounts::change(&file, |all| {
                let mut new = auth::Account::new(&name, &password, iterations)?;
                taken(all, &name, "?")?;
                // The first one looks after the box, and has what was there before it.
                if !all.is_empty() {
                    (new.id, new.admin) = (id, *admin);
                }
                all.push(new);
                Ok(())
            })?;
        }
        Command::AccountPassword => {
            let (name, password) = (next()?, next()?);
            accounts::change(&file, |all| {
                let a = accounts::find(all, &name)?;
                *a = a.with_password(&password, iterations)?;
                Ok(())
            })?;
        }
        Command::AccountRole { name, role } => accounts::change(&file, |all| {
            accounts::find(all, name)?.admin = role == "admin";
            accounts::still_looked_after(all)
        })?,
        Command::RemoveAccount { name } => accounts::change(&file, |all| {
            let id = accounts::find(all, name)?.id.clone();
            all.retain(|a| a.id != id);
            accounts::still_looked_after(all)?;
            mailbox::forget(state, &id).map_err(|e| e.to_string())?;
            complete::forget(state, &id).map_err(|e| e.to_string())
        })?,
    }
    Ok(())
}

pub async fn build_app(args: &Args) -> io::Result<App> {
    std::fs::create_dir_all(&args.projects)?;
    std::fs::create_dir_all(&args.state)?;
    let keys = Keys::load_or_create(&args.state.join("key"))?;
    let model = Arc::new(boxmodel::BoxModel::load(args.state.join("model")));
    let machine = limits::Machine::detect();
    let people = people::People::load(&args.people);
    let store = Store {
        root: args.projects.clone(),
        state: args.state.clone(),
        chat_limits: people.limits(&machine),
    };
    let permissions = Arc::new(Permissions::new(args.permissions.clone()));
    let runtime = if args.runtime == "local" {
        Runtime::Local {
            router: args.router.clone(),
        }
    } else {
        let socket_dir = args.state.join("run");
        let copies = copies::Copies::new(&args.router, &args.copy)?;
        copies.keep(model.clone());
        relay::serve(&socket_dir.join("router.sock"), copies, model.clone()).await?;
        Runtime::Podman(Podman {
            program: args.podman.clone(),
            image: args.image.clone(),
            socket_dir,
            machine,
            cgroup_root: "/sys/fs/cgroup".into(),
            notes: Default::default(),
            nsenter: args.nsenter.clone(),
            nft: args.nft.clone(),
            permissions: permissions.clone(),
        })
    };
    runtime.remove_outdated_containers(&store).await;
    runtime.secure_running_containers(&store).await;
    backup::remove_leftovers(&store, &runtime).await;
    history::History::remove_keepers(&runtime).await;
    let search = searchbox::SearchBox::new(
        args.search_file.clone(),
        args.state.join("search"),
        args.search_socket.clone(),
    );
    // One left by an earlier server may hold an older reader: it is made anew when needed.
    search.remove(&runtime).await;
    if let Err(e) = addresses::write_union(&store) {
        eprintln!("llm-box-web: the projects' local addresses were not written: {e}");
    }
    Ok(App {
        store,
        runtime,
        machine,
        keys,
        account_file: args.state.join("account"),
        login_gate: tokio::sync::Mutex::new(()),
        login_delay: std::time::Duration::from_secs(1),
        settings_gate: tokio::sync::Mutex::new(()),
        router: args.router.clone(),
        pi: args.pi.split_whitespace().map(String::from).collect(),
        default_model: args.default_model.clone(),
        agents: Agents::default(),
        working_chats: args.working_chats as usize,
        people,
        model,
        permissions,
        addresses_status: args.addresses_status.clone(),
        newer_models: args.newer_models.clone(),
        live: live::Live::default(),
        restore: backup::Caps {
            upload_mb: args.restore_max_mb,
            unpacked_mb: args.restore_max_unpacked_mb,
            entries: args.restore_max_entries,
            keep_free_mb: args.restore_keep_free_mb,
        },
        restore_gate: tokio::sync::Mutex::new(()),
        search,
        chatfiles: chatfiles::ChatFiles::new(args.chat_files_max_mb),
        chat_sockets: Default::default(),
        hosts: hosts::Hosts::of_machine(args.names.clone()),
        mail: mailbox::Mail::new(args.mail_program.clone(), &args.state),
        voice: voice::Voice::new(args.voice_program.clone(), args.voice_dir.clone()),
        complete: complete::Complete::new(args.complete_dir.clone(), args.complete_url.clone()),
        history: history::History::new(args.git.clone(), args.history_max_file_mb),
    })
}

pub fn routes(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/api/projects", get(list_projects).post(create_project))
        .route(
            "/api/projects/{name}",
            axum::routing::patch(update_project).delete(delete_project),
        )
        .route("/api/projects/{name}/rename", post(rename_project))
        .route("/api/projects/{name}/start", post(start_project))
        .route("/api/projects/{name}/stop", post(stop_project))
        .route("/api/projects/{name}/system", get(project_system))
        .route("/api/projects/{name}/reset", post(reset_project))
        .route("/api/projects/{name}/files", get(list_files))
        .route("/api/projects/{name}/sessions", get(list_sessions))
        .route(
            "/api/projects/{name}/sessions/{file}",
            axum::routing::patch(rename_session).delete(delete_session),
        )
        .route("/api/projects/{name}/view", get(view_base))
        .route("/api/projects/{name}/agent", get(agent_socket))
        .route("/api/projects/{name}/terminal", get(terminal_socket))
        .route("/api/projects/{name}/use", get(project_use))
        .route("/api/projects/{name}/backup", get(backup_project))
        .route("/api/restore", get(restore_info).post(restore_project))
        // The chat space (`projects::CHAT`): conversations and their agents, nothing else.
        .route("/api/chat/sessions", get(list_chats))
        .route(
            "/api/chat/sessions/{file}",
            axum::routing::patch(rename_chat).delete(delete_chat),
        )
        .route("/api/chat/agent", get(chat_socket))
        .route("/api/chat/search", get(chat_search))
        .route("/api/chat/search/start", post(start_chat_search))
        // The folder of each chat (`chatfiles`): what it holds, files attached to it.
        .route("/api/chat/files", get(chat_files_status))
        .route("/api/chat/files/{chat}", get(list_chat_files))
        .route("/api/chat/files/{chat}/upload", post(upload_chat_file))
        .route(
            "/api/chat/files/{chat}/file",
            axum::routing::delete(delete_chat_file),
        )
        .route("/api/chat/files/{chat}/archive", get(chat_files_archive))
        .route("/api/use", get(box_use))
        .route("/api/limits", get(limits_info))
        .route("/api/models", get(list_models))
        .route("/api/model", get(get_model).put(set_model))
        .route("/api/permissions", get(get_permissions))
        .route("/api/me", get(me))
        .route("/api/me/password", post(own_password))
        .merge(history::routes())
        .merge(mailbox::routes())
        .merge(voice::routes())
        .merge(complete::page_routes())
        .layer(middleware::from_fn_with_state(
            app.clone(),
            require_own_project,
        ))
        .layer(middleware::from_fn_with_state(app.clone(), require_key));
    Router::new()
        .route("/", get(index))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/static/{file}", get(static_file))
        .route("/view/{token}/{name}/", get(view_root))
        .route("/view/{token}/{name}/{*path}", get(view_file))
        .route("/chatview/{token}/{chat}/{*path}", get(view_chat_file))
        .merge(api)
        // With the key of a person's editor, which opens nothing of the above.
        .merge(complete::editor_routes())
        // Around everything, the sign-in page and the static files too.
        .layer(middleware::from_fn_with_state(
            app.clone(),
            require_own_name,
        ))
        .with_state(app)
}

fn text(status: StatusCode, msg: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        msg.into(),
    )
        .into_response()
}

fn io_error(e: io::Error) -> Response {
    let status = match e.kind() {
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        io::ErrorKind::InvalidInput => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    text(status, e.to_string())
}

/// Who asks: the account of the browser's cookie, or the box itself with its key.
fn who_asks(app: &App, headers: &HeaderMap) -> Option<Person> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|k| app.keys.key_matches(k));
    if bearer {
        return Some(Person::the_box());
    }
    let cookies: Vec<&str> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|h| auth::cookie_value(h, auth::COOKIE))
        .collect();
    if cookies.is_empty() {
        return None;
    }
    accounts::read(&app.account_file)
        .iter()
        .find(|a| cookies.iter().any(|c| app.keys.cookie_matches(a, c)))
        .map(Person::of)
}

/// A browser always sends Origin on WebSockets and on POST: it must be this page's own.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    origin.split_once("://").map(|(_, h)| h) == Some(host)
}

/// The answer to what the box's permissions (see `permissions`) do not let this person do, or
/// None.
pub fn refused(app: &App, who: &Person, p: Permission) -> Option<Response> {
    let read = app.permissions.read();
    if read.allows_to(p, who.admin) {
        return None;
    }
    Some(text(
        StatusCode::FORBIDDEN,
        if read.allows(p) {
            format!(
                "Only those who look after this box may {} here. One of them can do it, or allow it to all: sudo llm-box permissions {} on",
                p.what(),
                p.name()
            )
        } else {
            format!(
                "This box does not let the page {}. Whoever looks after the box can allow it: sudo llm-box permissions {} on",
                p.what(),
                p.name()
            )
        },
    ))
}

/// What this person may do, for the page to show only the controls that work:
/// `{"create": true, ...}`.
async fn get_permissions(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    let read = app.permissions.read();
    let all: serde_json::Map<String, serde_json::Value> = Permission::ALL
        .iter()
        .map(|p| (p.name().to_string(), json!(read.allows_to(*p, who.admin))))
        .collect();
    Json(all).into_response()
}

/// Who is signed in, and the others a project can be shared with.
async fn me(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    let others: Vec<serde_json::Value> = accounts::read(&app.account_file)
        .iter()
        .filter(|a| a.id != who.id)
        .map(|a| json!({"id": a.id, "name": a.name}))
        .collect();
    Json(json!({"name": who.name, "admin": who.admin, "box": who.all, "others": others}))
        .into_response()
}

#[derive(Deserialize)]
struct NewPassword {
    old: String,
    new: String,
}

/// A person's own new password. The browser that asked stays signed in, the others are out.
async fn own_password(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Json(p): Json<NewPassword>,
) -> Response {
    if who.all {
        return text(StatusCode::BAD_REQUEST, "the box's key has no password");
    }
    // As a sign-in: one at a time, and a wrong password takes a second.
    let _gate = app.login_gate.lock().await;
    let (file, id) = (app.account_file.clone(), who.id.clone());
    let changed = tokio::task::spawn_blocking(move || {
        accounts::change(&file, |all| {
            let a = all
                .iter_mut()
                .find(|a| a.id == id)
                .ok_or("this account is gone")?;
            if !a.matches(&a.name, &p.old) {
                return Err("wrong".into());
            }
            *a = a.with_password(&p.new, auth::ITERATIONS)?;
            Ok(a.clone())
        })
    })
    .await
    .unwrap_or_else(|e| Err(io::Error::other(e)));
    match changed {
        Ok(a) => signed_in(&app, &a, StatusCode::NO_CONTENT.into_response()),
        Err(e) if e.to_string() == "wrong" => {
            tokio::time::sleep(app.login_delay).await;
            text(
                StatusCode::FORBIDDEN,
                "The password you have now is another one.",
            )
        }
        Err(e) => io_error(e),
    }
}

async fn logout(headers: HeaderMap) -> Response {
    if !same_origin(&headers) {
        return text(StatusCode::FORBIDDEN, "request from another site");
    }
    let mut r = Redirect::to("/login").into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("llmbox=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"),
    );
    r
}

/// Puts the account's cookie on an answer.
fn signed_in(app: &App, account: &auth::Account, mut answer: Response) -> Response {
    let cookie = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
        auth::COOKIE,
        app.keys.session_cookie(account)
    );
    answer.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("ascii"),
    );
    answer
}

async fn require_key(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    let Some(who) = who_asks(&app, req.headers()) else {
        return text(StatusCode::UNAUTHORIZED, "not signed in");
    };
    if !same_origin(req.headers()) {
        return text(StatusCode::FORBIDDEN, "request from another site");
    }
    req.extensions_mut().insert(Arc::new(who));
    next.run(req).await
}

/// Every address of a project (`/api/projects/{name}...`) is only for those who see it: for
/// the others there is no such project. The name is taken as the handlers take it.
async fn require_own_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    params: axum::extract::RawPathParams,
    req: Request,
    next: Next,
) -> Response {
    if !who.all && req.uri().path().starts_with("/api/projects/") {
        let name = params.iter().find(|(k, _)| *k == "name").map(|(_, v)| v);
        let seen = name.is_some_and(|name| sees(&app, &who, name));
        if !seen {
            return io_error(io::Error::new(
                io::ErrorKind::NotFound,
                "no such project or file",
            ));
        }
    }
    next.run(req).await
}

fn sees(app: &App, who: &Person, project: &str) -> bool {
    app.store.project_dir(project).is_ok()
        && who.sees(
            &app.store.settings(project),
            &accounts::read(&app.account_file),
        )
}

/// Refuses a request made for a name that is not the box's (see `hosts`).
async fn require_own_name(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    if let Some(name) = app.hosts.refuses(req.uri(), req.headers()) {
        return text(
            StatusCode::FORBIDDEN,
            format!(
                "llm-box does not answer to the name '{name}'. Open the page by the box's address, such as http://192.168.1.50.\n\
                 If this name is really the box's, add it (without a port) as a line of its own to /etc/llm-box/names on the box:\n\
                 sudo nano /etc/llm-box/names"
            ),
        );
    }
    next.run(req).await
}

const INDEX: &str = include_str!("../static/index.html");
/// The chat shows what the model writes, which a web page it read may have steered: only this
/// site's own script files run, whatever ends up in the page. ws: and wss: for older Safari, whose
/// 'self' does not cover WebSockets. Styles stay open: xterm.js adds its own.
const PAGE_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self' ws: wss:; frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'";
const LOGIN: &str = include_str!("../static/login.html");

fn html(body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        body,
    )
        .into_response()
}

async fn index(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if who_asks(&app, &headers).is_some() {
        let mut r = html(INDEX);
        r.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(PAGE_POLICY),
        );
        r
    } else {
        Redirect::to("/login").into_response()
    }
}

async fn login_page() -> Response {
    html(LOGIN)
}

#[derive(Deserialize)]
struct LoginForm {
    name: String,
    password: String,
}

async fn login(State(app): State<Arc<App>>, Form(form): Form<LoginForm>) -> Response {
    let all = accounts::read(&app.account_file);
    let Some(first) = all.first() else {
        return Redirect::to("/login?none=1").into_response();
    };
    // A name nobody has takes as long as a wrong password.
    let account = all.iter().find(|a| a.is_named(&form.name)).unwrap_or(first);
    let _gate = app.login_gate.lock().await;
    let check = account.clone();
    let ok = tokio::task::spawn_blocking(move || check.matches(&form.name, &form.password))
        .await
        .unwrap_or(false);
    if !ok {
        tokio::time::sleep(app.login_delay).await;
        return Redirect::to("/login?bad=1").into_response();
    }
    signed_in(&app, account, Redirect::to("/").into_response())
}

fn static_asset(file: &str) -> Option<(&'static [u8], &'static str)> {
    Some(match file {
        "app.js" => (
            include_bytes!("../static/app.js"),
            "text/javascript; charset=utf-8",
        ),
        "history.js" => (
            include_bytes!("../static/history.js"),
            "text/javascript; charset=utf-8",
        ),
        "notify.js" => (
            include_bytes!("../static/notify.js"),
            "text/javascript; charset=utf-8",
        ),
        "people.js" => (
            include_bytes!("../static/people.js"),
            "text/javascript; charset=utf-8",
        ),
        "mail.js" => (
            include_bytes!("../static/mail.js"),
            "text/javascript; charset=utf-8",
        ),
        "voice.js" => (
            include_bytes!("../static/voice.js"),
            "text/javascript; charset=utf-8",
        ),
        "voice-worklet.js" => (
            include_bytes!("../static/voice-worklet.js"),
            "text/javascript; charset=utf-8",
        ),
        "complete.js" => (
            include_bytes!("../static/complete.js"),
            "text/javascript; charset=utf-8",
        ),
        "complete.el" => (
            include_bytes!("../static/complete.el"),
            "text/plain; charset=utf-8",
        ),
        "theme.js" => (
            include_bytes!("../static/theme.js"),
            "text/javascript; charset=utf-8",
        ),
        "app.css" => (
            include_bytes!("../static/app.css"),
            "text/css; charset=utf-8",
        ),
        "xterm.js" => (
            include_bytes!("../static/xterm.js"),
            "text/javascript; charset=utf-8",
        ),
        "xterm.css" => (
            include_bytes!("../static/xterm.css"),
            "text/css; charset=utf-8",
        ),
        "addon-fit.js" => (
            include_bytes!("../static/addon-fit.js"),
            "text/javascript; charset=utf-8",
        ),
        "markdown-it.min.js" => (
            include_bytes!("../static/markdown-it.min.js"),
            "text/javascript; charset=utf-8",
        ),
        "purify.min.js" => (
            include_bytes!("../static/purify.min.js"),
            "text/javascript; charset=utf-8",
        ),
        _ => return None,
    })
}

async fn static_file(Path(file): Path<String>) -> Response {
    match static_asset(&file) {
        Some((bytes, kind)) => (
            [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        None => text(StatusCode::NOT_FOUND, "not found"),
    }
}

/// `limits`: what the project's container may use (null without containers); `own_limits`:
/// those of them the project holds itself, the others follow the machine; `limits_in_force`:
/// those of `limits` its container really runs with (null without containers), less where a
/// cgroup controller is missing, none when `limits_refused`: Podman refused to create the
/// container with them and it runs without. `addresses`: the local addresses it may reach;
/// `mine`, `owner` (null: that account is gone) and `shared`: whose it is and who sees it.
/// `addresses_refused`: why the box's firewall lets none of them through now, when it does not.
async fn project_json(app: &App, who: &Person, name: &str) -> serde_json::Value {
    let settings = app.store.settings(name);
    let (running, refused) = app.runtime.state(name).await;
    let in_force = match app.runtime.enforceable(&settings).await {
        Some(_) if refused => Some(limits::Limits::default()),
        l => l,
    };
    let addresses_refused = if settings.addresses.is_empty() {
        None
    } else {
        addresses::refusal(&app.addresses_status)
    };
    json!({
        "name": name,
        "internet": settings.internet,
        "limits": app.runtime.limits(&settings),
        "own_limits": settings.limits,
        "limits_in_force": in_force,
        "limits_refused": refused,
        "addresses": settings.addresses,
        "addresses_refused": addresses_refused,
        "running": running,
        "mine": who.owns(&settings),
        "owner": accounts::read(&app.account_file).iter().find(|a| a.id == settings.owner).map(|a| a.name.clone()),
        "shared": settings.shared,
    })
}

/// What a project may be given on this machine, for the page's fields: `applies` is false
/// without containers (no limits at all); `min`, `max` and `defaults` are what `limits` of a
/// project is checked against and what it gets when it holds no value of its own; `enforced`
/// says for each limit whether Podman can enforce it here (its cgroup controller is there).
async fn limits_info(State(app): State<Arc<App>>) -> Response {
    let m = app.machine;
    let can = app.runtime.enforceable(&Settings::default()).await;
    Json(json!({
        "applies": can.is_some(),
        "machine": {"memory_mb": m.memory_mb, "cpus": m.cpus},
        "min": {"memory_mb": limits::MIN_MEMORY_MB, "cpus": 1, "pids": limits::MIN_PIDS},
        "max": {"memory_mb": m.memory_mb, "cpus": m.cpus, "pids": limits::MAX_PIDS},
        "defaults": m.defaults(),
        "enforced": {
            "memory_mb": can.is_some_and(|l| l.memory_mb.is_some()),
            "cpus": can.is_some_and(|l| l.cpus.is_some()),
            "pids": can.is_some_and(|l| l.pids.is_some()),
        },
    }))
    .into_response()
}

async fn list_projects(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    match app.store.list() {
        Ok(names) => {
            let mut out = Vec::new();
            for n in names {
                if !who.all && !sees(&app, &who, &n) {
                    continue;
                }
                out.push(project_json(&app, &who, &n).await);
            }
            Json(out).into_response()
        }
        Err(e) => io_error(e),
    }
}

#[derive(Deserialize)]
struct NewProject {
    name: String,
    #[serde(default)]
    internet: bool,
    /// The project's own limits, checked as in `PATCH`; what is absent follows the machine.
    #[serde(default)]
    limits: Option<limits::LimitsRequest>,
}

async fn create_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Json(p): Json<NewProject>,
) -> Response {
    let settings = Settings {
        internet: p.internet,
        limits: p.limits.map(Into::into).unwrap_or_default(),
        owner: who.id.clone(),
        ..Settings::default()
    };
    // A project made with Internet is the Internet switch too, and one with limits of its
    // own is a change of limits.
    let mut needed = vec![Permission::Create];
    if p.internet {
        needed.push(Permission::Internet);
    }
    if settings.limits != Default::default() {
        needed.push(Permission::Limits);
    }
    if let Some(no) = needed.iter().find_map(|p| refused(&app, &who, *p)) {
        return no;
    }
    if let Err(e) = app.machine.validate(&settings.limits) {
        return text(StatusCode::BAD_REQUEST, format!("limits: {e}"));
    }
    if let Err(e) = app.store.free_name(&p.name) {
        return io_error(e);
    }
    // Nothing an earlier project of that name left (one deleted by hand) becomes its system.
    if let Err(e) = app.runtime.reset_system(&p.name).await {
        return io_error(e);
    }
    match app.store.create(&p.name, settings) {
        Ok(()) => (
            StatusCode::CREATED,
            Json(project_json(&app, &who, &p.name).await),
        )
            .into_response(),
        Err(e) => io_error(e),
    }
}

/// What is absent stays as it is. `limits` replaces the project's own limits as a whole:
/// a value left out of it follows the machine again, `{}` gives all three back to the machine.
/// `addresses` replaces the local addresses the project may reach, each `"ADDRESS:PORT"`.
/// The settings in a backup are read as one of these too (see `backup`).
#[derive(Deserialize)]
struct ProjectUpdate {
    internet: Option<bool>,
    limits: Option<limits::LimitsRequest>,
    addresses: Option<Vec<String>>,
    /// Replaces the ids of the accounts it is shared with; only its owner may.
    shared: Option<Vec<String>>,
}

/// Runs a change of a project to its end, also when the page that asked goes away meanwhile:
/// saving a project's system takes a while, and half a change (settings saved, the container
/// not made anew) must not be left behind.
/// What is only for the owner of a project: its name, its deletion, and who else sees it.
fn not_yours(app: &App, s: &Settings) -> Response {
    let owner = accounts::read(&app.account_file)
        .into_iter()
        .find(|a| a.id == s.owner)
        .map_or("its owner".to_string(), |a| a.name);
    text(
        StatusCode::FORBIDDEN,
        format!("This project belongs to {owner}, who alone can rename it, delete it or share it."),
    )
}

/// The ids a project is shared with, each of an account there is, or everyone.
fn shareable(app: &App, asked: Vec<String>) -> Result<Vec<String>, String> {
    if asked.iter().any(|x| x == accounts::EVERYONE) {
        return Ok(vec![accounts::EVERYONE.to_string()]);
    }
    let all = accounts::read(&app.account_file);
    let mut out: Vec<String> = Vec::new();
    for id in asked {
        if !all.iter().any(|a| a.id == id) {
            return Err("There is no such account any more: open the options again.".into());
        }
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

async fn to_the_end(change: impl Future<Output = Response> + Send + 'static) -> Response {
    match tokio::spawn(change).await {
        Ok(response) => response,
        Err(e) => text(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn update_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
    Json(u): Json<ProjectUpdate>,
) -> Response {
    to_the_end(update_project_now(app, who, name, u)).await
}

async fn update_project_now(
    app: Arc<App>,
    who: Arc<Person>,
    name: String,
    u: ProjectUpdate,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    let _writing = app.settings_gate.lock().await;
    let before = app.store.settings(&name);
    let addresses = match &u.addresses {
        // What it has already is not checked again: it changes nothing.
        Some(list) if *list != before.addresses => match addresses::checked(list) {
            Ok(list) => list,
            Err(e) => return text(StatusCode::BAD_REQUEST, format!("local addresses: {e}")),
        },
        _ => before.addresses.clone(),
    };
    let after = Settings {
        internet: u.internet.unwrap_or(before.internet),
        limits: u.limits.map_or(before.limits, Into::into),
        addresses,
        owner: before.owner.clone(),
        shared: match u.shared {
            None => before.shared.clone(),
            Some(_) if !who.owns(&before) && before.owner_is_there(&app.account_file) => {
                return not_yours(&app, &before);
            }
            Some(list) => match shareable(&app, list) {
                Ok(list) => list,
                Err(e) => return text(StatusCode::BAD_REQUEST, e),
            },
        },
    };
    let changes = [
        (after.internet != before.internet, Permission::Internet),
        (after.limits != before.limits, Permission::Limits),
        (after.addresses != before.addresses, Permission::Addresses),
    ];
    for (changed, permission) in changes {
        if let (true, Some(no)) = (changed, refused(&app, &who, permission)) {
            return no;
        }
    }
    if let Err(e) = app.machine.validate(&after.limits) {
        return text(StatusCode::BAD_REQUEST, format!("limits: {e}"));
    }
    if before != after {
        if after.addresses != before.addresses {
            // All projects together must fit what the box's firewall takes.
            match addresses::union_with(&app.store, Some((&name, &after.addresses))) {
                Ok(all) if all.len() <= addresses::MAX_TOTAL => {}
                Ok(_) => {
                    return text(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "local addresses: all projects together take at most {}",
                            addresses::MAX_TOTAL
                        ),
                    );
                }
                Err(e) => return io_error(e),
            }
        }
        if let Err(e) = app.store.save_settings(&name, after.clone()) {
            return io_error(e);
        }
        if after.addresses != before.addresses {
            // For root's helper, which lets them through the box's firewall.
            if let Err(e) = addresses::write_union(&app.store) {
                return io_error(e);
            }
        }
        // The network and the limits are fixed when a container is created: make a new one,
        // from what was installed in this one (saved as the project's own image). The local
        // addresses alone are rules loaded in the running container: nothing restarts.
        let remake = after.internet != before.internet
            || after.limits != before.limits
            || after.has_network() != before.has_network();
        if remake {
            let was_running = app.runtime.is_running(&name).await;
            let why = match (before.internet, after.internet) {
                (false, true) => "internet turned on, restarting",
                (true, false) => "internet turned off, restarting",
                _ if after.limits != before.limits => "limits changed, restarting",
                _ => "local addresses changed, restarting",
            };
            app.agents.restart(&name, why);
            if let Err(e) = app.runtime.recreate_on_next_start(&name).await {
                // Its system could not be saved: the project keeps its container and the
                // settings that container was made with, rather than lose what is installed.
                if let Err(e) = app.store.save_settings(&name, before.clone()) {
                    eprintln!("[{name}] its earlier settings were not put back: {e}");
                }
                if after.addresses != before.addresses {
                    let _ = addresses::write_union(&app.store);
                }
                if was_running {
                    let _ = app.runtime.ensure_running(&app.store, &name).await;
                }
                return io_error(e);
            }
            if was_running {
                if let Err(e) = app.runtime.ensure_running(&app.store, &name).await {
                    return io_error(e);
                }
            }
        } else if after.addresses != before.addresses {
            if let Err(e) = app.runtime.reload_rules(&app.store, &name).await {
                // Its container was stopped: the agent in it is gone with it.
                app.agents.restart(&name, "network rules not loaded");
                return io_error(e);
            }
        }
    }
    Json(project_json(&app, &who, &name).await).into_response()
}

async fn start_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    match app.runtime.ensure_running(&app.store, &name).await {
        Ok(()) => Json(project_json(&app, &who, &name).await).into_response(),
        Err(e) => io_error(e),
    }
}

async fn stop_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    app.agents.restart(&name, "project stopped");
    match app.runtime.stop(&name).await {
        Ok(()) => Json(project_json(&app, &who, &name).await).into_response(),
        Err(e) => io_error(e),
    }
}

/// What the project has installed in its system: `own` when it has a system of its own (else
/// it runs the box's), `bytes` it takes on disk, `older` when it started from an earlier image
/// of the box than the box has now. Asked when the options open: Podman measures for it.
async fn project_system(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    Json(app.runtime.system(&name).await).into_response()
}

/// Back to the box's system: the project's container and its own image go, with everything
/// installed in them; its files and conversations stay. A running project runs again after.
async fn reset_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
) -> Response {
    to_the_end(reset_project_now(app, who, name)).await
}

async fn reset_project_now(app: Arc<App>, who: Arc<Person>, name: String) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Reset) {
        return no;
    }
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    let _writing = app.settings_gate.lock().await;
    let was_running = app.runtime.is_running(&name).await;
    app.agents.restart(&name, "system reset, restarting");
    if let Err(e) = app.runtime.reset_system(&name).await {
        return io_error(e);
    }
    if was_running {
        if let Err(e) = app.runtime.ensure_running(&app.store, &name).await {
            return io_error(e);
        }
    }
    Json(project_json(&app, &who, &name).await).into_response()
}

#[derive(Deserialize)]
struct NewName {
    name: String,
}

/// Refused while its agent works: the run would be cut. The container goes (it mounts the old
/// folders); what was installed in it is saved as the project's own image, which takes the new
/// name too, and the next start makes a container from it.
async fn rename_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
    Json(to): Json<NewName>,
) -> Response {
    to_the_end(rename_project_now(app, who, name, to)).await
}

async fn rename_project_now(
    app: Arc<App>,
    who: Arc<Person>,
    name: String,
    to: NewName,
) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Rename) {
        return no;
    }
    let settings = app.store.settings(&name);
    if !who.owns(&settings) && settings.owner_is_there(&app.account_file) {
        return not_yours(&app, &settings);
    }
    if to.name == name {
        return Json(project_json(&app, &who, &name).await).into_response();
    }
    if let Err(e) = app.store.check_rename(&name, &to.name) {
        return io_error(e);
    }
    if busy_projects(&app).contains(&name) {
        return text(
            StatusCode::CONFLICT,
            format!(
                "Project {name} is working: wait until it is done, or stop it, then rename it."
            ),
        );
    }
    app.agents.stop(&name);
    // Its history is renamed with its settings; the container that holds it open goes first.
    app.history.release(&app, &name).await;
    if let Err(e) = app.runtime.recreate_on_next_start(&name).await {
        return io_error(e);
    }
    if let Err(e) = app.runtime.copy_system(&name, &to.name).await {
        return io_error(e);
    }
    let from_cwd = app.runtime.work_dir(&app.store, &name);
    if let Err(e) = app.store.rename(&name, &to.name) {
        let _ = app.runtime.reset_system(&to.name).await;
        return io_error(e);
    }
    if let Err(e) = app.runtime.reset_system(&name).await {
        eprintln!("[{}] the image of its earlier name stays: {e}", to.name);
    }
    if let (Ok(from), Ok(to_cwd)) = (from_cwd, app.runtime.work_dir(&app.store, &to.name)) {
        if from != to_cwd {
            let dir = app.store.agent_dir(&to.name).join("sessions");
            let moved =
                tokio::task::spawn_blocking(move || sessions::move_cwd(&dir, &from, &to_cwd)).await;
            if let Ok(Err(e)) | Err(e) = moved.map_err(io::Error::other) {
                eprintln!("[{}] conversations not moved: {e}", to.name);
            }
        }
    }
    Json(project_json(&app, &who, &to.name).await).into_response()
}

/// Deletes the project for good: its agent, its container and its own image, its folder, its
/// settings and conversations. The page asks the person to type the name first.
async fn delete_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Delete) {
        return no;
    }
    let dir = match app.store.project_dir(&name) {
        Ok(d) => d,
        Err(e) => return io_error(e),
    };
    let settings = app.store.settings(&name);
    if !who.owns(&settings) && settings.owner_is_there(&app.account_file) {
        return not_yours(&app, &settings);
    }
    app.agents.stop(&name);
    // Its history goes with its settings and conversations.
    app.history.release(&app, &name).await;
    if let Err(e) = app.runtime.reset_system(&name).await {
        return io_error(e);
    }
    for path in [dir, app.store.state_dir(&name)] {
        if let Err(e) = app.runtime.remove_tree(&path).await {
            return io_error(e);
        }
    }
    // Its local addresses leave the box's firewall with it.
    if let Err(e) = addresses::write_union(&app.store) {
        eprintln!("[{name}] deleted, but the projects' local addresses were not written: {e}");
    }
    StatusCode::NO_CONTENT.into_response()
}

/// The project as one `.tar.gz`: its files, its conversations and its settings (see `backup`).
/// No permission of its own: whoever uses the page reads the project's files anyway.
async fn backup_project(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    backup::download(app, name).await
}

async fn restore_info(State(app): State<Arc<App>>) -> Response {
    Json(backup::info(&app)).into_response()
}

#[derive(Deserialize)]
struct RestoreQuery {
    name: Option<String>,
}

async fn restore_project(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Query(q): Query<RestoreQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    backup::restore(app, who, q.name, headers, body).await
}

/// The router's models. For who looks after the box, `newer` is the size in bytes of a newer
/// version of a model, when the daily check (`llm-box get --check`) found one. `absent`: a model
/// of models.ini that was never downloaded, which the service does not do by itself.
async fn list_models(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    match llama::models(&app.router).await {
        Ok(models) => {
            let found: serde_json::Value = std::fs::read_to_string(&app.newer_models)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default();
            let mut list = json!(models);
            for m in list.as_array_mut().into_iter().flatten() {
                let newer = m["id"].as_str().and_then(|id| found["newer"][id].as_u64());
                if let (Some(bytes), true) = (newer, who.admin) {
                    m["newer"] = json!(bytes);
                }
                if m["loaded"] == false
                    && found["absent"]
                        .as_array()
                        .is_some_and(|a| a.contains(&m["id"]))
                {
                    m["absent"] = json!(true);
                }
            }
            Json(list).into_response()
        }
        Err(e) => text(StatusCode::BAD_GATEWAY, format!("model service: {e}")),
    }
}

/// Projects whose agent is using the model right now; the chat space is among them by its
/// own name, which is no project's (the page knows it).
fn busy_projects(app: &App) -> Vec<String> {
    let mut busy: Vec<String> = app
        .agents
        .all()
        .into_iter()
        .filter(|(_, a)| a.busy())
        .map(|(name, _)| name)
        .collect();
    busy.sort();
    // A project with several conversations at work is one project.
    busy.dedup();
    busy
}

/// In what a person is told is at work: the chats and projects of others that they do not see.
const OTHERS: &str = "_others";

/// The same for one person: their own chats are `CHAT`, what they do not see is `OTHERS`.
fn busy_seen(app: &App, who: &Person) -> Vec<String> {
    let mut busy: Vec<String> = busy_projects(app)
        .into_iter()
        .map(|name| {
            if name == who.chats() {
                CHAT.to_string()
            } else if !is_chat(&name) && (who.all || sees(app, who, &name)) {
                name
            } else {
                OTHERS.to_string()
            }
        })
        .collect();
    busy.sort();
    busy.dedup();
    busy
}

async fn get_model(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    let models = llama::models(&app.router).await.unwrap_or_default();
    let model = app
        .model
        .resolve(&models, app.default_model.as_deref())
        .or_else(|| app.model.current());
    Json(json!({"model": model, "busy": busy_seen(&app, &who)})).into_response()
}

#[derive(Deserialize)]
struct ModelChoice {
    model: String,
}

/// Puts every project on one model. Refused while an agent works: the router would have to
/// unload the model under it.
async fn set_model(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Json(choice): Json<ModelChoice>,
) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Model) {
        return no;
    }
    let models = match llama::models(&app.router).await {
        Ok(m) => m,
        Err(e) => return text(StatusCode::BAD_GATEWAY, format!("model service: {e}")),
    };
    let Some(model) = models.iter().find(|m| m.id == choice.model) else {
        return text(
            StatusCode::BAD_REQUEST,
            format!("the model service has no model '{}'", choice.model),
        );
    };
    let busy = busy_seen(&app, &who);
    if !busy.is_empty() {
        return text(
            StatusCode::CONFLICT,
            format!(
                "{} working with the model: wait until it is done, or stop it, then choose again.",
                match busy.as_slice() {
                    [one] if one == CHAT => "A chat is".to_string(),
                    [one] if one == OTHERS => "Somebody else is".to_string(),
                    [one] => format!("Project {one} is"),
                    _ => format!(
                        "{} are",
                        busy.iter()
                            .map(|b| match b.as_str() {
                                CHAT => "a chat".to_string(),
                                OTHERS => "somebody else".to_string(),
                                name => format!("project {name}"),
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                }
            ),
        );
    }
    if let Err(e) = app.model.set(&model.id) {
        return io_error(e);
    }
    if model.status == "unloaded" || model.status == "failed" {
        let body = json!({"model": model.id});
        if let Err(e) = llama::post_json(&app.router, "/models/load", &body).await {
            eprintln!("loading {}: {e}", model.id);
        }
    }
    let note = json!({"type": "llmbox_model", "model": model.id}).to_string();
    for (name, agent) in app.agents.all() {
        let _ = agent.events.send(note.clone());
        if agent.knows(&model.id) {
            agent.use_model(&model.id);
        } else {
            // Added to the router after this Pi started: a new Pi reads the new list.
            app.agents
                .restart(&name, &format!("restarting with {}", model.id));
        }
    }
    Json(json!({"model": model.id})).into_response()
}

#[derive(Deserialize)]
struct FilesQuery {
    #[serde(default)]
    path: String,
}

async fn list_files(
    State(app): State<Arc<App>>,
    Path(name): Path<String>,
    Query(q): Query<FilesQuery>,
) -> Response {
    match app.store.list_dir(&name, &q.path) {
        Ok(entries) => {
            Json(json!({"path": q.path.trim_matches('/'), "entries": entries})).into_response()
        }
        Err(e) => io_error(e),
    }
}

async fn list_sessions(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    sessions_of(&app, &name).await
}

/// The conversations of the chat space, as a project's are listed.
async fn list_chats(State(app): State<Arc<App>>, Extension(who): Who) -> Response {
    sessions_of(&app, &who.chats()).await
}

/// A conversation of the chat space is named and deleted as a project's is.
async fn rename_chat(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(file): Path<String>,
    Json(to): Json<NewName>,
) -> Response {
    rename_in(&app, &who.chats(), &file, &to.name)
}

/// With the chat go its folder and the container its commands ran in.
async fn delete_chat(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(file): Path<String>,
) -> Response {
    let deleted = delete_in(&app, &who.chats(), &file);
    if deleted.status() != StatusCode::NO_CONTENT {
        return deleted;
    }
    to_the_end(async move {
        match chatfiles::forget(&app, &file).await {
            Ok(()) => deleted,
            Err(e) => text(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The chat is deleted, but its files could not be removed: {e}"),
            ),
        }
    })
    .await
}

/// Whether the chats can use files and code, and what their folders hold: for the page's
/// switch and its button to attach.
async fn chat_files_status(State(app): State<Arc<App>>) -> Response {
    Json(chatfiles::status(&app).await).into_response()
}

async fn list_chat_files(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(chat): Path<String>,
) -> Response {
    chatfiles::list(app, &who.chats(), chat).await
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    name: String,
}

async fn upload_chat_file(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(chat): Path<String>,
    Query(q): Query<UploadQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    chatfiles::upload(app, &who, chat, q.name, headers, body).await
}

async fn delete_chat_file(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(chat): Path<String>,
    Query(q): Query<FilesQuery>,
) -> Response {
    chatfiles::delete(app, &who.chats(), chat, q.path).await
}

async fn chat_files_archive(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(chat): Path<String>,
) -> Response {
    chatfiles::archive(app, &who.chats(), chat).await
}

#[derive(Deserialize)]
struct ViewQuery {
    download: Option<String>,
}

async fn view_chat_file(
    State(app): State<Arc<App>>,
    Path((token, chat, path)): Path<(String, String, String)>,
    Query(q): Query<ViewQuery>,
) -> Response {
    chatfiles::view(&app, &token, &chat, &path, q.download.is_some()).await
}

/// A project's conversations are the person's own, as the chats are: no permission guards
/// their names or their deleting (`rename` and `delete` are about the projects themselves).
async fn rename_session(
    State(app): State<Arc<App>>,
    Path((name, file)): Path<(String, String)>,
    Json(to): Json<NewName>,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    rename_in(&app, &name, &file, &to.name)
}

async fn delete_session(
    State(app): State<Arc<App>>,
    Path((name, file)): Path<(String, String)>,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    delete_in(&app, &name, &file)
}

/// Gives a conversation of a project, or of the chat space, a name of the person's own, shown
/// in place of its first words: the caller has checked which space. One that an agent holds is
/// named by that agent (Pi tells its pages).
fn rename_in(app: &App, space: &str, file: &str, to: &str) -> Response {
    let name = match sessions::checked_name(to) {
        Ok(n) => n,
        Err(e) => return text(StatusCode::BAD_REQUEST, e),
    };
    let dir = app.store.agent_dir(space).join("sessions");
    if !sessions::valid_file(file) || !dir.join(file).is_file() {
        return text(StatusCode::NOT_FOUND, "no such conversation");
    }
    match app.agents.holder(space, file) {
        Some(agent) => agent.name(&name),
        None => {
            if let Err(e) = sessions::rename(&dir, file, &name) {
                return io_error(e);
            }
        }
    }
    Json(json!({"file": file, "name": name})).into_response()
}

/// Deletes a conversation of a project, or of the chat space, for good. Refused while it is
/// at work; an agent that holds it goes to a new conversation, and its pages with it.
fn delete_in(app: &App, space: &str, file: &str) -> Response {
    if !sessions::valid_file(file) {
        return text(StatusCode::NOT_FOUND, "no such conversation");
    }
    let holder = app.agents.holder(space, file);
    if let Some(agent) = &holder {
        if agent.busy() {
            return text(
                StatusCode::CONFLICT,
                format!(
                    "This {} is working: wait until it is done, or stop it, then delete it.",
                    if is_chat(space) {
                        "chat"
                    } else {
                        "conversation"
                    }
                ),
            );
        }
        agent.leave();
    }
    if is_chat(space) {
        search::forget(&app.store.state_dir(space), file);
    }
    match sessions::delete(&app.store.agent_dir(space).join("sessions"), file) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        // Opened and never written to: gone with the agent's leaving it.
        Err(e) if e.kind() == io::ErrorKind::NotFound && holder.is_some() => {
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            text(StatusCode::NOT_FOUND, "no such conversation")
        }
        Err(e) => io_error(e),
    }
}

/// Whether the chats can search online, for the page's switch.
async fn chat_search(State(app): State<Arc<App>>) -> Response {
    Json(search::status(&app)).into_response()
}

/// Makes the search container now and says how it went: `llm-box search on` asks for it, so
/// that whoever turns the search on sees at once whether it works.
async fn start_chat_search(State(app): State<Arc<App>>) -> Response {
    // In a task of its own: a caller that goes away must not stop Podman half-way.
    let made = tokio::spawn(async move {
        app.search.ensure(&app.runtime).await?;
        app.search.try_key(&app.runtime).await
    })
    .await
    .unwrap_or_else(|e| Err(format!("it stopped: {e}")));
    match made {
        Ok(Some(service)) => text(
            StatusCode::OK,
            format!("The search container runs, and {service} answers with the key."),
        ),
        Ok(None) => text(
            StatusCode::OK,
            "The search container runs and its search engine answers.",
        ),
        Err(e) => text(
            StatusCode::SERVICE_UNAVAILABLE,
            format!("Online search does not work: {e}"),
        ),
    }
}

/// The conversations of a project, or of the chat space: the caller has checked which.
async fn sessions_of(app: &Arc<App>, name: &str) -> Response {
    let dir = app.store.agent_dir(name).join("sessions");
    let cwd = match app.runtime.work_dir(&app.store, name) {
        Ok(c) => c,
        Err(e) => return io_error(e),
    };
    match tokio::task::spawn_blocking(move || sessions::list(&dir, &cwd)).await {
        Ok(Ok(list)) => {
            // `working`: an agent of the project is at work in that conversation right now.
            let chats = app.agents.chats(app, name);
            let working = |file: &serde_json::Value| {
                chats["chats"]
                    .as_array()
                    .is_some_and(|c| c.iter().any(|c| c["file"] == *file && c["working"] == true))
            };
            let mut list = serde_json::to_value(list).unwrap_or_default();
            for s in list.as_array_mut().into_iter().flatten() {
                s["working"] = working(&s["file"]).into();
            }
            Json(list).into_response()
        }
        Ok(Err(e)) => io_error(e),
        Err(e) => text(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// What is in use now on the box: `box` (`memory_used_mb` of `memory_total_mb`, `cpus`), and
/// `cards`, one `{memory_used_mb, memory_total_mb, load_percent}` a graphics card, empty
/// without one. See `live`.
async fn box_use(State(app): State<Arc<App>>) -> Response {
    Json(live::report(&app, None).await).into_response()
}

/// The same, and `container`: null without containers, else `running`, `measured` (its
/// numbers can be read here) and, while it runs, `memory_mb`, `cpu_cores` (cores in use) and
/// the limits the kernel holds for it (`memory_limit_mb`, `cpu_limit_cores`); null for each
/// that is not known.
async fn project_use(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    Json(live::report(&app, Some(&name)).await).into_response()
}

/// The token of a project's preview changes when it is shared with others than before.
fn view_token(app: &App, name: &str) -> String {
    let s = app.store.settings(name);
    if s.owner.is_empty() && s.shared.is_empty() {
        return app.keys.view_token(name);
    }
    app.keys
        .view_token(&format!("{name}\n{}\n{}", s.owner, s.shared.join(" ")))
}

async fn view_base(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    Json(json!({"base": format!("/view/{}/{name}/", view_token(&app, &name))})).into_response()
}

async fn view_root(
    State(app): State<Arc<App>>,
    Path((token, name)): Path<(String, String)>,
) -> Response {
    serve_view(&app, &token, &name, "").await
}

async fn view_file(
    State(app): State<Arc<App>>,
    Path((token, name, path)): Path<(String, String, String)>,
) -> Response {
    serve_view(&app, &token, &name, &path).await
}

pub fn content_type(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "woff2" => "font/woff2",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        _ => "text/plain; charset=utf-8",
    }
}

/// Project files for the preview frame. The sandbox CSP gives the page an origin of its own, so
/// an artifact cannot use this site's cookie or API; the token in the path lets its relative
/// links load without the cookie.
/// That origin is nobody's, so to the browser the project's own files are another site's: without
/// Access-Control-Allow-Origin a page gets none of its module scripts, fetched data or WebGL
/// textures. Any site may then read them, but only one that knows the token.
async fn serve_view(app: &App, token: &str, name: &str, path: &str) -> Response {
    if !projects::valid_name(name)
        || !auth::same(token.as_bytes(), view_token(app, name).as_bytes())
    {
        return text(StatusCode::NOT_FOUND, "not found");
    }
    let mut full = match app.store.resolve(name, path) {
        Ok(p) => p,
        Err(_) => return text(StatusCode::NOT_FOUND, "not found"),
    };
    if full.is_dir() {
        full = full.join("index.html");
    }
    let bytes = match tokio::fs::read(&full).await {
        Ok(b) => b,
        Err(_) => return text(StatusCode::NOT_FOUND, "not found"),
    };
    Response::builder()
        .header(header::CONTENT_TYPE, content_type(&full))
        .header(
            header::CONTENT_SECURITY_POLICY,
            "sandbox allow-scripts allow-forms allow-modals allow-popups",
        )
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(bytes))
        .expect("valid response")
}

#[derive(Deserialize)]
struct ChatQuery {
    /// The conversation to open: a file of the project's list, or `new`. Without it, the
    /// project's first agent, started on the most recent conversation.
    chat: Option<String>,
}

/// A page's link to the agents of a project: on one conversation's agent at a time.
type Seat = Option<(Arc<agent::Agent>, tokio::sync::broadcast::Receiver<String>)>;

async fn next_event(seat: &mut Seat) -> Result<String, tokio::sync::broadcast::error::RecvError> {
    match seat {
        Some((_, events)) => events.recv().await,
        // No agent (the conversation asked for was refused): nothing comes until one is opened.
        None => std::future::pending().await,
    }
}

/// The agent socket. Pi's records and the server's own (`llmbox_...`) go to the page; the
/// page's commands go to Pi, but `llmbox_open`, which puts the socket on another conversation
/// of the project: answered with `llmbox_opened` and that agent's status, or `llmbox_refused`
/// (the socket stays where it was).
async fn agent_socket(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
    Query(q): Query<ChatQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    agent_link(app, who, name, q, ws)
}

/// The same for the chat space: its agents are Pi without tools (`agent::chat_flags`).
async fn chat_socket(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Query(q): Query<ChatQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    let space = who.chats();
    agent_link(app, who, space, q, ws)
}

/// A page's socket on the agents of a project or of the chat space: the caller has checked which.
fn agent_link(
    app: Arc<App>,
    who: Arc<Person>,
    name: String,
    q: ChatQuery,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        let (mut tx, mut rx) = socket.split();
        let first = match q.chat.as_deref().filter(|c| !c.is_empty()) {
            None => Ok(app.agents.get_or_start(&app, &name)),
            Some(chat) => app.agents.open(&app, &name, chat, None),
        };
        let mut seat: Seat = None;
        let mut hello = Vec::new();
        match first {
            Ok(a) => {
                let events = a.subscribe();
                hello.push(a.status());
                seat = Some((a, events));
                history::warm(&app, &name);
            }
            Err(e) => hello.push(json!({"type": "llmbox_refused", "detail": e}).to_string()),
        }
        hello.push(app.agents.chats(&app, &name).to_string());
        let mut open = true;
        for line in hello {
            open = open && tx.send(Message::Text(line.into())).await.is_ok();
        }
        // Somebody may lose the account, or the project, while the page is open.
        let mut check = tokio::time::interval(std::time::Duration::from_secs(5));
        while open {
            tokio::select! {
                _ = check.tick() => if !accounts::still(&app, &who, Some(&name)) { break },
                ev = next_event(&mut seat) => match ev {
                    Ok(line) => {
                        let exited = agent::is_exit_status(&line);
                        if tx.send(Message::Text(line.into())).await.is_err() || exited { break }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        let note = agent::status_line("running", &format!("{n} events skipped: reload the conversation"));
                        if tx.send(Message::Text(note.into())).await.is_err() { break }
                    }
                    Err(_) => break,
                },
                msg = rx.next() => match msg {
                    Some(Ok(Message::Text(t))) => {
                        let mut out = Vec::new();
                        if let Some((id, chat)) = agent::open_request(&t) {
                            match app.agents.open(&app, &name, &chat, seat.as_ref().map(|s| &s.0)) {
                                Ok(a) => {
                                    // A spare agent may be the one the page was on: same link.
                                    if !seat.as_ref().is_some_and(|s| Arc::ptr_eq(&s.0, &a)) {
                                        let events = a.subscribe();
                                        seat = Some((a.clone(), events));
                                    }
                                    out.push(json!({"type": "llmbox_opened", "id": id, "chat": chat}).to_string());
                                    out.push(a.status());
                                    out.push(app.agents.chats(&app, &name).to_string());
                                    // The agent left behind may go, unless it works or is looked at.
                                    app.agents.tidy(&name);
                                }
                                Err(e) => out.push(json!({"type": "llmbox_refused", "id": id, "detail": e}).to_string()),
                            }
                        } else {
                            let sent = match &seat {
                                None => Err("no conversation is open here: open one from the list".to_string()),
                                Some((agent, _)) => match (agent::switch_target(&t), agent::starts_work(&t)) {
                                    (Some(f), _) if app.agents.held_elsewhere(&name, &f, agent) =>
                                        Err("this conversation is open in another agent: open it from the list".to_string()),
                                    (_, Some(_)) => match app.agents.claim_work(&app, &name, agent) {
                                        // What changed outside the conversations is committed first.
                                        Ok(()) => match history::before(&app, &name, agent, &t).await {
                                            Ok(t) => agent.send(&t).await,
                                            Err(e) => Err(e),
                                        },
                                        Err(e) => Err(e),
                                    },
                                    _ => agent.send(&t).await,
                                },
                            };
                            if let Err(e) = sent {
                                // With the command's id when it has one: the page knows which of its messages was not taken.
                                let id = serde_json::from_str::<serde_json::Value>(&t).map(|v| v["id"].clone()).unwrap_or_default();
                                let mut err = json!({"type": "response", "command": "llmbox", "success": false, "error": e});
                                if !id.is_null() {
                                    err["id"] = id;
                                }
                                out.push(err.to_string());
                            }
                        }
                        for line in out {
                            open = open && tx.send(Message::Text(line.into())).await.is_ok();
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                },
            }
        }
        let _ = tx.close().await;
        // The agent nobody looks at any more may go, unless it works.
        drop(seat);
        app.agents.tidy(&name);
    })
}

async fn terminal_socket(
    State(app): State<Arc<App>>,
    Extension(who): Who,
    Path(name): Path<String>,
    ws: WebSocketUpgrade,
) -> Response {
    if let Some(no) = refused(&app, &who, Permission::Terminal) {
        return no;
    }
    if let Err(e) = app.store.project_dir(&name) {
        return io_error(e);
    }
    ws.on_upgrade(move |socket| terminal::serve(app, who, name, socket))
}

#[cfg(test)]
mod tests;
