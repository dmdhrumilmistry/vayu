//! Where downloads may be saved, and which of those places was picked.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A place downloads may be saved to, as offered by the device.
#[derive(Clone, Debug)]
pub struct Location {
    /// Stable name used to remember the choice.
    pub id: String,
    pub label: String,
    /// Folders to try, best first. The first one that can be written to is used.
    pub paths: Vec<PathBuf>,
}

/// A location that can be written to right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
}

/// Lists the locations the device offers, in order of preference. Called
/// each time they are needed, because storage can come and go.
pub type Provider = Box<dyn Fn() -> Vec<Location> + Send + Sync>;

#[derive(Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    location: Option<String>,
}

pub struct Locations {
    settings: PathBuf,
    provider: Provider,
}

impl Locations {
    pub fn new(data_dir: &Path, provider: Provider) -> Locations {
        Locations {
            settings: data_dir.join("settings.json"),
            provider,
        }
    }

    /// Every location that can be written to right now, in order of preference.
    pub fn usable(&self) -> Vec<Place> {
        (self.provider)()
            .into_iter()
            .filter_map(|location| {
                let path = location.paths.into_iter().find(|path| writable(path))?;
                Some(Place {
                    id: location.id,
                    label: location.label,
                    path,
                })
            })
            .collect()
    }

    /// Where a new download goes: the picked location while it can be
    /// written to, otherwise the best one that can.
    pub fn current(&self) -> Option<Place> {
        let mut places = self.usable();
        let picked = self.picked();
        let position = places
            .iter()
            .position(|place| Some(&place.id) == picked.as_ref())
            .unwrap_or(0);
        (position < places.len()).then(|| places.swap_remove(position))
    }

    /// Remembers a location for new downloads. Downloads already in the list
    /// stay where they are.
    pub fn select(&self, id: &str) -> Result<Place, String> {
        let place = self
            .usable()
            .into_iter()
            .find(|place| place.id == id)
            .ok_or("That folder cannot be written to.")?;
        let settings = Settings {
            location: Some(place.id.clone()),
        };
        let bytes = serde_json::to_vec(&settings).map_err(|e| e.to_string())?;
        let tmp = self.settings.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)
            .and_then(|()| std::fs::rename(&tmp, &self.settings))
            .map_err(|e| format!("Cannot save the setting: {e}."))?;
        Ok(place)
    }

    fn picked(&self) -> Option<String> {
        let bytes = std::fs::read(&self.settings).ok()?;
        serde_json::from_slice::<Settings>(&bytes).ok()?.location
    }
}

/// Whether files can be created in `dir`, creating it if need be. Asking the
/// system is not enough on Android, where the answer depends on the storage
/// volume, the system version and what the user allowed.
fn writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!("vayu-write-test-{}.tmp", std::process::id()));
    let created = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    created
}

/// Shortens a path for display: Android's storage roots say little.
pub fn display_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/storage/emulated/0/") {
        return format!("Internal storage/{rest}");
    }
    // Removable storage is mounted under its volume id, such as `1A2B-3C4D`.
    if let Some((volume, rest)) = path
        .strip_prefix("/storage/")
        .and_then(|rest| rest.split_once('/'))
    {
        if volume.len() == 9 && volume.as_bytes()[4] == b'-' {
            return format!("SD card/{rest}");
        }
    }
    path.to_string()
}
