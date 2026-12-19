//! The identities of items and of call graph nodes during one run of HeapGuard: the definition
//! path hash of an item, and a hash of an instance that the compiler side computes. They are the
//! same in every crate of the run and change with another build or another `-C metadata`, so a
//! file that outlives the run never holds them except as run-local data (the summary caches and
//! the workspace index of trait implementations of the run).

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// The identity of an item during one run: its `DefPathHash`, `[StableCrateId, local hash]`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ItemId(pub [u64; 2]);

impl ItemId {
    /// The `StableCrateId` of the crate of the item.
    #[must_use]
    pub const fn crate_id(self) -> u64 {
        self.0[0]
    }
}

/// The identity of a node of the call graph during one run: a function instance, its polymorphic
/// body, a 1-CFA specialization, a drop glue or an impl of the closed-world index.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct InstanceId(pub [u64; 2]);

impl InstanceId {
    /// The node of the definition of `item`: its polymorphic body (the summary caches store a
    /// local function under it, and a caller of another crate looks it up by it).
    #[must_use]
    pub const fn of_item(item: ItemId) -> Self {
        Self(item.0)
    }
}

/// The number of hexadecimal digits of one half of an id in its text.
const HALF_DIGITS: usize = 16;

/// Writes the two halves of an id as 32 lowercase hexadecimal digits.
fn write_hex(halves: [u64; 2], f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{:016x}{:016x}", halves[0], halves[1])
}

/// The two halves of an id from its text of [`write_hex`].
fn parse_hex(text: &str) -> Option<[u64; 2]> {
    if text.len() != 2 * HALF_DIGITS || !text.is_ascii() {
        return None;
    }
    let (high, low) = text.split_at(HALF_DIGITS);
    Some([
        u64::from_str_radix(high, 16).ok()?,
        u64::from_str_radix(low, 16).ok()?,
    ])
}

/// Implements `Display`, `Serialize` and `Deserialize` for an id as its 32 hexadecimal digits: a
/// JSON map key is a string, and JSON has no 128-bit numbers.
macro_rules! hex_id {
    ($id:ident) => {
        impl fmt::Display for $id {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_hex(self.0, f)
            }
        }

        impl Serialize for $id {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $id {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                /// The visitor of the text of the id.
                struct HexVisitor;

                impl Visitor<'_> for HexVisitor {
                    type Value = $id;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("32 hexadecimal digits")
                    }

                    fn visit_str<E: de::Error>(self, text: &str) -> Result<$id, E> {
                        parse_hex(text)
                            .map($id)
                            .ok_or_else(|| E::invalid_value(de::Unexpected::Str(text), &self))
                    }
                }

                deserializer.deserialize_str(HexVisitor)
            }
        }
    };
}

hex_id!(ItemId);
hex_id!(InstanceId);
