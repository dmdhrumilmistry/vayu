//! What to tell the system about downloads while the window is not showing.
//! Used on Android, where work in the background needs a visible notice.

use crate::library::View;

/// The notice shown while downloads are running.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Status {
    /// Downloads that are doing work. Zero means the notice can go.
    pub active: usize,
    pub title: String,
    pub text: String,
    /// Overall progress from 0 to 100, or -1 while it is not known.
    pub percent: i32,
}

/// Whether a download in this state needs the app kept alive.
fn is_active(state: &str) -> bool {
    matches!(
        state,
        "starting" | "metadata" | "verifying" | "downloading" | "finishing"
    )
}

pub fn status(views: &[View]) -> Status {
    let active: Vec<&View> = views.iter().filter(|v| is_active(v.state)).collect();
    let (done, total, rate) = active.iter().fold((0u64, 0u64, 0u64), |(d, t, r), v| {
        (
            d.saturating_add(v.done_bytes.min(v.total_bytes)),
            t.saturating_add(v.total_bytes),
            r.saturating_add(v.rate),
        )
    });
    // Whole percent, so the notice changes only when there is something to see.
    let percent = if total == 0 || active.iter().any(|v| v.total_bytes == 0) {
        -1
    } else {
        (done.saturating_mul(100) / total) as i32
    };
    let title = match active.as_slice() {
        [] => String::new(),
        [one] => one.name.clone(),
        many => format!("Downloading {} items", many.len()),
    };
    let text = if active.is_empty() {
        String::new()
    } else if percent < 0 {
        "Getting ready".to_string()
    } else {
        format!("{percent}% · {}/s", size(rate))
    };
    Status {
        active: active.len(),
        title,
        text,
        percent,
    }
}

/// Names of downloads that were running in `before` and are complete in `after`.
pub fn finished(before: &[View], after: &[View]) -> Vec<String> {
    after
        .iter()
        .filter(|now| now.state == "complete")
        .filter(|now| {
            before
                .iter()
                .any(|was| was.id == now.id && is_active(was.state))
        })
        .map(|now| now.name.clone())
        .collect()
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}
