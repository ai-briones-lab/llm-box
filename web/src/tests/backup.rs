// SPDX-License-Identifier: GPL-3.0-or-later
//! Backup and restore of a project, and what a restore does with an archive made to harm.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::Path,
};

use super::*;
use crate::tar;

const NOTHING: &str = "Nothing was restored.";

async fn download(e: &Env, name: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let uri = format!("/api/projects/{name}/backup");
    let r = routes(e.app.clone())
        .oneshot(get(&uri, Some(&e.key)))
        .await
        .unwrap();
    let (status, headers) = (r.status(), r.headers().clone());
    let body = r.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

async fn restore(e: &Env, name: Option<&str>, archive: Vec<u8>) -> (StatusCode, String) {
    let uri = match name {
        Some(n) => format!("/api/restore?name={n}"),
        None => "/api/restore".into(),
    };
    let req = Request::post(uri)
        .header("authorization", format!("Bearer {}", e.key))
        .header("content-length", archive.len())
        .body(Body::from(archive))
        .unwrap();
    let (s, _, body) = call(&e.app, req).await;
    (s, body)
}

async fn restored(e: &Env, name: &str, archive: Vec<u8>) -> Value {
    let (s, body) = restore(e, Some(name), archive).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    serde_json::from_str(&body).unwrap()
}

/// The archive is refused, in words for the person, and nothing of it stays on the box.
async fn assert_nothing_restored(e: &Env, archive: Vec<u8>, status: StatusCode, says: &str) {
    let before = e.app.store.list().unwrap();
    let (s, body) = restore(e, Some("new"), archive).await;
    assert_eq!(s, status, "{body}");
    assert!(body.contains(says) && body.ends_with(NOTHING), "{body}");
    assert_eq!(e.app.store.list().unwrap(), before);
    assert_clean(e);
}

/// No folder of a restore in progress is left, and no settings without a project.
fn assert_clean(e: &Env) {
    for dir in [&e.app.store.root, &e.app.store.state] {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".restore-"), "left behind: {name}");
        }
    }
    let kept: Vec<String> = std::fs::read_dir(e.app.store.state.join("projects"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    for name in kept {
        assert!(e.app.store.root.join(&name).is_dir(), "settings of {name}");
    }
}

/// A server that takes less than the usual one for a restore.
async fn env_with(caps: impl FnOnce(&mut crate::backup::Caps)) -> Env {
    let mut e = env().await;
    caps(&mut Arc::get_mut(&mut e.app).expect("not shared yet").restore);
    e
}

#[test]
fn the_caps_are_options_of_the_server() {
    let a = Args::parse_from(["llm-box-web"]);
    assert_eq!(
        (
            a.restore_max_mb,
            a.restore_max_unpacked_mb,
            a.restore_max_entries,
            a.restore_keep_free_mb
        ),
        (10240, 20480, 500_000, 1024)
    );
    let a = Args::parse_from([
        "llm-box-web",
        "--restore-max-mb=1",
        "--restore-max-unpacked-mb=2",
        "--restore-max-entries=3",
        "--restore-keep-free-mb=4",
    ]);
    assert_eq!(
        (
            a.restore_max_mb,
            a.restore_max_unpacked_mb,
            a.restore_max_entries,
            a.restore_keep_free_mb
        ),
        (1, 2, 3, 4)
    );
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(data).unwrap();
    let out = std::process::Command::new("gzip")
        .arg("-c")
        .arg(file.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    out.stdout
}

/// One entry: its header as given, and its content.
fn entry(name: &[u8], flag: u8, link: &[u8], mode: u32, data: &[u8]) -> Vec<u8> {
    let mut out = tar::raw(name, link, flag, mode, data.len() as u64).to_vec();
    out.extend(tar::padded(data));
    out
}

fn file(name: &str, data: &[u8]) -> Vec<u8> {
    entry(name.as_bytes(), b'0', b"", 0o644, data)
}

fn link(name: &str, to: &str) -> Vec<u8> {
    entry(name.as_bytes(), b'2', to.as_bytes(), 0o777, b"")
}

fn manifest(settings: Value) -> Vec<u8> {
    let m =
        json!({"llm_box_backup": 1, "project": "was", "work_dir": "/work", "settings": settings});
    file("llm-box-backup.json", m.to_string().as_bytes())
}

/// A backup with these entries after its first one.
fn archive(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut all = manifest(json!({}));
    all.extend(entries.concat());
    all.extend([0u8; 1024]);
    gzip(&all)
}

/// Every path under `dir` with what it is: `d`, `l TARGET`, or `f MODE` and the content.
fn tree(dir: &Path) -> BTreeMap<Vec<u8>, (String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<Vec<u8>, (String, Vec<u8>)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let path = e.path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_symlink() {
                let to = std::fs::read_link(&path).unwrap();
                out.insert(rel, (format!("l {}", to.display()), Vec::new()));
            } else if meta.is_dir() {
                out.insert(rel, ("d".into(), Vec::new()));
                walk(root, &path, out);
            } else {
                let what = format!("f {:o}", meta.mode() & 0o7777);
                out.insert(rel, (what, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn conversation(cwd: &str, says: &str) -> String {
    format!(
        "{}\n{}\n",
        json!({"type": "session", "version": 3, "id": "a", "timestamp": "2026-12-01T10:00:00.000Z", "cwd": cwd}),
        json!({"type": "message", "message": {"role": "user", "content": says}})
    )
}

#[tokio::test]
async fn a_backup_restored_under_a_new_name_is_the_same_project() {
    let e = env().await;
    let settings =
        json!({"name": "site", "internet": true, "limits": {"memory_mb": 1024, "pids": 128}});
    let (s, _, body) = call(&e.app, send_json("POST", "/api/projects", &e.key, settings)).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let change = json!({"addresses": ["192.168.77.40:631"]});
    let (s, _, body) = call(
        &e.app,
        send_json("PATCH", "/api/projects/site", &e.key, change),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{body}");

    let dir = e.app.store.root.join("site");
    std::fs::create_dir_all(dir.join("empty/deeper")).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.py"), "print('hi')\n").unwrap();
    std::fs::write(dir.join("src/run.sh"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(dir.join("src/run.sh"), PermissionsExt::from_mode(0o750)).unwrap();
    std::fs::write(dir.join("empty file"), "").unwrap();
    // Names a shell or a careless program trips over, one that is not UTF-8, one over 100 bytes.
    for odd in [
        &b" two  spaces "[..],
        b"-rf",
        b"new\nline",
        b"quote'\"$(x)`y`",
        b"\xc3\xa9t\xc3\xa9 \xe6\x97\xa5\xe6\x9c\xac",
        b"not-utf8-\xff\xfe",
        &[b'n'; 180],
    ] {
        std::fs::write(dir.join(OsStr::from_bytes(odd)), odd).unwrap();
    }
    let deep = dir.join(["d"; 60].join("/"));
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("far"), "far").unwrap();
    symlink("src/main.py", dir.join("link")).unwrap();
    symlink("../empty", dir.join("src/up")).unwrap();
    // Large enough to cross many blocks and pipes, and not all zeros.
    let large: Vec<u8> = (0..5_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
    std::fs::write(dir.join("large.bin"), &large).unwrap();

    let sessions = e.app.store.agent_dir("site").join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let cwd = dir.display().to_string();
    std::fs::write(
        sessions.join("2026-12-01_a.jsonl"),
        conversation(&cwd, "first"),
    )
    .unwrap();
    std::fs::write(
        sessions.join("2026-12-02_b.jsonl"),
        conversation(&cwd, "second"),
    )
    .unwrap();
    // Not conversations: neither goes into a backup, and the link is not followed.
    std::fs::write(sessions.join("notes.txt"), "x").unwrap();
    let secret = e._dir.path().join("secret.jsonl");
    std::fs::write(&secret, "the key").unwrap();
    symlink(&secret, sessions.join("2026-12-03_c.jsonl")).unwrap();

    let (s, headers, bytes) = download(&e, "site").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/gzip");
    let name = headers["content-disposition"].to_str().unwrap();
    let date = name
        .strip_prefix("attachment; filename=\"site-")
        .and_then(|n| n.strip_suffix(".tar.gz\""))
        .unwrap_or_else(|| panic!("{name}"));
    assert!(
        date.len() == 10 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        "{name}"
    );
    assert!(!bytes.windows(7).any(|w| w == b"the key"));

    // The name it has is taken: said, and nothing is written over.
    for taken in [None, Some("site")] {
        let (s, body) = restore(&e, taken, bytes.clone()).await;
        assert_eq!(s, StatusCode::CONFLICT, "{body}");
        assert!(body.contains("A project site exists already") && body.ends_with(NOTHING));
    }
    let (s, body) = restore(&e, Some("Not-A-Name"), bytes.clone()).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert_clean(&e);

    let before = tree(&dir);
    let v = restored(&e, "copy", bytes.clone()).await;
    assert_eq!(v["notes"], json!([]), "{v}");
    assert_eq!(v["settings_dropped"], json!([]));
    assert_eq!(v["conversations"], 2);
    assert_eq!(v["project"]["name"], "copy");
    assert_eq!(v["project"]["internet"], true);
    assert_eq!(v["project"]["addresses"], json!(["192.168.77.40:631"]));
    let copy = e.app.store.root.join("copy");
    let after = tree(&copy);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (path, was) in &before {
        assert!(after[path] == *was, "{}", String::from_utf8_lossy(path));
    }
    assert_eq!(before.len(), 77, "all of it was there");
    assert_eq!(tree(&dir), before, "the project backed up is as it was");
    assert_eq!(e.app.store.settings("copy"), e.app.store.settings("site"));
    assert_clean(&e);

    // Its conversations open in the new project: Pi asks for the folder they name.
    let (s, _, body) = call(&e.app, get("/api/projects/copy/sessions", Some(&e.key))).await;
    assert_eq!(s, StatusCode::OK);
    let list: Value = serde_json::from_str(&body).unwrap();
    let firsts: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["first"].as_str().unwrap())
        .collect();
    assert!(
        firsts.len() == 2 && firsts.contains(&"first") && firsts.contains(&"second"),
        "{body}"
    );
    let kept: Vec<_> = std::fs::read_dir(e.app.store.agent_dir("copy").join("sessions"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");

    // Without a name, on a box that has none of that name, it takes the one it had.
    let other = env().await;
    let (s, body) = restore(&other, None, bytes).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    assert_eq!(tree(&other.app.store.root.join("site")), before);
}

#[tokio::test]
async fn a_backup_of_an_empty_project_and_of_none() {
    let e = env().await;
    e.app.store.create("bare", Settings::default()).unwrap();
    let (s, _, bytes) = download(&e, "bare").await;
    assert_eq!(s, StatusCode::OK);
    let v = restored(&e, "bare-2", bytes).await;
    assert_eq!(
        (v["files"].as_u64(), v["conversations"].as_u64()),
        (Some(0), Some(0))
    );
    assert!(tree(&e.app.store.root.join("bare-2")).is_empty());
    assert_eq!(download(&e, "nope").await.0, StatusCode::NOT_FOUND);
    assert_eq!(download(&e, "..").await.0, StatusCode::NOT_FOUND);
    let (s, _, _) = call(&e.app, get("/api/projects/bare/backup", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let req = Request::post("/api/restore").body(Body::empty()).unwrap();
    assert_eq!(call(&e.app, req).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_path_with_dot_dot_is_refused() {
    let e = env().await;
    let out = e._dir.path().join("escaped");
    for name in [
        "files/../../escaped",
        "files/a/../../../escaped",
        "../escaped",
    ] {
        let a = archive(&[file("files/ok", b"ok"), file(name, b"x")]);
        assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "'..'").await;
    }
    assert!(!out.exists() && !e.app.store.root.join("escaped").exists());
}

#[tokio::test]
async fn an_absolute_path_is_refused() {
    let e = env().await;
    let out = e._dir.path().join("absolute");
    let a = archive(&[file(out.to_str().unwrap(), b"x")]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "absolute path").await;
    assert!(!out.exists());
}

#[tokio::test]
async fn a_long_name_given_apart_is_checked_too() {
    let e = env().await;
    // GNU: the name in an entry of its own before the header.
    let name = format!("files/{}/../../../escaped\0", "n".repeat(120));
    let a = archive(&[
        entry(b"././@LongLink", b'L', b"", 0o644, name.as_bytes()),
        file("files/harmless", b"x"),
    ]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "'..'").await;
    // POSIX: the name in an extended header.
    let record = "29 path=files/../../escaped2\n";
    assert_eq!(record.len(), 29);
    let a = archive(&[
        entry(b"PaxHeaders/x", b'x', b"", 0o644, record.as_bytes()),
        file("files/harmless", b"x"),
    ]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "'..'").await;
    assert!(!e._dir.path().join("escaped").exists() && !e._dir.path().join("escaped2").exists());
}

#[tokio::test]
async fn links_that_point_outside_are_left_out() {
    let e = env().await;
    let outside = e._dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let a = archive(&[
        entry(b"files/sub", b'5', b"", 0o755, b""),
        file("files/sub/real", b"real"),
        link("files/abs", outside.to_str().unwrap()),
        link("files/climbs", "../outside"),
        link("files/sub/climbs-far", "../../outside"),
        link("files/sub/back-and-out", "x/../../../outside"),
        link("files/sub/inside", "../sub/real"),
        // What would be written through the link to the outside lands in a plain folder.
        file("files/abs/planted", b"planted"),
    ]);
    let v = restored(&e, "new", a).await;
    assert_eq!(
        v["notes"],
        json!(["4 links that point outside the project: left out."])
    );
    let got = tree(&e.app.store.root.join("new"));
    let names: Vec<_> = got
        .keys()
        .map(|k| String::from_utf8_lossy(k).into_owned())
        .collect();
    assert_eq!(
        names,
        ["abs", "abs/planted", "sub", "sub/inside", "sub/real"]
    );
    assert_eq!(got[&b"abs"[..]].0, "d");
    assert_eq!(got[&b"sub/inside"[..]].0, "l ../sub/real");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

#[tokio::test]
async fn nothing_is_written_through_a_link() {
    let e = env().await;
    // The link stays inside and is kept; an entry beneath it is not taken.
    let a = archive(&[
        entry(b"files/real", b'5', b"", 0o755, b""),
        link("files/door", "real"),
        file("files/door/through", b"x"),
    ]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "beneath one").await;
    // Nor an entry in the place of the link.
    let a = archive(&[link("files/door", "real"), file("files/door", b"x")]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "in the place of a link").await;
}

#[tokio::test]
async fn hard_links_are_left_out() {
    let e = env().await;
    let a = archive(&[
        file("files/a", b"a"),
        entry(b"files/inside", b'1', b"files/a", 0o644, b""),
        entry(b"files/outside", b'1', b"/etc/passwd", 0o644, b""),
        entry(b"files/climbs", b'1', b"../../etc/passwd", 0o644, b""),
    ]);
    let v = restored(&e, "new", a).await;
    assert_eq!(v["notes"], json!(["3 hard links: left out."]));
    let got = tree(&e.app.store.root.join("new"));
    assert_eq!(got.keys().collect::<Vec<_>>(), [b"a"]);
}

#[tokio::test]
async fn device_files_and_pipes_are_left_out() {
    let e = env().await;
    let a = archive(&[
        entry(b"files/char", b'3', b"", 0o666, b""),
        entry(b"files/block", b'4', b"", 0o660, b""),
        entry(b"files/pipe", b'6', b"", 0o644, b""),
        file("files/kept", b"k"),
    ]);
    let v = restored(&e, "new", a).await;
    assert_eq!(v["notes"], json!(["3 device files or pipes: left out."]));
    let got = tree(&e.app.store.root.join("new"));
    assert_eq!(got.keys().collect::<Vec<_>>(), [b"kept"]);
}

#[tokio::test]
async fn setuid_bits_are_cleared() {
    let e = env().await;
    let a = archive(&[
        entry(b"files/root-shell", b'0', b"", 0o4755, b"#!/bin/sh\n"),
        entry(b"files/group", b'0', b"", 0o2755, b"x"),
        entry(b"files/shared", b'5', b"", 0o1777, b""),
        entry(b"files/plain", b'0', b"", 0o600, b"p"),
    ]);
    let v = restored(&e, "new", a).await;
    assert_eq!(
        v["notes"],
        json!([
            "3 files or folders with a special permission (setuid, setgid, sticky): restored without it."
        ])
    );
    let dir = e.app.store.root.join("new");
    let mode = |f: &str| std::fs::metadata(dir.join(f)).unwrap().mode() & 0o7777;
    assert_eq!(
        (
            mode("root-shell"),
            mode("group"),
            mode("shared"),
            mode("plain")
        ),
        (0o755, 0o755, 0o777, 0o600)
    );
}

#[tokio::test]
async fn what_is_not_a_backup_is_refused() {
    let e = env().await;
    let not = StatusCode::BAD_REQUEST;
    // Not packed at all, packed but not an archive, an archive that is not a backup.
    assert_nothing_restored(&e, b"hello, I am a text file".to_vec(), not, "not a backup").await;
    assert_nothing_restored(&e, gzip(&[7u8; 4096]), not, "not a backup").await;
    let mut plain = file("files/a", b"a");
    plain.extend([0u8; 1024]);
    assert_nothing_restored(&e, gzip(&plain), not, "does not start as a backup does").await;
    assert_nothing_restored(&e, gzip(b""), not, "it is empty").await;
    assert_nothing_restored(&e, Vec::new(), not, "not a backup").await;
    // Cut short, and damaged on the way.
    let whole = archive(&[file("files/a", &[b'a'; 100_000]), file("files/b", b"b")]);
    let cut = whole[..whole.len() / 2].to_vec();
    assert_nothing_restored(&e, cut, not, "not a backup").await;
    let mut damaged = whole.clone();
    let at = damaged.len() - 6;
    damaged[at] ^= 0xff;
    assert_nothing_restored(&e, damaged, not, "not a backup").await;
    // Something beside the files and the conversations.
    let a = archive(&[file("files/a", b"a"), file("etc/passwd", b"x")]);
    assert_nothing_restored(&e, a, not, "not part of a backup").await;
    let a = archive(&[manifest(json!({}))]);
    assert_nothing_restored(&e, a, not, "not part of a backup").await;
    // The same path twice: nothing is written over.
    let a = archive(&[file("files/a", b"one"), file("files/a", b"two")]);
    assert_nothing_restored(&e, a, not, "the same file twice").await;
    // Kinds of entries no backup holds, and content where none belongs.
    let a = archive(&[entry(b"files/sparse", b'S', b"", 0o644, b"data")]);
    assert_nothing_restored(&e, a, not, "kind of entry").await;
    let a = archive(&[entry(b"files/dir", b'5', b"", 0o755, b"data")]);
    assert_nothing_restored(&e, a, not, "not a file has content").await;
    // From a later llm-box.
    let m = json!({"llm_box_backup": 2, "project": "was"});
    let mut later = file("llm-box-backup.json", m.to_string().as_bytes());
    later.extend([0u8; 1024]);
    assert_nothing_restored(&e, gzip(&later), not, "newer llm-box").await;
    // A header that does not match its checksum.
    let mut bad = file("files/a", b"a");
    bad[0] = b'g';
    assert_nothing_restored(&e, archive(&[bad]), not, "checksum").await;
}

#[tokio::test]
async fn only_conversation_files_become_conversations() {
    let e = env().await;
    let secret = e._dir.path().join("secret");
    std::fs::write(&secret, "the key").unwrap();
    let talk = conversation("/work", "kept");
    let a = archive(&[
        file("conversations/2026-12-01_ok.jsonl", talk.as_bytes()),
        // A link to a file of the box, a folder, a hidden file, a name Pi never gives.
        link(
            "conversations/2026-12-02_link.jsonl",
            secret.to_str().unwrap(),
        ),
        entry(b"conversations/sub", b'5', b"", 0o755, b""),
        file("conversations/sub/2026-12-03_deep.jsonl", talk.as_bytes()),
        file("conversations/.hidden.jsonl", talk.as_bytes()),
        file("conversations/settings.json", b"{}"),
        entry(
            b"conversations/2026-12-04_hard.jsonl",
            b'1',
            secret.to_str().unwrap().as_bytes(),
            0o644,
            b"",
        ),
        file("files/a", b"a"),
    ]);
    let v = restored(&e, "talks", a).await;
    assert_eq!(v["conversations"], 1);
    assert_eq!(
        v["notes"],
        json!(["6 entries among the conversations that Pi did not write: left out."])
    );
    let dir = e.app.store.agent_dir("talks").join("sessions");
    let kept = tree(&dir);
    assert_eq!(kept.keys().collect::<Vec<_>>(), [b"2026-12-01_ok.jsonl"]);
    assert!(kept.values().all(|(what, _)| what.starts_with("f ")));
    // Listed for the page, in the folder of the new project.
    let (_, _, body) = call(&e.app, get("/api/projects/talks/sessions", Some(&e.key))).await;
    assert!(
        body.contains("\"first\":\"kept\"") && !body.contains("the key"),
        "{body}"
    );
    // Nothing else of Pi's folder comes from an archive.
    let state = tree(&e.app.store.state_dir("talks"));
    let names: Vec<_> = state
        .keys()
        .map(|k| String::from_utf8_lossy(k).into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "pi-agent",
            "pi-agent/sessions",
            "pi-agent/sessions/2026-12-01_ok.jsonl",
            "settings.json"
        ]
    );

    // A conversation out of its folder, or twice, is an archive nobody made here.
    let a = archive(&[file("conversations/../2026_x.jsonl", talk.as_bytes())]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "'..'").await;
    let a = archive(&[
        file("conversations/2026_x.jsonl", talk.as_bytes()),
        file("conversations/2026_x.jsonl", talk.as_bytes()),
    ]);
    assert_nothing_restored(&e, a, StatusCode::BAD_REQUEST, "a conversation twice").await;
}

#[tokio::test]
async fn too_many_entries_are_refused() {
    let e = env_with(|c| c.entries = 6).await;
    let files =
        |n: usize| -> Vec<Vec<u8>> { (0..n).map(|i| file(&format!("files/f{i}"), b"x")).collect() };
    // The first entry counts too.
    restored(&e, "fits", archive(&files(5))).await;
    let big = StatusCode::PAYLOAD_TOO_LARGE;
    assert_nothing_restored(
        &e,
        archive(&files(6)),
        big,
        "more than the 6 files and folders",
    )
    .await;
    assert!(!e.app.store.root.join("new").exists());
}

#[tokio::test]
async fn an_archive_that_unpacks_to_too_much_is_refused() {
    let e = env_with(|c| c.unpacked_mb = 2).await;
    // Three megabytes of zeros in a few kilobytes: read, and stopped at the cap.
    let bomb = archive(&[file("files/zeros", &vec![0u8; 3 << 20])]);
    assert!(bomb.len() < 20_000, "{}", bomb.len());
    let big = StatusCode::PAYLOAD_TOO_LARGE;
    assert_nothing_restored(&e, bomb, big, "unpacks to more than the 2 MB").await;
    // The same after the end of the archive, where no entry is read any more.
    let mut tail = manifest(json!({}));
    tail.extend(vec![0u8; 3 << 20]);
    assert_nothing_restored(&e, gzip(&tail), big, "unpacks to more than the 2 MB").await;
    restored(
        &e,
        "fits",
        archive(&[file("files/zeros", &vec![0u8; 1 << 20])]),
    )
    .await;
}

#[tokio::test]
async fn an_upload_that_is_too_large_is_refused() {
    let e = env_with(|c| c.upload_mb = 1).await;
    // Nothing gzip makes smaller.
    let mut noise = Vec::with_capacity(1_500_000);
    let mut x = 0x2545_f491_4f6c_dd1du64;
    while noise.len() < 1_500_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        noise.extend(x.to_le_bytes());
    }
    let a = archive(&[file("files/noise", &noise)]);
    assert!(a.len() > 1 << 20);
    let big = StatusCode::PAYLOAD_TOO_LARGE;
    // Said by its size before anything is read.
    assert_nothing_restored(&e, a.clone(), big, "larger than the 1 MB").await;
    // And counted while it is read, when no size was said (or a false one).
    let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
        a.chunks(64 * 1024).map(|c| Ok(c.to_vec())).collect();
    let req = Request::post("/api/restore?name=new")
        .header("authorization", format!("Bearer {}", e.key))
        .body(Body::from_stream(futures_util::stream::iter(chunks)))
        .unwrap();
    let (s, _, body) = call(&e.app, req).await;
    assert_eq!(s, big, "{body}");
    assert!(
        body.contains("larger than the 1 MB") && body.ends_with(NOTHING),
        "{body}"
    );
    assert!(e.app.store.list().unwrap().is_empty());
    assert_clean(&e);
    let (_, _, info) = call(&e.app, get("/api/restore", Some(&e.key))).await;
    assert_eq!(
        serde_json::from_str::<Value>(&info).unwrap(),
        json!({"max_mb": 1, "max_unpacked_mb": 20480, "max_entries": 500000})
    );
}

#[tokio::test]
async fn a_full_disk_is_seen_before_it_is_filled() {
    // More to keep free than any disk has.
    let e = env_with(|c| c.keep_free_mb = 99_999_999_999).await;
    let a = archive(&[file("files/a", b"a")]);
    let full = StatusCode::INSUFFICIENT_STORAGE;
    assert_nothing_restored(&e, a, full, "not enough free space").await;
}

#[tokio::test]
async fn one_restore_at_a_time() {
    let e = env().await;
    let _busy = e.app.restore_gate.lock().await;
    let (s, body) = restore(&e, Some("new"), archive(&[])).await;
    assert_eq!(s, StatusCode::CONFLICT, "{body}");
    assert!(
        body.starts_with("Another backup is being restored"),
        "{body}"
    );
}

#[tokio::test]
async fn a_restore_needs_its_permission_and_the_one_to_create() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    for (off, text) in [("restore", "restore = off\n"), ("create", "create = off\n")] {
        permit(&e, text);
        let req = Request::post("/api/restore?name=new")
            .header("authorization", format!("Bearer {}", e.key))
            .body(Body::from(archive(&[file("files/a", b"a")])))
            .unwrap();
        assert_refused(&e, off, req).await;
        assert_eq!(e.app.store.list().unwrap(), ["site"]);
        assert_clean(&e);
    }
    // A backup is taken whatever the permissions say: the page shows the files anyway.
    permit(&e, "restore = off\ncreate = off\ndelete = off\n");
    assert_eq!(download(&e, "site").await.0, StatusCode::OK);
    assert_eq!(allowed_now(&e).await["restore"], false);
}

#[tokio::test]
async fn settings_the_box_does_not_allow_stay_at_their_defaults() {
    let e = env().await;
    let asked = json!({"internet": true, "limits": {"memory_mb": 1024, "pids": 100},
                       "addresses": ["192.168.77.40:631"]});
    let with = |settings: Value| {
        let mut all = manifest(settings);
        all.extend(file("files/a", b"a"));
        all.extend([0u8; 1024]);
        gzip(&all)
    };
    // Everything allowed: the project comes back as it was.
    let v = restored(&e, "allowed", with(asked.clone())).await;
    assert_eq!(v["settings_dropped"], json!([]));
    let kept = e.app.store.settings("allowed");
    assert!(kept.internet && kept.limits.memory_mb == Some(1024) && kept.addresses.len() == 1);
    // And its address goes to the box's firewall, as one saved on the page.
    let list = std::fs::read_to_string(e.app.store.state.join("addresses")).unwrap();
    assert!(list.contains("192.168.77.40"), "{list}");

    permit(&e, "internet = off\nlimits = off\naddresses = off\n");
    let v = restored(&e, "refused", with(asked.clone())).await;
    assert_eq!(
        v["settings_dropped"],
        json!(["internet", "limits", "addresses"])
    );
    assert_eq!(v["notes"].as_array().unwrap().len(), 3, "{v}");
    assert_eq!(e.app.store.settings("refused"), Settings::default());
    assert_eq!(v["project"]["internet"], false);

    // One of them off: the others are kept.
    permit(&e, "internet = off\n");
    let v = restored(&e, "partly", with(asked)).await;
    assert_eq!(v["settings_dropped"], json!(["internet"]));
    let kept = e.app.store.settings("partly");
    assert!(!kept.internet && kept.limits.pids == Some(100) && kept.addresses.len() == 1);

    // Allowed, but not values the page could save: checked as its own would be.
    permit(&e, "");
    for (bad, dropped) in [
        (json!({"limits": {"memory_mb": 1}}), "limits"),
        (json!({"limits": {"pids": 9_999_999}}), "limits"),
        (json!({"addresses": ["8.8.8.8:53"]}), "addresses"),
        (json!({"addresses": ["127.0.0.1:22"]}), "addresses"),
        (json!({"addresses": ["192.168.1.1:80; drop"]}), "addresses"),
        (
            json!({"internet": true, "limits": {"memory": 4096}}),
            "settings",
        ),
        (json!({"internet": "yes"}), "settings"),
        (json!("on"), "settings"),
    ] {
        let name = format!("bad-{}", e.app.store.list().unwrap().len());
        let v = restored(&e, &name, with(bad.clone())).await;
        assert_eq!(v["settings_dropped"], json!([dropped]), "{bad}");
        if dropped == "settings" {
            assert_eq!(e.app.store.settings(&name), Settings::default(), "{bad}");
        } else {
            let s = e.app.store.settings(&name);
            assert!(s.limits.is_empty() && s.addresses.is_empty(), "{bad}");
        }
    }
    // No settings at all in it: those of a new project.
    let v = restored(&e, "none", archive(&[])).await;
    assert_eq!(v["settings_dropped"], json!([]));
    assert_eq!(e.app.store.settings("none"), Settings::default());
}

#[tokio::test]
async fn what_a_stopped_restore_left_is_removed_at_the_start() {
    let e = env().await;
    e.app.store.create("site", Settings::default()).unwrap();
    let files = e.app.store.root.join(".restore-1-2");
    let state = e.app.store.state.join(".restore-1-2");
    std::fs::create_dir_all(files.join("half")).unwrap();
    std::fs::create_dir_all(state.join("pi-agent/sessions")).unwrap();
    crate::backup::remove_leftovers(&e.app.store, &e.app.runtime).await;
    assert!(!files.exists() && !state.exists());
    assert!(e.app.store.root.join("site").is_dir() && e.app.store.state.join("key").exists());
}
