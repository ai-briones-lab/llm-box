// SPDX-License-Identifier: GPL-3.0-or-later
//! Web addresses the chat's online search may open, and the addresses of the public Internet.
//!
//! An address is read by one strict rule, and what the rule does not know is refused: only
//! http and https, on their own ports (80 and 443), to a host written as a name with a known
//! kind of ending. No numbers as host in any form (`127.0.0.1`, `2130706433`, `0x7f.1`,
//! `[::1]`), no `user@host`, no name of a local network. The name is then resolved, and every
//! address it has must be one of the public Internet (`public_ip`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The longest address read.
pub const MAX_LEN: usize = 2000;

/// Endings that name no place on the public Internet: a home or office network, this machine,
/// names that are never to be asked of a public server.
const LOCAL_ENDINGS: &[&str] = &[
    "localhost",
    "local",
    "localdomain",
    "lan",
    "home",
    "internal",
    "intranet",
    "corp",
    "private",
    "arpa",
    "onion",
    "invalid",
    "test",
];

/// One web address: `http(s)://host/target`, always on the port of its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addr {
    pub https: bool,
    /// Lower case, letters, digits, `-` and `.` only.
    pub host: String,
    /// The path and the query, starting with `/`, without the part after `#`.
    pub target: String,
}

impl std::fmt::Display for Addr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scheme = if self.https { "https" } else { "http" };
        write!(f, "{scheme}://{}{}", self.host, self.target)
    }
}

impl Addr {
    /// What two writings of the same page have in common: the host, the path without a last
    /// `/`, and the query. Not http or https: the page is the same.
    pub fn key(&self) -> String {
        let (path, query) = match self.target.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (self.target.as_str(), None),
        };
        let mut key = format!("{}{}", self.host, path.trim_end_matches('/'));
        if let Some(q) = query.filter(|q| !q.is_empty()) {
            key.push('?');
            key.push_str(q);
        }
        key
    }

    pub fn port(&self) -> u16 {
        if self.https { 443 } else { 80 }
    }

    /// Where a redirect or a link of this page leads: a whole address, or one relative to
    /// this page. Read by the same rule as any address.
    pub fn join(&self, to: &str) -> Result<Addr, String> {
        let to = to.trim();
        let scheme = if self.https { "https" } else { "http" };
        if to.is_empty() {
            return Err("it leads nowhere".into());
        }
        if let Some(rest) = to.strip_prefix("//") {
            return parse(&format!("{scheme}://{rest}"));
        }
        if has_scheme(to) {
            return parse(to);
        }
        let own_path = self.target.split(['?', '#']).next().unwrap_or("/");
        let target = if to.starts_with('/') {
            to.to_string()
        } else if to.starts_with('?') {
            format!("{own_path}{to}")
        } else if to.starts_with('#') {
            self.target.clone()
        } else {
            let folder = own_path.rsplit_once('/').map_or("", |(f, _)| f);
            format!("{folder}/{to}")
        };
        parse(&format!("{scheme}://{}{target}", self.host))
    }
}

/// Whether the text starts like `word:` with a word that is a kind of address (`ftp:`,
/// `mailto:`, `javascript:`, `file:`), and not a host with its port (`example.org:443/x`).
fn has_scheme(text: &str) -> bool {
    let Some((word, rest)) = text.split_once(':') else {
        return false;
    };
    let wordlike = word.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !wordlike {
        return false;
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let after = rest[digits..].chars().next();
    // `host:443` and `host:443/path` are a host and its port; anything else is a kind.
    !(word.contains('.') && digits > 0 && matches!(after, None | Some('/' | '?' | '#')))
}

/// One address as a person or a model writes it. Without `http://` or `https://` in front, it
/// is taken as https. The error completes "This address is not opened: ...".
pub fn parse(text: &str) -> Result<Addr, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("it is empty".into());
    }
    if text.len() > MAX_LEN {
        return Err(format!("it is longer than {MAX_LEN} characters"));
    }
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("it holds a space or a character that cannot be in an address".into());
    }
    let lower = text.to_ascii_lowercase();
    let (https, rest) = if lower.starts_with("https://") {
        (true, &text[8..])
    } else if lower.starts_with("http://") {
        (false, &text[7..])
    } else if has_scheme(text) || text.contains("://") {
        return Err("only addresses that start with http:// or https:// are opened".into());
    } else {
        (true, text)
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, after) = rest.split_at(end);
    if authority.contains('@') {
        return Err(
            "it has a user name or a password in front of the host (the part before @)".into(),
        );
    }
    if authority.contains(['[', ']']) {
        return Err("its host is a number, not a name".into());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let wanted = if https { "443" } else { "80" };
    if port.is_some_and(|p| p != wanted) {
        return Err(format!(
            "only the usual ports are opened (80 for http, 443 for https), not {}",
            port.unwrap_or_default()
        ));
    }
    let host = checked_host(host)?;
    let after = after.split('#').next().unwrap_or("");
    let mut target = String::with_capacity(after.len() + 1);
    if !after.starts_with('/') {
        target.push('/');
    }
    for c in after.chars() {
        match c {
            '\\' | '"' | '<' | '>' | '^' | '`' | '{' | '|' | '}' => {
                target.push_str(&format!("%{:02X}", c as u32))
            }
            c if c.is_ascii() => target.push(c),
            c => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).bytes() {
                    target.push_str(&format!("%{b:02X}"));
                }
            }
        }
    }
    Ok(Addr {
        https,
        host,
        target,
    })
}

/// The host of an address, in lower case: a name of two or more parts whose last part is a
/// word. That leaves out every way to write a number, one-word names (`localhost`, `printer`)
/// and a name that ends with a dot.
fn checked_host(host: &str) -> Result<String, String> {
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return Err("it has no host".into());
    }
    if host.len() > 253
        || !host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.')
    {
        return Err(
            "its host holds characters that are not letters, digits, '-' or '.' (a name with other letters is written in its xn-- form)"
                .into(),
        );
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels
        .iter()
        .any(|l| l.is_empty() || l.len() > 63 || l.starts_with('-') || l.ends_with('-'))
    {
        return Err("its host is not a name (an empty part, a dot at the end, or a part that starts or ends with '-')".into());
    }
    let last = labels[labels.len() - 1];
    let word = last.len() >= 2
        && (last.chars().all(|c| c.is_ascii_lowercase()) || last.starts_with("xn--"));
    if !word {
        return Err("its host is a number, not a name: only names are opened".into());
    }
    if labels.len() < 2 || LOCAL_ENDINGS.contains(&last) {
        return Err(format!(
            "'{host}' is a name of a local network or of this machine, not of the public Internet"
        ));
    }
    Ok(host)
}

/// Whether an address is one of the public Internet. Refused: this machine (loopback), home
/// and office networks (10.x, 172.16 to 172.31, 192.168.x), addresses shared by a provider
/// (100.64.0.0/10), link-local, multicast, reserved and documentation ranges; of IPv6,
/// everything outside 2000::/3 (so ::1, fc00::/7, fe80::/10, ff00::/8 and IPv4 addresses
/// written as IPv6), and inside it the ranges that carry IPv4 or serve as examples.
pub fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let refused = o[0] == 0
        || o[0] == 10
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 192 && o[1] == 88 && o[2] == 99)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (18..=19).contains(&o[1]))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224;
    !refused
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let global = (0x2000..=0x3fff).contains(&s[0]);
    let refused = (s[0] == 0x2001 && s[1] < 0x0200)  // 2001::/23: Teredo and other special uses
        || (s[0] == 0x2001 && s[1] == 0x0db8)        // documentation
        || s[0] == 0x2002                            // 6to4: carries an IPv4 address
        || (s[0] == 0x3fff && s[1] < 0x1000); // documentation
    global && !refused
}

/// The addresses a person wrote in a message: what starts with `http://` or `https://`, and
/// names written without (`www.example.org/page`, `example.org`). Each as it is read by
/// `parse`; what `parse` refuses is left out.
pub fn mentioned(text: &str) -> Vec<Addr> {
    let mut found = Vec::new();
    for word in text.split(|c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '|')
    }) {
        // Brackets and punctuation around an address belong to the sentence.
        let word = word.trim_start_matches(['(', '[', '{', ',', ';', ':', '!', '?', '.', '*', '_']);
        let mut word = word.trim_end_matches([',', ';', ':', '!', '?', '.', '*']);
        // A closing bracket more than the address opens belongs to the sentence too.
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while word.ends_with(close) && word.matches(close).count() > word.matches(open).count()
            {
                word = word[..word.len() - 1].trim_end_matches([',', ';', ':', '!', '?', '.']);
            }
        }
        if word.len() < 4 || !word.contains('.') {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let explicit = lower.starts_with("http://") || lower.starts_with("https://");
        // Without http(s):// only what looks like a name: no '@' (an e-mail address).
        if !explicit && (word.contains('@') || has_scheme(word) || word.contains("://")) {
            continue;
        }
        if let Ok(a) = parse(word) {
            if !found.contains(&a) {
                found.push(a);
            }
        }
        if found.len() >= 50 {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> String {
        parse(text)
            .unwrap_or_else(|e| panic!("{text}: {e}"))
            .to_string()
    }

    #[test]
    fn addresses_are_read_one_way() {
        assert_eq!(ok("https://example.org"), "https://example.org/");
        assert_eq!(
            ok("HTTP://Example.ORG/A?b=1#part"),
            "http://example.org/A?b=1"
        );
        assert_eq!(ok("example.org/page"), "https://example.org/page");
        assert_eq!(ok("https://example.org:443/x"), "https://example.org/x");
        assert_eq!(ok("http://example.org:80"), "http://example.org/");
        assert_eq!(ok("example.org:443/x"), "https://example.org/x");
        assert_eq!(ok("https://example.org?q=1"), "https://example.org/?q=1");
        assert_eq!(
            ok("https://de.wikipedia.org/wiki/Zürich"),
            "https://de.wikipedia.org/wiki/Z%C3%BCrich"
        );
        assert_eq!(
            ok("https://xn--mnchen-3ya.de/"),
            "https://xn--mnchen-3ya.de/"
        );
        assert_eq!(ok("https://example.org/a|b"), "https://example.org/a%7Cb");
    }

    #[test]
    fn other_kinds_of_address_are_refused() {
        for text in [
            "ftp://example.org/file",
            "file:///etc/passwd",
            "file:/etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hello",
            "mailto:someone@example.org",
            "gopher://example.org",
            "ws://example.org",
            "unix:/run/llm-box/router.sock",
            "//example.org/x",
            "",
            "   ",
            "https://",
            "https:///path",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn other_ports_are_refused() {
        for text in [
            "http://example.org:8080/",
            "https://example.org:9931/",
            "https://example.org:80/",
            "http://example.org:443/",
            "https://example.org:/",
            "https://example.org:0443/",
            "example.org:22",
            "https://example.org:443:443/",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn numbers_as_host_are_refused_in_every_form() {
        for text in [
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://192.168.1.1/admin",
            "http://93.184.216.34/",
            "http://2130706433/",
            "http://017700000001/",
            "http://0x7f000001/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "http://127.0.1/",
            "http://0/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:7f00:1]/",
            "http://[fe80::1%25eth0]/",
            "http://[2001:db8::1]/",
            "http://::1/",
            "http://example.org.127.0.0.1/",
            "https://1.1.1.1.5/",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn odd_hosts_are_refused() {
        for text in [
            "http://user@example.org/",
            "http://user:pass@example.org/",
            "http://example.org@127.0.0.1/",
            "http://example.org%40evil.example/",
            "http://127.0.0.1%2f.example.org/",
            "http://example.org./",
            "http://example.org../",
            "http://.example.org/",
            "http://exa mple.org/",
            "http://exa\tmple.org/",
            "http://example.org\\@evil.example/",
            "http://example.org\\.evil.example/",
            "http://exämple.org/",
            "http://example_host.org/",
            "http://-example.org/",
            "http://localhost/",
            "http://localhost:80/",
            "http://box/",
            "http://printer.lan/",
            "http://nas.local/",
            "http://router.home/",
            "http://db.internal/",
            "http://1.0.0.127.in-addr.arpa/",
            "http://host.home.arpa/",
            "http://something.onion/",
            "http://search/",
            "http://example.o/",
            "https://example.org\r\nHost: evil.example/",
        ] {
            assert!(parse(text).is_err(), "{text}");
        }
        let long = format!("https://example.org/{}", "a".repeat(MAX_LEN));
        assert!(parse(&long).is_err());
    }

    #[test]
    fn the_key_is_the_same_for_two_writings_of_a_page() {
        let key = |t: &str| parse(t).unwrap().key();
        assert_eq!(key("https://Example.org/a/"), key("http://example.org/a"));
        assert_eq!(key("https://example.org"), key("example.org/"));
        assert_eq!(
            key("https://example.org/a#top"),
            key("https://example.org/a")
        );
        assert_ne!(key("https://example.org/a"), key("https://example.org/b"));
        assert_ne!(
            key("https://example.org/a"),
            key("https://example.org/a?x=1")
        );
        assert_ne!(
            key("https://example.org/a?x=1"),
            key("https://example.org/a?x=2")
        );
        assert_ne!(
            key("https://example.org/a"),
            key("https://www.example.org/a")
        );
        assert_ne!(key("https://example.org/a"), key("https://example.org/A"));
    }

    #[test]
    fn a_redirect_is_read_by_the_same_rule() {
        let from = parse("https://example.org/docs/page?x=1").unwrap();
        let to = |l: &str| from.join(l).map(|a| a.to_string());
        assert_eq!(to("/other").unwrap(), "https://example.org/other");
        assert_eq!(to("next").unwrap(), "https://example.org/docs/next");
        assert_eq!(to("?y=2").unwrap(), "https://example.org/docs/page?y=2");
        assert_eq!(
            to("//www.example.org/a").unwrap(),
            "https://www.example.org/a"
        );
        assert_eq!(to("http://example.com/").unwrap(), "http://example.com/");
        for l in [
            "http://127.0.0.1/",
            "http://10.0.0.5/admin",
            "//127.0.0.1/",
            "//localhost/",
            "http://localhost/",
            "http://[::1]/",
            "http://search/",
            "ftp://example.org/",
            "file:///etc/passwd",
            "unix:/run/llm-box-search/search.sock",
            "https://example.org:8080/",
            "http://user@example.org/",
            "",
        ] {
            assert!(from.join(l).is_err(), "{l}");
        }
    }

    #[test]
    fn only_addresses_of_the_public_internet_are_public() {
        for ip in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.0.1.1",
            "127.255.255.255",
            "169.254.1.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "192.168.255.255",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::ffff:192.168.1.1",
            "::ffff:93.184.216.34",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "febf::1",
            "fec0::1",
            "ff02::1",
            "ff05::2",
            "2001::1",
            "2001:0:4136:e378::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
            "3fff::1",
            "100::1",
            "4000::1",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(!public_ip(parsed), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "192.167.255.255",
            "198.17.255.255",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2a00:1450:4001:81b::200e",
            "2001:4860:4860::8888",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(public_ip(parsed), "{ip}");
        }
    }

    #[test]
    fn the_addresses_a_person_wrote_are_found() {
        let found = |t: &str| mentioned(t).iter().map(Addr::to_string).collect::<Vec<_>>();
        assert_eq!(
            found("Read https://example.org/a?b=1, then (see http://example.com/x_(y)). Thanks."),
            ["https://example.org/a?b=1", "http://example.com/x_(y)"]
        );
        assert_eq!(
            found("what does www.example.org/page say? And example.com."),
            ["https://www.example.org/page", "https://example.com/"]
        );
        assert_eq!(
            found("<https://example.org/a> \"https://example.org/b\" [https://example.org/c]"),
            [
                "https://example.org/a",
                "https://example.org/b",
                "https://example.org/c"
            ]
        );
        // Not addresses: an e-mail, a number, a file name is read as a name (the person wrote it).
        assert_eq!(
            found("mail me at someone@example.org, version 1.2.3, e.g. this"),
            [] as [&str; 0]
        );
        assert_eq!(
            found("http://127.0.0.1/ http://localhost/ ftp://example.org/x"),
            [] as [&str; 0]
        );
        assert_eq!(found("no address here"), [] as [&str; 0]);
    }
}
