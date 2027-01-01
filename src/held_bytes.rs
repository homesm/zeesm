//! The heap memory values hold, for the runtime summary's memory parts. A value counts what it
//! owns beyond its own inline size, which belongs to whoever holds it: a string its capacity,
//! a vector its buffer (capacity times the element size) and what the elements hold, a map its
//! entries and what they hold, a box its content. A reference-counted allocation counts once per
//! measurement ([`Seen`]): with its two counts and its content the first time, nothing after,
//! so capability definitions and descriptors shared by many devices count once. Structs and
//! enums derive the sum of their fields (`#[derive(Held)]`, `#[held(skip)]` for a field that is
//! not gateway data).
//!
//! Allocator rounding, B-tree nodes and hash-table control bytes are left out, so the result is
//! lower than what the value holds.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::BuildHasher,
    mem::size_of,
    sync::Arc,
};
pub use zeesm_held::Held;

/// Heap bytes a value owns beyond its inline size.
pub trait Held {
    fn held(&self, seen: &mut Seen) -> usize;
}

/// The reference-counted allocations a measurement has counted.
#[derive(Default)]
pub struct Seen(std::collections::HashSet<usize>);

macro_rules! holds_nothing {
    ($($type:ty),* $(,)?) => {
        $(impl Held for $type {
            fn held(&self, _: &mut Seen) -> usize {
                0
            }
        })*
    };
}
holds_nothing!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64,
    str,
    &'static str,
    uuid::Uuid,
    std::time::Instant,
    std::time::Duration,
    tokio::time::Instant,
    serde_json::Number,
);
impl<T: chrono::TimeZone> Held for chrono::DateTime<T> {
    fn held(&self, _: &mut Seen) -> usize {
        0
    }
}

impl Held for String {
    fn held(&self, _: &mut Seen) -> usize {
        self.capacity()
    }
}
impl Held for Cow<'static, str> {
    fn held(&self, _: &mut Seen) -> usize {
        match self {
            Cow::Borrowed(_) => 0,
            Cow::Owned(text) => text.capacity(),
        }
    }
}
impl<T: Held + ?Sized> Held for Box<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        std::mem::size_of_val(&**self) + (**self).held(seen)
    }
}
impl<T: Held + ?Sized> Held for Arc<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        if seen.0.insert(Arc::as_ptr(self).addr()) {
            2 * size_of::<usize>() + std::mem::size_of_val(&**self) + (**self).held(seen)
        } else {
            0
        }
    }
}
impl<T: Held> Held for Option<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.as_ref().map_or(0, |value| value.held(seen))
    }
}
impl<T: Held> Held for [T] {
    fn held(&self, seen: &mut Seen) -> usize {
        self.iter().map(|value| value.held(seen)).sum()
    }
}
impl<T: Held, const N: usize> Held for [T; N] {
    fn held(&self, seen: &mut Seen) -> usize {
        self.as_slice().held(seen)
    }
}
impl<T: Held> Held for Vec<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.capacity() * size_of::<T>() + self.as_slice().held(seen)
    }
}
impl<T: Held> Held for VecDeque<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.capacity() * size_of::<T>() + self.iter().map(|value| value.held(seen)).sum::<usize>()
    }
}
impl<K: Held, V: Held> Held for BTreeMap<K, V> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.len() * (size_of::<K>() + size_of::<V>())
            + self
                .iter()
                .map(|(k, v)| k.held(seen) + v.held(seen))
                .sum::<usize>()
    }
}
impl<T: Held> Held for BTreeSet<T> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.len() * size_of::<T>() + self.iter().map(|value| value.held(seen)).sum::<usize>()
    }
}
impl<K: Held, V: Held, S: BuildHasher> Held for HashMap<K, V, S> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.capacity() * (size_of::<K>() + size_of::<V>())
            + self
                .iter()
                .map(|(k, v)| k.held(seen) + v.held(seen))
                .sum::<usize>()
    }
}
impl<T: Held, S: BuildHasher> Held for HashSet<T, S> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.capacity() * size_of::<T>() + self.iter().map(|value| value.held(seen)).sum::<usize>()
    }
}
impl<A: Held, B: Held> Held for (A, B) {
    fn held(&self, seen: &mut Seen) -> usize {
        self.0.held(seen) + self.1.held(seen)
    }
}
impl<A: Held, B: Held, C: Held> Held for (A, B, C) {
    fn held(&self, seen: &mut Seen) -> usize {
        self.0.held(seen) + self.1.held(seen) + self.2.held(seen)
    }
}
impl Held for serde_json::Value {
    fn held(&self, seen: &mut Seen) -> usize {
        match self {
            serde_json::Value::String(text) => text.held(seen),
            serde_json::Value::Array(values) => values.held(seen),
            serde_json::Value::Object(map) => map.held(seen),
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                0
            }
        }
    }
}
impl Held for serde_json::Map<String, serde_json::Value> {
    fn held(&self, seen: &mut Seen) -> usize {
        self.len() * (size_of::<String>() + size_of::<serde_json::Value>())
            + self
                .iter()
                .map(|(k, v)| k.held(seen) + v.held(seen))
                .sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held<T: Held + ?Sized>(value: &T) -> usize {
        value.held(&mut Seen::default())
    }
    const STRING: usize = size_of::<String>();
    const WORD: usize = size_of::<usize>();

    #[test]
    fn strings_and_collections_count_capacity_slots_and_contents() {
        let mut text = String::with_capacity(10);
        text.push_str("abc");
        assert_eq!(held(&text), 10);
        let mut list = Vec::with_capacity(4);
        list.extend(["ab".to_owned(), "cde".to_owned()]);
        assert_eq!(held(&list), 4 * STRING + 2 + 3);
        let map = BTreeMap::from([(1u32, "x".to_owned())]);
        assert_eq!(held(&map), 4 + STRING + 1);
        assert_eq!(held(&Some(Box::new(7u64))), 8);
        assert_eq!(held(&BTreeMap::from([(uuid::Uuid::nil(), 1u64)])), 16 + 8);
    }
    #[test]
    fn json_values_count_their_slots_keys_and_text() {
        let value = serde_json::json!({"id": "on_off", "values": [true, false]});
        let slot = size_of::<serde_json::Value>();
        let serde_json::Value::Object(map) = &value else {
            unreachable!()
        };
        let values = map["values"].as_array().unwrap().capacity();
        assert_eq!(
            held(&value),
            2 * (STRING + slot) + "id".len() + "on_off".len() + "values".len() + values * slot
        );
    }
    #[test]
    fn a_shared_allocation_counts_once_and_shared_constants_count_nothing() {
        let text = Arc::new("definition".to_owned());
        let one = 2 * WORD + STRING + "definition".len();
        let pair = vec![text.clone(), text.clone()];
        assert_eq!(held(&pair), 2 * WORD + one);
        // Equal content in another allocation counts again.
        let other = vec![text.clone(), Arc::new("definition".to_owned())];
        assert_eq!(held(&other), 2 * WORD + 2 * one);
        // One measurement across several values counts the allocation once.
        let seen = &mut Seen::default();
        assert_eq!(text.held(seen), one);
        assert_eq!(text.held(seen), 0);
        assert_eq!(held(&Cow::<'static, str>::Borrowed("reported")), 0);
        assert_eq!(held(&Cow::<'static, str>::Owned("measured".to_owned())), 8);
    }
    #[test]
    fn derived_structs_and_enums_sum_their_fields_except_skipped_ones() {
        #[derive(Held)]
        struct Record {
            name: String,
            #[held(skip)]
            _cache: String,
            values: Vec<u32>,
        }
        // The skipped field is never read; it exists to show it is not counted.
        #[allow(dead_code)]
        #[derive(Held)]
        enum Kind {
            Empty,
            Named { text: String },
            Pair(String, #[held(skip)] String),
        }
        let record = Record {
            name: "four".to_owned(),
            _cache: "not counted".to_owned(),
            values: Vec::with_capacity(3),
        };
        assert_eq!(held(&record), 4 + 3 * 4);
        assert_eq!(held(&Kind::Empty), 0);
        assert_eq!(
            held(&Kind::Named {
                text: "ab".to_owned()
            }),
            2
        );
        assert_eq!(held(&Kind::Pair("abc".to_owned(), "skipped".to_owned())), 3);
        // Readings: a shared constant quality counts nothing, an owned one its text.
        let reading = |quality: crate::model::Text| crate::model::Observation {
            value: serde_json::json!(21.5),
            quality,
            observed_at: Some(crate::model::Stamp::now()),
            source: "zigbee.report".into(),
            revision: 41,
            stale: false,
        };
        assert_eq!(held(&reading(crate::model::shared("reported".into()))), 0);
        assert_eq!(
            held(&reading(crate::model::Text::Owned("measured".into()))),
            8
        );
    }
}
