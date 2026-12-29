//! vayu — a lean, fast, download-only BitTorrent client.

#![forbid(unsafe_code)]

pub mod bencode;
pub mod bitfield;
pub mod dht;
pub mod error;
pub mod handle;
pub mod magnet;
pub mod manager;
pub mod metainfo;
pub mod peer;
pub mod picker;
pub mod session;
pub mod storage;
pub mod tracker;
pub mod util;
