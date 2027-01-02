//! What every file a home fetches is held to before it is read as a document: one JSON object
//! in UTF-8, and no member given twice at any level. What one reader takes of a doubled member
//! another may not, so a file that holds one is not read at all.

use std::borrow::Cow;

use serde::Deserialize;

/// Any JSON value whose objects give no member twice, at every level.
struct Strict;

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Strict, D::Error> {
        deserializer.deserialize_any(StrictVisitor)
    }
}

struct StrictVisitor;

impl<'de> serde::de::Visitor<'de> for StrictVisitor {
    type Value = Strict;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_str<E>(self, _: &str) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_unit<E>(self) -> Result<Strict, E> {
        Ok(Strict)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Strict, A::Error> {
        while seq.next_element::<Strict>()?.is_some() {}
        Ok(Strict)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Strict, A::Error> {
        let mut seen = std::collections::HashSet::new();
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if !seen.insert(key.into_owned()) {
                return Err(serde::de::Error::custom("a member is given twice"));
            }
            map.next_value::<Strict>()?;
        }
        Ok(Strict)
    }
}

/// Whether `file` is one JSON object in UTF-8, with nothing but white space before or after it
/// and no member given twice at any level; else what it is instead.
pub(crate) fn one_object(file: &[u8]) -> Result<(), &'static str> {
    if std::str::from_utf8(file).is_err() {
        return Err("not UTF-8");
    }
    // serde would also read a list as an object.
    if file.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return Err("not a JSON object");
    }
    serde_json::from_slice::<Strict>(file)
        .map(|_| ())
        .map_err(|_| "not one JSON object, or a member is given twice")
}
