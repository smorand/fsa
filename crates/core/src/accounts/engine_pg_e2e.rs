//! SPEC-0120 IT-002 and IT-005 on PostgreSQL (`MCPFS_TEST_PG_DSN`, skipped without it). Real time: a paused clock jumps while a socket answer is in flight.

use super::engine::{LoginOutcome, SetupOutcome, SetupRequest};
use super::engine_e2e::{PW, Stand, first_admin, stand};
use crate::errors::code;
use crate::storage::rel::{PoolSettings, PostgresRelationalDb, Query, RelationalDb};
use std::sync::Arc;

struct Schema {
    dsn: String,
    name: String,
}

impl Schema {
    fn new() -> Option<Self> {
        let dsn = std::env::var("MCPFS_TEST_PG_DSN").ok().filter(|v| !v.trim().is_empty());
        let Some(dsn) = dsn else {
            eprintln!("MCPFS_TEST_PG_DSN is not set: PostgreSQL account tests skipped");
            return None;
        };
        let id = uuid::Uuid::new_v4().to_string().replace('-', "");
        Some(Self { dsn, name: format!("fsa_p120_{}", &id[..12]) })
    }

    async fn connect(&self) -> Arc<PostgresRelationalDb> {
        Arc::new(
            PostgresRelationalDb::connect(&self.dsn, &self.name, PoolSettings::default())
                .await
                .expect("MCPFS_TEST_PG_DSN is set but connection failed"),
        )
    }

    async fn drop(self, db: &Arc<PostgresRelationalDb>) {
        let _ = db.execute(&Query::new(format!("DROP SCHEMA \"{}\" CASCADE", self.name))).await;
    }
}

/// IT-002: the steps of IT-001 on PostgreSQL.
#[tokio::test]
async fn e2e_0120_it002_users_on_postgres_survive_a_reconnect() {
    let Some(schema) = Schema::new() else { return };
    let db = schema.connect().await;
    let s = stand(db.clone()).await;
    let (view, otp) = s.acc.create_user("ann@example.com", false).await.unwrap();
    let e = s.acc.create_user("ANN@example.com", false).await.unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (code::NO_CLOBBER, "A user with this email already exists.")
    );
    let LoginOutcome::Ok(signed) = s.acc.login("Ann@Example.com", &otp, None, "A").await.unwrap()
    else {
        panic!("sign in refused")
    };
    let s2 = stand(schema.connect().await).await;
    let users = s2.acc.list_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].user_id, view.user_id);
    assert!(s2.acc.session_user(&signed.session_id).await.unwrap().is_some());
    // Setup is single on this engine too.
    let code = s2.local.open_setup();
    let req = SetupRequest { code: &code, email: "boss@x.io", password: PW, confirm: PW };
    assert!(matches!(s2.acc.setup(&req, "A").await.unwrap(), SetupOutcome::Created { .. }));
    schema.drop(&db).await;
}

/// IT-005: two administrators demoting each other at the same instant leave one, 20 times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_0120_it005_last_administrator_on_postgres() {
    for round in 0..20 {
        let Some(schema) = Schema::new() else { return };
        let db = schema.connect().await;
        let s: Stand = stand(db.clone()).await;
        first_admin(&s, "a@x.io").await;
        s.acc.create_user("b@x.io", true).await.unwrap();
        let (a, b) = (s.acc.clone(), s.acc.clone());
        let ta = tokio::spawn(async move { a.set_admin("a@x.io", false).await });
        let tb = tokio::spawn(async move { b.set_admin("b@x.io", false).await });
        let (ra, rb) = (ta.await.unwrap(), tb.await.unwrap());
        assert_eq!(ra.is_ok() as u8 + rb.is_ok() as u8, 1, "round {round}: {ra:?} {rb:?}");
        let n = db
            .query_opt(&Query::new(
                "SELECT COUNT(*) FROM local_user WHERE is_admin=1 AND disabled=0",
            ))
            .await
            .unwrap()
            .unwrap()
            .i64(0)
            .unwrap();
        assert_eq!(n, 1, "round {round}");
        schema.drop(&db).await;
    }
}
