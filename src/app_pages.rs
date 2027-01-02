//! Frozen collection items retain bounded JSON bytes instead of expanded JSON allocation trees.
use super::*;
use std::io::Write;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Owns both the snapshot slot and encoded-item reservations through pagination.
pub(super) struct Items {
    pub(super) values: Vec<Box<[u8]>>,
    _charges: Vec<OwnedSemaphorePermit>,
    _slot: OwnedSemaphorePermit,
    pool: Arc<Semaphore>,
}
impl Items {
    pub(super) fn collect(
        input: impl IntoIterator<Item = ApiResult<Box<[u8]>>>,
        pool: Arc<Semaphore>,
        slots: Arc<Semaphore>,
    ) -> ApiResult<Self> {
        // Acquire before consuming even the first item. A full snapshot quota must
        // not trigger another complete inventory serialization just to reject it.
        let slot = slots
            .try_acquire_owned()
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot quota reached"))?;
        let metadata = pool
            .clone()
            .try_acquire_many_owned(1024)
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot byte budget reached"))?;
        let mut result = Self {
            values: vec![],
            _charges: vec![metadata],
            _slot: slot,
            pool: pool.clone(),
        };
        for encoded in input {
            let encoded = encoded?;
            // Charge both vectors at up to twice their occupied length, in
            // addition to the exact boxed payload. No whole-collection copy.
            result.push(encoded)?;
        }
        Ok(result)
    }
    pub(super) fn reserve(&mut self, bytes: usize) -> ApiResult<()> {
        let permit = self
            .pool
            .clone()
            .try_acquire_many_owned(u32::try_from(bytes).map_err(|_| ApiError::unavailable())?)
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot byte budget reached"))?;
        self._charges.push(permit);
        Ok(())
    }
    pub(super) fn push(&mut self, encoded: Box<[u8]>) -> ApiResult<()> {
        let charge = encoded.len()
            + 2 * (std::mem::size_of::<Box<[u8]>>() + std::mem::size_of::<OwnedSemaphorePermit>());
        let permit = self
            .pool
            .clone()
            .try_acquire_many_owned(charge as u32)
            .map_err(|_| ApiError::new(429, "resource_limit", "snapshot byte budget reached"))?;
        self.values.push(encoded);
        self._charges.push(permit);
        Ok(())
    }
}

// The UUID cursors and sequence envelope occupy less than 512 bytes, including JSON-RPC.
const ITEM_BYTES: usize = 256 * 1024 - 512;
struct Encoded(Vec<u8>);
impl Write for Encoded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > ITEM_BYTES - self.0.len() {
            return Err(std::io::Error::other("page byte limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn oversized() -> ApiError {
    ApiError::new(
        500,
        "representation_limit",
        "collection item exceeds the response budget",
    )
}
pub(super) fn encode<T: serde::Serialize>(item: &T) -> ApiResult<Box<[u8]>> {
    let mut output = Encoded(Vec::new());
    serde_json::to_writer(&mut output, item).map_err(|_| oversized())?;
    Ok(output.0.into_boxed_slice())
}
pub(super) fn end(items: &[Box<[u8]>], offset: usize, limit: usize) -> ApiResult<usize> {
    let mut bytes = 0;
    let mut end = offset;
    for item in items.iter().skip(offset).take(limit) {
        if item.len() > ITEM_BYTES - bytes {
            if end == offset {
                return Err(oversized());
            }
            break;
        }
        bytes += item.len() + 1; // Include the separator between adjacent items.
        end += 1;
        if bytes >= ITEM_BYTES {
            break;
        }
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collection_admission_precedes_encoding_and_releases_partial_reservations() {
        let slots = Arc::new(Semaphore::new(1));
        let pool = Arc::new(Semaphore::new(4096));
        let occupied = slots.clone().try_acquire_owned().unwrap();
        let visited = std::cell::Cell::new(0);
        let input = (0..100).map(|_| {
            visited.set(visited.get() + 1);
            encode(&json!("x".repeat(1000)))
        });
        assert_eq!(
            Items::collect(input, pool.clone(), slots.clone())
                .err()
                .unwrap()
                .code,
            "resource_limit"
        );
        assert_eq!(visited.get(), 0);
        drop(occupied);
        let input = (0..100).map(|_| {
            visited.set(visited.get() + 1);
            encode(&json!("x".repeat(1000)))
        });
        assert_eq!(
            Items::collect(input, pool.clone(), slots.clone())
                .err()
                .unwrap()
                .code,
            "resource_limit"
        );
        assert!(visited.get() < 5, "encoding must stop on byte exhaustion");
        assert_eq!(pool.available_permits(), 4096);
        assert_eq!(slots.available_permits(), 1);
        let held = Items::collect([encode(&json!(42))], pool.clone(), slots.clone()).unwrap();
        assert!(pool.available_permits() < 4096);
        assert_eq!(slots.available_permits(), 0);
        drop(held);
        let invalid = [encode(&json!(42)), Err(ApiError::invalid("fixture"))];
        assert_eq!(
            Items::collect(invalid, pool.clone(), slots.clone())
                .err()
                .unwrap()
                .code,
            "invalid_arguments"
        );
        assert_eq!(pool.available_permits(), 4096);
        assert_eq!(slots.available_permits(), 1);
        let stream_reservation = pool.clone().try_acquire_many_owned(3500).unwrap();
        assert_eq!(
            Items::collect([], pool.clone(), slots.clone())
                .err()
                .unwrap()
                .code,
            "resource_limit"
        );
        assert_eq!(pool.available_permits(), 596);
        assert_eq!(slots.available_permits(), 1);
        drop(stream_reservation);
        assert!(Items::collect([], pool, slots).is_ok());
    }
    #[test]
    fn pages_count_escaped_utf8_bytes_and_reject_an_unrepresentable_item() {
        let item = json!({"label": "\"\n雪".repeat(10000)});
        let items = vec![item; 12];
        let encoded_items = items
            .iter()
            .map(encode)
            .collect::<ApiResult<Vec<_>>>()
            .unwrap();
        let mut offset = 0;
        while offset < items.len() {
            let stop = end(&encoded_items, offset, 250).unwrap();
            assert!(stop > offset && stop - offset < 12);
            let encoded = serde_json::to_vec(&items[offset..stop]).unwrap().len();
            assert!(encoded <= ITEM_BYTES + 2);
            if stop < items.len() {
                assert!(serde_json::to_vec(&items[offset..=stop]).unwrap().len() > ITEM_BYTES);
            }
            offset = stop;
        }
        assert_eq!(end(&encoded_items, 0, 1).unwrap(), 1);
        assert_eq!(end(&[], 0, 250).unwrap(), 0);
        let oversize = json!("x".repeat(256 * 1024));
        assert_eq!(encode(&oversize).unwrap_err().code, "representation_limit");
        assert_eq!(
            serde_json::from_slice::<Value>(&encoded_items[0]).unwrap(),
            items[0]
        );
        assert_eq!(
            end(
                &[
                    encode(&json!(null)).unwrap(),
                    vec![b'x'; ITEM_BYTES + 1].into_boxed_slice()
                ],
                0,
                250
            )
            .unwrap(),
            1
        );
    }
}
