//! Choosing where downloads are saved.

use std::path::{Path, PathBuf};
use vayu_app::locations::{display_path, Location, Locations};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vayu-loc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn location(id: &str, paths: &[&Path]) -> Location {
    Location {
        id: id.into(),
        label: id.to_uppercase(),
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
    }
}

#[test]
fn the_best_writable_location_is_used_until_another_is_picked() {
    let root = temp_dir("pick");
    // A file where a folder is wanted: nothing can be created under it.
    let blocked = root.join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let (shared, card, app) = (
        blocked.join("Download"),
        root.join("card/Download"),
        root.join("app"),
    );
    let offered = vec![
        location("downloads", &[&shared]),
        location("card", &[&shared, &card]),
        location("app", &[&app]),
    ];
    let locations = Locations::new(&root, Box::new(move || offered.clone()));

    // The first location cannot be written to, so it is not offered, and the
    // second falls back to its next folder.
    let usable = locations.usable();
    let ids: Vec<&str> = usable.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["card", "app"]);
    assert_eq!(usable[0].path, card);
    assert_eq!(usable[0].label, "CARD");
    assert!(card.is_dir(), "the folder is created when first offered");
    assert_eq!(locations.current().unwrap().id, "card");
    let leftovers = std::fs::read_dir(&card).unwrap().count();
    assert_eq!(leftovers, 0, "checking a folder leaves nothing in it");

    assert_eq!(locations.select("app").unwrap().path, app);
    assert_eq!(locations.current().unwrap().id, "app");
    assert!(locations.select("downloads").is_err());
    assert!(locations.select("nowhere").is_err());
    assert_eq!(
        locations.current().unwrap().id,
        "app",
        "a refused pick changes nothing"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_pick_is_remembered_and_dropped_when_the_storage_goes_away() {
    let root = temp_dir("remember");
    let (first, second) = (root.join("first"), root.join("second"));
    let both = vec![location("first", &[&first]), location("second", &[&second])];
    Locations::new(&root, Box::new(move || both.clone()))
        .select("second")
        .unwrap();

    let both = vec![location("first", &[&first]), location("second", &[&second])];
    let reopened = Locations::new(&root, Box::new(move || both.clone()));
    assert_eq!(reopened.current().unwrap().id, "second");

    // The picked storage is gone, as when a memory card is taken out.
    let only = vec![location("first", &[&first])];
    let without = Locations::new(&root, Box::new(move || only.clone()));
    assert_eq!(without.current().unwrap().id, "first");

    let none = Locations::new(&root, Box::new(Vec::new));
    assert!(none.current().is_none());
    assert!(none.usable().is_empty());

    // A damaged settings file means no pick, not a failure.
    std::fs::write(root.join("settings.json"), b"{ not json").unwrap();
    assert_eq!(reopened.current().unwrap().id, "first");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn storage_roots_are_shortened_for_display() {
    assert_eq!(
        display_path("/storage/emulated/0/Download"),
        "Internal storage/Download"
    );
    assert_eq!(
        display_path("/storage/1A2B-3C4D/Download"),
        "SD card/Download"
    );
    assert_eq!(
        display_path("/storage/self/primary/x"),
        "/storage/self/primary/x"
    );
    assert_eq!(display_path("/home/me/Downloads"), "/home/me/Downloads");
    assert_eq!(display_path("/storage/"), "/storage/");
}
