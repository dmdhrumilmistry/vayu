//! Orchestrates one download from start to finish.

use crate::bitfield::Bitfield;
use crate::error::{bail, Error, Result};
use crate::metainfo::{self, Info};
use crate::picker::State;
use crate::storage::Storage;
use crate::tracker::Swarm;
use crate::util::{hex, human_bytes, human_duration, lock, random_bytes, usable_addr};
use crate::{dht, magnet, peer, tracker};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{IsTerminal, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::task::JoinSet;

pub const INTERRUPTED: &str = "interrupted";

/// How long to wait before reconnecting to an address we already tried.
const RETRY_AFTER: Duration = Duration::from_secs(120);
const MAX_CANDIDATES: usize = 2000;
const METADATA_CONNECTIONS: usize = 24;
const RESUME_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct Config {
    /// Path to a `.torrent` file, or a magnet link.
    pub source: String,
    pub output: PathBuf,
    pub max_peers: usize,
    /// Memory budget for pieces being assembled, in MiB.
    pub memory_mib: usize,
    pub dht: bool,
    /// Permit connections to loopback and private addresses.
    pub allow_local: bool,
    pub sequential: bool,
    /// Port reported to trackers; nothing listens on it.
    pub announce_port: u16,
    pub quiet: bool,
    /// Extra peers to try, exempt from the local-address filter.
    pub peers: Vec<SocketAddr>,
    /// DHT bootstrap nodes (`host:port`); empty selects the built-in defaults.
    pub dht_nodes: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            source: String::new(),
            output: PathBuf::from("."),
            max_peers: 50,
            memory_mib: 64,
            dht: true,
            allow_local: false,
            sequential: false,
            announce_port: 6881,
            quiet: false,
            peers: Vec::new(),
            dht_nodes: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub struct Summary {
    pub name: String,
    pub bytes: u64,
    pub elapsed: Duration,
    pub root: PathBuf,
}

/// Everything a peer connection needs, shared behind an `Arc`.
pub struct Ctx {
    pub info: Info,
    pub info_hash: [u8; 20],
    pub peer_id: [u8; 20],
    pub state: Mutex<State>,
    pub storage: Mutex<Storage>,
    /// Payload bytes received, including data later discarded.
    pub received: AtomicU64,
    pub hash_failures: AtomicU64,
    pub peer_tx: mpsc::Sender<SocketAddr>,
    /// Wakes the main loop when something noteworthy happens.
    pub wake: Notify,
    /// Whether peer exchange is permitted (not for private torrents).
    pub pex: bool,
}

impl Ctx {
    /// Hashes a completed piece and writes it to disk on a worker thread.
    /// Data reaches the disk only after its SHA-1 matches the torrent.
    pub fn verify(self: &Arc<Self>, index: u32, buf: Vec<u8>, contributors: Vec<IpAddr>) {
        let ctx = self.clone();
        tokio::spawn(async move {
            let worker = ctx.clone();
            let result = tokio::task::spawn_blocking(move || {
                let ok = Sha1::digest(&buf)[..] == *worker.info.piece_hash(index as usize);
                let written = if ok {
                    let offset = index as u64 * worker.info.piece_length as u64;
                    lock(&worker.storage).write(offset, &buf)
                } else {
                    Ok(())
                };
                (buf, ok, written)
            })
            .await;
            let mut st = lock(&ctx.state);
            match result {
                Ok((buf, ok, written)) => {
                    if !ok {
                        ctx.hash_failures.fetch_add(1, Ordering::Relaxed);
                    }
                    match written {
                        Ok(()) => st.finish_piece(index, buf, ok, &contributors),
                        Err(e) => {
                            st.fatal = Some(format!("writing to disk failed: {e}"));
                            st.finish_piece(index, buf, false, &[]);
                        }
                    }
                }
                Err(e) => st.fatal = Some(format!("verification worker failed: {e}")),
            }
            drop(st);
            ctx.wake.notify_one();
        });
    }
}

/// Set once the user presses Ctrl-C.
struct Interrupt {
    flag: AtomicBool,
    notify: Notify,
}

struct Status {
    enabled: bool,
    tty: bool,
    last_line: Option<Instant>,
}

impl Status {
    /// A transient progress line: redrawn in place on a terminal, throttled otherwise.
    fn progress(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        let mut err = std::io::stderr().lock();
        if self.tty {
            let _ = write!(err, "\r{text:<78}");
            let _ = err.flush();
        } else if self
            .last_line
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(10))
        {
            self.last_line = Some(Instant::now());
            let _ = writeln!(err, "{text}");
        }
    }

    /// A permanent line.
    fn line(&mut self, text: &str) {
        if !self.enabled {
            return;
        }
        let mut err = std::io::stderr().lock();
        if self.tty {
            let _ = writeln!(err, "\r{text:<78}");
        } else {
            let _ = writeln!(err, "{text}");
        }
    }
}

fn save_resume(path: &Path, have: &Bitfield) {
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, have.to_wire()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Tracks which addresses are worth a connection attempt.
struct Candidates {
    queue: VecDeque<SocketAddr>,
    tried: HashMap<SocketAddr, Instant>,
    allow_local: bool,
}

impl Candidates {
    fn offer(&mut self, addr: SocketAddr, trusted: bool) {
        if !(trusted || usable_addr(&addr, self.allow_local)) || self.queue.len() >= MAX_CANDIDATES
        {
            return;
        }
        if self
            .tried
            .get(&addr)
            .is_some_and(|at| at.elapsed() < RETRY_AFTER)
        {
            return;
        }
        if self.tried.len() > 20_000 {
            self.tried.clear();
        }
        self.tried.insert(addr, Instant::now());
        self.queue.push_back(addr);
    }
}

/// Fetches the info dictionary for a magnet link from whichever peer answers first.
async fn fetch_metadata(
    swarm: &Swarm,
    rx: &mut mpsc::Receiver<SocketAddr>,
    known: &mut Vec<SocketAddr>,
    trusted: &[SocketAddr],
    intr: &Interrupt,
    status: &mut Status,
) -> Result<Vec<u8>> {
    let mut queue: VecDeque<SocketAddr> = known.iter().copied().collect();
    let mut seen: HashSet<SocketAddr> = queue.iter().copied().collect();
    let mut tasks = JoinSet::new();
    let mut tried = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    loop {
        while tasks.len() < METADATA_CONNECTIONS {
            let Some(addr) = queue.pop_front() else { break };
            tasks.spawn(peer::fetch_metadata(addr, swarm.info_hash, swarm.peer_id));
            tried += 1;
        }
        tokio::select! {
            Some(addr) = rx.recv() => {
                let ok = trusted.contains(&addr) || usable_addr(&addr, swarm.allow_local);
                if ok && seen.len() < MAX_CANDIDATES && seen.insert(addr) {
                    queue.push_back(addr);
                    known.push(addr);
                }
            }
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(Ok(meta)) = result {
                    return Ok(meta);
                }
            }
            _ = tick.tick() => {
                status.progress(&format!("Fetching metadata... {tried} peers tried, {} found", seen.len()));
            }
            _ = intr.notify.notified() => bail!("{INTERRUPTED}"),
        }
    }
}

fn new_peer_id() -> [u8; 20] {
    const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut id = *b"-VY0010-------------";
    let mut random = [0u8; 12];
    random_bytes(&mut random);
    for (slot, r) in id[8..].iter_mut().zip(random) {
        *slot = CHARS[r as usize % CHARS.len()];
    }
    id
}

/// Downloads the torrent described by `cfg`, returning once every piece is
/// verified on disk. Nothing is uploaded at any point.
pub async fn run(cfg: Config) -> Result<Summary> {
    let started = Instant::now();
    let mut status = Status {
        enabled: !cfg.quiet,
        tty: std::io::stderr().is_terminal(),
        last_line: None,
    };

    let mut trusted = cfg.peers.clone();
    let (info_hash, trackers, mut info) = if cfg.source.starts_with("magnet:") {
        let m = magnet::parse(&cfg.source)?;
        trusted.extend(&m.peers);
        (m.info_hash, m.trackers, None)
    } else {
        let size = std::fs::metadata(&cfg.source)
            .map_err(|e| Error(format!("cannot read {}: {e}", cfg.source)))?
            .len();
        if size > metainfo::MAX_TORRENT_SIZE as u64 {
            bail!("torrent: file too large");
        }
        let t = metainfo::parse_torrent(&std::fs::read(&cfg.source)?)?;
        (t.info_hash, t.trackers, Some(t.info))
    };

    let swarm = Arc::new(Swarm {
        info_hash,
        peer_id: new_peer_id(),
        port: cfg.announce_port,
        downloaded: AtomicU64::new(0),
        left: AtomicU64::new(info.as_ref().map_or(i64::MAX as u64, |i| i.total_length)),
        n_peers: Default::default(),
        max_peers: cfg.max_peers,
        allow_local: cfg.allow_local,
        dht_nodes: if cfg.dht_nodes.is_empty() {
            dht::BOOTSTRAP.iter().map(|s| s.to_string()).collect()
        } else {
            cfg.dht_nodes.clone()
        },
        net: Semaphore::new(2),
        announced: Mutex::new(Vec::new()),
    });

    let intr = Arc::new(Interrupt {
        flag: AtomicBool::new(false),
        notify: Notify::new(),
    });
    // Peer discovery runs in the background and is cancelled when `background` drops.
    let mut background = JoinSet::new();
    {
        let intr = intr.clone();
        background.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                intr.flag.store(true, Ordering::Relaxed);
                intr.notify.notify_one();
            }
        });
    }
    let (tx, mut rx) = mpsc::channel::<SocketAddr>(2048);
    for url in trackers {
        background.spawn(tracker::run(url, swarm.clone(), tx.clone()));
    }
    let private = info.as_ref().is_some_and(|i| i.private);
    let dht_task =
        (cfg.dht && !private).then(|| background.spawn(dht::run(swarm.clone(), tx.clone())));

    let mut known = trusted.clone();
    let info = match info.take() {
        Some(info) => info,
        None => {
            let raw =
                fetch_metadata(&swarm, &mut rx, &mut known, &trusted, &intr, &mut status).await?;
            Info::parse(&raw)?
        }
    };
    if info.private {
        // Private torrents must only use their own trackers.
        if let Some(task) = &dht_task {
            task.abort();
        }
    }
    status.line(&format!(
        "{}  ({}, {} pieces, {} file{})",
        info.name,
        human_bytes(info.total_length),
        info.n_pieces(),
        info.files.iter().filter(|f| !f.pad).count(),
        if info.files.len() == 1 { "" } else { "s" },
    ));

    // Resume: only pieces that hash correctly are trusted, never the resume file itself.
    let n_pieces = info.n_pieces();
    let mut storage = Storage::new(&cfg.output, &info)?;
    let root = storage.root().to_path_buf();
    let resume_path = root.join(format!(".vayu-{}.resume", hex(&info_hash)));
    let candidates = std::fs::read(&resume_path)
        .ok()
        .and_then(|b| Bitfield::from_wire(&b, n_pieces))
        .or_else(|| {
            storage.has_existing_data().then(|| {
                let mut all = Bitfield::new(n_pieces);
                all.set_all();
                all
            })
        });
    let have = match candidates {
        None => Bitfield::new(n_pieces),
        Some(candidates) => {
            status.line("Verifying existing data...");
            let (info2, intr2, show) = (info.clone(), intr.clone(), status.enabled && status.tty);
            let (st, have) = tokio::task::spawn_blocking(move || {
                let mut last = Instant::now();
                let have = storage.verify_existing(&info2, &candidates, |done, total| {
                    if show && last.elapsed() >= Duration::from_millis(500) {
                        last = Instant::now();
                        eprint!("\rVerifying existing data... {done}/{total} pieces");
                    }
                    !intr2.flag.load(Ordering::Relaxed)
                });
                (storage, have)
            })
            .await
            .map_err(|e| Error(e.to_string()))?;
            storage = st;
            have?
        }
    };

    let piece_length = info.piece_length as u64;
    let total = info.total_length;
    let max_active = ((cfg.memory_mib.max(1) as u64) << 20) / piece_length;
    let ctx = Arc::new(Ctx {
        state: Mutex::new(State::new(
            have,
            (max_active as usize).max(2),
            cfg.sequential,
        )),
        storage: Mutex::new(storage),
        info_hash,
        peer_id: swarm.peer_id,
        received: AtomicU64::new(0),
        hash_failures: AtomicU64::new(0),
        peer_tx: tx.clone(),
        wake: Notify::new(),
        pex: !info.private,
        info,
    });

    let mut cands = Candidates {
        queue: VecDeque::new(),
        tried: HashMap::new(),
        allow_local: cfg.allow_local,
    };
    for addr in known {
        cands.offer(addr, trusted.contains(&addr));
    }
    let already = lock(&ctx.state).done_bytes(&ctx.info);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut last_rate_at, mut last_received, mut rate) = (Instant::now(), 0u64, 0f64);
    let (mut last_resume, mut resume_done) = (Instant::now(), lock(&ctx.state).done);

    let outcome: Result<()> = loop {
        tokio::select! {
            Some(addr) = rx.recv() => {
                cands.offer(addr, trusted.contains(&addr));
                continue;
            }
            _ = tick.tick() => {}
            _ = ctx.wake.notified() => {}
            _ = intr.notify.notified() => break Err(Error(INTERRUPTED.into())),
        }

        let (done, done_bytes, n_connected, snapshot) = {
            let mut st = lock(&ctx.state);
            if let Some(e) = st.fatal.take() {
                break Err(Error(e));
            }
            if st.is_complete() {
                break Ok(());
            }
            while st.connected.len() < cfg.max_peers {
                let Some(addr) = cands.queue.pop_front() else {
                    break;
                };
                if st.banned.contains(&addr.ip()) || !st.connected.insert(addr) {
                    continue;
                }
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    let _ = peer::run(ctx.clone(), addr).await;
                    lock(&ctx.state).connected.remove(&addr);
                });
            }
            let due = last_resume.elapsed() >= RESUME_INTERVAL && st.done != resume_done;
            (
                st.done,
                st.done_bytes(&ctx.info),
                st.connected.len(),
                due.then(|| st.have.clone()),
            )
        };
        if let Some(have) = snapshot {
            save_resume(&resume_path, &have);
            last_resume = Instant::now();
            resume_done = done;
        }
        swarm.n_peers.store(n_connected, Ordering::Relaxed);
        swarm
            .downloaded
            .store(done_bytes - already, Ordering::Relaxed);
        swarm.left.store(total - done_bytes, Ordering::Relaxed);

        let elapsed = last_rate_at.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let received = ctx.received.load(Ordering::Relaxed);
            let current = (received - last_received) as f64 / elapsed.as_secs_f64();
            rate = if rate == 0.0 {
                current
            } else {
                rate * 0.7 + current * 0.3
            };
            (last_rate_at, last_received) = (Instant::now(), received);
            let eta = if rate >= 1.0 {
                human_duration(((total - done_bytes) as f64 / rate) as u64)
            } else {
                "-".into()
            };
            status.progress(&format!(
                "{:5.1}%  {} / {}  {}/s  {} peers  eta {}",
                done as f64 * 100.0 / n_pieces as f64,
                human_bytes(done_bytes),
                human_bytes(total),
                human_bytes(rate as u64),
                n_connected,
                eta,
            ));
        }
    };

    // Flush to disk, then tell trackers we are gone. We never stay to seed.
    let complete = outcome.is_ok();
    let flusher = ctx.clone();
    let flushed = tokio::task::spawn_blocking(move || {
        let mut storage = lock(&flusher.storage);
        if complete {
            storage.finish()
        } else {
            storage.sync();
            Ok(())
        }
    })
    .await
    .map_err(|e| Error(e.to_string()))?;
    if complete && flushed.is_ok() {
        let _ = std::fs::remove_file(&resume_path);
    } else {
        save_resume(&resume_path, &lock(&ctx.state).have);
    }
    swarm.left.store(
        if complete {
            0
        } else {
            swarm.left.load(Ordering::Relaxed)
        },
        Ordering::Relaxed,
    );
    tracker::stop(swarm.clone()).await;
    outcome?;
    flushed?;

    let failures = ctx.hash_failures.load(Ordering::Relaxed);
    if failures > 0 {
        status.line(&format!(
            "{failures} corrupt piece(s) were rejected and downloaded again"
        ));
    }
    Ok(Summary {
        name: ctx.info.name.clone(),
        bytes: total - already,
        elapsed: started.elapsed(),
        root,
    })
}
