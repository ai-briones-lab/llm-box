// SPDX-License-Identifier: GPL-3.0-or-later
//! The tar format, as much of it as a restore needs: an uploaded archive is read header by
//! header here, and what is let through to `tar` is written again from the values understood
//! (never the uploaded bytes), so `tar` cannot read an entry in another way than the checks did.

pub const BLOCK: usize = 512;
/// The longest name of an entry or target of a link taken.
pub const MAX_NAME: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    HardLink,
    /// A device file or a named pipe.
    Special,
    /// GNU: the data is the name of the next entry.
    LongName,
    /// GNU: the data is the link target of the next entry.
    LongLink,
    /// POSIX: the data holds values of the next entry (`path`, `linkpath`, `size`, ...).
    Pax,
    /// POSIX: values for all entries that follow; ignored.
    PaxGlobal,
    Other(u8),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub name: Vec<u8>,
    pub link: Vec<u8>,
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
    pub uid: u64,
    pub gid: u64,
    pub mtime: u64,
}

pub fn is_zero(block: &[u8; BLOCK]) -> bool {
    block.iter().all(|b| *b == 0)
}

fn until_nul(field: &[u8]) -> &[u8] {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    &field[..end]
}

/// A number of a header: octal digits, or (first bit set) big-endian binary for large values.
fn number(field: &[u8]) -> Result<u64, String> {
    if field[0] & 0x80 != 0 {
        let mut bytes = field.to_vec();
        bytes[0] &= 0x7f;
        let (high, low) = bytes.split_at(bytes.len().saturating_sub(8));
        if high.iter().any(|b| *b != 0) {
            return Err("a number is too large".into());
        }
        return Ok(low.iter().fold(0u64, |n, b| (n << 8) | u64::from(*b)));
    }
    let mut n: u64 = 0;
    let mut digits = field
        .iter()
        .copied()
        .skip_while(|b| *b == b' ')
        .take_while(|b| *b != 0 && *b != b' ');
    digits.try_for_each(|b| {
        if !(b'0'..=b'7').contains(&b) {
            return Err("a number is not octal".to_string());
        }
        n = n
            .checked_mul(8)
            .and_then(|n| n.checked_add(u64::from(b - b'0')))
            .ok_or("a number is too large")?;
        Ok(())
    })?;
    Ok(n)
}

fn checksum(block: &[u8; BLOCK]) -> u64 {
    block
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                u64::from(b' ')
            } else {
                u64::from(*b)
            }
        })
        .sum()
}

pub fn parse(block: &[u8; BLOCK]) -> Result<Header, String> {
    if number(&block[148..156])? != checksum(block) {
        return Err("a header does not match its checksum".into());
    }
    let mut name = until_nul(&block[0..100]).to_vec();
    // POSIX ustar (not GNU's "ustar  "): a long name is split in two fields.
    if &block[257..263] == b"ustar\0" {
        let prefix = until_nul(&block[345..500]);
        if !prefix.is_empty() {
            name = [prefix, b"/", &name].concat();
        }
    }
    let kind = match block[156] {
        0 | b'0' | b'7' => Kind::File,
        b'1' => Kind::HardLink,
        b'2' => Kind::Symlink,
        b'3' | b'4' | b'6' => Kind::Special,
        b'5' => Kind::Dir,
        b'L' => Kind::LongName,
        b'K' => Kind::LongLink,
        b'x' => Kind::Pax,
        b'g' => Kind::PaxGlobal,
        other => Kind::Other(other),
    };
    Ok(Header {
        name,
        link: until_nul(&block[157..257]).to_vec(),
        kind,
        size: number(&block[124..136])?,
        mode: u32::try_from(number(&block[100..108])?).map_err(|_| "a mode is too large")?,
        uid: number(&block[108..116])?,
        gid: number(&block[116..124])?,
        mtime: number(&block[136..148])?,
    })
}

/// A key and its value.
pub type Record = (Vec<u8>, Vec<u8>);

/// The `key=value` records of a pax header.
pub fn pax_records(mut data: &[u8]) -> Result<Vec<Record>, String> {
    let bad = || "an extended header is not understood".to_string();
    let mut out = Vec::new();
    while !data.is_empty() && data[0] != 0 {
        let space = data.iter().position(|b| *b == b' ').ok_or_else(bad)?;
        let len: usize = std::str::from_utf8(&data[..space])
            .ok()
            .and_then(|t| t.parse().ok())
            .ok_or_else(bad)?;
        if len <= space + 1 || len > data.len() || data[len - 1] != b'\n' {
            return Err(bad());
        }
        let record = &data[space + 1..len - 1];
        let eq = record.iter().position(|b| *b == b'=').ok_or_else(bad)?;
        out.push((record[..eq].to_vec(), record[eq + 1..].to_vec()));
        data = &data[len..];
    }
    Ok(out)
}

fn put_number(field: &mut [u8], n: u64) {
    let digits = field.len() - 1;
    if digits >= 22 || n < 1u64 << (3 * digits) {
        let text = format!("{n:0digits$o}");
        field[..digits].copy_from_slice(text.as_bytes());
        field[digits] = 0;
    } else {
        field.fill(0);
        let at = field.len() - 8;
        field[at..].copy_from_slice(&n.to_be_bytes());
        field[0] |= 0x80;
    }
}

fn block_of(name: &[u8], link: &[u8], flag: u8, h: &Header, size: u64) -> [u8; BLOCK] {
    let mut b = [0u8; BLOCK];
    let n = name.len().min(100);
    b[..n].copy_from_slice(&name[..n]);
    put_number(&mut b[100..108], u64::from(h.mode));
    put_number(&mut b[108..116], h.uid);
    put_number(&mut b[116..124], h.gid);
    put_number(&mut b[124..136], size);
    put_number(&mut b[136..148], h.mtime);
    b[156] = flag;
    let n = link.len().min(100);
    b[157..157 + n].copy_from_slice(&link[..n]);
    b[257..265].copy_from_slice(b"ustar  \0");
    let sum = format!("{:06o}\0 ", checksum(&b));
    b[148..156].copy_from_slice(sum.as_bytes());
    b
}

/// Any header at all, for the tests of what a restore refuses.
#[cfg(test)]
pub fn raw(name: &[u8], link: &[u8], flag: u8, mode: u32, size: u64) -> [u8; BLOCK] {
    let h = Header {
        name: Vec::new(),
        link: Vec::new(),
        kind: Kind::File,
        size,
        mode,
        uid: 0,
        gid: 0,
        mtime: 1_700_000_000,
    };
    block_of(name, link, flag, &h, size)
}

/// `data` as the content of an entry: filled with zeros to whole blocks.
pub fn padded(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    out.resize(data.len().div_ceil(BLOCK) * BLOCK, 0);
    out
}

/// The header of a file, a folder or a symbolic link as GNU tar writes it, with the entries
/// that carry a long name or target before it. A file's content follows, in whole blocks.
pub fn encode(h: &Header) -> Vec<u8> {
    let flag = match h.kind {
        Kind::Dir => b'5',
        Kind::Symlink => b'2',
        _ => b'0',
    };
    let size = if h.kind == Kind::File { h.size } else { 0 };
    let mut name = h.name.clone();
    if h.kind == Kind::Dir && !name.ends_with(b"/") {
        name.push(b'/');
    }
    let mut out = Vec::new();
    let meta = Header {
        mode: 0o644,
        uid: 0,
        gid: 0,
        mtime: 0,
        ..h.clone()
    };
    for (long, flag) in [(&h.link, b'K'), (&name, b'L')] {
        if long.len() > 100 {
            let data = [long.as_slice(), b"\0"].concat();
            out.extend(block_of(
                b"././@LongLink",
                b"",
                flag,
                &meta,
                data.len() as u64,
            ));
            out.extend(padded(&data));
        }
    }
    out.extend(block_of(&name, &h.link, flag, h, size));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &[u8], size: u64) -> Header {
        Header {
            name: name.to_vec(),
            link: Vec::new(),
            kind: Kind::File,
            size,
            mode: 0o640,
            uid: 1000,
            gid: 33,
            mtime: 1_700_000_000,
        }
    }

    fn first(bytes: &[u8]) -> [u8; BLOCK] {
        bytes[..BLOCK].try_into().unwrap()
    }

    #[test]
    fn what_is_written_is_read_back() {
        let h = file(b"./a b/\xff\n.txt", 5);
        assert_eq!(parse(&first(&encode(&h))).unwrap(), h);
        // More than 8 GB, and an owner beyond seven octal digits: binary numbers.
        let big = Header {
            uid: 3_000_000,
            ..file(b"big", 9 << 30)
        };
        assert_eq!(parse(&first(&encode(&big))).unwrap(), big);
        let dir = Header {
            kind: Kind::Dir,
            ..file(b"./d", 0)
        };
        assert_eq!(parse(&first(&encode(&dir))).unwrap().name, b"./d/");
        assert_eq!(parse(&first(&encode(&dir))).unwrap().kind, Kind::Dir);
    }

    #[test]
    fn long_names_go_in_entries_of_their_own() {
        let name = [b"./".as_slice(), &[b'n'; 300]].concat();
        let link = vec![b't'; 150];
        let h = Header {
            kind: Kind::Symlink,
            link: link.clone(),
            ..file(&name, 0)
        };
        let bytes = encode(&h);
        assert_eq!(bytes.len(), BLOCK * 5);
        let k = parse(&first(&bytes)).unwrap();
        assert_eq!((k.kind, k.size), (Kind::LongLink, 151));
        assert_eq!(&bytes[BLOCK..BLOCK + 150], &link[..]);
        let l = parse(&first(&bytes[2 * BLOCK..])).unwrap();
        assert_eq!((l.kind, l.size), (Kind::LongName, 303));
        assert_eq!(
            parse(&first(&bytes[4 * BLOCK..])).unwrap().kind,
            Kind::Symlink
        );
    }

    #[test]
    fn a_damaged_header_is_refused() {
        let mut b = first(&encode(&file(b"x", 1)));
        b[0] = b'y';
        assert!(parse(&b).is_err(), "checksum");
        let mut b = first(&encode(&file(b"x", 1)));
        b[124] = b'9';
        assert!(parse(&b).is_err(), "not octal");
        assert!(is_zero(&[0; BLOCK]) && !is_zero(&b));
    }

    #[test]
    fn kinds() {
        for (flag, kind) in [
            (b'1', Kind::HardLink),
            (b'2', Kind::Symlink),
            (b'3', Kind::Special),
            (b'4', Kind::Special),
            (b'6', Kind::Special),
            (b'5', Kind::Dir),
            (b'x', Kind::Pax),
            (b'g', Kind::PaxGlobal),
            (b'S', Kind::Other(b'S')),
        ] {
            let b = block_of(b"n", b"", flag, &file(b"n", 0), 0);
            assert_eq!(parse(&b).unwrap().kind, kind);
        }
        // POSIX ustar: the name is the prefix and the name.
        let mut b = block_of(b"name", b"", b'0', &file(b"name", 0), 0);
        b[257..265].copy_from_slice(b"ustar\x0000");
        b[345..348].copy_from_slice(b"pre");
        let sum = format!("{:06o}\0 ", checksum(&b));
        b[148..156].copy_from_slice(sum.as_bytes());
        assert_eq!(parse(&b).unwrap().name, b"pre/name");
    }

    #[test]
    fn extended_headers() {
        let r = pax_records(b"12 path=a/b\n21 linkpath=../x=y z\n").unwrap();
        assert_eq!(r[0], (b"path".to_vec(), b"a/b".to_vec()));
        assert_eq!(r[1], (b"linkpath".to_vec(), b"../x=y z".to_vec()));
        for bad in [
            &b"5 path=a/b\n"[..],
            b"99 path=a\n",
            b"x path=a\n",
            b"7 path\n",
        ] {
            assert!(pax_records(bad).is_err(), "{bad:?}");
        }
    }
}
