# vayu

A lean, fast, download-only BitTorrent client for the command line.

```bash
vayu ubuntu.torrent
```

```bash
vayu -o ~/Downloads "magnet:?xt=urn:btih:..."
```

vayu downloads a torrent, verifies every piece, and exits. It never uploads.

## Install

Requires Rust 1.88 or newer.

```bash
cargo install --path .
```

The release profile is tuned for speed and size (LTO, one codegen unit, stripped);
the resulting binary is about 4.5 MB.

## Usage

```
vayu [OPTIONS] <TORRENT_FILE | MAGNET_LINK>

-o, --output <DIR>          Directory to download into [default: .]
-p, --max-peers <N>         Maximum simultaneous peer connections [default: 50]
-m, --memory <MIB>          Memory budget for pieces in flight, in MiB [default: 64]
    --peer <IP:PORT>        Connect to this peer as well (repeatable)
    --sequential            Download pieces in order instead of at random
    --no-dht                Do not use the distributed hash table
    --dht-node <HOST:PORT>  Use this DHT bootstrap node instead of the defaults (repeatable)
    --allow-local           Allow peers and trackers on loopback/private networks
    --announce-port <N>     Port reported to trackers [default: 6881]
-q, --quiet                 Print nothing but errors
```

Press Ctrl-C to stop. Running the same command again resumes: pieces already on
disk are re-hashed, and only the ones that verify are kept.

Exit codes: `0` complete, `1` error, `2` bad arguments, `130` interrupted.

## No seeding

This is a design constraint, not a setting. vayu:

- opens no listening port, so no peer can connect to it;
- never unchokes a peer and ignores every block request;
- tells peers it has no pieces, and tells trackers `uploaded=0`;
- sends trackers a `stopped` event and exits the moment the download is verified.

Be aware of what that means. BitTorrent depends on people uploading; a client
that only takes is a burden on public swarms, and private trackers that enforce
a share ratio will penalise or ban an account that uses one.

## Why it is light

- **One I/O thread.** A single-threaded async runtime drives every socket. A
  small worker pool (at most four threads) hashes and writes pieces.
- **Bounded memory.** Pieces are assembled in memory and several peers feed the
  same piece, so the number of partial pieces is capped by `--memory` however
  many peers are connected. Finished buffers are reused.
- **Cheap piece selection.** Bitmaps are scanned 64 pieces at a time; there is
  no per-piece availability table to maintain.
- **Adaptive pipelining.** Each peer's request queue grows with its measured
  speed, and requests are sent in batches to keep system calls down.
- **Few dependencies.** `tokio`, `sha1` (hardware-accelerated where available),
  `getrandom`, and `ureq` with `rustls` for HTTPS trackers.

Measured on a 4-core Linux machine downloading a 1 GiB torrent from a seeder on
loopback: 1.8 s wall time (about 580 MiB/s), 1.4 s of CPU time, 26 MiB peak
memory. With `--memory 8` the peak was 13 MiB. Real-world speed depends on the
swarm and your connection.

## Security

- **Verified before written.** A piece reaches the disk only after its SHA-1
  matches the torrent. Magnet metadata is checked against the info hash.
- **Confined to the output directory.** Path components from the torrent are
  sanitised (`..`, separators, control characters, reserved Windows names),
  duplicate paths are rejected, and symlinks leading out of the output directory
  are refused.
- **Hostile input is bounded.** The bencode decoder limits nesting and size;
  peer messages, metadata, tracker responses and peer lists all have hard caps.
- **No local-network probing.** Peers and trackers on loopback, private and
  other non-routable addresses are refused unless `--allow-local` is given.
- **Corrupt peers are banned.** A piece that fails verification is fetched again
  from one peer at a time, so the peer responsible is identified and banned
  rather than guessed at.
- **TLS is verified.** HTTPS trackers are checked against the bundled Mozilla
  root certificates. There is no option to turn verification off.
- **Little to fingerprint.** A fresh random peer ID every run, a random DHT node
  ID per lookup, and read-only DHT participation.
- **No `unsafe`.** The crate is built with `#![forbid(unsafe_code)]`.
- **Private torrents are respected.** DHT and peer exchange are disabled for them.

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

## Supported

- `.torrent` files and magnet links (BEP 9 metadata exchange)
- HTTP, HTTPS and UDP trackers (BEP 3, 15, 23), including IPv6 peers
- DHT peer lookup (BEP 5, read-only per BEP 43)
- Peer exchange (BEP 11), fast extension (BEP 6), extension protocol (BEP 10)
- Multi-file torrents, padding files (BEP 47), resume after interruption

## Not supported

- Seeding or uploading of any kind
- BitTorrent v2-only torrents (hybrid torrents work through their v1 half)
- Protocol encryption (MSE/PE) and uTP; peers that require either are skipped
- Web seeds, selecting individual files, several torrents in one run
- IPv6 DHT

## Development

```bash
cargo test
```

The end-to-end tests in `tests/e2e.rs` run complete downloads against an
in-process tracker, DHT node and seeders, including one that sends corrupt data.
