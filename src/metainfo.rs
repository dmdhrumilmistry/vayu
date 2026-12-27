//! Torrent metadata parsing with strict validation and path sanitisation.

use crate::bencode::{self, Value};
use crate::error::{bail, Result};
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::path::PathBuf;

pub const MAX_TORRENT_SIZE: usize = 16 << 20;
pub const MAX_PIECE_LENGTH: i64 = 64 << 20;
const MAX_FILES: usize = 200_000;
const MAX_TRACKERS: usize = 64;

#[derive(Debug, Clone)]
pub struct FileEntry {
    /// Sanitised path relative to the output directory.
    pub path: PathBuf,
    pub length: u64,
    /// Byte offset of this file within the torrent's contiguous data.
    pub offset: u64,
    /// Padding files carry no content and are never written to disk.
    pub pad: bool,
}

#[derive(Debug, Clone)]
pub struct Info {
    pub name: String,
    pub piece_length: u32,
    pub pieces: Vec<u8>,
    pub files: Vec<FileEntry>,
    pub total_length: u64,
    pub private: bool,
}

#[derive(Debug, Clone)]
pub struct Torrent {
    pub info_hash: [u8; 20],
    pub info: Info,
    pub trackers: Vec<String>,
}

impl Info {
    pub fn n_pieces(&self) -> usize {
        self.pieces.len() / 20
    }

    pub fn piece_len(&self, index: usize) -> usize {
        let start = index as u64 * self.piece_length as u64;
        (self.total_length - start).min(self.piece_length as u64) as usize
    }

    pub fn piece_hash(&self, index: usize) -> &[u8] {
        &self.pieces[index * 20..index * 20 + 20]
    }

    /// Parses and validates a raw bencoded `info` dictionary.
    pub fn parse(raw: &[u8]) -> Result<Info> {
        let v = bencode::decode(raw)?;
        if !matches!(v, Value::Dict(_)) {
            bail!("torrent: info is not a dictionary");
        }
        let piece_length = match v.int(b"piece length") {
            Some(n) if (1..=MAX_PIECE_LENGTH).contains(&n) => n as u32,
            _ => bail!("torrent: missing or unsupported piece length"),
        };
        let pieces = match v.bytes(b"pieces") {
            Some(p) if !p.is_empty() && p.len() % 20 == 0 => p.to_vec(),
            Some(_) => bail!("torrent: malformed piece hashes"),
            None => {
                bail!("torrent: no v1 piece hashes (BitTorrent v2-only torrents are not supported)")
            }
        };
        let name = sanitize_component(v.bytes(b"name").unwrap_or(b"download"))?;

        let mut files = Vec::new();
        let mut total: u64 = 0;
        let mut push =
            |path: PathBuf, length: i64, pad: bool, files: &mut Vec<FileEntry>| -> Result<()> {
                if length < 0 {
                    bail!("torrent: negative file length");
                }
                files.push(FileEntry {
                    path,
                    length: length as u64,
                    offset: total,
                    pad,
                });
                total = match total.checked_add(length as u64) {
                    Some(t) if t <= i64::MAX as u64 => t,
                    _ => bail!("torrent: total size overflows"),
                };
                Ok(())
            };

        if let Some(list) = v.get(b"files").and_then(Value::as_list) {
            if list.len() > MAX_FILES {
                bail!("torrent: too many files");
            }
            for f in list {
                let Some(length) = f.int(b"length") else {
                    bail!("torrent: file without a length");
                };
                let pad = f.bytes(b"attr").is_some_and(|a| a.contains(&b'p'));
                let Some(parts) = f.get(b"path").and_then(Value::as_list) else {
                    bail!("torrent: file without a path");
                };
                if parts.is_empty() || parts.len() > 64 {
                    bail!("torrent: invalid file path");
                }
                let mut path = PathBuf::from(&name);
                for part in parts {
                    let Some(raw) = part.as_bytes() else {
                        bail!("torrent: invalid file path");
                    };
                    path.push(sanitize_component(raw)?);
                }
                push(path, length, pad, &mut files)?;
            }
        } else if let Some(length) = v.int(b"length") {
            push(PathBuf::from(&name), length, false, &mut files)?;
        } else {
            bail!("torrent: neither a single file nor a file list");
        }

        if total == 0 {
            bail!("torrent: contains no data");
        }
        if pieces.len() as u64 / 20 != total.div_ceil(piece_length as u64) {
            bail!("torrent: piece count does not match the total size");
        }
        if pieces.len() / 20 > u32::MAX as usize {
            bail!("torrent: too many pieces");
        }

        // Two entries resolving to the same file would silently corrupt each
        // other; compare case-insensitively for case-insensitive filesystems.
        let mut seen = HashSet::with_capacity(files.len());
        for f in files.iter().filter(|f| !f.pad) {
            if !seen.insert(f.path.to_string_lossy().to_lowercase()) {
                bail!("torrent: duplicate file path {:?}", f.path);
            }
        }

        Ok(Info {
            name,
            piece_length,
            pieces,
            files,
            total_length: total,
            private: v.int(b"private") == Some(1),
        })
    }
}

/// Turns one untrusted path component into a safe file name. Traversal
/// attempts are rejected outright; characters that are illegal on common
/// filesystems are replaced.
pub fn sanitize_component(raw: &[u8]) -> Result<String> {
    let text = String::from_utf8_lossy(raw);
    let mut out: String = text
        .chars()
        .map(|c| match c {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = out.trim_start_matches(' ').trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        bail!("torrent: unsafe or empty path component {:?}", text);
    }
    out = trimmed.to_owned();
    if out.len() > 200 {
        let mut cut = 200;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    Ok(out)
}

fn is_tracker_url(url: &str) -> bool {
    url.len() <= 2048
        && (url.starts_with("http://") || url.starts_with("https://") || url.starts_with("udp://"))
        && !url.bytes().any(|b| b.is_ascii_control() || b == b' ')
}

/// Deduplicates tracker URLs and drops unsupported schemes.
pub fn clean_trackers<I: IntoIterator<Item = String>>(urls: I) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in urls {
        if is_tracker_url(&u) && !out.contains(&u) && out.len() < MAX_TRACKERS {
            out.push(u);
        }
    }
    out
}

pub fn info_hash(raw_info: &[u8]) -> [u8; 20] {
    Sha1::digest(raw_info).into()
}

/// Parses a complete `.torrent` file.
pub fn parse_torrent(buf: &[u8]) -> Result<Torrent> {
    if buf.len() > MAX_TORRENT_SIZE {
        bail!("torrent: file too large");
    }
    let Some(raw_info) = bencode::raw_dict_value(buf, b"info")? else {
        bail!("torrent: missing info dictionary");
    };
    let info = Info::parse(raw_info)?;
    let root = bencode::decode(buf)?;
    let mut urls = Vec::new();
    if let Some(a) = root.bytes(b"announce") {
        urls.push(String::from_utf8_lossy(a).into_owned());
    }
    if let Some(tiers) = root.get(b"announce-list").and_then(Value::as_list) {
        for tier in tiers {
            for u in tier.as_list().unwrap_or(&[]) {
                if let Some(u) = u.as_bytes() {
                    urls.push(String::from_utf8_lossy(u).into_owned());
                }
            }
        }
    }
    Ok(Torrent {
        info_hash: info_hash(raw_info),
        info,
        trackers: clean_trackers(urls),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(files: &str) -> Vec<u8> {
        let mut v = format!("d{files}4:name1:n12:piece lengthi16384e6:pieces20:").into_bytes();
        v.extend([7u8; 20]);
        v.push(b'e');
        v
    }

    #[test]
    fn parses_single_and_multi_file() {
        let single = Info::parse(&info("6:lengthi100e")).unwrap();
        assert_eq!(single.files[0].path, PathBuf::from("n"));
        assert_eq!((single.n_pieces(), single.piece_len(0)), (1, 100));

        let multi = Info::parse(&info(
            "5:filesld6:lengthi60e4:pathl1:a1:bee\
             d4:attr1:p6:lengthi10e4:pathl4:.padeed6:lengthi30e4:pathl1:ceee",
        ))
        .unwrap();
        assert_eq!(multi.files[0].path, PathBuf::from("n").join("a").join("b"));
        assert_eq!(multi.files[2].offset, 70);
        assert!(multi.files[1].pad);
        assert_eq!(multi.total_length, 100);
    }

    #[test]
    fn rejects_traversal_and_bad_shapes() {
        for bad in [
            "5:filesld6:lengthi100e4:pathl2:..1:aeee",
            "5:filesld6:lengthi100e4:pathl0:eee",
            "5:filesld6:lengthi100e4:pathleee",
            "5:filesld6:lengthi50e4:pathl1:aeed6:lengthi50e4:pathl1:Aeee",
            "6:lengthi-5e",
            "6:lengthi999999e",
            "6:lengthi0e",
        ] {
            assert!(Info::parse(&info(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn sanitises_components() {
        assert_eq!(sanitize_component(b"a/b\\c:d").unwrap(), "a_b_c_d");
        assert_eq!(sanitize_component(b"con.txt").unwrap(), "_con.txt");
        assert_eq!(sanitize_component(b"COM1").unwrap(), "_COM1");
        assert_eq!(sanitize_component(b"name. .").unwrap(), "name");
        assert_eq!(sanitize_component(b"..hidden").unwrap(), "..hidden");
        for bad in [&b".."[..], b".", b"", b"  ", b"..."] {
            assert!(sanitize_component(bad).is_err());
        }
        assert!(sanitize_component(&[b'x'; 500]).unwrap().len() <= 200);
    }

    #[test]
    fn full_torrent_and_trackers() {
        let mut t = b"d8:announce20:http://a.example/ann13:announce-listll20:http://a.example/ann\
                      20:udp://b.example:80/eel15:ftp://c.example13:wss://d.e/annee4:info"
            .to_vec();
        let raw = info("6:lengthi100e");
        t.extend(&raw);
        t.push(b'e');
        let tor = parse_torrent(&t).unwrap();
        assert_eq!(
            tor.trackers,
            vec!["http://a.example/ann", "udp://b.example:80/e"]
        );
        assert_eq!(tor.info_hash, info_hash(&raw));
    }
}
