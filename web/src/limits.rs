// SPDX-License-Identifier: GPL-3.0-or-later
//! What a project's container may use of the machine: memory, cores and processes. The server
//! sizes them from the machine; a project's settings may hold values of its own, which win.
//! Without them one project (a build, a runaway script) could take the memory the model
//! service needs.

use serde::{Deserialize, Serialize};

/// The least a project may be given: below, Pi (Node) and a shell do not start reliably.
pub const MIN_MEMORY_MB: u64 = 512;
pub const MIN_PIDS: u32 = 64;
pub const MAX_PIDS: u32 = 32768;
/// Processes and threads together: Node alone takes a dozen.
pub const DEFAULT_PIDS: u32 = 512;
const DEFAULT_MIN_MEMORY_MB: u64 = 2048;

/// A set of limits where each may be absent. In a project's settings: its own values, the
/// absent ones follow the machine. For a container: the ones it runs with, the absent ones not
/// enforced (their cgroup controller is not delegated to the server's user).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pids: Option<u32>,
}

/// The limits a page or a script asks for a project. An unknown field is refused: `memory`
/// for `memory_mb` would otherwise be dropped and the answer look like a success.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsRequest {
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default)]
    pub pids: Option<u32>,
}

impl From<LimitsRequest> for Limits {
    fn from(r: LimitsRequest) -> Self {
        Limits {
            memory_mb: r.memory_mb,
            cpus: r.cpus,
            pids: r.pids,
        }
    }
}

/// The limits of one project, every value known.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Resolved {
    pub memory_mb: u64,
    pub cpus: u32,
    pub pids: u32,
}

/// What the machine has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Machine {
    pub memory_mb: u64,
    pub cpus: u32,
}

/// `MemTotal` of /proc/meminfo, in MiB.
pub fn meminfo_total_mb(text: &str) -> Option<u64> {
    let rest = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kb: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kb / 1024)
}

/// The cgroup controllers systemd hands to the user manager of `uid`, under which rootless
/// Podman puts the containers: only these can limit them. None when there is no such user
/// manager (no systemd, or another layout of the cgroups).
pub fn user_manager_controllers(cgroup_root: &std::path::Path, uid: u32) -> Option<Vec<String>> {
    let file = cgroup_root.join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/cgroup.controllers"
    ));
    let text = std::fs::read_to_string(file).ok()?;
    Some(text.split_whitespace().map(String::from).collect())
}

impl Machine {
    pub fn detect() -> Machine {
        let memory_mb = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|t| meminfo_total_mb(&t))
            // Not Linux, or no /proc: only the development runtime, which has no limits.
            .unwrap_or(DEFAULT_MIN_MEMORY_MB * 4);
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        Machine { memory_mb, cpus }
    }

    /// A quarter of the memory, at least 2 GB; half the cores; 512 processes. Never more than
    /// the machine has. The memory is counted in whole GB of the machine, rounded up: the
    /// kernel reports a little less than what is installed, and not the same after each
    /// update, and a default that moved by a few MB would make every container anew.
    pub fn defaults(&self) -> Resolved {
        let whole_gb = self.memory_mb.div_ceil(1024);
        Resolved {
            memory_mb: (whole_gb * 1024 / 4)
                .max(DEFAULT_MIN_MEMORY_MB)
                .min(self.memory_mb.max(1)),
            cpus: (self.cpus / 2).max(1),
            pids: DEFAULT_PIDS,
        }
    }

    /// Whether a project may be given these values of its own.
    pub fn validate(&self, own: &Limits) -> Result<(), String> {
        if let Some(m) = own.memory_mb {
            if m < MIN_MEMORY_MB || m > self.memory_mb {
                return Err(format!(
                    "memory_mb is {MIN_MEMORY_MB} to {} (the memory of this machine, in MB), got {m}",
                    self.memory_mb
                ));
            }
        }
        if let Some(c) = own.cpus {
            if c < 1 || c > self.cpus {
                return Err(format!(
                    "cpus is 1 to {} (the cores of this machine), got {c}",
                    self.cpus
                ));
            }
        }
        if let Some(p) = own.pids {
            if !(MIN_PIDS..=MAX_PIDS).contains(&p) {
                return Err(format!("pids is {MIN_PIDS} to {MAX_PIDS}, got {p}"));
            }
        }
        Ok(())
    }

    /// The project's own values where it has them, the machine's defaults elsewhere. A value
    /// saved on a bigger machine is cut to this one.
    pub fn resolve(&self, own: &Limits) -> Resolved {
        let d = self.defaults();
        Resolved {
            memory_mb: own.memory_mb.map_or(d.memory_mb, |m| {
                m.max(MIN_MEMORY_MB).min(self.memory_mb.max(1))
            }),
            cpus: own.cpus.map_or(d.cpus, |c| c.clamp(1, self.cpus.max(1))),
            pids: own.pids.map_or(d.pids, |p| p.clamp(MIN_PIDS, MAX_PIDS)),
        }
    }
}

impl Resolved {
    /// The limits Podman can enforce: those whose cgroup controller the server's user was given.
    pub fn enforced_with(&self, controllers: &[String]) -> Limits {
        let has = |c: &str| controllers.iter().any(|x| x == c);
        Limits {
            memory_mb: has("memory").then_some(self.memory_mb),
            cpus: has("cpu").then_some(self.cpus),
            pids: has("pids").then_some(self.pids),
        }
    }
}

impl Limits {
    pub fn is_empty(&self) -> bool {
        *self == Limits::default()
    }

    /// For people: "4 GB of memory, 8 cores, 512 processes".
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(m) = self.memory_mb {
            parts.push(if m % 1024 == 0 {
                format!("{} GB of memory", m / 1024)
            } else {
                format!("{m} MB of memory")
            });
        }
        if let Some(c) = self.cpus {
            parts.push(format!("{c} {}", if c == 1 { "core" } else { "cores" }));
        }
        if let Some(p) = self.pids {
            parts.push(format!("{p} processes"));
        }
        parts.join(", ")
    }

    /// Written on the container as a label, and compared at each start: a container made with
    /// other limits (or, before there were any, with none) is made anew.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(m) = self.memory_mb {
            parts.push(format!("memory={m}m"));
        }
        if let Some(c) = self.cpus {
            parts.push(format!("cpus={c}"));
        }
        if let Some(p) = self.pids {
            parts.push(format!("pids={p}"));
        }
        parts.join(",")
    }

    /// `podman run` options. Swap is not added on top of the memory: a project that fills its
    /// memory is stopped by the kernel, it does not slow the whole machine down first.
    pub fn run_args(&self) -> Vec<String> {
        let mut a = Vec::new();
        if let Some(m) = self.memory_mb {
            a.extend([
                "--memory".to_string(),
                format!("{m}m"),
                "--memory-swap".to_string(),
                format!("{m}m"),
            ]);
        }
        if let Some(c) = self.cpus {
            a.extend(["--cpus".to_string(), c.to_string()]);
        }
        if let Some(p) = self.pids {
            a.extend(["--pids-limit".to_string(), p.to_string()]);
        }
        a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(memory_mb: u64, cpus: u32) -> Machine {
        Machine { memory_mb, cpus }
    }

    fn own(memory_mb: Option<u64>, cpus: Option<u32>, pids: Option<u32>) -> Limits {
        Limits {
            memory_mb,
            cpus,
            pids,
        }
    }

    #[test]
    fn memory_is_read_from_meminfo() {
        let text = "MemFree:  100 kB\nMemTotal:       16303428 kB\nMemAvailable: 1 kB\n";
        assert_eq!(meminfo_total_mb(text), Some(15921));
        assert_eq!(meminfo_total_mb("SwapTotal: 5 kB\n"), None);
        assert_eq!(meminfo_total_mb("MemTotal: many kB\n"), None);
        let here = Machine::detect();
        assert!(here.memory_mb > 0 && here.cpus > 0);
    }

    #[test]
    fn defaults_are_a_quarter_of_the_memory_and_half_the_cores() {
        // The box: 16 GB reported as a little less, 16 threads.
        let d = machine(15921, 16).defaults();
        assert_eq!(
            d,
            Resolved {
                memory_mb: 4096,
                cpus: 8,
                pids: 512
            }
        );
        assert_eq!(machine(32000, 12).defaults().memory_mb, 8192);
        assert_eq!(machine(64300, 12).defaults().memory_mb, 16128);
        // A few MB more or less after a kernel update: the same default.
        assert_eq!(
            machine(15921, 8).defaults(),
            machine(15790, 8).defaults(),
            "the default must not move with what the kernel keeps for itself"
        );
    }

    #[test]
    fn defaults_have_minimums_and_stay_within_the_machine() {
        // 8 GB: a quarter is 2 GB; 4 GB: a quarter would be 1 GB, 2 GB are given.
        assert_eq!(machine(7850, 4).defaults().memory_mb, 2048);
        assert_eq!(machine(3900, 4).defaults().memory_mb, 2048);
        // Less than 2 GB in all: not more than there is.
        assert_eq!(machine(1500, 1).defaults().memory_mb, 1500);
        assert_eq!(machine(1500, 1).defaults().cpus, 1);
        assert_eq!(machine(8000, 3).defaults().cpus, 1);
        assert_eq!(machine(8000, 2).defaults().cpus, 1);
    }

    #[test]
    fn a_project_s_own_values_win() {
        let m = machine(15921, 16);
        assert_eq!(m.resolve(&Limits::default()), m.defaults());
        let r = m.resolve(&own(Some(8192), None, Some(2000)));
        assert_eq!(
            r,
            Resolved {
                memory_mb: 8192,
                cpus: 8,
                pids: 2000
            }
        );
        assert_eq!(m.resolve(&own(None, Some(16), None)).cpus, 16);
    }

    #[test]
    fn values_saved_on_a_bigger_machine_are_cut_to_this_one() {
        let m = machine(7850, 4);
        let r = m.resolve(&own(Some(64000), Some(32), Some(1_000_000)));
        assert_eq!(
            r,
            Resolved {
                memory_mb: 7850,
                cpus: 4,
                pids: MAX_PIDS
            }
        );
        let r = m.resolve(&own(Some(1), Some(0), Some(1)));
        assert_eq!(
            r,
            Resolved {
                memory_mb: MIN_MEMORY_MB,
                cpus: 1,
                pids: MIN_PIDS
            }
        );
    }

    #[test]
    fn asked_values_are_checked_against_the_machine() {
        let m = machine(15921, 16);
        assert!(m.validate(&Limits::default()).is_ok());
        assert!(
            m.validate(&own(Some(512), Some(1), Some(64))).is_ok(),
            "the minimums"
        );
        assert!(
            m.validate(&own(Some(15921), Some(16), Some(32768))).is_ok(),
            "all the machine has"
        );
        for (bad, word) in [
            (own(Some(511), None, None), "memory_mb"),
            (own(Some(15922), None, None), "memory_mb"),
            (own(None, Some(0), None), "cpus"),
            (own(None, Some(17), None), "cpus"),
            (own(None, None, Some(63)), "pids"),
            (own(None, None, Some(32769)), "pids"),
        ] {
            let e = m.validate(&bad).unwrap_err();
            assert!(e.starts_with(word), "{bad:?}: {e}");
        }
    }

    #[test]
    fn a_request_with_an_unknown_field_is_refused() {
        let ok: LimitsRequest = serde_json::from_str(r#"{"memory_mb": 4096}"#).unwrap();
        assert_eq!(Limits::from(ok), own(Some(4096), None, None));
        assert!(serde_json::from_str::<LimitsRequest>(r#"{"memory": 4096}"#).is_err());
        assert!(serde_json::from_str::<LimitsRequest>(r#"{"cpus": -1}"#).is_err());
        assert!(serde_json::from_str::<LimitsRequest>(r#"{"cpus": 1.5}"#).is_err());
    }

    #[test]
    fn only_delegated_controllers_are_enforced() {
        let r = Resolved {
            memory_mb: 4096,
            cpus: 8,
            pids: 512,
        };
        let all = r.enforced_with(&["cpu".into(), "memory".into(), "pids".into()]);
        assert_eq!(all.label(), "memory=4096m,cpus=8,pids=512");
        assert_eq!(
            all.run_args(),
            [
                "--memory",
                "4096m",
                "--memory-swap",
                "4096m",
                "--cpus",
                "8",
                "--pids-limit",
                "512"
            ]
        );
        // "cpuset" is not "cpu".
        let no_cpu = r.enforced_with(&["cpuset".into(), "memory".into(), "pids".into()]);
        assert_eq!(no_cpu.label(), "memory=4096m,pids=512");
        assert!(!no_cpu.run_args().iter().any(|a| a == "--cpus"));
        let none = r.enforced_with(&[]);
        assert!(none.is_empty());
        assert_eq!(none.label(), "");
        assert!(none.run_args().is_empty());
    }

    #[test]
    fn the_user_manager_s_controllers_are_read_from_its_cgroup() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(user_manager_controllers(t.path(), 990), None);
        let dir = t.path().join("user.slice/user-990.slice/user@990.service");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.controllers"), "cpu memory pids\n").unwrap();
        assert_eq!(
            user_manager_controllers(t.path(), 990).unwrap(),
            ["cpu", "memory", "pids"]
        );
        assert_eq!(user_manager_controllers(t.path(), 991), None);
        std::fs::write(dir.join("cgroup.controllers"), "\n").unwrap();
        assert!(user_manager_controllers(t.path(), 990).unwrap().is_empty());
    }

    #[test]
    fn limits_are_said_in_plain_words() {
        let l = own(Some(4096), Some(8), Some(512));
        assert_eq!(l.describe(), "4 GB of memory, 8 cores, 512 processes");
        let l = own(Some(1500), Some(1), Some(64));
        assert_eq!(l.describe(), "1500 MB of memory, 1 core, 64 processes");
        assert_eq!(
            own(Some(2048), None, Some(512)).describe(),
            "2 GB of memory, 512 processes"
        );
    }
}
