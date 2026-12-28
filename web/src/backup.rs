// SPDX-License-Identifier: GPL-3.0-or-later
//! Backup and restore of a project: one `.tar.gz` holding its files (`files/`), its
//! conversations (`conversations/`) and its settings (in `llm-box-backup.json`, the first entry).
//! The tools installed in its container are not part of it.
//!
//! A backup is written while it is downloaded: `tar` reads the project's folder (with Podman
//! as the root of the user's subordinate ids, which own what a container's other users wrote),
//! `gzip` packs it, nothing is kept on the box.
//!
//! A restore never writes into a project that exists: it unpacks into a folder of its own and
//! gives it the new name at the end. The upload is not trusted. It is unpacked while it
//! arrives (`gzip -d`), read header by header (`tar.rs`), and only what passed the checks goes
//! on to `tar -x`, written anew: files, folders and links that stay inside the project.
//! - Refused, the whole archive: a path that is absolute or holds `..`, an entry beneath a
//!   link, anything outside `files/` and `conversations/`, a kind of entry not known, more
//!   entries or more bytes than the caps.
//! - Left out, and said: links that point outside the project, hard links, device files and
//!   pipes, what lies in `conversations/` and is not a conversation file.
//! - Changed, and said: setuid, setgid and sticky bits are cleared; an owner the box's id
//!   range does not hold becomes the container's root.
//! - Settings pass the checks of a change from the page, under the same permissions; what
//!   does not pass stays at its default.

use std::{
    collections::HashSet,
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json,
    body::{Body, BodyDataStream, Bytes},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
};

use crate::{
    App, ProjectUpdate,
    accounts::Person,
    addresses,
    permissions::Permission,
    projects::Settings,
    runtime::Runtime,
    sessions,
    tar::{self, BLOCK, Header, Kind},
    text,
};

pub const MANIFEST: &str = "llm-box-backup.json";
const VERSION: u64 = 1;
const MB: u64 = 1024 * 1024;
/// The largest manifest and extended header read.
const SMALL: u64 = 64 * 1024;
/// The largest conversation restored: the server reads them whole to list them.
const MAX_CONVERSATION: u64 = 256 * MB;
/// The names of the links kept while unpacking take at most this much memory.
const MAX_LINK_NAMES: usize = 64 * 1024 * 1024;
/// The free space is looked at again each time this much was unpacked.
const DISK_CHECK_EVERY: u64 = 256 * MB;
/// An upload that sends nothing for this long is given up.
const IDLE: Duration = Duration::from_secs(120);

/// What a restore takes, from the server's options.
#[derive(Clone, Copy, Debug)]
pub struct Caps {
    /// The uploaded file, in MiB.
    pub upload_mb: u64,
    /// What it unpacks to, in MiB.
    pub unpacked_mb: u64,
    /// Files, folders and links in it.
    pub entries: u64,
    /// What stays free on the disk of the projects, in MiB.
    pub keep_free_mb: u64,
}

// ---------- Backup ----------

/// `2026-12-23` (UTC) for seconds since 1970.
pub fn date(secs: u64) -> String {
    // Howard Hinnant's days-to-civil.
    let z = (secs / 86400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, (mp + 2) % 12 + 1);
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn plain_file(name: &str, size: u64, mtime: u64) -> Vec<u8> {
    tar::encode(&Header {
        name: name.as_bytes().to_vec(),
        link: Vec::new(),
        kind: Kind::File,
        size,
        mode: 0o644,
        uid: 0,
        gid: 0,
        mtime,
    })
}

/// Reads what a child says on its error output (so it never waits for a reader) and keeps
/// the beginning.
fn keep_stderr(child: &mut Child) -> tokio::task::JoinHandle<String> {
    let from = child.stderr.take();
    tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buf = [0u8; 4096];
        let Some(mut from) = from else {
            return String::new();
        };
        while let Ok(n @ 1..) = from.read(&mut buf).await {
            kept.extend(&buf[..n.min(2048usize.saturating_sub(kept.len()))]);
        }
        String::from_utf8_lossy(&kept).trim().to_string()
    })
}

/// The project's conversation files, opened: plain files of its sessions folder. The agent
/// writes that folder: a link it put there is not followed out of it.
fn open_conversations(agent_dir: &Path) -> Vec<(String, std::fs::File, u64)> {
    let Ok(dir) = agent_dir.canonicalize().map(|d| d.join("sessions")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !sessions::valid_file(&name) || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(file) = std::fs::File::open(e.path()) else {
            continue;
        };
        // What was opened is the file of that name in that folder, whatever happened meanwhile.
        let opened = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()));
        let plain = file.metadata().ok().filter(|m| m.is_file());
        if let (Ok(opened), Some(meta)) = (opened, plain) {
            if opened == dir.join(&name) {
                out.push((name, file, meta.len()));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Writes the head of the archive (settings, conversations), then what `tar` reads of the
/// project's folder, into `gzip`.
async fn feed(
    head: Vec<u8>,
    conversations: Vec<(String, std::fs::File, u64)>,
    mut tar: Child,
    mut out: ChildStdin,
) -> io::Result<()> {
    let said = keep_stderr(&mut tar);
    out.write_all(&head).await?;
    for (name, file, size) in conversations {
        out.write_all(&plain_file(&format!("conversations/{name}"), size, now()))
            .await?;
        // The agent may be writing it: exactly the size the header says, whatever it has now.
        let mut from = tokio::fs::File::from_std(file).take(size);
        let copied = tokio::io::copy(&mut from, &mut out).await?;
        let fill = (size - copied) + (BLOCK as u64 - size % BLOCK as u64) % BLOCK as u64;
        out.write_all(&vec![0u8; fill as usize]).await?;
    }
    let mut from = tar.stdout.take().expect("piped");
    tokio::io::copy(&mut from, &mut out).await?;
    out.shutdown().await?;
    drop(out);
    // 1: a file changed while it was read (an agent at work). More: something was not read.
    match tar.wait().await?.code() {
        Some(0 | 1) => Ok(()),
        _ => Err(io::Error::other(format!(
            "tar: {}",
            said.await.unwrap_or_default()
        ))),
    }
}

/// `GET /api/projects/NAME/backup`: the archive, written while it is sent. When it cannot be
/// completed the connection is cut, so the browser does not keep half a backup as a whole one.
pub async fn download(app: Arc<App>, name: String) -> Response {
    let dir = match app.store.project_dir(&name) {
        Ok(d) => d,
        Err(e) => return crate::io_error(e),
    };
    let made = now();
    let manifest = json!({
        "llm_box_backup": VERSION,
        "project": name,
        "made": date(made),
        "holds": "files/: the project's files. conversations/: its conversations with the agent. The settings are in this file. The tools installed in the project's container are not part of a backup.",
        "work_dir": app.runtime.work_dir(&app.store, &name).unwrap_or_default(),
        "agent_working": crate::busy_projects(&app).contains(&name),
        "settings": app.store.settings(&name),
    });
    let manifest = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
    let mut head = plain_file(MANIFEST, manifest.len() as u64, made);
    head.extend(tar::padded(&manifest));
    head.extend(tar::encode(&Header {
        name: b"conversations/".to_vec(),
        link: Vec::new(),
        kind: Kind::Dir,
        size: 0,
        mode: 0o755,
        uid: 0,
        gid: 0,
        mtime: made,
    }));
    let agent_dir = app.store.agent_dir(&name);
    let conversations = tokio::task::spawn_blocking(move || open_conversations(&agent_dir))
        .await
        .unwrap_or_default();
    // Each name of a hard link is kept as a file of its own: a restore takes no hard links.
    let mut args: Vec<String> = [
        "-c",
        "-f",
        "-",
        "--format=gnu",
        "--numeric-owner",
        "--hard-dereference",
        "--transform=flags=rh;s,^\\.,files,",
        "-C",
    ]
    .map(String::from)
    .to_vec();
    args.extend([dir.display().to_string(), ".".into()]);
    packed(
        &app,
        head,
        conversations,
        &args,
        name.clone(),
        format!("{name}-{}.tar.gz", date(made)),
    )
}

/// An archive written while it is sent: `head` and `conversations` first, then what `tar`
/// (run with `args`, as the owner of what the containers wrote) reads, all through `gzip`.
/// `label` names it in the log. Also the files of a chat (`chatfiles`).
pub fn packed(
    app: &App,
    head: Vec<u8>,
    conversations: Vec<(String, std::fs::File, u64)>,
    args: &[String],
    label: String,
    filename: String,
) -> Response {
    let tar = app
        .runtime
        .as_owner("tar", args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let gzip = Command::new("gzip")
        .args(["-1", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let (tar, mut gzip) = match (tar, gzip) {
        (Ok(t), Ok(g)) => (t, g),
        (Err(e), _) | (_, Err(e)) => {
            return text(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The archive could not be started (tar, gzip): {e}"),
            );
        }
    };
    let gzip_in = gzip.stdin.take().expect("piped");
    let mut packed = gzip.stdout.take().expect("piped");
    let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(8);
    tokio::spawn(async move {
        let fed = tokio::spawn(feed(head, conversations, tar, gzip_in));
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let sent = match packed.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_ok(),
                Err(e) => tx.send(Err(e)).await.is_ok() && false,
            };
            if !sent {
                // The download was given up: `tar` and `gzip` go with it.
                fed.abort();
                return;
            }
        }
        let done = fed.await.unwrap_or_else(|e| Err(io::Error::other(e)));
        let packed = gzip.wait().await.and_then(|s| {
            if s.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("gzip: {s}")))
            }
        });
        if let Err(e) = done.and(packed) {
            eprintln!("[{label}] archive not completed: {e}");
            let _ = tx.send(Err(e)).await;
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async {
        rx.recv().await.map(|chunk| (chunk, rx))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/gzip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(stream))
        .expect("valid response")
}

// ---------- Restore ----------

/// Why a restore stops, as the answer to the page; and whether it stopped because `tar` took
/// no more (then what `tar` said is the reason).
struct Refusal(Response, bool);

fn no(status: StatusCode, msg: impl Into<String>) -> Refusal {
    Refusal(text(status, msg), false)
}

fn not_written(e: io::Error) -> Refusal {
    let mut r = no(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("The backup could not be written to the box: {e}. Nothing was restored."),
    );
    r.1 = true;
    r
}

fn not_a_backup(why: &str) -> Refusal {
    no(
        StatusCode::BAD_REQUEST,
        format!(
            "This file is not a backup made by llm-box, or it is damaged ({why}). Nothing was restored."
        ),
    )
}

fn size_text(mb: u64) -> String {
    if mb >= 1024 {
        format!("{:.1} GB", mb as f64 / 1024.0)
    } else {
        format!("{mb} MB")
    }
}

/// The free space of the disk holding `path`, in MiB.
async fn free_mb(path: &Path) -> io::Result<u64> {
    let out = Command::new("df")
        .args(["-B1", "--output=avail"])
        .arg(path)
        .output()
        .await?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)
        .and_then(|l| l.trim().parse::<u64>().ok())
        .map(|bytes| bytes / MB)
        .ok_or_else(|| io::Error::other("df did not say how much is free"))
}

#[derive(Deserialize)]
struct Manifest {
    llm_box_backup: u64,
    project: String,
    /// The project's folder as Pi saw it, which its conversations name.
    #[serde(default)]
    work_dir: String,
    #[serde(default)]
    settings: Value,
}

/// What was restored, left out and changed.
#[derive(Default)]
struct Tally {
    files: u64,
    folders: u64,
    bytes: u64,
    conversations: u64,
    links_out: u64,
    hard_links: u64,
    special: u64,
    bits: u64,
    owners: u64,
    not_conversations: u64,
}

/// The two folders a restore unpacks into, beside the projects and beside their settings:
/// neither is a project until the restore is complete.
struct Staging {
    files: PathBuf,
    state: PathBuf,
}

const STAGING_PREFIX: &str = ".restore-";

impl Staging {
    fn new(app: &App) -> io::Result<Staging> {
        let id = format!(
            "{STAGING_PREFIX}{:x}-{:x}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let s = Staging {
            files: app.store.root.join(&id),
            state: app.store.state.join(&id),
        };
        std::fs::create_dir(&s.files)?;
        std::fs::create_dir_all(s.state.join("pi-agent/sessions"))?;
        Ok(s)
    }

    async fn remove(&self, app: &App) {
        if let Err(e) = app.runtime.remove_tree(&self.files).await {
            eprintln!("llm-box-web: {} not removed: {e}", self.files.display());
        }
        let _ = std::fs::remove_dir_all(&self.state);
    }
}

/// When the server starts: what a restore cut short by a stop of the server left behind.
pub async fn remove_leftovers(store: &crate::projects::Store, runtime: &Runtime) {
    for (dir, by_containers) in [(&store.root, true), (&store.state, false)] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            if !e.file_name().to_string_lossy().starts_with(STAGING_PREFIX) {
                continue;
            }
            let gone = if by_containers {
                runtime.remove_tree(&e.path()).await
            } else {
                std::fs::remove_dir_all(e.path())
            };
            if let Err(err) = gone {
                eprintln!("llm-box-web: {} not removed: {err}", e.path().display());
            }
        }
    }
}

/// The unpacked archive as it comes out of `gzip`, counted against the cap.
struct Unpacked {
    from: ChildStdout,
    got: u64,
    cap_mb: u64,
}

impl Unpacked {
    fn count(&mut self, n: usize) -> Result<(), Refusal> {
        self.got += n as u64;
        if self.got > self.cap_mb * MB {
            return Err(no(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "This backup unpacks to more than the {} this box takes. Nothing was restored.",
                    size_text(self.cap_mb)
                ),
            ));
        }
        Ok(())
    }

    async fn fill(&mut self, buf: &mut [u8]) -> Result<(), Refusal> {
        self.count(buf.len())?;
        self.from
            .read_exact(buf)
            .await
            .map(|_| ())
            .map_err(|_| not_a_backup("it ends too early"))
    }

    /// The next header; none where the archive ends without its end mark.
    async fn block(&mut self) -> Result<Option<[u8; BLOCK]>, Refusal> {
        let mut block = [0u8; BLOCK];
        let n = self.from.read(&mut block).await.unwrap_or(0);
        if n == 0 {
            return Ok(None);
        }
        self.count(n)?;
        if n < BLOCK {
            self.fill(&mut block[n..]).await?;
        }
        Ok(Some(block))
    }

    /// The content of a small entry, without the zeros that fill its last block.
    async fn small(&mut self, size: u64, most: u64) -> Result<Vec<u8>, Refusal> {
        if size > most {
            return Err(not_a_backup("a name or a header in it is too long"));
        }
        let mut data = vec![0u8; (size as usize).div_ceil(BLOCK) * BLOCK];
        self.fill(&mut data).await?;
        data.truncate(size as usize);
        Ok(data)
    }

    /// The content of an entry, in whole blocks, to `tar`, to a file, or to nowhere.
    async fn pour(&mut self, size: u64, mut to: Sink<'_>) -> Result<(), Refusal> {
        let mut left = size.div_ceil(BLOCK as u64) * BLOCK as u64;
        let mut real = size;
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            self.fill(&mut buf[..n]).await?;
            let written = match &mut to {
                Sink::Nowhere => Ok(()),
                // `tar` takes whole blocks.
                Sink::Tar(t) => t.write_all(&buf[..n]).await,
                Sink::File(f) => f.write_all(&buf[..n.min(real as usize)]).await,
            };
            written.map_err(not_written)?;
            left -= n as u64;
            real = real.saturating_sub(n as u64);
        }
        if let Sink::File(f) = &mut to {
            let _ = f.flush().await;
        }
        Ok(())
    }
}

enum Sink<'a> {
    Nowhere,
    Tar(&'a mut ChildStdin),
    File(tokio::fs::File),
}

/// The parts of an entry's path. An absolute path or one with `..` is refused: no backup
/// holds one.
fn parts(name: &[u8]) -> Result<Vec<&[u8]>, Refusal> {
    if name.starts_with(b"/") {
        return Err(not_a_backup("it holds an absolute path"));
    }
    let mut out = Vec::new();
    for part in name.split(|b| *b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => return Err(not_a_backup("it holds a path with '..'")),
            _ if part.len() > 255 || part.contains(&0) => {
                return Err(not_a_backup("it holds a name no folder can take"));
            }
            _ => out.push(part),
        }
    }
    Ok(out)
}

/// Whether a symbolic link in a folder `depth` levels below the project's folder stays inside
/// the project: a relative target that climbs (`..`) only at its start, and not above the
/// project. With every link of that shape, following links never leaves the project.
fn stays_inside(depth: usize, target: &[u8]) -> bool {
    if target.is_empty() || target.starts_with(b"/") || target.contains(&0) {
        return false;
    }
    let (mut up, mut down) = (0, false);
    for part in target.split(|b| *b == b'/') {
        match part {
            b"" | b"." => {}
            b".." if down => return false,
            b".." => {
                up += 1;
                if up > depth {
                    return false;
                }
            }
            _ => down = true,
        }
    }
    true
}

/// The ranges of ids (`first`, `count`) that exist inside the user's namespace, from
/// /proc/self/uid_map as read there.
fn id_ranges(map: &str) -> Vec<(u64, u64)> {
    map.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace().map(|n| n.parse::<u64>().ok());
            let (inside, _outside, count) = (w.next()??, w.next()??, w.next()??);
            Some((inside, count))
        })
        .collect()
}

/// The owners a restored file may have: with Podman the ids of the user's namespace; without
/// containers every file is the server's own.
async fn owners(app: &App) -> Option<[Vec<(u64, u64)>; 2]> {
    if !matches!(app.runtime, Runtime::Podman(_)) {
        return None;
    }
    let mut maps = [Vec::new(), Vec::new()];
    for (map, file) in maps.iter_mut().zip(["uid_map", "gid_map"]) {
        let out = app
            .runtime
            .as_owner("cat", &[format!("/proc/self/{file}")])
            .output()
            .await;
        *map = out
            .map(|o| id_ranges(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default();
    }
    Some(maps)
}

fn known(id: u64, ranges: &[(u64, u64)]) -> bool {
    ranges
        .iter()
        .any(|(first, count)| id >= *first && id - first < *count)
}

/// Reads the unpacked archive, keeps the conversations and hands the project's files on to
/// `tar`, each checked (see the top of this file).
async fn read_archive(
    mut from: Unpacked,
    mut tar_in: ChildStdin,
    staging: &Staging,
    caps: Caps,
    owners: Option<[Vec<(u64, u64)>; 2]>,
) -> Result<(Manifest, Tally), Refusal> {
    let mut manifest: Option<Manifest> = None;
    let mut tally = Tally::default();
    let mut entries = 0u64;
    let mut links: HashSet<Vec<u8>> = HashSet::new();
    let mut link_names = 0usize;
    let mut since_check = 0u64;
    // What the entries before the next one say about it.
    let (mut long_name, mut long_link) = (None::<Vec<u8>>, None::<Vec<u8>>);
    let (mut pax_size, mut pax_uid, mut pax_gid) = (None::<u64>, None::<u64>, None::<u64>);
    let cut = |mut v: Vec<u8>| {
        let end = v.iter().position(|b| *b == 0).unwrap_or(v.len());
        v.truncate(end);
        v
    };
    while let Some(block) = from.block().await? {
        if tar::is_zero(&block) {
            break;
        }
        entries += 1;
        if entries > caps.entries {
            return Err(no(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "This backup holds more than the {} files and folders this box takes. Nothing was restored.",
                    caps.entries
                ),
            ));
        }
        let mut h = tar::parse(&block).map_err(|e| not_a_backup(&e))?;
        match h.kind {
            Kind::LongName => {
                long_name = Some(cut(from.small(h.size, tar::MAX_NAME as u64 + 1).await?));
                continue;
            }
            Kind::LongLink => {
                long_link = Some(cut(from.small(h.size, tar::MAX_NAME as u64 + 1).await?));
                continue;
            }
            Kind::Pax => {
                let data = from.small(h.size, SMALL).await?;
                let number = |v: &[u8]| {
                    std::str::from_utf8(v)
                        .ok()
                        .and_then(|t| t.parse::<u64>().ok())
                        .ok_or_else(|| not_a_backup("an extended header is not understood"))
                };
                for (key, value) in tar::pax_records(&data).map_err(|e| not_a_backup(&e))? {
                    match key.as_slice() {
                        b"path" => long_name = Some(value),
                        b"linkpath" => long_link = Some(value),
                        b"size" => pax_size = Some(number(&value)?),
                        b"uid" => pax_uid = Some(number(&value)?),
                        b"gid" => pax_gid = Some(number(&value)?),
                        _ => {}
                    }
                }
                continue;
            }
            Kind::PaxGlobal => {
                from.pour(h.size, Sink::Nowhere).await?;
                continue;
            }
            Kind::Other(_) => {
                return Err(not_a_backup("it holds a kind of entry a backup never has"));
            }
            Kind::File | Kind::Dir | Kind::Symlink | Kind::HardLink | Kind::Special => {}
        }
        if let Some(name) = long_name.take() {
            h.name = name;
        }
        // An old way to say "folder": a file whose name ends with a slash.
        if h.kind == Kind::File && h.name.ends_with(b"/") {
            h.kind = Kind::Dir;
        }
        if let Some(link) = long_link.take() {
            h.link = link;
        }
        h.size = pax_size.take().unwrap_or(h.size);
        h.uid = pax_uid.take().unwrap_or(h.uid);
        h.gid = pax_gid.take().unwrap_or(h.gid);
        if h.name.len() > tar::MAX_NAME || h.link.len() > tar::MAX_NAME {
            return Err(not_a_backup("a name in it is too long"));
        }
        // Only a file has content: with anything else, where the next entry starts is unsure.
        if h.kind != Kind::File && h.size != 0 {
            return Err(not_a_backup("an entry that is not a file has content"));
        }
        let path = parts(&h.name)?;
        let top: &[u8] = path.first().copied().unwrap_or(b"");

        // The first entry says what this is.
        if manifest.is_none() {
            if path != [MANIFEST.as_bytes()] || h.kind != Kind::File {
                return Err(not_a_backup("it does not start as a backup does"));
            }
            let data = from.small(h.size, SMALL).await?;
            let m: Manifest = serde_json::from_slice(&data)
                .map_err(|_| not_a_backup("its first entry is not understood"))?;
            if m.llm_box_backup != VERSION {
                return Err(no(
                    StatusCode::BAD_REQUEST,
                    "This backup was made by a newer llm-box than this box runs: update the box (llm-box update), then restore it. Nothing was restored.",
                ));
            }
            manifest = Some(m);
            continue;
        }

        if top == b"conversations" {
            let name = match path.as_slice() {
                [_] if h.kind == Kind::Dir => continue,
                [_, name] if h.kind == Kind::File => String::from_utf8_lossy(name).into_owned(),
                _ => String::new(),
            };
            // A plain file with a name Pi gives its conversations, written by the server
            // itself: the page later names it, and the server reads it, as any other.
            if !sessions::valid_file(&name) || h.size > MAX_CONVERSATION {
                tally.not_conversations += 1;
                from.pour(h.size, Sink::Nowhere).await?;
                continue;
            }
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.state.join("pi-agent/sessions").join(&name))
                .await
                .map_err(|e| match e.kind() {
                    io::ErrorKind::AlreadyExists => not_a_backup("it holds a conversation twice"),
                    _ => no(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("A conversation could not be written: {e}. Nothing was restored."),
                    ),
                })?;
            from.pour(h.size, Sink::File(file)).await?;
            tally.conversations += 1;
            continue;
        }

        if top != b"files" {
            return Err(not_a_backup(
                "it holds something that is not part of a backup",
            ));
        }
        let rel = &path[1..];
        let joined = rel.join(&b'/');
        // Nothing is written through a link, so nothing is written outside the folder.
        let mut at = Vec::new();
        for part in rel {
            if !at.is_empty() {
                at.push(b'/');
            }
            at.extend_from_slice(part);
            if links.contains(&at) {
                return Err(not_a_backup(
                    "it holds an entry in the place of a link, or beneath one",
                ));
            }
        }
        // The project's folder itself is the server's: made by it, kept as it made it.
        if rel.is_empty() {
            if h.kind == Kind::Dir {
                continue;
            }
            return Err(not_a_backup("its files are not a folder"));
        }
        let keep = match h.kind {
            Kind::HardLink => {
                tally.hard_links += 1;
                false
            }
            Kind::Special => {
                tally.special += 1;
                false
            }
            Kind::Symlink if !stays_inside(rel.len() - 1, &h.link) => {
                tally.links_out += 1;
                false
            }
            _ => true,
        };
        if !keep {
            continue;
        }
        if h.mode & 0o7000 != 0 {
            tally.bits += 1;
        }
        let mut uid_gid = [h.uid, h.gid];
        match &owners {
            Some(ranges) => {
                if !known(h.uid, &ranges[0]) || !known(h.gid, &ranges[1]) {
                    tally.owners += 1;
                    uid_gid = [0, 0];
                }
            }
            None => uid_gid = [0, 0],
        }
        let out = Header {
            name: [b"./", joined.as_slice()].concat(),
            link: if h.kind == Kind::Symlink {
                h.link.clone()
            } else {
                Vec::new()
            },
            kind: h.kind,
            size: h.size,
            mode: if h.kind == Kind::Symlink {
                0o777
            } else {
                h.mode & 0o777
            },
            uid: uid_gid[0],
            gid: uid_gid[1],
            mtime: h.mtime,
        };
        tar_in
            .write_all(&tar::encode(&out))
            .await
            .map_err(not_written)?;
        match h.kind {
            Kind::Dir => tally.folders += 1,
            Kind::Symlink => {
                link_names += joined.len();
                if link_names > MAX_LINK_NAMES {
                    return Err(no(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "This backup holds more links than this box takes. Nothing was restored.",
                    ));
                }
                links.insert(joined);
                tally.files += 1;
            }
            _ => {
                from.pour(h.size, Sink::Tar(&mut tar_in)).await?;
                tally.files += 1;
                tally.bytes += h.size;
                since_check += h.size;
                if since_check >= DISK_CHECK_EVERY {
                    since_check = 0;
                    enough_free(&staging.files, caps.keep_free_mb, 0).await?;
                }
            }
        }
    }
    // What follows the end of the archive is read and counted, and is nothing.
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = from.from.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        from.count(n)?;
    }
    let manifest = manifest.ok_or_else(|| not_a_backup("it is empty"))?;
    // The end mark of an archive: `tar` takes no input without one.
    tar_in
        .write_all(&[0u8; 2 * BLOCK])
        .await
        .map_err(not_written)?;
    let _ = tar_in.shutdown().await;
    drop(tar_in);
    Ok((manifest, tally))
}

/// Refuses when the disk of the projects would be left with less than what is kept free
/// after `more_mb` more.
async fn enough_free(dir: &Path, keep_mb: u64, more_mb: u64) -> Result<(), Refusal> {
    let free = free_mb(dir).await.map_err(|e| {
        no(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The free space of the box could not be read: {e}. Nothing was restored."),
        )
    })?;
    if free < keep_mb.saturating_add(more_mb) {
        return Err(no(
            StatusCode::INSUFFICIENT_STORAGE,
            format!(
                "The box has not enough free space for this backup: {} are free, and {} must stay free. Nothing was restored.",
                size_text(free),
                size_text(keep_mb)
            ),
        ));
    }
    Ok(())
}

/// A name the restored project may take: as for a new project, and no settings left of an
/// earlier one.
fn name_free(app: &App, name: &str) -> Result<(), Refusal> {
    match app.store.free_name(name) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(no(
            StatusCode::CONFLICT,
            format!(
                "A project {name} exists already: give the restored project another name. Nothing was restored."
            ),
        )),
        Err(e) => Err(no(
            StatusCode::BAD_REQUEST,
            format!("The name of the restored project: {e}. Nothing was restored."),
        )),
        Ok(()) if app.store.state_dir(name).exists() => Err(no(
            StatusCode::CONFLICT,
            format!(
                "The server still holds settings of an earlier project '{name}': give the restored project another name. Nothing was restored."
            ),
        )),
        Ok(()) => Ok(()),
    }
}

/// The settings of the backup that a change from the page would be allowed to set now, and
/// which of `internet`, `limits` and `addresses` were left at their default, each with why.
fn settings_allowed(
    app: &App,
    who: &Person,
    asked: Value,
) -> (Settings, Vec<(&'static str, String)>) {
    let mut settings = Settings {
        owner: who.id.clone(),
        ..Settings::default()
    };
    let mut dropped = Vec::new();
    if asked.is_null() {
        return (settings, dropped);
    }
    let Ok(asked) = serde_json::from_value::<ProjectUpdate>(asked) else {
        dropped.push(("settings", "The settings of the backup were not understood: the project has the settings of a new one.".to_string()));
        return (settings, dropped);
    };
    let read = app.permissions.read();
    let not_let = |p: Permission| !read.allows_to(p, who.admin);
    if asked.internet == Some(true) {
        if not_let(Permission::Internet) {
            dropped.push(("internet", "Internet access was on in the backup. This box does not let the page switch it on: it is off.".into()));
        } else {
            settings.internet = true;
        }
    }
    let limits: crate::limits::Limits = asked.limits.map(Into::into).unwrap_or_default();
    if !limits.is_empty() {
        let why = if not_let(Permission::Limits) {
            Some("this box does not let the page change limits".to_string())
        } else {
            app.machine.validate(&limits).err()
        };
        match why {
            Some(why) => dropped.push((
                "limits",
                format!("The limits of the backup were not kept ({why}): the project has the limits of a new one."),
            )),
            None => settings.limits = limits,
        }
    }
    let list = asked.addresses.unwrap_or_default();
    if !list.is_empty() {
        let checked = if not_let(Permission::Addresses) {
            Err("this box does not let the page change local addresses".to_string())
        } else {
            addresses::checked(&list).and_then(|list| {
                let mut all = addresses::union(&app.store).map_err(|e| e.to_string())?;
                all.extend(list.iter().filter_map(|a| addresses::parse(a).ok()));
                all.sort();
                all.dedup();
                if all.len() > addresses::MAX_TOTAL {
                    return Err(format!(
                        "all projects together take at most {}",
                        addresses::MAX_TOTAL
                    ));
                }
                Ok(list)
            })
        };
        match checked {
            Ok(list) => settings.addresses = list,
            Err(why) => dropped.push((
                "addresses",
                format!("The local addresses of the backup were not kept ({why}): the project reaches none."),
            )),
        }
    }
    (settings, dropped)
}

/// Unpacks the upload into the staging folders.
async fn unpack(
    app: &App,
    staging: &Staging,
    upload: &mut BodyDataStream,
) -> Result<(Manifest, Tally), Refusal> {
    let caps = app.restore;
    let failed = |what: &str, e: io::Error| {
        no(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The restore could not be started ({what}): {e}"),
        )
    };
    let owners = owners(app).await;
    let mut gzip = Command::new("gzip")
        .args(["-d", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| failed("gzip", e))?;
    // -k: nothing that is there is ever written over, so no path is given twice.
    let mut args: Vec<String> = ["-x", "-f", "-", "-k", "-p", "--numeric-owner"]
        .map(String::from)
        .to_vec();
    args.push(
        if owners.is_some() {
            "--same-owner"
        } else {
            "--no-same-owner"
        }
        .into(),
    );
    args.extend(["-C".into(), staging.files.display().to_string()]);
    let mut tar = app
        .runtime
        .as_owner("tar", &args)
        // tar_failed reads what it says: in English, whatever the system's language.
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| failed("tar", e))?;
    let tar_said = keep_stderr(&mut tar);
    let mut packed = gzip.stdin.take().expect("piped");
    let from = Unpacked {
        from: gzip.stdout.take().expect("piped"),
        got: 0,
        cap_mb: caps.unpacked_mb,
    };
    let tar_in = tar.stdin.take().expect("piped");
    let feed = async {
        let mut got = 0u64;
        loop {
            let frame = tokio::time::timeout(IDLE, upload.next())
                .await
                .map_err(|_| {
                    no(
                        StatusCode::REQUEST_TIMEOUT,
                        "The upload stopped. Nothing was restored.",
                    )
                })?;
            let Some(frame) = frame else { break };
            let bytes = frame.map_err(|_| {
                no(
                    StatusCode::BAD_REQUEST,
                    "The upload was cut short. Nothing was restored.",
                )
            })?;
            got += bytes.len() as u64;
            if got > caps.upload_mb * MB {
                return Err(too_large(caps.upload_mb));
            }
            // `gzip` stops reading what it cannot unpack.
            if packed.write_all(&bytes).await.is_err() {
                return Err(not_gzip());
            }
        }
        let _ = packed.shutdown().await;
        drop(packed);
        Ok(())
    };
    let read = read_archive(from, tar_in, staging, caps, owners);
    let done = tokio::try_join!(feed, read);
    // Its input is closed by now: `tar` ends, and writes nothing more into the folder that
    // is removed when the restore is refused.
    let unpacked = tokio::time::timeout(IDLE, tar.wait()).await;
    let ((), (manifest, tally)) = match done {
        Ok(done) => done,
        // `tar` gave up (a full disk): what it said is the reason.
        Err(Refusal(_, true)) => return Err(tar_failed(&tar_said.await.unwrap_or_default())),
        Err(e) => {
            // `gzip` itself gave up (1): whatever was read of it, the file is not one of its own.
            let ended = tokio::time::timeout(Duration::from_secs(5), gzip.wait()).await;
            return Err(match ended {
                Ok(Ok(s)) if s.code() == Some(1) => not_gzip(),
                _ => e,
            });
        }
    };
    // 2: a warning (bytes after the end of the archive). 1: the file is damaged.
    match gzip.wait().await.map(|s| s.code()) {
        Ok(Some(0 | 2)) => {}
        _ => return Err(not_gzip()),
    }
    match unpacked {
        Ok(Ok(s)) if s.success() => Ok((manifest, tally)),
        _ => Err(tar_failed(&tar_said.await.unwrap_or_default())),
    }
}

fn not_gzip() -> Refusal {
    not_a_backup("it is not a .tar.gz file, or not a whole one")
}

fn too_large(cap_mb: u64) -> Refusal {
    no(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "This file is larger than the {} this box takes for a backup. Nothing was restored.",
            size_text(cap_mb)
        ),
    )
}

fn tar_failed(said: &str) -> Refusal {
    let first = said.lines().next().unwrap_or("tar stopped");
    if said.contains("File exists") {
        return not_a_backup("it holds the same file twice");
    }
    no(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("The files of the backup could not be unpacked: {first}. Nothing was restored."),
    )
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Gives the unpacked folders the project's name, with its settings: from here it exists.
async fn commit(
    app: &App,
    who: &Person,
    asked: Option<String>,
    manifest: Manifest,
    tally: Tally,
    staging: &Staging,
) -> Result<Value, Refusal> {
    let name = asked.unwrap_or(manifest.project);
    name_free(app, &name)?;
    let failed = |e: io::Error| {
        no(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The restored project could not be put in place: {e}. Nothing was restored."),
        )
    };
    let _writing = app.settings_gate.lock().await;
    let (settings, dropped) = settings_allowed(app, who, manifest.settings);
    let state = app.store.state_dir(&name);
    if let Some(parent) = state.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    std::fs::rename(&staging.state, &state).map_err(failed)?;
    let dir = app.store.root.join(&name);
    // Making the folder takes the name: two restores, or a restore and a new project, never
    // get the same one. The unpacked folder then takes its place in one step.
    let placed = app
        .store
        .save_settings(&name, settings.clone())
        .and_then(|()| std::fs::create_dir(&dir))
        .map_err(|e| (e, false))
        .and_then(|()| std::fs::rename(&staging.files, &dir).map_err(|e| (e, true)));
    if let Err((e, made)) = placed {
        let _ = std::fs::remove_dir_all(&state);
        if made {
            let _ = std::fs::remove_dir(&dir);
        }
        if e.kind() == io::ErrorKind::AlreadyExists {
            return name_free(app, &name).and(Err(failed(e)));
        }
        return Err(failed(e));
    }
    if !settings.addresses.is_empty() {
        if let Err(e) = addresses::write_union(&app.store) {
            eprintln!("[{name}] restored, but the projects' local addresses were not written: {e}");
        }
    }
    // Pi reopens a conversation only in the folder it names.
    if let Ok(cwd) = app.runtime.work_dir(&app.store, &name) {
        if !manifest.work_dir.is_empty() && manifest.work_dir != cwd {
            let dir = app.store.agent_dir(&name).join("sessions");
            let from = manifest.work_dir;
            let moved =
                tokio::task::spawn_blocking(move || sessions::move_cwd(&dir, &from, &cwd)).await;
            if let Ok(Err(e)) | Err(e) = moved.map_err(io::Error::other) {
                eprintln!("[{name}] conversations not moved: {e}");
            }
        }
    }
    let mut notes: Vec<String> = dropped.iter().map(|(_, why)| why.clone()).collect();
    let t = &tally;
    for (n, text) in [
        (
            t.links_out,
            count(t.links_out, "link that points", "links that point")
                + " outside the project: left out.",
        ),
        (
            t.hard_links,
            count(t.hard_links, "hard link", "hard links") + ": left out.",
        ),
        (
            t.special,
            count(t.special, "device file or pipe", "device files or pipes") + ": left out.",
        ),
        (
            t.not_conversations,
            count(t.not_conversations, "entry", "entries")
                + " among the conversations that Pi did not write: left out.",
        ),
        (
            t.bits,
            count(t.bits, "file or folder", "files or folders")
                + " with a special permission (setuid, setgid, sticky): restored without it.",
        ),
        (
            t.owners,
            count(t.owners, "file or folder", "files or folders")
                + " of an owner this box does not have: given to the main user of the container.",
        ),
    ] {
        if n > 0 {
            notes.push(text);
        }
    }
    eprintln!(
        "[{name}] restored from a backup: {} files, {} conversations",
        t.files, t.conversations
    );
    Ok(json!({
        "project": crate::project_json(app, who, &name).await,
        "files": t.files,
        "folders": t.folders,
        "bytes": t.bytes,
        "conversations": t.conversations,
        "settings_dropped": dropped.iter().map(|(what, _)| *what).collect::<Vec<_>>(),
        "notes": notes,
    }))
}

async fn restore_from(
    app: &App,
    who: &Person,
    asked: Option<String>,
    headers: &HeaderMap,
    upload: &mut BodyDataStream,
) -> Result<Value, Refusal> {
    // A restore makes a project: both are needed.
    for p in [Permission::Restore, Permission::Create] {
        if let Some(r) = crate::refused(app, who, p) {
            return Err(Refusal(r, false));
        }
    }
    let Ok(_one) = app.restore_gate.try_lock() else {
        return Err(no(
            StatusCode::CONFLICT,
            "Another backup is being restored: wait until it is done, then try again.",
        ));
    };
    let caps = app.restore;
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if declared > caps.upload_mb * MB {
        return Err(too_large(caps.upload_mb));
    }
    if let Some(name) = &asked {
        name_free(app, name)?;
    }
    // A backup never unpacks to less than its own size.
    enough_free(&app.store.root, caps.keep_free_mb, declared.div_ceil(MB)).await?;
    let staging = Staging::new(app).map_err(|e| {
        no(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The restore could not be started: {e}"),
        )
    })?;
    let done = match unpack(app, &staging, upload).await {
        Ok((manifest, tally)) => commit(app, who, asked, manifest, tally, &staging).await,
        Err(e) => Err(e),
    };
    if done.is_err() {
        staging.remove(app).await;
    }
    done
}

/// `POST /api/restore[?name=NEW]`, the archive as the body: a new project from a backup.
/// Without `name` it takes the name it had. Answers 201 with `project` (as in the list),
/// `files`, `folders`, `bytes`, `conversations`, `settings_dropped` (those of `internet`,
/// `limits`, `addresses` the box did not let through) and `notes`, sentences for the person
/// about everything left out or changed.
pub async fn restore(
    app: Arc<App>,
    who: Arc<Person>,
    asked: Option<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let mut upload = body.into_data_stream();
    match restore_from(&app, &who, asked, &headers, &mut upload).await {
        Ok(v) => (StatusCode::CREATED, Json(v)).into_response(),
        Err(Refusal(answer, _)) => {
            // A browser reads the answer only once its upload was taken: the rest of it is
            // read and thrown away, never kept, as far as the cap and while it keeps coming.
            let mut left = app.restore.upload_mb * MB;
            while let Ok(Some(Ok(bytes))) = tokio::time::timeout(IDLE, upload.next()).await {
                left = left.saturating_sub(bytes.len() as u64);
                if left == 0 {
                    break;
                }
            }
            answer
        }
    }
}

/// `GET /api/restore`: what a restore takes here, for the page to say and to check first.
pub fn info(app: &App) -> Value {
    json!({
        "max_mb": app.restore.upload_mb,
        "max_unpacked_mb": app.restore.unpacked_mb,
        "max_entries": app.restore.entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_798_070_399), "2026-12-23");
        assert_eq!(date(1_798_070_400), "2026-12-24");
        assert_eq!(date(1_709_251_199), "2024-02-29");
    }

    #[test]
    fn a_link_stays_inside_when_it_only_climbs_first_and_not_too_far() {
        for (depth, target) in [
            (0, "a"),
            (0, "a/b"),
            (0, "./a"),
            (1, "../a"),
            (1, ".."),
            (2, "../../a/b"),
            (2, "..//../a"),
        ] {
            assert!(stays_inside(depth, target.as_bytes()), "{depth} {target}");
        }
        for (depth, target) in [
            (0, ""),
            (0, "/etc/passwd"),
            (3, "/"),
            (0, ".."),
            (0, "../a"),
            (1, "../../a"),
            (1, "./../../a"),
            // Climbing after going down: where it ends depends on what `a` is.
            (5, "a/../b"),
            (5, "a/.."),
            (5, "../a/../.."),
            (5, "a\0b"),
        ] {
            assert!(!stays_inside(depth, target.as_bytes()), "{depth} {target}");
        }
    }

    #[test]
    fn paths() {
        let names = |n: &[u8]| parts(n).ok().map(|p| p.join(&b'|'));
        assert_eq!(names(b"./files/a//b/"), Some(b"files|a|b".to_vec()));
        assert_eq!(names(b"."), Some(Vec::new()));
        for bad in [
            &b"/files/a"[..],
            b"files/../a",
            b"..",
            b"files/a/..",
            &[b'n'; 256],
        ] {
            assert!(parts(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn owners_the_namespace_has() {
        let map = id_ranges("         0       1000          1\n         1     100000      65536\n");
        assert_eq!(map, [(0, 1), (1, 65536)]);
        assert!(known(0, &map) && known(1000, &map) && known(65536, &map));
        assert!(!known(65537, &map) && !known(u64::MAX, &map));
        assert!(!known(0, &id_ranges("")) && id_ranges("x y z\n1 2\n").is_empty());
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(512), "512 MB");
        assert_eq!(size_text(10240), "10.0 GB");
        assert_eq!(count(1, "link", "links"), "1 link");
        assert_eq!(count(3, "link", "links"), "3 links");
    }
}
