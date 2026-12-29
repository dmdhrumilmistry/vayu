//! Desktop and Android interface for vayu. The window is a thin view over
//! [`library::Library`]; all downloading happens in the `vayu` crate.

#![forbid(unsafe_code)]

pub mod background;
#[cfg(target_os = "android")]
mod device;
pub mod library;
pub mod locations;

use library::{Library, Options, View};
use locations::{display_path, Locations};
use std::sync::Arc;
use tauri::{Manager, State};
use vayu::session::Config;

type Shared<'a> = State<'a, Arc<Library>>;
type Places<'a> = State<'a, Arc<Locations>>;

/// A folder new downloads can be saved to.
#[derive(serde::Serialize)]
struct Choice {
    id: String,
    label: String,
    /// The folder, shortened for display.
    path: String,
    selected: bool,
}

#[derive(serde::Serialize)]
struct About {
    version: &'static str,
    /// Where new downloads are saved, shortened for display. Empty when no
    /// folder can be written to.
    output: String,
    /// Every folder that can be picked. More than one only where the device
    /// offers a choice.
    locations: Vec<Choice>,
    /// Whether the downloads folder can be opened in a file manager.
    can_reveal: bool,
}

const NO_FOLDER: &str = "No folder can be written to. Allow storage access and try again.";

// Finding the folders may ask the system, so this stays off the main thread.
#[tauri::command]
async fn about(places: Places<'_>) -> Result<About, String> {
    let current = places.current();
    let locations = places
        .usable()
        .into_iter()
        .map(|place| Choice {
            selected: current.as_ref().is_some_and(|c| c.id == place.id),
            path: display_path(&place.path.to_string_lossy()),
            id: place.id,
            label: place.label,
        })
        .collect();
    Ok(About {
        version: env!("CARGO_PKG_VERSION"),
        output: current
            .map(|place| display_path(&place.path.to_string_lossy()))
            .unwrap_or_default(),
        locations,
        can_reveal: cfg!(desktop),
    })
}

/// Picks where new downloads are saved.
#[tauri::command]
async fn set_location(places: Places<'_>, id: String) -> Result<(), String> {
    places.select(&id).map(|_| ())
}

#[tauri::command]
fn list(library: Shared) -> Vec<View> {
    library.list()
}

// Adding starts background work, so these run on the async runtime.
#[tauri::command]
async fn add_magnet(
    library: Shared<'_>,
    places: Places<'_>,
    uri: String,
) -> Result<String, String> {
    let place = places.current().ok_or(NO_FOLDER)?;
    library.add_magnet(&uri, &place.path)
}

#[tauri::command]
async fn add_torrent(
    library: Shared<'_>,
    places: Places<'_>,
    bytes: Vec<u8>,
) -> Result<String, String> {
    let place = places.current().ok_or(NO_FOLDER)?;
    library.add_torrent(&bytes, &place.path)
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
async fn reveal(places: Places<'_>) -> Result<(), String> {
    #[cfg(desktop)]
    {
        let place = places.current().ok_or(NO_FOLDER)?;
        tauri_plugin_opener::open_path(place.path, None::<&str>).map_err(|e| e.to_string())
    }
    #[cfg(not(desktop))]
    {
        let _ = places;
        Err("not available on this device".into())
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_opener::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(device::init());
    builder
        .setup(|app| {
            let paths = app.path();
            let data_dir = paths.app_data_dir()?;
            let output = paths
                .download_dir()
                .or_else(|_| paths.home_dir().map(|home| home.join("Downloads")))
                .unwrap_or_else(|_| data_dir.join("downloads"));
            // Phones get a smaller share of connections and memory.
            let (max_peers, memory_mib) = if cfg!(mobile) { (40, 32) } else { (80, 96) };
            let options = Options {
                data_dir: data_dir.clone(),
                output: output.clone(),
                max_peers,
                memory_mib,
                template: Config::default(),
            };
            let library = tauri::async_runtime::block_on(async { Library::open(options) })?;
            let library = Arc::new(library);

            #[cfg(target_os = "android")]
            let provider: locations::Provider = {
                let device = app.state::<Arc<device::Device>>().inner().clone();
                device.clone().watch(library.clone());
                Box::new(move || device.locations(output.clone()))
            };
            #[cfg(not(target_os = "android"))]
            let provider: locations::Provider = Box::new(move || {
                vec![locations::Location {
                    id: "downloads".into(),
                    label: "Downloads".into(),
                    paths: vec![output.clone()],
                }]
            });
            app.manage(Arc::new(Locations::new(&data_dir, provider)));
            app.manage(library);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            about,
            set_location,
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
