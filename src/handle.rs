//! Control and observation of a running download, for embedding the engine
//! in a user interface.

use crate::metainfo::Info;
use crate::util::hex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::{watch, Notify};

/// What a download is doing right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    /// Asking peers for the torrent's metadata (magnet links only).
    FetchingMetadata,
    /// Re-hashing data found on disk before resuming.
    Verifying,
    Downloading,
    Paused,
    /// Flushing files and signing off from trackers.
    Finishing,
    Complete,
    Cancelled,
    Failed(String),
}

impl Phase {
    /// True once the download has stopped for good.
    pub fn is_finished(&self) -> bool {
        matches!(self, Phase::Complete | Phase::Cancelled | Phase::Failed(_))
    }
}

/// One file inside a torrent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSummary {
    /// Sanitised path relative to the output directory.
    pub path: PathBuf,
    pub length: u64,
}

/// What a torrent contains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentSummary {
    pub name: String,
    /// Hex-encoded info hash.
    pub info_hash: String,
    pub total_bytes: u64,
    pub piece_length: u32,
    pub pieces: usize,
    pub private: bool,
    pub files: Vec<FileSummary>,
}

impl TorrentSummary {
    pub fn new(info: &Info, info_hash: &[u8; 20]) -> TorrentSummary {
        TorrentSummary {
            name: info.name.clone(),
            info_hash: hex(info_hash),
            total_bytes: info.total_length,
            piece_length: info.piece_length,
            pieces: info.n_pieces(),
            private: info.private,
            files: info
                .files
                .iter()
                .filter(|f| !f.pad)
                .map(|f| FileSummary {
                    path: f.path.clone(),
                    length: f.length,
                })
                .collect(),
        }
    }
}

/// A snapshot of a download's state.
#[derive(Clone, Debug)]
pub struct Progress {
    pub phase: Phase,
    /// Known from the start for `.torrent` files, and once metadata has been
    /// fetched for magnet links.
    pub torrent: Option<Arc<TorrentSummary>>,
    /// Bytes verified and on disk.
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Smoothed download rate in bytes per second.
    pub rate: u64,
    pub peers: usize,
    /// Peer addresses discovered so far while fetching metadata.
    pub peers_found: usize,
    pub eta_secs: Option<u64>,
    /// Pieces checked and to check while in [`Phase::Verifying`].
    pub verified: (usize, usize),
    /// Pieces that failed their hash check and were downloaded again.
    pub rejected_pieces: u64,
}

impl Progress {
    pub fn fraction(&self) -> f64 {
        if self.total_bytes == 0 {
            0.0
        } else {
            self.done_bytes as f64 / self.total_bytes as f64
        }
    }
}

struct Inner {
    cancelled: AtomicBool,
    paused: AtomicBool,
    max_peers: AtomicUsize,
    memory_mib: AtomicUsize,
    wake: Notify,
    progress: watch::Sender<Progress>,
}

/// A cheap, cloneable handle to one download: observe it, pause it, cancel
/// it, or change its limits while it runs.
#[derive(Clone)]
pub struct Handle(Arc<Inner>);

impl Default for Handle {
    fn default() -> Self {
        Self::new()
    }
}

impl Handle {
    pub fn new() -> Handle {
        let (progress, _) = watch::channel(Progress {
            phase: Phase::Starting,
            torrent: None,
            done_bytes: 0,
            total_bytes: 0,
            rate: 0,
            peers: 0,
            peers_found: 0,
            eta_secs: None,
            verified: (0, 0),
            rejected_pieces: 0,
        });
        Handle(Arc::new(Inner {
            cancelled: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            max_peers: AtomicUsize::new(0),
            memory_mib: AtomicUsize::new(0),
            wake: Notify::new(),
            progress,
        }))
    }

    /// Stops the download. Progress is kept on disk and can be resumed later.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
        self.0.wake.notify_one();
    }

    /// Disconnects from all peers until [`Handle::resume`] is called.
    pub fn pause(&self) {
        self.0.paused.store(true, Ordering::Relaxed);
        self.0.wake.notify_one();
    }

    pub fn resume(&self) {
        self.0.paused.store(false, Ordering::Relaxed);
        self.0.wake.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    pub fn is_paused(&self) -> bool {
        self.0.paused.load(Ordering::Relaxed)
    }

    /// Changes the connection limit and the memory budget (in MiB) of a
    /// running download. Zero leaves a limit unchanged.
    pub fn set_limits(&self, max_peers: usize, memory_mib: usize) {
        if max_peers > 0 {
            self.0.max_peers.store(max_peers, Ordering::Relaxed);
        }
        if memory_mib > 0 {
            self.0.memory_mib.store(memory_mib, Ordering::Relaxed);
        }
        self.0.wake.notify_one();
    }

    pub fn max_peers(&self) -> usize {
        self.0.max_peers.load(Ordering::Relaxed)
    }

    pub fn memory_mib(&self) -> usize {
        self.0.memory_mib.load(Ordering::Relaxed)
    }

    /// The latest snapshot.
    pub fn progress(&self) -> Progress {
        self.0.progress.borrow().clone()
    }

    /// A receiver that is notified whenever the snapshot changes.
    pub fn subscribe(&self) -> watch::Receiver<Progress> {
        self.0.progress.subscribe()
    }

    pub(crate) fn update(&self, change: impl FnOnce(&mut Progress)) {
        self.0.progress.send_modify(change);
    }

    /// Resolves when the handle is cancelled, paused, resumed or re-limited.
    pub(crate) async fn changed(&self) {
        self.0.wake.notified().await;
    }
}
