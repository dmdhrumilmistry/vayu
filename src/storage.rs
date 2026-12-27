//! Maps the torrent's contiguous byte space onto files on disk.
//!
//! Every path is confined to the output directory: components were sanitised
//! at parse time, and before a file is opened its parent directory is resolved
//! to make sure no symlink leads outside the download root.

use crate::bitfield::Bitfield;
use crate::error::{bail, Result};
use crate::metainfo::{FileEntry, Info};
use sha1::{Digest, Sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Upper bound on simultaneously open files, to stay within descriptor limits.
const MAX_OPEN_FILES: usize = 64;

pub struct Storage {
    root: PathBuf,
    files: Vec<FileEntry>,
    handles: Vec<Option<File>>,
    open: usize,
}

impl Storage {
    pub fn new(output_dir: &Path, info: &Info) -> Result<Storage> {
        fs::create_dir_all(output_dir)?;
        let root = fs::canonicalize(output_dir)?;
        let handles = info.files.iter().map(|_| None).collect();
        Ok(Storage {
            root,
            files: info.files.clone(),
            handles,
            open: 0,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// True if any target file already exists, i.e. there may be data to resume.
    pub fn has_existing_data(&self) -> bool {
        self.files.iter().any(|f| {
            !f.pad
                && fs::metadata(self.root.join(&f.path))
                    .map(|m| m.len() > 0)
                    .unwrap_or(false)
        })
    }

    fn handle(&mut self, idx: usize, create: bool) -> Result<Option<&mut File>> {
        if self.handles[idx].is_none() {
            let entry = &self.files[idx];
            let path = self.root.join(&entry.path);
            if !create && !path.exists() {
                return Ok(None);
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
                if !fs::canonicalize(parent)?.starts_with(&self.root) {
                    bail!(
                        "refusing to write outside the output directory: {}",
                        path.display()
                    );
                }
            }
            if fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                bail!("refusing to write through a symlink: {}", path.display());
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;
            if file.metadata()?.len() != entry.length {
                // Sparse allocation: reserves the final size without writing zeros.
                file.set_len(entry.length)?;
            }
            if self.open >= MAX_OPEN_FILES {
                self.handles.iter_mut().for_each(|h| *h = None);
                self.open = 0;
            }
            self.handles[idx] = Some(file);
            self.open += 1;
        }
        Ok(self.handles[idx].as_mut())
    }

    /// Index of the first file overlapping byte `offset`.
    fn first_file(&self, offset: u64) -> usize {
        self.files
            .partition_point(|f| f.offset + f.length <= offset)
    }

    pub fn write(&mut self, mut offset: u64, mut data: &[u8]) -> Result<()> {
        let mut idx = self.first_file(offset);
        while !data.is_empty() {
            let Some(entry) = self.files.get(idx) else {
                bail!("write beyond the end of the torrent");
            };
            let within = offset - entry.offset;
            let n = ((entry.length - within) as usize).min(data.len());
            if n > 0 && !entry.pad {
                let Some(file) = self.handle(idx, true)? else {
                    bail!("could not open output file");
                };
                file.seek(SeekFrom::Start(within))?;
                file.write_all(&data[..n])?;
            }
            data = &data[n..];
            offset += n as u64;
            idx += 1;
        }
        Ok(())
    }

    /// Reads into `buf`; returns `false` if the data is not (fully) on disk.
    pub fn read(&mut self, mut offset: u64, mut buf: &mut [u8]) -> Result<bool> {
        let mut idx = self.first_file(offset);
        while !buf.is_empty() {
            let Some(entry) = self.files.get(idx) else {
                return Ok(false);
            };
            let within = offset - entry.offset;
            let n = ((entry.length - within) as usize).min(buf.len());
            let (head, tail) = buf.split_at_mut(n);
            if entry.pad {
                head.fill(0);
            } else if n > 0 {
                let Some(file) = self.handle(idx, false)? else {
                    return Ok(false);
                };
                file.seek(SeekFrom::Start(within))?;
                if file.read_exact(head).is_err() {
                    return Ok(false);
                }
            }
            buf = tail;
            offset += n as u64;
            idx += 1;
        }
        Ok(true)
    }

    /// Hashes the `candidates` pieces found on disk and returns those that are intact.
    pub fn verify_existing(
        &mut self,
        info: &Info,
        candidates: &Bitfield,
        mut progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<Bitfield> {
        let n = info.n_pieces();
        let mut have = Bitfield::new(n);
        let mut buf = vec![0u8; info.piece_length as usize];
        let total = candidates.count_ones();
        let mut checked = 0;
        for i in (0..n).filter(|i| candidates.get(*i)) {
            let len = info.piece_len(i);
            if self.read(i as u64 * info.piece_length as u64, &mut buf[..len])?
                && Sha1::digest(&buf[..len])[..] == *info.piece_hash(i)
            {
                have.set(i);
            }
            checked += 1;
            if !progress(checked, total) {
                bail!("interrupted");
            }
        }
        Ok(have)
    }

    /// Creates any files that received no data (empty files) and flushes everything.
    pub fn finish(&mut self) -> Result<()> {
        for idx in 0..self.files.len() {
            if !self.files[idx].pad {
                self.handle(idx, true)?;
            }
        }
        self.sync();
        Ok(())
    }

    pub fn sync(&mut self) {
        for file in self.handles.iter_mut().flatten() {
            let _ = file.sync_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(lens: &[(u64, bool)]) -> Info {
        let mut offset = 0;
        let files = lens
            .iter()
            .enumerate()
            .map(|(i, (length, pad))| {
                let f = FileEntry {
                    path: PathBuf::from("t").join(format!("f{i}")),
                    length: *length,
                    offset,
                    pad: *pad,
                };
                offset += length;
                f
            })
            .collect();
        Info {
            name: "t".into(),
            piece_length: 8,
            pieces: vec![],
            files,
            total_length: offset,
            private: false,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vayu-st-{name}-{}", crate::util::random_u32()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_span_files_and_skip_padding() {
        let dir = tmp("span");
        let info = info(&[(5, false), (0, false), (3, true), (10, false)]);
        let mut st = Storage::new(&dir, &info).unwrap();
        let data: Vec<u8> = (1..=18).collect();
        st.write(0, &data[..7]).unwrap();
        st.write(7, &data[7..]).unwrap();
        st.finish().unwrap();
        assert_eq!(fs::read(dir.join("t/f0")).unwrap(), &data[..5]);
        assert_eq!(fs::read(dir.join("t/f1")).unwrap(), b"");
        assert!(!dir.join("t/f2").exists());
        assert_eq!(fs::read(dir.join("t/f3")).unwrap(), &data[8..]);
        let mut back = vec![9u8; 18];
        assert!(st.read(0, &mut back).unwrap());
        assert_eq!(&back[..5], &data[..5]);
        assert_eq!(&back[5..8], &[0, 0, 0]);
        assert!(st.write(10, &data).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_files_read_as_absent() {
        let dir = tmp("missing");
        let mut st = Storage::new(&dir, &info(&[(5, false)])).unwrap();
        assert!(!st.has_existing_data());
        assert!(!st.read(0, &mut [0u8; 5]).unwrap());
        assert!(!dir.join("t").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_escape() {
        let dir = tmp("link");
        let outside = tmp("outside");
        std::os::unix::fs::symlink(&outside, dir.join("t")).unwrap();
        let mut st = Storage::new(&dir, &info(&[(5, false)])).unwrap();
        assert!(st.write(0, &[1, 2, 3, 4, 5]).is_err());
        assert!(!outside.join("f0").exists());

        let dir2 = tmp("link2");
        fs::create_dir_all(dir2.join("t")).unwrap();
        fs::write(outside.join("victim"), b"keep").unwrap();
        std::os::unix::fs::symlink(outside.join("victim"), dir2.join("t/f0")).unwrap();
        let mut st = Storage::new(&dir2, &info(&[(5, false)])).unwrap();
        assert!(st.write(0, &[1, 2, 3, 4, 5]).is_err());
        assert_eq!(fs::read(outside.join("victim")).unwrap(), b"keep");
        for d in [dir, dir2, outside] {
            fs::remove_dir_all(d).unwrap();
        }
    }
}
