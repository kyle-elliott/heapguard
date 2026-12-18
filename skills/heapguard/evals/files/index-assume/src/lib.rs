//! A fixed-size index of parameter names for the audio engine.

pub mod hash {
    /// The FNV-1a offset basis.
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    /// The FNV-1a prime.
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    /// A case-insensitive FNV-1a hash of `key`.
    #[must_use]
    pub fn fold_hash(key: &str) -> u64 {
        key.to_lowercase().bytes().fold(FNV_OFFSET, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(FNV_PRIME)
        })
    }
}

pub mod index {
    use crate::hash::fold_hash;

    /// An open-addressing table of `(hash, value)` slots that never grows.
    #[derive(Debug)]
    pub struct Index {
        slots: Vec<Option<(u64, u32)>>,
    }

    impl Index {
        /// An empty index of `capacity` slots.
        ///
        /// # Panics
        ///
        /// If `capacity` is zero.
        #[must_use]
        pub fn with_capacity(capacity: usize) -> Self {
            assert!(capacity > 0, "an index has at least one slot");
            Self {
                slots: vec![None; capacity],
            }
        }

        /// Maps `key` to `value`; false when the index is full.
        pub fn insert(&mut self, key: &str, value: u32) -> bool {
            let hash = fold_hash(key);
            let len = self.slots.len();
            let start = (hash % len as u64) as usize;
            for step in 0..len {
                let slot = &mut self.slots[(start + step) % len];
                match slot {
                    Some((h, v)) if *h == hash => {
                        *v = value;
                        return true;
                    }
                    Some(_) => {}
                    None => {
                        *slot = Some((hash, value));
                        return true;
                    }
                }
            }
            false
        }

        /// The value of `key`, ignoring case.
        #[must_use]
        pub fn lookup(&self, key: &str) -> Option<u32> {
            let hash = fold_hash(key);
            let len = self.slots.len();
            let start = (hash % len as u64) as usize;
            for step in 0..len {
                match self.slots[(start + step) % len] {
                    Some((h, v)) if h == hash => return Some(v),
                    Some(_) => {}
                    None => return None,
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::index::Index;

    #[test]
    fn looks_up_names_in_any_case() {
        let mut index = Index::with_capacity(8);
        assert!(index.insert("Cutoff", 1));
        assert!(index.insert("resonance", 2));
        assert_eq!(index.lookup("cutoff"), Some(1));
        assert_eq!(index.lookup("RESONANCE"), Some(2));
        assert_eq!(index.lookup("drive"), None);
    }
}
