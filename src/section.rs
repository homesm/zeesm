//! Copy-on-write inventory sections. Cloning an inventory shares every section; mutable access
//! copies only the section being changed and gives it a fresh generation. Equal generations
//! therefore mean equal content, so storage serializes only sections changed since it last
//! wrote them, and a candidate inventory costs memory only for the sections it changes. Map
//! sections that grow with devices hold a [`Stamped`] map, whose entries are shared between
//! copies and carry their own change stamps, so a change copies pointers and the entries it
//! reaches, and storage encodes only those entries.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::BTreeMap,
    ops::{Deref, DerefMut},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(crate::held_bytes::Held)]
pub struct Section<T> {
    value: Arc<T>,
    generation: u64,
}
impl<T> Section<T> {
    pub fn new(value: T) -> Self {
        Self {
            value: Arc::new(value),
            generation: next(),
        }
    }
    /// Unique to this content: every mutable access assigns a new one.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}
impl<T> Clone for Section<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            generation: self.generation,
        }
    }
}
impl<T: Default> Default for Section<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}
impl<T> From<T> for Section<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}
impl<T> Deref for Section<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T: Clone> DerefMut for Section<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.generation = next();
        Arc::make_mut(&mut self.value)
    }
}
impl<T: Serialize> Serialize for Section<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.value.serialize(serializer)
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Section<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}
impl<A, C: FromIterator<A>> FromIterator<A> for Section<C> {
    fn from_iter<I: IntoIterator<Item = A>>(iter: I) -> Self {
        Self::new(C::from_iter(iter))
    }
}
impl<'a, C> IntoIterator for &'a Section<C>
where
    &'a C: IntoIterator,
{
    type Item = <&'a C as IntoIterator>::Item;
    type IntoIter = <&'a C as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.value.as_ref().into_iter()
    }
}
impl<'a, C: Clone> IntoIterator for &'a mut Section<C>
where
    &'a mut C: IntoIterator,
{
    type Item = <&'a mut C as IntoIterator>::Item;
    type IntoIter = <&'a mut C as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        self.deref_mut().into_iter()
    }
}
impl<C: Clone + IntoIterator> IntoIterator for Section<C> {
    type Item = C::Item;
    type IntoIter = C::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        Arc::unwrap_or_clone(self.value).into_iter()
    }
}
impl<A, C: Clone + Extend<A>> Extend<A> for Section<C> {
    fn extend<I: IntoIterator<Item = A>>(&mut self, iter: I) {
        self.deref_mut().extend(iter)
    }
}
impl<C: PartialEq> PartialEq for Section<C> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}
impl<C: std::fmt::Debug> std::fmt::Debug for Section<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.value.fmt(f)
    }
}
/// For `skip_serializing_if` on map sections.
pub fn empty<K, V>(section: &Section<BTreeMap<K, V>>) -> bool {
    section.is_empty()
}
/// For `skip_serializing_if` on stamped map sections.
pub fn empty_stamped<K: Ord, V>(section: &Section<Stamped<K, V>>) -> bool {
    section.is_empty()
}

/// A map whose entries carry change stamps and are shared between copies: inserting an entry,
/// or reaching it mutably, gives it a fresh stamp from the same counter as section generations,
/// and copying the map (when a shared section is changed) copies pointers, so only the entries
/// a change reaches are duplicated. Storage keeps the stamp of each entry it wrote, so a commit
/// encodes only the entries changed since. Reads see a plain map; every mutation goes through
/// the methods below, so an entry cannot change without a new stamp.
#[derive(crate::held_bytes::Held)]
pub struct Stamped<K, V> {
    entries: BTreeMap<K, (u64, Arc<V>)>,
}
impl<K: Clone, V> Clone for Stamped<K, V> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
        }
    }
}
impl<K, V> Default for Stamped<K, V> {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}
impl<K: Ord, V> Stamped<K, V> {
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
    {
        self.entries.get(key).map(|(_, v)| &**v)
    }
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
    {
        self.entries.contains_key(key)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> {
        self.entries.iter().map(|(k, (_, v))| (k, &**v))
    }
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> {
        self.entries.keys()
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.entries.values().map(|(_, v)| &**v)
    }
    pub fn range<R: std::ops::RangeBounds<K>>(
        &self,
        range: R,
    ) -> impl DoubleEndedIterator<Item = (&K, &V)> {
        self.entries.range(range).map(|(k, (_, v))| (k, &**v))
    }
    /// Entries with their stamps, for storage.
    pub fn stamped(&self) -> impl Iterator<Item = (&K, u64, &V)> {
        self.entries.iter().map(|(k, (s, v))| (k, *s, &**v))
    }
    pub fn insert(&mut self, key: K, value: V) -> Option<V>
    where
        V: Clone,
    {
        self.entries
            .insert(key, (next(), Arc::new(value)))
            .map(|(_, v)| Arc::unwrap_or_clone(v))
    }
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        V: Clone,
    {
        self.entries
            .remove(key)
            .map(|(_, v)| Arc::unwrap_or_clone(v))
    }
    /// Kept entries keep their stamps: the predicate cannot change them.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        self.entries.retain(|k, (_, v)| keep(k, v));
    }
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
impl<K: Ord, V: Clone> Stamped<K, V> {
    /// Entries of `range` as they are reached get fresh stamps and their own copies.
    pub fn range_mut<R: std::ops::RangeBounds<K>>(
        &mut self,
        range: R,
    ) -> impl DoubleEndedIterator<Item = (&K, &mut V)> {
        self.entries.range_mut(range).map(|(k, (s, v))| {
            *s = next();
            (k, Arc::make_mut(v))
        })
    }
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: std::borrow::Borrow<Q>,
    {
        self.entries.get_mut(key).map(|(s, v)| {
            *s = next();
            Arc::make_mut(v)
        })
    }
    /// Every entry gets a fresh stamp and its own copy, changed or not.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.entries.values_mut().map(|(s, v)| {
            *s = next();
            Arc::make_mut(v)
        })
    }
    /// Only the entries `pick` selects get fresh stamps and their own copies.
    pub fn values_mut_where(
        &mut self,
        mut pick: impl FnMut(&V) -> bool,
    ) -> impl Iterator<Item = &mut V> {
        self.entries.values_mut().filter_map(move |(s, v)| {
            pick(v).then(|| {
                *s = next();
                Arc::make_mut(v)
            })
        })
    }
    /// Every entry gets a fresh stamp and its own copy, changed or not.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&K, &mut V)> {
        self.entries.iter_mut().map(|(k, (s, v))| {
            *s = next();
            (k, Arc::make_mut(v))
        })
    }
}
impl<K: Ord + std::borrow::Borrow<Q>, Q: Ord + ?Sized, V> std::ops::Index<&Q> for Stamped<K, V> {
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry for key")
    }
}
impl<K: Ord, V> FromIterator<(K, V)> for Stamped<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        Self {
            entries: iter
                .into_iter()
                .map(|(k, v)| (k, (next(), Arc::new(v))))
                .collect(),
        }
    }
}
impl<K: Ord, V> Extend<(K, V)> for Stamped<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        self.entries
            .extend(iter.into_iter().map(|(k, v)| (k, (next(), Arc::new(v)))));
    }
}
impl<'a, K, V> IntoIterator for &'a Stamped<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::Iter<'a, K, (u64, Arc<V>)>,
        fn((&'a K, &'a (u64, Arc<V>))) -> (&'a K, &'a V),
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter().map(|(k, (_, v))| (k, &**v))
    }
}
impl<K: Ord, V: Clone> IntoIterator for Stamped<K, V> {
    type Item = (K, V);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::IntoIter<K, (u64, Arc<V>)>,
        fn((K, (u64, Arc<V>))) -> (K, V),
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.entries
            .into_iter()
            .map(|(k, (_, v))| (k, Arc::unwrap_or_clone(v)))
    }
}
impl<K: Serialize, V: Serialize> Serialize for Stamped<K, V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.entries.iter().map(|(k, (_, v))| (k, &**v)))
    }
}
impl<'de, K: Ord + Deserialize<'de>, V: Deserialize<'de>> Deserialize<'de> for Stamped<K, V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<K, V>::deserialize(deserializer).map(|m| m.into_iter().collect())
    }
}
impl<K: PartialEq, V: PartialEq> PartialEq for Stamped<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(&other.entries)
                .all(|((a, (_, x)), (b, (_, y)))| a == b && x == y)
    }
}
impl<K: std::fmt::Debug, V: std::fmt::Debug> std::fmt::Debug for Stamped<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(k, (_, v))| (k, v)))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_until_changed_and_changes_get_new_generations() {
        let mut a = Section::new(BTreeMap::from([(1, "one")]));
        let b = a.clone();
        assert_eq!(a.generation(), b.generation());
        assert!(Arc::ptr_eq(&a.value, &b.value));
        a.insert(2, "two");
        assert_ne!(a.generation(), b.generation());
        assert_eq!(b.len(), 1);
        assert_eq!(a.len(), 2);
        let before = a.generation();
        let _ = a.get_mut(&1);
        assert_ne!(
            a.generation(),
            before,
            "any mutable access counts as a change"
        );
        let restored: Section<BTreeMap<i32, String>> =
            serde_json::from_str(r#"{"1":"x"}"#).unwrap();
        assert_eq!(serde_json::to_string(&restored).unwrap(), r#"{"1":"x"}"#);
    }
    #[test]
    fn stamped_copies_share_entries_until_one_is_changed() {
        let mut a: Section<Stamped<u32, String>> = (0..3).map(|i| (i, i.to_string())).collect();
        let b = a.clone();
        *a.get_mut(&1).unwrap() = "changed".into();
        assert_eq!(b.get(&1).map(String::as_str), Some("1"));
        // Only the changed entry was copied; the others are the same allocations.
        assert!(Arc::ptr_eq(&a.entries[&0].1, &b.entries[&0].1));
        assert!(!Arc::ptr_eq(&a.entries[&1].1, &b.entries[&1].1));
        // A filtered update stamps and copies only what it picks.
        let (zero, two) = (a.entries[&0].0, a.entries[&2].0);
        for value in a.values_mut_where(|v| v == "0") {
            value.push('!');
        }
        assert_eq!(a.get(&0).map(String::as_str), Some("0!"));
        assert_ne!(a.entries[&0].0, zero);
        assert_eq!(a.entries[&2].0, two);
        assert!(Arc::ptr_eq(&a.entries[&2].1, &b.entries[&2].1));
    }
    #[test]
    fn stamped_entries_change_stamp_only_when_inserted_or_reached_mutably() {
        let mut map: Stamped<String, i32> =
            [("a".into(), 1), ("b".into(), 2)].into_iter().collect();
        let stamp = |m: &Stamped<String, i32>, k: &str| {
            m.stamped().find(|(key, ..)| key.as_str() == k).unwrap().1
        };
        let (a, b) = (stamp(&map, "a"), stamp(&map, "b"));
        assert_eq!(map.get("a"), Some(&1));
        map.retain(|k, _| k != "c");
        assert_eq!((stamp(&map, "a"), stamp(&map, "b")), (a, b));
        *map.get_mut("a").unwrap() = 3;
        assert_ne!(stamp(&map, "a"), a);
        assert_eq!(stamp(&map, "b"), b);
        map.insert("b".into(), 2);
        assert_ne!(stamp(&map, "b"), b);
        let before = stamp(&map, "a");
        map.values_mut().for_each(|_| {});
        assert_ne!(stamp(&map, "a"), before);
        assert_eq!(serde_json::to_string(&map).unwrap(), r#"{"a":3,"b":2}"#);
        let restored: Stamped<String, i32> = serde_json::from_str(r#"{"a":3,"b":2}"#).unwrap();
        assert_eq!(
            restored.iter().collect::<Vec<_>>(),
            map.iter().collect::<Vec<_>>()
        );
    }
}
