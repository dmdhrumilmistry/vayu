//! Small shared helpers: randomness, hex, address filtering, formatting.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, MutexGuard};

/// Locks a mutex, recovering the data if another thread panicked while holding it.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Fills `buf` from the operating system's CSPRNG.
pub fn random_bytes(buf: &mut [u8]) {
    getrandom::fill(buf).expect("operating system random number generator unavailable");
}

pub fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    random_bytes(&mut b);
    u32::from_le_bytes(b)
}

/// Tiny xorshift generator for non-security decisions (piece selection order).
pub struct Rng(u64);

impl Rng {
    pub fn new() -> Self {
        let mut b = [0u8; 8];
        random_bytes(&mut b);
        Rng(u64::from_le_bytes(b) | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

impl Default for Rng {
    fn default() -> Self {
        Self::new()
    }
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn v4_is_local(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // carrier-grade NAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // protocol assignments
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking
        || o[0] >= 240 // reserved
}

fn v6_is_local(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    ip.is_loopback()
        || (s[0] & 0xfe00) == 0xfc00 // unique local
        || (s[0] & 0xffc0) == 0xfe80 // link local
}

/// Decides whether we are willing to open a connection to `addr`.
///
/// Unless `allow_local` is set, loopback, private and other non-routable
/// ranges are refused so a torrent, tracker or peer cannot steer this client
/// into probing services on the local machine or network.
pub fn usable_addr(addr: &SocketAddr, allow_local: bool) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(ip) => {
            !(ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast())
                && (allow_local || !v4_is_local(ip))
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return usable_addr(&SocketAddr::new(IpAddr::V4(v4), addr.port()), allow_local);
            }
            !(ip.is_unspecified() || ip.is_multicast()) && (allow_local || !v6_is_local(ip))
        }
    }
}

/// Parses compact IPv4 peer entries (4 byte address + 2 byte port).
pub fn compact_v4(data: &[u8], limit: usize) -> impl Iterator<Item = SocketAddr> + '_ {
    data.as_chunks::<6>().0.iter().take(limit).map(|c| {
        SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(c[0], c[1], c[2], c[3])),
            u16::from_be_bytes([c[4], c[5]]),
        )
    })
}

/// Parses compact IPv6 peer entries (16 byte address + 2 byte port).
pub fn compact_v6(data: &[u8], limit: usize) -> impl Iterator<Item = SocketAddr> + '_ {
    data.as_chunks::<18>().0.iter().take(limit).map(|c| {
        let mut ip = [0u8; 16];
        ip.copy_from_slice(&c[..16]);
        SocketAddr::new(
            IpAddr::V6(Ipv6Addr::from(ip)),
            u16::from_be_bytes([c[16], c[17]]),
        )
    })
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.2} {}", UNITS[unit])
    }
}

pub fn human_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else if m > 0 {
        format!("{m}m{s:02}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_local_addresses() {
        let no = [
            "127.0.0.1:80",
            "10.0.0.1:80",
            "192.168.1.1:80",
            "169.254.1.1:80",
            "0.0.0.0:80",
            "224.0.0.1:80",
            "100.64.0.1:80",
            "[::1]:80",
            "[fe80::1]:80",
            "[fd00::1]:80",
            "[::ffff:10.0.0.1]:80",
            "8.8.8.8:0",
            "255.255.255.255:1",
        ];
        for a in no {
            assert!(!usable_addr(&a.parse().unwrap(), false), "{a}");
        }
        for a in ["8.8.8.8:6881", "[2001:4860:4860::8888]:6881"] {
            assert!(usable_addr(&a.parse().unwrap(), false), "{a}");
        }
        assert!(usable_addr(&"127.0.0.1:80".parse().unwrap(), true));
        assert!(!usable_addr(&"0.0.0.0:80".parse().unwrap(), true));
    }

    #[test]
    fn compact_parsing() {
        let v: Vec<_> = compact_v4(&[1, 2, 3, 4, 0x1a, 0xe1, 9], 10).collect();
        assert_eq!(v, vec!["1.2.3.4:6881".parse().unwrap()]);
    }
}
