use sha2::{Digest as _, Sha256};

/// Messages carry these to clients that read them as JavaScript numbers.
const SAFE_INTEGER: u64 = (1 << 53) - 1;

/// Identifies a reasoning item by what its provider tells it apart with.
pub fn reasoning_id(identity: &str) -> u64 {
    let digest: [u8; 32] = Sha256::digest(identity.as_bytes()).into();
    digest
        .first_chunk()
        .map_or(0, |bytes| u64::from_le_bytes(*bytes) & SAFE_INTEGER)
}
