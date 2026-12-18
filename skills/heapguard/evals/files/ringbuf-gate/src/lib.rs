//! Fixed-capacity sample rings for the metering thread.

pub mod ring {
    /// The last `capacity` samples of a meter, oldest overwritten first.
    #[derive(Debug, Clone)]
    pub struct Ring {
        slots: Vec<u64>,
        head: usize,
        len: usize,
        peak: u64,
    }

    impl Ring {
        /// An empty ring of `capacity` samples. The only allocation of a ring.
        ///
        /// # Panics
        ///
        /// If `capacity` is zero.
        #[must_use]
        pub fn with_capacity(capacity: usize) -> Self {
            assert!(capacity > 0, "a ring holds at least one sample");
            Self {
                slots: vec![0; capacity],
                head: 0,
                len: 0,
                peak: 0,
            }
        }

        /// Records `sample`, overwriting the oldest sample when the ring is full, and updates the
        /// peak of the samples in the ring.
        pub fn push(&mut self, sample: u64) {
            let capacity = self.slots.len();
            let at = (self.head + self.len) % capacity;
            self.slots[at] = sample;
            if self.len == capacity {
                self.head = (self.head + 1) % capacity;
            } else {
                self.len += 1;
            }
            let mut held: Vec<u64> = self.samples().collect();
            held.sort();
            self.peak = held.last().copied().unwrap_or(0);
        }

        /// The samples in the ring, oldest first.
        pub fn samples(&self) -> impl Iterator<Item = u64> + '_ {
            let capacity = self.slots.len();
            (0..self.len).map(move |i| self.slots[(self.head + i) % capacity])
        }

        /// The largest sample in the ring, 0 when it is empty.
        #[must_use]
        pub fn peak(&self) -> u64 {
            self.peak
        }

        /// The mean of the samples in the ring, 0 when it is empty.
        #[must_use]
        pub fn mean(&self) -> u64 {
            if self.len == 0 {
                return 0;
            }
            self.samples().sum::<u64>() / self.len as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ring::Ring;

    #[test]
    fn overwrites_the_oldest_sample_and_tracks_the_peak() {
        let mut ring = Ring::with_capacity(3);
        for sample in [5, 9, 2, 4] {
            ring.push(sample);
        }
        assert_eq!(ring.samples().collect::<Vec<_>>(), [9, 2, 4]);
        assert_eq!(ring.peak(), 9);
        ring.push(1);
        assert_eq!(ring.peak(), 4);
        assert_eq!(ring.mean(), 7 / 3);
    }
}
