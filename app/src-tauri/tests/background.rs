//! The notice shown while downloads run in the background.

use vayu_app::background::{finished, status};
use vayu_app::library::View;

fn view(id: &str, state: &'static str, done: u64, total: u64, rate: u64) -> View {
    View {
        id: id.into(),
        name: format!("name-{id}"),
        state,
        error: None,
        done_bytes: done,
        total_bytes: total,
        checked: None,
        rate,
        peers: 0,
        eta_secs: None,
        folder: String::new(),
    }
}

#[test]
fn only_working_downloads_keep_the_notice_up() {
    let idle = [
        view("a", "paused", 10, 100, 0),
        view("b", "complete", 100, 100, 0),
        view("c", "failed", 0, 100, 0),
        view("d", "stopped", 0, 100, 0),
    ];
    let none = status(&idle);
    assert_eq!((none.active, none.title.as_str()), (0, ""));
    assert_eq!(status(&[]).active, 0);

    let one = status(&[
        view("a", "downloading", 250, 1000, 2 << 20),
        idle[0].clone(),
    ]);
    assert_eq!(
        (
            one.active,
            one.title.as_str(),
            one.text.as_str(),
            one.percent
        ),
        (1, "name-a", "25% · 2.0 MiB/s", 25)
    );

    // Several downloads are summed; paused ones are left out.
    let many = status(&[
        view("a", "downloading", 100, 1000, 512),
        view("b", "verifying", 500, 1000, 0),
        idle[0].clone(),
    ]);
    assert_eq!(
        (
            many.active,
            many.title.as_str(),
            many.text.as_str(),
            many.percent
        ),
        (2, "Downloading 2 items", "30% · 512 B/s", 30)
    );

    // Progress is unknown until every working download knows its size.
    let early = status(&[
        view("a", "metadata", 0, 0, 0),
        view("b", "downloading", 500, 1000, 0),
    ]);
    assert_eq!((early.percent, early.text.as_str()), (-1, "Getting ready"));
}

#[test]
fn a_download_is_announced_once_when_it_completes() {
    let before = [
        view("a", "downloading", 900, 1000, 0),
        view("b", "paused", 0, 1000, 0),
        view("c", "complete", 1000, 1000, 0),
    ];
    let after = [
        view("a", "complete", 1000, 1000, 0),
        view("b", "paused", 0, 1000, 0),
        view("c", "complete", 1000, 1000, 0),
        view("d", "complete", 1000, 1000, 0),
    ];
    assert_eq!(finished(&before, &after), ["name-a"]);
    assert!(finished(&after, &after).is_empty());
    assert!(finished(&[], &after).is_empty());
}
