//! Download state: which pieces we have, which are in flight, and which block
//! each peer should request next.
//!
//! Pieces are assembled in memory and several peers can feed the same piece,
//! so the number of partially downloaded pieces (and therefore memory) stays
//! bounded by `max_active` no matter how many peers are connected.

use crate::bitfield::Bitfield;
use crate::metainfo::Info;
use crate::util::Rng;
use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};

pub const BLOCK: u32 = 16 * 1024;

const FREE: u8 = 0;
const REQUESTED: u8 = 1;
const RECEIVED: u8 = 2;

struct ActivePiece {
    index: u32,
    buf: Vec<u8>,
    blocks: Vec<u8>,
    free: u32,
    received: u32,
    contributors: Vec<IpAddr>,
    /// Set when the piece previously failed its hash check: it is then
    /// fetched from this single peer so that blame is unambiguous.
    owner: Option<SocketAddr>,
}

impl ActivePiece {
    fn take_free(&mut self, want: usize, out: &mut Vec<(u32, u32)>) {
        for (b, state) in self.blocks.iter_mut().enumerate() {
            if out.len() >= want || self.free == 0 {
                break;
            }
            if *state == FREE {
                *state = REQUESTED;
                self.free -= 1;
                out.push((self.index, b as u32));
            }
        }
    }
}

pub enum BlockResult {
    /// Stored; the piece still needs more blocks.
    Stored,
    /// The block completed its piece, which now needs verification.
    Complete {
        index: u32,
        buf: Vec<u8>,
        contributors: Vec<IpAddr>,
    },
    /// Duplicate or no longer wanted; harmless.
    Ignored,
    /// Violates the protocol; the peer should be dropped.
    Invalid,
}

pub struct State {
    /// Pieces verified and written to disk.
    pub have: Bitfield,
    /// Pieces not yet started.
    pending: Bitfield,
    pending_count: usize,
    active: Vec<ActivePiece>,
    /// Completed pieces currently being hashed and written.
    flushing: usize,
    max_active: usize,
    pool: Vec<Vec<u8>>,
    pub done: usize,
    /// Pieces that failed verification and must come from a single peer next time.
    suspect: HashSet<u32>,
    pub banned: HashSet<IpAddr>,
    pub connected: HashSet<SocketAddr>,
    pub fatal: Option<String>,
    rng: Rng,
    sequential: bool,
}

impl State {
    pub fn new(have: Bitfield, max_active: usize, sequential: bool) -> State {
        let n = have.len();
        let mut pending = Bitfield::new(n);
        pending.set_all();
        for i in (0..n).filter(|i| have.get(*i)) {
            pending.clear(i);
        }
        let done = have.count_ones();
        State {
            have,
            pending,
            pending_count: n - done,
            active: Vec::new(),
            flushing: 0,
            max_active: max_active.max(1),
            pool: Vec::new(),
            done,
            suspect: HashSet::new(),
            banned: HashSet::new(),
            connected: HashSet::new(),
            fatal: None,
            rng: Rng::new(),
            sequential,
        }
    }

    /// Exact number of verified bytes on disk (the last piece may be short).
    pub fn done_bytes(&self, info: &Info) -> u64 {
        let mut bytes = self.done as u64 * info.piece_length as u64;
        let last = self.have.len() - 1;
        if self.have.get(last) {
            bytes -= info.piece_length as u64 - info.piece_len(last) as u64;
        }
        bytes
    }

    /// Changes how many pieces may be assembled in memory at once.
    pub fn set_max_active(&mut self, max_active: usize) {
        self.max_active = max_active.max(1);
    }

    pub fn is_complete(&self) -> bool {
        self.done == self.have.len()
    }

    /// Chooses up to `want` blocks for `peer`, which advertises `peer_have`.
    /// `idle` says the peer has nothing outstanding, which makes it eligible
    /// to duplicate other peers' requests once every piece has been started.
    pub fn pick(
        &mut self,
        info: &Info,
        peer: SocketAddr,
        peer_have: &Bitfield,
        idle: bool,
        want: usize,
        out: &mut Vec<(u32, u32)>,
    ) {
        for p in self.active.iter_mut() {
            if out.len() >= want {
                return;
            }
            if !peer_have.get(p.index as usize) {
                continue;
            }
            match p.owner {
                Some(owner) if owner == peer => {}
                Some(owner) if self.connected.contains(&owner) => continue,
                Some(_) => {
                    // The owner left: start the piece over with this peer.
                    p.owner = Some(peer);
                    p.blocks.fill(FREE);
                    p.free = p.blocks.len() as u32;
                    p.received = 0;
                    p.contributors.clear();
                }
                None => {}
            }
            if p.free > 0 {
                p.take_free(want, out);
            }
        }
        while out.len() < want && self.active.len() + self.flushing < self.max_active {
            let start = if self.sequential {
                0
            } else {
                (self.rng.next_u64() % self.pending.word_count().max(1) as u64) as usize
            };
            let Some(index) = self.pending.first_common(peer_have, start) else {
                break;
            };
            self.pending.clear(index);
            self.pending_count -= 1;
            let len = info.piece_len(index);
            let n_blocks = len.div_ceil(BLOCK as usize);
            let mut buf = self.pool.pop().unwrap_or_default();
            buf.clear();
            buf.resize(len, 0);
            let mut piece = ActivePiece {
                index: index as u32,
                buf,
                blocks: vec![FREE; n_blocks],
                free: n_blocks as u32,
                received: 0,
                contributors: Vec::new(),
                owner: self.suspect.contains(&(index as u32)).then_some(peer),
            };
            piece.take_free(want, out);
            self.active.push(piece);
        }
        if out.is_empty() && idle && self.pending_count == 0 {
            // Endgame: race slow peers for the last outstanding blocks.
            let limit = want.min(4);
            for p in self
                .active
                .iter()
                .filter(|p| p.owner.is_none() && peer_have.get(p.index as usize))
            {
                for (b, state) in p.blocks.iter().enumerate() {
                    if *state == REQUESTED {
                        out.push((p.index, b as u32));
                        if out.len() >= limit {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Returns unanswered requests to the pool so other peers can take them.
    pub fn release(&mut self, blocks: &[(u32, u32)]) {
        for (index, block) in blocks {
            if let Some(p) = self.active.iter_mut().find(|p| p.index == *index) {
                if p.blocks[*block as usize] == REQUESTED {
                    p.blocks[*block as usize] = FREE;
                    p.free += 1;
                }
            }
        }
    }

    pub fn on_block(
        &mut self,
        index: u32,
        begin: u32,
        data: &[u8],
        from: SocketAddr,
    ) -> BlockResult {
        if index as usize >= self.have.len() || !begin.is_multiple_of(BLOCK) {
            return BlockResult::Invalid;
        }
        let Some(pos) = self.active.iter().position(|p| p.index == index) else {
            return BlockResult::Ignored;
        };
        let p = &mut self.active[pos];
        if p.owner.is_some_and(|owner| owner != from) {
            return BlockResult::Ignored;
        }
        let block = (begin / BLOCK) as usize;
        let begin = begin as usize;
        if block >= p.blocks.len() || data.len() != (p.buf.len() - begin).min(BLOCK as usize) {
            return BlockResult::Invalid;
        }
        match p.blocks[block] {
            RECEIVED => return BlockResult::Ignored,
            FREE => p.free -= 1,
            _ => {}
        }
        p.blocks[block] = RECEIVED;
        p.received += 1;
        p.buf[begin..begin + data.len()].copy_from_slice(data);
        if !p.contributors.contains(&from.ip()) {
            p.contributors.push(from.ip());
        }
        if p.received as usize == p.blocks.len() {
            let p = self.active.swap_remove(pos);
            self.flushing += 1;
            return BlockResult::Complete {
                index,
                buf: p.buf,
                contributors: p.contributors,
            };
        }
        BlockResult::Stored
    }

    /// Records the outcome of verifying and writing a completed piece.
    pub fn finish_piece(&mut self, index: u32, buf: Vec<u8>, ok: bool, contributors: &[IpAddr]) {
        self.flushing -= 1;
        if self.pool.len() < 4 {
            self.pool.push(buf);
        }
        if ok {
            self.have.set(index as usize);
            self.done += 1;
            self.suspect.remove(&index);
            return;
        }
        self.pending.set(index as usize);
        self.pending_count += 1;
        // A lone contributor is certainly at fault and is banned. With several
        // we cannot tell, so the piece is fetched again from one peer at a
        // time until the culprit is exposed.
        if let [ip] = contributors {
            self.banned.insert(*ip);
        }
        self.suspect.insert(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metainfo::FileEntry;

    fn info(total: u64, piece_length: u32) -> Info {
        let n = total.div_ceil(piece_length as u64) as usize;
        Info {
            name: "t".into(),
            piece_length,
            pieces: vec![0; n * 20],
            files: vec![FileEntry {
                path: "t".into(),
                length: total,
                offset: 0,
                pad: false,
            }],
            total_length: total,
            private: false,
        }
    }

    fn all(n: usize) -> Bitfield {
        let mut b = Bitfield::new(n);
        b.set_all();
        b
    }

    fn addr(n: u8) -> SocketAddr {
        SocketAddr::from(([n, n, n, n], 6881))
    }

    fn block() -> Vec<u8> {
        vec![0; BLOCK as usize]
    }

    #[test]
    fn downloads_every_piece_within_the_active_limit() {
        // 5 pieces of 2 blocks, the last one a single short block.
        let info = info(4 * 2 * BLOCK as u64 + 100, 2 * BLOCK);
        let mut st = State::new(Bitfield::new(5), 2, false);
        let peer = all(5);
        let mut finished = 0;
        while !st.is_complete() {
            let mut out = Vec::new();
            st.pick(&info, addr(1), &peer, true, 100, &mut out);
            assert!(!out.is_empty() && out.len() <= 4, "limited by max_active");
            for (index, block) in out {
                let len =
                    (info.piece_len(index as usize) - (block * BLOCK) as usize).min(BLOCK as usize);
                match st.on_block(index, block * BLOCK, &vec![1; len], addr(1)) {
                    BlockResult::Complete {
                        index,
                        buf,
                        contributors,
                    } => {
                        assert_eq!(buf.len(), info.piece_len(index as usize));
                        st.finish_piece(index, buf, true, &contributors);
                        finished += 1;
                    }
                    BlockResult::Stored => {}
                    _ => panic!("unexpected result"),
                }
            }
        }
        assert_eq!(finished, 5);
    }

    #[test]
    fn released_blocks_are_reassigned_and_peers_share_pieces() {
        let info = info(4 * BLOCK as u64, 4 * BLOCK);
        let mut st = State::new(Bitfield::new(1), 4, false);
        let peer = all(1);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        st.pick(&info, addr(1), &peer, true, 2, &mut a);
        st.pick(&info, addr(2), &peer, true, 2, &mut b);
        assert_eq!((a.len(), b.len()), (2, 2));
        assert!(a.iter().all(|x| !b.contains(x)));
        st.release(&a);
        let mut c = Vec::new();
        st.pick(&info, addr(2), &peer, true, 8, &mut c);
        assert_eq!(c, a);
    }

    #[test]
    fn endgame_duplicates_only_when_everything_is_started() {
        let info = info(2 * BLOCK as u64, BLOCK);
        let mut st = State::new(Bitfield::new(2), 8, true);
        let peer = all(2);
        let mut a = Vec::new();
        st.pick(&info, addr(1), &peer, true, 1, &mut a);
        assert_eq!(a, vec![(0, 0)]);
        let mut b = Vec::new();
        st.pick(&info, addr(2), &peer, true, 8, &mut b);
        assert_eq!(b, vec![(1, 0)], "takes fresh work before duplicating");
        let mut c = Vec::new();
        st.pick(&info, addr(3), &peer, false, 8, &mut c);
        assert!(c.is_empty(), "busy peers never duplicate");
        st.pick(&info, addr(3), &peer, true, 8, &mut c);
        assert_eq!(c.len(), 2, "idle peer races for outstanding blocks");
        assert!(matches!(
            st.on_block(0, 0, &block(), addr(1)),
            BlockResult::Complete { .. }
        ));
        assert!(matches!(
            st.on_block(0, 0, &block(), addr(3)),
            BlockResult::Ignored
        ));
    }

    #[test]
    fn rejects_malformed_blocks() {
        let info = info(BLOCK as u64 + 10, BLOCK);
        let mut st = State::new(Bitfield::new(2), 8, true);
        let mut out = Vec::new();
        st.pick(&info, addr(1), &all(2), true, 8, &mut out);
        assert!(matches!(
            st.on_block(9, 0, &[0; 10], addr(1)),
            BlockResult::Invalid
        ));
        assert!(matches!(
            st.on_block(0, 5, &[0; 10], addr(1)),
            BlockResult::Invalid
        ));
        assert!(matches!(
            st.on_block(0, 0, &[0; 10], addr(1)),
            BlockResult::Invalid
        ));
        assert!(matches!(
            st.on_block(1, BLOCK, &[0; 10], addr(1)),
            BlockResult::Invalid
        ));
        assert!(matches!(
            st.on_block(1, 0, &[0; 11], addr(1)),
            BlockResult::Invalid
        ));
        assert!(matches!(
            st.on_block(1, 0, &[0; 10], addr(1)),
            BlockResult::Complete { .. }
        ));
    }

    /// Feeds both blocks of the single piece from the given peers and fails verification.
    fn fail_piece(st: &mut State, first: SocketAddr, second: SocketAddr) {
        st.on_block(0, 0, &block(), first);
        let BlockResult::Complete {
            index,
            buf,
            contributors,
        } = st.on_block(0, BLOCK, &block(), second)
        else {
            panic!("piece should complete");
        };
        st.finish_piece(index, buf, false, &contributors);
    }

    #[test]
    fn corrupt_pieces_are_pinned_to_one_peer_until_the_culprit_is_banned() {
        let info = info(2 * BLOCK as u64, 2 * BLOCK);
        let mut st = State::new(Bitfield::new(1), 2, false);
        let peer = all(1);
        st.connected.extend([addr(1), addr(2)]);

        // Two peers contribute and the hash fails: nobody can be blamed yet.
        let (mut a, mut b) = (Vec::new(), Vec::new());
        st.pick(&info, addr(1), &peer, true, 1, &mut a);
        st.pick(&info, addr(2), &peer, true, 1, &mut b);
        fail_piece(&mut st, addr(1), addr(2));
        assert!(st.banned.is_empty());

        // The retry belongs to one peer; the other gets nothing and its data is ignored.
        let (mut a, mut b) = (Vec::new(), Vec::new());
        st.pick(&info, addr(1), &peer, true, 1, &mut a);
        st.pick(&info, addr(2), &peer, true, 8, &mut b);
        assert_eq!((a.len(), b.len()), (1, 0));
        assert!(matches!(
            st.on_block(0, BLOCK, &block(), addr(2)),
            BlockResult::Ignored
        ));

        // If the owner disconnects, another peer takes the piece over from scratch.
        st.release(&a);
        st.connected.remove(&addr(1));
        st.pick(&info, addr(2), &peer, true, 8, &mut b);
        assert_eq!(b.len(), 2);

        // A lone contributor that fails is banned, and the piece stays wanted.
        fail_piece(&mut st, addr(2), addr(2));
        assert!(st.banned.contains(&addr(2).ip()) && !st.banned.contains(&addr(1).ip()));
        assert!(!st.is_complete());
    }
}
