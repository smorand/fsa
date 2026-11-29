//! SPEC-0121 integration tests of the second factor engine (SQLite).

use super::LocalAuth;
use super::engine::{Accounts, MfaConfirmOutcome, MfaStartOutcome};
use super::engine_e2e::{PW, Stand, first_admin};
use super::mfa;
use super::store::AccountStore;
use crate::storage::admin::RelationalAdminStore;
use crate::storage::rel::{Query, RelationalDb, SqliteRelationalDb};
use crate::storage::traits::AdminBackend;
use std::sync::Arc;

const ADDR: &str = "10.0.0.1";

/// A stand whose account store holds `key` (the master key of the server) or none.
async fn keyed_stand(key: Option<[u8; 32]>) -> Stand {
    let db: Arc<dyn RelationalDb> = Arc::new(SqliteRelationalDb::open_in_memory().unwrap());
    RelationalAdminStore::new(db.clone()).connect().await.unwrap();
    let local = Arc::new(LocalAuth::default());
    let store = AccountStore::new(db.clone()).with_key(key);
    let acc = Arc::new(Accounts::new(store, local.clone(), true));
    Stand { acc, local, db }
}

async fn secret_column(s: &Stand) -> Option<String> {
    let q = Query::new("SELECT mfa_secret FROM local_user WHERE email_key='ann@x.io'");
    s.db.query_opt(&q).await.unwrap().unwrap().opt_text(0).unwrap()
}

/// IT-001: a second start replaces the pending secret; only the latest one confirms.
#[tokio::test]
async fn e2e_0121_it001_pending_setup() {
    let s = keyed_stand(Some([7u8; 32])).await;
    let sid = first_admin(&s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    let MfaStartOutcome::Started { secret: a, .. } = s.acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("start refused")
    };
    let MfaStartOutcome::Started { secret: b, .. } = s.acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("second start refused")
    };
    assert_ne!(a, b);
    let now = s.local.now() as u64;
    let ca = mfa::code_at(&a, now).unwrap();
    assert!(matches!(
        s.acc.mfa_confirm(&me, &ca, ADDR).await.unwrap(),
        MfaConfirmOutcome::WrongCode
    ));
    assert!(!s.acc.mfa_on("ann@x.io").await);
    let cb = mfa::code_at(&b, now).unwrap();
    let MfaConfirmOutcome::On { codes } = s.acc.mfa_confirm(&me, &cb, ADDR).await.unwrap() else {
        panic!("confirm refused")
    };
    assert_eq!(codes.len(), 10);
    assert!(s.acc.mfa_on("ann@x.io").await);
}

/// IT-005 (custody part): no key, no start; the stored value is not the secret and only
/// the right key opens it.
#[tokio::test]
async fn e2e_0121_it005_key_custody() {
    let none = keyed_stand(None).await;
    let sid = first_admin(&none, "ann@x.io").await;
    let me = none.acc.session_user(&sid).await.unwrap().unwrap();
    assert!(matches!(none.acc.mfa_start(&me, PW, ADDR).await.unwrap(), MfaStartOutcome::NoKey));

    let s = keyed_stand(Some([7u8; 32])).await;
    let sid = first_admin(&s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    let MfaStartOutcome::Started { secret, .. } = s.acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("start refused")
    };
    let code = mfa::code_at(&secret, s.local.now() as u64).unwrap();
    s.acc.mfa_confirm(&me, &code, ADDR).await.unwrap();
    let stored = secret_column(&s).await.expect("a stored secret");
    assert!(!stored.contains(&secret), "stored in clear");
    assert_eq!(s.acc.store.open_secret(&stored).as_deref(), Some(secret.as_str()));
    let other = AccountStore::new(s.db.clone()).with_key(Some([8u8; 32]));
    assert_eq!(other.open_secret(&stored), None, "another key opens nothing");
}

async fn enrolled(s: &Stand) -> super::engine::SessionUser {
    let sid = first_admin(s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    let MfaStartOutcome::Started { secret, .. } = s.acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("start refused")
    };
    let code = mfa::code_at(&secret, s.local.now() as u64).unwrap();
    assert!(matches!(
        s.acc.mfa_confirm(&me, &code, ADDR).await.unwrap(),
        MfaConfirmOutcome::On { .. }
    ));
    me
}

/// Review fix: a second start while the protection is on is refused, and a pending secret
/// planted by other means never replaces the enrolled one.
#[tokio::test]
async fn e2e_0121_it001b_start_refused_when_on() {
    let s = keyed_stand(Some([7u8; 32])).await;
    let me = enrolled(&s).await;
    assert!(matches!(s.acc.mfa_start(&me, PW, ADDR).await.unwrap(), MfaStartOutcome::AlreadyOn));
    let sealed = s.acc.store.seal_secret(&mfa::new_secret()).unwrap();
    s.acc.store.set_pending("ann@x.io", &sealed).await.unwrap();
    let mut tx = s.acc.store.begin().await.unwrap();
    let changed =
        AccountStore::enable_mfa_in(&mut tx, "ann@x.io", &sealed, 99_999_999_999).await.unwrap();
    assert!(!changed, "an enrolled person is never re enrolled without the old code");
}

/// Review fix: the update names the pending secret it read.
#[tokio::test]
async fn e2e_0121_it001c_confirm_binds_the_pending_secret() {
    let s = keyed_stand(Some([7u8; 32])).await;
    let sid = first_admin(&s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    s.acc.mfa_start(&me, PW, ADDR).await.unwrap();
    let other = s.acc.store.seal_secret(&mfa::new_secret()).unwrap();
    let mut tx = s.acc.store.begin().await.unwrap();
    let changed =
        AccountStore::enable_mfa_in(&mut tx, "ann@x.io", &other, 99_999_999_999).await.unwrap();
    assert!(!changed, "a secret that is not the pending one never turns the protection on");
}

/// Review fix: no setup in progress is not a failure and does not count.
#[tokio::test]
async fn e2e_0121_it001d_no_pending_is_not_counted() {
    let s = keyed_stand(Some([7u8; 32])).await;
    let sid = first_admin(&s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    for _ in 0..8 {
        assert!(matches!(
            s.acc.mfa_confirm(&me, "123456", ADDR).await.unwrap(),
            MfaConfirmOutcome::NoPending
        ));
    }
}

/// Review fix: a pending secret the key cannot open is dropped and answers no setup.
#[tokio::test]
async fn e2e_0121_it005b_unopenable_pending_is_dropped() {
    let s = keyed_stand(Some([7u8; 32])).await;
    let sid = first_admin(&s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    s.acc.mfa_start(&me, PW, ADDR).await.unwrap();
    let acc = Accounts::new(
        AccountStore::new(s.db.clone()).with_key(Some([8u8; 32])),
        s.local.clone(),
        true,
    );
    assert!(matches!(
        acc.mfa_confirm(&me, "123456", ADDR).await.unwrap(),
        MfaConfirmOutcome::NoPending
    ));
    let row = s.acc.store.mfa_row("ann@x.io").await.unwrap().unwrap();
    assert!(row.pending.is_none());
}

async fn enrolled_full(s: &Stand) -> (super::engine::SessionUser, String, Vec<String>) {
    let sid = first_admin(s, "ann@x.io").await;
    let me = s.acc.session_user(&sid).await.unwrap().unwrap();
    let MfaStartOutcome::Started { secret, .. } = s.acc.mfa_start(&me, PW, ADDR).await.unwrap()
    else {
        panic!("start refused")
    };
    let code = mfa::code_at(&secret, s.local.now() as u64).unwrap();
    let MfaConfirmOutcome::On { codes } = s.acc.mfa_confirm(&me, &code, ADDR).await.unwrap() else {
        panic!("confirm refused")
    };
    (me, secret, codes)
}

/// IT-009: disable needs the password and a code of a later step than the confirming one.
#[tokio::test]
async fn e2e_0121_it009_disable_with_code() {
    use super::engine::MfaDisableOutcome as D;
    let s = keyed_stand(Some([7u8; 32])).await;
    let (me, secret, _) = enrolled_full(&s).await;
    let same = mfa::code_at(&secret, s.local.now() as u64).unwrap();
    assert!(matches!(s.acc.mfa_disable(&me, PW, &same, ADDR).await.unwrap(), D::WrongCode));
    assert!(matches!(s.acc.mfa_disable(&me, "nope", &same, ADDR).await.unwrap(), D::WrongPassword));
    s.local.advance(30);
    let later = mfa::code_at(&secret, s.local.now() as u64).unwrap();
    assert!(matches!(s.acc.mfa_disable(&me, PW, &later, ADDR).await.unwrap(), D::Off));
    assert!(!s.acc.mfa_on("ann@x.io").await);
    let row = s.acc.store.mfa_row("ann@x.io").await.unwrap().unwrap();
    assert!(row.secret.is_none() && row.pending.is_none() && row.last_step == 0);
    assert!(matches!(s.acc.mfa_disable(&me, PW, &later, ADDR).await.unwrap(), D::NotOn));
}

/// IT-009: a recovery code disables once; a wrong one is refused and the codes are deleted.
#[tokio::test]
async fn e2e_0121_it009b_disable_with_recovery() {
    use super::engine::MfaDisableOutcome as D;
    let s = keyed_stand(Some([7u8; 32])).await;
    let (me, _, codes) = enrolled_full(&s).await;
    assert!(matches!(s.acc.mfa_disable(&me, PW, "AAAAA-AAAAA", ADDR).await.unwrap(), D::WrongCode));
    let typed = codes[3].replace('-', "").to_lowercase();
    assert!(matches!(s.acc.mfa_disable(&me, PW, &typed, ADDR).await.unwrap(), D::Off));
    let q = Query::new("SELECT COUNT(*) FROM mfa_recovery WHERE email_key='ann@x.io'");
    assert_eq!(s.db.query_opt(&q).await.unwrap().unwrap().i64(0).unwrap(), 0);
}

/// IT-009 and FR-NEW-007: wrong codes at disable share the lock; required refuses first and counts nothing.
#[tokio::test]
async fn e2e_0121_it009c_lock_and_required() {
    use super::engine::MfaDisableOutcome as D;
    let s = keyed_stand(Some([7u8; 32])).await;
    let (me, _, _) = enrolled_full(&s).await;
    s.local.set_require_mfa(true);
    for _ in 0..8 {
        assert!(matches!(
            s.acc.mfa_disable(&me, "nope", "000000", ADDR).await.unwrap(),
            D::Required
        ));
    }
    s.local.set_require_mfa(false);
    for _ in 0..5 {
        assert!(matches!(s.acc.mfa_disable(&me, PW, "000000", ADDR).await.unwrap(), D::WrongCode));
    }
    assert!(matches!(s.acc.mfa_disable(&me, PW, "000000", ADDR).await.unwrap(), D::Locked(_)));
}
