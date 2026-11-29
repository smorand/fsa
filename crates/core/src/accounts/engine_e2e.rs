//! SPEC-0120 integration tests IT-001, IT-003, IT-004, IT-006, IT-007, IT-008 (SQLite).

use super::LocalAuth;
use super::engine::{
    Accounts, ChangeOutcome, ChangeRequest, LoginOutcome, SetupOutcome, SetupRequest,
};
use super::session;
use super::store::AccountStore;
use crate::errors::code;
use crate::storage::admin::RelationalAdminStore;
use crate::storage::rel::{Query, RelationalDb, SqliteRelationalDb};
use crate::storage::traits::AdminBackend;
use std::sync::Arc;

pub(super) const PW: &str = "correct horse battery";
pub(super) const LAST_ADMIN: &str = "The last active administrator cannot be disabled or demoted.";

pub(super) struct Stand {
    pub acc: Arc<Accounts>,
    pub local: Arc<LocalAuth>,
    pub db: Arc<dyn RelationalDb>,
}

pub(super) async fn stand(db: Arc<dyn RelationalDb>) -> Stand {
    let admin = RelationalAdminStore::new(db.clone());
    admin.connect().await.unwrap();
    let local = Arc::new(LocalAuth::default());
    let acc = Arc::new(Accounts::new(AccountStore::new(db.clone()), local.clone(), true));
    Stand { acc, local, db }
}

async fn sqlite_stand() -> Stand {
    stand(Arc::new(SqliteRelationalDb::open_in_memory().unwrap())).await
}

/// Opens setup and creates the first administrator; returns its session id.
pub(super) async fn first_admin(s: &Stand, email: &str) -> String {
    let code = s.local.open_setup();
    let req = SetupRequest { code: &code, email, password: PW, confirm: PW };
    match s.acc.setup(&req, "10.0.0.1").await.unwrap() {
        SetupOutcome::Created { session_id, .. } => session_id,
        other => panic!("setup refused: {other:?}"),
    }
}

pub(super) fn assert_locked(out: &LoginOutcome, about: i64) {
    match out {
        LoginOutcome::Locked(n) => assert!((about - 3..=about).contains(n), "locked for {n}"),
        other => panic!("expected a lock, got {other:?}"),
    }
}

async fn count(s: &Stand, table: &str) -> i64 {
    s.db.query_opt(&Query::new(format!("SELECT COUNT(*) FROM {table}")))
        .await
        .unwrap()
        .unwrap()
        .i64(0)
        .unwrap()
}

async fn active_admins(s: &Stand) -> i64 {
    s.db.query_opt(&Query::new("SELECT COUNT(*) FROM local_user WHERE is_admin=1 AND disabled=0"))
        .await
        .unwrap()
        .unwrap()
        .i64(0)
        .unwrap()
}

/// IT-001: users are caseless, survive a reopen, and so do their sessions.
#[tokio::test]
async fn e2e_0120_it001_users_on_sqlite_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admin.db");
    let (user_id, sid) = {
        let s = stand(Arc::new(SqliteRelationalDb::open(&path).unwrap())).await;
        let (view, otp) = s.acc.create_user("ann@example.com", false).await.unwrap();
        let e = s.acc.create_user("ANN@example.com", false).await.unwrap_err();
        assert_eq!(e.code, code::NO_CLOBBER);
        assert_eq!(e.message, "A user with this email already exists.");
        let LoginOutcome::Ok(signed) =
            s.acc.login("Ann@Example.com", &otp, None, "A").await.unwrap()
        else {
            panic!("sign in refused")
        };
        assert!(signed.must_change);
        (view.user_id, signed.session_id)
    };
    let s = stand(Arc::new(SqliteRelationalDb::open(&path).unwrap())).await;
    let users = s.acc.list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].user_id, user_id);
    assert_eq!(users[0].email, "ann@example.com");
    assert!(s.acc.session_user(&sid).await.unwrap().is_some(), "the session outlives the reopen");
}

/// IT-003: eight simultaneous setups create exactly one administrator.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_0120_it003_concurrent_setup_creates_one_administrator() {
    let s = sqlite_stand().await;
    let code = s.local.open_setup();
    let mut tasks = Vec::new();
    for i in 0..8 {
        let acc = s.acc.clone();
        let code = code.clone();
        tasks.push(tokio::spawn(async move {
            let email = format!("boss{i}@x.io");
            let req = SetupRequest { code: &code, email: &email, password: PW, confirm: PW };
            acc.setup(&req, "10.0.0.1").await.unwrap()
        }));
    }
    let mut created = 0;
    let mut closed = 0;
    for t in tasks {
        match t.await.unwrap() {
            SetupOutcome::Created { .. } => created += 1,
            SetupOutcome::Closed => closed += 1,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!((created, closed), (1, 7));
    assert_eq!(active_admins(&s).await, 1);
    assert_eq!(count(&s, "local_user").await, 1);
    let req = SetupRequest { code: &code, email: "late@x.io", password: PW, confirm: PW };
    assert_eq!(s.acc.setup(&req, "10.0.0.2").await.unwrap(), SetupOutcome::Closed);
}

/// IT-004: the last active administrator cannot go, and two at once leave one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_0120_it004_last_administrator_on_sqlite() {
    let s = sqlite_stand().await;
    first_admin(&s, "a@x.io").await;
    s.acc.create_user("u@x.io", false).await.unwrap();
    for e in [
        s.acc.set_disabled("a@x.io", true).await.unwrap_err(),
        s.acc.set_admin("a@x.io", false).await.unwrap_err(),
    ] {
        assert_eq!((e.code, e.message.as_str()), (code::NO_CLOBBER, LAST_ADMIN));
    }
    // Disabling a plain user is fine, and so is demoting a user who is not an administrator.
    s.acc.set_disabled("u@x.io", true).await.unwrap();
    s.acc.set_admin("u@x.io", false).await.unwrap();
    s.acc.create_user("b@x.io", true).await.unwrap();
    let (a, b) = (s.acc.clone(), s.acc.clone());
    let ta = tokio::spawn(async move { a.set_admin("a@x.io", false).await });
    let tb = tokio::spawn(async move { b.set_admin("b@x.io", false).await });
    let (ra, rb) = (ta.await.unwrap(), tb.await.unwrap());
    assert_eq!(ra.is_ok() as u8 + rb.is_ok() as u8, 1, "{ra:?} {rb:?}");
    assert_eq!(active_admins(&s).await, 1);
    assert!(s.local.is_admin("a@x.io") ^ s.local.is_admin("b@x.io"));
}

/// IT-006: five failures lock an email and an address alike, unknown emails included.
#[tokio::test]
async fn e2e_0120_it006_lock_engine() {
    let s = sqlite_stand().await;
    let (_, otp1) = s.acc.create_user("u1@x.io", false).await.unwrap();
    let (_, otp2) = s.acc.create_user("u2@x.io", false).await.unwrap();
    let checks0 = s.local.password_checks();
    for _ in 0..5 {
        assert_eq!(
            s.acc.login("u1@x.io", "wrong password 1", None, "A1").await.unwrap(),
            LoginOutcome::Wrong
        );
    }
    assert_locked(&s.acc.login("u1@x.io", &otp1, None, "A1").await.unwrap(), 900);
    for _ in 0..5 {
        assert_eq!(
            s.acc.login("nobody@x.io", "wrong password 1", None, "A2").await.unwrap(),
            LoginOutcome::Wrong
        );
    }
    assert_locked(&s.acc.login("nobody@x.io", &otp1, None, "A2").await.unwrap(), 900);
    for i in 0..5 {
        let e = format!("e{i}@x.io");
        assert_eq!(
            s.acc.login(&e, "wrong password 1", None, "A3").await.unwrap(),
            LoginOutcome::Wrong
        );
    }
    assert_locked(&s.acc.login("u2@x.io", &otp2, None, "A3").await.unwrap(), 900);
    assert_eq!(
        s.local.password_checks() - checks0,
        15,
        "one check per attempt that was not locked"
    );
    // The locks end 15 minutes later and a success resets the counters.
    s.local.advance(900);
    assert!(matches!(
        s.acc.login("u1@x.io", &otp1, None, "A1").await.unwrap(),
        LoginOutcome::Ok(_)
    ));
    // The second lock doubles.
    for _ in 0..5 {
        s.acc.login("u1@x.io", "wrong password 1", None, "A9").await.unwrap();
    }
    s.local.advance(900);
    for _ in 0..5 {
        s.acc.login("u2@x.io", "wrong password 1", None, "A9").await.unwrap();
    }
    assert_locked(&s.acc.login("u2@x.io", &otp2, None, "A9").await.unwrap(), 1800);
}

/// IT-007: a session is new at every sign in, stored hashed, and ends with the account.
#[tokio::test]
async fn e2e_0120_it007_session_lifecycle() {
    let s = sqlite_stand().await;
    let (_, otp) = s.acc.create_user("u@x.io", false).await.unwrap();
    let sign = |presented: Option<String>| {
        let acc = s.acc.clone();
        let otp = otp.clone();
        async move {
            match acc.login("u@x.io", &otp, presented.as_deref(), "A").await.unwrap() {
                LoginOutcome::Ok(x) => x.session_id,
                other => panic!("{other:?}"),
            }
        }
    };
    let s1 = sign(None).await;
    let s2 = sign(None).await;
    let s3 = sign(Some(s1.clone())).await;
    assert_ne!(s3, s1);
    assert!(
        s.acc.session_user(&s1).await.unwrap().is_none(),
        "the presented identifier is deleted"
    );
    assert!(s.acc.session_user(&s2).await.unwrap().is_some());
    let stored = s.db.query(&Query::new("SELECT sid_hash FROM local_session")).await.unwrap();
    let hashes: Vec<String> = stored.iter().map(|r| r.text(0).unwrap()).collect();
    assert!(hashes.contains(&session::hash_id(&s3)));
    assert!(!hashes.iter().any(|h| *h == s3 || *h == s2), "only hashes are stored");
    // Disabled: every session ends and signing in is refused.
    s.acc.set_disabled("u@x.io", true).await.unwrap();
    assert_eq!(count(&s, "local_session").await, 0);
    assert_eq!(s.acc.login("u@x.io", &otp, None, "A").await.unwrap(), LoginOutcome::Wrong);
    s.acc.set_disabled("u@x.io", false).await.unwrap();
    let s4 = sign(None).await;
    let s5 = sign(None).await;
    let me = s.acc.session_user(&s4).await.unwrap().unwrap();
    assert!(me.must_change);
    let new_pw = "another long password";
    let req = ChangeRequest { user: &me, current: &otp, new: new_pw, confirm: new_pw };
    assert_eq!(s.acc.change_password(&req, "A").await.unwrap(), ChangeOutcome::Changed);
    assert!(s.acc.session_user(&s5).await.unwrap().is_none(), "other sessions end");
    let me = s.acc.session_user(&s4).await.unwrap().unwrap();
    assert!(!me.must_change);
    // Idle for 8 hours: refused and removed.
    s.local.advance(8 * 3600);
    assert!(s.acc.session_user(&s4).await.unwrap().is_none());
    assert_eq!(count(&s, "local_session").await, 0, "an expired row is removed");
    // Sign out deletes the row.
    let s6 = match s.acc.login("u@x.io", new_pw, None, "A").await.unwrap() {
        LoginOutcome::Ok(x) => x.session_id,
        other => panic!("{other:?}"),
    };
    s.acc.logout(&s6).await.unwrap();
    s.acc.logout(&s6).await.unwrap();
    assert_eq!(count(&s, "local_session").await, 0);
}

/// IT-008: the setup code is kept hashed, locks after five wrong tries, works once.
#[tokio::test]
async fn e2e_0120_it008_setup_code_custody() {
    let s = sqlite_stand().await;
    let code = s.local.open_setup();
    let groups: Vec<&str> = code.split('-').collect();
    assert_eq!(groups.len(), 8);
    assert!(groups.iter().all(|g| g.len() == 4 && g.chars().all(|c| c.is_ascii_hexdigit())));
    for _ in 0..5 {
        let req = SetupRequest { code: "0000-wrong", email: "a@x.io", password: PW, confirm: PW };
        assert_eq!(s.acc.setup(&req, "A1").await.unwrap(), SetupOutcome::BadCode);
    }
    let right = SetupRequest { code: &code, email: "a@x.io", password: PW, confirm: PW };
    assert!(matches!(s.acc.setup(&right, "A1").await.unwrap(), SetupOutcome::Locked(_)));
    // The setup key locks every address (FR-NEW-006).
    assert!(matches!(s.acc.setup(&right, "A2").await.unwrap(), SetupOutcome::Locked(_)));
    s.local.advance(16 * 60);
    assert!(matches!(s.acc.setup(&right, "A1").await.unwrap(), SetupOutcome::Created { .. }));
    assert_eq!(
        s.acc.setup(&right, "A1").await.unwrap(),
        SetupOutcome::Closed,
        "the code is single use"
    );
    // Nothing the server stored holds the code, the email typed is never a lock key.
    for table in ["local_user", "local_session", "login_failure", "account_lock"] {
        for r in s.db.query(&Query::new(format!("SELECT * FROM {table}"))).await.unwrap() {
            for i in 0..r.len() {
                assert!(!format!("{:?}", r.value(i).unwrap()).contains(&code), "{table}");
            }
        }
    }
    let keys = s.db.query(&Query::new("SELECT fkey FROM login_failure")).await.unwrap();
    assert!(keys.iter().all(|r| {
        let k = r.text(0).unwrap();
        k.starts_with("a:") || k.starts_with("s:")
    }));
    // A restart prints another code.
    assert_ne!(LocalAuth::default().open_setup(), code);
}

/// Records with no live lock, untouched for a day, are swept; a standing lock is kept.
#[tokio::test]
async fn e2e_0120_it006b_failure_records_are_swept() {
    let s = sqlite_stand().await;
    s.acc.login("ghost@x.io", "wrong password 1", None, "A1").await.unwrap();
    for _ in 0..5 {
        s.acc.login("locked@x.io", "wrong password 1", None, "A2").await.unwrap();
    }
    assert_eq!(count(&s, "login_failure").await, 4);
    let now = s.local.now();
    let store = AccountStore::new(s.db.clone());
    assert_eq!(store.purge_failures(now - 86_400, now).await.unwrap(), 0, "nothing is a day old");
    s.local.advance(2 * 86_400);
    let later = s.local.now();
    // The 15 minute lock ended long ago, so all four records are old and unlocked.
    assert_eq!(store.purge_failures(later - 86_400, later).await.unwrap(), 4);
}

/// IT-011: `fsa migrate` copies the accounts and reports the four tables.
#[tokio::test]
async fn e2e_0120_it011_migrate_copies_accounts() {
    use crate::config::ServerConfig;
    let tmp = tempfile::tempdir().unwrap();
    let deployment = |name: &str| {
        let mut c = ServerConfig::default();
        c.infra.meta.dir = tmp.path().join(name).join("volumes").display().to_string();
        c.infra.blob.dir = tmp.path().join(name).join("blobs").display().to_string();
        c.infra.admin.path = tmp.path().join(name).join("admin.db").display().to_string();
        c
    };
    let (from, to) = (deployment("src"), deployment("dst"));
    let reg = crate::storage::RelationalRegistry::new();
    let src = crate::storage::open_admin_db(&from, &reg).await.unwrap();
    let s = stand(src.clone()).await;
    first_admin(&s, "a@x.io").await;
    let report = crate::migrate::migrate(&from, &to).await.unwrap();
    for table in ["local_user", "local_session", "login_failure", "account_lock"] {
        assert!(report.tables.iter().any(|t| t.table == table), "{table} in the report");
    }
    let rows = |t: &str| report.tables.iter().find(|r| r.table == t).unwrap().rows;
    assert_eq!((rows("local_user"), rows("local_session"), rows("login_failure")), (1, 1, 0));
    assert!(rows("account_lock") >= 1);
    let dst = crate::storage::open_admin_db(&to, &reg).await.unwrap();
    let copied = dst.query(&Query::new("SELECT email FROM local_user")).await.unwrap();
    assert_eq!(copied[0].text(0).unwrap(), "a@x.io");
}

/// Review finding: parallel guesses are bounded by the lock, not only sequential ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_0120_it006d_parallel_guesses_are_bounded() {
    let s = sqlite_stand().await;
    let (_, otp) = s.acc.create_user("u@x.io", false).await.unwrap();
    let before = s.local.password_checks();
    let mut tasks = Vec::new();
    for _ in 0..30 {
        let acc = s.acc.clone();
        tasks.push(tokio::spawn(async move {
            acc.login("u@x.io", "wrong password 1", None, "A1").await.unwrap()
        }));
    }
    let mut wrong = 0;
    for t in tasks {
        if t.await.unwrap() == LoginOutcome::Wrong {
            wrong += 1;
        }
    }
    let ran = s.local.password_checks() - before;
    assert!(
        ran <= 5 && wrong <= 5,
        "{ran} password checks and {wrong} wrong answers for 30 parallel tries"
    );
    assert_locked(&s.acc.login("u@x.io", &otp, None, "A1").await.unwrap(), 900);
    // A password far over the limit is simply wrong.
    s.local.advance(900);
    let huge = format!("{otp}{}", "x".repeat(5000));
    assert_eq!(s.acc.login("u@x.io", &huge, None, "A2").await.unwrap(), LoginOutcome::Wrong);
}

/// Review finding: the SQL that counts failures follows the arithmetic of `lock::Record`.
#[tokio::test]
async fn e2e_0120_it006c_the_store_follows_the_lock_arithmetic() {
    use super::lock::Record;
    let s = sqlite_stand().await;
    let store = AccountStore::new(s.db.clone());
    let mut model = Record::default();
    let mut now = 2_000_000;
    for round in 0..9 {
        for _ in 0..5 {
            model = model.failed(now);
            store.record_failure("u:k", now).await.unwrap();
        }
        assert_eq!(store.failure("u:k").await.unwrap(), model, "round {round}");
        now = model.locked_until + 1;
    }
    assert_eq!(model.remaining(now - 1), None);
    store.clear_failure("u:k").await.unwrap();
    assert_eq!(store.failure("u:k").await.unwrap(), Record::default());
}

/// Review finding: a valid login must not reset the address lock (password spray), and the
/// one time password cannot be kept as the new password.
#[tokio::test]
async fn e2e_0120_it013_spray_and_reused_password() {
    let s = sqlite_stand().await;
    let (_, otp) = s.acc.create_user("mine@x.io", false).await.unwrap();
    for i in 0..3 {
        let e = format!("v{i}@x.io");
        s.acc.login(&e, "wrong password 1", None, "SPRAY").await.unwrap();
    }
    // The attacker's own valid account signs in from the same address between guesses.
    let LoginOutcome::Ok(ok) = s.acc.login("mine@x.io", &otp, None, "SPRAY").await.unwrap() else {
        panic!("own login");
    };
    for e in ["v8@x.io", "v9@x.io"] {
        let outcome = s.acc.login(e, "wrong password 1", None, "SPRAY").await.unwrap();
        assert_eq!(outcome, LoginOutcome::Wrong);
    }
    let outcome = s.acc.login("v7@x.io", "wrong password 1", None, "SPRAY").await.unwrap();
    assert_locked(&outcome, 900);
    // The one time password is refused as the new password.
    let me = s.acc.session_user(&ok.session_id).await.unwrap().unwrap();
    let req = ChangeRequest { user: &me, current: &otp, new: &otp, confirm: &otp };
    assert!(matches!(
        s.acc.change_password(&req, "OTHER").await.unwrap(),
        ChangeOutcome::Invalid(_)
    ));
}
