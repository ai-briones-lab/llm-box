// SPDX-License-Identifier: GPL-3.0-or-later
//! The local addresses a project may reach: a list of `ADDRESS:PORT` per project (a private
//! IPv4 address and a TCP port: a printer, a machine reached with ssh). Everything else on the
//! local network stays refused. Two layers enforce it:
//!
//! - in each container's own network namespace, the rules of `rules`, loaded by the server
//!   after each start (`runtime`): they let that project reach its own entries and nothing
//!   else that is private. Root in the container cannot change them (no NET_ADMIN);
//! - on the machine, root's firewall table (web.sh) accepts for the server's user the entries
//!   of a set, and drops the rest of the private addresses. The set is filled by a helper of
//!   root's (`web-addresses.sh`) from the file `write_union` writes: the entries of all
//!   projects together. The helper checks every entry again, by itself.
//!
//! The machine's table alone cannot tell one project from another: it is the first layer that
//! keeps a project off the entries of the others.

use std::{
    io,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
};

use crate::projects::Store;

/// Entries one project may hold.
pub const MAX_PER_PROJECT: usize = 16;
/// Entries all projects may hold together: the helper refuses a longer file as a whole.
pub const MAX_TOTAL: usize = 128;
/// The table the server loads in a container's network namespace.
pub const TABLE: &str = "llm_box_project";
/// Where pasta answers DNS inside a container (Podman's `--dns-forward`).
const PASTA_DNS: &str = "169.254.1.1";
const HEADER: &str = "# llm-box-web: the local addresses the projects may reach, all projects together, one\n# ADDRESS:PORT a line. Written by the page's server, read by llm-box-web-addresses (root),\n# which checks every line itself.\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    pub ip: Ipv4Addr,
    pub port: u16,
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.ip, self.port)
    }
}

/// 10.0.0.0/8, 172.16.0.0/12 and 192.168.0.0/16: what a home or office network uses. Not
/// 100.64.0.0/10 (a provider's shared addresses, some VPNs): not the person's own network.
fn private(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

/// One entry as the person typed it, or what is wrong with it in plain words.
pub fn parse(text: &str) -> Result<Entry, String> {
    let example = "write it as ADDRESS:PORT, like 192.168.1.40:631";
    let Some((ip_text, port_text)) = text.split_once(':') else {
        return Err(format!("'{text}' has no port: {example}"));
    };
    let ip: Ipv4Addr = ip_text
        .parse()
        .map_err(|_| format!("'{ip_text}' is not an address: {example}"))?;
    let port: u16 = port_text
        .parse()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| format!("'{port_text}' is not a port (1 to 65535): {example}"))?;
    let entry = Entry { ip, port };
    // One way to write each entry: no sign, no leading zero, no space.
    if entry.to_string() != text {
        return Err(format!("'{text}' is not understood: {example}"));
    }
    if !private(ip) {
        return Err(format!(
            "{ip} is not an address of a local network (10.x.x.x, 172.16.x.x to 172.31.x.x, 192.168.x.x)"
        ));
    }
    Ok(entry)
}

/// Whether the address is one of this machine's own: only those can be bound.
fn own_address(ip: Ipv4Addr) -> bool {
    TcpListener::bind((ip, 0)).is_ok()
}

/// The list a project is given, checked: each entry valid and not this machine itself, none
/// twice, not too many. Kept in the order given.
pub fn checked(list: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for text in list {
        let entry = parse(text)?;
        if own_address(entry.ip) {
            return Err(format!(
                "{} is this box itself: a project never reaches the box",
                entry.ip
            ));
        }
        if !out.contains(text) {
            out.push(text.clone());
        }
    }
    if out.len() > MAX_PER_PROJECT {
        return Err(format!(
            "a project takes at most {MAX_PER_PROJECT} local addresses"
        ));
    }
    Ok(out)
}

/// What is loaded in the network namespace of a project's container, in one transaction (the
/// table is replaced as a whole, there is no moment without it). `internet`: the project
/// reaches the outside and pasta's DNS, and nothing private but its entries; without, it
/// reaches its entries and nothing else. Its own loopback (Pi's way to the model, what the
/// agent serves for itself) always stays. An entry that is not valid is an error: no rules.
pub fn rules(entries: &[String], internet: bool) -> Result<String, String> {
    let mut parsed = Vec::new();
    for e in entries {
        parsed.push(parse(e)?);
    }
    parsed.sort();
    parsed.dedup();
    let elements = parsed
        .iter()
        .map(|e| format!("{} . {}", e.ip, e.port))
        .collect::<Vec<_>>()
        .join(", ");
    let mut t = format!("table inet {TABLE}\ndelete table inet {TABLE}\ntable inet {TABLE} {{\n");
    t += "  set allowed {\n    type ipv4_addr . inet_service\n";
    if !elements.is_empty() {
        t += &format!("    elements = {{ {elements} }}\n");
    }
    t += "  }\n  chain output {\n    type filter hook output priority filter; policy accept;\n";
    t += "    oifname \"lo\" accept\n";
    t += "    ip daddr . tcp dport @allowed accept\n";
    if internet {
        t += &format!("    ip daddr {PASTA_DNS} meta l4proto {{ tcp, udp }} th dport 53 accept\n");
        t += "    ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } reject with icmpx admin-prohibited\n";
        t += "    ip6 daddr { ::/128, ::1/128, fc00::/7, fe80::/10, ff00::/8 } reject with icmpx admin-prohibited\n";
    } else {
        t += "    reject with icmpx admin-prohibited\n";
    }
    t += "  }\n}\n";
    Ok(t)
}

/// The table of the search container (`searchbox`): it reaches the web and pasta's DNS, and
/// nothing else. Nothing private, of this machine or of the local network, on any port; of
/// the rest, the two ports of the web only.
pub const SEARCH_TABLE: &str = "llm_box_search";

pub fn search_rules() -> String {
    let t = SEARCH_TABLE;
    let mut r = format!("table inet {t}\ndelete table inet {t}\ntable inet {t} {{\n");
    r += "  chain output {\n    type filter hook output priority filter; policy accept;\n";
    r += "    oifname \"lo\" accept\n";
    r += &format!("    ip daddr {PASTA_DNS} meta l4proto {{ tcp, udp }} th dport 53 accept\n");
    r += "    ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } reject with icmpx admin-prohibited\n";
    r += "    ip6 daddr { ::/128, ::1/128, ::ffff:0:0/96, 64:ff9b::/96, fc00::/7, fe80::/10, ff00::/8 } reject with icmpx admin-prohibited\n";
    r += "    tcp dport { 80, 443 } accept\n";
    r += "    reject with icmpx admin-prohibited\n";
    r += "  }\n}\n";
    r
}

/// The file the helper reads.
pub fn union_file(store: &Store) -> PathBuf {
    store.state.join("addresses")
}

/// The entries of all projects together, sorted, each once. Entries that are not valid are
/// left out (the helper would refuse the whole file for one of them).
pub fn union(store: &Store) -> io::Result<Vec<Entry>> {
    union_with(store, None)
}

/// The same, with the list one project would get in place of the one it has.
pub fn union_with(store: &Store, change: Option<(&str, &[String])>) -> io::Result<Vec<Entry>> {
    let mut all = Vec::new();
    for name in store.list()? {
        let list = match change {
            Some((project, new)) if project == name => new.to_vec(),
            _ => store.settings(&name).addresses,
        };
        all.extend(list.iter().filter_map(|text| parse(text).ok()));
    }
    all.sort();
    all.dedup();
    Ok(all)
}

/// Writes the file for the helper when it does not hold this already, in one step (the helper
/// never reads half a file; a systemd path unit starts the helper when the file changes).
pub fn write_union(store: &Store) -> io::Result<()> {
    let mut text = String::from(HEADER);
    for e in union(store)? {
        text += &format!("{e}\n");
    }
    let file = union_file(store);
    if std::fs::read_to_string(&file).is_ok_and(|old| old == text) {
        return Ok(());
    }
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, file)
}

/// What the helper last said when it left the machine's set empty against the server's wish
/// (`refused REASON` on the first line of its status file), for the page to show.
pub fn refusal(status_file: &Path) -> Option<String> {
    let text = std::fs::read_to_string(status_file).ok()?;
    let reason = text.lines().next()?.strip_prefix("refused ")?;
    Some(reason.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::Settings;

    #[test]
    fn an_entry_is_a_private_address_and_a_port_written_one_way() {
        for good in [
            "192.168.1.40:631",
            "10.0.0.1:22",
            "172.16.0.9:1",
            "172.31.255.254:65535",
        ] {
            assert_eq!(parse(good).unwrap().to_string(), good);
        }
        for (bad, why) in [
            ("192.168.1.40", "has no port"),
            ("192.168.1.40:", "is not a port"),
            ("192.168.1.40:0", "is not a port"),
            ("192.168.1.40:65536", "is not a port"),
            ("192.168.1.40:+22", "is not understood"),
            ("192.168.1.40:022", "is not understood"),
            ("192.168.1.40:22 ", "is not a port"),
            (" 192.168.1.40:22", "is not an address"),
            ("192.168.1.40:22-25", "is not a port"),
            ("192.168.1.0/24:22", "is not an address"),
            ("192.168.1:22", "is not an address"),
            ("192.168.1.256:22", "is not an address"),
            ("printer.local:631", "is not an address"),
            ("[fd00::1]:22", "is not an address"),
            ("fd00::1:22", "is not an address"),
            ("", "has no port"),
            // Not private: the Internet, this machine, pasta's own, shared and multicast ranges.
            ("8.8.8.8:53", "not an address of a local network"),
            ("127.0.0.1:9931", "not an address of a local network"),
            ("169.254.1.2:9931", "not an address of a local network"),
            ("169.254.169.254:80", "not an address of a local network"),
            ("100.64.0.1:22", "not an address of a local network"),
            ("0.0.0.0:22", "not an address of a local network"),
            ("224.0.0.251:5353", "not an address of a local network"),
            ("255.255.255.255:67", "not an address of a local network"),
            ("172.15.0.1:22", "not an address of a local network"),
            ("172.32.0.1:22", "not an address of a local network"),
            ("192.169.0.1:22", "not an address of a local network"),
            ("11.0.0.1:22", "not an address of a local network"),
        ] {
            let e = parse(bad).expect_err(bad);
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn a_list_holds_each_entry_once_and_not_too_many() {
        let list = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            checked(&list(&["10.1.2.3:22", "192.168.1.40:631", "10.1.2.3:22"])).unwrap(),
            ["10.1.2.3:22", "192.168.1.40:631"]
        );
        assert!(checked(&list(&["10.1.2.3:22", "nonsense"])).is_err());
        let many: Vec<String> = (1..=17).map(|n| format!("10.1.2.3:{n}")).collect();
        assert!(checked(&many[..16]).is_ok());
        assert!(checked(&many).unwrap_err().contains("at most 16"));
    }

    #[test]
    fn the_rules_of_a_project_with_internet() {
        let r = rules(&["192.168.1.40:631".into(), "10.1.2.3:22".into()], true).unwrap();
        assert_eq!(
            r,
            r#"table inet llm_box_project
delete table inet llm_box_project
table inet llm_box_project {
  set allowed {
    type ipv4_addr . inet_service
    elements = { 10.1.2.3 . 22, 192.168.1.40 . 631 }
  }
  chain output {
    type filter hook output priority filter; policy accept;
    oifname "lo" accept
    ip daddr . tcp dport @allowed accept
    ip daddr 169.254.1.1 meta l4proto { tcp, udp } th dport 53 accept
    ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } reject with icmpx admin-prohibited
    ip6 daddr { ::/128, ::1/128, fc00::/7, fe80::/10, ff00::/8 } reject with icmpx admin-prohibited
  }
}
"#
        );
        // No entry: the same without elements, so everything private is refused.
        let none = rules(&[], true).unwrap();
        assert!(!none.contains("elements") && none.contains("169.254.0.0/16"));
    }

    #[test]
    fn the_rules_of_a_project_without_internet_refuse_all_but_its_entries() {
        let r = rules(&["192.168.1.40:631".into()], false).unwrap();
        let chain: Vec<&str> = r
            .lines()
            .skip_while(|l| !l.contains("policy accept"))
            .skip(1)
            .map(str::trim)
            .take_while(|l| *l != "}")
            .collect();
        assert_eq!(
            chain,
            [
                "oifname \"lo\" accept",
                "ip daddr . tcp dport @allowed accept",
                "reject with icmpx admin-prohibited"
            ]
        );
        assert!(!r.contains("dport 53"), "no DNS: nothing to look up");
    }

    #[test]
    fn an_entry_that_is_not_valid_gives_no_rules() {
        for bad in [
            "8.8.8.8:53",
            "10.0.0.1:22 }; flush ruleset; #",
            "127.0.0.1:1",
        ] {
            assert!(rules(&[bad.into()], true).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_file_for_the_helper_holds_every_project_s_entries_once() {
        let t = tempfile::tempdir().unwrap();
        let store = Store {
            root: t.path().join("p"),
            state: t.path().join("s"),
            chat_limits: crate::limits::Limits {
                memory_mb: Some(2048),
                cpus: Some(2),
                pids: Some(256),
            },
        };
        std::fs::create_dir_all(&store.root).unwrap();
        std::fs::create_dir_all(&store.state).unwrap();
        let with = |a: &[&str]| Settings {
            addresses: a.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        store
            .create("a", with(&["192.168.1.40:631", "10.1.2.3:22"]))
            .unwrap();
        store
            .create("b", with(&["10.1.2.3:22", "8.8.8.8:53"]))
            .unwrap();
        store.create("c", Settings::default()).unwrap();
        write_union(&store).unwrap();
        let text = std::fs::read_to_string(union_file(&store)).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(lines, ["10.1.2.3:22", "192.168.1.40:631"]);
        assert!(text.starts_with("# llm-box-web: "));
        assert!(!t.path().join("s/addresses.tmp").exists());
        // Unchanged: not written again (the helper is started by a change of the file).
        let before = std::fs::metadata(union_file(&store))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_union(&store).unwrap();
        let after = std::fs::metadata(union_file(&store))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after);
        store.save_settings("a", Settings::default()).unwrap();
        write_union(&store).unwrap();
        let text = std::fs::read_to_string(union_file(&store)).unwrap();
        assert!(text.ends_with("themselves.\n10.1.2.3:22\n") || text.ends_with("\n10.1.2.3:22\n"));
        assert!(!text.contains("192.168.1.40"));
    }

    #[test]
    fn what_the_helper_refused_is_read_from_its_status() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("status");
        assert_eq!(refusal(&f), None);
        std::fs::write(&f, "ok 2\n10.1.2.3:22\n").unwrap();
        assert_eq!(refusal(&f), None);
        std::fs::write(&f, "refused line 3 is not ADDRESS:PORT\n").unwrap();
        assert_eq!(refusal(&f).unwrap(), "line 3 is not ADDRESS:PORT");
    }
}
