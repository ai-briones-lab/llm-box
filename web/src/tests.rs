// SPDX-License-Identifier: GPL-3.0-or-later
//! The server end to end with the `local` runtime, a stand-in router and a stand-in Pi.

use std::time::Duration;

use axum::http::Request;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};
use tower::ServiceExt;

use super::*;

/// Answers /models like the llama.cpp router, with one loaded model.
async fn fake_router() -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await;
                let body = json!({"data": [{"id": "tiny", "status": {"value": "loaded", "args": ["--ctx-size", "4096"]}}]})
                    .to_string();
                let _ = s
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    format!("http://{addr}")
}

struct Env {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    key: String,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    // A stand-in Pi: answers each command with a response carrying it, and says where it runs.
    let fake_pi = dir.path().join("fake-pi.sh");
    std::fs::write(
        &fake_pi,
        "printf '{\"type\":\"hello\",\"cwd\":\"%s\",\"agent\":\"%s\"}\\n' \"$PWD\" \"$PI_CODING_AGENT_DIR\"\n\
         while IFS= read -r line; do printf '{\"type\":\"response\",\"got\":%s}\\n' \"$line\"; done\n",
    )
    .unwrap();
    let args = Args::parse_from([
        "llm-box-web",
        "--runtime",
        "local",
        "--projects",
        dir.path().join("projects").to_str().unwrap(),
        "--state",
        dir.path().join("state").to_str().unwrap(),
        "--router",
        &fake_router().await,
        "--pi",
        &format!("sh {}", fake_pi.display()),
    ]);
    let app = Arc::new(build_app(&args).await.unwrap());
    let key = std::fs::read_to_string(dir.path().join("state/key"))
        .unwrap()
        .trim()
        .to_string();
    Env {
        _dir: dir,
        app,
        key,
    }
}

async fn call(app: &Arc<App>, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let r = routes(app.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    let headers = r.headers().clone();
    let body = r.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn get(uri: &str, key: Option<&str>) -> Request<Body> {
    let mut b = Request::get(uri);
    if let Some(k) = key {
        b = b.header("authorization", format!("Bearer {k}"));
    }
    b.body(Body::empty()).unwrap()
}

fn send_json(method: &str, uri: &str, key: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn login_sets_a_cookie_that_opens_the_api() {
    let e = env().await;
    let (s, h, _) = call(&e.app, get("/", None)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h["location"], "/login");
    assert_eq!(
        call(&e.app, get("/api/projects", None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&e.app, get("/api/projects", Some("wrong"))).await.0,
        StatusCode::UNAUTHORIZED
    );

    let form = |k: &str| {
        Request::post("/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("key={k}")))
            .unwrap()
    };
    let (_, h, _) = call(&e.app, form("nope")).await;
    assert_eq!(h["location"], "/login?bad=1");
    let (_, h, _) = call(&e.app, form(&e.key)).await;
    let cookie = h["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert!(!cookie.contains(&e.key), "the cookie is not the key itself");
    let pair = cookie.split(';').next().unwrap().to_string();
    let req = Request::get("/api/projects")
        .header("cookie", pair.clone())
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::OK);
    let req = Request::get("/")
        .header("cookie", pair.clone())
        .body(Body::empty())
        .unwrap();
    let (s, _, body) = call(&e.app, req).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("/static/app.js"));

    // Another site cannot use the cookie through the browser.
    let req = Request::post("/api/projects")
        .header("cookie", pair)
        .header("origin", "http://evil.example")
        .header("host", "127.0.0.1:9932")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"x"}"#))
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn static_files_are_served_with_their_type() {
    let e = env().await;
    let (s, h, _) = call(&e.app, get("/static/app.js", None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        h["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert_eq!(
        call(&e.app, get("/static/nope.js", None)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call(&e.app, get("/login", None)).await.0, StatusCode::OK);
}

#[tokio::test]
async fn projects_are_created_listed_and_changed() {
    let e = env().await;
    let (s, _, body) = call(
        &e.app,
        send_json(
            "POST",
            "/api/projects",
            &e.key,
            json!({"name": "site", "internet": true}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (s, _, body) = call(
        &e.app,
        send_json("POST", "/api/projects", &e.key, json!({"name": "site"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(!body.is_empty());
    let (s, _, _) = call(
        &e.app,
        send_json("POST", "/api/projects", &e.key, json!({"name": "Bad Name"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (_, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        list,
        json!([{"name": "site", "internet": true, "running": true}])
    );

    let (s, _, body) = call(
        &e.app,
        send_json(
            "PATCH",
            "/api/projects/site",
            &e.key,
            json!({"internet": false}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["internet"],
        false
    );
    let (s, _, _) = call(
        &e.app,
        send_json(
            "PATCH",
            "/api/projects/nope",
            &e.key,
            json!({"internet": false}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn models_come_from_the_router() {
    let e = env().await;
    let (s, _, body) = call(&e.app, get("/api/models", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!([{"id": "tiny", "loaded": true, "context": 4096, "compact_at": 3072}])
    );
}

#[tokio::test]
async fn files_and_the_preview_view() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let dir = e.app.store.project_dir("site").unwrap();
    std::fs::create_dir(dir.join("app")).unwrap();
    std::fs::write(dir.join("app/index.html"), "<h1>hi</h1>").unwrap();
    std::fs::write(dir.join("app/style.css"), "h1{}").unwrap();
    std::os::unix::fs::symlink(e.app.store.state.join("key"), dir.join("key-link")).unwrap();

    let (_, _, body) = call(
        &e.app,
        get("/api/projects/site/files?path=app", Some(&e.key)),
    )
    .await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["path"], "app");
    assert_eq!(v["entries"][0]["name"], "index.html");

    let (_, _, body) = call(&e.app, get("/api/projects/site/view", Some(&e.key))).await;
    let base = serde_json::from_str::<Value>(&body).unwrap()["base"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(base.starts_with("/view/") && base.ends_with("/site/"));

    // No cookie needed: the token in the path is enough.
    let (s, h, body) = call(&e.app, get(&format!("{base}app/"), None)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, "<h1>hi</h1>");
    assert!(
        h["content-security-policy"]
            .to_str()
            .unwrap()
            .starts_with("sandbox allow-scripts")
    );
    assert!(
        !h["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("allow-same-origin")
    );
    assert_eq!(h["referrer-policy"], "no-referrer");
    let (s, h, _) = call(&e.app, get(&format!("{base}app/style.css?_=123"), None)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().starts_with("text/css"));

    assert_eq!(
        call(&e.app, get(&format!("{base}key-link"), None)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&e.app, get(&format!("{base}..%2F..%2Fstate%2Fkey"), None))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let wrong = base.replacen("/view/", "/view/0", 1);
    assert_eq!(
        call(&e.app, get(&format!("{wrong}app/"), None)).await.0,
        StatusCode::NOT_FOUND
    );
    e.app.store.create("other", Settings::default()).unwrap();
    let cross = base.replace("/site/", "/other/");
    assert_eq!(
        call(&e.app, get(&cross, None)).await.0,
        StatusCode::NOT_FOUND,
        "a token opens one project only"
    );
}

async fn serve(app: Arc<App>) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, routes(app)).into_future());
    addr.to_string()
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws(addr: &str, path: &str, key: &str) -> Ws {
    let mut req = format!("ws://{addr}{path}").into_client_request().unwrap();
    req.headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    tokio_tungstenite::connect_async(req).await.unwrap().0
}

async fn next_text(s: &mut Ws, pred: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match s.next().await.expect("socket open").unwrap() {
                tungstenite::Message::Text(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if pred(&v) {
                        return v;
                    }
                }
                _ => continue,
            }
        }
    })
    .await
    .expect("expected record in time")
}

#[tokio::test]
async fn agent_socket_relays_allowed_commands_to_one_shared_pi() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    let hello = next_text(&mut a, |v| v["type"] == "hello").await;
    assert!(hello["cwd"].as_str().unwrap().ends_with("/projects/site"));
    assert!(
        hello["agent"]
            .as_str()
            .unwrap()
            .ends_with("/state/projects/site/pi-agent")
    );

    let agent_dir = e.app.store.agent_dir("site");
    let models: Value =
        serde_json::from_slice(&std::fs::read(agent_dir.join("models.json")).unwrap()).unwrap();
    assert_eq!(models["providers"]["llm-box"]["models"][0]["id"], "tiny");
    let settings = std::fs::read_to_string(agent_dir.join("settings.json")).unwrap();
    assert!(settings.contains("\"defaultModel\": \"tiny\""));

    // A second page shares the same Pi and sees the first page's answers.
    let mut b = ws(&addr, "/api/projects/site/agent", &e.key).await;
    a.send(tungstenite::Message::Text(
        r#"{"id":"c1-1","type":"prompt","message":"hi"}"#.into(),
    ))
    .await
    .unwrap();
    let got = next_text(&mut a, |v| v["type"] == "response").await;
    assert_eq!(got["got"]["id"], "c1-1");
    assert_eq!(
        next_text(&mut b, |v| v["type"] == "response").await["got"]["message"],
        "hi"
    );

    a.send(tungstenite::Message::Text(
        r#"{"id":"c1-t","type":"set_thinking_level","level":"medium"}"#.into(),
    ))
    .await
    .unwrap();
    let got = next_text(&mut a, |v| v["type"] == "response").await;
    assert_eq!(got["got"]["level"], "medium");

    a.send(tungstenite::Message::Text(
        r#"{"id":"c1-2","type":"bash","command":"id"}"#.into(),
    ))
    .await
    .unwrap();
    let refused = next_text(&mut a, |v| v["type"] == "response").await;
    assert_eq!(refused["success"], false);
    assert!(refused["error"].as_str().unwrap().contains("not allowed"));

    // Stopping the project stops Pi; the pages are told.
    let (s, _, _) = call(
        &e.app,
        Request::post("/api/projects/site/stop")
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let st = next_text(&mut a, |v| {
        v["type"] == "llmbox_status" && v["pi"] == "exited"
    })
    .await;
    assert_eq!(st["pi"], "exited");
}

#[tokio::test]
async fn sockets_need_the_key() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let req = format!("ws://{addr}/api/projects/site/agent")
        .into_client_request()
        .unwrap();
    assert!(tokio_tungstenite::connect_async(req).await.is_err());
}

#[tokio::test]
async fn terminal_runs_a_shell_in_the_project() {
    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        eprintln!("tmux missing: terminal test skipped");
        return;
    }
    let e = env().await;
    e.app.store.create("termtest", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut t = ws(&addr, "/api/projects/termtest/terminal", &e.key).await;
    t.send(tungstenite::Message::Text(
        r#"{"type":"resize","cols":100,"rows":30}"#.into(),
    ))
    .await
    .unwrap();
    t.send(tungstenite::Message::Binary(
        b"echo got-$((40+2)) $(basename $PWD)\r".to_vec().into(),
    ))
    .await
    .unwrap();
    let mut seen = String::new();
    let found = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(Ok(m)) = t.next().await {
            if let tungstenite::Message::Binary(b) = m {
                seen.push_str(&String::from_utf8_lossy(&b));
                if seen.contains("got-42 termtest") {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    let _ = std::process::Command::new("tmux")
        .args(["-L", "llmbox-termtest", "kill-server"])
        .status();
    assert!(found, "terminal output: {seen:?}");
}

#[tokio::test]
async fn earlier_conversations_are_listed() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let (s, _, body) = call(&e.app, get("/api/projects/site/sessions", Some(&e.key))).await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "[]"));
    let dir = e.app.store.agent_dir("site").join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("2026-01-01T10-00-00-000Z_a.jsonl"),
        r#"{"type":"message","message":{"role":"user","content":"hello"}}"#,
    )
    .unwrap();
    let (_, _, body) = call(&e.app, get("/api/projects/site/sessions", Some(&e.key))).await;
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v[0]["first"], "hello");
    assert_eq!(v[0]["file"], "2026-01-01T10-00-00-000Z_a.jsonl");
    assert_eq!(
        call(&e.app, get("/api/projects/site/sessions", None))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&e.app, get("/api/projects/nope/sessions", Some(&e.key)))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}
