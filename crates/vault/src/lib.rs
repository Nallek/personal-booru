pub mod dpapi;
pub mod error;
pub mod format;
pub mod path;
pub mod vault;
pub mod winlock;

pub use error::{Result, VaultError};
pub use format::{
    KdfParams, CHUNK_SIZE, DECOY_BLOCK_LEN, HEADER_LEN, HEADER_WITH_DECOY_LEN, LOG_START, SLOT_SIZE,
};
pub use vault::{
    CompactionStats, DropMeta, DropOutcome, FileMeta, ImportItemSource, LockedVault, MergeReport,
    PreEncryptedImport, Vault, VaultConfig, SENTINEL_TAG,
};

#[cfg(test)]
mod tests;
