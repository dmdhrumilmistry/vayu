//! Runs several downloads in one process under shared limits.

use crate::handle::Handle;
use crate::session::{self, Config};
use crate::util::lock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Fewest connections a download is given, however many are running.
const MIN_PEERS: usize = 4;
/// Smallest memory budget a download is given, in MiB.
const MIN_MEMORY_MIB: usize = 4;

/// Owns a set of downloads and divides one connection limit and one memory
/// budget evenly between those still running.
pub struct Manager {
    max_peers: usize,
    memory_mib: usize,
    next_id: AtomicU64,
    downloads: Mutex<Vec<(u64, Handle)>>,
}

impl Manager {
    /// `max_peers` and `memory_mib` are totals across all downloads.
    pub fn new(max_peers: usize, memory_mib: usize) -> Arc<Manager> {
        Arc::new(Manager {
            max_peers,
            memory_mib,
            next_id: AtomicU64::new(1),
            downloads: Mutex::new(Vec::new()),
        })
    }

    /// Starts a download and returns its id and handle. The limits in `cfg`
    /// are replaced by this download's share of the manager's totals.
    /// Must be called from within a Tokio runtime.
    pub fn add(self: &Arc<Self>, mut cfg: Config) -> (u64, Handle) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = Handle::new();
        lock(&self.downloads).push((id, handle.clone()));
        let (peers, memory) = self.rebalance();
        cfg.max_peers = peers;
        cfg.memory_mib = memory;
        let (manager, task_handle) = (self.clone(), handle.clone());
        tokio::spawn(async move {
            let _ = session::run_with(cfg, task_handle).await;
            manager.rebalance();
        });
        (id, handle)
    }

    pub fn get(&self, id: u64) -> Option<Handle> {
        lock(&self.downloads)
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, h)| h.clone())
    }

    /// Every download added and not yet removed, finished ones included.
    pub fn list(&self) -> Vec<(u64, Handle)> {
        lock(&self.downloads).clone()
    }

    /// Cancels a download if it is still running and forgets it.
    pub fn remove(&self, id: u64) {
        let removed = {
            let mut downloads = lock(&self.downloads);
            downloads
                .iter()
                .position(|(i, _)| *i == id)
                .map(|pos| downloads.remove(pos).1)
        };
        if let Some(handle) = removed {
            handle.cancel();
            self.rebalance();
        }
    }

    /// Gives every unfinished download an equal share; returns that share.
    fn rebalance(&self) -> (usize, usize) {
        let downloads = lock(&self.downloads);
        let running: Vec<&Handle> = downloads
            .iter()
            .map(|(_, h)| h)
            .filter(|h| !h.progress().phase.is_finished())
            .collect();
        let n = running.len().max(1);
        let share = (
            (self.max_peers / n).max(MIN_PEERS),
            (self.memory_mib / n).max(MIN_MEMORY_MIB),
        );
        for handle in running {
            handle.set_limits(share.0, share.1);
        }
        share
    }
}
