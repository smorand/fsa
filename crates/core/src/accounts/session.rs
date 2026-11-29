//! Session identifiers and lifetime (SPEC-0120 FR-NEW-007).

pub const IDLE_SECONDS: i64 = 8 * 3600;
pub const ABSOLUTE_SECONDS: i64 = 7 * 24 * 3600;
pub const COOKIE: &str = "fsa_session";

/// 32 random bytes as 43 characters of unpadded URL safe base64.
pub fn new_id() -> String {
    use base64::Engine;
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// What the store keeps: the SHA-256 of the identifier, in lower case hexadecimal.
pub fn hash_id(id: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(id.as_bytes()))
}

/// Refused when idle for 8 hours or more, or 7 days old or more.
pub fn is_live(created_at: i64, last_seen: i64, now: i64) -> bool {
    now - last_seen < IDLE_SECONDS && now - created_at < ABSOLUTE_SECONDS
}
