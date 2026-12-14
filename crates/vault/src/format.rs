use crate::error::{Result, VaultError};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use crypto_box::{PublicKey, SecretKey};
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeroize::{Zeroize, Zeroizing};

pub const SLOT_MAGIC: &[u8; 4] = b"LFC2";
pub const FORMAT_VERSION: u32 = 2;
pub const SLOT_SIZE: usize = 512;
pub const SLOT_HASH_OFFSET: usize = 480;
pub const MAX_HEADER_LEN: usize = 444;
pub const LOG_START: u64 = 1024;

pub const HEADER_MAGIC: &[u8; 8] = b"LFLDHDR1";
pub const HEADER_VERSION: u32 = 2;
pub const HEADER_PREFIX_LEN: usize = 88;
pub const MASTER_BLOB_LEN: usize = 24 + 32 + 16; // 72
pub const SECRETS_BLOB_LEN: usize = 24 + 96 + 16; // 136
pub const HEADER_LEN: usize = HEADER_PREFIX_LEN + MASTER_BLOB_LEN + SECRETS_BLOB_LEN; // 296
pub const DECOY_MAGIC: &[u8; 4] = b"LFD1";
pub const DECOY_BLOCK_LEN: usize = 16 + 24 + 32 + 16; // 88: salt(16) || nonce(24) || ct(32) || tag(16)
pub const HEADER_WITH_DECOY_LEN: usize = HEADER_LEN + DECOY_BLOCK_LEN; // 384 (<= MAX_HEADER_LEN 444)

pub const CHUNK_SIZE: usize = 1_048_576; // 1 MiB
pub const NONCE_LEN: usize = 24;
pub const TAG_LEN: usize = 16;
pub const CHUNK_OVERHEAD: usize = NONCE_LEN + TAG_LEN; // 40

pub const TAGS_MAGIC: &[u8; 8] = b"LFTAGS01";
pub const DROP_MAGIC: &[u8; 8] = b"LFDROP01";
pub const SEALED_KEY_LEN: usize = 80;

pub const MAX_ARGON2_M_KIB: u32 = 1024 * 1024; // 1 GiB
pub const MAX_ARGON2_T: u32 = 64;
pub const MAX_ARGON2_P: u32 = 64;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for KdfParams {
    fn default() -> Self {
        Self {
            m_kib: 65_536,
            t: 3,
            p: 1,
        }
    }
}

impl KdfParams {
    pub const TEST: Self = Self {
        m_kib: 8_192,
        t: 1,
        p: 1,
    };

    pub fn validate(&self) -> Result<()> {
        if self.m_kib == 0 || self.m_kib > MAX_ARGON2_M_KIB {
            return Err(VaultError::InvalidParams(format!(
                "Argon2 m_kib={} out of range (1..={})",
                self.m_kib, MAX_ARGON2_M_KIB
            )));
        }
        if self.t == 0 || self.t > MAX_ARGON2_T {
            return Err(VaultError::InvalidParams(format!(
                "Argon2 t={} out of range (1..={})",
                self.t, MAX_ARGON2_T
            )));
        }
        if self.p == 0 || self.p > MAX_ARGON2_P {
            return Err(VaultError::InvalidParams(format!(
                "Argon2 p={} out of range (1..={})",
                self.p, MAX_ARGON2_P
            )));
        }
        if self.m_kib < 8 * self.p {
            return Err(VaultError::InvalidParams(format!(
                "Argon2 m_kib={} must be >= 8 * p ({})",
                self.m_kib,
                8 * self.p
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct Superblock {
    pub slot_index: usize,
    pub sequence: u64,
    pub catalog_offset: u64,
    pub catalog_length: u64,
    pub header_bytes: Vec<u8>,
}

impl Superblock {
    pub fn serialize(&self) -> Result<[u8; SLOT_SIZE]> {
        if self.header_bytes.len() > MAX_HEADER_LEN {
            return Err(VaultError::Corrupt(format!(
                "header length {} exceeds max {}",
                self.header_bytes.len(),
                MAX_HEADER_LEN
            )));
        }
        let mut buf = [0u8; SLOT_SIZE];
        buf[0..4].copy_from_slice(SLOT_MAGIC);
        buf[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        buf[8..16].copy_from_slice(&self.sequence.to_le_bytes());
        buf[16..24].copy_from_slice(&self.catalog_offset.to_le_bytes());
        buf[24..32].copy_from_slice(&self.catalog_length.to_le_bytes());
        buf[32..36].copy_from_slice(&(self.header_bytes.len() as u32).to_le_bytes());
        buf[36..36 + self.header_bytes.len()].copy_from_slice(&self.header_bytes);

        let digest = Sha256::digest(&buf[0..SLOT_HASH_OFFSET]);
        buf[SLOT_HASH_OFFSET..SLOT_SIZE].copy_from_slice(&digest);
        Ok(buf)
    }

    pub fn parse(slot_index: usize, buf: &[u8; SLOT_SIZE]) -> Result<Self> {
        if &buf[0..4] != SLOT_MAGIC {
            return Err(VaultError::Corrupt("invalid slot magic".into()));
        }
        let format = u32::from_le_bytes(buf[4..8].try_into().unwrap());
        if format != FORMAT_VERSION {
            return Err(VaultError::Corrupt(format!("unsupported format {format}")));
        }
        let digest = Sha256::digest(&buf[0..SLOT_HASH_OFFSET]);
        if digest.as_slice() != &buf[SLOT_HASH_OFFSET..SLOT_SIZE] {
            return Err(VaultError::Corrupt("slot checksum mismatch".into()));
        }
        let sequence = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        let catalog_offset = u64::from_le_bytes(buf[16..24].try_into().unwrap());
        let catalog_length = u64::from_le_bytes(buf[24..32].try_into().unwrap());
        let header_len = u32::from_le_bytes(buf[32..36].try_into().unwrap()) as usize;
        if header_len > MAX_HEADER_LEN {
            return Err(VaultError::Corrupt("header_len exceeds 444".into()));
        }
        let header_bytes = buf[36..36 + header_len].to_vec();
        Ok(Self {
            slot_index,
            sequence,
            catalog_offset,
            catalog_length,
            header_bytes,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobLoc {
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    pub entries: BTreeMap<String, BlobLoc>,
}

impl Catalog {
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(64 + self.entries.len() * 48);
        let count: u32 = self
            .entries
            .len()
            .try_into()
            .map_err(|_| VaultError::Corrupt("catalog too large".into()))?;
        out.extend_from_slice(&count.to_le_bytes());
        for (name, loc) in &self.entries {
            let nb = name.as_bytes();
            let nlen: u16 = nb
                .len()
                .try_into()
                .map_err(|_| VaultError::Corrupt("blob name too long".into()))?;
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(&loc.offset.to_le_bytes());
            out.extend_from_slice(&loc.length.to_le_bytes());
        }
        let hash = Sha256::digest(&out);
        out.extend_from_slice(&hash);
        Ok(out)
    }

    pub fn parse(bytes: &[u8], file_len: u64) -> Result<Self> {
        if bytes.len() < 4 + 32 {
            return Err(VaultError::Corrupt("catalog truncated".into()));
        }
        let body = &bytes[..bytes.len() - 32];
        let expected_hash = &bytes[bytes.len() - 32..];
        let actual_hash = Sha256::digest(body);
        if actual_hash.as_slice() != expected_hash {
            return Err(VaultError::Corrupt("catalog checksum mismatch".into()));
        }
        let mut pos = 0usize;
        let count = read_u32(body, &mut pos)? as usize;
        let mut entries = BTreeMap::new();
        for _ in 0..count {
            let nlen = read_u16(body, &mut pos)? as usize;
            let name_bytes = read_slice(body, &mut pos, nlen)?;
            let name = std::str::from_utf8(name_bytes)
                .map_err(|_| VaultError::Corrupt("invalid UTF-8 in catalog".into()))?
                .to_string();
            let offset = read_u64(body, &mut pos)?;
            let length = read_u64(body, &mut pos)?;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| VaultError::Corrupt("blob range overflow".into()))?;
            if offset < LOG_START || end > file_len {
                return Err(VaultError::Corrupt(format!(
                    "blob '{name}' outside valid log range"
                )));
            }
            entries.insert(name, BlobLoc { offset, length });
        }
        if pos != body.len() {
            return Err(VaultError::Corrupt("trailing bytes in catalog".into()));
        }
        Ok(Self { entries })
    }

    pub fn live_blob_bytes(&self) -> u64 {
        self.entries.values().map(|b| b.length).sum()
    }

    pub fn max_blob_end(&self) -> u64 {
        self.entries
            .values()
            .map(|b| b.offset.saturating_add(b.length))
            .max()
            .unwrap_or(LOG_START)
    }
}

#[derive(Debug, Clone)]
pub struct HeaderPrefix {
    pub container_id: [u8; 16],
    pub kdf: KdfParams,
    pub salt: [u8; 16],
    pub public_key: [u8; 32],
}

impl HeaderPrefix {
    pub fn serialize(&self) -> [u8; HEADER_PREFIX_LEN] {
        let mut out = [0u8; HEADER_PREFIX_LEN];
        out[0..8].copy_from_slice(HEADER_MAGIC);
        out[8..12].copy_from_slice(&HEADER_VERSION.to_le_bytes());
        out[12..28].copy_from_slice(&self.container_id);
        out[28..32].copy_from_slice(&self.kdf.m_kib.to_le_bytes());
        out[32..36].copy_from_slice(&self.kdf.t.to_le_bytes());
        out[36..40].copy_from_slice(&self.kdf.p.to_le_bytes());
        out[40..56].copy_from_slice(&self.salt);
        out[56..88].copy_from_slice(&self.public_key);
        out
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_PREFIX_LEN {
            return Err(VaultError::Corrupt("header prefix truncated".into()));
        }
        if &bytes[0..8] != HEADER_MAGIC {
            return Err(VaultError::Corrupt("invalid header magic".into()));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if version != HEADER_VERSION {
            return Err(VaultError::Corrupt(format!(
                "unsupported header version {version}"
            )));
        }
        let mut container_id = [0u8; 16];
        container_id.copy_from_slice(&bytes[12..28]);
        let kdf = KdfParams {
            m_kib: u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
            t: u32::from_le_bytes(bytes[32..36].try_into().unwrap()),
            p: u32::from_le_bytes(bytes[36..40].try_into().unwrap()),
        };
        kdf.validate()?;
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&bytes[40..56]);
        let mut public_key = [0u8; 32];
        public_key.copy_from_slice(&bytes[56..88]);
        Ok(Self {
            container_id,
            kdf,
            salt,
            public_key,
        })
    }
}

pub struct VaultSecrets {
    pub x25519_priv: Zeroizing<[u8; 32]>,
    pub dedup_key: Zeroizing<[u8; 32]>,
    pub index_key: Zeroizing<[u8; 32]>,
}

impl Drop for VaultSecrets {
    fn drop(&mut self) {
        self.x25519_priv.zeroize();
        self.dedup_key.zeroize();
        self.index_key.zeroize();
    }
}

pub fn derive_kek(password: &[u8], salt: &[u8; 16], kdf: KdfParams) -> Result<Zeroizing<[u8; 32]>> {
    kdf.validate()?;
    let params = Params::new(kdf.m_kib, kdf.t, kdf.p, Some(32))
        .map_err(|e| VaultError::InvalidParams(e.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut kek = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(password, salt, &mut *kek)
        .map_err(|e| VaultError::Crypto(format!("Argon2id failed: {e}")))?;
    Ok(kek)
}

pub fn create_header(
    password: &[u8],
    kdf: KdfParams,
) -> Result<(Vec<u8>, HeaderPrefix, VaultSecrets)> {
    kdf.validate()?;
    let mut container_id = [0u8; 16];
    OsRng.fill_bytes(&mut container_id);

    let secret_key = SecretKey::generate(&mut OsRng);
    let public_key = *secret_key.public_key().as_bytes();
    let x25519_priv = Zeroizing::new(secret_key.to_bytes());

    let mut dedup_key = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *dedup_key);
    let mut index_key = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *index_key);

    let secrets = VaultSecrets {
        x25519_priv,
        dedup_key,
        index_key,
    };
    let (header_bytes, prefix) = seal_header(container_id, public_key, &secrets, password, kdf)?;
    Ok((header_bytes, prefix, secrets))
}

pub fn seal_header(
    container_id: [u8; 16],
    public_key: [u8; 32],
    secrets: &VaultSecrets,
    password: &[u8],
    kdf: KdfParams,
) -> Result<(Vec<u8>, HeaderPrefix)> {
    kdf.validate()?;
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);

    let prefix = HeaderPrefix {
        container_id,
        kdf,
        salt,
        public_key,
    };
    let prefix_bytes = prefix.serialize();

    let kek = derive_kek(password, &salt, kdf)?;
    let mut master_key = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *master_key);

    // Master blob: nonce(24) || ct(32) || tag(16), AAD = prefix || "master"
    let mut master_aad = Vec::with_capacity(HEADER_PREFIX_LEN + 6);
    master_aad.extend_from_slice(&prefix_bytes);
    master_aad.extend_from_slice(b"master");
    let master_blob = aead_encrypt(&kek, &*master_key, &master_aad)?;
    debug_assert_eq!(master_blob.len(), MASTER_BLOB_LEN);

    // Secrets blob: 96 bytes plaintext under master_key, AAD = prefix || "secrets" || master_blob
    let mut plain_secrets = Zeroizing::new([0u8; 96]);
    plain_secrets[0..32].copy_from_slice(&*secrets.x25519_priv);
    plain_secrets[32..64].copy_from_slice(&*secrets.dedup_key);
    plain_secrets[64..96].copy_from_slice(&*secrets.index_key);

    let mut secrets_aad = Vec::with_capacity(HEADER_PREFIX_LEN + 7 + MASTER_BLOB_LEN);
    secrets_aad.extend_from_slice(&prefix_bytes);
    secrets_aad.extend_from_slice(b"secrets");
    secrets_aad.extend_from_slice(&master_blob);
    let secrets_blob = aead_encrypt(&master_key, &*plain_secrets, &secrets_aad)?;
    debug_assert_eq!(secrets_blob.len(), SECRETS_BLOB_LEN);

    let mut out = Vec::with_capacity(HEADER_LEN);
    out.extend_from_slice(&prefix_bytes);
    out.extend_from_slice(&master_blob);
    out.extend_from_slice(&secrets_blob);
    debug_assert_eq!(out.len(), HEADER_LEN);
    Ok((out, prefix))
}

pub fn decoy_aad(container_id: &[u8; 16]) -> [u8; 24] {
    let mut aad = [0u8; 24];
    aad[0..16].copy_from_slice(container_id);
    aad[16..24].copy_from_slice(b"decoy-v1");
    aad
}

pub fn random_decoy_block() -> [u8; DECOY_BLOCK_LEN] {
    let mut out = [0u8; DECOY_BLOCK_LEN];
    OsRng.fill_bytes(&mut out);
    out
}

/// Encrypts a decoy theme identifier (`<= 27` UTF-8 bytes) under `decoy_password` with an
/// independent salt, producing an 88-byte block indistinguishable from random bytes.
pub fn seal_decoy_block(
    container_id: [u8; 16],
    kdf: KdfParams,
    decoy_password: &[u8],
    theme: &str,
) -> Result<[u8; DECOY_BLOCK_LEN]> {
    if decoy_password.is_empty() {
        return Err(VaultError::InvalidParams("decoy password cannot be empty".into()));
    }
    let tb = theme.as_bytes();
    if tb.is_empty() || tb.len() > 27 {
        return Err(VaultError::InvalidParams("invalid decoy theme".into()));
    }
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let kek = derive_kek(decoy_password, &salt, kdf)?;

    let mut plain = Zeroizing::new([0u8; 32]);
    plain[0..4].copy_from_slice(DECOY_MAGIC);
    plain[4] = tb.len() as u8;
    plain[5..5 + tb.len()].copy_from_slice(tb);

    let aad = decoy_aad(&container_id);
    let blob = aead_encrypt(&kek, &*plain, &aad)?;
    debug_assert_eq!(blob.len(), DECOY_BLOCK_LEN - 16);

    let mut out = [0u8; DECOY_BLOCK_LEN];
    out[0..16].copy_from_slice(&salt);
    out[16..DECOY_BLOCK_LEN].copy_from_slice(&blob);
    Ok(out)
}

/// Probes the optional 88-byte decoy trailer of a superblock header with `password`.
/// Returns `Ok(Some(theme))` if `password` matches the decoy password, or `Ok(None)` otherwise.
pub fn probe_decoy_header(header_bytes: &[u8], password: &[u8]) -> Result<Option<String>> {
    if header_bytes.len() != HEADER_WITH_DECOY_LEN {
        return Ok(None);
    }
    let prefix = HeaderPrefix::parse(&header_bytes[0..HEADER_PREFIX_LEN])?;
    let decoy = &header_bytes[HEADER_LEN..HEADER_WITH_DECOY_LEN];
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&decoy[0..16]);
    let blob = &decoy[16..DECOY_BLOCK_LEN];
    let kek = derive_kek(password, &salt, prefix.kdf)?;
    let aad = decoy_aad(&prefix.container_id);
    let Ok(plain) = aead_decrypt(&kek, blob, &aad) else {
        return Ok(None);
    };
    if plain.len() != 32 || &plain[0..4] != DECOY_MAGIC {
        return Ok(None);
    }
    let len = plain[4] as usize;
    if len == 0 || len > 27 {
        return Ok(None);
    }
    let Ok(theme) = std::str::from_utf8(&plain[5..5 + len]) else {
        return Ok(None);
    };
    Ok(Some(theme.to_string()))
}

pub fn unlock_header(header_bytes: &[u8], password: &[u8]) -> Result<(HeaderPrefix, VaultSecrets)> {
    if header_bytes.len() != HEADER_LEN && header_bytes.len() != HEADER_WITH_DECOY_LEN {
        return Err(VaultError::Corrupt(format!(
            "unexpected header size {} (expected {} or {})",
            header_bytes.len(),
            HEADER_LEN,
            HEADER_WITH_DECOY_LEN
        )));
    }
    let prefix_slice = &header_bytes[0..HEADER_PREFIX_LEN];
    let master_blob = &header_bytes[HEADER_PREFIX_LEN..HEADER_PREFIX_LEN + MASTER_BLOB_LEN];
    let secrets_blob = &header_bytes[HEADER_PREFIX_LEN + MASTER_BLOB_LEN..HEADER_LEN];

    let prefix = HeaderPrefix::parse(prefix_slice)?;
    let kek = derive_kek(password, &prefix.salt, prefix.kdf)?;

    let mut master_aad = Vec::with_capacity(HEADER_PREFIX_LEN + 6);
    master_aad.extend_from_slice(prefix_slice);
    master_aad.extend_from_slice(b"master");
    let master_vec = aead_decrypt(&kek, master_blob, &master_aad).map_err(|_| VaultError::BadPassword)?;
    if master_vec.len() != 32 {
        return Err(VaultError::BadPassword);
    }
    let mut master_key = Zeroizing::new([0u8; 32]);
    master_key.copy_from_slice(&master_vec);

    let mut secrets_aad = Vec::with_capacity(HEADER_PREFIX_LEN + 7 + MASTER_BLOB_LEN);
    secrets_aad.extend_from_slice(prefix_slice);
    secrets_aad.extend_from_slice(b"secrets");
    secrets_aad.extend_from_slice(master_blob);
    let secrets_vec = aead_decrypt(&master_key, secrets_blob, &secrets_aad)
        .map_err(|_| VaultError::Corrupt("secrets blob authentication failed".into()))?;
    if secrets_vec.len() != 96 {
        return Err(VaultError::Corrupt("invalid secrets payload size".into()));
    }

    let mut x25519_priv = Zeroizing::new([0u8; 32]);
    let mut dedup_key = Zeroizing::new([0u8; 32]);
    let mut index_key = Zeroizing::new([0u8; 32]);
    x25519_priv.copy_from_slice(&secrets_vec[0..32]);
    dedup_key.copy_from_slice(&secrets_vec[32..64]);
    index_key.copy_from_slice(&secrets_vec[64..96]);

    // Verify derived public key matches header public key
    let sk = SecretKey::from(*x25519_priv);
    let derived_pub = *sk.public_key().as_bytes();
    if derived_pub != prefix.public_key {
        return Err(VaultError::Corrupt(
            "derived X25519 public key does not match header".into(),
        ));
    }

    Ok((
        prefix,
        VaultSecrets {
            x25519_priv,
            dedup_key,
            index_key,
        },
    ))
}

pub fn aead_encrypt(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce_bytes = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, Payload { msg: plaintext, aad })
        .map_err(|_| VaultError::Crypto("XChaCha20-Poly1305 encrypt failed".into()))?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn aead_decrypt(key: &[u8; 32], blob: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if blob.len() < CHUNK_OVERHEAD {
        return Err(VaultError::Crypto("ciphertext shorter than nonce+tag".into()));
    }
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = XNonce::from_slice(&blob[..NONCE_LEN]);
    let pt = cipher
        .decrypt(
            nonce,
            Payload {
                msg: &blob[NONCE_LEN..],
                aad,
            },
        )
        .map_err(|_| VaultError::Crypto("XChaCha20-Poly1305 decrypt failed".into()))?;
    Ok(Zeroizing::new(pt))
}

pub fn chunk_aad(
    file_id: &[u8; 16],
    chunk_id: &[u8; 16],
    index: u32,
    total_chunks: u32,
) -> [u8; 11 + 16 + 16 + 4 + 4] {
    let mut aad = [0u8; 51];
    aad[0..11].copy_from_slice(b"lf-chunk-v1");
    aad[11..27].copy_from_slice(file_id);
    aad[27..43].copy_from_slice(chunk_id);
    aad[43..47].copy_from_slice(&index.to_le_bytes());
    aad[47..51].copy_from_slice(&total_chunks.to_le_bytes());
    aad
}

pub fn drop_chunk_aad(
    entry_id: &[u8; 16],
    index: u32,
    total_chunks: u32,
) -> [u8; 10 + 16 + 16 + 4 + 4] {
    let mut aad = [0u8; 50];
    aad[0..10].copy_from_slice(b"lf-drop-v1");
    aad[10..26].copy_from_slice(entry_id);
    // bytes 26..42 are 16 zero bytes
    aad[42..46].copy_from_slice(&index.to_le_bytes());
    aad[46..50].copy_from_slice(&total_chunks.to_le_bytes());
    aad
}

pub fn index_aad(container_id: &[u8; 16]) -> [u8; 11 + 16] {
    let mut aad = [0u8; 27];
    aad[0..11].copy_from_slice(b"lf-index-v1");
    aad[11..27].copy_from_slice(container_id);
    aad
}

pub fn compute_dedup_tag(dedup_key: &[u8; 32], content: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(dedup_key).expect("HMAC key length");
    mac.update(content);
    let result = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&result);
    out
}

pub struct StreamingDedupTag {
    mac: HmacSha256,
}

impl StreamingDedupTag {
    pub fn new(dedup_key: &[u8; 32]) -> Self {
        Self {
            mac: <HmacSha256 as Mac>::new_from_slice(dedup_key).expect("HMAC key length"),
        }
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.mac.update(chunk);
    }

    pub fn finalize(self) -> [u8; 32] {
        let result = self.mac.finalize().into_bytes();
        let mut out = [0u8; 32];
        out.copy_from_slice(&result);
        out
    }
}

pub fn chunk_blob_name(chunk_id: &[u8; 16]) -> String {
    format!("c/{}", hex::encode(chunk_id))
}

pub fn drop_blob_name(entry_id: &[u8; 16]) -> String {
    format!("d/{}", hex::encode(entry_id))
}

#[derive(Clone)]
pub struct IndexFileEntry {
    pub file_id: [u8; 16],
    pub name: String,
    pub size: u64,
    pub tag: [u8; 32],
    pub file_key: Zeroizing<[u8; 32]>,
    pub chunks: Vec<[u8; 16]>,
    pub mtime_ms: u64,
}

impl std::fmt::Debug for IndexFileEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexFileEntry")
            .field("file_id", &hex::encode(self.file_id))
            .field("size", &self.size)
            .field("chunks", &self.chunks.len())
            .field("mtime_ms", &self.mtime_ms)
            .finish()
    }
}

#[derive(Debug, Default, Clone)]
pub struct VaultIndex {
    pub files: Vec<IndexFileEntry>,
    pub dirs: Vec<String>,
}

impl VaultIndex {
    pub fn serialize_plaintext(&self) -> Result<Zeroizing<Vec<u8>>> {
        let mut out = Zeroizing::new(Vec::new());
        let count: u32 = self
            .files
            .len()
            .try_into()
            .map_err(|_| VaultError::Corrupt("too many files in index".into()))?;
        out.extend_from_slice(&count.to_le_bytes());
        for f in &self.files {
            out.extend_from_slice(&f.file_id);
            let nb = f.name.as_bytes();
            let nlen: u32 = nb
                .len()
                .try_into()
                .map_err(|_| VaultError::Corrupt("file name too long".into()))?;
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(&f.size.to_le_bytes());
            out.extend_from_slice(&f.tag);
            out.extend_from_slice(&*f.file_key);
            let ccount: u32 = f
                .chunks
                .len()
                .try_into()
                .map_err(|_| VaultError::Corrupt("too many chunks".into()))?;
            out.extend_from_slice(&ccount.to_le_bytes());
            for cid in &f.chunks {
                out.extend_from_slice(cid);
            }
        }
        // Trailer: explicit dirs, then one mtime u64 per file in order
        let dir_count: u32 = self
            .dirs
            .len()
            .try_into()
            .map_err(|_| VaultError::Corrupt("too many dirs".into()))?;
        out.extend_from_slice(&dir_count.to_le_bytes());
        for d in &self.dirs {
            let db = d.as_bytes();
            let dlen: u32 = db
                .len()
                .try_into()
                .map_err(|_| VaultError::Corrupt("dir name too long".into()))?;
            out.extend_from_slice(&dlen.to_le_bytes());
            out.extend_from_slice(db);
        }
        for f in &self.files {
            out.extend_from_slice(&f.mtime_ms.to_le_bytes());
        }
        Ok(out)
    }

    pub fn parse_plaintext(bytes: &[u8]) -> Result<Self> {
        let mut pos = 0usize;
        let count = read_u32(bytes, &mut pos)? as usize;
        let mut files = Vec::with_capacity(count);
        for _ in 0..count {
            let mut file_id = [0u8; 16];
            file_id.copy_from_slice(read_slice(bytes, &mut pos, 16)?);
            let nlen = read_u32(bytes, &mut pos)? as usize;
            let name = std::str::from_utf8(read_slice(bytes, &mut pos, nlen)?)
                .map_err(|_| VaultError::Corrupt("invalid UTF-8 in index file name".into()))?
                .to_string();
            let size = read_u64(bytes, &mut pos)?;
            let mut tag = [0u8; 32];
            tag.copy_from_slice(read_slice(bytes, &mut pos, 32)?);
            let mut file_key = Zeroizing::new([0u8; 32]);
            file_key.copy_from_slice(read_slice(bytes, &mut pos, 32)?);
            let ccount = read_u32(bytes, &mut pos)? as usize;
            let mut chunks = Vec::with_capacity(ccount);
            for _ in 0..ccount {
                let mut cid = [0u8; 16];
                cid.copy_from_slice(read_slice(bytes, &mut pos, 16)?);
                chunks.push(cid);
            }
            files.push(IndexFileEntry {
                file_id,
                name,
                size,
                tag,
                file_key,
                chunks,
                mtime_ms: 0,
            });
        }

        let mut dirs = Vec::new();
        if pos < bytes.len() {
            let dir_count = read_u32(bytes, &mut pos)? as usize;
            dirs.reserve(dir_count);
            for _ in 0..dir_count {
                let dlen = read_u32(bytes, &mut pos)? as usize;
                let dname = std::str::from_utf8(read_slice(bytes, &mut pos, dlen)?)
                    .map_err(|_| VaultError::Corrupt("invalid UTF-8 in index dir".into()))?
                    .to_string();
                dirs.push(dname);
            }
            if pos < bytes.len() {
                for f in &mut files {
                    f.mtime_ms = read_u64(bytes, &mut pos)?;
                }
            }
        }
        if pos != bytes.len() {
            return Err(VaultError::Corrupt("trailing bytes in index".into()));
        }
        Ok(Self { files, dirs })
    }

    pub fn serialize_tags_blob(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(TAGS_MAGIC.len() + self.files.len() * 32);
        out.extend_from_slice(TAGS_MAGIC);
        for f in &self.files {
            out.extend_from_slice(&f.tag);
        }
        out
    }
}

pub fn parse_tags_blob(bytes: &[u8]) -> Result<Vec<[u8; 32]>> {
    if bytes.len() < TAGS_MAGIC.len() || &bytes[0..8] != TAGS_MAGIC {
        return Err(VaultError::Corrupt("invalid tags blob magic".into()));
    }
    let rest = &bytes[8..];
    if rest.len() % 32 != 0 {
        return Err(VaultError::Corrupt("tags blob length not multiple of 32".into()));
    }
    let mut tags = Vec::with_capacity(rest.len() / 32);
    for chunk in rest.chunks_exact(32) {
        let mut t = [0u8; 32];
        t.copy_from_slice(chunk);
        tags.push(t);
    }
    Ok(tags)
}

/// Builds a sealed drop blob `LFDROP01 | entry_id(16) | sealed_len u16(=80) | sealed_key(80) | plaintext_len u64 | chunks`.
pub fn seal_drop_blob(
    public_key: &[u8; 32],
    entry_id: [u8; 16],
    rel_name: &str,
    content: &[u8],
) -> Result<Vec<u8>> {
    let mut file_key = Zeroizing::new([0u8; 32]);
    OsRng.fill_bytes(&mut *file_key);

    let pk = PublicKey::from(*public_key);
    let sealed_key = pk
        .seal(&mut OsRng, &*file_key)
        .map_err(|_| VaultError::Crypto("crypto_box seal failed".into()))?;
    if sealed_key.len() != SEALED_KEY_LEN {
        return Err(VaultError::Crypto(format!(
            "unexpected sealed key length {}",
            sealed_key.len()
        )));
    }

    let name_bytes = rel_name.as_bytes();
    let name_len: u32 = name_bytes
        .len()
        .try_into()
        .map_err(|_| VaultError::InvalidPath("drop name too long".into()))?;
    let mut plaintext = Zeroizing::new(Vec::with_capacity(4 + name_bytes.len() + content.len()));
    plaintext.extend_from_slice(&name_len.to_le_bytes());
    plaintext.extend_from_slice(name_bytes);
    plaintext.extend_from_slice(content);

    let plaintext_len = plaintext.len() as u64;
    let total_chunks = if plaintext.is_empty() {
        0u32
    } else {
        plaintext.len().div_ceil(CHUNK_SIZE) as u32
    };

    let mut out = Vec::with_capacity(
        8 + 16 + 2 + SEALED_KEY_LEN + 8 + plaintext.len() + (total_chunks as usize) * CHUNK_OVERHEAD,
    );
    out.extend_from_slice(DROP_MAGIC);
    out.extend_from_slice(&entry_id);
    out.extend_from_slice(&(SEALED_KEY_LEN as u16).to_le_bytes());
    out.extend_from_slice(&sealed_key);
    out.extend_from_slice(&plaintext_len.to_le_bytes());

    for (idx, chunk) in plaintext.chunks(CHUNK_SIZE).enumerate() {
        let aad = drop_chunk_aad(&entry_id, idx as u32, total_chunks);
        let enc = aead_encrypt(&file_key, chunk, &aad)?;
        out.extend_from_slice(&enc);
    }

    Ok(out)
}

/// Parses the non-secret header of a sealed drop blob (readable while locked).
pub fn inspect_drop_blob_header(blob: &[u8]) -> Result<([u8; 16], u64)> {
    const FIXED: usize = 8 + 16 + 2 + SEALED_KEY_LEN + 8; // 114
    if blob.len() < FIXED || &blob[0..8] != DROP_MAGIC {
        return Err(VaultError::Corrupt("invalid drop blob header".into()));
    }
    let mut entry_id = [0u8; 16];
    entry_id.copy_from_slice(&blob[8..24]);
    let sealed_len = u16::from_le_bytes(blob[24..26].try_into().unwrap()) as usize;
    if sealed_len != SEALED_KEY_LEN {
        return Err(VaultError::Corrupt(format!(
            "unexpected drop sealed_len {sealed_len}"
        )));
    }
    let plaintext_len = u64::from_le_bytes(blob[26 + SEALED_KEY_LEN..FIXED].try_into().unwrap());
    Ok((entry_id, plaintext_len))
}

/// Unseals and decrypts a sealed drop blob into `(rel_name, content)`.
pub fn unseal_drop_blob(
    x25519_priv: &[u8; 32],
    expected_entry_id: &[u8; 16],
    blob: &[u8],
) -> Result<(String, Zeroizing<Vec<u8>>)> {
    const FIXED: usize = 8 + 16 + 2 + SEALED_KEY_LEN + 8;
    if blob.len() < FIXED || &blob[0..8] != DROP_MAGIC {
        return Err(VaultError::Corrupt("invalid drop magic or truncated".into()));
    }
    let mut entry_id = [0u8; 16];
    entry_id.copy_from_slice(&blob[8..24]);
    if &entry_id != expected_entry_id {
        return Err(VaultError::Corrupt("drop entry_id mismatch".into()));
    }
    let sealed_len = u16::from_le_bytes(blob[24..26].try_into().unwrap()) as usize;
    if sealed_len != SEALED_KEY_LEN {
        return Err(VaultError::Corrupt("invalid sealed key length".into()));
    }
    let sealed_key = &blob[26..26 + SEALED_KEY_LEN];
    let plaintext_len = u64::from_le_bytes(blob[26 + SEALED_KEY_LEN..FIXED].try_into().unwrap());

    let sk = SecretKey::from(*x25519_priv);
    let raw_key = Zeroizing::new(
        sk.unseal(sealed_key)
            .map_err(|_| VaultError::Crypto("crypto_box unseal failed".into()))?,
    );
    if raw_key.len() != 32 {
        return Err(VaultError::Crypto("unsealed drop key not 32 bytes".into()));
    }
    let mut file_key = Zeroizing::new([0u8; 32]);
    file_key.copy_from_slice(&raw_key);

    let pt_len_usize: usize = plaintext_len
        .try_into()
        .map_err(|_| VaultError::Corrupt("drop plaintext_len overflow".into()))?;
    let max_possible_pt = blob.len().saturating_sub(FIXED);
    if pt_len_usize > max_possible_pt {
        return Err(VaultError::Corrupt(
            "drop plaintext_len exceeds blob size".into(),
        ));
    }
    let total_chunks: u32 = if pt_len_usize == 0 {
        0
    } else {
        pt_len_usize.div_ceil(CHUNK_SIZE) as u32
    };
    let expected_total_len = FIXED
        .checked_add(pt_len_usize)
        .and_then(|n| n.checked_add((total_chunks as usize).checked_mul(CHUNK_OVERHEAD)?))
        .ok_or_else(|| VaultError::Corrupt("drop size calculation overflow".into()))?;
    if expected_total_len != blob.len() {
        return Err(VaultError::Corrupt(
            "drop blob length does not match header".into(),
        ));
    }

    let mut pos = FIXED;
    let mut plaintext = Zeroizing::new(Vec::with_capacity(pt_len_usize));
    let mut remaining = pt_len_usize;
    for idx in 0..total_chunks {
        let plain_chunk_len = remaining.min(CHUNK_SIZE);
        let enc_len = plain_chunk_len + CHUNK_OVERHEAD;
        if pos + enc_len > blob.len() {
            return Err(VaultError::Corrupt("truncated drop chunk".into()));
        }
        let aad = drop_chunk_aad(&entry_id, idx, total_chunks);
        let dec = aead_decrypt(&file_key, &blob[pos..pos + enc_len], &aad)?;
        if dec.len() != plain_chunk_len {
            return Err(VaultError::Corrupt("drop chunk size mismatch".into()));
        }
        plaintext.extend_from_slice(&dec);
        pos += enc_len;
        remaining -= plain_chunk_len;
    }
    if pos != blob.len() {
        return Err(VaultError::Corrupt("trailing bytes in drop blob".into()));
    }

    let mut p = 0usize;
    let name_len = read_u32(&plaintext, &mut p)? as usize;
    let name_bytes = read_slice(&plaintext, &mut p, name_len)?;
    let name = std::str::from_utf8(name_bytes)
        .map_err(|_| VaultError::Corrupt("invalid UTF-8 in drop name".into()))?
        .to_string();
    let content = Zeroizing::new(plaintext[p..].to_vec());
    Ok((name, content))
}

fn read_u16(buf: &[u8], pos: &mut usize) -> Result<u16> {
    let s = read_slice(buf, pos, 2)?;
    Ok(u16::from_le_bytes(s.try_into().unwrap()))
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32> {
    let s = read_slice(buf, pos, 4)?;
    Ok(u32::from_le_bytes(s.try_into().unwrap()))
}

fn read_u64(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let s = read_slice(buf, pos, 8)?;
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}

fn read_slice<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8]> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| VaultError::Corrupt("slice overflow".into()))?;
    if end > buf.len() {
        return Err(VaultError::Corrupt("unexpected EOF while parsing".into()));
    }
    let out = &buf[*pos..end];
    *pos = end;
    Ok(out)
}
