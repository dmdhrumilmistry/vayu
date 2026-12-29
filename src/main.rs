#![forbid(unsafe_code)]

use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use vayu::handle::{Handle, Phase, Progress};
use vayu::session::{self, Config, INTERRUPTED};
use vayu::util::{human_bytes, human_duration};

const HELP: &str = "\
vayu - a lean, fast, download-only BitTorrent client

USAGE:
    vayu [OPTIONS] <TORRENT_FILE | MAGNET_LINK>

OPTIONS:
    -o, --output <DIR>        Directory to download into [default: .]
    -p, --max-peers <N>       Maximum simultaneous peer connections [default: 50]
    -m, --memory <MIB>        Memory budget for pieces in flight, in MiB [default: 64]
    -l, --list                Show the files in a .torrent file and exit
        --peer <IP:PORT>      Connect to this peer as well (repeatable)
        --sequential          Download pieces in order instead of at random
        --no-dht              Do not use the distributed hash table
        --dht-node <HOST:PORT>  Use this DHT bootstrap node instead of the defaults (repeatable)
        --allow-local         Allow peers and trackers on loopback/private networks
        --announce-port <N>   Port reported to trackers [default: 6881]
    -q, --quiet               Print nothing but errors
    -h, --help                Show this help
    -V, --version             Show the version

vayu never uploads: it does not listen for connections, never serves blocks,
and exits as soon as the download is complete and verified.
";

struct Args {
    cfg: Config,
    quiet: bool,
    list: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut cfg = Config::default();
    let (mut quiet, mut list) = (false, false);
    let mut source = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let (flag, mut inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_owned(), Some(v.to_owned())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .take()
                .or_else(|| args.next())
                .ok_or(format!("{name} needs a value"))
        };
        fn num<T: std::str::FromStr>(name: &str, v: String) -> Result<T, String> {
            v.parse()
                .map_err(|_| format!("invalid value for {name}: {v}"))
        }
        match flag.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("vayu {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-o" | "--output" => cfg.output = PathBuf::from(value("--output")?),
            "-p" | "--max-peers" => {
                cfg.max_peers = num::<usize>("--max-peers", value("--max-peers")?)?.clamp(1, 500)
            }
            "-m" | "--memory" => {
                cfg.memory_mib = num::<usize>("--memory", value("--memory")?)?.clamp(1, 16384)
            }
            "--peer" => cfg
                .peers
                .push(num::<SocketAddr>("--peer", value("--peer")?)?),
            "--announce-port" => {
                cfg.announce_port = num("--announce-port", value("--announce-port")?)?
            }
            "--dht-node" => cfg.dht_nodes.push(value("--dht-node")?),
            "--sequential" => cfg.sequential = true,
            "--no-dht" => cfg.dht = false,
            "--allow-local" => cfg.allow_local = true,
            "-q" | "--quiet" => quiet = true,
            "-l" | "--list" => list = true,
            f if f.starts_with('-') && f.len() > 1 => return Err(format!("unknown option: {f}")),
            _ if source.is_none() => source = Some(arg),
            _ => return Err("only one torrent can be downloaded at a time".into()),
        }
    }
    cfg.source = source.ok_or("no torrent file or magnet link given (see --help)")?;
    Ok(Args { cfg, quiet, list })
}

/// Prints the contents of a `.torrent` file.
fn list_files(source: &str) -> Result<(), String> {
    if source.starts_with("magnet:") {
        return Err(
            "--list needs a .torrent file; a magnet link has no file list until it is downloaded"
                .into(),
        );
    }
    let t = session::inspect(source).map_err(|e| e.to_string())?;
    println!(
        "{}  ({}, {} pieces)",
        t.name,
        human_bytes(t.total_bytes),
        t.pieces
    );
    for f in &t.files {
        println!("{:>12}  {}", human_bytes(f.length), f.path.display());
    }
    Ok(())
}

fn progress_line(p: &Progress) -> Option<String> {
    match p.phase {
        Phase::FetchingMetadata => Some(format!(
            "Fetching metadata... {} peers found",
            p.peers_found
        )),
        Phase::Verifying => Some(format!(
            "Verifying existing data... {}/{} pieces",
            p.verified.0, p.verified.1
        )),
        Phase::Downloading => Some(format!(
            "{:5.1}%  {} / {}  {}/s  {} peers  eta {}",
            p.fraction() * 100.0,
            human_bytes(p.done_bytes),
            human_bytes(p.total_bytes),
            human_bytes(p.rate),
            p.peers,
            p.eta_secs.map_or("-".into(), human_duration),
        )),
        _ => None,
    }
}

/// Renders progress on stderr: redrawn in place on a terminal, one line every
/// ten seconds otherwise.
async fn render(handle: Handle) {
    let mut rx = handle.subscribe();
    let tty = std::io::stderr().is_terminal();
    let mut named = false;
    let mut last_line: Option<Instant> = None;
    loop {
        let p = rx.borrow_and_update().clone();
        {
            let mut err = std::io::stderr().lock();
            if let (false, Some(t)) = (named, &p.torrent) {
                named = true;
                let text = format!(
                    "{}  ({}, {} pieces, {} file{})",
                    t.name,
                    human_bytes(t.total_bytes),
                    t.pieces,
                    t.files.len(),
                    if t.files.len() == 1 { "" } else { "s" },
                );
                let _ = if tty {
                    writeln!(err, "\r{text:<78}")
                } else {
                    writeln!(err, "{text}")
                };
            }
            if let Some(text) = progress_line(&p) {
                if tty {
                    let _ = write!(err, "\r{text:<78}");
                    let _ = err.flush();
                } else if last_line.is_none_or(|at| at.elapsed() >= Duration::from_secs(10)) {
                    last_line = Some(Instant::now());
                    let _ = writeln!(err, "{text}");
                }
            }
        }
        if p.phase.is_finished() || rx.changed().await.is_err() {
            return;
        }
    }
}

fn main() -> ExitCode {
    let Args { cfg, quiet, list } = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("vayu: {e}");
            return ExitCode::from(2);
        }
    };
    if list {
        return match list_files(&cfg.source) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("vayu: {e}");
                ExitCode::FAILURE
            }
        };
    }
    // One thread drives all network I/O; a few workers hash and write pieces.
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 4);
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(workers + 3)
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("vayu: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let handle = Handle::new();
    let result = runtime.block_on(async {
        let on_interrupt = handle.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                on_interrupt.cancel();
            }
        });
        let renderer = (!quiet).then(|| tokio::spawn(render(handle.clone())));
        let result = session::run_with(cfg, handle.clone()).await;
        if let Some(renderer) = renderer {
            let _ = renderer.await;
        }
        result
    });
    // Do not wait for stragglers such as a slow tracker request.
    runtime.shutdown_background();
    match result {
        Ok(s) => {
            let rejected = handle.progress().rejected_pieces;
            if !quiet && rejected > 0 {
                eprintln!("\r{rejected} corrupt piece(s) were rejected and downloaded again");
            }
            if !quiet {
                let secs = s.elapsed.as_secs_f64().max(0.001);
                eprintln!(
                    "\rDone: {} in {} ({}/s) -> {}",
                    human_bytes(s.bytes),
                    human_duration(s.elapsed.as_secs()),
                    human_bytes((s.bytes as f64 / secs) as u64),
                    s.root.join(&s.name).display(),
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) if e.0 == INTERRUPTED => {
            eprintln!("\nInterrupted. Run the same command again to resume.");
            ExitCode::from(130)
        }
        Err(e) => {
            eprintln!("\nvayu: {e}");
            ExitCode::FAILURE
        }
    }
}
