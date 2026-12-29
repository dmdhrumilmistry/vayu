//! The list of downloads shown in the interface: what was added, where it
//! stands, and enough on disk to carry on after a restart.

use crate::locations::display_path;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use vayu::handle::{Handle, Phase};
use vayu::manager::Manager;
use vayu::session::Config;
use vayu::util::hex;
use vayu::{magnet, metainfo};

/// Most downloads kept in the list.
const MAX_DOWNLOADS: usize = 500;
/// Longest name kept for a download.
const MAX_NAME: usize = 200;

/// What is remembered about a download between runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    /// Hex-encoded info hash; identifies the download.
    id: String,
    /// Magnet link, or the path of the saved `.torrent` file.
    source: String,
    name: String,
    #[serde(default)]
    total_bytes: u64,
    /// Bytes verified when last seen, shown while the download is not running.
    #[serde(default)]
    done_bytes: u64,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    done: bool,
    /// Folder the files are written to. Lists saved before locations could
    /// be picked have none and use the library's default.
    #[serde(default)]
    output: Option<PathBuf>,
}

struct Entry {
    record: Record,
    /// Set while the engine is working on this download.
    live: Option<(u64, Handle)>,
}

/// One row of the interface.
#[derive(Clone, Debug, Serialize)]
pub struct View {
    pub id: String,
    pub name: String,
    /// `starting`, `metadata`, `verifying`, `downloading`, `paused`,
    /// `finishing`, `complete`, `stopped` or `failed`.
    pub state: &'static str,
    pub error: Option<String>,
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Pieces checked and to check while existing files are being verified.
    pub checked: Option<(usize, usize)>,
    pub rate: u64,
    pub peers: usize,
    pub eta_secs: Option<u64>,
    /// Folder the files are written to, shortened for display.
    pub folder: String,
}

/// Where the library keeps its files and how it runs downloads.
pub struct Options {
    /// Holds the download list and saved `.torrent` files.
    pub data_dir: PathBuf,
    /// Where files go for downloads that do not name a folder of their own.
    pub output: PathBuf,
    /// Connection limit across all downloads.
    pub max_peers: usize,
    /// Memory budget across all downloads, in MiB.
    pub memory_mib: usize,
    /// Engine settings applied to every download.
    pub template: Config,
}

pub struct Library {
    manager: Arc<Manager>,
    options: Options,
    entries: Mutex<Vec<Entry>>,
}

impl Library {
    /// Loads the saved list and carries on with every unfinished download
    /// that was not paused. Must be called from within a Tokio runtime.
    pub fn open(options: Options) -> Result<Library, String> {
        std::fs::create_dir_all(options.data_dir.join("torrents"))
            .map_err(|e| format!("cannot create app folder: {e}"))?;
        let records: Vec<Record> = std::fs::read(options.data_dir.join("downloads.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let library = Library {
            manager: Manager::new(options.max_peers, options.memory_mib),
            options,
            entries: Mutex::new(Vec::new()),
        };
        let mut entries = library.lock();
        for record in records.into_iter().take(MAX_DOWNLOADS) {
            // The id names a file on disk, so only a well-formed one is accepted.
            if record.id.len() != 40 || !record.id.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let live = (!record.done && !record.paused).then(|| library.start(&record));
            entries.push(Entry { record, live });
        }
        drop(entries);
        Ok(library)
    }

    /// Adds a download from a magnet link, saving its files under `output`.
    pub fn add_magnet(&self, uri: &str, output: &Path) -> Result<String, String> {
        let uri = uri.trim();
        let parsed = magnet::parse(uri).map_err(|e| readable(&e.0))?;
        let id = hex(&parsed.info_hash);
        let name = parsed
            .name
            .unwrap_or_else(|| format!("Magnet {}", &id[..8]));
        self.insert(Record {
            id,
            source: uri.to_string(),
            name: clip(&name),
            total_bytes: 0,
            done_bytes: 0,
            paused: false,
            done: false,
            output: Some(output.to_path_buf()),
        })
    }

    /// Adds a download from the contents of a `.torrent` file, saving its
    /// files under `output`.
    pub fn add_torrent(&self, bytes: &[u8], output: &Path) -> Result<String, String> {
        if bytes.len() > metainfo::MAX_TORRENT_SIZE {
            return Err("torrent file is too large".into());
        }
        let torrent = metainfo::parse_torrent(bytes).map_err(|e| readable(&e.0))?;
        let id = hex(&torrent.info_hash);
        if self.lock().iter().any(|e| e.record.id == id) {
            return Err("this torrent is already in the list".into());
        }
        let path = self.torrent_path(&id);
        std::fs::write(&path, bytes).map_err(|e| format!("cannot save torrent file: {e}"))?;
        self.insert(Record {
            id,
            source: path.to_string_lossy().into_owned(),
            name: clip(&torrent.info.name),
            total_bytes: torrent.info.total_length,
            done_bytes: 0,
            paused: false,
            done: false,
            output: Some(output.to_path_buf()),
        })
    }

    pub fn pause(&self, id: &str) -> Result<(), String> {
        let mut entries = self.lock();
        let entry = find(&mut entries, id)?;
        if entry.record.done {
            return Ok(());
        }
        if let Some((_, handle)) = &entry.live {
            handle.pause();
        }
        entry.record.paused = true;
        self.save(&entries);
        Ok(())
    }

    /// Carries on with a paused download, or tries a failed one again.
    pub fn resume(&self, id: &str) -> Result<(), String> {
        let mut entries = self.lock();
        let entry = find(&mut entries, id)?;
        if entry.record.done {
            return Ok(());
        }
        match &entry.live {
            Some((_, handle)) if !handle.progress().phase.is_finished() => handle.resume(),
            _ => {
                if let Some((engine_id, _)) = entry.live.take() {
                    self.manager.remove(engine_id);
                }
                entry.live = Some(self.start(&entry.record));
            }
        }
        entry.record.paused = false;
        self.save(&entries);
        Ok(())
    }

    /// Stops a download and drops it from the list. Downloaded files stay
    /// where they are.
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let mut entries = self.lock();
        let position = entries
            .iter()
            .position(|e| e.record.id == id)
            .ok_or("no such download")?;
        let entry = entries.remove(position);
        if let Some((engine_id, _)) = entry.live {
            self.manager.remove(engine_id);
        }
        let _ = std::fs::remove_file(self.torrent_path(&entry.record.id));
        self.save(&entries);
        Ok(())
    }

    /// The current state of every download, oldest first.
    pub fn list(&self) -> Vec<View> {
        let mut entries = self.lock();
        let mut changed = false;
        let mut views = Vec::with_capacity(entries.len());
        for entry in entries.iter_mut() {
            let record = &mut entry.record;
            let mut view = View {
                id: record.id.clone(),
                name: record.name.clone(),
                state: if record.done { "complete" } else { "paused" },
                error: None,
                done_bytes: if record.done {
                    record.total_bytes
                } else {
                    record.done_bytes.min(record.total_bytes)
                },
                checked: None,
                total_bytes: record.total_bytes,
                rate: 0,
                peers: 0,
                eta_secs: None,
                folder: display_path(&self.output_of(record).to_string_lossy()),
            };
            if let Some((engine_id, handle)) = &entry.live {
                let p = handle.progress();
                if let Some(torrent) = &p.torrent {
                    let name = clip(&torrent.name);
                    if record.name != name || record.total_bytes != torrent.total_bytes {
                        (record.name, record.total_bytes) = (name, torrent.total_bytes);
                        changed = true;
                    }
                    view.name = record.name.clone();
                    view.total_bytes = record.total_bytes;
                }
                (view.rate, view.peers, view.eta_secs) = (p.rate, p.peers, p.eta_secs);
                // Until the engine has counted what is on disk, keep showing
                // the amount remembered from last time.
                if matches!(
                    p.phase,
                    Phase::Downloading | Phase::Paused | Phase::Finishing | Phase::Complete
                ) {
                    view.done_bytes = p.done_bytes;
                    // Saved in steps so a restart shows roughly where it stood.
                    let step = (record.total_bytes / 50).max(1);
                    if p.done_bytes / step != record.done_bytes / step {
                        changed = true;
                    }
                    record.done_bytes = p.done_bytes;
                }
                if p.phase == Phase::Verifying {
                    view.checked = Some(p.verified);
                }
                view.state = match p.phase {
                    Phase::Starting => "starting",
                    Phase::FetchingMetadata => "metadata",
                    Phase::Verifying => "verifying",
                    Phase::Downloading => "downloading",
                    Phase::Paused => "paused",
                    Phase::Finishing => "finishing",
                    Phase::Complete => "complete",
                    Phase::Cancelled => "stopped",
                    Phase::Failed(reason) => {
                        view.error = Some(reason);
                        "failed"
                    }
                };
                if view.state == "complete" {
                    self.manager.remove(*engine_id);
                    entry.live = None;
                    record.done = true;
                    view.done_bytes = view.total_bytes;
                    changed = true;
                }
            }
            views.push(view);
        }
        if changed {
            self.save(&entries);
        }
        views
    }

    fn insert(&self, record: Record) -> Result<String, String> {
        let mut entries = self.lock();
        if entries.iter().any(|e| e.record.id == record.id) {
            return Err("this torrent is already in the list".into());
        }
        if entries.len() >= MAX_DOWNLOADS {
            return Err("the list is full; remove a download first".into());
        }
        let id = record.id.clone();
        let live = Some(self.start(&record));
        entries.push(Entry { record, live });
        self.save(&entries);
        Ok(id)
    }

    fn start(&self, record: &Record) -> (u64, Handle) {
        let mut config = self.options.template.clone();
        config.source = record.source.clone();
        config.output = self.output_of(record).to_path_buf();
        self.manager.add(config)
    }

    fn output_of<'a>(&'a self, record: &'a Record) -> &'a Path {
        record.output.as_deref().unwrap_or(&self.options.output)
    }

    fn torrent_path(&self, id: &str) -> PathBuf {
        self.options
            .data_dir
            .join("torrents")
            .join(format!("{id}.torrent"))
    }

    /// Writes the list to disk, replacing the old file in one step.
    fn save(&self, entries: &[Entry]) {
        let records: Vec<&Record> = entries.iter().map(|e| &e.record).collect();
        let Ok(bytes) = serde_json::to_vec_pretty(&records) else {
            return;
        };
        let path = self.options.data_dir.join("downloads.json");
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn find<'a>(entries: &'a mut [Entry], id: &str) -> Result<&'a mut Entry, String> {
    entries
        .iter_mut()
        .find(|e| e.record.id == id)
        .ok_or_else(|| "no such download".to_string())
}

/// Turns an engine error such as `magnet: not a magnet link` into a sentence.
fn readable(error: &str) -> String {
    let text = error.split_once(": ").map_or(error, |(_, rest)| rest);
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => "Something went wrong.".into(),
    }
}

/// Bounds a name taken from a torrent or magnet link.
fn clip(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect()
}
