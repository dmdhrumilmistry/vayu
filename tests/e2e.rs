//! End-to-end tests against an in-process swarm: a minimal tracker and
//! seeders that speak just enough of the protocol to serve a torrent.

use sha1::{Digest, Sha1};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use vayu::session::{run, Config};

const PIECE: usize = 32 * 1024;

struct Fixture {
    info: Vec<u8>,
    info_hash: [u8; 20],
    data: Vec<u8>,
    files: Vec<(&'static str, usize)>,
}

/// Deterministic pseudo-random payload.
fn payload(len: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn fixture() -> Fixture {
    // File boundaries deliberately fall inside pieces; one file is empty.
    let files = vec![
        ("a.bin", 100_000),
        ("sub/empty", 0),
        ("sub/b.bin", 1_234_567),
        ("c.txt", 5),
    ];
    let data = payload(files.iter().map(|f| f.1).sum());
    let mut info = b"d5:filesl".to_vec();
    for (path, len) in &files {
        info.extend(format!("d6:lengthi{len}e4:pathl").bytes());
        for part in path.split('/') {
            info.extend(format!("{}:{part}", part.len()).bytes());
        }
        info.extend(b"ee");
    }
    info.extend(format!("e4:name4:demo12:piece lengthi{PIECE}e6:pieces").bytes());
    let hashes: Vec<u8> = data
        .chunks(PIECE)
        .flat_map(|p| Sha1::digest(p).to_vec())
        .collect();
    info.extend(format!("{}:", hashes.len()).bytes());
    info.extend(&hashes);
    info.push(b'e');
    let info_hash = Sha1::digest(&info).into();
    Fixture {
        info,
        info_hash,
        data,
        files,
    }
}

async fn read_msg(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len).await.ok()?;
    let mut body = vec![0u8; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut body).await.ok()?;
    Some(body)
}

fn msg(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut m = (payload.len() as u32 + 1).to_be_bytes().to_vec();
    m.push(id);
    m.extend(payload);
    m
}

/// Serves one leecher. A corrupt seeder flips a byte in every block.
async fn serve(
    mut s: TcpStream,
    fx: Arc<Fixture>,
    corrupt: bool,
    served: Arc<AtomicUsize>,
) -> Option<()> {
    let mut hs = [0u8; 68];
    s.read_exact(&mut hs).await.ok()?;
    assert_eq!(&hs[28..48], &fx.info_hash);
    hs[20..28].copy_from_slice(&[0, 0, 0, 0, 0, 0x10, 0, 0]);
    hs[48..].copy_from_slice(b"-TS0001-seederseeder");
    s.write_all(&hs).await.ok()?;

    let ext = format!(
        "d1:md11:ut_metadatai3ee13:metadata_sizei{}ee",
        fx.info.len()
    );
    let mut hello = msg(20, &[&[0u8][..], ext.as_bytes()].concat());
    let n_pieces = fx.data.len().div_ceil(PIECE);
    let mut bitfield = vec![0xffu8; n_pieces.div_ceil(8)];
    if !n_pieces.is_multiple_of(8) {
        *bitfield.last_mut().unwrap() = 0xff << (8 - n_pieces % 8);
    }
    hello.extend(msg(5, &bitfield));
    hello.extend(msg(1, &[]));
    s.write_all(&hello).await.ok()?;

    loop {
        let m = read_msg(&mut s).await?;
        match m.first() {
            Some(6) => {
                let field = |i: usize| u32::from_be_bytes(m[i..i + 4].try_into().unwrap()) as usize;
                let (index, begin, len) = (field(1), field(5), field(9));
                let start = index * PIECE + begin;
                let mut reply = m[1..9].to_vec();
                reply.extend(&fx.data[start..start + len]);
                if corrupt {
                    reply[8] ^= 0xff;
                }
                served.fetch_add(1, Ordering::Relaxed);
                s.write_all(&msg(7, &reply)).await.ok()?;
            }
            Some(20) if m[1] == 3 => {
                // "d8:msg_typei0e5:piecei<N>ee"
                let text = String::from_utf8_lossy(&m[2..]).into_owned();
                let piece: usize = text
                    .split("piecei")
                    .nth(1)?
                    .trim_end_matches('e')
                    .parse()
                    .ok()?;
                let chunk = fx.info.chunks(16384).nth(piece)?;
                let head = format!(
                    "d8:msg_typei1e5:piecei{piece}e10:total_sizei{}ee",
                    fx.info.len()
                );
                // Extension id 1 is what the client advertised for ut_metadata.
                let body = [&[1u8][..], head.as_bytes(), chunk].concat();
                s.write_all(&msg(20, &body)).await.ok()?;
            }
            _ => {}
        }
    }
}

async fn seeder(
    bind: &str,
    fx: Arc<Fixture>,
    corrupt: bool,
) -> Option<(SocketAddr, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind(bind).await.ok()?;
    let addr = listener.local_addr().unwrap();
    let served = Arc::new(AtomicUsize::new(0));
    let counter = served.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, fx.clone(), corrupt, counter.clone()));
        }
    });
    Some((addr, served))
}

/// An HTTP tracker that always answers with `peer` and records the last query.
async fn tracker(peer: SocketAddr) -> (String, Arc<std::sync::Mutex<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    let last = Arc::new(std::sync::Mutex::new(String::new()));
    let seen = last.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            let mut req = vec![0u8; 4096];
            let n = s.read(&mut req).await.unwrap_or(0);
            *seen.lock().unwrap() = String::from_utf8_lossy(&req[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_owned();
            let SocketAddr::V4(v4) = peer else {
                unreachable!()
            };
            let mut body = b"d8:intervali1800e5:peers6:".to_vec();
            body.extend(v4.ip().octets());
            body.extend(v4.port().to_be_bytes());
            body.push(b'e');
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(&[head.as_bytes(), &body].concat()).await;
        }
    });
    (url, last)
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vayu-e2e-{name}-{}", vayu::util::random_u32()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn assert_downloaded(dir: &Path, fx: &Fixture) {
    let mut offset = 0;
    for (path, len) in &fx.files {
        let got = std::fs::read(dir.join("demo").join(path)).unwrap();
        assert!(
            got == fx.data[offset..offset + len],
            "content mismatch in {path}"
        );
        offset += len;
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != "demo")
        .collect();
    assert!(
        leftovers.is_empty(),
        "unexpected files left behind: {leftovers:?}"
    );
}

fn config(source: String, dir: &Path) -> Config {
    Config {
        source,
        output: dir.to_path_buf(),
        dht: false,
        quiet: true,
        memory_mib: 1,
        ..Config::default()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn downloads_torrent_file_via_tracker_then_resumes() {
    let fx = Arc::new(fixture());
    let (seed, served) = seeder("127.0.0.1:0", fx.clone(), false).await.unwrap();
    let (url, last_query) = tracker(seed).await;
    let dir = temp_dir("file");
    let torrent = dir.join("demo.torrent");
    let mut bytes = format!("d8:announce{}:{url}4:info", url.len()).into_bytes();
    bytes.extend(&fx.info);
    bytes.push(b'e');
    std::fs::write(&torrent, &bytes).unwrap();

    let cfg = Config {
        allow_local: true,
        ..config(torrent.to_string_lossy().into_owned(), &dir)
    };
    let summary = run(cfg.clone()).await.unwrap();
    assert_eq!(summary.bytes, fx.data.len() as u64);
    std::fs::remove_file(&torrent).unwrap();
    assert_downloaded(&dir, &fx);

    // We told the tracker we never uploaded, and said goodbye instead of seeding.
    let query = last_query.lock().unwrap().clone();
    assert!(
        query.contains("uploaded=0") && query.contains("event=stopped") && query.contains("left=0"),
        "{query}"
    );

    // Running again finds everything on disk and downloads nothing.
    std::fs::write(&torrent, &bytes).unwrap();
    let before = served.load(Ordering::Relaxed);
    let summary = run(cfg.clone()).await.unwrap();
    assert_eq!(summary.bytes, 0);
    assert_eq!(served.load(Ordering::Relaxed), before);

    // Damage one piece: only that piece is fetched again.
    let victim = dir.join("demo/sub/b.bin");
    let mut content = std::fs::read(&victim).unwrap();
    content[500_000] ^= 1;
    std::fs::write(&victim, content).unwrap();
    let summary = run(cfg).await.unwrap();
    assert_eq!(summary.bytes, PIECE as u64);
    assert_eq!(served.load(Ordering::Relaxed), before + PIECE / 16384);
    std::fs::remove_file(&torrent).unwrap();
    assert_downloaded(&dir, &fx);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn magnet_link_survives_a_peer_sending_corrupt_data() {
    let fx = Arc::new(fixture());
    let (good, _) = seeder("127.0.0.1:0", fx.clone(), false).await.unwrap();
    // Peers are banned by IP address, so the corrupt seeder needs its own.
    // Systems without a second loopback address run the test without it.
    let bad = seeder("127.0.0.2:0", fx.clone(), true).await;
    let dir = temp_dir("magnet");
    let mut magnet = format!(
        "magnet:?xt=urn:btih:{}&dn=demo",
        vayu::util::hex(&fx.info_hash)
    );
    if let Some((bad, _)) = &bad {
        magnet.push_str(&format!("&x.pe={bad}"));
    }
    magnet.push_str(&format!("&x.pe={good}"));

    // Explicitly named peers are trusted even though they are on loopback.
    let summary = run(config(magnet, &dir)).await.unwrap();
    assert_eq!(summary.name, "demo");
    assert_downloaded(&dir, &fx);
    if let Some((_, bad_served)) = bad {
        assert!(
            bad_served.load(Ordering::Relaxed) > 0,
            "the corrupt seeder should have been used"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn local_peers_from_trackers_are_refused_by_default() {
    let fx = Arc::new(fixture());
    let (seed, served) = seeder("127.0.0.1:0", fx.clone(), false).await.unwrap();
    let (url, _) = tracker(seed).await;
    let dir = temp_dir("refuse");
    let torrent = dir.join("demo.torrent");
    let mut bytes = format!("d8:announce{}:{url}4:info", url.len()).into_bytes();
    bytes.extend(&fx.info);
    bytes.push(b'e');
    std::fs::write(&torrent, &bytes).unwrap();

    let cfg = config(torrent.to_string_lossy().into_owned(), &dir);
    let attempt = tokio::time::timeout(std::time::Duration::from_secs(3), run(cfg)).await;
    assert!(
        attempt.is_err(),
        "download must not proceed through a loopback peer"
    );
    assert_eq!(served.load(Ordering::Relaxed), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

fn compact(peer: SocketAddr) -> Vec<u8> {
    let SocketAddr::V4(v4) = peer else {
        unreachable!()
    };
    [&v4.ip().octets()[..], &v4.port().to_be_bytes()].concat()
}

/// A UDP tracker (BEP 15) that always answers with `peer`.
async fn udp_tracker(peer: SocketAddr) -> String {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("udp://{}/announce", sock.local_addr().unwrap());
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let connection_id = 0x1122_3344_5566_7788u64.to_be_bytes();
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            let (action, tid) = (buf[11], buf[12..16].to_vec());
            let mut reply = vec![0, 0, 0, action];
            reply.extend(&tid);
            if action == 0 {
                assert_eq!((n, &buf[..8]), (16, &0x0417_2710_1980u64.to_be_bytes()[..]));
                reply.extend(connection_id);
            } else {
                assert_eq!((n, &buf[..8]), (98, &connection_id[..]));
                assert_eq!(buf[72..80], [0u8; 8], "uploaded must always be zero");
                reply.extend([0, 0, 7, 8, 0, 0, 0, 0, 0, 0, 0, 1]); // interval, leechers, seeders
                reply.extend(compact(peer));
            }
            let _ = sock.send_to(&reply, from).await;
        }
    });
    url
}

/// A DHT node that answers every get_peers query with `peer`.
async fn dht_node(peer: SocketAddr, expect_hash: [u8; 20]) -> String {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            let query = &buf[..n];
            let find = |needle: &[u8]| query.windows(needle.len()).position(|w| w == needle);
            assert!(
                find(b"9:get_peers").is_some() && find(b"2:roi1e").is_some(),
                "read-only get_peers expected"
            );
            let hash_at = find(b"9:info_hash20:").unwrap() + 14;
            assert_eq!(query[hash_at..hash_at + 20], expect_hash);
            let tid_at = find(b"1:t2:").unwrap() + 5;
            let mut reply = b"d1:rd2:id20:abcdefghij01234567896:valuesl6:".to_vec();
            reply.extend(compact(peer));
            reply.extend(b"ee1:t2:");
            reply.extend(&query[tid_at..tid_at + 2]);
            reply.extend(b"1:y1:re");
            let _ = sock.send_to(&reply, from).await;
        }
    });
    addr
}

#[tokio::test(flavor = "current_thread")]
async fn finds_peers_through_a_udp_tracker() {
    let fx = Arc::new(fixture());
    let (seed, _) = seeder("127.0.0.1:0", fx.clone(), false).await.unwrap();
    let url = udp_tracker(seed).await;
    let dir = temp_dir("udp");
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&tr={url}",
        vayu::util::hex(&fx.info_hash)
    );
    let cfg = Config {
        allow_local: true,
        ..config(magnet, &dir)
    };
    run(cfg).await.unwrap();
    assert_downloaded(&dir, &fx);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn finds_peers_through_the_dht() {
    let fx = Arc::new(fixture());
    let (seed, _) = seeder("127.0.0.1:0", fx.clone(), false).await.unwrap();
    let node = dht_node(seed, fx.info_hash).await;
    let dir = temp_dir("dht");
    let magnet = format!("magnet:?xt=urn:btih:{}", vayu::util::hex(&fx.info_hash));
    let cfg = Config {
        allow_local: true,
        dht: true,
        dht_nodes: vec![node],
        ..config(magnet, &dir)
    };
    run(cfg).await.unwrap();
    assert_downloaded(&dir, &fx);
    std::fs::remove_dir_all(dir).unwrap();
}
