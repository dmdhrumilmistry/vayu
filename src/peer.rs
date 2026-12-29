//! Peer wire protocol (BEP 3) with the fast (BEP 6) and extension (BEP 10)
//! protocols, metadata exchange (BEP 9) and peer exchange (BEP 11).
//!
//! This client only downloads: it never unchokes a peer, never answers a
//! block request and never advertises the pieces it holds.

use crate::bencode;
use crate::bitfield::Bitfield;
use crate::error::{bail, Result};
use crate::metainfo::info_hash as hash_info;
use crate::picker::{BlockResult, BLOCK};
use crate::session::Ctx;
use crate::util::{compact_v4, compact_v6, lock};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const PROTOCOL: &[u8; 20] = b"\x13BitTorrent protocol";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_TIMEOUT: Duration = Duration::from_secs(45);
/// A peer that owes us blocks but delivers nothing for this long is dropped.
const SNUB_TIMEOUT: Duration = Duration::from_secs(30);
/// A peer that provides nothing at all for this long is dropped.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const KEEPALIVE: Duration = Duration::from_secs(60);

const READ_BUFFER: usize = 64 * 1024;
/// Largest message accepted from a peer (bigger bitfields raise this).
const MAX_MESSAGE: usize = 256 * 1024;
/// Largest metadata (info dictionary) accepted over the wire.
pub const MAX_METADATA: usize = 8 << 20;
const MAX_PIPELINE: usize = 1024;
const MIN_PIPELINE: usize = 8;

// Message ids.
const CHOKE: u8 = 0;
const UNCHOKE: u8 = 1;
const INTERESTED: u8 = 2;
const HAVE: u8 = 4;
const BITFIELD: u8 = 5;
const REQUEST: u8 = 6;
const PIECE: u8 = 7;
const HAVE_ALL: u8 = 0x0e;
const HAVE_NONE: u8 = 0x0f;
const REJECT: u8 = 0x10;
const EXTENDED: u8 = 20;

// Extension ids we assign to incoming extended messages.
const UT_METADATA: u8 = 1;
const UT_PEX: u8 = 2;
const EXT_HANDSHAKE: &[u8] = b"d1:md11:ut_metadatai1e6:ut_pexi2ee1:v10:vayu 0.1.0e";

fn push_msg(out: &mut Vec<u8>, id: u8, payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32 + 1).to_be_bytes());
    out.push(id);
    out.extend_from_slice(payload);
}

fn push_ext(out: &mut Vec<u8>, ext_id: u8, payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32 + 2).to_be_bytes());
    out.push(EXTENDED);
    out.push(ext_id);
    out.extend_from_slice(payload);
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// A handshaken connection with a framed, cancellation-safe reader.
struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    max_msg: usize,
    fast: bool,
    ext: bool,
}

impl Conn {
    async fn open(addr: SocketAddr, info_hash: &[u8; 20], peer_id: &[u8; 20]) -> Result<Conn> {
        let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await??;
        let _ = stream.set_nodelay(true);
        let mut hello = [0u8; 68];
        hello[..20].copy_from_slice(PROTOCOL);
        hello[25] = 0x10; // extension protocol
        hello[27] = 0x04; // fast extension
        hello[28..48].copy_from_slice(info_hash);
        hello[48..].copy_from_slice(peer_id);
        let mut reply = [0u8; 68];
        timeout(HANDSHAKE_TIMEOUT, async {
            stream.write_all(&hello).await?;
            stream.read_exact(&mut reply).await
        })
        .await??;
        if reply[..20] != PROTOCOL[..] || reply[28..48] != info_hash[..] {
            bail!("peer answered for a different protocol or torrent");
        }
        if reply[48..] == peer_id[..] {
            bail!("connected to ourselves");
        }
        Ok(Conn {
            stream,
            buf: vec![0; READ_BUFFER],
            start: 0,
            end: 0,
            max_msg: MAX_MESSAGE,
            fast: reply[27] & 0x04 != 0,
            ext: reply[25] & 0x10 != 0,
        })
    }

    /// Greets the peer: our extension handshake, and "have none" so that
    /// nobody ever asks us for data.
    async fn greet(&mut self) -> Result<()> {
        let mut out = Vec::with_capacity(EXT_HANDSHAKE.len() + 16);
        if self.ext {
            push_ext(&mut out, 0, EXT_HANDSHAKE);
        }
        if self.fast {
            push_msg(&mut out, HAVE_NONE, &[]);
        }
        self.send(&out).await
    }

    async fn send(&mut self, data: &[u8]) -> Result<()> {
        if !data.is_empty() {
            timeout(WRITE_TIMEOUT, self.stream.write_all(data)).await??;
        }
        Ok(())
    }

    /// Returns the buffer range of the next complete message, skipping keep-alives.
    fn next_frame(&mut self) -> Result<Option<(usize, usize)>> {
        loop {
            if self.end - self.start < 4 {
                return Ok(None);
            }
            let len = be32(&self.buf[self.start..]) as usize;
            if len == 0 {
                self.start += 4;
                continue;
            }
            if len > self.max_msg {
                bail!("peer sent an oversized message ({len} bytes)");
            }
            if self.end - self.start < 4 + len {
                return Ok(None);
            }
            let body = self.start + 4;
            self.start = body + len;
            return Ok(Some((body, body + len)));
        }
    }

    /// Reads more bytes from the socket. Safe to cancel: it performs a single
    /// read and all buffer housekeeping beforehand is idempotent.
    async fn fill(&mut self) -> Result<()> {
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
        } else if self.start > 0 && self.buf.len() - self.end < self.buf.len() / 2 {
            self.buf.copy_within(self.start..self.end, 0);
            self.end -= self.start;
            self.start = 0;
        }
        if self.end == self.buf.len() {
            // A single message larger than the buffer (bounded by max_msg).
            let need = 4 + be32(&self.buf[self.start..]) as usize;
            self.buf.resize(need.max(self.buf.len() + 1), 0);
        }
        let n = self.stream.read(&mut self.buf[self.end..]).await?;
        if n == 0 {
            bail!("peer closed the connection");
        }
        self.end += n;
        Ok(())
    }
}

/// Requests owed to us by one peer; handed back to the picker when the
/// connection ends for any reason.
struct Inflight {
    ctx: Arc<Ctx>,
    list: Vec<(u32, u32)>,
}

impl Inflight {
    fn remove(&mut self, index: u32, block: u32) -> bool {
        match self.list.iter().position(|x| *x == (index, block)) {
            Some(pos) => {
                self.list.swap_remove(pos);
                true
            }
            None => false,
        }
    }
}

impl Drop for Inflight {
    fn drop(&mut self) {
        if !self.list.is_empty() {
            lock(&self.ctx.state).release(&self.list);
        }
    }
}

struct Peer {
    addr: SocketAddr,
    have: Bitfield,
    choked: bool,
    interested: bool,
    check_interest: bool,
    inflight: Inflight,
    /// Target number of outstanding requests, adapted to the peer's speed.
    depth: usize,
    /// The peer's own limit on queued requests.
    reqq: usize,
    blocks_this_tick: usize,
    last_block: Instant,
    out: Vec<u8>,
    picks: Vec<(u32, u32)>,
}

impl Peer {
    fn handle(&mut self, ctx: &Arc<Ctx>, msg: &[u8]) -> Result<()> {
        let n_pieces = ctx.info.n_pieces();
        let (id, body) = (msg[0], &msg[1..]);
        match id {
            CHOKE => {
                self.choked = true;
                lock(&ctx.state).release(&self.inflight.list);
                self.inflight.list.clear();
            }
            UNCHOKE => self.choked = false,
            HAVE => {
                if body.len() != 4 || be32(body) as usize >= n_pieces {
                    bail!("invalid have message");
                }
                self.have.set(be32(body) as usize);
                self.check_interest = true;
            }
            BITFIELD => {
                let Some(bf) = Bitfield::from_wire(body, n_pieces) else {
                    bail!("invalid bitfield");
                };
                self.have = bf;
                self.check_interest = true;
            }
            HAVE_ALL => {
                self.have.set_all();
                self.check_interest = true;
            }
            HAVE_NONE => self.have = Bitfield::new(n_pieces),
            PIECE => {
                if body.len() < 8 {
                    bail!("invalid piece message");
                }
                let (index, begin, data) = (be32(body), be32(&body[4..]), &body[8..]);
                self.inflight.remove(index, begin / BLOCK);
                self.last_block = Instant::now();
                self.blocks_this_tick += 1;
                ctx.received.fetch_add(data.len() as u64, Ordering::Relaxed);
                let result = lock(&ctx.state).on_block(index, begin, data, self.addr);
                match result {
                    BlockResult::Invalid => bail!("peer sent an invalid block"),
                    BlockResult::Complete {
                        index,
                        buf,
                        contributors,
                    } => {
                        ctx.verify(index, buf, contributors);
                    }
                    BlockResult::Stored | BlockResult::Ignored => {}
                }
            }
            REJECT => {
                if body.len() == 12 {
                    let (index, block) = (be32(body), be32(&body[4..]) / BLOCK);
                    if self.inflight.remove(index, block) {
                        lock(&ctx.state).release(&[(index, block)]);
                    }
                }
            }
            EXTENDED if !body.is_empty() => self.handle_extended(ctx, body[0], &body[1..]),
            // Requests, interest and everything else are ignored: we do not upload.
            _ => {}
        }
        Ok(())
    }

    fn handle_extended(&mut self, ctx: &Arc<Ctx>, ext_id: u8, payload: &[u8]) {
        let Ok((v, _)) = bencode::decode_prefix(payload) else {
            return;
        };
        match ext_id {
            0 => {
                if let Some(q) = v.int(b"reqq") {
                    self.reqq = q.clamp(1, MAX_PIPELINE as i64) as usize;
                }
            }
            UT_PEX if ctx.pex => {
                let v4 = compact_v4(v.bytes(b"added").unwrap_or(&[]), 100);
                let v6 = compact_v6(v.bytes(b"added6").unwrap_or(&[]), 100);
                for addr in v4.chain(v6) {
                    let _ = ctx.peer_tx.try_send(addr);
                }
            }
            _ => {}
        }
    }

    /// Queues an interest declaration and block requests as appropriate.
    fn update(&mut self, ctx: &Arc<Ctx>) {
        if self.check_interest {
            self.check_interest = false;
            if !self.interested && self.have.has_any_not_in(&lock(&ctx.state).have) {
                self.interested = true;
                push_msg(&mut self.out, INTERESTED, &[]);
            }
        }
        if self.choked || !self.interested {
            return;
        }
        let target = self.depth.min(self.reqq);
        let outstanding = self.inflight.list.len();
        if outstanding * 2 > target {
            return;
        }
        self.picks.clear();
        lock(&ctx.state).pick(
            &ctx.info,
            self.addr,
            &self.have,
            outstanding == 0,
            target - outstanding,
            &mut self.picks,
        );
        if outstanding == 0 && !self.picks.is_empty() {
            // The snub clock starts when we begin waiting for data.
            self.last_block = Instant::now();
        }
        for &(index, block) in &self.picks {
            let begin = block * BLOCK;
            let len = (ctx.info.piece_len(index as usize) as u32 - begin).min(BLOCK);
            let mut req = [0u8; 12];
            req[..4].copy_from_slice(&index.to_be_bytes());
            req[4..8].copy_from_slice(&begin.to_be_bytes());
            req[8..].copy_from_slice(&len.to_be_bytes());
            push_msg(&mut self.out, REQUEST, &req);
            self.inflight.list.push((index, block));
        }
    }

    fn on_tick(&mut self, ctx: &Arc<Ctx>) -> Result<()> {
        if ctx.handle.is_paused() {
            bail!("download paused");
        }
        if lock(&ctx.state).banned.contains(&self.addr.ip()) {
            bail!("peer banned for sending corrupt data");
        }
        let quiet = self.last_block.elapsed();
        if quiet > IDLE_TIMEOUT || (!self.inflight.list.is_empty() && quiet > SNUB_TIMEOUT) {
            bail!("peer is not delivering data");
        }
        // Keep roughly two seconds of work queued on fast peers.
        self.depth = (self.depth / 2)
            .max(self.blocks_this_tick * 2)
            .clamp(MIN_PIPELINE, MAX_PIPELINE);
        self.blocks_this_tick = 0;
        Ok(())
    }
}

/// Connects to `addr` and downloads from it until the connection ends.
pub async fn run(ctx: Arc<Ctx>, addr: SocketAddr) -> Result<()> {
    let mut conn = Conn::open(addr, &ctx.info_hash, &ctx.peer_id).await?;
    let n_pieces = ctx.info.n_pieces();
    conn.max_msg = MAX_MESSAGE.max(n_pieces.div_ceil(8) + 1);
    conn.greet().await?;

    let mut peer = Peer {
        addr,
        have: Bitfield::new(n_pieces),
        choked: true,
        interested: false,
        check_interest: false,
        inflight: Inflight {
            ctx: ctx.clone(),
            list: Vec::new(),
        },
        depth: MIN_PIPELINE,
        reqq: 250,
        blocks_this_tick: 0,
        last_block: Instant::now(),
        out: Vec::new(),
        picks: Vec::new(),
    };
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_sent = Instant::now();

    loop {
        while let Some((a, b)) = conn.next_frame()? {
            peer.handle(&ctx, &conn.buf[a..b])?;
        }
        peer.update(&ctx);
        if !peer.out.is_empty() {
            conn.send(&peer.out).await?;
            peer.out.clear();
            last_sent = Instant::now();
        }
        tokio::select! {
            r = conn.fill() => r?,
            _ = tick.tick() => {
                peer.on_tick(&ctx)?;
                if last_sent.elapsed() > KEEPALIVE {
                    conn.send(&[0, 0, 0, 0]).await?;
                    last_sent = Instant::now();
                }
            }
        }
    }
}

/// Connects to `addr` and fetches the torrent's info dictionary (magnet links).
/// The result is verified against the info hash before it is returned.
pub async fn fetch_metadata(
    addr: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
) -> Result<Vec<u8>> {
    timeout(METADATA_TIMEOUT, async {
        let mut conn = Conn::open(addr, &info_hash, &peer_id).await?;
        if !conn.ext {
            bail!("peer does not support metadata exchange");
        }
        conn.greet().await?;
        let mut meta: Vec<u8> = Vec::new();
        let mut got: Vec<bool> = Vec::new();
        let mut remaining = 0usize;
        let mut out = Vec::new();
        loop {
            while let Some((a, b)) = conn.next_frame()? {
                let msg = &conn.buf[a..b];
                if msg[0] != EXTENDED || msg.len() < 2 {
                    continue;
                }
                let payload = &msg[2..];
                match msg[1] {
                    0 if meta.is_empty() => {
                        let (v, _) = bencode::decode_prefix(payload)?;
                        let id = v.get(b"m").and_then(|m| m.int(b"ut_metadata")).unwrap_or(0);
                        let size = v.int(b"metadata_size").unwrap_or(0);
                        if !(1..=255).contains(&id) || size < 1 || size > MAX_METADATA as i64 {
                            bail!("peer cannot provide metadata");
                        }
                        meta = vec![0; size as usize];
                        remaining = meta.len().div_ceil(BLOCK as usize);
                        got = vec![false; remaining];
                        for piece in 0..remaining {
                            let req = format!("d8:msg_typei0e5:piecei{piece}ee");
                            push_ext(&mut out, id as u8, req.as_bytes());
                        }
                    }
                    UT_METADATA if !meta.is_empty() => {
                        let (v, used) = bencode::decode_prefix(payload)?;
                        match v.int(b"msg_type") {
                            Some(1) => {
                                let piece = v.int(b"piece").unwrap_or(-1);
                                if piece < 0 || piece as usize >= got.len() {
                                    bail!("invalid metadata piece");
                                }
                                let piece = piece as usize;
                                let begin = piece * BLOCK as usize;
                                let data = &payload[used..];
                                if data.len() != (meta.len() - begin).min(BLOCK as usize) {
                                    bail!("invalid metadata piece size");
                                }
                                if !got[piece] {
                                    got[piece] = true;
                                    remaining -= 1;
                                    meta[begin..begin + data.len()].copy_from_slice(data);
                                }
                                if remaining == 0 {
                                    if hash_info(&meta) != info_hash {
                                        bail!("metadata does not match the info hash");
                                    }
                                    return Ok(meta);
                                }
                            }
                            Some(2) => bail!("peer refused to send metadata"),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            if !out.is_empty() {
                conn.send(&out).await?;
                out.clear();
            }
            conn.fill().await?;
        }
    })
    .await?
}
