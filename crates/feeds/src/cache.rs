use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use rand_core::{OsRng, RngCore};
use zeroize::Zeroize;

/// Default maximum RAM cache size: 512 MiB.
pub const RAM_CACHE_MAX_BYTES: usize = 512 * 1024 * 1024;

/// Cached media payload whose bytes and MIME string are zeroized when the last `Arc` drops.
pub struct CachedAsset {
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl Drop for CachedAsset {
    fn drop(&mut self) {
        self.bytes.zeroize();
        self.mime.zeroize();
    }
}

struct Node {
    key: String,
    asset: Arc<CachedAsset>,
    prev: Option<usize>,
    next: Option<usize>,
}

struct Inner {
    max_bytes: usize,
    total_bytes: usize,
    index: HashMap<String, usize>,
    nodes: Vec<Option<Node>>,
    free_slots: Vec<usize>,
    /// Most-recently-used node index.
    head: Option<usize>,
    /// Least-recently-used node index.
    tail: Option<usize>,
}

impl Inner {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            index: HashMap::new(),
            nodes: Vec::new(),
            free_slots: Vec::new(),
            head: None,
            tail: None,
        }
    }

    fn detach(&mut self, idx: usize) {
        let (prev, next) = match self.nodes[idx].as_ref() {
            Some(n) => (n.prev, n.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(pn) = self.nodes[p].as_mut() {
                pn.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            if let Some(nn) = self.nodes[n].as_mut() {
                nn.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(node) = self.nodes[idx].as_mut() {
            node.prev = None;
            node.next = None;
        }
    }

    fn attach_front(&mut self, idx: usize) {
        let old_head = self.head;
        if let Some(node) = self.nodes[idx].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head {
            if let Some(hn) = self.nodes[h].as_mut() {
                hn.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.detach(idx);
        self.attach_front(idx);
    }

    fn evict_tail(&mut self) -> bool {
        let tail_idx = match self.tail {
            Some(idx) => idx,
            None => return false,
        };
        self.detach(tail_idx);
        if let Some(node) = self.nodes[tail_idx].take() {
            self.index.remove(&node.key);
            self.total_bytes = self.total_bytes.saturating_sub(node.asset.bytes.len());
            drop(node); // Runs CachedAsset::drop -> zeroizes bytes & mime.
        }
        self.free_slots.push(tail_idx);
        true
    }

    fn insert(&mut self, key: String, asset: CachedAsset) -> bool {
        let len = asset.bytes.len();
        if len > self.max_bytes {
            drop(asset); // Zeroize immediately; never retain oversized items.
            return false;
        }
        while self.total_bytes.saturating_add(len) > self.max_bytes {
            if !self.evict_tail() {
                break;
            }
        }
        let node = Node {
            key: key.clone(),
            asset: Arc::new(asset),
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free_slots.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            self.nodes.push(Some(node));
            self.nodes.len() - 1
        };
        self.index.insert(key, idx);
        self.total_bytes += len;
        self.attach_front(idx);
        true
    }

    fn clear(&mut self) {
        self.index.clear();
        // Explicitly take and drop every node so CachedAsset::drop zeroizes all bytes immediately.
        for slot in self.nodes.drain(..) {
            drop(slot);
        }
        self.nodes.shrink_to_fit();
        self.free_slots.clear();
        self.free_slots.shrink_to_fit();
        self.total_bytes = 0;
        self.head = None;
        self.tail = None;
    }
}

/// Bounded RAM-only LRU media cache keyed by opaque 128-bit random hex strings.
/// Never writes to disk and never logs URLs or bytes.
pub struct RamCache {
    inner: Mutex<Inner>,
}

impl Default for RamCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RamCache {
    /// Creates a new RAM cache bounded at 512 MiB (`RAM_CACHE_MAX_BYTES`).
    pub fn new() -> Self {
        Self::with_capacity(RAM_CACHE_MAX_BYTES)
    }

    /// Creates a new RAM cache with a custom byte limit.
    pub fn with_capacity(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::new(max_bytes)),
        }
    }

    /// Generates an opaque random 32-char lowercase hex key.
    pub fn new_opaque_key() -> String {
        let mut raw = [0u8; 16];
        OsRng.fill_bytes(&mut raw);
        let key = hex::encode(raw);
        raw.zeroize();
        key
    }

    fn generate_opaque_key() -> String {
        Self::new_opaque_key()
    }

    /// Inserts `(mime, bytes)` into the LRU cache under a caller-supplied opaque key.
    /// Replaces any existing entry for `key`. Returns `false` if `bytes.len() > max_bytes`.
    pub fn put_with_key(&self, key: String, mime: impl Into<String>, bytes: Vec<u8>) -> bool {
        let asset = CachedAsset {
            mime: mime.into(),
            bytes,
        };
        let mut inner = self.inner.lock();
        if let Some(old_idx) = inner.index.remove(&key) {
            inner.detach(old_idx);
            if let Some(node) = inner.nodes[old_idx].take() {
                inner.total_bytes = inner.total_bytes.saturating_sub(node.asset.bytes.len());
                drop(node);
            }
            inner.free_slots.push(old_idx);
        }
        inner.insert(key, asset)
    }

    /// Inserts `(mime, bytes)` into the LRU cache under a fresh opaque random hex key.
    /// Evicts least-recently-used entries as needed to stay within `max_bytes`.
    /// Returns the opaque key (if `bytes.len() > max_bytes`, the bytes are zeroized
    /// and not stored, and `get` for the returned key will return `None`).
    pub fn put(&self, mime: impl Into<String>, bytes: Vec<u8>) -> String {
        let key = Self::generate_opaque_key();
        let asset = CachedAsset {
            mime: mime.into(),
            bytes,
        };
        let mut inner = self.inner.lock();
        let _ = inner.insert(key.clone(), asset);
        key
    }

    /// Like `put`, but returns `None` when `bytes.len() > max_bytes` instead of
    /// returning an unstored key.
    pub fn try_put(&self, mime: impl Into<String>, bytes: Vec<u8>) -> Option<String> {
        let key = Self::generate_opaque_key();
        let asset = CachedAsset {
            mime: mime.into(),
            bytes,
        };
        let mut inner = self.inner.lock();
        if inner.insert(key.clone(), asset) {
            Some(key)
        } else {
            None
        }
    }

    /// Retrieves a zero-copy `Arc<CachedAsset>` for an opaque key and marks it most-recently-used.
    pub fn get_arc(&self, key: &str) -> Option<Arc<CachedAsset>> {
        let mut inner = self.inner.lock();
        let idx = *inner.index.get(key)?;
        inner.move_to_front(idx);
        let node = inner.nodes[idx].as_ref()?;
        Some(Arc::clone(&node.asset))
    }

    /// Retrieves `(mime, bytes)` for an opaque key and marks it most-recently-used.
    pub fn get(&self, key: &str) -> Option<(String, Vec<u8>)> {
        let asset = self.get_arc(key)?;
        Some((asset.mime.clone(), asset.bytes.clone()))
    }

    /// Removes a single entry by key, zeroizing its bytes immediately.
    pub fn remove(&self, key: &str) -> bool {
        let mut inner = self.inner.lock();
        let idx = match inner.index.remove(key) {
            Some(i) => i,
            None => return false,
        };
        inner.detach(idx);
        if let Some(node) = inner.nodes[idx].take() {
            inner.total_bytes = inner.total_bytes.saturating_sub(node.asset.bytes.len());
            drop(node);
        }
        inner.free_slots.push(idx);
        true
    }

    /// Zeroizes and drops all cached bytes immediately.
    pub fn clear(&self) {
        let mut inner = self.inner.lock();
        inner.clear();
    }

    /// Total payload bytes currently stored in the cache.
    pub fn total_bytes(&self) -> usize {
        self.inner.lock().total_bytes
    }

    /// Number of cached assets currently stored.
    pub fn len(&self) -> usize {
        self.inner.lock().index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn max_bytes(&self) -> usize {
        self.inner.lock().max_bytes
    }
}
