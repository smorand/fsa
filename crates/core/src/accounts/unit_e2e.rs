//! SPEC-0120 unit tests UT-001 to UT-006.

use super::lock::Record;
use super::{password, session, url};

/// UT-001: argon2id, a salt per hash, verify, and the length bound.
#[test]
fn e2e_0120_ut001_hash_and_verify() {
    let a = password::hash("correct horse battery").unwrap();
    let b = password::hash("correct horse battery").unwrap();
    assert!(a.starts_with("$argon2id$"), "{a}");
    assert_ne!(a, b, "each hash has its own salt");
    assert!(password::verify("correct horse battery", &a));
    assert!(password::verify("correct horse battery", &b));
    assert!(!password::verify("correct horse batterz", &a));
    assert!(!password::verify("correct horse battery", "not a hash"));
    let long = "x".repeat(257);
    assert!(password::hash(&long).is_err(), "over 256 characters is refused before hashing");
    assert!(password::hash(&"x".repeat(256)).is_ok());
}

/// UT-002: the password and email rules, with their texts.
#[test]
fn e2e_0120_ut002_password_and_email_rules() {
    let email = "ann@example.com";
    assert_eq!(password::check_rules("elevenchars", email), Err(password::RULE_TEXT));
    assert_eq!(password::check_rules("twelvecharsx", email), Ok(()));
    assert_eq!(password::check_rules("ANN@EXAMPLE.COM", email), Err(password::RULE_TEXT));
    assert_eq!(password::check_rules(&"a".repeat(256), email), Ok(()));
    assert_eq!(password::check_rules(&"a".repeat(257), email), Err(password::RULE_TEXT));
    // Characters, not bytes: twelve multi byte characters pass.
    assert_eq!(password::check_rules(&"é".repeat(12), email), Ok(()));
    assert!(password::valid_email("a@b.co"));
    let long = format!("{}@b.co", "a".repeat(250));
    for bad in
        ["a@b", "a b@c.de", "@c.de", "a@@c.de", "a@.", "a@b.", "a@\u{7}b.co", "", long.as_str()]
    {
        assert!(!password::valid_email(bad), "{bad:?}");
    }
    assert_eq!(password::EMAIL_TEXT, "Enter a valid email address.");
}

/// UT-003: five failures lock for 15 minutes, then 30, doubling to 24 hours; a success clears.
#[test]
fn e2e_0120_ut003_lock_arithmetic() {
    let mut r = Record::default();
    let t0 = 1_000_000;
    for _ in 0..4 {
        r = r.failed(t0);
    }
    assert_eq!(r.remaining(t0), None, "four failures do not lock");
    r = r.failed(t0);
    assert_eq!(r.remaining(t0), Some(900));
    assert_eq!(r.remaining(t0 + 899), Some(1));
    assert_eq!(r.remaining(t0 + 900), None, "strictly before the end");
    // A locked attempt changes nothing and does not extend the lock.
    let same = r.failed(t0 + 10);
    assert_eq!(same, r);
    // After the lock ended the count restarts at 0 and the doubling stays.
    let t1 = t0 + 900;
    assert_eq!(r.failures, 0);
    let mut r2 = r;
    for _ in 0..5 {
        r2 = r2.failed(t1);
    }
    assert_eq!(r2.remaining(t1), Some(1800));
    let mut r3 = r2;
    let mut t = t1 + 1800;
    let mut last = 1800;
    for _ in 0..12 {
        for _ in 0..5 {
            r3 = r3.failed(t);
        }
        last = r3.remaining(t).unwrap();
        t += last;
    }
    assert_eq!(last, 86_400, "the doubling stops at 24 hours");
    // A success clears failures and doubling: the next lock is 15 minutes again.
    let mut ok = r2.succeeded();
    assert_eq!(ok, Record::default());
    for _ in 0..5 {
        ok = ok.failed(t);
    }
    assert_eq!(ok.remaining(t), Some(900));
}

/// UT-004: identifiers and lifetime.
#[test]
fn e2e_0120_ut004_session_lifetime() {
    let a = session::new_id();
    let b = session::new_id();
    assert_ne!(a, b);
    assert_eq!(a.len(), 43);
    assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "{a}");
    let h = session::hash_id(&a);
    assert_eq!(h.len(), 64);
    assert!(h.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_ne!(h, a);
    assert_eq!(h, session::hash_id(&a), "stable");
    let t = 5_000_000;
    let seen = t + 7 * 3600 + 59 * 60;
    assert!(session::is_live(t, seen, seen + 59 * 60), "idle 59 minutes");
    assert!(!session::is_live(t, seen, seen + 8 * 3600), "idle for exactly 8 hours is refused");
    assert!(session::is_live(t, seen, seen + 8 * 3600 - 1));
    assert!(!session::is_live(t, t + 16 * 3600, t + 24 * 3600 + 1), "idle 8h01");
    // Used every hour, still live just before 7 days, refused at exactly 7 days.
    assert!(session::is_live(t, t + 7 * 86_400 - 3600, t + 7 * 86_400 - 1));
    assert!(!session::is_live(t, t + 7 * 86_400 - 60, t + 7 * 86_400));
}

/// UT-005: only a path of this server is a return address.
#[test]
fn e2e_0120_ut005_return_address() {
    assert_eq!(url::safe_next("/app/tokens?x=1").as_deref(), Some("/app/tokens?x=1"));
    assert_eq!(url::safe_next("/a/../b").as_deref(), Some("/a/../b"));
    for bad in [
        "//evil.example",
        "/\\evil.example",
        "https://evil.example",
        "javascript:alert(1)",
        "/x\r\nSet-Cookie: a=b",
        "",
        "app/tokens",
        "/http://evil",
        "/",
        "/a\tb",
    ] {
        assert_eq!(url::safe_next(bad), None, "{bad:?}");
    }
}

/// UT-006: the email is normalized and the compare does not stop at the first difference.
#[test]
fn e2e_0120_ut006_normalization_and_constant_time_compare() {
    assert_eq!(password::normalize_email(" Ann@Example.COM "), "ann@example.com");
    let a = [7u8; 32];
    let mut b = a;
    assert!(password::ct_eq(&a, &b));
    b[31] ^= 1;
    assert!(!password::ct_eq(&a, &b), "differs in the last byte only");
    b = a;
    b[0] ^= 1;
    assert!(!password::ct_eq(&a, &b));
    assert!(!password::ct_eq(&a, &a[..31]), "different lengths");
    let otp = password::one_time_password();
    assert_eq!(otp.len(), 20);
    assert!(!otp.chars().any(|c| "0Oo1lI".contains(c)), "{otp}");
    assert!(otp.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_ne!(otp, password::one_time_password());
}
