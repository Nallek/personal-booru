//! Background Browse-site search auto-ingest engine.
//!
//! Fetches matching posts across supported booru/imageboard sites (e.g. Danbooru, Gelbooru, e621),
//! deduplicates against the local vault BEFORE downloading, writes `.lockedbooru/given/` sidecars
//! with exact source tags, indexes immediately into SQLite, and queues background AI tagging.

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Deserialize)]
pub struct IngestRequest {
    pub sources: Vec<String>,
    pub query: String,
    pub sfw: bool,
    pub max_posts: usize,
    pub skip_existing: bool,
    pub auto_tag: bool,
    pub folder_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct IngestProgress {
    pub running: bool,
    pub done: usize,
    pub saved: usize,
    pub skipped: usize,
    pub failed: usize,
    pub max_posts: usize,
    pub page: u32,
    pub current_site: String,
    pub query: String,
    pub message: String,
    pub cancelled: bool,
    pub finished: bool,
}

#[derive(Clone, Default)]
pub struct IngestManager {
    pub cancel: Arc<AtomicBool>,
    pub status: Arc<Mutex<IngestProgress>>,
}

impl IngestManager {
    pub fn is_running(&self) -> bool {
        self.status.lock().running
    }

    pub fn snapshot(&self) -> IngestProgress {
        self.status.lock().clone()
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut st = self.status.lock();
        if st.running {
            st.message = "Stopping after current download…".into();
        }
    }

    pub fn reset_for_lock(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut st = self.status.lock();
        st.running = false;
        st.cancelled = true;
    }
}
