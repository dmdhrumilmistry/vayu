//! The download list: adding, pausing, removing and surviving a restart.
//! Nothing here touches the network; downloads either have no peers or find
//! their data already on disk.

use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use std::time::Duration;
use vayu::session::Config;
use vayu_app::library::{Library, Options, View};

const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Sample+Name";
const MAGNET_ID: &str = "0123456789abcdef0123456789abcdef01234567";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vayu-app-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(root: &Path) -> Library {
    let template = Config {
        dht: false,
        ..Config::default()
    };
    Library::open(Options {
        data_dir: root.join("data"),
        output: root.join("out"),
        max_peers: 20,
        memory_mib: 16,
        template,
    })
    .unwrap()
}

/// A single-file torrent for `data`, with 16 KiB pieces and no trackers.
fn torrent(name: &str, data: &[u8]) -> Vec<u8> {
    let pieces: Vec<u8> = data
        .chunks(16384)
        .flat_map(|piece| Sha1::digest(piece).to_vec())
        .collect();
    let mut out = format!(
        "d4:infod6:lengthi{}e4:name{}:{name}12:piece lengthi16384e6:pieces{}:",
        data.len(),
        name.len(),
        pieces.len()
    )
    .into_bytes();
    out.extend(pieces);
    out.extend(b"ee");
    out
}

async fn wait_for(library: &Library, what: &str, done: impl Fn(&[View]) -> bool) -> Vec<View> {
    for _ in 0..200 {
        let views = library.list();
        if done(&views) {
            return views;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for: {what} (last: {:?})", library.list());
}

#[tokio::test]
async fn magnet_links_are_listed_paused_restored_and_removed() {
    let root = temp_dir("magnet");
    let library = open(&root);
    assert!(library.list().is_empty());

    assert_eq!(
        library
            .add_magnet(&format!("  {MAGNET}\n"), &root.join("out"))
            .unwrap(),
        MAGNET_ID
    );
    assert!(library
        .add_magnet(MAGNET, &root.join("out"))
        .unwrap_err()
        .contains("already"));
    assert_eq!(
        library
            .add_magnet("https://example.com/file", &root.join("out"))
            .unwrap_err(),
        "Not a magnet link."
    );
    let views = wait_for(&library, "metadata search", |v| v[0].state == "metadata").await;
    assert_eq!(
        (views.len(), views[0].name.as_str(), views[0].total_bytes),
        (1, "Sample Name", 0)
    );

    library.pause(MAGNET_ID).unwrap();
    wait_for(&library, "pause", |v| v[0].state == "paused").await;
    assert!(library
        .pause("ffffffffffffffffffffffffffffffffffffffff")
        .is_err());

    // A restart keeps the entry and does not start a paused download.
    drop(library);
    let library = open(&root);
    let views = library.list();
    assert_eq!(
        (views.len(), views[0].state, views[0].name.as_str()),
        (1, "paused", "Sample Name")
    );

    library.resume(MAGNET_ID).unwrap();
    wait_for(&library, "resume", |v| v[0].state == "metadata").await;

    library.remove(MAGNET_ID).unwrap();
    assert!(library.list().is_empty());
    assert!(library.remove(MAGNET_ID).is_err());
    drop(library);
    assert!(open(&root).list().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn torrent_files_complete_and_stay_complete() {
    let root = temp_dir("torrent");
    let data: Vec<u8> = (0..50_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let file = torrent("sample.bin", &data);

    // The data is already in place, so the download finishes without peers.
    std::fs::create_dir_all(root.join("out")).unwrap();
    std::fs::write(root.join("out/sample.bin"), &data).unwrap();

    let library = open(&root);
    assert!(library
        .add_torrent(b"not a torrent", &root.join("out"))
        .is_err());
    assert!(library
        .add_torrent(&vec![b'd'; (16 << 20) + 1], &root.join("out"))
        .unwrap_err()
        .contains("too large"));
    assert!(
        library.list().is_empty(),
        "rejected files leave nothing behind"
    );

    let id = library.add_torrent(&file, &root.join("out")).unwrap();
    let saved = root.join("data/torrents").join(format!("{id}.torrent"));
    assert_eq!(std::fs::read(&saved).unwrap(), file);
    assert!(library
        .add_torrent(&file, &root.join("out"))
        .unwrap_err()
        .contains("already"));

    let views = wait_for(&library, "completion", |v| v[0].state == "complete").await;
    assert_eq!(
        (
            views[0].name.as_str(),
            views[0].done_bytes,
            views[0].total_bytes
        ),
        ("sample.bin", 50_000, 50_000)
    );
    assert_eq!(views[0].checked, None);
    library.pause(&id).unwrap();
    assert_eq!(
        library.list()[0].state,
        "complete",
        "a finished download cannot be paused"
    );

    drop(library);
    let library = open(&root);
    let views = library.list();
    assert_eq!(
        (views[0].state, views[0].done_bytes, views[0].rate),
        ("complete", 50_000, 0)
    );

    // Removing forgets the download but never deletes what was downloaded.
    library.remove(&id).unwrap();
    assert!(!saved.exists());
    assert_eq!(std::fs::read(root.join("out/sample.bin")).unwrap(), data);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_damaged_list_file_is_ignored() {
    let root = temp_dir("damaged");
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::write(root.join("data/downloads.json"), b"{ not json").unwrap();
    assert!(open(&root).list().is_empty());

    // A paused download shows the progress remembered from last time.
    let entry = format!(
        r#"[{{"id":"{MAGNET_ID}","source":"{MAGNET}","name":"x","total_bytes":1000,"done_bytes":400,"paused":true}}]"#
    );
    std::fs::write(root.join("data/downloads.json"), entry).unwrap();
    let views = open(&root).list();
    assert_eq!(
        (views[0].state, views[0].done_bytes, views[0].total_bytes),
        ("paused", 400, 1000)
    );
    // A list saved before folders could be picked uses the default folder.
    assert_eq!(views[0].folder, root.join("out").to_string_lossy());

    // Entries whose id could not be a real one are dropped.
    let entry = r#"[{"id":"../../escape","source":"magnet:?xt=urn:btih:00","name":"x"}]"#;
    std::fs::write(root.join("data/downloads.json"), entry).unwrap();
    assert!(open(&root).list().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn each_download_keeps_the_folder_it_was_added_with() {
    let root = temp_dir("folders");
    let data: Vec<u8> = (0..40_000u32).map(|i| (i % 241) as u8).collect();
    let file = torrent("picked.bin", &data);
    let picked = root.join("card");
    std::fs::create_dir_all(&picked).unwrap();
    std::fs::write(picked.join("picked.bin"), &data).unwrap();

    let library = open(&root);
    library.add_torrent(&file, &picked).unwrap();
    library.add_magnet(MAGNET, &root.join("out")).unwrap();
    let views = wait_for(&library, "completion", |v| v[0].state == "complete").await;
    assert_eq!(views[0].folder, picked.to_string_lossy());
    assert_eq!(views[1].folder, root.join("out").to_string_lossy());
    assert!(
        !root.join("out/picked.bin").exists(),
        "nothing is written to the default folder"
    );

    // The folder is remembered, whatever is picked for later downloads.
    drop(library);
    let views = open(&root).list();
    assert_eq!(views[0].folder, picked.to_string_lossy());
    assert_eq!(views[1].folder, root.join("out").to_string_lossy());
    std::fs::remove_dir_all(root).unwrap();
}
