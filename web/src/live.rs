// SPDX-License-Identifier: GPL-3.0-or-later
//! What is in use right now, for the page's side panel: the memory and the processor of a
//! project's container, the memory of the box, and the graphics card.
//!
//! The container's numbers are the kernel's own, read from its cgroup (a few small files, no
//! Podman): Podman is asked only where that cgroup is, once, and again when it is gone. The
//! NVIDIA card is asked through `nvidia-smi`, never twice at once, its answer kept a few
//! seconds, and a machine without one is left alone for a good while. A Radeon's numbers are
//! files of the kernel's driver.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{App, runtime::Runtime};

/// How long "stopped" (or "running, but its cgroup cannot be read") is believed before
/// Podman is asked again: several pages looking at it cost one question, and a project that
/// starts shows its numbers at the page's next question.
const RECHECK: Duration = Duration::from_secs(2);
/// The processor's use is the time used between two readings: not over less than this (two
/// pages asking one after the other), nor over more (a page that was hidden for an hour).
const SHORTEST_SAMPLE: Duration = Duration::from_secs(1);
const LONGEST_SAMPLE: Duration = Duration::from_secs(30);
const CARD_KEPT: Duration = Duration::from_secs(3);
const CARD_TIMEOUT: Duration = Duration::from_secs(4);
/// After `nvidia-smi` failed: when it never answered (no card, no driver), and when it had.
const CARD_ABSENT: Duration = Duration::from_secs(600);
const CARD_RETRY: Duration = Duration::from_secs(30);
const NVIDIA_QUERY: [&str; 2] = [
    "--query-gpu=memory.used,memory.total,utilization.gpu",
    "--format=csv,noheader,nounits",
];
const MIB: u64 = 1024 * 1024;
/// Less memory of its own than this is the graphics chip of a processor, not a card.
const SMALLEST_RADEON: u64 = 3 * 1024;

/// The memory of the box, in MiB: used is what programs hold, the kernel's file cache left out
/// (`MemTotal` less `MemAvailable` of /proc/meminfo).
#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
pub struct BoxMemory {
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
}

pub fn box_memory(meminfo: &str) -> Option<BoxMemory> {
    let kb = |key: &str| -> Option<u64> {
        let rest = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
        rest.trim().strip_suffix("kB")?.trim().parse().ok()
    };
    let (total, available) = (kb("MemTotal:")?, kb("MemAvailable:")?);
    Some(BoxMemory {
        memory_used_mb: total.saturating_sub(available) / 1024,
        memory_total_mb: total / 1024,
    })
}

/// The value of `key` in a cgroup file of `key value` lines (memory.stat, cpu.stat).
fn stat_value(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == key).then(|| v.trim().parse().ok())?
    })
}

/// The memory a cgroup holds, in bytes: `memory.current` less the file cache that is not in
/// use (`inactive_file` of `memory.stat`), which the kernel drops when memory is needed. The
/// same count as `docker stats`.
pub fn cgroup_memory(current: &str, stat: &str) -> Option<u64> {
    let current: u64 = current.trim().parse().ok()?;
    Some(current.saturating_sub(stat_value(stat, "inactive_file").unwrap_or(0)))
}

/// The processor time a cgroup has used since it was made, in microseconds (`cpu.stat`).
pub fn cpu_used_usec(stat: &str) -> Option<u64> {
    stat_value(stat, "usage_usec")
}

/// `memory.max` in bytes; None for `max` (no limit).
pub fn memory_max(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// `cpu.max` (`quota period`, or `max period`) in cores; None without a limit.
pub fn cpu_max(text: &str) -> Option<f64> {
    let mut words = text.split_whitespace();
    let quota: f64 = words.next()?.parse().ok()?;
    let period: f64 = words.next()?.parse().ok()?;
    (period > 0.0).then(|| quota / period)
}

/// Cores in use between two readings of `usage_usec`.
pub fn cores_used(before_usec: u64, now_usec: u64, between: Duration) -> Option<f64> {
    let micros = between.as_micros() as f64;
    (now_usec >= before_usec && micros > 0.0).then(|| (now_usec - before_usec) as f64 / micros)
}

/// One graphics card as its driver tells it; a value it does not know ("[N/A]") is None.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Card {
    pub memory_used_mb: Option<u64>,
    pub memory_total_mb: Option<u64>,
    pub load_percent: Option<u32>,
}

/// The answer to `nvidia-smi --query-gpu=memory.used,memory.total,utilization.gpu
/// --format=csv,noheader,nounits`: one line a card, MiB, MiB, percent. Lines that hold no
/// number at all (an error message) are no card.
pub fn cards(csv: &str) -> Vec<Card> {
    csv.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(',').map(str::trim).collect();
            if f.len() != 3 {
                return None;
            }
            let card = Card {
                memory_used_mb: f[0].parse().ok(),
                memory_total_mb: f[1].parse().ok(),
                load_percent: f[2].parse().ok().filter(|p| *p <= 100),
            };
            let known = card.memory_used_mb.is_some()
                || card.memory_total_mb.is_some()
                || card.load_percent.is_some();
            known.then_some(card)
        })
        .collect()
}

/// The Radeon cards, from the files the amdgpu driver keeps for each (bytes, bytes, percent) in
/// `/sys/class/drm/cardN/device`, in the order of their numbers.
pub fn radeon_cards(drm: &Path) -> Vec<Card> {
    let mut found: Vec<(u32, Card)> = std::fs::read_dir(drm)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            // `card1` is a card, `card1-DP-4` one of its sockets.
            let number = e.file_name().to_str()?.strip_prefix("card")?.parse().ok()?;
            let value = |name: &str| -> Option<u64> {
                let text = std::fs::read_to_string(e.path().join("device").join(name)).ok()?;
                text.trim().parse().ok()
            };
            let total = value("mem_info_vram_total")? / MIB;
            let card = Card {
                memory_used_mb: value("mem_info_vram_used").map(|b| b / MIB),
                memory_total_mb: Some(total),
                load_percent: value("gpu_busy_percent")
                    .and_then(|p| u32::try_from(p).ok())
                    .filter(|p| *p <= 100),
            };
            (total >= SMALLEST_RADEON).then_some((number, card))
        })
        .collect();
    found.sort_by_key(|(number, _)| *number);
    found.into_iter().map(|(_, card)| card).collect()
}

/// A project's container now. Every number is null when it is not known: the container is
/// stopped, its cgroup cannot be read (`measured` is then false), there is no memory
/// controller, or (the processor) it was read only once so far. The
/// limits are those the kernel holds for it, null where it holds none.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct ContainerUse {
    pub running: bool,
    /// Its cgroup was read: false while it runs where the server cannot measure it.
    pub measured: bool,
    pub memory_mb: Option<u64>,
    pub memory_limit_mb: Option<u64>,
    pub cpu_cores: Option<f64>,
    pub cpu_limit_cores: Option<f64>,
}

/// What a container's cgroup says at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub memory: Option<u64>,
    pub memory_max: Option<u64>,
    pub cpu_usec: Option<u64>,
    pub cpu_max: Option<f64>,
}

/// Reads a container's cgroup; None when it is not there (the container stopped) or tells
/// nothing. Podman's runtime puts the container's processes in a `container` cgroup inside
/// the one that holds the limits, so a limit is also looked for one level up.
pub fn read_cgroup(dir: &Path) -> Option<Reading> {
    let file = |d: &Path, name: &str| std::fs::read_to_string(d.join(name)).ok();
    let memory = file(dir, "memory.current")
        .and_then(|current| cgroup_memory(&current, &file(dir, "memory.stat").unwrap_or_default()));
    let cpu_usec = file(dir, "cpu.stat").and_then(|t| cpu_used_usec(&t));
    if memory.is_none() && cpu_usec.is_none() {
        return None;
    }
    let mut levels = vec![dir];
    if let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) {
        if name == "container" {
            levels.push(parent);
        }
    }
    let memory_max = levels
        .iter()
        .filter_map(|d| memory_max(&file(d, "memory.max")?))
        .min();
    let cpu_max = levels
        .iter()
        .filter_map(|d| cpu_max(&file(d, "cpu.max")?))
        .reduce(f64::min);
    Some(Reading {
        memory,
        memory_max,
        cpu_usec,
        cpu_max,
    })
}

/// What is remembered of a project's container between two questions of the page.
#[derive(Debug)]
struct Seen {
    asked: Instant,
    running: bool,
    cgroup: Option<PathBuf>,
    /// The last reading of the processor time the use is counted from, and that use.
    cpu: Option<(u64, Instant)>,
    cores: Option<f64>,
}

#[derive(Debug, Default)]
struct CardState {
    cards: Vec<Card>,
    read: Option<Instant>,
    answered_once: bool,
    absent_until: Option<Instant>,
}

/// The server's memory of the last readings. Each lock is held while Podman or `nvidia-smi`
/// runs: neither is ever run twice at once, and who waited gets the fresh answer.
#[derive(Debug)]
pub struct Live {
    pub nvidia_smi: String,
    /// Where the kernel lists the graphics cards.
    pub drm: PathBuf,
    containers: tokio::sync::Mutex<HashMap<String, Seen>>,
    card: tokio::sync::Mutex<CardState>,
}

impl Default for Live {
    fn default() -> Self {
        Live {
            nvidia_smi: "nvidia-smi".into(),
            drm: "/sys/class/drm".into(),
            containers: Default::default(),
            card: Default::default(),
        }
    }
}

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

impl Live {
    /// The project's container; None without containers (`--runtime local`).
    pub async fn container(&self, runtime: &Runtime, project: &str) -> Option<ContainerUse> {
        let Runtime::Podman(podman) = runtime else {
            return None;
        };
        let mut seen = self.containers.lock().await;
        let now = Instant::now();
        let mut reading = seen
            .get(project)
            .and_then(|s| s.cgroup.as_deref())
            .and_then(read_cgroup);
        // A cgroup that was read and is gone: the container stopped, Podman is asked at once.
        let fresh = seen
            .get(project)
            .is_some_and(|s| s.cgroup.is_none() && now.duration_since(s.asked) < RECHECK);
        if reading.is_none() && !fresh {
            let (running, cgroup) = podman.where_it_runs(project).await;
            reading = cgroup.as_deref().filter(|_| running).and_then(read_cgroup);
            let cgroup = cgroup.filter(|_| reading.is_some());
            seen.insert(
                project.to_string(),
                Seen {
                    asked: now,
                    running,
                    cgroup,
                    cpu: None,
                    cores: None,
                },
            );
        }
        let s = seen.get_mut(project)?;
        let Some(r) = reading else {
            (s.cpu, s.cores) = (None, None);
            return Some(ContainerUse {
                running: s.running,
                ..Default::default()
            });
        };
        match (r.cpu_usec, s.cpu) {
            (Some(usec), Some((before, at)))
                if usec >= before && now.duration_since(at) <= LONGEST_SAMPLE =>
            {
                let between = now.duration_since(at);
                if between >= SHORTEST_SAMPLE {
                    s.cores = cores_used(before, usec, between);
                    s.cpu = Some((usec, now));
                }
            }
            (usec, _) => {
                s.cpu = usec.map(|u| (u, now));
                s.cores = None;
            }
        }
        Some(ContainerUse {
            running: true,
            measured: true,
            memory_mb: r.memory.map(|b| b / MIB),
            memory_limit_mb: r.memory_max.map(|b| b / MIB),
            cpu_cores: s.cores.map(round),
            cpu_limit_cores: r.cpu_max.map(round),
        })
    }

    /// The graphics cards, NVIDIA's first; none when there is none, or none that can be asked.
    pub async fn cards(&self) -> Vec<Card> {
        let mut all = self.nvidia_cards().await;
        all.extend(radeon_cards(&self.drm));
        all
    }

    async fn nvidia_cards(&self) -> Vec<Card> {
        let mut c = self.card.lock().await;
        let now = Instant::now();
        if c.absent_until.is_some_and(|until| now < until) {
            return Vec::new();
        }
        if c.read.is_some_and(|at| now.duration_since(at) < CARD_KEPT) {
            return c.cards.clone();
        }
        let found = ask_nvidia(&self.nvidia_smi).await.unwrap_or_default();
        if found.is_empty() {
            let wait = if c.answered_once {
                CARD_RETRY
            } else {
                CARD_ABSENT
            };
            c.absent_until = Some(Instant::now() + wait);
            c.read = None;
        } else {
            c.absent_until = None;
            c.read = Some(Instant::now());
            c.answered_once = true;
        }
        c.cards = found;
        c.cards.clone()
    }
}

async fn ask_nvidia(program: &str) -> Option<Vec<Card>> {
    let run = Command::new(program)
        .args(NVIDIA_QUERY)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(CARD_TIMEOUT, run).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| cards(&String::from_utf8_lossy(&out.stdout)))
}

/// The answer of `GET /api/use`, and with a project of `GET /api/projects/NAME/use`, which
/// adds `container` (null without containers).
pub async fn report(app: &App, project: Option<&str>) -> Value {
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|t| box_memory(&t));
    let mut out = json!({
        "box": {
            "memory_used_mb": memory.map(|m| m.memory_used_mb),
            "memory_total_mb": memory.map(|m| m.memory_total_mb),
            "cpus": app.machine.cpus,
        },
        "cards": app.live.cards().await,
    });
    if let Some(project) = project {
        out["container"] = json!(app.live.container(&app.runtime, project).await);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{body::Body, http::Request, http::StatusCode};
    use clap::Parser;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use super::*;
    use crate::runtime::Podman;

    const MEMINFO: &str = "MemTotal:       16303520 kB\nMemFree:          812340 kB\nMemAvailable:    9175040 kB\nBuffers:          204800 kB\nCached:          8000000 kB\n";

    #[test]
    fn the_box_s_memory_is_total_less_available() {
        assert_eq!(
            box_memory(MEMINFO),
            Some(BoxMemory {
                memory_used_mb: 6961,
                memory_total_mb: 15921
            })
        );
        assert_eq!(box_memory("MemTotal:       16303520 kB\n"), None);
        assert_eq!(box_memory(""), None);
        // More available than there is: nothing below zero.
        assert_eq!(
            box_memory("MemTotal: 1024 kB\nMemAvailable: 2048 kB\n"),
            Some(BoxMemory {
                memory_used_mb: 0,
                memory_total_mb: 1
            })
        );
    }

    const MEMORY_STAT: &str = "anon 398458880\nfile 536870912\nkernel 8388608\ninactive_anon 0\nactive_anon 398458880\ninactive_file 524288000\nactive_file 12582912\n";
    const CPU_STAT: &str = "usage_usec 81234567\nuser_usec 70000000\nsystem_usec 11234567\nnr_periods 120\nnr_throttled 3\nthrottled_usec 4500\n";

    #[test]
    fn a_container_s_memory_leaves_out_the_cache_not_in_use() {
        assert_eq!(
            cgroup_memory("943718400\n", MEMORY_STAT),
            Some(943718400 - 524288000)
        );
        assert_eq!(cgroup_memory("943718400\n", ""), Some(943718400));
        assert_eq!(cgroup_memory("100\n", "inactive_file 500\n"), Some(0));
        assert_eq!(cgroup_memory("", MEMORY_STAT), None);
        assert_eq!(cgroup_memory("max\n", MEMORY_STAT), None);
    }

    #[test]
    fn the_processor_s_use_is_the_time_used_between_two_readings() {
        assert_eq!(cpu_used_usec(CPU_STAT), Some(81234567));
        assert_eq!(cpu_used_usec("user_usec 5\n"), None);
        // 6 s of processor in 4 s: a core and a half.
        assert_eq!(
            cores_used(81234567, 87234567, Duration::from_secs(4)),
            Some(1.5)
        );
        assert_eq!(cores_used(10, 10, Duration::from_secs(4)), Some(0.0));
        // A container started anew counts from zero again.
        assert_eq!(cores_used(81234567, 12, Duration::from_secs(4)), None);
        assert_eq!(cores_used(1, 2, Duration::ZERO), None);
    }

    #[test]
    fn the_kernel_s_limits_are_read_and_max_is_none() {
        assert_eq!(memory_max("4294967296\n"), Some(4294967296));
        assert_eq!(memory_max("max\n"), None);
        assert_eq!(cpu_max("800000 100000\n"), Some(8.0));
        assert_eq!(cpu_max("150000 100000\n"), Some(1.5));
        assert_eq!(cpu_max("max 100000\n"), None);
        assert_eq!(cpu_max(""), None);
        assert_eq!(cpu_max("100000 0\n"), None);
    }

    #[test]
    fn graphics_cards_are_read_from_nvidia_smi() {
        assert_eq!(
            cards("9612, 11264, 92\n"),
            [Card {
                memory_used_mb: Some(9612),
                memory_total_mb: Some(11264),
                load_percent: Some(92)
            }]
        );
        // Two cards, one that does not tell its load.
        assert_eq!(
            cards("9612, 11264, 92\n3, 8192, [N/A]\n"),
            [
                Card {
                    memory_used_mb: Some(9612),
                    memory_total_mb: Some(11264),
                    load_percent: Some(92)
                },
                Card {
                    memory_used_mb: Some(3),
                    memory_total_mb: Some(8192),
                    load_percent: None
                }
            ]
        );
        assert_eq!(
            cards("[N/A], [N/A], 40\r\n"),
            [Card {
                memory_used_mb: None,
                memory_total_mb: None,
                load_percent: Some(40)
            }]
        );
        // No number at all, an error, nothing: no card.
        assert_eq!(cards("[N/A], [N/A], [N/A]\n"), []);
        assert_eq!(cards("No devices were found\n"), []);
        assert_eq!(
            cards(
                "NVIDIA-SMI has failed because it couldn't communicate with the NVIDIA driver. Make sure that the latest NVIDIA driver is installed and running.\n"
            ),
            []
        );
        assert_eq!(cards(""), []);
    }

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn a_cgroup_is_read_with_the_limits_of_the_level_above() {
        let t = tempfile::tempdir().unwrap();
        let scope = t.path().join("libpod-abc.scope");
        let inner = scope.join("container");
        assert_eq!(read_cgroup(&inner), None);
        write(&inner, "memory.current", "943718400\n");
        write(&inner, "memory.stat", MEMORY_STAT);
        write(&inner, "cpu.stat", CPU_STAT);
        write(&inner, "memory.max", "max\n");
        write(&inner, "cpu.max", "max 100000\n");
        let unlimited = Reading {
            memory: Some(419430400),
            memory_max: None,
            cpu_usec: Some(81234567),
            cpu_max: None,
        };
        assert_eq!(read_cgroup(&inner), Some(unlimited));
        write(&scope, "memory.max", "4294967296\n");
        write(&scope, "cpu.max", "800000 100000\n");
        let limited = Reading {
            memory_max: Some(4294967296),
            cpu_max: Some(8.0),
            ..unlimited
        };
        assert_eq!(read_cgroup(&inner), Some(limited));
        // The smaller wins when both levels hold one.
        write(&inner, "memory.max", "2147483648\n");
        assert_eq!(
            read_cgroup(&inner).unwrap().memory_max,
            Some(2147483648),
            "the container's own level"
        );
        // Without the memory controller there is no memory file: the processor is still told.
        std::fs::remove_file(inner.join("memory.current")).unwrap();
        assert_eq!(read_cgroup(&inner).unwrap().memory, None);
        assert_eq!(read_cgroup(&inner).unwrap().cpu_usec, Some(81234567));
    }

    fn script(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn lines(path: &Path) -> usize {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// A server with the project `demo`, and with a stand-in Podman when `podman`: it logs
    /// each call in `podman.log` and answers `container inspect` with the file `inspect`
    /// (fails without it). `nvidia-smi` is the script `smi`, which is not there at first.
    async fn server(podman: bool) -> (tempfile::TempDir, Arc<App>, String) {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().display().to_string();
        let args = crate::Args::parse_from([
            "llm-box-web",
            "--runtime",
            "local",
            "--projects",
            &format!("{d}/projects"),
            "--state",
            &format!("{d}/state"),
            "--permissions",
            &format!("{d}/permissions"),
        ]);
        let mut app = crate::build_app(&args).await.unwrap();
        app.store.create("demo", Default::default()).unwrap();
        app.live.nvidia_smi = format!("{d}/smi");
        app.live.drm = format!("{d}/drm").into();
        if podman {
            script(
                &t.path().join("podman.sh"),
                &format!(
                    "#!/bin/sh\necho \"$*\" >> {d}/podman.log\ncase \"$1 $2\" in \"container inspect\") cat {d}/inspect 2>/dev/null || exit 125 ;; esac\n"
                ),
            );
            app.runtime = Runtime::Podman(Podman {
                program: format!("{d}/podman.sh"),
                image: "llm-box-agent".into(),
                socket_dir: t.path().join("run"),
                machine: app.machine,
                cgroup_root: t.path().join("cgroup"),
                notes: Default::default(),
                nsenter: "nsenter".into(),
                nft: "nft".into(),
                permissions: app.permissions.clone(),
            });
        }
        let key = std::fs::read_to_string(t.path().join("state/key")).unwrap();
        (t, Arc::new(app), key.trim().to_string())
    }

    async fn ask(app: &Arc<App>, uri: &str, key: Option<&str>) -> (StatusCode, Value) {
        let mut req = Request::get(uri);
        if let Some(k) = key {
            req = req.header("authorization", format!("Bearer {k}"));
        }
        let r = crate::routes(app.clone())
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = r.status();
        let body = r.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn a_radeon_is_read_from_the_kernel_and_the_processor_s_chip_left_out() {
        let (t, app, key) = server(false).await;
        let drm = t.path().join("drm");
        let device = |card: &str, total: &str, used: &str, busy: &str| {
            let dir = drm.join(card).join("device");
            write(&dir, "mem_info_vram_total", total);
            write(&dir, "mem_info_vram_used", used);
            write(&dir, "gpu_busy_percent", busy);
        };
        device("card10", "8573157376\n", "1048576\n", "nonsense\n");
        device("card1", "17163091968\n", "16158441472\n", "97\n");
        // The chip of a processor (512 MB set aside), a socket of the card, a card of Intel.
        device("card0", "536870912\n", "1048576\n", "3\n");
        device("card1-DP-1", "17163091968\n", "0\n", "0\n");
        write(&drm.join("card2").join("device"), "vendor", "0x8086\n");
        let (_, v) = ask(&app, "/api/use", Some(&key)).await;
        assert_eq!(
            v["cards"],
            json!([
                {"memory_used_mb": 15409, "memory_total_mb": 16368, "load_percent": 97},
                {"memory_used_mb": 1, "memory_total_mb": 8176, "load_percent": null},
            ])
        );
    }

    #[tokio::test]
    async fn without_containers_and_without_a_card_the_box_alone_is_told() {
        let (t, app, key) = server(false).await;
        assert_eq!(
            ask(&app, "/api/use", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ask(&app, "/api/projects/demo/use", None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, v) = ask(&app, "/api/use", Some(&key)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["cards"], json!([]));
        assert_eq!(v["box"]["cpus"], json!(app.machine.cpus));
        let total = v["box"]["memory_total_mb"].as_u64().unwrap();
        assert_eq!(total, app.machine.memory_mb);
        assert!(v["box"]["memory_used_mb"].as_u64().unwrap() <= total);
        assert!(v.get("container").is_none(), "{v}");

        let (status, v) = ask(&app, "/api/projects/demo/use", Some(&key)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["container"], Value::Null);
        assert!(v["box"]["memory_total_mb"].is_u64());
        assert_eq!(
            ask(&app, "/api/projects/nothing/use", Some(&key)).await.0,
            StatusCode::NOT_FOUND
        );

        // A machine where nvidia-smi failed is not asked again at the next question, even
        // once the program is there.
        script(
            &t.path().join("smi"),
            &format!(
                "#!/bin/sh\necho x >> {}/smi.log\necho '1, 2, 3'\n",
                t.path().display()
            ),
        );
        let (_, v) = ask(&app, "/api/use", Some(&key)).await;
        assert_eq!(v["cards"], json!([]));
        assert_eq!(lines(&t.path().join("smi.log")), 0);
    }

    #[tokio::test]
    async fn the_card_is_asked_once_for_many_questions() {
        let (t, app, key) = server(false).await;
        let d = t.path().display();
        script(
            &t.path().join("smi"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> {d}/smi.log\nprintf '9612, 11264, 92\\n3, 8192, [N/A]\\n'\n"
            ),
        );
        let asked = (0..6).map(|_| ask(&app, "/api/use", Some(&key)));
        for (status, v) in futures_util::future::join_all(asked).await {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                v["cards"],
                json!([
                    {"memory_used_mb": 9612, "memory_total_mb": 11264, "load_percent": 92},
                    {"memory_used_mb": 3, "memory_total_mb": 8192, "load_percent": null},
                ])
            );
        }
        let log = std::fs::read_to_string(t.path().join("smi.log")).unwrap();
        assert_eq!(
            log,
            "--query-gpu=memory.used,memory.total,utilization.gpu --format=csv,noheader,nounits\n"
        );
    }

    #[tokio::test]
    async fn a_card_that_stops_answering_goes_and_is_left_alone() {
        let (t, app, key) = server(false).await;
        let d = t.path().display();
        script(
            &t.path().join("smi"),
            &format!(
                "#!/bin/sh\necho x >> {d}/smi.log\necho 'NVIDIA-SMI has failed because it could not communicate with the NVIDIA driver.'\nexit 9\n"
            ),
        );
        for _ in 0..3 {
            let (_, v) = ask(&app, "/api/use", Some(&key)).await;
            assert_eq!(v["cards"], json!([]));
        }
        assert_eq!(lines(&t.path().join("smi.log")), 1);
    }

    #[tokio::test]
    async fn a_container_is_read_from_its_cgroup_and_podman_asked_once() {
        let (t, app, key) = server(true).await;
        let log = t.path().join("podman.log");
        let before = lines(&log);
        let uri = "/api/projects/demo/use";
        let stopped = json!({"running": false, "measured": false, "memory_mb": null, "memory_limit_mb": null, "cpu_cores": null, "cpu_limit_cores": null});

        // No container yet, then a stopped one: no numbers, and Podman is not asked at each question.
        let (status, v) = ask(&app, uri, Some(&key)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["container"], stopped);
        std::fs::write(t.path().join("inspect"), "false \n").unwrap();
        assert_eq!(ask(&app, uri, Some(&key)).await.1["container"], stopped);
        assert_eq!(lines(&log) - before, 1);

        // Running, with a cgroup that holds limits one level up.
        let path = "user.slice/user-999.slice/user@999.service/user.slice/libpod-abc.scope";
        let scope = t.path().join("cgroup").join(path);
        let inner = scope.join("container");
        write(&inner, "memory.current", "943718400\n");
        write(&inner, "memory.stat", MEMORY_STAT);
        write(&inner, "cpu.stat", "usage_usec 1000000\n");
        write(&scope, "memory.max", "4294967296\n");
        write(&scope, "cpu.max", "800000 100000\n");
        std::fs::write(
            t.path().join("inspect"),
            format!("true /{path}/container\n"),
        )
        .unwrap();
        app.live.containers.lock().await.clear();
        let (_, v) = ask(&app, uri, Some(&key)).await;
        assert_eq!(
            v["container"],
            json!({"running": true, "measured": true, "memory_mb": 400, "memory_limit_mb": 4096, "cpu_cores": null, "cpu_limit_cores": 8.0})
        );

        // The second reading tells the processor: 3 s of it in the 2 s the server believes passed.
        write(&inner, "cpu.stat", "usage_usec 4000000\n");
        {
            let mut seen = app.live.containers.lock().await;
            let s = seen.get_mut("demo").unwrap();
            s.cpu = Some((1000000, Instant::now() - Duration::from_secs(2)));
        }
        let (_, v) = ask(&app, uri, Some(&key)).await;
        let cores = v["container"]["cpu_cores"].as_f64().unwrap();
        assert!((1.4..=1.5).contains(&cores), "{cores}");
        // Asked again at once (another page): the same answer, not one over a few milliseconds.
        write(&inner, "cpu.stat", "usage_usec 4900000\n");
        let (_, v) = ask(&app, uri, Some(&key)).await;
        assert_eq!(v["container"]["cpu_cores"].as_f64(), Some(cores));
        assert_eq!(
            lines(&log) - before,
            2,
            "Podman is asked once for a running container"
        );

        // The container stops: its cgroup goes, Podman is asked, no numbers.
        std::fs::remove_dir_all(&scope).unwrap();
        std::fs::write(t.path().join("inspect"), "false \n").unwrap();
        assert_eq!(ask(&app, uri, Some(&key)).await.1["container"], stopped);
        assert_eq!(lines(&log) - before, 3);
    }

    #[tokio::test]
    async fn a_running_container_without_a_readable_cgroup_has_no_numbers() {
        let (t, app, key) = server(true).await;
        // Podman with cgroups disabled names none; a path that is not there, or that climbs
        // out of the cgroup tree, is not read either.
        for answer in [
            "true \n",
            "true /nowhere/libpod-x.scope\n",
            "true /../../etc\n",
        ] {
            std::fs::write(t.path().join("inspect"), answer).unwrap();
            app.live.containers.lock().await.clear();
            let (_, v) = ask(&app, "/api/projects/demo/use", Some(&key)).await;
            assert_eq!(
                v["container"],
                json!({"running": true, "measured": false, "memory_mb": null, "memory_limit_mb": null, "cpu_cores": null, "cpu_limit_cores": null}),
                "{answer}"
            );
        }
    }
}
