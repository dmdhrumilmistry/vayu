//! Tracker announces over HTTP(S) (BEP 3, BEP 23) and UDP (BEP 15).

use crate::bencode::{self, Value};
use crate::error::{bail, Error, Result};
use crate::util::{compact_v4, compact_v6, lock, random_u32, usable_addr};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::{mpsc, Semaphore};
use tokio::time::{sleep, timeout};

const MAX_PEERS_PER_ANNOUNCE: usize = 500;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HTTP_RESPONSE: u64 = 1 << 20;
const MIN_INTERVAL: u64 = 60;
const MAX_INTERVAL: u64 = 1800;

/// State shared by everything that looks for peers.
pub struct Swarm {
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
    /// Port reported to trackers. Nothing listens on it.
    pub port: u16,
    pub downloaded: AtomicU64,
    pub left: AtomicU64,
    pub n_peers: AtomicUsize,
    /// Connection limit; adjustable while the download runs.
    pub max_peers: AtomicUsize,
    pub allow_local: bool,
    /// DHT nodes used to enter the network.
    pub dht_nodes: Vec<String>,
    /// Trackers that accepted an announce; they get a "stopped" on exit.
    pub announced: Mutex<Vec<String>>,
}

impl Swarm {
    pub fn starving(&self) -> bool {
        self.n_peers.load(Ordering::Relaxed) < self.max_peers.load(Ordering::Relaxed) / 2
    }
}

/// Limits blocking network helpers (DNS, HTTP) across every download in the
/// process, so they can never starve the threads that hash and write pieces.
pub fn net() -> &'static Semaphore {
    static NET: OnceLock<Semaphore> = OnceLock::new();
    NET.get_or_init(|| Semaphore::new(2))
}

#[derive(Clone, Copy, PartialEq)]
pub enum Event {
    None,
    Started,
    Stopped,
}

pub struct Announce {
    pub peers: Vec<SocketAddr>,
    pub interval: u64,
}

fn url_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// Extracts `host:port` from a tracker URL.
fn host_port(url: &str) -> Result<String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| Error::from("tracker: invalid URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        bail!("tracker: invalid URL");
    }
    let has_port = match authority.rfind(':') {
        Some(i) => !authority[i..].contains(']') && authority[i + 1..].parse::<u16>().is_ok(),
        None => false,
    };
    Ok(match (has_port, scheme) {
        (true, _) => authority.to_owned(),
        (false, "https") => format!("{authority}:443"),
        (false, "http") => format!("{authority}:80"),
        _ => bail!("tracker: URL has no port"),
    })
}

async fn resolve(host_port: &str) -> Result<Vec<SocketAddr>> {
    let _permit = net().acquire().await;
    let addrs: Vec<SocketAddr> = timeout(Duration::from_secs(10), lookup_host(host_port))
        .await??
        .collect();
    Ok(addrs)
}

fn check_tracker_addrs(sw: &Swarm, addrs: &[SocketAddr]) -> Result<()> {
    if addrs.iter().any(|a| !usable_addr(a, sw.allow_local)) {
        bail!("tracker: resolves to a local address (use --allow-local to permit)");
    }
    Ok(())
}

fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .max_redirects(3)
            .user_agent(concat!("vayu/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

fn parse_http_response(body: &[u8]) -> Result<Announce> {
    let (v, _) = bencode::decode_prefix(body)?;
    if let Some(reason) = v.bytes(b"failure reason") {
        bail!("tracker: {}", String::from_utf8_lossy(reason));
    }
    let mut peers = Vec::new();
    match v.get(b"peers") {
        Some(Value::Bytes(b)) => peers.extend(compact_v4(b, MAX_PEERS_PER_ANNOUNCE)),
        Some(Value::List(list)) => {
            for p in list.iter().take(MAX_PEERS_PER_ANNOUNCE) {
                let ip = p.bytes(b"ip").and_then(|b| std::str::from_utf8(b).ok());
                let ip = ip.and_then(|s| s.parse::<IpAddr>().ok());
                if let (Some(ip), Some(port @ 1..=65535)) = (ip, p.int(b"port")) {
                    peers.push(SocketAddr::new(ip, port as u16));
                }
            }
        }
        _ => {}
    }
    if let Some(b) = v.bytes(b"peers6") {
        peers.extend(compact_v6(b, MAX_PEERS_PER_ANNOUNCE));
    }
    Ok(Announce {
        peers,
        interval: v.int(b"interval").unwrap_or(MAX_INTERVAL as i64).max(0) as u64,
    })
}

async fn http_announce(url: &str, sw: &Swarm, event: Event) -> Result<Announce> {
    // Refuse trackers that point at the local network. If the name cannot be
    // resolved here (for example behind a proxy) the HTTP client decides.
    if let Ok(addrs) = resolve(&host_port(url)?).await {
        check_tracker_addrs(sw, &addrs)?;
    }
    let event = match event {
        Event::None => "",
        Event::Started => "&event=started",
        Event::Stopped => "&event=stopped",
    };
    let full = format!(
        "{url}{}info_hash={}&peer_id={}&port={}&uploaded=0&downloaded={}&left={}&compact=1&numwant=200{event}",
        if url.contains('?') { '&' } else { '?' },
        url_encode(&sw.info_hash),
        url_encode(&sw.peer_id),
        sw.port,
        sw.downloaded.load(Ordering::Relaxed),
        sw.left.load(Ordering::Relaxed),
    );
    let _permit = net().acquire().await;
    let body = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let mut response = http_agent()
            .get(&full)
            .call()
            .map_err(|e| Error(format!("tracker: {e}")))?;
        response
            .body_mut()
            .with_config()
            .limit(MAX_HTTP_RESPONSE)
            .read_to_vec()
            .map_err(|e| Error(format!("tracker: {e}")))
    })
    .await
    .map_err(|e| Error(e.to_string()))??;
    parse_http_response(&body)
}

/// Sends `packet` and waits for a reply carrying the same transaction id.
async fn udp_exchange(
    sock: &UdpSocket,
    packet: &[u8],
    tid: u32,
    min_len: usize,
) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; 8 + 12 + 18 * MAX_PEERS_PER_ANNOUNCE];
    for attempt in 1..=2u64 {
        sock.send(packet).await?;
        let Ok(Ok(n)) = timeout(Duration::from_secs(6 * attempt), sock.recv(&mut buf)).await else {
            continue;
        };
        if n < 8 || u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) != tid {
            continue;
        }
        if buf[..4] == [0, 0, 0, 3] {
            bail!("tracker: {}", String::from_utf8_lossy(&buf[8..n]));
        }
        if n >= min_len {
            buf.truncate(n);
            return Ok(buf);
        }
    }
    bail!("tracker: no response")
}

async fn udp_announce(url: &str, sw: &Swarm, event: Event) -> Result<Announce> {
    let addrs = resolve(&host_port(url)?).await?;
    check_tracker_addrs(sw, &addrs)?;
    let Some(addr) = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
    else {
        bail!("tracker: host not found");
    };
    let sock = UdpSocket::bind(if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    sock.connect(addr).await?;

    let tid = random_u32();
    let mut packet = Vec::with_capacity(98);
    packet.extend_from_slice(&0x0417_2710_1980u64.to_be_bytes());
    packet.extend_from_slice(&0u32.to_be_bytes());
    packet.extend_from_slice(&tid.to_be_bytes());
    let reply = udp_exchange(&sock, &packet, tid, 16).await?;
    if reply[..4] != [0, 0, 0, 0] {
        bail!("tracker: unexpected reply");
    }

    let tid = random_u32();
    packet.clear();
    packet.extend_from_slice(&reply[8..16]); // connection id
    packet.extend_from_slice(&1u32.to_be_bytes());
    packet.extend_from_slice(&tid.to_be_bytes());
    packet.extend_from_slice(&sw.info_hash);
    packet.extend_from_slice(&sw.peer_id);
    packet.extend_from_slice(&sw.downloaded.load(Ordering::Relaxed).to_be_bytes());
    packet.extend_from_slice(&sw.left.load(Ordering::Relaxed).to_be_bytes());
    packet.extend_from_slice(&0u64.to_be_bytes()); // uploaded
    let event: u32 = match event {
        Event::None => 0,
        Event::Started => 2,
        Event::Stopped => 3,
    };
    packet.extend_from_slice(&event.to_be_bytes());
    packet.extend_from_slice(&0u32.to_be_bytes()); // ip: let the tracker decide
    packet.extend_from_slice(&random_u32().to_be_bytes()); // key
    packet.extend_from_slice(&(-1i32).to_be_bytes()); // num_want
    packet.extend_from_slice(&sw.port.to_be_bytes());
    let reply = udp_exchange(&sock, &packet, tid, 20).await?;
    if reply[..4] != [0, 0, 0, 1] {
        bail!("tracker: unexpected reply");
    }
    let interval = u32::from_be_bytes([reply[8], reply[9], reply[10], reply[11]]) as u64;
    let peers = if addr.is_ipv4() {
        compact_v4(&reply[20..], MAX_PEERS_PER_ANNOUNCE).collect()
    } else {
        compact_v6(&reply[20..], MAX_PEERS_PER_ANNOUNCE).collect()
    };
    Ok(Announce { peers, interval })
}

pub async fn announce(url: &str, sw: &Swarm, event: Event) -> Result<Announce> {
    if url.starts_with("udp://") {
        udp_announce(url, sw, event).await
    } else {
        http_announce(url, sw, event).await
    }
}

/// Announces to one tracker for the lifetime of the download, feeding peers into `tx`.
pub async fn run(url: String, sw: Arc<Swarm>, tx: mpsc::Sender<SocketAddr>) {
    let mut event = Event::Started;
    let mut failures = 0u64;
    loop {
        match timeout(Duration::from_secs(45), announce(&url, &sw, event)).await {
            Ok(Ok(a)) => {
                if event == Event::Started {
                    lock(&sw.announced).push(url.clone());
                }
                event = Event::None;
                failures = 0;
                for peer in a.peers {
                    if tx.send(peer).await.is_err() {
                        return;
                    }
                }
                // Come back sooner while we are short of peers.
                let interval = a.interval.clamp(MIN_INTERVAL, MAX_INTERVAL);
                let mut waited = 0;
                while waited < interval && !(waited >= MIN_INTERVAL * 2 && sw.starving()) {
                    sleep(Duration::from_secs(15)).await;
                    waited += 15;
                }
            }
            _ => {
                failures += 1;
                if failures >= 6 {
                    return;
                }
                sleep(Duration::from_secs(20 * failures * failures)).await;
            }
        }
    }
}

/// Best-effort "stopped" announce so trackers forget us immediately.
pub async fn stop(sw: Arc<Swarm>) {
    let urls = std::mem::take(&mut *lock(&sw.announced));
    let mut tasks = tokio::task::JoinSet::new();
    for url in urls {
        let sw = sw.clone();
        tasks.spawn(async move {
            let _ = announce(&url, &sw, Event::Stopped).await;
        });
    }
    let _ = timeout(Duration::from_secs(3), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_host_and_port() {
        assert_eq!(
            host_port("udp://t.example:1337/announce").unwrap(),
            "t.example:1337"
        );
        assert_eq!(
            host_port("http://t.example/announce?x=1").unwrap(),
            "t.example:80"
        );
        assert_eq!(host_port("https://t.example").unwrap(), "t.example:443");
        assert_eq!(host_port("http://[::1]:8080/a").unwrap(), "[::1]:8080");
        assert_eq!(
            host_port("https://[2001:db8::1]/a").unwrap(),
            "[2001:db8::1]:443"
        );
        assert!(host_port("udp://t.example/announce").is_err());
        assert!(host_port("http://user@t.example/").is_err());
        assert!(host_port("nonsense").is_err());
    }

    #[test]
    fn parses_http_responses() {
        let a = parse_http_response(b"d8:intervali900e5:peers6:\x01\x02\x03\x04\x1a\xe1e").unwrap();
        assert_eq!((a.interval, a.peers.len()), (900, 1));
        let a = parse_http_response(b"d5:peersld2:ip7:1.2.3.44:porti80eed2:ip3:bad4:porti80eeee")
            .unwrap();
        assert_eq!(a.peers, vec!["1.2.3.4:80".parse().unwrap()]);
        assert!(parse_http_response(b"d14:failure reason4:nopee").is_err());
        assert!(parse_http_response(b"<html>").is_err());
    }

    #[test]
    fn encodes_binary_query_values() {
        assert_eq!(url_encode(&[b'a', 0x00, 0xff, b' ', b'~']), "a%00%FF%20~");
    }
}
