use std::collections::{HashMap, VecDeque};
use zeroize::Zeroizing;

pub const MAX_CACHE_ENTRIES: usize = 64;
pub const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024; // 64 MiB

pub type CacheKey = ([u8; 16], [u8; 16]); // (file_id, chunk_id)

/// Bounded LRU read cache of decrypted chunks.
/// Every stored buffer is `Zeroizing<Vec<u8>>` so eviction, file write, rename,
/// or unmount immediately zeroizes the plaintext bytes.
pub struct ChunkReadCache {
    map: HashMap<CacheKey, Zeroizing<Vec<u8>>>,
    order: VecDeque<CacheKey>, // front = LRU, back = MRU
    total_bytes: usize,
}

impl Default for ChunkReadCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ChunkReadCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::with_capacity(MAX_CACHE_ENTRIES),
            order: VecDeque::with_capacity(MAX_CACHE_ENTRIES),
            total_bytes: 0,
        }
    }

    pub fn get(&mut self, key: &CacheKey) -> Option<&[u8]> {
        if self.map.contains_key(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
                self.order.push_back(*key);
            }
            self.map.get(key).map(|v| v.as_slice())
        } else {
            None
        }
    }

    pub fn insert(&mut self, key: CacheKey, data: Zeroizing<Vec<u8>>) {
        let len = data.len();
        if len > MAX_CACHE_BYTES {
            return;
        }
        if let Some(old) = self.map.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        while self.map.len() >= MAX_CACHE_ENTRIES
            || self.total_bytes.saturating_add(len) > MAX_CACHE_BYTES
        {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(evicted) = self.map.remove(&oldest) {
                    self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
                    drop(evicted); // Zeroizing drops & scrubs
                }
            } else {
                break;
            }
        }
        self.total_bytes += len;
        self.order.push_back(key);
        self.map.insert(key, data);
    }

    /// Evicts and zeroizes all cached chunks belonging to `file_id`.
    pub fn invalidate_file(&mut self, file_id: &[u8; 16]) {
        let keys: Vec<CacheKey> = self
            .map
            .keys()
            .filter(|(fid, _)| fid == file_id)
            .copied()
            .collect();
        for k in keys {
            if let Some(evicted) = self.map.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
                drop(evicted);
            }
            if let Some(pos) = self.order.iter().position(|x| x == &k) {
                self.order.remove(pos);
            }
        }
    }

    /// Clears and zeroizes the entire read cache (used on rename and unmount).
    pub fn clear(&mut self) {
        self.map.clear(); // Each Zeroizing<Vec<u8>> scrubs on drop
        self.order.clear();
        self.total_bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

impl Drop for ChunkReadCache {
    fn drop(&mut self) {
        self.clear();
    }
}
