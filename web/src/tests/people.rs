// SPDX-License-Identifier: GPL-3.0-or-later
//! Several accounts: what is one person's is out of the reach of the others, through every
//! address of the page.

use super::*;

/// Accounts as the commands on the box make them: Ann (the first), Ben and Cleo.
pub(super) fn accounts(e: &Env) {
    let run = |c: Command, input: &str| {
        on_accounts(&c, &e.app.store.state, input.as_bytes(), 1000).unwrap();
    };
    run(Command::SetAccount, "Ann\nann-password\n");
    run(Command::AddAccount { admin: false }, "Ben\nben-password\n");
    run(
        Command::AddAccount { admin: false },
        "Cleo\ncleo-password\n",
    );
}

pub(super) fn id(e: &Env, name: &str) -> String {
    let all = accounts::read(&e.app.account_file);
    all.iter().find(|a| a.is_named(name)).unwrap().id.clone()
}

pub(super) async fn sign_in(e: &Env, name: &str, password: &str) -> Option<String> {
    let req = Request::post("/login")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(format!("name={name}&password={password}")))
        .unwrap();
    let (_, h, _) = call(&e.app, req).await;
    let cookie = h.get("set-cookie")?.to_str().unwrap();
    Some(cookie.split(';').next().unwrap().to_string())
}

pub(super) async fn ask(
    e: &Env,
    cookie: &str,
    method: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("cookie", cookie)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (s, _, body) = call(&e.app, req).await;
    (
        s,
        serde_json::from_str(&body).unwrap_or(Value::String(body)),
    )
}

async fn socket(addr: &str, path: &str, cookie: &str) -> Result<Ws, StatusCode> {
    let mut req = format!("ws://{addr}{path}").into_client_request().unwrap();
    req.headers_mut().insert("cookie", cookie.parse().unwrap());
    match tokio_tungstenite::connect_async(req).await {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(r)) => Err(r.status()),
        Err(e) => panic!("{e}"),
    }
}

fn names(list: &Value) -> Vec<&str> {
    let mut n: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    n.sort();
    n
}

#[tokio::test]
async fn a_project_is_its_owner_s_until_it_is_shared() {
    let e = env().await;
    let addr = serve(e.app.clone()).await;
    // Made before there were accounts: the first one's.
    e.app.store.create("old", Settings::default()).unwrap();
    accounts(&e);
    let ann = sign_in(&e, "ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    let cleo = sign_in(&e, "cleo", "cleo-password").await.unwrap();
    assert!(sign_in(&e, "Ben", "ann-password").await.is_none());
    assert!(sign_in(&e, "nobody", "ann-password").await.is_none());

    let (s, made) = ask(&e, &ben, "POST", "/api/projects", json!({"name": "bens"})).await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(
        (&made["mine"], &made["owner"]),
        (&json!(true), &json!("Ben"))
    );
    let list = |c: String| {
        let e = &e;
        async move { ask(e, &c, "GET", "/api/projects", Value::Null).await.1 }
    };
    assert_eq!(names(&list(ann.clone()).await), ["old"]);
    assert_eq!(names(&list(ben.clone()).await), ["bens"]);
    assert!(names(&list(cleo.clone()).await).is_empty());
    // The box's own key sees all.
    let (_, _, all) = call(&e.app, get("/api/projects", Some(&e.key))).await;
    assert_eq!(names(&serde_json::from_str(&all).unwrap()).len(), 2);

    // Not one address of it answers somebody else, however its name is written.
    std::fs::write(e.app.store.root.join("bens/secret.txt"), "x").unwrap();
    for (method, end) in [
        ("PATCH", ""),
        ("DELETE", ""),
        ("POST", "/rename"),
        ("POST", "/start"),
        ("POST", "/stop"),
        ("GET", "/system"),
        ("POST", "/reset"),
        ("GET", "/files"),
        ("GET", "/sessions"),
        ("PATCH", "/sessions/2026-01-01T10-00-00-000Z_a.jsonl"),
        ("DELETE", "/sessions/2026-01-01T10-00-00-000Z_a.jsonl"),
        ("GET", "/view"),
        ("GET", "/use"),
        ("GET", "/backup"),
        ("GET", "/history"),
        ("DELETE", "/history"),
        ("POST", "/history/rewind"),
        ("GET", "/history/0123456789"),
    ] {
        for name in ["bens", "%62ens", "b%65ns"] {
            let uri = format!("/api/projects/{name}{end}");
            for who in [&ann, &cleo] {
                let (s, said) = ask(&e, who, method, &uri, json!({"name": "mine-now"})).await;
                assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri} {said}");
            }
        }
    }
    for end in ["agent", "terminal"] {
        let path = format!("/api/projects/bens/{end}");
        assert_eq!(
            socket(&addr, &path, &cleo).await.err(),
            Some(StatusCode::NOT_FOUND)
        );
    }
    assert!(e.app.store.root.join("bens").is_dir());

    // Shared with Cleo: she works in it, but it stays Ben's.
    let share = |with: Value| json!({"shared": with});
    let cleos = id(&e, "Cleo");
    let (s, _) = ask(&e, &cleo, "PATCH", "/api/projects/old", share(json!(["*"]))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = ask(&e, &ben, "PATCH", "/api/projects/bens", share(json!(["x"]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, view) = ask(&e, &ben, "GET", "/api/projects/bens/view", Value::Null).await;
    let (s, p) = ask(
        &e,
        &ben,
        "PATCH",
        "/api/projects/bens",
        share(json!([cleos])),
    )
    .await;
    assert_eq!((s, &p["shared"]), (StatusCode::OK, &json!([cleos])));
    assert_eq!(names(&list(cleo.clone()).await), ["bens"]);
    assert!(!names(&list(ann.clone()).await).contains(&"bens"));
    assert_eq!(
        ask(&e, &cleo, "GET", "/api/projects/bens/files", Value::Null)
            .await
            .0,
        StatusCode::OK
    );
    for (method, end, body) in [
        ("PATCH", "", share(json!(["*"]))),
        ("DELETE", "", Value::Null),
        ("POST", "/rename", json!({"name": "cleos"})),
    ] {
        let uri = format!("/api/projects/bens{end}");
        let (s, said) = ask(&e, &cleo, method, &uri, body).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{said}");
        assert!(said.as_str().unwrap().contains("belongs to Ben"), "{said}");
    }
    // A change of something else keeps the owner and the sharing.
    let (s, p) = ask(
        &e,
        &cleo,
        "PATCH",
        "/api/projects/bens",
        json!({"internet": true}),
    )
    .await;
    assert_eq!(
        (s, &p["mine"], &p["shared"]),
        (StatusCode::OK, &json!(false), &json!([cleos]))
    );

    // An open page of hers ends when the sharing does, and the preview's address with it.
    let mut open = socket(&addr, "/api/projects/bens/agent", &cleo)
        .await
        .unwrap();
    next_text(&mut open, |v| v["type"] == "llmbox_chats").await;
    let (_, hers) = ask(&e, &cleo, "GET", "/api/projects/bens/view", Value::Null).await;
    assert_ne!(view["base"], hers["base"]);
    let file = |v: &Value| format!("{}secret.txt", v["base"].as_str().unwrap());
    assert_eq!(
        call(&e.app, get(&file(&hers), None)).await.0,
        StatusCode::OK
    );
    ask(&e, &ben, "PATCH", "/api/projects/bens", share(json!([]))).await;
    assert_eq!(
        call(&e.app, get(&file(&hers), None)).await.0,
        StatusCode::NOT_FOUND
    );
    let ended = tokio::time::timeout(Duration::from_secs(12), async {
        while let Some(Ok(m)) = open.next().await {
            if matches!(m, tungstenite::Message::Close(_)) {
                break;
            }
        }
    });
    assert!(ended.await.is_ok(), "the socket stays open");

    // Ben's account goes: whoever looks after the box finds his project.
    let gone = Command::RemoveAccount { name: "ben".into() };
    on_accounts(&gone, &e.app.store.state, "".as_bytes(), 1000).unwrap();
    assert_eq!(
        ask(&e, &ben, "GET", "/api/projects", Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(names(&list(ann.clone()).await), ["bens", "old"]);
    assert!(names(&list(cleo.clone()).await).is_empty());
    let (s, _) = ask(&e, &ann, "PATCH", "/api/projects/bens", share(json!(["*"]))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(names(&list(cleo).await), ["bens"]);
}

#[tokio::test]
async fn chats_are_each_person_s_own() {
    let e = env().await;
    let addr = serve(e.app.clone()).await;
    accounts(&e);
    let ann = sign_in(&e, "ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "ben", "ben-password").await.unwrap();
    let bens = format!("{CHAT}.{}", id(&e, "ben"));
    let file = "2026-01-01T10-00-00-000Z_a.jsonl";
    let dir = e.app.store.agent_dir(&bens).join("sessions");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(file),
        r#"{"type":"message","id":"0a0b0c0d","message":{"role":"user","content":"private words"}}"#,
    )
    .unwrap();
    let files = chatfiles::root(&e.app.store).join(file.trim_end_matches(".jsonl"));
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join("salary.txt"), "x").unwrap();

    let (s, his) = ask(&e, &ben, "GET", "/api/chat/sessions", Value::Null).await;
    assert_eq!((s, his[0]["file"].as_str()), (StatusCode::OK, Some(file)));
    let (_, hers) = ask(&e, &ann, "GET", "/api/chat/sessions", Value::Null).await;
    assert_eq!(hers, json!([]));
    for (method, uri) in [
        ("PATCH", format!("/api/chat/sessions/{file}")),
        ("DELETE", format!("/api/chat/sessions/{file}")),
        ("GET", format!("/api/chat/files/{file}")),
        ("GET", format!("/api/chat/files/{file}/archive")),
        (
            "DELETE",
            format!("/api/chat/files/{file}/file?path=salary.txt"),
        ),
        ("POST", format!("/api/chat/files/{file}/upload?name=x.txt")),
    ] {
        let (s, said) = ask(&e, &ann, method, &uri, json!({"name": "x"})).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri} {said}");
    }
    assert!(files.join("salary.txt").is_file() && dir.join(file).is_file());
    let (s, got) = ask(
        &e,
        &ben,
        "GET",
        &format!("/api/chat/files/{file}"),
        Value::Null,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{got}");

    // Ann asks for his conversation by its name: she gets a new one of her own.
    let mut a = socket(&addr, &format!("/api/chat/agent?chat={file}"), &ann)
        .await
        .unwrap();
    let hello = next_text(&mut a, |v| v["type"] == "hello").await;
    assert!(!hello["args"].as_str().unwrap().contains(file), "{hello}");
    let mut b = socket(&addr, &format!("/api/chat/agent?chat={file}"), &ben)
        .await
        .unwrap();
    let hello = next_text(&mut b, |v| v["type"] == "hello").await;
    let args = hello["args"].as_str().unwrap();
    assert!(
        args.contains(&format!("{bens}/pi-agent/sessions/{file}")),
        "{args}"
    );
    // Each Pi asks on the socket of its own space, and is answered for that one only.
    for (space, there) in [(bens.as_str(), true), (CHAT, false)] {
        assert_eq!(e.app.agents.holder(space, file).is_some(), there, "{space}");
    }
    assert!(e.app.store.agent_dir(&bens).join("chat.sock").exists());

    // What is at work is said without a name to those who do not see it.
    say(
        &mut b,
        r#"{"id":"b1","type":"prompt","message":"long work"}"#,
    )
    .await;
    next_text(&mut b, |v| v["type"] == "agent_start").await;
    let (_, m) = ask(&e, &ben, "GET", "/api/model", Value::Null).await;
    assert_eq!(m["busy"], json!([CHAT]));
    let (_, m) = ask(&e, &ann, "GET", "/api/model", Value::Null).await;
    assert_eq!(m["busy"], json!(["_others"]));
}

#[tokio::test]
async fn all_chats_share_the_places_and_an_idle_one_makes_room() {
    let e = env().await;
    let addr = serve(e.app.clone()).await;
    accounts(&e);
    let ann = sign_in(&e, "ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "ben", "ben-password").await.unwrap();
    let mut open = Vec::new();
    for _ in 0..4 {
        let mut a = socket(&addr, "/api/chat/agent?chat=new", &ann)
            .await
            .unwrap();
        next_text(&mut a, |v| v["type"] == "hello").await;
        open.push(a);
    }
    let mut b = socket(&addr, "/api/chat/agent?chat=new", &ben)
        .await
        .unwrap();
    let no = next_text(&mut b, |v| v["type"] == "llmbox_refused").await;
    assert!(
        no["detail"].as_str().unwrap().starts_with("4 chats are"),
        "{no}"
    );
    drop(b);
    drop(open.pop());
    for _ in 0..100 {
        if e.app.agents.all().iter().any(|(_, a)| a.spare()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut b = socket(&addr, "/api/chat/agent?chat=new", &ben)
        .await
        .unwrap();
    next_text(&mut b, |v| v["type"] == "hello").await;
    assert_eq!(e.app.agents.all().len(), 4);
}

#[tokio::test]
async fn a_person_changes_the_password_and_some_things_are_for_admins() {
    let mut e = env().await;
    Arc::get_mut(&mut e.app).unwrap().login_delay = Duration::from_millis(10);
    accounts(&e);
    let ann = sign_in(&e, "ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "ben", "ben-password").await.unwrap();
    let cleo = sign_in(&e, "cleo", "cleo-password").await.unwrap();
    let (_, me) = ask(&e, &ben, "GET", "/api/me", Value::Null).await;
    assert_eq!((&me["name"], &me["admin"]), (&json!("Ben"), &json!(false)));
    assert_eq!(names(&me["others"]), ["Ann", "Cleo"]);

    let new = |old: &str, new: &str| json!({"old": old, "new": new});
    let uri = "/api/me/password";
    let (s, _) = ask(&e, &ben, "POST", uri, new("ann-password", "bens-new-one")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = ask(&e, &ben, "POST", uri, new("ben-password", "short")).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = ask(&e, &ben, "POST", uri, new("ben-password", "bens-new-one")).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        ask(&e, &ben, "GET", "/api/me", Value::Null).await.0,
        StatusCode::UNAUTHORIZED,
        "his other browsers are out"
    );
    assert_eq!(
        ask(&e, &cleo, "GET", "/api/me", Value::Null).await.0,
        StatusCode::OK
    );
    let ben = sign_in(&e, "ben", "bens-new-one").await.unwrap();

    permit(&e, "create = admins\n");
    for (who, allowed) in [(&ann, true), (&ben, false)] {
        let (_, p) = ask(&e, who, "GET", "/api/permissions", Value::Null).await;
        assert_eq!(p["create"], json!(allowed));
    }
    let (s, said) = ask(&e, &ben, "POST", "/api/projects", json!({"name": "x"})).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(
        said.as_str().unwrap().contains("look after this box"),
        "{said}"
    );
    let (s, _) = ask(&e, &ann, "POST", "/api/projects", json!({"name": "x"})).await;
    assert_eq!(s, StatusCode::CREATED);

    // The last one who looks after the box stays, and nobody takes another's name.
    let state = e.app.store.state.clone();
    let run = |c: Command, input: &'static str| on_accounts(&c, &state, input.as_bytes(), 1000);
    assert!(run(Command::RemoveAccount { name: "Ann".into() }, "").is_err());
    let role = |name: &str, role: &str| Command::AccountRole {
        name: name.into(),
        role: role.into(),
    };
    assert!(run(role("Ann", "member"), "").is_err());
    assert!(run(Command::AddAccount { admin: false }, "ANN\nlong-enough\n").is_err());
    assert!(run(Command::SetAccount, "Ben\nlong-enough\n").is_err());
    run(role("ben", "admin"), "").unwrap();
    run(role("Ann", "member"), "").unwrap();
    // The first account keeps its things, whatever its name and role become.
    run(Command::SetAccount, "Anna\nannas-password\n").unwrap();
    let anna = sign_in(&e, "anna", "annas-password").await.unwrap();
    let (_, me) = ask(&e, &anna, "GET", "/api/me", Value::Null).await;
    assert_eq!((&me["name"], &me["admin"]), (&json!("Anna"), &json!(false)));
    let (_, list) = ask(&e, &anna, "GET", "/api/projects", Value::Null).await;
    assert_eq!(names(&list), ["x"]);
    run(
        Command::RemoveAccount {
            name: "Anna".into(),
        },
        "",
    )
    .unwrap();
}
