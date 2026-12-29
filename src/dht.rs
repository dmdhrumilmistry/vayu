//! Minimal read-only mainline DHT client (BEP 5, BEP 43).
//!
//! It only performs `get_peers` lookups. It never answers queries and never
//! announces itself, so it holds no routing table between lookups.

use crate::bencode::{self, Value};
use crate::tracker::Swarm;
use crate::util::{compact_v4, random_bytes, usable_addr};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

pub const BOOTSTRAP: [&str; 4] = [
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.libtorrent.org:25401",
];
/// Queries in flight at once.
const ALPHA: usize = 8;
/// The lookup converges once the closest nodes have all answered.
const CLOSEST: usize = 24;
const MAX_NODES: usize = 512;
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(PartialEq)]
enum NodeState {
    New,
    Queried(Instant),
    Responded,
}

struct Node {
    distance: [u8; 20],
    addr: SocketAddr,
    state: NodeState,
}

fn distance(a: &[u8], b: &[u8; 20]) -> [u8; 20] {
    core::array::from_fn(|i| a[i] ^ b[i])
}

async fn lookup(sock: &UdpSocket, sw: &Swarm, tx: &mpsc::Sender<SocketAddr>) {
    let mut our_id = [0u8; 20];
    random_bytes(&mut our_id);
    let mut query = Vec::with_capacity(100);
    query.extend_from_slice(b"d1:ad2:id20:");
    query.extend_from_slice(&our_id);
    query.extend_from_slice(b"9:info_hash20:");
    query.extend_from_slice(&sw.info_hash);
    query.extend_from_slice(b"e1:q9:get_peers2:roi1e1:t2:");
    let tid_at = query.len();
    query.extend_from_slice(b"\x00\x001:y1:qe");

    let mut nodes: Vec<Node> = Vec::new();
    let mut seen: HashSet<SocketAddr> = HashSet::new();
    for host in &sw.dht_nodes {
        let resolved = {
            let _permit = crate::tracker::net().acquire().await;
            timeout(Duration::from_secs(5), lookup_host(host)).await
        };
        if let Ok(Ok(addrs)) = resolved {
            for addr in addrs.filter(|a| a.is_ipv4()) {
                if seen.insert(addr) {
                    nodes.push(Node {
                        distance: [0xff; 20],
                        addr,
                        state: NodeState::New,
                    });
                }
            }
        }
    }

    let mut pending: HashMap<u16, SocketAddr> = HashMap::new();
    let mut next_tid: u16 = 0;
    let mut buf = vec![0u8; 8192];
    let deadline = Instant::now() + LOOKUP_TIMEOUT;

    while Instant::now() < deadline {
        // Forget nodes that did not answer in time.
        nodes
            .retain(|n| !matches!(n.state, NodeState::Queried(at) if at.elapsed() > QUERY_TIMEOUT));
        let mut in_flight = nodes
            .iter()
            .filter(|n| matches!(n.state, NodeState::Queried(_)))
            .count();
        for node in nodes.iter_mut().take(CLOSEST) {
            if in_flight >= ALPHA {
                break;
            }
            if node.state == NodeState::New {
                next_tid = next_tid.wrapping_add(1);
                query[tid_at..tid_at + 2].copy_from_slice(&next_tid.to_be_bytes());
                let _ = sock.send_to(&query, node.addr).await;
                pending.insert(next_tid, node.addr);
                node.state = NodeState::Queried(Instant::now());
                in_flight += 1;
            }
        }
        if in_flight == 0 {
            break; // converged, or ran out of nodes
        }

        let Ok(Ok((n, from))) = timeout(Duration::from_millis(250), sock.recv_from(&mut buf)).await
        else {
            continue;
        };
        let Ok(msg) = bencode::decode(&buf[..n]) else {
            continue;
        };
        // Only accept answers to our own queries, from the node we asked.
        let tid = match msg.bytes(b"t") {
            Some(t) if t.len() == 2 => u16::from_be_bytes([t[0], t[1]]),
            _ => continue,
        };
        if pending.get(&tid) != Some(&from) {
            continue;
        }
        pending.remove(&tid);
        let Some(node) = nodes.iter_mut().find(|n| n.addr == from) else {
            continue;
        };
        node.state = NodeState::Responded;
        let Some(reply) = msg.get(b"r") else {
            continue; // an error reply: nothing to learn from this node
        };
        if let Some(id) = reply.bytes(b"id").filter(|id| id.len() == 20) {
            node.distance = distance(id, &sw.info_hash);
        }
        if let Some(values) = reply.get(b"values").and_then(Value::as_list) {
            for v in values.iter().take(200) {
                for peer in compact_v4(v.as_bytes().unwrap_or(&[]), 1) {
                    let _ = tx.try_send(peer);
                }
            }
        }
        for entry in reply
            .bytes(b"nodes")
            .unwrap_or(&[])
            .as_chunks::<26>()
            .0
            .iter()
            .take(16)
        {
            let Some(addr) = compact_v4(&entry[20..], 1).next() else {
                continue;
            };
            if usable_addr(&addr, sw.allow_local) && seen.len() < 8 * MAX_NODES && seen.insert(addr)
            {
                nodes.push(Node {
                    distance: distance(&entry[..20], &sw.info_hash),
                    addr,
                    state: NodeState::New,
                });
            }
        }
        nodes.sort_by_key(|n| n.distance);
        nodes.truncate(MAX_NODES);
    }
}

/// Repeats lookups for the lifetime of the download, more often while short of peers.
pub async fn run(sw: Arc<Swarm>, tx: mpsc::Sender<SocketAddr>) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        return;
    };
    loop {
        lookup(&sock, &sw, &tx).await;
        if tx.is_closed() {
            return;
        }
        let mut waited = 0;
        while waited < 600 && !(waited >= 60 && sw.starving()) {
            sleep(Duration::from_secs(15)).await;
            waited += 15;
        }
    }
}
