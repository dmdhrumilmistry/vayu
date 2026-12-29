//! Desktop and Android interface for vayu. The window is a thin view over
//! [`library::Library`]; all downloading happens in the `vayu` crate.

#![forbid(unsafe_code)]

pub mod library;

use library::{Library, Options, View};
use std::sync::Arc;
use tauri::{Manager, State};
use vayu::session::Config;

type Shared<'a> = State<'a, Arc<Library>>;

#[derive(serde::Serialize)]
struct About {
    version: &'static str,
    output: String,
    /// Whether the downloads folder can be opened in a file manager.
    can_reveal: bool,
}

#[tauri::command]
fn about(library: Shared) -> About {
    About {
        version: env!("CARGO_PKG_VERSION"),
        output: display_path(&library.output().to_string_lossy()),
        can_reveal: cfg!(desktop),
    }
}

/// Shortens a path for display: Android's shared storage root says little.
fn display_path(path: &str) -> String {
    match path.strip_prefix("/storage/emulated/0/") {
        Some(rest) => format!("Internal storage/{rest}"),
        None => path.to_string(),
    }
}

#[tauri::command]
fn list(library: Shared) -> Vec<View> {
    library.list()
}

// Adding starts background work, so these run on the async runtime.
#[tauri::command]
async fn add_magnet(library: Shared<'_>, uri: String) -> Result<String, String> {
    library.add_magnet(&uri)
}

#[tauri::command]
async fn add_torrent(library: Shared<'_>, bytes: Vec<u8>) -> Result<String, String> {
    library.add_torrent(&bytes)
}

#[tauri::command]
fn pause(library: Shared, id: String) -> Result<(), String> {
    library.pause(&id)
}

#[tauri::command]
async fn resume(library: Shared<'_>, id: String) -> Result<(), String> {
    library.resume(&id)
}

#[tauri::command]
fn remove(library: Shared, id: String) -> Result<(), String> {
    library.remove(&id)
}

/// Opens the downloads folder in the system file manager.
#[tauri::command]
fn reveal(library: Shared) -> Result<(), String> {
    #[cfg(desktop)]
    {
        tauri_plugin_opener::open_path(library.output(), None::<&str>).map_err(|e| e.to_string())
    }
    #[cfg(not(desktop))]
    {
        let _ = library;
        Err("not available on this device".into())
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_opener::init());
    builder
        .setup(|app| {
            let paths = app.path();
            let data_dir = paths.app_data_dir()?;
            let output = paths
                .download_dir()
                .or_else(|_| paths.home_dir().map(|home| home.join("Downloads")))
                .unwrap_or_else(|_| data_dir.join("downloads"));
            std::fs::create_dir_all(&output)?;
            // Phones get a smaller share of connections and memory.
            let (max_peers, memory_mib) = if cfg!(mobile) { (40, 32) } else { (80, 96) };
            let options = Options {
                data_dir,
                output,
                max_peers,
                memory_mib,
                template: Config::default(),
            };
            let library = tauri::async_runtime::block_on(async { Library::open(options) })?;
            app.manage(Arc::new(library));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            about,
            list,
            add_magnet,
            add_torrent,
            pause,
            resume,
            remove,
            reveal
        ])
        .run(tauri::generate_context!())
        .expect("failed to start vayu");
}
