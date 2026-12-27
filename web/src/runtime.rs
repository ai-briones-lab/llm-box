// SPDX-License-Identifier: GPL-3.0-or-later
//! Where a project's agent and terminal run: in its Podman container, or (for development and
//! tests, where there is no Podman) directly in the project folder.

use std::{
    collections::HashMap,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use tokio::process::Command;

use crate::{
    addresses,
    limits::{Limits, Machine, Resolved},
    permissions::{Permission, Permissions},
    projects::{Settings, Store, is_chat},
};

/// The router's address seen from inside a container: the container's own relay to the
/// server's Unix socket.
pub const ROUTER_IN_CONTAINER: &str = "http://127.0.0.1:9931";
pub const AGENT_DIR_IN_CONTAINER: &str = "/root/.pi/agent";
pub const WORK_DIR_IN_CONTAINER: &str = "/work";
/// The label that holds the limits a container was created with (`Limits::label`).
pub const LIMITS_LABEL: &str = "llm-box.limits";
/// On a container Podman refused to create with its limits, and that runs without them.
pub const REFUSED_LABEL: &str = "llm-box.limits-refused";
/// On a container: the id of the box's image it was created with. Its Pi is the one of that
/// image, mounted at `BASE_IN_CONTAINER`; a container with another id is made anew.
pub const BASE_LABEL: &str = "llm-box.base";
/// On a container and on a project's own image: the id of the box's image its system started
/// from. Another id than the box's image has now: the project's system is older than the box's.
pub const SYSTEM_LABEL: &str = "llm-box.system";
/// Where a container sees the box's image, read-only: Pi and its Node are run from there, so
/// that a project that keeps its own system still gets the Pi of the last update.
pub const BASE_IN_CONTAINER: &str = "/opt/llm-box";
const CONTAINER_PREFIX: &str = "llmbox-";
/// A project's own image is `localhost/llm-box-project:NAME` (a tag takes every project name).
const IMAGE_REPOSITORY: &str = "localhost/llm-box-project";
/// Each save of a project's system adds a layer to its image. At this many layers the next
/// save writes the whole system as one layer instead (slow: it copies everything once), so
/// that the count stays far from what the storage takes (some hundreds).
const SQUASH_AT: usize = 50;

#[derive(Clone, Debug)]
pub enum Runtime {
    Local { router: String },
    Podman(Podman),
}

#[derive(Clone, Debug)]
pub struct Podman {
    pub program: String,
    pub image: String,
    /// Holds `router.sock`, mounted read-only in every container at /run/llm-box.
    pub socket_dir: PathBuf,
    /// What the limits of the containers are sized from.
    pub machine: Machine,
    /// /sys/fs/cgroup: where the controllers handed to this user's systemd are read.
    pub cgroup_root: PathBuf,
    pub notes: Arc<Notes>,
    /// `nsenter` and `nft`: with them the server loads a project's network rules in the network
    /// namespace of its container, from outside (see `Podman::secure`).
    pub nsenter: String,
    pub nft: String,
    /// Whether projects may reach their local addresses now (`Permission::Addresses`).
    pub permissions: Arc<Permissions>,
}

/// What the server has to say once, shared by every copy of the runtime.
#[derive(Debug, Default)]
pub struct Notes {
    /// Projects whose container was made anew because its limits changed, and what to tell
    /// the person at the agent's next start.
    remade: Mutex<HashMap<String, String>>,
    /// The controllers last reported missing, so the log says it once and not at each start.
    missing: Mutex<Option<String>>,
    /// One at a time creates, saves or removes the container of a project: a page that starts
    /// its agent again must not start the container whose system is being saved.
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// What a project's container is created from.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// The project's own image when it has one, else the box's.
    pub image: String,
    /// The id of the box's image now.
    pub base: String,
    pub own: bool,
}

/// What a project has installed in its system, for the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct System {
    /// Whether it has a system of its own: something changed in its container, or was saved.
    pub own: bool,
    /// What that takes on disk beyond the box's image.
    pub bytes: u64,
    /// Its system started from an earlier image of the box than the one the box has now.
    pub older: bool,
}

/// A command to run for a project, before choosing pipes or a terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
}

impl Spec {
    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        if let Some(d) = &self.cwd {
            c.current_dir(d);
        }
        c
    }
}

pub fn container_name(project: &str) -> String {
    format!("{CONTAINER_PREFIX}{project}")
}

pub fn image_name(project: &str) -> String {
    format!("{IMAGE_REPOSITORY}:{project}")
}

/// Whether a line of `podman diff` (`A /path`, `C /path`, `D /path`) tells of something the
/// project put in its system. Not: where the mounts stand, what does not outlive a restart of
/// a machine either (/tmp, /var/tmp, /run), and the traces any use leaves in root's home.
fn is_own_change(line: &str) -> bool {
    const PLACES: [&str; 17] = [
        "/etc",
        "/etc/hostname",
        "/etc/hosts",
        "/etc/resolv.conf",
        "/opt",
        BASE_IN_CONTAINER,
        "/root",
        "/root/.pi",
        AGENT_DIR_IN_CONTAINER,
        "/root/.bash_history",
        "/root/.cache",
        "/root/.npm",
        "/run",
        "/tmp",
        "/var",
        "/var/tmp",
        WORK_DIR_IN_CONTAINER,
    ];
    const UNDER: [&str; 5] = [
        "/tmp/",
        "/var/tmp/",
        "/run/",
        "/root/.cache/",
        "/root/.npm/",
    ];
    let Some((_, path)) = line.trim().split_once(' ') else {
        return false;
    };
    !(PLACES.contains(&path) || UNDER.iter().any(|u| path.starts_with(u)))
}

impl Podman {
    /// `podman run` arguments for a project's container. `limits` are written on it as a label,
    /// and enforced unless `enforce` is off (the second try, when Podman refused them).
    pub fn run_args(
        &self,
        store: &Store,
        project: &str,
        settings: &Settings,
        limits: &Limits,
        enforce: bool,
        from: &Source,
    ) -> io::Result<Vec<String>> {
        let work = store.space_dir(project)?;
        let agent = store.agent_dir(project);
        // A network (pasta) for the Internet or for the project's local addresses; what it
        // reaches through it is decided by the rules `secure` loads after the start.
        // The chat space never has one, whatever it is given here.
        let network = if !is_chat(project) && settings.has_network() {
            "pasta"
        } else {
            "none"
        };
        let mut a: Vec<String> = vec!["run".into(), "-d".into()];
        a.extend(["--name".into(), container_name(project)]);
        // The chat space's name is no host name.
        let host = if is_chat(project) { "chat" } else { project };
        a.extend(["--hostname".into(), host.to_string()]);
        a.extend(["--network".into(), network.into()]);
        a.extend(["--label".into(), "llm-box=agent".into()]);
        a.extend([
            "--label".into(),
            format!("{LIMITS_LABEL}={}", limits.label()),
        ]);
        a.extend(["--label".into(), format!("{BASE_LABEL}={}", from.base)]);
        if !from.own {
            // A project's own image carries the label of the image its system started from.
            a.extend(["--label".into(), format!("{SYSTEM_LABEL}={}", from.base)]);
        }
        // Said either way: a project's own image carries the labels of the container it was
        // saved from, and one that ran without its limits must not say so for the next.
        let refused = if enforce { "no" } else { "yes" };
        a.extend(["--label".into(), format!("{REFUSED_LABEL}={refused}")]);
        if enforce {
            a.extend(limits.run_args());
        }
        a.extend([
            "--mount".into(),
            format!(
                "type=image,source={},destination={BASE_IN_CONTAINER}",
                from.base
            ),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:{WORK_DIR_IN_CONTAINER}:Z", work.display()),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:{AGENT_DIR_IN_CONTAINER}:Z", agent.display()),
        ]);
        a.extend([
            "-v".into(),
            format!("{}:/run/llm-box:ro", self.socket_dir.display()),
        ]);
        a.extend([
            "-w".into(),
            WORK_DIR_IN_CONTAINER.into(),
            from.image.clone(),
        ]);
        // The container's main process is the relay that gives Pi the router on 127.0.0.1:9931.
        a.extend(
            [
                "socat",
                "TCP-LISTEN:9931,bind=127.0.0.1,fork,reuseaddr",
                "UNIX-CONNECT:/run/llm-box/router.sock",
            ]
            .map(String::from),
        );
        Ok(a)
    }

    pub async fn podman(&self, args: &[&str]) -> io::Result<std::process::Output> {
        Command::new(&self.program)
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
    }

    /// Whether the project's container runs, and where its cgroup is as Podman tells it
    /// (`/user.slice/.../libpod-ID.scope/container` under /sys/fs/cgroup); none when Podman
    /// made it without one.
    pub async fn where_it_runs(&self, project: &str) -> (bool, Option<PathBuf>) {
        let out = self
            .podman(&[
                "container",
                "inspect",
                "-f",
                "{{.State.Running}} {{.State.CgroupPath}}",
                &container_name(project),
            ])
            .await;
        let Ok(out) = out else { return (false, None) };
        if !out.status.success() {
            return (false, None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        let running = words.next() == Some("true");
        let cgroup = words
            .next()
            .map(|p| p.trim_start_matches('/'))
            .filter(|p| !p.is_empty() && !p.split('/').any(|part| part == ".."))
            .map(|p| self.cgroup_root.join(p));
        (running, cgroup)
    }

    /// The cgroup controllers that can limit this user's containers: a limit whose controller
    /// is missing would make `podman run` fail. Rootless Podman has the user's own systemd
    /// make each container's cgroup, so what counts is what that systemd was handed; `podman
    /// info` looks at the cgroup of the server instead (its system service), and is asked only
    /// where there is no user manager. None when neither says.
    async fn controllers(&self) -> Option<Vec<String>> {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        if let Some(c) = crate::limits::user_manager_controllers(&self.cgroup_root, uid) {
            return Some(c);
        }
        let out = self
            .podman(&["info", "--format", "{{json .Host.CgroupControllers}}"])
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice::<Option<Vec<String>>>(&out.stdout)
            .ok()
            .map(Option::unwrap_or_default)
    }

    /// The limits a container of this project gets on this machine now: the project's or the
    /// machine's, less those Podman cannot enforce here (said once in the log). None when
    /// Podman does not say what it can enforce.
    async fn enforced(&self, settings: &Settings) -> Option<Limits> {
        let controllers = self.controllers().await?;
        let limits = self
            .machine
            .resolve(&settings.limits)
            .enforced_with(&controllers);
        let missing = [
            (limits.memory_mb.is_none(), "memory"),
            (limits.cpus.is_none(), "cpu"),
            (limits.pids.is_none(), "pids"),
        ]
        .iter()
        .filter(|(absent, _)| *absent)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(", ");
        let mut said = self.notes.missing.lock().unwrap();
        if said.as_deref() != Some(missing.as_str()) {
            if !missing.is_empty() {
                eprintln!(
                    "llm-box-web: no cgroup controller for {missing} is delegated to this user: the projects' containers run without that limit (sudo ./web.sh sets the delegation up)"
                );
            } else if said.is_some() {
                eprintln!("llm-box-web: memory, cpu and pids can be limited again");
            }
            *said = Some(missing);
        }
        Some(limits)
    }

    /// A label of an existing container; empty when it has none of that name.
    async fn label(&self, name: &str, label: &str) -> Option<String> {
        let format = format!("{{{{index .Config.Labels \"{label}\"}}}}");
        let out = self
            .podman(&["container", "inspect", "-f", &format, name])
            .await
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The id of the image an existing container was created from.
    async fn image_of(&self, name: &str) -> Option<String> {
        let out = self
            .podman(&["container", "inspect", "-f", "{{.Image}}", name])
            .await
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// What an image is asked with `format`; none when it is not there.
    async fn image(&self, image: &str, format: &str) -> Option<String> {
        let out = self
            .podman(&["image", "inspect", "-f", format, image])
            .await
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !text.is_empty()).then_some(text)
    }

    /// The id of the box's image now: an update builds another one under the same name.
    async fn base_id(&self) -> Option<String> {
        self.image(&self.image, "{{.Id}}").await
    }

    /// The id of the project's own image, when it has one.
    async fn own_image(&self, project: &str) -> Option<String> {
        self.image(&image_name(project), "{{.Id}}").await
    }

    pub async fn running(&self, name: &str) -> bool {
        self.podman(&["container", "inspect", "-f", "{{.State.Running}}", name])
            .await
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
            .unwrap_or(false)
    }

    /// One at a time for each project, see `Notes::gates`.
    async fn gate(&self, project: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = self
            .notes
            .gates
            .lock()
            .unwrap()
            .entry(project.to_string())
            .or_default()
            .clone();
        gate.lock_owned().await
    }

    /// Whether something was installed or changed in the container's system.
    async fn has_changes(&self, name: &str) -> io::Result<bool> {
        let out = self.podman(&["diff", name]).await?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "podman diff failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(is_own_change))
    }

    /// Saves the system of the project's container as the project's own image, so that the
    /// next container starts with what was installed in this one. The container is stopped
    /// first: nothing writes while it is saved. Nothing is saved when nothing was changed in
    /// it. Gives the id of the project's earlier image, to remove once this container is gone.
    async fn save_system(&self, project: &str) -> io::Result<Option<String>> {
        let name = container_name(project);
        let failed = |e: String| {
            io::Error::other(format!(
                "What is installed in this project could not be saved ({e}), so nothing was changed. Free some space on the box's disk and try again, or reset the project's system."
            ))
        };
        let out = self.podman(&["stop", "-t", "3", &name]).await?;
        // Podman may stop it and fail all the same (the image mounted in it was removed by
        // hand): what counts is that nothing runs in it.
        if !out.status.success() && self.running(&name).await {
            return Err(failed(format!(
                "podman stop failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        if !self
            .has_changes(&name)
            .await
            .map_err(|e| failed(e.to_string()))?
        {
            return Ok(None);
        }
        let earlier = self.own_image(project).await;
        // The image the container was created from: each save puts one layer on its layers.
        let from = self.image_of(&name).await;
        let layers = match &from {
            Some(image) => self.image(image, "{{len .RootFS.Layers}}").await,
            None => None,
        };
        let squash = layers
            .and_then(|n| n.parse::<usize>().ok())
            .is_some_and(|n| n >= SQUASH_AT);
        let mut args = vec!["commit", "-q"];
        if squash {
            args.push("--squash");
        }
        // A container from before the label was created from the box's image of its time.
        let started = match (self.label(&name, SYSTEM_LABEL).await.as_deref(), from) {
            (Some(""), Some(from)) => format!("LABEL {SYSTEM_LABEL}={from}"),
            _ => String::new(),
        };
        if !started.is_empty() {
            args.extend(["--change", started.as_str()]);
        }
        let image = image_name(project);
        args.extend([name.as_str(), image.as_str()]);
        let started = std::time::Instant::now();
        let out = self.podman(&args).await?;
        if !out.status.success() {
            return Err(failed(format!(
                "podman commit failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let now = self.own_image(project).await;
        if now.is_none() {
            return Err(failed("podman commit left no image".into()));
        }
        eprintln!(
            "[{project}] its system was saved as {image} in {:.1} s{}",
            started.elapsed().as_secs_f32(),
            if squash { ", as one layer" } else { "" }
        );
        Ok(earlier.filter(|e| Some(e) != now.as_ref()))
    }

    /// Removes the project's container, if it has one; the next start creates it. With `keep`
    /// its system is saved first (see `save_system`), and the container stays when that fails.
    async fn remove_container(&self, project: &str, keep: bool) -> io::Result<()> {
        let name = container_name(project);
        if !self
            .podman(&["container", "exists", &name])
            .await?
            .status
            .success()
        {
            return Ok(());
        }
        let earlier = if keep {
            self.save_system(project).await?
        } else {
            None
        };
        let exists = ["container", "exists", &name];
        if let Err(e) = self
            .checked(&["rm", "-f", "-t", "3", &name].map(String::from))
            .await
        {
            // The same: removed, with an error about the image that was mounted in it.
            if self.podman(&exists).await?.status.success() {
                return Err(e);
            }
        }
        if let Some(id) = earlier {
            // The project's image before this save: nothing uses it any more. What it shares
            // with the new one stays.
            if let Err(e) = self.checked(&["rmi".into(), id]).await {
                eprintln!("[{project}] its earlier image stays: {e}");
            }
        }
        Ok(())
    }

    /// Removes the project's own image, if it has one.
    async fn remove_image(&self, project: &str) -> io::Result<()> {
        if self.own_image(project).await.is_none() {
            return Ok(());
        }
        self.checked(&["rmi".into(), image_name(project)]).await
    }

    /// Removes the project's container when it was created with other limits than it gets
    /// now, or with another image of the box than the box has now (an update built one: Pi is
    /// run from it). Its system is saved first, and the next start creates the container from
    /// it: what was installed stays. Left alone when Podman does not answer or the system
    /// cannot be saved: better old limits than a lost container.
    async fn remove_if_outdated(&self, store: &Store, project: &str) -> bool {
        let name = container_name(project);
        let limits = match (
            self.enforced(&store.settings(project)).await,
            self.label(&name, LIMITS_LABEL).await,
        ) {
            (Some(now), Some(had)) if had != now.label() => Some((had, now)),
            _ => None,
        };
        let base = match (self.base_id().await, self.label(&name, BASE_LABEL).await) {
            (Some(now), Some(had)) => had != now,
            _ => false,
        };
        if limits.is_none() && !base {
            return false;
        }
        if let Err(e) = self.remove_container(project, true).await {
            eprintln!("[{project}] its container stays as it is: {e}");
            return false;
        }
        let Some((had, now)) = limits else {
            eprintln!(
                "[{project}] container removed, to be created again with the box's image of now"
            );
            return true;
        };
        let what = match (had.is_empty(), now.is_empty()) {
            (_, true) => "without limits".to_string(),
            (true, false) => format!("now with limits ({})", now.describe()),
            (false, false) => format!("with new limits ({})", now.describe()),
        };
        eprintln!("[{project}] container removed, to be created again {what}: it had '{had}'");
        self.notes.remade.lock().unwrap().insert(
            project.to_string(),
            format!(
                "The container of this project was made anew, {what}. What was installed in it is kept, and so are the project's files and conversations."
            ),
        );
        true
    }

    /// What the project's next container is created from: its own image when it has one.
    async fn source(&self, project: &str) -> io::Result<Source> {
        let base = self.base_id().await.ok_or_else(|| {
            io::Error::other(format!(
                "The box's image for the projects ({}) is not there: sudo llm-box web builds it.",
                self.image
            ))
        })?;
        let own = self.own_image(project).await.is_some();
        let image = if own {
            image_name(project)
        } else {
            self.image.clone()
        };
        Ok(Source { image, base, own })
    }

    /// Creates and starts the project's container, with its limits. If Podman refuses them
    /// (a kernel or a Podman that differs from what this was tried on), the container is
    /// created without: a project that does not start is worse than one without limits.
    async fn create(&self, store: &Store, project: &str) -> io::Result<()> {
        let settings = store.settings(project);
        let limits = match self.enforced(&settings).await {
            Some(l) => l,
            None => self
                .machine
                .resolve(&settings.limits)
                .enforced_with(&["memory", "cpu", "pids"].map(String::from)),
        };
        let from = self.source(project).await?;
        std::fs::create_dir_all(store.agent_dir(project))?;
        let first = self
            .checked(&self.run_args(store, project, &settings, &limits, true, &from)?)
            .await;
        let Err(e) = first else { return Ok(()) };
        if limits.is_empty() {
            return Err(e);
        }
        eprintln!(
            "[{project}] {e}; creating the container again without its limits ({})",
            limits.label()
        );
        let _ = self
            .podman(&["rm", "-f", "-t", "3", &container_name(project)])
            .await;
        self.checked(&self.run_args(store, project, &settings, &limits, false, &from)?)
            .await
    }

    /// What the project has installed, see `System`.
    async fn system(&self, project: &str) -> System {
        let name = container_name(project);
        let image = image_name(project);
        let layers = "{{.Size}} {{json .RootFS.Layers}}";
        let system_label = format!("{{{{index .Config.Labels \"{SYSTEM_LABEL}\"}}}}");
        let saved = self.image(&image, layers).await;
        // The size of what the container holds itself, and the image it was created from.
        let from = self.image_of(&name).await;
        let changed = match &from {
            Some(_) => self.has_changes(&name).await.unwrap_or(false),
            None => false,
        };
        if saved.is_none() && !changed {
            return System::default();
        }
        // What the container holds itself, beyond its image.
        let held = match self
            .podman(&["container", "inspect", "--size", "-f", "{{.SizeRw}}", &name])
            .await
        {
            Ok(o) if changed && o.status.success() => String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u64>()
                .unwrap_or(0),
            _ => 0,
        };
        // Where its system started: written on its image, else on its container, else (a
        // container from before the label) the image the container was created from.
        let started = match &saved {
            Some(_) => self.image(&image, &system_label).await,
            None => match self.label(&name, SYSTEM_LABEL).await {
                Some(l) if !l.is_empty() => Some(l),
                _ => from,
            },
        };
        let split = |text: &str| -> Option<(u64, String)> {
            let (size, layers) = text.split_once(' ')?;
            Some((size.parse().ok()?, layers.trim().to_string()))
        };
        let mut bytes = 0;
        if let Some((size, own_layers)) = saved.as_deref().and_then(split) {
            // What the image shares with the one it started from is on the disk once: it
            // counts only when that image is gone, or when the system was saved as one layer.
            let shared = match &started {
                Some(id) => self.image(id, layers).await,
                None => None,
            };
            let shared = shared
                .as_deref()
                .and_then(split)
                .filter(|(_, base_layers)| {
                    let common = base_layers.trim_end_matches(']');
                    common.len() > 1 && own_layers.starts_with(common)
                })
                .map_or(0, |(size, _)| size);
            bytes += size.saturating_sub(shared);
        }
        bytes += held;
        let older = match (self.base_id().await, &started) {
            (Some(now), Some(started)) => now != *started,
            _ => false,
        };
        System {
            own: true,
            bytes,
            older,
        }
    }

    /// The process id of a running container and its network mode (`none` or `pasta`).
    async fn pid_and_network(&self, name: &str) -> io::Result<(u32, String)> {
        let out = self
            .podman(&[
                "container",
                "inspect",
                "-f",
                "{{.State.Pid}} {{.HostConfig.NetworkMode}}",
                name,
            ])
            .await?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        let pid = words.next().and_then(|p| p.parse::<u32>().ok());
        match (out.status.success(), pid, words.next()) {
            (true, Some(pid), Some(mode)) if pid > 0 => Ok((pid, mode.to_string())),
            _ => Err(io::Error::other(format!(
                "podman does not say where the container runs: {} {}",
                text.trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    /// Loads the rules of `addresses::rules` in the network namespace of the project's running
    /// container: `nsenter -U -n -t PID nft -f -`, as the owner of the container's user
    /// namespace, without root. Nothing to load in a container without network.
    async fn load_rules(&self, project: &str, settings: &Settings) -> io::Result<()> {
        let name = container_name(project);
        let (_, mode) = self.pid_and_network(&name).await?;
        if mode == "none" {
            return Ok(());
        }
        let entries: &[String] = if self.permissions.allows(Permission::Addresses) {
            &settings.addresses
        } else {
            &[]
        };
        let rules = addresses::rules(entries, settings.internet).map_err(io::Error::other)?;
        self.load_table(&name, &rules).await
    }

    /// Loads nft rules in the network namespace of a running container, from outside, and
    /// makes sure that the container they went to is still the one that runs under that name.
    pub async fn load_table(&self, name: &str, rules: &str) -> io::Result<()> {
        use tokio::io::AsyncWriteExt;
        let (pid, _) = self.pid_and_network(name).await?;
        let mut child = Command::new(&self.nsenter)
            .args(["-U", "-n", "-t", &pid.to_string(), &self.nft, "-f", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", self.nsenter)))?;
        let mut stdin = child.stdin.take().expect("piped");
        let fed = async {
            stdin.write_all(rules.as_bytes()).await?;
            drop(stdin);
            child.wait_with_output().await
        };
        let out = tokio::time::timeout(std::time::Duration::from_secs(20), fed)
            .await
            .map_err(|_| io::Error::other("nft did not answer in 20 seconds"))??;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "{} ({}): {}",
                self.nft,
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        // The rules went where the process `pid` was: it must still be this container.
        match self.pid_and_network(name).await {
            Ok((now, _)) if now == pid => Ok(()),
            _ => Err(io::Error::other("the container went away meanwhile")),
        }
    }

    /// Puts the project's running container behind its network rules, at each start and when
    /// its addresses change (the rules are gone when a container stops; loading replaces them
    /// in one step). A container whose rules cannot be loaded is stopped: it must not run
    /// with a network and without them.
    pub async fn secure(&self, store: &Store, project: &str) -> io::Result<()> {
        let Err(e) = self.load_rules(project, &store.settings(project)).await else {
            return Ok(());
        };
        let name = container_name(project);
        let stopped = match self.podman(&["stop", "-t", "3", &name]).await {
            Ok(o) if o.status.success() => "its container was stopped".to_string(),
            Ok(o) => format!(
                "and its container could not be stopped ({})",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
            Err(e) => format!("and its container could not be stopped ({e})"),
        };
        eprintln!("[{project}] network rules not loaded: {e}; {stopped}");
        Err(io::Error::other(format!(
            "The network rules of this project could not be loaded, so {stopped}: {e}"
        )))
    }

    pub async fn checked(&self, args: &[String]) -> io::Result<()> {
        let out = Command::new(&self.program).args(args).output().await?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "podman {} failed: {}",
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

impl Runtime {
    pub fn router_for_agent(&self) -> String {
        match self {
            Runtime::Local { router } => router.clone(),
            Runtime::Podman(_) => ROUTER_IN_CONTAINER.into(),
        }
    }

    pub async fn is_running(&self, project: &str) -> bool {
        match self {
            Runtime::Local { .. } => true,
            Runtime::Podman(p) => p.running(&container_name(project)).await,
        }
    }

    /// Starts the project's container if needed, creating it the first time, and again when
    /// it was created with other limits than the project has now or with an earlier image of
    /// the box (what was installed in it is saved and stays). A running container is left
    /// as it is: someone may be working in it. Then its network rules are loaded, in a
    /// running one too (one started before the server, or by hand, has none): nothing is run
    /// in a container before this returns.
    pub async fn ensure_running(&self, store: &Store, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        let _one = p.gate(project).await;
        if !self.is_running(project).await {
            let name = container_name(project);
            let exists = p
                .podman(&["container", "exists", &name])
                .await?
                .status
                .success();
            if exists && !p.remove_if_outdated(store, project).await {
                p.checked(&["start".into(), name]).await?
            } else {
                p.create(store, project).await?
            }
        }
        p.secure(store, project).await
    }

    /// Loads the project's network rules again when its container runs: its addresses changed.
    pub async fn reload_rules(&self, store: &Store, project: &str) -> io::Result<()> {
        match self {
            Runtime::Podman(p) if self.is_running(project).await => p.secure(store, project).await,
            _ => Ok(()),
        }
    }

    /// When the server starts: every running container gets the rules of this version (one
    /// from before there were rules has none), and is stopped when they do not load.
    pub async fn secure_running_containers(&self, store: &Store) {
        let Runtime::Podman(p) = self else {
            return;
        };
        let out = p
            .podman(&[
                "ps",
                "--filter",
                "label=llm-box=agent",
                "--format",
                "{{.Names}}",
            ])
            .await;
        let Ok(out) = out else { return };
        for name in String::from_utf8_lossy(&out.stdout).lines() {
            let Some(project) = name.trim().strip_prefix(CONTAINER_PREFIX) else {
                continue;
            };
            if store.space_dir(project).is_ok() {
                let _ = p.secure(store, project).await;
            }
        }
    }

    /// When the server starts, nobody is at work in a container yet (agents and terminals
    /// are the server's own children): the moment to remove every container created with
    /// other limits than its project has now, or with an earlier image of the box, running or
    /// not. What was installed in each is saved first; each is created again from that at its
    /// project's next start.
    pub async fn remove_outdated_containers(&self, store: &Store) {
        let Runtime::Podman(p) = self else {
            return;
        };
        let out = p
            .podman(&[
                "ps",
                "-a",
                "--filter",
                "label=llm-box=agent",
                "--format",
                "{{.Names}}",
            ])
            .await;
        let names = match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(o) => {
                let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                eprintln!("llm-box-web: the containers' limits were not checked: {e}");
                return;
            }
            Err(e) => {
                eprintln!("llm-box-web: the containers' limits were not checked: {e}");
                return;
            }
        };
        for name in names.lines() {
            let Some(project) = name.trim().strip_prefix(CONTAINER_PREFIX) else {
                continue;
            };
            if store.space_dir(project).is_ok() {
                let _one = p.gate(project).await;
                p.remove_if_outdated(store, project).await;
            }
        }
    }

    /// Whether the project's container is running, and whether it is one Podman refused to
    /// create with its limits (it runs without any, see `Podman::create`).
    pub async fn state(&self, project: &str) -> (bool, bool) {
        let Runtime::Podman(p) = self else {
            return (true, false);
        };
        let format =
            format!("{{{{.State.Running}}}} {{{{index .Config.Labels \"{REFUSED_LABEL}\"}}}}");
        let out = p
            .podman(&[
                "container",
                "inspect",
                "-f",
                &format,
                &container_name(project),
            ])
            .await;
        let Ok(out) = out else { return (false, false) };
        if !out.status.success() {
            return (false, false);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        (words.next() == Some("true"), words.next() == Some("yes"))
    }

    /// Those of the project's limits that Podman can enforce on this machine (each needs its
    /// cgroup controller); all of them when Podman does not say, as `Podman::create` then
    /// tries them all. None without containers.
    pub async fn enforceable(&self, settings: &Settings) -> Option<Limits> {
        let Runtime::Podman(p) = self else {
            return None;
        };
        Some(match p.enforced(settings).await {
            Some(l) => l,
            None => p
                .machine
                .resolve(&settings.limits)
                .enforced_with(&["memory", "cpu", "pids"].map(String::from)),
        })
    }

    /// What to tell the person once when the project's container was made anew for its limits.
    pub fn remade_note(&self, project: &str) -> Option<String> {
        let Runtime::Podman(p) = self else {
            return None;
        };
        p.notes.remade.lock().unwrap().remove(project)
    }

    /// The limits of a project's container; none without containers.
    pub fn limits(&self, settings: &Settings) -> Option<Resolved> {
        match self {
            Runtime::Local { .. } => None,
            Runtime::Podman(p) => Some(p.machine.resolve(&settings.limits)),
        }
    }

    pub async fn stop(&self, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        let out = p
            .podman(&["stop", "-t", "3", &container_name(project)])
            .await?;
        if out.status.success()
            || !p
                .podman(&["container", "exists", &container_name(project)])
                .await?
                .status
                .success()
        {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ))
        }
    }

    /// Removes the container so the next start creates it with new settings. What was
    /// installed in it is saved as the project's own image first, and the next container is
    /// created from that; when it cannot be saved, the container stays (stopped) and this fails.
    pub async fn recreate_on_next_start(&self, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        let _one = p.gate(project).await;
        // Asked for by the person (a setting changed, a new name): nothing more to tell them.
        p.notes.remade.lock().unwrap().remove(project);
        p.remove_container(project, true).await
    }

    /// Takes the project's system back to the box's image: its container and its own image
    /// go, with what was installed in them (also for a project that is deleted, and for the
    /// old name of a renamed one).
    pub async fn reset_system(&self, project: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        let _one = p.gate(project).await;
        p.notes.remade.lock().unwrap().remove(project);
        p.remove_container(project, false).await?;
        p.remove_image(project).await
    }

    /// The project's own image follows its new name. Its container must be gone already
    /// (`recreate_on_next_start`), and the project not renamed yet: when this fails, nothing
    /// was renamed. `reset_system(from)` once the project has its new name.
    pub async fn copy_system(&self, from: &str, to: &str) -> io::Result<()> {
        let Runtime::Podman(p) = self else {
            return Ok(());
        };
        if p.own_image(from).await.is_none() {
            // Nothing to take along, and nothing an earlier project of that name left.
            return p.remove_image(to).await;
        }
        p.checked(&["tag".into(), image_name(from), image_name(to)])
            .await
    }

    /// The Pi command as it is run in a project. In a container, `pi` is the one of the box's
    /// image with its own Node, mounted at `BASE_IN_CONTAINER`: a project that keeps its own
    /// system does not keep an old Pi with it. A container from before the mount (one that
    /// could not be made anew) runs the Pi it holds.
    pub fn pi_command(&self, pi: &[String]) -> Vec<String> {
        match self {
            Runtime::Podman(_) if pi == ["pi"] => {
                let script = format!(
                    "b={BASE_IN_CONTAINER}/usr/local/bin; if [ -x \"$b/node\" ] && [ -e \"$b/pi\" ]; then exec \"$b/node\" \"$b/pi\" \"$@\"; fi; exec pi \"$@\""
                );
                ["sh", "-c", &script, "pi"].map(String::from).to_vec()
            }
            _ => pi.to_vec(),
        }
    }

    /// What the project has installed in its system; nothing without containers.
    pub async fn system(&self, project: &str) -> System {
        match self {
            Runtime::Local { .. } => System::default(),
            Runtime::Podman(p) => p.system(project).await,
        }
    }

    /// Deletes a folder the containers wrote in. Files a container's other users made belong
    /// to the user's subordinate ids: only `podman unshare` (root of that id range) removes them.
    pub async fn remove_tree(&self, path: &std::path::Path) -> io::Result<()> {
        if !path.exists() {
            return Ok(());
        }
        match self {
            Runtime::Local { .. } => std::fs::remove_dir_all(path),
            Runtime::Podman(p) => {
                p.checked(&[
                    "unshare".into(),
                    "rm".into(),
                    "-rf".into(),
                    "--".into(),
                    path.display().to_string(),
                ])
                .await
            }
        }
    }

    /// A command that reads or writes a folder the containers wrote in, for the same reason
    /// run by `podman unshare`: there it is root over the user's own id and its subordinate
    /// ids, and nothing more.
    pub fn as_owner(&self, program: &str, args: &[String]) -> Command {
        match self {
            Runtime::Local { .. } => {
                let mut c = Command::new(program);
                c.args(args);
                c
            }
            Runtime::Podman(p) => {
                let mut c = Command::new(&p.program);
                c.arg("unshare").arg(program).args(args);
                c
            }
        }
    }

    pub fn agent_dir(&self, store: &Store, project: &str) -> String {
        match self {
            Runtime::Local { .. } => store.agent_dir(project).display().to_string(),
            Runtime::Podman(_) => AGENT_DIR_IN_CONTAINER.into(),
        }
    }

    /// The project's folder as Pi sees it, which Pi records in each session file.
    pub fn work_dir(&self, store: &Store, project: &str) -> io::Result<String> {
        match self {
            Runtime::Local { .. } => Ok(store.space_dir(project)?.display().to_string()),
            Runtime::Podman(_) => Ok(WORK_DIR_IN_CONTAINER.into()),
        }
    }

    /// A command run in the project: in its container, or in its folder.
    pub fn exec(
        &self,
        store: &Store,
        project: &str,
        argv: &[String],
        env: &[(String, String)],
        tty: bool,
    ) -> io::Result<Spec> {
        match self {
            Runtime::Local { .. } => Ok(Spec {
                program: argv[0].clone(),
                args: argv[1..].to_vec(),
                env: env.to_vec(),
                cwd: Some(store.space_dir(project)?),
            }),
            Runtime::Podman(p) => {
                let mut args: Vec<String> = vec!["exec".into(), "-i".into()];
                if tty {
                    args.push("-t".into());
                }
                for (k, v) in env {
                    args.extend(["-e".into(), format!("{k}={v}")]);
                }
                args.extend([
                    "-w".into(),
                    WORK_DIR_IN_CONTAINER.into(),
                    container_name(project),
                ]);
                args.extend(argv.iter().cloned());
                Ok(Spec {
                    program: p.program.clone(),
                    args,
                    env: vec![],
                    cwd: None,
                })
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::projects::CHAT;

    fn setup() -> (tempfile::TempDir, Store, Podman) {
        let t = tempfile::tempdir().unwrap();
        let store = Store {
            root: t.path().join("p"),
            state: t.path().join("s"),
            chat_limits: Limits {
                memory_mb: Some(2048),
                cpus: Some(2),
                pids: Some(256),
            },
        };
        std::fs::create_dir_all(&store.root).unwrap();
        store.create("demo", Settings::default()).unwrap();
        let podman = Podman {
            program: "podman".into(),
            image: "llm-box-agent".into(),
            socket_dir: t.path().join("run"),
            machine: Machine {
                memory_mb: 15921,
                cpus: 16,
            },
            // No user manager there: the stand-in Podman is asked.
            cgroup_root: t.path().join("cgroup"),
            notes: Default::default(),
            nsenter: "nsenter".into(),
            nft: "nft".into(),
            permissions: Arc::new(Permissions::new(t.path().join("permissions"))),
        };
        (t, store, podman)
    }

    /// Writes a script to run. Another process writes it: were the file open for writing in
    /// this one, a test that starts a program at that moment would hand the open file to it,
    /// and running the script would fail meanwhile ("Text file busy").
    fn write_script(path: &std::path::Path, text: String) {
        use std::io::Write;
        let mut sh = std::process::Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        sh.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(sh.wait().unwrap().success());
    }

    /// What the machine of `setup` gives a project by default, every controller delegated.
    fn limits() -> Limits {
        Limits {
            memory_mb: Some(4096),
            cpus: Some(8),
            pids: Some(512),
        }
    }

    /// A stand-in Podman for one project (`demo`): writes each call in `log`, answers `info`
    /// with the controllers in the file `controllers` (fails without it), `ps` with
    /// `llmbox-demo`, and refuses `run` with `--memory` when the file `refuse` exists. The
    /// container exists when the file `label` does (its limits label), runs when `running`
    /// does, and has the labels in `base-label` and `system-label`, which `run` writes. The
    /// box's image is `base1` (or what the file `base` says). `diff` gives the file `diff`
    /// (without it, what a container shows in which nothing was installed); `commit` makes
    /// the project's image `own1`, `own2`... (the file `image`), and fails when the file
    /// `commit-fails` exists; with the file `complains`, `stop` and `rm` do their work and
    /// fail all the same (Podman, once the image mounted in a container is gone); an image whose name starts with `gone` is not there. `unshare` runs what it is given.
    pub fn fake_podman_script(dir: &std::path::Path) -> PathBuf {
        let d = dir.display();
        let fake = dir.join("podman.sh");
        write_script(
            &fake,
            format!(
                r#"#!/bin/sh
echo "$*" >> {d}/log
there() {{ [ -e {d}/label ] || exit 125; }}
case "$1 $2" in
  info*) cat {d}/controllers 2>/dev/null || exit 1 ;;
  "container exists") [ -e {d}/label ] ;;
  "container inspect") case "$*" in
      *State.Pid*) n=none; case "$(cat {d}/runargs 2>/dev/null)" in *"--network pasta"*) n=pasta ;; esac; echo "4242 $n" ;;
      *Running*) r=false; [ ! -e {d}/running ] || r=true; f=; [ ! -e {d}/refused ] || f=yes; echo "$r $f" ;;
      *SizeRw*) there; echo 3000 ;;
      *"{{{{.Image}}}}"*) there; cat {d}/from 2>/dev/null || echo base1 ;;
      *llm-box.base*) there; cat {d}/base-label 2>/dev/null ;;
      *llm-box.system*) there; cat {d}/system-label 2>/dev/null || echo ;;
      *) cat {d}/label ;;
    esac ;;
  "image inspect") case "$5" in
      gone*) exit 125 ;;
      *llm-box-project:demo) [ -e {d}/image ] || exit 125
        case "$4" in *Size*) echo '700 ["l1","l2","mine"]' ;; *llm-box.system*) cat {d}/image-system 2>/dev/null || echo base1 ;; *) cat {d}/image ;; esac ;;
      *llm-box-project:*) [ -e {d}/image-$5 ] || exit 125; cat {d}/image-$5 ;;
      *) case "$4" in *len*) cat {d}/layers 2>/dev/null || echo 8 ;; *Size*) echo '600 ["l1","l2"]' ;; *) cat {d}/base 2>/dev/null || echo base1 ;; esac ;;
    esac ;;
  ps*) echo llmbox-demo; echo llmbox-gone; echo other ;;
  unshare*) shift; "$@" ;;
  diff*) cat {d}/diff 2>/dev/null || printf 'C /etc\nA /work\nC /opt\nA /opt/llm-box\nA /run/llm-box\nC /tmp\nA /tmp/tmux-0\n' ;;
  commit*) [ ! -e {d}/commit-fails ] || {{ echo 'Error: copying layers: no space left on device' >&2; exit 125; }}
        n=$(( $(cat {d}/commits 2>/dev/null || echo 0) + 1 )); echo $n > {d}/commits; echo "own$n" > {d}/image ;;
  rmi*) case "$2" in *llm-box-project:demo) rm -f {d}/image ;; *llm-box-project:*) rm -f {d}/image-$2 ;; esac ;;
  tag*) mkdir -p {d}/image-localhost; cp {d}/image {d}/image-$3 ;;
  rm*) rm -f {d}/label {d}/running {d}/refused {d}/runargs {d}/base-label {d}/system-label {d}/from
        [ ! -e {d}/complains ] || {{ echo 'cleaning up container: image not known' >&2; exit 125; }} ;;
  stop*) [ ! -e {d}/stop-fails ] || {{ echo 'cannot stop' >&2; exit 125; }}; rm -f {d}/running
        [ ! -e {d}/complains ] || {{ echo 'image not known' >&2; exit 125; }} ;;
  run*) case "$*" in *--memory*) [ ! -e {d}/refuse ] || {{ echo 'crun: no memory controller' >&2; exit 126; }} ;; esac
        case "$*" in *limits-refused=yes*) touch {d}/refused ;; esac
        echo made > {d}/label
        for a; do case "$a" in
          llm-box.limits=*) echo "${{a#*=}}" > {d}/label ;;
          llm-box.base=*) echo "${{a#*=}}" > {d}/base-label ;;
          llm-box.system=*) echo "${{a#*=}}" > {d}/system-label ;;
          localhost/llm-box-project:*) cat {d}/image > {d}/from; cat {d}/image-system > {d}/system-label 2>/dev/null || echo base1 > {d}/system-label ;;
        esac; done
        echo "$*" > {d}/runargs; touch {d}/running ;;
  start*) touch {d}/running ;;
esac
"#
            ),
        );
        fake
    }

    fn fake_podman(t: &tempfile::TempDir, podman: &mut Podman) -> PathBuf {
        podman.program = fake_podman_script(t.path()).display().to_string();
        t.path().join("log")
    }

    /// The calls that change something: the first word of each, with the limits of a `run`
    /// and the project's image where it is named.
    pub fn changes(log: &std::path::Path) -> Vec<String> {
        let changing = ["run ", "rm ", "start ", "commit ", "rmi ", "tag "];
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|l| changing.iter().any(|p| l.starts_with(p)))
            .map(|l| {
                let words: Vec<&str> = l.split(' ').collect();
                let mut out = vec![words[0]];
                for w in &words[1..] {
                    let short = w.strip_prefix("localhost/").unwrap_or(w);
                    let told = match words[0] {
                        "run" => {
                            ["--memory", "--cpus", "--pids-limit"].contains(w)
                                || (w.starts_with(LIMITS_LABEL) && !w.ends_with("refused=no"))
                                || w.starts_with(IMAGE_REPOSITORY)
                        }
                        "commit" | "rmi" | "tag" => *w != "-q" && *w != "llmbox-demo",
                        _ => false,
                    };
                    if told {
                        out.push(short);
                    }
                }
                out.join(" ")
            })
            .collect()
    }

    /// The box's image, for a project without an image of its own.
    fn base() -> Source {
        Source {
            image: "llm-box-agent".into(),
            base: "base1".into(),
            own: false,
        }
    }

    const ALL: &str = r#"["cpuset","cpu","io","memory","pids"]"#;
    const LABEL: &str = "memory=4096m,cpus=8,pids=512";

    #[test]
    fn container_gets_its_limits_and_a_label_that_tells_them() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings::default(),
                &limits(),
                true,
                &base(),
            )
            .unwrap();
        assert_eq!(after(&args, "--memory"), vec!["4096m"]);
        assert_eq!(after(&args, "--memory-swap"), vec!["4096m"]);
        assert_eq!(after(&args, "--cpus"), vec!["8"]);
        assert_eq!(after(&args, "--pids-limit"), vec!["512"]);
        assert_eq!(
            after(&args, "--label"),
            vec![
                "llm-box=agent",
                "llm-box.limits=memory=4096m,cpus=8,pids=512",
                "llm-box.base=base1",
                "llm-box.system=base1",
                "llm-box.limits-refused=no"
            ]
        );
        let image = args.iter().position(|a| a == "llm-box-agent").unwrap();
        let cpus = args.iter().position(|a| a == "--cpus").unwrap();
        assert!(cpus < image, "options come before the image");

        // The cpu controller is not delegated: no --cpus, and the label says so.
        let no_cpu = Limits {
            cpus: None,
            ..limits()
        };
        let args = podman
            .run_args(&store, "demo", &Settings::default(), &no_cpu, true, &base())
            .unwrap();
        assert!(after(&args, "--cpus").is_empty());
        assert_eq!(after(&args, "--memory"), vec!["4096m"]);
        assert_eq!(
            after(&args, "--label")[1],
            "llm-box.limits=memory=4096m,pids=512"
        );

        // The second try after Podman refused the limits: none, the label stays.
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings::default(),
                &limits(),
                false,
                &base(),
            )
            .unwrap();
        assert!(!args.iter().any(|a| {
            ["--memory", "--memory-swap", "--cpus", "--pids-limit"].contains(&a.as_str())
        }));
        assert_eq!(
            after(&args, "--label")[1..],
            [
                "llm-box.limits=memory=4096m,cpus=8,pids=512",
                "llm-box.base=base1",
                "llm-box.system=base1",
                "llm-box.limits-refused=yes"
            ],
            "and the last says that it runs without them"
        );
    }

    #[tokio::test]
    async fn a_new_container_is_created_with_the_machine_s_limits() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [format!(
                "run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit"
            )]
        );
        assert_eq!(rt.remade_note("demo"), None, "nothing was lost");
        // Running: left alone.
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log).len(), 1);
    }

    #[tokio::test]
    async fn a_container_from_before_the_limits_is_made_anew_once() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), "\n").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "rm".to_string(),
                format!("run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit")
            ]
        );
        let note = rt.remade_note("demo").unwrap();
        assert!(
            note.contains("now with limits (4 GB of memory, 8 cores, 512 processes)")
                && note.contains("What was installed in it is kept"),
            "{note}"
        );
        assert_eq!(rt.remade_note("demo"), None, "said once");

        // Stopped, with the limits it should have: started as it is.
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[2..], ["start"]);
        assert_eq!(rt.remade_note("demo"), None);
    }

    #[tokio::test]
    async fn a_project_s_own_limits_make_its_container_anew() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        let own = Limits {
            memory_mb: Some(1024),
            ..Default::default()
        };
        store
            .save_settings(
                "demo",
                Settings {
                    limits: own,
                    ..Default::default()
                },
            )
            .unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "rm".to_string(),
                format!(
                    "run {LIMITS_LABEL}=memory=1024m,cpus=8,pids=512 --memory --cpus --pids-limit"
                )
            ]
        );
        assert!(
            rt.remade_note("demo")
                .unwrap()
                .contains("with new limits (1 GB of memory")
        );
    }

    #[tokio::test]
    async fn without_the_cpu_controller_the_container_starts_without_a_core_limit() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), r#"["memory","pids"]"#).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [format!(
                "run {LIMITS_LABEL}=memory=4096m,pids=512 --memory --pids-limit"
            )]
        );
        // The user's own systemd says what it was handed: that counts, not what Podman says.
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let dir = t.path().join(format!(
            "cgroup/user.slice/user-{uid}.slice/user@{uid}.service"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.controllers"), "cpu pids\n").unwrap();
        std::fs::remove_file(t.path().join("label")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log)[1],
            format!("run {LIMITS_LABEL}=cpus=8,pids=512 --cpus --pids-limit")
        );
        std::fs::remove_dir_all(t.path().join("cgroup")).unwrap();
        // No controller at all (Podman prints null for an empty list): no limit, it still starts.
        std::fs::remove_file(t.path().join("label")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        std::fs::write(t.path().join("controllers"), "null\n").unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[2], format!("run {LIMITS_LABEL}="));
    }

    #[tokio::test]
    async fn refused_limits_do_not_keep_a_project_from_starting() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("refuse"), "").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                format!("run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit"),
                "rm".to_string(),
                format!("run {LIMITS_LABEL}={LABEL} {REFUSED_LABEL}=yes"),
            ],
            "tried with the limits, then without; the label keeps the next start from trying again"
        );
        assert_eq!(
            rt.state("demo").await,
            (true, true),
            "running, and known to run without its limits"
        );
        // What could be enforced is still all three: only this container has none.
        assert_eq!(rt.enforceable(&Settings::default()).await, Some(limits()));
    }

    #[tokio::test]
    async fn what_is_in_force_follows_the_controllers() {
        let (t, store, mut podman) = setup();
        fake_podman(&t, &mut podman);
        let rt = Runtime::Podman(podman);
        assert_eq!(rt.state("demo").await, (false, false), "no container yet");
        // Podman does not say: the next start tries all three.
        assert_eq!(rt.enforceable(&Settings::default()).await, Some(limits()));
        std::fs::write(t.path().join("controllers"), r#"["memory","pids"]"#).unwrap();
        let own = Settings {
            limits: Limits {
                memory_mb: Some(1024),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            rt.enforceable(&own).await,
            Some(Limits {
                memory_mb: Some(1024),
                cpus: None,
                pids: Some(512)
            })
        );
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(rt.state("demo").await, (true, false));
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        assert_eq!(local.enforceable(&own).await, None);
        assert_eq!(local.state("demo").await, (true, false));
    }

    #[tokio::test]
    async fn a_podman_that_does_not_answer_loses_no_container() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        // No controllers file: `podman info` fails. An old container is started as it is.
        std::fs::write(t.path().join("label"), "\n").unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log), ["start"]);
        rt.remove_outdated_containers(&store).await;
        assert_eq!(changes(&log), ["start"]);
    }

    #[tokio::test]
    async fn at_the_server_s_start_containers_with_other_limits_go_even_running() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), "\n").unwrap();
        std::fs::write(t.path().join("running"), "").unwrap();
        let rt = Runtime::Podman(podman);
        rt.remove_outdated_containers(&store).await;
        // llmbox-gone has no project and "other" is not ours: only llmbox-demo is looked at.
        assert_eq!(changes(&log), ["rm"]);
        assert!(rt.remade_note("demo").is_some());

        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        rt.remove_outdated_containers(&store).await;
        assert_eq!(changes(&log), ["rm"], "the right limits: kept");

        let local = Runtime::Local {
            router: "http://r".into(),
        };
        local.remove_outdated_containers(&store).await;
        assert_eq!(local.limits(&Settings::default()), None);
        assert_eq!(local.remade_note("demo"), None);
        assert_eq!(rt.limits(&Settings::default()).unwrap().memory_mb, 4096);
    }

    /// A container of `demo` as this version makes them, stopped, with the limits `LABEL`.
    fn existing(t: &tempfile::TempDir) {
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::write(t.path().join("base-label"), "base1\n").unwrap();
        std::fs::write(t.path().join("system-label"), "base1\n").unwrap();
    }

    /// Something was installed in the container.
    fn install(t: &tempfile::TempDir) {
        let diff = "C /etc\nA /work\nC /usr\nC /usr/bin\nA /usr/bin/gcc\nA /tmp/x\n";
        std::fs::write(t.path().join("diff"), diff).unwrap();
    }

    fn own_limits(store: &Store) {
        let limits = Limits {
            memory_mb: Some(1024),
            ..Default::default()
        };
        let settings = Settings {
            limits,
            ..Default::default()
        };
        store.save_settings("demo", settings).unwrap();
    }

    const RUN_1024: &str =
        "run llm-box.limits=memory=1024m,cpus=8,pids=512 --memory --cpus --pids-limit";

    #[test]
    fn what_counts_as_installed() {
        for line in [
            "A /usr/bin/gcc",
            "C /etc/apt/sources.list",
            "D /usr/bin/less",
            "A /root/.gitconfig",
            "A /opt/tool",
            "C /var/lib/dpkg/status",
        ] {
            assert!(is_own_change(line), "{line}");
        }
        for line in [
            "C /etc",
            "A /work",
            "C /opt",
            "A /opt/llm-box",
            "A /run/llm-box",
            "C /tmp",
            "A /tmp/node-compile-cache/v24/0e7b1bf0",
            "A /var/tmp/x",
            "C /var",
            "C /root",
            "A /root/.bash_history",
            "A /root/.pi",
            "A /root/.cache/pip/http",
            "A /root/.npm/_logs/a.log",
            "",
        ] {
            assert!(!is_own_change(line), "{line}");
        }
    }

    #[tokio::test]
    async fn what_was_installed_is_saved_before_the_container_is_made_anew() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        install(&t);
        own_limits(&store);
        let rt = Runtime::Podman(podman);
        // Other limits: saved as the project's image, and the new container is made from it,
        // with the Pi of the box's image and without a word about where its system started
        // (its image says it).
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "commit llm-box-project:demo".to_string(),
                "rm".to_string(),
                format!("{RUN_1024} llm-box-project:demo")
            ]
        );
        let text = std::fs::read_to_string(&log).unwrap();
        let at = |what: &str| text.find(what).unwrap_or_else(|| panic!("{what}: {text}"));
        assert!(
            at("stop -t 3 llmbox-demo") < at("commit "),
            "saved while nothing runs in it"
        );
        let run = std::fs::read_to_string(t.path().join("runargs")).unwrap();
        assert!(
            run.contains("--mount type=image,source=base1,destination=/opt/llm-box"),
            "{run}"
        );
        assert!(
            run.contains("--label llm-box.base=base1") && !run.contains("llm-box.system="),
            "{run}"
        );
        assert!(
            rt.remade_note("demo")
                .unwrap()
                .contains("What was installed in it is kept")
        );

        // Asked for by the person, with more installed since: saved again, and the image of
        // the save before goes once the container that used it is gone.
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(
            changes(&log)[3..],
            ["commit llm-box-project:demo", "rm", "rmi own1"]
        );
        assert!(!t.path().join("label").exists());
        // No container: nothing to save, nothing fails.
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(changes(&log).len(), 6);
        // The next start is from the project's image.
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log)[6..],
            [format!("{RUN_1024} llm-box-project:demo")]
        );
    }

    #[tokio::test]
    async fn a_container_nothing_was_installed_in_leaves_no_image() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        let rt = Runtime::Podman(podman);
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(changes(&log), ["rm"]);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(
            changes(&log)[1..],
            [format!(
                "run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit"
            )]
        );
        let run = std::fs::read_to_string(t.path().join("runargs")).unwrap();
        assert!(
            run.contains("--label llm-box.system=base1") && run.contains(" llm-box-agent socat"),
            "{run}"
        );
    }

    #[tokio::test]
    async fn a_system_that_cannot_be_saved_keeps_its_container() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        install(&t);
        std::fs::write(t.path().join("commit-fails"), "").unwrap();
        let rt = Runtime::Podman(podman);
        let e = rt.recreate_on_next_start("demo").await.unwrap_err();
        assert!(
            e.to_string()
                .starts_with("What is installed in this project could not be saved (podman commit failed: Error: copying layers: no space left on device), so nothing was changed."),
            "{e}"
        );
        let tried = ["commit llm-box-project:demo"];
        assert_eq!(changes(&log), tried);
        assert!(t.path().join("label").exists(), "the container is there");
        // Other limits, or a new image of the box: it is started as it is.
        own_limits(&store);
        std::fs::write(t.path().join("base"), "base2\n").unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        rt.remove_outdated_containers(&store).await;
        assert_eq!(changes(&log), [tried[0], tried[0], "start", tried[0]]);
        assert_eq!(rt.remade_note("demo"), None);
        // Neither when Podman cannot stop it or tell what changed in it.
        std::fs::remove_file(t.path().join("commit-fails")).unwrap();
        std::fs::write(t.path().join("stop-fails"), "").unwrap();
        std::fs::write(t.path().join("running"), "").unwrap();
        let e = rt.recreate_on_next_start("demo").await.unwrap_err();
        assert!(e.to_string().contains("podman stop failed"), "{e}");
        assert_eq!(changes(&log).len(), 4);
        // Reset is what the person chose to lose: it goes all the same.
        rt.reset_system("demo").await.unwrap();
        assert_eq!(changes(&log)[4..], ["rm"]);
    }

    #[tokio::test]
    async fn a_container_whose_mounted_image_is_gone_is_still_saved_and_removed() {
        let (t, _store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        install(&t);
        std::fs::write(t.path().join("running"), "").unwrap();
        std::fs::write(t.path().join("complains"), "").unwrap();
        let rt = Runtime::Podman(podman);
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(changes(&log), ["commit llm-box-project:demo", "rm"]);
        assert!(!t.path().join("label").exists());
    }

    #[tokio::test]
    async fn a_new_image_of_the_box_makes_the_containers_anew_with_their_systems() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        std::fs::write(t.path().join("base"), "base2\n").unwrap();
        let rt = Runtime::Podman(podman);
        // Nothing installed: simply a container of the new image.
        rt.ensure_running(&store, "demo").await.unwrap();
        let run = format!("run {LIMITS_LABEL}={LABEL} --memory --cpus --pids-limit");
        assert_eq!(changes(&log), ["rm".to_string(), run.clone()]);
        assert_eq!(rt.remade_note("demo"), None, "nothing to tell");
        let args = std::fs::read_to_string(t.path().join("runargs")).unwrap();
        assert!(
            args.contains("source=base2,") && args.contains("llm-box.system=base2"),
            "{args}"
        );
        rt.remove_outdated_containers(&store).await;
        assert_eq!(changes(&log).len(), 2, "made with this image: kept");

        // Something installed, and the box gets another image while it runs: at the
        // server's start its system is saved, and the next container has it with the new Pi.
        install(&t);
        std::fs::write(t.path().join("base"), "base3\n").unwrap();
        rt.remove_outdated_containers(&store).await;
        assert_eq!(changes(&log)[2..], ["commit llm-box-project:demo", "rm"]);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[4..], [format!("{run} llm-box-project:demo")]);
        let args = std::fs::read_to_string(t.path().join("runargs")).unwrap();
        assert!(args.contains("source=base3,"), "{args}");
        assert!(args.contains("llm-box.base=base3"), "{args}");
        assert_eq!(rt.remade_note("demo"), None);
    }

    #[tokio::test]
    async fn a_container_from_before_this_version_is_saved_with_where_it_started() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        // No label tells its image: it is not of now. It was created from `old0`.
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::write(t.path().join("base-label"), "\n").unwrap();
        std::fs::write(t.path().join("from"), "old0\n").unwrap();
        std::fs::write(t.path().join("running"), "").unwrap();
        install(&t);
        let rt = Runtime::Podman(podman);
        rt.remove_outdated_containers(&store).await;
        assert_eq!(
            changes(&log),
            [
                "commit --change LABEL llm-box.system=old0 llm-box-project:demo",
                "rm"
            ]
        );
    }

    #[tokio::test]
    async fn an_image_of_many_layers_is_saved_as_one() {
        let (t, _store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        install(&t);
        std::fs::write(t.path().join("layers"), "49\n").unwrap();
        let rt = Runtime::Podman(podman);
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(changes(&log), ["commit llm-box-project:demo", "rm"]);
        existing(&t);
        std::fs::write(t.path().join("layers"), "50\n").unwrap();
        rt.recreate_on_next_start("demo").await.unwrap();
        assert_eq!(
            changes(&log)[2..],
            ["commit --squash llm-box-project:demo", "rm", "rmi own1"]
        );
    }

    #[tokio::test]
    async fn reset_removes_the_container_and_the_image_and_a_rename_takes_the_image_along() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        existing(&t);
        install(&t);
        let rt = Runtime::Podman(podman);
        // Renamed: saved, then its image gets the new name before the project does, and
        // loses the old one after.
        rt.recreate_on_next_start("demo").await.unwrap();
        rt.copy_system("demo", "next").await.unwrap();
        rt.reset_system("demo").await.unwrap();
        assert_eq!(
            changes(&log),
            [
                "commit llm-box-project:demo",
                "rm",
                "tag llm-box-project:demo llm-box-project:next",
                "rmi llm-box-project:demo"
            ]
        );
        // A project without an image: nothing to take along; what an earlier project of the
        // new name left is removed.
        rt.copy_system("demo", "next").await.unwrap();
        assert_eq!(changes(&log)[4..], ["rmi llm-box-project:next"]);
        rt.copy_system("demo", "next").await.unwrap();
        assert_eq!(changes(&log).len(), 5);

        // Reset: the container goes unsaved, with the project's image.
        rt.ensure_running(&store, "demo").await.unwrap();
        rt.recreate_on_next_start("demo").await.unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        let before = changes(&log).len();
        rt.reset_system("demo").await.unwrap();
        assert_eq!(changes(&log)[before..], ["rm", "rmi llm-box-project:demo"]);
        rt.ensure_running(&store, "demo").await.unwrap();
        let run = std::fs::read_to_string(t.path().join("runargs")).unwrap();
        assert!(run.contains(" llm-box-agent socat"), "{run}");
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        local.reset_system("demo").await.unwrap();
        local.copy_system("demo", "next").await.unwrap();
        assert_eq!(local.system("demo").await, System::default());
    }

    #[tokio::test]
    async fn the_size_of_a_project_s_system() {
        let (t, _store, mut podman) = setup();
        fake_podman(&t, &mut podman);
        let rt = Runtime::Podman(podman);
        // No container yet, then one in which nothing was installed: the box's system.
        assert_eq!(rt.system("demo").await, System::default());
        existing(&t);
        assert_eq!(rt.system("demo").await, System::default());
        // Something installed: what the container holds.
        install(&t);
        let own = |bytes, older| System {
            own: true,
            bytes,
            older,
        };
        assert_eq!(rt.system("demo").await, own(3000, false));
        // Saved (700, of which 600 are the box's image), and more installed since.
        std::fs::write(t.path().join("image"), "own1\n").unwrap();
        assert_eq!(rt.system("demo").await, own(3100, false));
        std::fs::remove_file(t.path().join("diff")).unwrap();
        assert_eq!(rt.system("demo").await, own(100, false));
        std::fs::remove_file(t.path().join("label")).unwrap();
        assert_eq!(
            rt.system("demo").await,
            own(100, false),
            "without container"
        );
        // The box got another image since: older, and it still shares the earlier one's layers.
        std::fs::write(t.path().join("base"), "base2\n").unwrap();
        assert_eq!(rt.system("demo").await, own(100, true));
        // The image it started from is gone from the box: all of it is the project's.
        std::fs::write(t.path().join("image-system"), "gone0\n").unwrap();
        assert_eq!(rt.system("demo").await, own(700, true));
        // A container from before the labels, of an earlier image, with something installed.
        std::fs::remove_file(t.path().join("image")).unwrap();
        std::fs::write(t.path().join("label"), "\n").unwrap();
        std::fs::write(t.path().join("from"), "old0\n").unwrap();
        install(&t);
        assert_eq!(rt.system("demo").await, own(3000, true));
    }

    #[test]
    fn pi_is_the_one_of_the_box_s_image() {
        let (_t, _store, podman) = setup();
        let pi = ["pi".to_string()];
        let argv = Runtime::Podman(podman.clone()).pi_command(&pi);
        assert_eq!(argv[..2], ["sh", "-c"]);
        assert!(
            argv[2].starts_with("b=/opt/llm-box/usr/local/bin; ")
                && argv[2].ends_with("exec pi \"$@\""),
            "{}",
            argv[2]
        );
        assert_eq!(argv[3..], ["pi"]);
        // Another command was asked for: run as it is. And without containers.
        let other = ["sh".to_string(), "/x/pi.sh".to_string()];
        assert_eq!(Runtime::Podman(podman).pi_command(&other), other);
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        assert_eq!(local.pi_command(&pi), pi);
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|w| w[0] == flag)
            .map(|w| w[1].as_str())
            .collect()
    }

    #[test]
    fn container_without_internet_has_no_network() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings::default(),
                &limits(),
                true,
                &base(),
            )
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["none"]);
        assert_eq!(after(&args, "--name"), vec!["llmbox-demo"]);
        let mounts = after(&args, "-v");
        assert!(mounts[0].ends_with("/p/demo:/work:Z"), "{mounts:?}");
        assert!(mounts[1].ends_with("/s/projects/demo/pi-agent:/root/.pi/agent:Z"));
        assert!(mounts[2].ends_with("/run:/run/llm-box:ro"));
        // Nothing else of the machine: the agent cannot see /etc/llm-box (the permissions).
        assert_eq!(mounts.len(), 3, "{mounts:?}");
        assert!(!args.iter().any(|a| a.contains("/etc")), "{args:?}");
        assert!(
            args.iter()
                .any(|a| a == "UNIX-CONNECT:/run/llm-box/router.sock")
        );
        assert!(!args.iter().any(|a| a == "--privileged"));
    }

    #[test]
    fn the_chat_space_s_container_never_has_a_network() {
        let (_t, store, podman) = setup();
        let open = Settings {
            internet: true,
            limits: Limits::default(),
            addresses: vec!["192.168.1.40:631".into()],
            ..Default::default()
        };
        for settings in [store.settings(CHAT), open] {
            let args = podman
                .run_args(&store, CHAT, &settings, &limits(), true, &base())
                .unwrap();
            assert_eq!(after(&args, "--network"), vec!["none"]);
            assert_eq!(after(&args, "--name"), vec!["llmbox-_chat"]);
            assert_eq!(after(&args, "--hostname"), vec!["chat"]);
            let mounts = after(&args, "-v");
            // Its own empty folder and its conversations, under the server's state: no project.
            assert!(
                mounts[0].ends_with("/s/projects/_chat/work:/work:Z"),
                "{mounts:?}"
            );
            assert!(mounts[1].ends_with("/s/projects/_chat/pi-agent:/root/.pi/agent:Z"));
            assert_eq!(mounts.len(), 3, "{mounts:?}");
        }
        // Small limits of its own, not the machine's share for a project.
        let own = podman.machine.resolve(&store.settings(CHAT).limits);
        assert_eq!((own.memory_mb, own.cpus, own.pids), (2048, 2, 256));
    }

    #[test]
    fn container_with_internet_uses_pasta() {
        let (_t, store, podman) = setup();
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings {
                    internet: true,
                    ..Default::default()
                },
                &limits(),
                true,
                &base(),
            )
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["pasta"]);
        // Without Internet but with a local address to reach: a network too, which the rules
        // loaded after the start close to everything else.
        let args = podman
            .run_args(
                &store,
                "demo",
                &Settings {
                    addresses: vec!["192.168.1.40:631".into()],
                    ..Default::default()
                },
                &limits(),
                true,
                &base(),
            )
            .unwrap();
        assert_eq!(after(&args, "--network"), vec!["pasta"]);
        assert!(
            !args
                .iter()
                .any(|a| a.contains("NET_ADMIN") || a == "--privileged" || a == "--cap-add"),
            "root in the container must not be able to change its rules"
        );
    }

    /// A stand-in `nsenter`: writes its arguments and what it is fed in `rules`, and fails
    /// when the file `nft-fails` exists.
    fn fake_nsenter(t: &tempfile::TempDir, podman: &mut Podman) -> PathBuf {
        let d = t.path().display();
        let fake = t.path().join("nsenter.sh");
        write_script(
            &fake,
            format!(
                "#!/bin/sh\n{{ echo \"nsenter $*\"; cat; }} >> {d}/rules\n[ ! -e {d}/nft-fails ] || {{ echo 'Operation not permitted' >&2; exit 1; }}\n"
            ),
        );
        podman.nsenter = fake.display().to_string();
        t.path().join("rules")
    }

    fn with_addresses(store: &Store, internet: bool, list: &[&str]) {
        let settings = Settings {
            internet,
            addresses: list.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        store.save_settings("demo", settings).unwrap();
    }

    #[tokio::test]
    async fn a_container_without_network_gets_no_rules() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        assert!(!rules.exists());
        assert_eq!(changes(&log).len(), 1);
    }

    #[tokio::test]
    async fn the_rules_are_loaded_at_each_start_and_in_a_running_container() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        with_addresses(&store, true, &["192.168.1.40:631"]);
        let rt = Runtime::Podman(podman);
        // Created: the rules follow the run, in the container's network namespace.
        rt.ensure_running(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(
            text.starts_with("nsenter -U -n -t 4242 nft -f -\ntable inet llm_box_project\n"),
            "{text}"
        );
        assert!(text.contains("elements = { 192.168.1.40 . 631 }"), "{text}");
        assert!(text.contains("169.254.0.0/16"), "{text}");
        let loads = || {
            std::fs::read_to_string(&rules)
                .unwrap()
                .matches("nsenter ")
                .count()
        };
        // Running already (started before the server, or by hand): loaded again all the same.
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(loads(), 2);
        // Stopped and started: its rules went with the stop.
        std::fs::write(t.path().join("label"), format!("{LABEL}\n")).unwrap();
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.ensure_running(&store, "demo").await.unwrap();
        assert_eq!(changes(&log)[1..], ["start"]);
        assert_eq!(loads(), 3);
        // The server starts while it runs.
        rt.secure_running_containers(&store).await;
        assert_eq!(loads(), 4);
        // Its addresses change: loaded again without a restart.
        with_addresses(&store, true, &["10.1.2.3:22"]);
        rt.reload_rules(&store, "demo").await.unwrap();
        assert_eq!(loads(), 5);
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(text.ends_with("}\n") && text.contains("elements = { 10.1.2.3 . 22 }"));
        assert_eq!(changes(&log).len(), 2, "nothing restarted");
        // The box no longer lets projects reach local addresses: the rules hold none.
        std::fs::write(t.path().join("permissions"), "addresses = off\n").unwrap();
        std::fs::remove_file(&rules).unwrap();
        rt.reload_rules(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(!text.contains("elements"), "{text}");
        // Not running: nothing to reload.
        std::fs::remove_file(t.path().join("running")).unwrap();
        rt.reload_rules(&store, "demo").await.unwrap();
        assert_eq!(loads(), 1);
    }

    #[tokio::test]
    async fn without_internet_the_rules_refuse_all_but_the_addresses() {
        let (t, store, mut podman) = setup();
        fake_podman(&t, &mut podman);
        let rules = fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        with_addresses(&store, false, &["192.168.1.40:631"]);
        let rt = Runtime::Podman(podman);
        rt.ensure_running(&store, "demo").await.unwrap();
        let text = std::fs::read_to_string(&rules).unwrap();
        assert!(
            text.contains("@allowed accept\n    reject with icmpx admin-prohibited\n  }"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_container_whose_rules_do_not_load_is_stopped() {
        let (t, store, mut podman) = setup();
        let log = fake_podman(&t, &mut podman);
        fake_nsenter(&t, &mut podman);
        std::fs::write(t.path().join("controllers"), ALL).unwrap();
        std::fs::write(t.path().join("nft-fails"), "").unwrap();
        with_addresses(&store, true, &[]);
        let rt = Runtime::Podman(podman.clone());
        let e = rt.ensure_running(&store, "demo").await.unwrap_err();
        assert!(
            e.to_string().contains("its container was stopped")
                && e.to_string().contains("Operation not permitted"),
            "{e}"
        );
        assert_eq!(changes(&log).len(), 1);
        assert!(!rt.is_running("demo").await);
        assert!(
            std::fs::read_to_string(&log)
                .unwrap()
                .contains("stop -t 3 llmbox-demo")
        );
        // The same when the program is not there at all.
        std::fs::remove_file(t.path().join("nft-fails")).unwrap();
        podman.nsenter = t.path().join("none").display().to_string();
        let rt = Runtime::Podman(podman);
        assert!(rt.ensure_running(&store, "demo").await.is_err());
        assert!(!rt.is_running("demo").await);
        // And when what is saved is not an address the rules can hold.
        with_addresses(&store, true, &["10.0.0.1:22 }; flush ruleset"]);
        assert!(rt.ensure_running(&store, "demo").await.is_err());
        assert!(!rt.is_running("demo").await);
    }

    #[test]
    fn unknown_project_has_no_container() {
        let (_t, store, podman) = setup();
        assert!(
            podman
                .run_args(
                    &store,
                    "other",
                    &Settings::default(),
                    &limits(),
                    true,
                    &base()
                )
                .is_err()
        );
    }

    #[test]
    fn exec_goes_through_podman_with_a_terminal_when_asked() {
        let (_t, store, podman) = setup();
        let rt = Runtime::Podman(podman);
        let argv = vec!["bash".to_string()];
        let spec = rt
            .exec(
                &store,
                "demo",
                &argv,
                &[("TERM".into(), "xterm".into())],
                true,
            )
            .unwrap();
        assert_eq!(spec.program, "podman");
        assert_eq!(
            spec.args,
            [
                "exec",
                "-i",
                "-t",
                "-e",
                "TERM=xterm",
                "-w",
                "/work",
                "llmbox-demo",
                "bash"
            ]
        );
        let local = Runtime::Local {
            router: "http://r".into(),
        };
        let spec = local.exec(&store, "demo", &argv, &[], false).unwrap();
        assert_eq!(spec.program, "bash");
        assert!(spec.cwd.unwrap().ends_with("p/demo"));
    }

    #[tokio::test]
    async fn folders_are_removed_through_podman_unshare() {
        let (t, store, mut podman) = setup();
        let log = t.path().join("log");
        let fake = t.path().join("podman.sh");
        write_script(
            &fake,
            format!("#!/bin/sh\necho \"$*\" >> {}\n", log.display()),
        );
        podman.program = fake.display().to_string();
        let dir = store.project_dir("demo").unwrap();
        Runtime::Podman(podman.clone())
            .remove_tree(&dir)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().trim(),
            format!("unshare rm -rf -- {}", dir.display())
        );
        Runtime::Podman(podman)
            .remove_tree(&t.path().join("gone"))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap().lines().count(),
            1,
            "nothing to remove: podman not called"
        );
    }
}
