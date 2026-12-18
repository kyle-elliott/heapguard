//! Variable-length encoding of sample frames.

pub mod frame {
    /// The bits of payload in each encoded byte.
    const PAYLOAD_BITS: u32 = 7;
    /// The bit that marks a byte followed by another byte of the same value.
    const CONTINUE: u8 = 0x80;

    /// The LEB128 encoding of `values`.
    #[must_use]
    pub fn encode(values: &[u32]) -> Vec<u8> {
        let mut out = Vec::new();
        for &value in values {
            let mut rest = value;
            loop {
                let byte = (rest & 0x7f) as u8;
                rest >>= PAYLOAD_BITS;
                if rest == 0 {
                    out.push(byte);
                    break;
                }
                out.push(byte | CONTINUE);
            }
        }
        out
    }

    /// The values of the LEB128 encoding `bytes`, `None` when it ends inside a value.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Vec<u32>> {
        let mut values = Vec::new();
        let mut value = 0u32;
        let mut shift = 0;
        for &byte in bytes {
            value |= u32::from(byte & 0x7f) << shift;
            if byte & CONTINUE == 0 {
                values.push(value);
                value = 0;
                shift = 0;
            } else {
                shift += PAYLOAD_BITS;
            }
        }
        (shift == 0).then_some(values)
    }

    /// The XOR of the bytes of `bytes`.
    #[must_use]
    pub fn checksum(bytes: &[u8]) -> u8 {
        bytes.iter().fold(0, |sum, byte| sum ^ byte)
    }
}

#[cfg(test)]
mod tests {
    use super::frame::{checksum, decode, encode};

    #[test]
    fn round_trips_values() {
        let values = [0, 1, 127, 128, 300, u32::MAX];
        let bytes = encode(&values);
        assert_eq!(decode(&bytes).as_deref(), Some(&values[..]));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(checksum(&[1, 2, 3]), 0);
    }
}
