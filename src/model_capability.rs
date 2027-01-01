//! Immutable capability definitions share storage across devices and inventory checkpoints.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Write,
    ops::Deref,
    sync::{Arc, Mutex, OnceLock, Weak},
};

const CACHE_ENTRIES: usize = 256;
#[derive(Clone, Debug, PartialEq, crate::held_bytes::Held)]
pub struct Capability(Arc<Value>);
#[derive(Default)]
struct Pool(BTreeMap<[u8; 32], Weak<Value>>);
struct HashWriter(Sha256);
impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Pool {
    fn share(&mut self, value: Value) -> Arc<Value> {
        let mut hash = HashWriter(Sha256::new());
        // Values contain only JSON-representable numbers; this writer cannot fail.
        serde_json::to_writer(&mut hash, &value).expect("JSON value serialization");
        let key: [u8; 32] = hash.0.finalize().into();
        if let Some(existing) = self.0.get(&key).and_then(Weak::upgrade)
            && *existing == value
        {
            return existing;
        }
        if self.0.len() >= CACHE_ENTRIES {
            self.0.retain(|_, item| item.strong_count() > 0);
            if self.0.len() >= CACHE_ENTRIES {
                self.0.pop_first();
            }
        }
        let value = Arc::new(value);
        self.0.insert(key, Arc::downgrade(&value));
        value
    }
}
impl From<Value> for Capability {
    fn from(value: Value) -> Self {
        static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
        Self(
            POOL.get_or_init(|| Mutex::new(Pool::default()))
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .share(value),
        )
    }
}
impl Deref for Capability {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.0
    }
}
impl Serialize for Capability {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.as_ref().serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Capability {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn definitions_share_without_aliasing_different_device_limits_or_retaining_dead_data() {
        let mut pool = Pool::default();
        let warm = json!({"id":"color_temperature", "minimum":153, "maximum":500});
        let a = pool.share(warm.clone());
        let b = pool.share(warm.clone());
        assert!(Arc::ptr_eq(&a, &b));
        let different = pool.share(json!({"id":"color_temperature", "minimum":250, "maximum":454}));
        assert!(!Arc::ptr_eq(&a, &different));
        assert_eq!(a["minimum"], 153);
        let encoded = serde_json::to_string(&Capability(a.clone())).unwrap();
        let decoded: Capability = serde_json::from_str(&encoded).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), warm);
        let weak = Arc::downgrade(&a);
        drop(a);
        drop(b);
        assert!(weak.upgrade().is_none());
        let held = (0..CACHE_ENTRIES + 20)
            .map(|i| pool.share(json!({"distinct":i})))
            .collect::<Vec<_>>();
        assert_eq!(pool.0.len(), CACHE_ENTRIES);
        assert_eq!(held[0]["distinct"], 0);
        drop(held);
        pool.share(json!({"replacement":true}));
        assert!(pool.0.len() <= 2); // Only the independently retained definition and replacement.
    }
}
