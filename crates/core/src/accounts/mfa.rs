//! The pure rules of the second factor (SPEC-0121): secret, otpauth address, QR, the
//! window of one step, recovery codes. No state, no clock, no database.

use super::password::ct_eq;
use sha2::{Digest, Sha256};
use totp_rs::{Builder, Secret, Totp};

/// Name shown by the authenticator app next to the email.
pub const ISSUER: &str = "fsa";
/// Seconds per step; the window accepts the step before, the current one and the next one.
pub const STEP: u64 = 30;
/// No look alike characters (no `0 O 1 I`): 32 symbols, 5 bits each.
const RECOVERY_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A new random secret: 160 bits as 32 base32 characters.
pub fn new_secret() -> String {
    Secret::generate().to_base32()
}

fn totp(secret_b32: &str, email: &str) -> Result<Totp, String> {
    let secret = Secret::try_from_base32(secret_b32).map_err(|e| e.to_string())?;
    Builder::new()
        .with_secret(secret)
        .with_issuer(Some(ISSUER))
        .with_account_name(email)
        .build()
        .map_err(|e| e.to_string())
}

/// The standard otpauth address the QR image encodes.
pub fn otpauth(secret_b32: &str, email: &str) -> Result<String, String> {
    totp(secret_b32, email)?.to_url().map_err(|e| e.to_string())
}

/// The QR image of the otpauth address, a PNG as base64.
pub fn qr_base64(secret_b32: &str, email: &str) -> Result<String, String> {
    totp(secret_b32, email)?.to_qr_base64().map_err(|e| e.to_string())
}

/// The code of the step holding `unix` seconds.
pub fn code_at(secret_b32: &str, unix: u64) -> Result<String, String> {
    Ok(totp(secret_b32, "x")?.generate(unix).to_string())
}

/// The 6 digits of a typed code: spaces are ignored, anything else is refused.
pub fn parse_code(raw: &str) -> Option<String> {
    let s: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    (s.len() == 6 && s.chars().all(|c| c.is_ascii_digit())).then_some(s)
}

/// The step of `now` (Unix seconds) a typed code matches, within one step either side.
/// Every candidate is compared, so the time taken does not tell which step matched.
pub fn match_step(secret_b32: &str, typed: &str, now: i64) -> Option<u64> {
    let code = parse_code(typed)?;
    let t = totp(secret_b32, "x").ok()?;
    let center = (now.max(0) as u64) / STEP;
    let mut found = None;
    for step in center.saturating_sub(1)..=center + 1 {
        let want = t.generate(step * STEP).to_string();
        if ct_eq(want.as_bytes(), code.as_bytes()) {
            found = Some(step);
        }
    }
    found
}

/// Ten recovery codes written as two groups of 5, upper case.
pub fn new_recovery_codes() -> Vec<String> {
    use rand::Rng;
    let mut rng = rand::rngs::OsRng;
    (0..10)
        .map(|_| {
            let c: String = (0..10)
                .map(|_| RECOVERY_ALPHABET[rng.gen_range(0..RECOVERY_ALPHABET.len())] as char)
                .collect();
            format!("{}-{}", &c[..5], &c[5..])
        })
        .collect()
}

/// The comparison form of a recovery code: upper case, no space, no dash; `None` when it
/// is not 10 characters of the alphabet.
pub fn normalize_recovery(raw: &str) -> Option<String> {
    let s: String = raw
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (s.len() == 10 && s.bytes().all(|b| RECOVERY_ALPHABET.contains(&b))).then_some(s)
}

/// SHA-256 as 64 hex characters of a normalized recovery code: the only copy the server keeps.
pub fn recovery_hash(normalized: &str) -> String {
    hex::encode(Sha256::digest(normalized.as_bytes()))
}
