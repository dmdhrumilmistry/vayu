//! Compact piece bitmap stored as 64-bit words for fast scanning.

#[derive(Clone)]
pub struct Bitfield {
    words: Vec<u64>,
    len: usize,
}

impl Bitfield {
    pub fn new(len: usize) -> Self {
        Bitfield {
            words: vec![0; len.div_ceil(64)],
            len,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn word_count(&self) -> usize {
        self.words.len()
    }

    pub fn get(&self, i: usize) -> bool {
        i < self.len && self.words[i / 64] >> (i % 64) & 1 == 1
    }

    pub fn set(&mut self, i: usize) {
        if i < self.len {
            self.words[i / 64] |= 1 << (i % 64);
        }
    }

    pub fn clear(&mut self, i: usize) {
        if i < self.len {
            self.words[i / 64] &= !(1 << (i % 64));
        }
    }

    pub fn set_all(&mut self) {
        self.words.fill(u64::MAX);
        self.trim();
    }

    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    fn trim(&mut self) {
        let spare = self.words.len() * 64 - self.len;
        if spare > 0 {
            if let Some(last) = self.words.last_mut() {
                *last &= u64::MAX >> spare;
            }
        }
    }

    /// Builds a bitfield from the wire format (most significant bit first).
    /// Returns `None` if the byte length does not match `len` pieces.
    pub fn from_wire(bytes: &[u8], len: usize) -> Option<Self> {
        if bytes.len() != len.div_ceil(8) {
            return None;
        }
        let mut bf = Bitfield::new(len);
        for (j, b) in bytes.iter().enumerate() {
            bf.words[j / 8] |= (b.reverse_bits() as u64) << (8 * (j % 8));
        }
        bf.trim();
        Some(bf)
    }

    /// Serialises to the wire format (most significant bit first).
    pub fn to_wire(&self) -> Vec<u8> {
        (0..self.len.div_ceil(8))
            .map(|j| ((self.words[j / 8] >> (8 * (j % 8))) as u8).reverse_bits())
            .collect()
    }

    /// Finds an index set in both `self` and `other`, scanning from `start_word`
    /// and wrapping around.
    pub fn first_common(&self, other: &Bitfield, start_word: usize) -> Option<usize> {
        let n = self.words.len().min(other.words.len());
        for k in 0..n {
            let w = (start_word + k) % n;
            let both = self.words[w] & other.words[w];
            if both != 0 {
                return Some(w * 64 + both.trailing_zeros() as usize);
            }
        }
        None
    }

    /// True if `self` has any bit set that `other` lacks.
    pub fn has_any_not_in(&self, other: &Bitfield) -> bool {
        self.words
            .iter()
            .zip(&other.words)
            .any(|(a, b)| a & !b != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_round_trip() {
        let bf = Bitfield::from_wire(&[0b1010_0000, 0b1100_0000], 10).unwrap();
        assert!(bf.get(0) && !bf.get(1) && bf.get(2) && bf.get(8) && bf.get(9));
        assert_eq!(bf.count_ones(), 4);
        assert_eq!(bf.to_wire(), vec![0b1010_0000, 0b1100_0000]);
        assert!(Bitfield::from_wire(&[0], 10).is_none());
    }

    #[test]
    fn spare_bits_are_ignored() {
        let bf = Bitfield::from_wire(&[0xff, 0xff], 10).unwrap();
        assert_eq!(bf.count_ones(), 10);
        let mut all = Bitfield::new(70);
        all.set_all();
        assert_eq!(all.count_ones(), 70);
        assert!(!all.get(70));
    }

    #[test]
    fn scanning() {
        let mut a = Bitfield::new(200);
        let mut b = Bitfield::new(200);
        a.set(5);
        a.set(150);
        b.set(150);
        assert_eq!(a.first_common(&b, 0), Some(150));
        assert_eq!(a.first_common(&b, 3), Some(150));
        b.set(5);
        assert_eq!(a.first_common(&b, 1), Some(150));
        assert_eq!(a.first_common(&b, 3), Some(5));
        assert!(!a.has_any_not_in(&b));
        a.set(7);
        assert!(a.has_any_not_in(&b));
        a.clear(7);
        assert!(!a.has_any_not_in(&b));
    }
}
