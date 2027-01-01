<div align="center">

<img src="docs/logo.svg" alt="vayu logo" width="112" height="112">

# vayu

**A lean, fast, download-only BitTorrent client for the command line.**

[![CI](https://github.com/dmdhrumilmistry/vayu/actions/workflows/ci.yml/badge.svg)](https://github.com/dmdhrumilmistry/vayu/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/dmdhrumilmistry/vayu?sort=semver)](https://github.com/dmdhrumilmistry/vayu/releases/latest)
![Platforms](https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-informational)
![unsafe forbidden](https://img.shields.io/badge/unsafe-forbidden-success)

[Documentation](https://dmdhrumilmistry.github.io/vayu/) · [Releases](https://github.com/dmdhrumilmistry/vayu/releases) · [Report a bug](https://github.com/dmdhrumilmistry/vayu/issues)

</div>

vayu downloads a torrent, verifies every piece, and exits. It never uploads.

```bash
vayu -o ~/Downloads "magnet:?xt=urn:btih:..."
```

```text
ubuntu-24.04-desktop-amd64.iso  (5.78 GiB, 22140 pieces, 1 file)
 42.7%  2.47 GiB / 5.78 GiB  38.21 MiB/s  47 peers  eta 1m26s
```

<sub>The name is Sanskrit for *wind*. The logo is a gust of wind with a single
arrow pointing down: fast, light, and one direction only.</sub>

## Contents

- [Install](#install)
- [Usage](#usage)
- [No seeding](#no-seeding)
- [Why it is light](#why-it-is-light)
- [Security](#security)
- [Portability](#portability)
- [What is and is not supported](#what-is-and-is-not-supported)
- [Desktop and Android app](#desktop-and-android-app)
- [Use as a library](#use-as-a-library)
- [Development](#development)

## Install

### Quick install

**Linux and macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.ps1 | iex
```

The installer:

1. detects your operating system and CPU architecture;
2. downloads the matching archive from the latest GitHub release;
3. checks it against the release's `SHA256SUMS` and stops on a mismatch;
4. puts the binary in `~/.local/bin` (Linux, macOS) or
   `%LOCALAPPDATA%\vayu\bin` (Windows), which it also adds to your user `PATH`
   on Windows.

It needs no administrator rights and touches nothing outside that directory.

| Platform | Architectures | Archive |
| --- | --- | --- |
| Linux (static, no libc dependency) | x86_64 | `vayu-x86_64-unknown-linux-musl.tar.gz` |
| | aarch64 | `vayu-aarch64-unknown-linux-musl.tar.gz` |
| macOS | Intel | `vayu-x86_64-apple-darwin.tar.gz` |
| | Apple silicon | `vayu-aarch64-apple-darwin.tar.gz` |
| Windows | x86_64 | `vayu-x86_64-pc-windows-msvc.zip` |

### Installer options

| Variable | Default | Purpose |
| --- | --- | --- |
| `VAYU_VERSION` | `latest` | Release tag to install, for example `v0.1.0` |
| `VAYU_INSTALL_DIR` | `~/.local/bin` or `%LOCALAPPDATA%\vayu\bin` | Where the binary goes |
| `VAYU_BASE_URL` | GitHub releases | Download from a mirror instead (`install.sh` only) |

```bash
curl -fsSL https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.sh | VAYU_VERSION=v0.1.0 VAYU_INSTALL_DIR="$HOME/bin" sh
```

```powershell
$env:VAYU_VERSION = "v0.1.0"; irm https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.ps1 | iex
```

If `~/.local/bin` is not on your `PATH`, add it:

```bash
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.profile
```

### Manual download

Download the archive for your platform and `SHA256SUMS` from the
[latest release](https://github.com/dmdhrumilmistry/vayu/releases/latest),
verify, and unpack:

```bash
sha256sum --check --ignore-missing SHA256SUMS
```

```bash
tar -xzf vayu-x86_64-unknown-linux-musl.tar.gz && install -m 755 vayu ~/.local/bin/vayu
```

On macOS use `shasum -a 256 --check --ignore-missing SHA256SUMS`.

### From source

Any platform with Rust 1.88 or newer:

```bash
cargo install --git https://github.com/dmdhrumilmistry/vayu
```

On targets without a C compiler, add `--no-default-features` to build without
HTTPS tracker support.

### Verify, update, uninstall

```bash
vayu --version
```

To update, run the installer again; it replaces the binary in place.

To uninstall, delete the binary. vayu keeps no configuration or cache; the only
other file it ever writes is a small `.vayu-<hash>.resume` file next to an
unfinished download, removed automatically when the download completes.

```bash
rm ~/.local/bin/vayu
```

```powershell
Remove-Item -Recurse "$env:LOCALAPPDATA\vayu"
```

## Usage

```bash
vayu ubuntu.torrent
```

```bash
vayu --output ~/Downloads --max-peers 80 "magnet:?xt=urn:btih:..."
```

| Option | Default | Description |
| --- | --- | --- |
| `-o`, `--output <DIR>` | `.` | Directory to download into |
| `-p`, `--max-peers <N>` | `50` | Maximum simultaneous peer connections |
| `-m`, `--memory <MIB>` | `64` | Memory budget for pieces in flight |
| `-l`, `--list` | | Show the files in a `.torrent` file and exit |
| `--peer <IP:PORT>` | | Connect to this peer as well (repeatable) |
| `--sequential` | | Download pieces in order instead of at random |
| `--no-dht` | | Do not use the distributed hash table |
| `--dht-node <HOST:PORT>` | | Use this DHT bootstrap node instead of the defaults (repeatable) |
| `--allow-local` | | Allow peers and trackers on loopback and private networks |
| `--announce-port <N>` | `6881` | Port reported to trackers |
| `-q`, `--quiet` | | Print nothing but errors |

Press <kbd>Ctrl</kbd>+<kbd>C</kbd> to stop. Running the same command again
resumes: pieces already on disk are re-hashed, and only the ones that verify
are kept.

| Exit code | Meaning |
| --- | --- |
| `0` | Download complete and verified |
| `1` | Error |
| `2` | Bad arguments |
| `130` | Interrupted |

## No seeding

This is a design constraint, not a setting. vayu:

- opens no listening port, so no peer can connect to it;
- never unchokes a peer and ignores every block request;
- tells peers it has no pieces, and tells trackers `uploaded=0`;
- sends trackers a `stopped` event and exits the moment the download is verified.

> [!NOTE]
> BitTorrent depends on people uploading. A client that only takes is a burden
> on public swarms, and private trackers that enforce a share ratio will
> penalise or ban an account that uses one.

## Why it is light

| | |
| --- | --- |
| **One I/O thread** | A single-threaded async runtime drives every socket. A small worker pool (at most four threads) hashes and writes pieces. |
| **Bounded memory** | Pieces are assembled in memory and several peers feed the same piece, so the number of partial pieces is capped by `--memory` however many peers are connected. |
| **Cheap piece selection** | Bitmaps are scanned 64 pieces at a time; there is no per-piece availability table to maintain. |
| **Adaptive pipelining** | Each peer's request queue grows with its measured speed, and requests are sent in batches to keep system calls down. |
| **Few dependencies** | `tokio`, `sha1` (hardware-accelerated where available), `getrandom`, and `ureq` with `rustls` for HTTPS trackers. |

Measured on a 4-core Linux machine downloading a 1 GiB torrent from a seeder on
loopback:

| | Default | `--memory 8` |
| --- | --- | --- |
| Wall time | 1.8 s (about 580 MiB/s) | 3.4 s |
| CPU time | 1.4 s | 1.5 s |
| Peak memory | 26 MiB | 13 MiB |

Real-world speed depends on the swarm and your connection.

## Security

| | |
| --- | --- |
| **Verified before written** | A piece reaches the disk only after its SHA-1 matches the torrent. Magnet metadata is checked against the info hash. |
| **Confined to the output directory** | Path components from the torrent are sanitised (`..`, separators, control characters, reserved Windows names), duplicate paths are rejected, and symlinks leading out of the output directory are refused. |
| **Hostile input is bounded** | The bencode decoder limits nesting and size; peer messages, metadata, tracker responses and peer lists all have hard caps. |
| **No local-network probing** | Peers and trackers on loopback, private and other non-routable addresses are refused unless `--allow-local` is given. |
| **Corrupt peers are banned** | A piece that fails verification is fetched again from one peer at a time, so the peer responsible is identified and banned rather than guessed at. |
| **TLS is verified** | HTTPS trackers are checked against the bundled Mozilla root certificates. There is no option to turn verification off. |
| **Little to fingerprint** | A fresh random peer ID every run, a random DHT node ID per lookup, and read-only DHT participation. |
| **No `unsafe`** | The crate is built with `#![forbid(unsafe_code)]`. |
| **Private torrents are respected** | DHT and peer exchange are disabled for them. |

HTTP tracker requests honour the standard proxy environment variables. Peer
connections and UDP traffic do not go through a proxy.

## Portability

vayu uses only the Rust standard library and portable crates, with no
platform-specific code. CI builds and tests it on Linux, macOS and Windows.

HTTPS tracker support builds `ring`, which needs a C compiler for the target.
For targets where that is not available, build without it (HTTP and UDP
trackers, DHT and peer exchange still work):

```bash
cargo build --release --no-default-features
```

## What is and is not supported

| Supported | Not supported |
| --- | --- |
| `.torrent` files and magnet links (BEP 9) | Seeding or uploading of any kind |
| HTTP, HTTPS and UDP trackers (BEP 3, 15, 23), IPv6 peers | BitTorrent v2-only torrents (hybrids work through their v1 half) |
| DHT peer lookup (BEP 5, read-only per BEP 43) | Protocol encryption (MSE/PE) and uTP |
| Peer exchange (BEP 11), fast extension (BEP 6), extension protocol (BEP 10) | Web seeds, selecting individual files |
| Multi-file torrents, padding files (BEP 47), resume | Several torrents in one run, IPv6 DHT |

## Desktop and Android app

The same engine also runs behind a small window, for Linux, macOS, Windows and
Android. It lives in [`app/`](app) and is built with [Tauri](https://tauri.app):
the interface is plain HTML, CSS and JavaScript with no build step, and
everything else is the `vayu` crate.

- Paste a magnet link or open a `.torrent` file.
- See progress, speed, peers and time left for every download.
- Pause, resume and remove downloads. Removing never deletes downloaded files.
- The list survives a restart, and unfinished downloads carry on where they stopped.
- Download-only here too: there is no setting that turns seeding on.

**Android phones and tablets** (64-bit ARM, Android 7 or later) can install
`vayu-android-arm64.apk` from the
[latest release](https://github.com/dmdhrumilmistry/vayu/releases/latest). Open
it on the device and allow the browser or file manager to install apps when
asked. The desktop app has no packaged builds yet.

### Build the app from source

**Desktop** needs Rust, Node.js and, on Linux, the WebKitGTK development
packages (`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev` on Debian and Ubuntu).

```bash
cd app
npm ci
npm run tauri -- build
```

Files are saved to your Downloads folder.

**Android** also needs the Android SDK and NDK, with `ANDROID_HOME`, `NDK_HOME`
and `JAVA_HOME` set.

```bash
rustup target add aarch64-linux-android
cd app
npm ci
npm run tauri -- android build --apk --target aarch64
```

The result is an unsigned APK under
`app/src-tauri/gen/android/app/build/outputs/apk/`; sign it with your own key
before installing it.

### Where files go on Android

On Android, new downloads go to the shared Downloads folder. The picker at the
bottom of the window changes that:

| Choice | Where files go |
| --- | --- |
| Downloads | The shared `Download` folder, visible to every file manager |
| SD card | `Download` on the memory card, or the app's folder on the card where Android does not allow that. Offered only while a card is in |
| App folder | `Android/data/io.github.dmdhrumilmistry.vayu/files/Download`, which Android removes if the app is uninstalled |

The choice applies to new downloads; those already in the list stay where they
are. Android 10 and earlier ask for storage access first. Without it, files go
to the app folder.

Downloads keep running while the app is in the background, with their progress
in a notification. Two limits come from Android and the app respectively:
Android 15 and later allow about six hours of background downloading a day, and
swiping the app away from the recent apps list stops its downloads, which carry
on the next time it is opened.

## Use as a library

The command-line tool is a thin wrapper around the `vayu` crate, so the same
engine can sit behind a desktop or mobile interface.

```rust
use vayu::handle::{Handle, Phase};
use vayu::session::{run_with, Config};

let handle = Handle::new();
let download = tokio::spawn(run_with(
    Config { source: "magnet:?xt=urn:btih:...".into(), ..Config::default() },
    handle.clone(),
));

let mut updates = handle.subscribe();
while updates.changed().await.is_ok() {
    let p = updates.borrow().clone();
    println!("{:?} {:.1}% at {} B/s from {} peers", p.phase, p.fraction() * 100.0, p.rate, p.peers);
    if p.phase.is_finished() {
        break;
    }
}
```

| API | Purpose |
| --- | --- |
| `Handle::subscribe`, `Handle::progress` | Phase, bytes done, rate, peers, ETA and the torrent's file list |
| `Handle::pause`, `Handle::resume` | Drop all peers and reconnect later; verified data is kept |
| `Handle::cancel` | Stop and save progress for a later run |
| `Handle::set_limits` | Change the peer limit and memory budget while running |
| `manager::Manager` | Run several downloads at once under one shared peer limit and memory budget |
| `session::inspect` | Read a `.torrent` file's contents without downloading |

## Development

```bash
cargo test
```

The end-to-end tests in `tests/e2e.rs` run complete downloads against an
in-process tracker, DHT node and seeders, including one that sends corrupt data.
See [AGENTS.md](AGENTS.md) for the contributor guide.

### Releases

The release workflow compiles every supported target, builds and signs the
Android APK, and attaches them with their checksums and the signing
certificate's fingerprint. Start it in either way:

- **On GitHub:** Actions → Release → Run workflow, and enter the version. A new
  version is tagged from `main`. For an existing tag it adds the files the
  release is missing and leaves the others untouched.
- **From a clone**, with a JDK and the GitHub CLI: `scripts/release.sh` tags
  `main` with the version in `Cargo.toml`. Pushing a `v*` tag yourself does the
  same.

The version must match `Cargo.toml`, `app/src-tauri/Cargo.toml` and
`app/src-tauri/tauri.conf.json`; the workflow stops if it does not.

### Android signing key

Android accepts an update only if it is signed with the same key as the
installed app. The key is kept in two repository secrets,
`ANDROID_KEYSTORE_BASE64` and `ANDROID_KEYSTORE_PASSWORD`.

**Made by the workflow.** If the secrets are missing and no release has an APK
yet, the run makes the key. It encrypts a copy with
[age](https://age-encryption.org) to the SSH keys on the repository owner's
GitHub account and keeps it as the run's `android-signing-key` artifact for 90
days. Anyone signed in to GitHub can download that file, but only the owner's SSH
key opens it. To use other keys, set the `ANDROID_KEY_RECIPIENTS` variable to
comma-separated age or SSH public keys.

Save the key before the next release, which stops without it. The run's summary
page shows these commands with the run number filled in:

```bash
gh run download RUN_ID --repo dmdhrumilmistry/vayu -n android-signing-key
```

```bash
mkdir -p -m 700 ~/.vayu-release && age -d -i ~/.ssh/id_ed25519 android-signing-key.tar.age | tar -x -C ~/.vayu-release
```

```bash
scripts/release.sh --setup-only
```

**Made on your computer.** `scripts/release.sh --setup-only` makes the key in
`~/.vayu-release` if there is none, and stores it as the two secrets.

Either way, back up `~/.vayu-release` and never commit it. If the key is lost,
everyone has to uninstall the app before installing a newer version.
