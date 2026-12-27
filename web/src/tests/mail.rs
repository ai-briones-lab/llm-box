// SPDX-License-Identifier: GPL-3.0-or-later
//! Mail in the page: whose mailbox a request reaches, and when a password is taken. The mail
//! program is a stand-in that keeps what it is told and says it back.

use super::people::{accounts, ask, id, sign_in};
use super::*;
use crate::mailbox::Encrypted;

const PROGRAM: &str = r#"#!/bin/sh
asked=$(cat)
case $asked in
  *'"do":"setup"'*) printf '%s' "$asked" > "$LLM_BOX_MAIL_CONF"; echo '{"address":"x","drafts":"Drafts"}' ;;
  *'"id":404'*) echo '{"error":"there is no mail 404"}'; exit 1 ;;
  *'"id":500'*) echo 'Traceback: secret'; exit 1 ;;
  *) printf '{"asked":%s,"conf":%s,"arg":"%s","router":"%s"}' "$asked" "$(cat "$LLM_BOX_MAIL_CONF")" "$1" "$LLAMA_BASE_URL" ;;
esac
"#;

async fn env_mail() -> (Env, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("mail");
    std::fs::write(&program, PROGRAM).unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let e = env_with(&["--mail-program", program.to_str().unwrap()]).await;
    accounts(&e);
    std::fs::create_dir_all(e.app.store.state.join("mail")).unwrap();
    (e, dir)
}

fn setup(address: &str) -> Value {
    json!({"address": address, "password": "of the mailbox"})
}

/// As `ask`, over the encrypted port.
async fn encrypted(e: &Env, cookie: &str, uri: &str, body: Value) -> StatusCode {
    let mut req = Request::put(uri)
        .header("cookie", cookie)
        .header("host", "192.0.2.7:9933")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(Encrypted);
    call(&e.app, req).await.0
}

#[tokio::test]
async fn each_person_reaches_their_own_mailbox_only() {
    let (e, _dir) = env_mail().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    for (who, address) in [(&ann, "ann@a.example"), (&ben, "ben@b.example")] {
        let s = encrypted(&e, who, "/api/mail", setup(address)).await;
        assert_eq!(s, StatusCode::OK);
    }
    for (who, address) in [(&ann, "ann@a.example"), (&ben, "ben@b.example")] {
        let (_, v) = ask(&e, who, "GET", "/api/mail", json!(null)).await;
        assert_eq!(v["address"], address);
        assert!(v.get("password").is_none());
        for (method, uri, body, what) in [
            (
                "GET",
                "/api/mail/list?n=5",
                json!(null),
                json!({"do": "list", "n": 5}),
            ),
            (
                "GET",
                "/api/mail/7",
                json!(null),
                json!({"do": "open", "id": 7}),
            ),
            (
                "POST",
                "/api/mail/7/read",
                json!({"hint": "yes"}),
                json!({"do": "read", "id": 7, "hint": "yes"}),
            ),
            (
                "POST",
                "/api/mail/7/draft",
                json!({"text": "Hello"}),
                json!({"do": "draft", "id": 7, "text": "Hello"}),
            ),
        ] {
            let (s, v) = ask(&e, who, method, uri, body).await;
            assert_eq!(s, StatusCode::OK, "{uri} {v}");
            assert_eq!(v["asked"], what);
            assert_eq!(v["conf"]["address"], address);
            assert_eq!(v["arg"], "page");
        }
    }
    // Cleo connected none; the box's own key belongs to no person; nobody gets in unsigned.
    let cleo = sign_in(&e, "Cleo", "cleo-password").await.unwrap();
    let (s, _) = ask(&e, &cleo, "GET", "/api/mail/list", json!(null)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for uri in ["/api/mail", "/api/mail/list", "/api/mail/7"] {
        let (s, _, _) = call(&e.app, get(uri, Some(&e.key))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{uri}");
        let (s, _, _) = call(&e.app, get(uri, None)).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{uri}");
    }
    // Disconnecting takes one's own away and no other.
    let (s, _) = ask(&e, &ann, "DELETE", "/api/mail", json!(null)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v) = ask(&e, &ann, "GET", "/api/mail", json!(null)).await;
    assert_eq!(v["address"], Value::Null);
    let (_, v) = ask(&e, &ben, "GET", "/api/mail", json!(null)).await;
    assert_eq!(v["address"], "ben@b.example");
}

#[tokio::test]
async fn a_mailbox_password_is_not_taken_in_the_clear() {
    let (e, _dir) = env_mail().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let from = |host: &str| {
        Request::put("/api/mail")
            .header("cookie", &ann)
            .header("host", host)
            .header("content-type", "application/json")
            .body(Body::from(setup("ann@a.example").to_string()))
            .unwrap()
    };
    let (s, _, why) = call(&e.app, from("192.0.2.7:9932")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(why.contains("https on"), "{why}");
    assert!(!e.app.store.state.join("mail/first.json").exists());
    let (s, _, _) = call(&e.app, from("127.0.0.1:9932")).await;
    assert_eq!(s, StatusCode::OK, "from this machine");
}

#[tokio::test]
async fn mail_can_be_forbidden_and_goes_with_the_account() {
    let (e, dir) = env_mail().await;
    let ann = sign_in(&e, "Ann", "ann-password").await.unwrap();
    let ben = sign_in(&e, "Ben", "ben-password").await.unwrap();
    for who in [&ann, &ben] {
        encrypted(&e, who, "/api/mail", setup("x@y.example")).await;
    }
    let (s, v) = ask(&e, &ben, "GET", "/api/mail/404", json!(null)).await;
    assert_eq!(
        (s, v),
        (StatusCode::BAD_GATEWAY, json!("there is no mail 404"))
    );
    let (_, v) = ask(&e, &ben, "GET", "/api/mail/500", json!(null)).await;
    assert_eq!(
        v, "the mail program failed",
        "its own words stay on the box"
    );
    std::fs::write(e._dir.path().join("permissions"), "mail = off\n").unwrap();
    e.app.permissions.read();
    let (s, _) = ask(&e, &ben, "GET", "/api/mail/list", json!(null)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(
        encrypted(&e, &ben, "/api/mail", setup("x@y.example")).await,
        StatusCode::FORBIDDEN
    );
    let bens = e
        .app
        .store
        .state
        .join(format!("mail/{}.json", id(&e, "Ben")));
    assert!(bens.exists());
    let gone = Command::RemoveAccount { name: "Ben".into() };
    on_accounts(&gone, &e.app.store.state, &b""[..], 1000).unwrap();
    assert!(!bens.exists());
    assert!(e.app.store.state.join("mail/first.json").exists());
    drop(dir);
}
