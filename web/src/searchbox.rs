// SPDX-License-Identifier: GPL-3.0-or-later
//! The search container: the one part of the chat's online search that is online. It runs
//! SearXNG (the search engine, which asks public search engines) and llm-box's reader
//! (`search/reader.py`, which reads one web page at one address), from SearXNG's image.
//!
//! Whether there is one is root's choice, not the page's: the file `/etc/llm-box/search`
//! (`sudo llm-box search on|off`) names the image, which root has pulled. Without the file
//! this server starts nothing, and with it nothing but that image, never pulled from here.
//!
//! The container has a network (pasta), and before anything in it uses the network, the rules
//! of `addresses::search_rules` are loaded in its network namespace: the web's two ports, to
//! addresses of the public Internet only. Until then the reader only listens on its socket;
//! SearXNG is started through it afterwards. A container whose rules do not load is removed.
//! It gets no folder of any project, no capability, a read-only system, and it publishes no
//! port: the server talks to the reader through a Unix socket in a folder of its own state.

use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

use crate::{
    addresses,
    runtime::{Podman, Runtime},
};

/// No project is called so (`projects::valid_name`), and no project's container.
pub const CONTAINER: &str = "llmbox-_search";
const READER: &str = include_str!("../search/reader.py");
const SETTINGS: &str = include_str!("../search/settings.yml");
const READER_IN_CONTAINER: &str = "/usr/local/lib/llm-box-reader.py";
/// The paid services llm-box can use instead: the word in root's file, SearXNG's name for it, its name for people.
/// web.sh has the same words (`search_service`).
const SERVICES: [(&str, &str, &str); 2] =
    [("brave", "braveapi", "Brave"), ("exa", "exaapi", "Exa")];
/// What the container may take: SearXNG and the reader need little.
const LIMITS: [&str; 6] = ["--memory", "1024m", "--pids-limit", "512", "--cpus", "2"];
/// The longest answer read from the reader.
const MAX_ANSWER: u64 = 16 * 1024 * 1024;

/// A paid search service, with its key (never shown, logged or given to a chat).
pub struct Service {
    engine: &'static str,
    pub name: &'static str,
    key: String,
}

/// Root's file with the key: `service = brave` and `key = ...`, each once. Anything else is an error, not a silent
/// return to the free engines: they are others who would then get the words.
fn read_service(text: &str) -> Option<Service> {
    let (mut service, mut key) = (None, None);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line.split_once('=')?;
        let slot = match name.trim() {
            "service" => &mut service,
            "key" => &mut key,
            _ => return None,
        };
        if slot.replace(value.trim()).is_some() {
            return None;
        }
    }
    let key = key.filter(|k| {
        (8..=200).contains(&k.len())
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    })?;
    let (_, engine, name) = SERVICES.into_iter().find(|s| Some(s.0) == service)?;
    Some(Service {
        engine,
        name,
        key: key.to_string(),
    })
}

/// SearXNG's settings: with a service, that one alone and none of the free engines.
fn settings(service: Option<&Service>) -> String {
    let Some(Service { engine, key, .. }) = service else {
        return SETTINGS.to_string();
    };
    let (_, rest) = SETTINGS
        .split_once("\ngeneral:\n")
        .expect("settings.yml has a part general");
    // A service that says "too many" is asked again soon, not after SearXNG's three minutes.
    let rest = rest.replacen(
        "\nsearch:\n",
        "\nsearch:\n  suspended_times:\n    SearxEngineAccessDenied: 10\n    SearxEngineTooManyRequests: 5\n",
        1,
    );
    format!(
        "use_default_settings:\n  engines:\n    keep_only:\n      - {engine}\nengines:\n  - name: {engine}\n    disabled: false\n    inactive: false\n    api_key: \"{key}\"\n\ngeneral:\n{rest}"
    )
}

pub struct SearchBox {
    /// Root's file: there and well formed, the search is installed.
    marker: PathBuf,
    /// Settings, the secret key and the socket's folder: under the server's state.
    dir: PathBuf,
    /// A reader that is already listening (development and tests): no container is made.
    given_socket: Option<PathBuf>,
    /// One at a time makes the container.
    gate: tokio::sync::Mutex<()>,
    /// This server made the container, loaded its rules and started the engine.
    up: AtomicBool,
}

/// The image root's file names: `image = REGISTRY/NAME[:TAG][@sha256:...]` on a line of its
/// own; empty lines and lines starting with `#` are skipped. Anything else: not installed.
pub fn marked_image(text: &str) -> Option<String> {
    let mut image = None;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line.split_once('=')?;
        if name.trim() != "image" || image.is_some() {
            return None;
        }
        let value = value.trim();
        let plain = !value.is_empty()
            && value.len() <= 300
            && value.starts_with(|c: char| c.is_ascii_alphanumeric())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "./:@_-".contains(c));
        if !plain {
            return None;
        }
        image = Some(value.to_string());
    }
    image
}

impl SearchBox {
    pub fn new(marker: PathBuf, dir: PathBuf, given_socket: Option<PathBuf>) -> Self {
        SearchBox {
            marker,
            dir,
            given_socket,
            gate: tokio::sync::Mutex::new(()),
            up: AtomicBool::new(false),
        }
    }

    /// The image to run, when root has turned the search on.
    pub fn image(&self) -> Option<String> {
        marked_image(&std::fs::read_to_string(&self.marker).ok()?)
    }

    pub fn installed(&self) -> bool {
        self.image().is_some()
    }

    /// The paid service root gave a key for, in `search-key` beside the marker. An error is in words for the person.
    pub fn service(&self) -> Result<Option<Service>, String> {
        let bad = "the file with the key of the search service cannot be used: sudo llm-box search key NAME";
        match std::fs::read_to_string(self.marker.with_file_name("search-key")) {
            Ok(text) => read_service(&text).map(Some).ok_or_else(|| bad.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(bad.into()),
        }
    }

    /// One search with the key, so that a wrong one is known at once and not in somebody's chat.
    pub async fn try_key(&self, runtime: &Runtime) -> Result<Option<&'static str>, String> {
        let Some(Service { name, .. }) = self.service()? else {
            return Ok(None);
        };
        let said = self
            .ask(
                runtime,
                "/search",
                &json!({"query": "Wikipedia"}),
                Duration::from_secs(30),
            )
            .await?;
        if said["results"].as_array().is_some_and(|r| !r.is_empty()) {
            return Ok(Some(name));
        }
        let why = said["unresponsive"][0][1]
            .as_str()
            .or(said["error"].as_str());
        Err(format!(
            "{name} did not answer a search with this key ({}). Is the key right, and has the account any searches left?",
            why.unwrap_or("it found nothing")
        ))
    }

    fn socket(&self) -> PathBuf {
        self.given_socket
            .clone()
            .unwrap_or_else(|| self.dir.join("run").join("search.sock"))
    }

    /// `podman run` for the container. `limited`: with its limits (the second try goes without).
    pub fn run_args(&self, image: &str, limited: bool) -> Vec<String> {
        let mut a: Vec<String> = [
            "run",
            "-d",
            "--pull=never",
            "--name",
            CONTAINER,
            "--hostname",
            "search",
            "--network",
            "pasta",
            "--label",
            "llm-box=search",
            "--cap-drop",
            "all",
            "--security-opt",
            "no-new-privileges",
            "--read-only",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/var/cache/searxng",
            // Its value comes from this server's environment, not from the command line.
            "-e",
            "SEARXNG_SECRET",
        ]
        .map(String::from)
        .to_vec();
        if limited {
            a.extend(LIMITS.map(String::from));
        }
        let dir = self.dir.display();
        a.extend([
            "-v".into(),
            format!("{dir}/etc:/etc/searxng:ro"),
            "-v".into(),
            format!("{dir}/reader.py:{READER_IN_CONTAINER}:ro"),
            "-v".into(),
            format!("{dir}/run:/run/llm-box-search"),
            "--entrypoint".into(),
            "python3".into(),
            image.to_string(),
            READER_IN_CONTAINER.into(),
        ]);
        a
    }

    /// What the container reads, written anew each time it is made; the secret key of
    /// SearXNG, made once (mode 600).
    fn write_files(&self) -> io::Result<String> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(self.dir.join("etc"))?;
        std::fs::create_dir_all(self.dir.join("run"))?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        // It may hold a key: made anew, for this user alone.
        let made = settings(self.service().map_err(io::Error::other)?.as_ref());
        let _ = std::fs::remove_file(self.dir.join("etc/settings.yml"));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode_600()
            .open(self.dir.join("etc/settings.yml"))?;
        io::Write::write_all(&mut f, made.as_bytes())?;
        std::fs::write(self.dir.join("reader.py"), READER)?;
        let _ = std::fs::remove_file(self.socket());
        let file = self.dir.join("secret");
        if let Ok(secret) = std::fs::read_to_string(&file) {
            let secret = secret.trim();
            if secret.len() >= 32 && secret.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(secret.to_string());
            }
        }
        let mut bytes = [0u8; 32];
        io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
        let secret = hex::encode(bytes);
        let _ = std::fs::remove_file(&file);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode_600()
            .open(&file)?;
        io::Write::write_all(&mut f, format!("{secret}\n").as_bytes())?;
        Ok(secret)
    }

    /// Removes the container, running or not. At the server's start (one left by an earlier
    /// server has rules, but perhaps not this version's reader) and when it must be made anew.
    pub async fn remove(&self, runtime: &Runtime) {
        self.up.store(false, Ordering::SeqCst);
        if let (Runtime::Podman(p), None) = (runtime, &self.given_socket) {
            let listed = p
                .podman(&[
                    "ps",
                    "-a",
                    "--filter",
                    "label=llm-box=search",
                    "--format",
                    "{{.Names}}",
                ])
                .await;
            let there = listed.is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .any(|l| l.trim() == CONTAINER)
            });
            if there {
                let _ = p.podman(&["rm", "-f", "-t", "2", CONTAINER]).await;
            }
        }
    }

    /// Makes sure the container runs behind its rules and the engine answers. The error is
    /// in words for the person.
    pub async fn ensure(&self, runtime: &Runtime) -> Result<(), String> {
        let Some(image) = self.image() else {
            return Err("the online search is not installed on this box".into());
        };
        if self.given_socket.is_some() {
            return self.health().await;
        }
        let Runtime::Podman(p) = runtime else {
            return Err("the online search needs the containers (not with --runtime local)".into());
        };
        let _one = self.gate.lock().await;
        if self.up.load(Ordering::SeqCst) && self.health().await.is_ok() {
            return Ok(());
        }
        self.up.store(false, Ordering::SeqCst);
        let made = self.make(p, &image).await;
        if let Err(e) = &made {
            eprintln!("[search] the search container was not started: {e}");
            let _ = p.podman(&["rm", "-f", "-t", "2", CONTAINER]).await;
        } else {
            self.up.store(true, Ordering::SeqCst);
        }
        made
    }

    async fn make(&self, p: &Podman, image: &str) -> Result<(), String> {
        let _ = p.podman(&["rm", "-f", "-t", "2", CONTAINER]).await;
        let have = p.podman(&["image", "exists", image]).await;
        if !have.is_ok_and(|o| o.status.success()) {
            return Err(format!(
                "its image ({image}) is not on this box: sudo llm-box search on"
            ));
        }
        let secret = self
            .write_files()
            .map_err(|e| format!("its files could not be written: {e}"))?;
        let mut last = String::new();
        let mut started = false;
        for limited in [true, false] {
            let out = tokio::process::Command::new(&p.program)
                .args(self.run_args(image, limited))
                .env("SEARXNG_SECRET", &secret)
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|e| format!("{}: {e}", p.program))?;
            if out.status.success() {
                started = true;
                break;
            }
            last = String::from_utf8_lossy(&out.stderr).trim().to_string();
            eprintln!(
                "[search] podman run failed{}: {last}",
                if limited {
                    " with its limits, trying without"
                } else {
                    ""
                }
            );
            let _ = p.podman(&["rm", "-f", "-t", "2", CONTAINER]).await;
        }
        if !started {
            return Err(format!("the container did not start: {last}"));
        }
        // Nothing in the container uses the network before this: the reader only listens.
        p.load_table(CONTAINER, &addresses::search_rules())
            .await
            .map_err(|e| {
                format!("its network rules could not be loaded, so it was removed: {e}")
            })?;
        let socket = self.socket();
        let mut answered = Err("its reader did not start".to_string());
        for _ in 0..50 {
            answered = request(
                &socket,
                "POST",
                "/start",
                Some(&json!({})),
                Duration::from_secs(5),
            )
            .await
            .map_err(|e| format!("its reader did not answer: {e}"));
            if answered.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        answered?;
        for _ in 0..120 {
            if self.health().await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Err("the search engine did not start in a minute".into())
    }

    async fn health(&self) -> Result<(), String> {
        match request(
            &self.socket(),
            "GET",
            "/health",
            None,
            Duration::from_secs(3),
        )
        .await
        {
            Ok(v) if v["engine"] == true => Ok(()),
            Ok(_) => Err("the search engine is not running".into()),
            Err(e) => Err(format!("the search side does not answer: {e}")),
        }
    }

    /// One question to the reader. When it does not answer, the container is made anew once.
    pub async fn ask(
        &self,
        runtime: &Runtime,
        path: &str,
        body: &Value,
        wait: Duration,
    ) -> Result<Value, String> {
        if self.given_socket.is_none() && !self.up.load(Ordering::SeqCst) {
            self.ensure(runtime).await?;
        }
        match request(&self.socket(), "POST", path, Some(body), wait).await {
            Ok(v) => Ok(v),
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Err("no answer in time".into()),
            Err(first) => {
                if self.given_socket.is_some() {
                    return Err(format!("the search side does not answer: {first}"));
                }
                self.up.store(false, Ordering::SeqCst);
                self.ensure(runtime).await?;
                request(&self.socket(), "POST", path, Some(body), wait)
                    .await
                    .map_err(|e| format!("the search side does not answer: {e}"))
            }
        }
    }
}

/// `mode(0o600)` under a name that says it.
trait Private {
    fn mode_600(&mut self) -> &mut Self;
}
impl Private for std::fs::OpenOptions {
    fn mode_600(&mut self) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o600)
    }
}

/// One HTTP/1.0 request on a Unix socket, the answer's body as JSON.
pub async fn request(
    socket: &Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
    wait: Duration,
) -> io::Result<Value> {
    let talk = async {
        let mut s = UnixStream::connect(socket).await?;
        let body = body.map(Value::to_string).unwrap_or_default();
        let head = format!(
            "{method} {path} HTTP/1.0\r\nHost: llm-box\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).await?;
        s.write_all(body.as_bytes()).await?;
        let mut buf = Vec::new();
        s.take(MAX_ANSWER).read_to_end(&mut buf).await?;
        let split = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad answer"))?;
        let status = String::from_utf8_lossy(&buf[..split]);
        if !status.lines().next().unwrap_or("").contains(" 200") {
            return Err(io::Error::other(format!(
                "answer {}",
                status.lines().next().unwrap_or("")
            )));
        }
        serde_json::from_slice(&buf[split + 4..])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    };
    tokio::time::timeout(wait, talk)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no answer in time"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_leaves_the_paid_service_alone_and_a_spoiled_file_is_an_error() {
        let paid = |t: &str| read_service(t).map(|s| settings(Some(&s)));
        let made = paid("# llm-box\nservice = brave\nkey = BSA-made_up.key1\n").unwrap();
        assert!(made.contains("keep_only:\n      - braveapi\nengines:"));
        assert!(made.contains("    api_key: \"BSA-made_up.key1\"\n"));
        assert!(!made.contains("name: duckduckgo") && !made.contains("name: mojeek"));
        assert!(made.contains("bind_address: \"127.0.0.1\"") && made.contains("    - json\n"));
        assert_eq!(settings(None), SETTINGS);
        for bad in [
            "",
            "service = brave\n",
            "key = abcdefgh\n",
            "service = other\nkey = abcdefgh\n",
            "service = brave\nkey = short\n",
            "service = brave\nkey = abcdefgh\"\n",
            "service = brave\nservice = exa\nkey = abcdefgh\n",
        ] {
            assert!(paid(bad).is_none(), "{bad:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let b = SearchBox::new(dir.path().join("search"), dir.path().join("state"), None);
        assert!(b.service().unwrap().is_none());
        std::fs::write(dir.path().join("search-key"), "nothing").unwrap();
        assert!(b.service().is_err() && b.write_files().is_err());
        std::fs::write(
            dir.path().join("search-key"),
            "service = exa\nkey = abcdefgh",
        )
        .unwrap();
        b.write_files().unwrap();
        let file = dir.path().join("state/etc/settings.yml");
        assert!(std::fs::read_to_string(&file).unwrap().contains("exaapi"));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let web_sh = include_str!("../../web.sh");
        for (word, _, name) in SERVICES {
            assert!(
                web_sh.contains(&format!("    {word}) echo {name} ")),
                "{word}"
            );
        }
    }

    // An engine that is only kept (`keep_only`) stays as SearXNG has it: often turned off.
    #[test]
    fn every_engine_kept_is_turned_on_and_told_to_people() {
        let kept: Vec<&str> = SETTINGS
            .split_once("keep_only:\n")
            .unwrap()
            .1
            .lines()
            .map_while(|l| l.strip_prefix("      - "))
            .collect();
        assert!(kept.len() > 1, "one engine alone: {kept:?}");
        for name in kept {
            let on = format!("  - name: {name}\n    disabled: false\n    inactive: false\n");
            assert!(SETTINGS.contains(&on), "{name} is not turned on");
            for told in [
                include_str!("../../README.md"),
                include_str!("../../web.sh"),
            ] {
                assert!(told.to_lowercase().contains(name), "{name} is not told");
            }
        }
    }

    #[test]
    fn only_a_well_formed_file_turns_the_search_on() {
        let image = "docker.io/searxng/searxng:2026.12.23-83df62b08@sha256:12a3ae4f";
        assert_eq!(
            marked_image(&format!("# llm-box\n\nimage = {image}\n")).as_deref(),
            Some(image)
        );
        assert_eq!(
            marked_image(&format!("image={image}")).as_deref(),
            Some(image)
        );
        for bad in [
            "",
            "# nothing\n",
            "on\n",
            "image =\n",
            "image = a b\n",
            "image = --privileged\n",
            "image = x; rm -rf /\n",
            "image = a\nimage = b\n",
            "image = a\nother = b\n",
            "imagine = a\n",
        ] {
            assert_eq!(marked_image(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_container_is_closed_but_for_the_web() {
        let t = tempfile::tempdir().unwrap();
        let b = SearchBox::new(t.path().join("search"), t.path().join("state/search"), None);
        assert!(!b.installed());
        std::fs::write(t.path().join("search"), "image = example.org/searxng:1\n").unwrap();
        assert_eq!(b.image().as_deref(), Some("example.org/searxng:1"));
        let args = b.run_args("example.org/searxng:1", true);
        let line = args.join(" ");
        for part in [
            "--name llmbox-_search ",
            "--network pasta ",
            "--pull=never ",
            "--cap-drop all ",
            "--security-opt no-new-privileges ",
            "--read-only ",
            "--memory 1024m ",
            "-e SEARXNG_SECRET ",
            "/etc/searxng:ro ",
            "--entrypoint python3 example.org/searxng:1 /usr/local/lib/llm-box-reader.py",
        ] {
            assert!(line.contains(part), "{part} missing: {line}");
        }
        // No port of it is published, it sees no project and not the socket of the model.
        for never in ["-p", "--publish", "--privileged", "--network host"] {
            assert!(!args.iter().any(|a| a == never), "{never}: {line}");
        }
        assert!(
            !line.contains("projects") && !line.contains("router.sock"),
            "{line}"
        );
        assert_eq!(args.iter().filter(|a| *a == "-v").count(), 3, "{line}");
        assert!(!b.run_args("x", false).join(" ").contains("--memory"));
        // The key is not in the arguments, and its file is the server's alone.
        let secret = b.write_files().unwrap();
        assert!(secret.len() == 64 && !line.contains(&secret));
        assert_eq!(b.write_files().unwrap(), secret);
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &str| {
            std::fs::metadata(t.path().join(p))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(
            (mode("state/search/secret"), mode("state/search")),
            (0o600, 0o700)
        );
        assert!(
            !SETTINGS.contains("secret_key") && SETTINGS.contains("bind_address: \"127.0.0.1\"")
        );
    }

    #[test]
    fn the_container_s_rules_let_the_web_through_and_nothing_local() {
        let rules = addresses::search_rules();
        assert!(rules.starts_with("table inet llm_box_search\ndelete table inet llm_box_search\n"));
        for range in [
            "10.0.0.0/8",
            "100.64.0.0/10",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "224.0.0.0/3",
            "fc00::/7",
            "fe80::/10",
            "ff00::/8",
        ] {
            assert!(rules.contains(range), "{range}");
        }
        let lines: Vec<&str> = rules.lines().map(str::trim).collect();
        let at = |start: &str| {
            lines
                .iter()
                .position(|l| l.starts_with(start))
                .expect(start)
        };
        // The refusals come before the web's ports, and everything else is refused after.
        assert!(at("ip daddr { 0.0.0.0/8") < at("tcp dport { 80, 443 } accept"));
        assert!(at("ip6 daddr {") < at("tcp dport { 80, 443 } accept"));
        assert_eq!(
            lines[at("tcp dport { 80, 443 } accept") + 1],
            "reject with icmpx admin-prohibited"
        );
    }
}
