// SPDX-License-Identifier: GPL-3.0-or-later
//! For how many people at the same time the chats are made: a file only root can write
//! (`/etc/llm-box/people`, changed with `sudo llm-box people N`), read when the server starts.
//! It moves the limits of the chat space, which everybody shares. A project keeps its own:
//! few people work in one at the same time, and they would share its folder.

use std::path::Path;

use crate::{limits::Limits, limits::Machine};

/// Without the file: what the chats had before there was one.
const DEFAULT: usize = 2;
pub const MOST: usize = 50;
/// What one Pi may come to use (about 110 MB when it starts), in MiB.
const PI_MB: u64 = 256;
/// Processes and threads of one Pi.
const PI_PIDS: u32 = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct People(usize);

impl Default for People {
    fn default() -> Self {
        People(DEFAULT)
    }
}

impl People {
    /// The number in the file. Anything else in it is said in the log, and counts as no file.
    pub fn load(file: &Path) -> People {
        let Ok(text) = std::fs::read_to_string(file) else {
            return People::default();
        };
        match text.trim().parse() {
            Ok(n @ 1..=MOST) => People(n),
            _ => {
                eprintln!(
                    "llm-box-web: {} holds no number from 1 to {MOST}: the chats stay made for {DEFAULT} people",
                    file.display()
                );
                People::default()
            }
        }
    }

    /// The chats that may be open: two for each person, one to read and one at work.
    pub fn open(&self) -> usize {
        (self.0 * 2).max(4)
    }

    /// The chats that may be at work: one for each person.
    pub fn working(&self) -> usize {
        self.0.max(2)
    }

    /// What the chat space's container may use. The memory is a ceiling, never more than
    /// half of the machine's.
    pub fn limits(&self, machine: &Machine) -> Limits {
        let open = self.open();
        let memory = (open as u64 * PI_MB).min(machine.memory_mb / 2).max(2048);
        Limits {
            memory_mb: Some(memory),
            cpus: Some(2),
            pids: Some((open as u32 * PI_PIDS).max(256)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_file_the_chats_are_as_they_were() {
        let p = People::load(Path::new("/nonexistent"));
        assert_eq!((p.open(), p.working()), (4, 2));
        let small = Machine {
            memory_mb: 7900,
            cpus: 4,
        };
        assert_eq!(
            p.limits(&small),
            Limits {
                memory_mb: Some(2048),
                cpus: Some(2),
                pids: Some(256)
            }
        );
    }

    #[test]
    fn a_number_moves_the_limits_and_nonsense_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("people");
        let load = |text: &str| {
            std::fs::write(&file, text).unwrap();
            People::load(&file)
        };
        let ten = load("10\n");
        assert_eq!((ten.open(), ten.working()), (20, 10));
        let box16 = Machine {
            memory_mb: 15900,
            cpus: 16,
        };
        assert_eq!(ten.limits(&box16).memory_mb, Some(5120));
        assert_eq!(ten.limits(&box16).pids, Some(480));
        // Never more than half of the machine.
        assert_eq!(load("50").limits(&box16).memory_mb, Some(7950));
        for bad in ["", "0", "51", "-3", "ten", "3 4"] {
            assert_eq!(load(bad), People::default(), "{bad}");
        }
    }
}
