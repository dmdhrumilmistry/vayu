//! Magnet URI parsing (BEP 9).

use crate::error::{bail, Result};
use crate::metainfo::clean_trackers;
use std::net::SocketAddr;

#[derive(Debug)]
pub struct Magnet {
    pub info_hash: [u8; 20],
    pub name: Option<String>,
    pub trackers: Vec<String>,
    /// Peers given directly with `x.pe=ip:port`.
    pub peers: Vec<SocketAddr>,
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    out
}

fn decode_hex(s: &str) -> Option<[u8; 20]> {
    let b = s.as_bytes();
    let mut out = [0u8; 20];
    for (i, o) in out.iter_mut().enumerate() {
        let h = (b[i * 2] as char).to_digit(16)?;
        let l = (b[i * 2 + 1] as char).to_digit(16)?;
        *o = (h * 16 + l) as u8;
    }
    Some(out)
}

fn decode_base32(s: &str) -> Option<[u8; 20]> {
    let mut out = [0u8; 20];
    let (mut acc, mut bits, mut n) = (0u64, 0u32, 0usize);
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | v as u64;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out[n] = (acc >> bits) as u8;
            n += 1;
        }
    }
    Some(out)
}

pub fn parse(uri: &str) -> Result<Magnet> {
    let Some(query) = uri.trim().strip_prefix("magnet:?") else {
        bail!("magnet: not a magnet link");
    };
    let mut info_hash = None;
    let mut name = None;
    let mut trackers = Vec::new();
    let mut peers = Vec::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = String::from_utf8_lossy(&percent_decode(value)).into_owned();
        // Keys may carry an index suffix such as `tr.1`.
        match key.split('.').next().unwrap_or(key) {
            "xt" => {
                if let Some(h) = value.strip_prefix("urn:btih:") {
                    info_hash = match h.len() {
                        40 => decode_hex(h),
                        32 => decode_base32(h),
                        _ => None,
                    };
                    if info_hash.is_none() {
                        bail!("magnet: invalid info hash");
                    }
                }
            }
            "dn" => name = Some(value),
            "tr" => trackers.push(value),
            "x" if key == "x.pe" => {
                if let Ok(addr) = value.parse() {
                    peers.push(addr);
                }
            }
            _ => {}
        }
    }
    let Some(info_hash) = info_hash else {
        bail!("magnet: no v1 info hash (urn:btih) found");
    };
    Ok(Magnet {
        info_hash,
        name,
        trackers: clean_trackers(trackers),
        peers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_base32() {
        let m = parse(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789ABCDEF01234567&dn=My+File%21\
             &tr=udp%3A%2F%2Ft.example%3A1337%2Fannounce&tr.1=https://t2.example/a&x.pe=1.2.3.4:5",
        )
        .unwrap();
        assert_eq!(m.info_hash[..4], [0x01, 0x23, 0x45, 0x67]);
        assert_eq!(m.name.as_deref(), Some("My File!"));
        assert_eq!(
            m.trackers,
            vec!["udp://t.example:1337/announce", "https://t2.example/a"]
        );
        assert_eq!(m.peers, vec!["1.2.3.4:5".parse().unwrap()]);

        let b32 = parse("magnet:?xt=urn:btih:AAAQEAYEAUDAOCAJBIFQYDIOB4IBCEQT").unwrap();
        assert_eq!(b32.info_hash, core::array::from_fn(|i| i as u8));
    }

    #[test]
    fn rejects_bad_links() {
        assert!(parse("http://x").is_err());
        assert!(parse("magnet:?dn=x").is_err());
        assert!(parse("magnet:?xt=urn:btih:zz").is_err());
        assert!(parse("magnet:?xt=urn:btih:zz23456789abcdef0123456789abcdef01234567").is_err());
        assert!(parse("magnet:?xt=urn:btmh:1220aa").is_err());
        assert_eq!(percent_decode("%zz%4"), b"%zz%4");
    }
}
