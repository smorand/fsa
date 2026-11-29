//! The return address of the login page (SPEC-0120 FR-NEW-010): a path of this server or
//! nothing.

/// `Some(path)` when `raw` is a path of this server: one `/` followed by a character that
/// is neither `/` nor `\`, no control character, no `://`.
pub fn safe_next(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix('/')?;
    let first = rest.chars().next()?;
    if first == '/' || first == '\\' || raw.contains("://") || raw.chars().any(char::is_control) {
        return None;
    }
    Some(raw.to_string())
}
