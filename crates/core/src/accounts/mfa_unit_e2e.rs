//! SPEC-0121 unit tests UT-001 to UT-004: the pure second factor rules.

use super::mfa;

const EMAIL: &str = "ann@x.io";

/// A fixed secret (20 bytes) so every code is reproducible.
fn secret() -> String {
    "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_string()
}

/// UT-001: the otpauth address and the QR image.
#[test]
fn e2e_0121_ut001_otpauth_address_and_qr() {
    let s = mfa::new_secret();
    assert_eq!(s.len(), 32, "160 bits as 32 base32 characters: {s}");
    assert!(s.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
    assert_ne!(s, mfa::new_secret(), "each secret is random");

    let url = mfa::otpauth(&secret(), EMAIL).unwrap();
    assert!(url.starts_with("otpauth://totp/"), "{url}");
    assert!(url.contains("fsa"), "{url}");
    assert!(url.contains("ann%40x.io") || url.contains("ann@x.io"), "{url}");
    assert!(url.contains(&format!("secret={}", secret())), "{url}");
    assert!(url.contains("issuer=fsa"), "{url}");
    // The Key URI format omits digits, period and algorithm when they are the defaults
    // (6, 30, SHA1); parsing the address back proves it carries exactly those values.
    let back = totp_rs::Totp::from_url(&url).unwrap();
    assert_eq!(back.digits(), 6);
    assert_eq!(back.step(), 30);
    assert_eq!(back.algorithm(), totp_rs::Algorithm::SHA1);
    assert_eq!(back.issuer(), Some("fsa"));
    assert_eq!(back.account_name(), EMAIL);

    let qr = mfa::qr_base64(&secret(), EMAIL).unwrap();
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD.decode(qr).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a PNG image");
}

/// UT-002: only steps -1, 0, +1 pass, and the matched step is returned.
#[test]
fn e2e_0121_ut002_window_of_one_step() {
    let now: i64 = 1_700_000_000;
    let step = (now / 30) as u64;
    for (delta, ok) in [(-2i64, false), (-1, true), (0, true), (1, true), (2, false)] {
        let code = mfa::code_at(&secret(), (now + delta * 30) as u64).unwrap();
        let got = mfa::match_step(&secret(), &code, now);
        if ok {
            assert_eq!(got, Some((step as i64 + delta) as u64), "delta {delta}");
        } else {
            assert_eq!(got, None, "delta {delta}");
        }
    }
}

/// UT-003: the form of a code.
#[test]
fn e2e_0121_ut003_code_forms() {
    assert_eq!(mfa::parse_code("123 456").as_deref(), Some("123456"));
    assert_eq!(mfa::parse_code(" 123456 ").as_deref(), Some("123456"));
    for bad in ["12345", "1234567", "abcdef", "", "12345a", "   "] {
        assert_eq!(mfa::parse_code(bad), None, "{bad:?}");
        assert_eq!(mfa::match_step(&secret(), bad, 1_700_000_000), None, "{bad:?}");
    }
}

/// UT-004: recovery codes use the alphabet, compare without case, space or dash.
#[test]
fn e2e_0121_ut004_recovery_code_forms() {
    let codes = mfa::new_recovery_codes();
    assert_eq!(codes.len(), 10);
    let mut seen = std::collections::HashSet::new();
    for c in &codes {
        assert_eq!(c.len(), 11, "{c}");
        assert_eq!(c.as_bytes()[5], b'-', "{c}");
        assert!(
            c.chars().filter(|x| *x != '-').all(|x| "ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(x)),
            "{c}"
        );
        assert!(seen.insert(c.clone()), "unique");
    }
    assert_eq!(mfa::normalize_recovery("abcde-fghjk"), mfa::normalize_recovery("ABCDEFGHJK"));
    assert_eq!(mfa::normalize_recovery(" abcde fghjk ").as_deref(), Some("ABCDEFGHJK"));
    assert_eq!(mfa::normalize_recovery("short"), None);
    assert_ne!(mfa::recovery_hash("ABCDEFGHJK"), mfa::recovery_hash("ABCDEFGHJL"));
    assert_eq!(mfa::recovery_hash("ABCDEFGHJK").len(), 64);
}
