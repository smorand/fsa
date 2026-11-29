//! Passwords: argon2id hashing, the rules, the one time password and the constant time
//! compare (SPEC-0120 FR-NEW-005, FR-NEW-013, FR-NEW-015).

pub const MIN_LEN: usize = 12;
pub const MAX_LEN: usize = 256;
/// The refusal text of a password that breaks the rules (FR-NEW-013).
pub const RULE_TEXT: &str =
    "The password must have at least 12 characters and differ from the email.";
pub const EMAIL_TEXT: &str = "Enter a valid email address.";

/// Trimmed and lower cased: the login id and the identity string projects use.
pub fn normalize_email(raw: &str) -> String {
    crate::util::normalize_identity(raw)
}

/// One `@`, a non empty part on each side, a dot in the right part, at most 254
/// characters, no white space or control character. Judged on the normalized form.
pub fn valid_email(email: &str) -> bool {
    if email.is_empty() || email.chars().count() > 254 {
        return false;
    }
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let mut parts = email.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    // A dot inside the right part, with something on each side of it.
    !local.is_empty()
        && !domain.is_empty()
        && domain.split('.').count() >= 2
        && domain.split('.').all(|label| !label.is_empty())
}

/// The password rules: 12 to 256 characters and not the email without letter case.
pub fn check_rules(password: &str, email: &str) -> Result<(), &'static str> {
    let n = password.chars().count();
    if !(MIN_LEN..=MAX_LEN).contains(&n) || normalize_email(password) == normalize_email(email) {
        return Err(RULE_TEXT);
    }
    Ok(())
}

/// An argon2id PHC string with its own random salt. Refuses a password over [`MAX_LEN`].
pub fn hash(password: &str) -> crate::Result<String> {
    use argon2::Argon2;
    use argon2::password_hash::PasswordHasher;
    if password.chars().count() > MAX_LEN {
        return Err(crate::errors::ToolError::invalid_argument(RULE_TEXT));
    }
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|_| crate::errors::ToolError::internal("the password could not be hashed"))
}

/// Whether `password` matches the PHC string `phc`; an unreadable hash never matches.
pub fn verify(password: &str, phc: &str) -> bool {
    use argon2::Argon2;
    use argon2::password_hash::PasswordVerifier;
    use argon2::password_hash::phc::PasswordHash;
    let Ok(parsed) = PasswordHash::new(phc) else { return false };
    Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
}

/// A hash of a random password, verified for an unknown email so both cases cost the
/// same work.
pub fn dummy_hash() -> &'static str {
    static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DUMMY.get_or_init(|| hash(&one_time_password()).expect("a fixed length password hashes"))
}

/// 20 characters from the 62 letters and digits minus `0 O o 1 l I` (FR-NEW-015).
pub fn one_time_password() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rngs::OsRng;
    (0..20).map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char).collect()
}

/// Compares two byte strings without stopping at the first difference.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
