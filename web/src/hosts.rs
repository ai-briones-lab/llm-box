// SPDX-License-Identifier: GPL-3.0-or-later
//! The names the page answers to. A hostile website can point its own name at this box after a
//! browser has opened it (DNS rebinding); the browser then takes the box for that site, and the
//! site's scripts could read the sign-in page and try passwords. Such a request still carries
//! the site's name, so the server refuses names that are not the box's:
//! - an IP address is always fine (rebinding needs a name), and so is `localhost`;
//! - so is the machine's own name, alone or with an ending that no public site can have;
//! - any other name has to be in a file only root can write (`/etc/llm-box/names`, one a line),
//!   read again at each request that needs it.

use std::{net::Ipv6Addr, path::PathBuf};

use axum::http::{HeaderMap, Uri, header};

/// Endings that are not in the public DNS: a home router or mDNS gives them out.
const LOCAL_ENDINGS: [&str; 6] = [
    "local",
    "lan",
    "home",
    "home.arpa",
    "internal",
    "localdomain",
];

pub struct Hosts {
    own: String,
    file: PathBuf,
}

impl Hosts {
    pub fn new(own: &str, file: PathBuf) -> Hosts {
        let own = own.trim().trim_end_matches('.').to_ascii_lowercase();
        Hosts { own, file }
    }

    /// With this machine's name.
    pub fn of_machine(file: PathBuf) -> Hosts {
        let own = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        Hosts::new(&own, file)
    }

    /// The name a request came for when the page does not answer to it, None when it does.
    /// A request without any name is no browser's: it passes.
    pub fn refuses(&self, uri: &Uri, headers: &HeaderMap) -> Option<String> {
        let mut asked: Vec<&str> = uri.authority().map(|a| a.as_str()).into_iter().collect();
        for h in headers.get_all(header::HOST) {
            match h.to_str() {
                Ok(h) => asked.push(h),
                Err(_) => return Some("?".into()),
            }
        }
        asked
            .into_iter()
            .find(|h| !self.is_ours(h))
            .map(|h| h.chars().take(100).collect())
    }

    fn is_ours(&self, host: &str) -> bool {
        if let Some(rest) = host.strip_prefix('[') {
            return rest
                .split_once(']')
                .is_some_and(|(ip, port)| ip.parse::<Ipv6Addr>().is_ok() && is_port(port));
        }
        let name = match host.split_once(':') {
            Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
            Some(_) => return false,
            None => host,
        };
        if name.parse::<std::net::Ipv4Addr>().is_ok() {
            return true;
        }
        let name = name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase();
        if name.is_empty() {
            return false;
        }
        if name == "localhost" || name.ends_with(".localhost") {
            return true;
        }
        if !self.own.is_empty()
            && name.strip_prefix(&self.own).is_some_and(|end| {
                end.is_empty()
                    || end
                        .strip_prefix('.')
                        .is_some_and(|end| LOCAL_ENDINGS.contains(&end))
            })
        {
            return true;
        }
        std::fs::read_to_string(&self.file).is_ok_and(|text| {
            text.lines()
                .map(|l| l.split('#').next().unwrap_or("").trim())
                .any(|l| !l.is_empty() && l.trim_end_matches('.').eq_ignore_ascii_case(&name))
        })
    }
}

fn is_port(s: &str) -> bool {
    s.is_empty()
        || s.strip_prefix(':')
            .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_box_s_own_names_are_answered() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("names");
        let h = Hosts::new("Box\n", file.clone());
        for ours in [
            "127.0.0.1",
            "192.168.1.50",
            "10.9.0.1:9932",
            "[::1]:9932",
            "[fe80::1]",
            "localhost:19932",
            "x.localhost",
            "box",
            "BOX:9932",
            "box.",
            "box.local",
            "box.home.arpa:80",
        ] {
            assert!(h.is_ours(ours), "{ours}");
        }
        for not in [
            "",
            ":9932",
            "evil.example",
            "evil.example:9932",
            "127.0.0.1.evil.example",
            "192.168.1.50.nip.io",
            "localhost.evil.example",
            "box.evil.example",
            "box.local.evil.example",
            "evilbox",
            "boxlocal",
            "evil.local",
            "[::1].evil.example",
            "[evil]",
            "[::1",
            "127.0.0.1@evil.example",
            "127.0.0.1:x",
            "box.example.org",
        ] {
            assert!(!h.is_ours(not), "{not}");
        }
        // Root's file, read again each time.
        std::fs::write(&file, "# names\n\nBox.Example.org  # through the tunnel\n").unwrap();
        assert!(h.is_ours("box.example.org:9932"));
        assert!(!h.is_ours("other.example.org") && !h.is_ours("") && !h.is_ours("#"));
        // A machine without a name does not open the page to every ending.
        let h = Hosts::new("", dir.path().join("none"));
        assert!(!h.is_ours(".local") && !h.is_ours("local") && h.is_ours("10.0.0.1"));
    }

    #[test]
    fn every_name_a_request_carries_counts() {
        let h = Hosts::new("box", "/nonexistent".into());
        let mut m = HeaderMap::new();
        let plain: Uri = "/login".parse().unwrap();
        assert_eq!(h.refuses(&plain, &m), None);
        m.append(header::HOST, "box".parse().unwrap());
        assert_eq!(h.refuses(&plain, &m), None);
        let full: Uri = "http://evil.example/login".parse().unwrap();
        assert_eq!(h.refuses(&full, &m).as_deref(), Some("evil.example"));
        m.append(header::HOST, "evil.example:9932".parse().unwrap());
        assert_eq!(h.refuses(&plain, &m).as_deref(), Some("evil.example:9932"));
    }
}
