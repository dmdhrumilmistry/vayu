//! The Android side of the app: storage volumes and the notice that keeps
//! downloads running while the window is not showing.

use crate::background;
use crate::library::Library;
use crate::locations::Location;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{Manager, Wry};

const PACKAGE: &str = "io.github.dmdhrumilmistry.vayu";

pub struct Device(PluginHandle<Wry>);

#[derive(Deserialize)]
struct Storage {
    downloads: Option<PathBuf>,
    app: Option<PathBuf>,
    #[serde(default)]
    cards: Vec<Card>,
}

#[derive(Deserialize)]
struct Card {
    root: PathBuf,
    app: PathBuf,
}

pub fn init() -> TauriPlugin<Wry> {
    Builder::new("device")
        .setup(|app, api| {
            let handle = api.register_android_plugin(PACKAGE, "DevicePlugin")?;
            app.manage(Arc::new(Device(handle)));
            Ok(())
        })
        .build()
}

impl Device {
    /// Places downloads can go, best first: the shared Downloads folder, a
    /// memory card, then the app's own folder, which is always there.
    pub fn locations(&self, fallback: PathBuf) -> Vec<Location> {
        let storage = self
            .0
            .run_mobile_plugin::<Storage>("locations", ())
            .unwrap_or(Storage {
                downloads: None,
                app: None,
                cards: Vec::new(),
            });
        let mut locations = Vec::new();
        if let Some(downloads) = storage.downloads {
            locations.push(Location {
                id: "downloads".into(),
                label: "Downloads".into(),
                paths: vec![downloads],
            });
        }
        for card in storage.cards {
            let name = card
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            locations.push(Location {
                id: format!("card-{name}"),
                label: "SD card".into(),
                // The card's shared Downloads folder where the system allows
                // it, otherwise the app's own folder on the card.
                paths: vec![card.root.join("Download"), card.app],
            });
        }
        locations.push(Location {
            id: "app".into(),
            label: "App folder".into(),
            paths: vec![storage.app.unwrap_or(fallback)],
        });
        locations
    }

    /// Keeps the system's notice in step with the downloads, for as long as
    /// the app runs. The page cannot do this: it is paused in the background.
    pub fn watch(self: Arc<Self>, library: Arc<Library>) {
        std::thread::spawn(move || {
            let mut shown = None;
            let mut before = Vec::new();
            loop {
                let views = library.list();
                for name in background::finished(&before, &views) {
                    let payload = serde_json::json!({ "name": name });
                    let _ = self
                        .0
                        .run_mobile_plugin::<serde_json::Value>("finished", payload);
                }
                let status = background::status(&views);
                if shown.as_ref() != Some(&status) {
                    let _ = self
                        .0
                        .run_mobile_plugin::<serde_json::Value>("background", &status);
                    shown = Some(status);
                }
                before = views;
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }
}
