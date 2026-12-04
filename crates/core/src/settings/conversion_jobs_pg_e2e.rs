//! SPEC-0127 FR-5 on a real PostgreSQL admin store: the scenarios of
//! `conversion_jobs_e2e`, run on a fresh schema of `MCPFS_TEST_PG_DSN`. They skip
//! without it.

use super::SettingsStore;
use super::conversion_jobs_e2e as s;
use crate::storage::admin::RelationalAdminStore;
use crate::storage::rel::{PoolSettings, PostgresRelationalDb};
use crate::storage::traits::AdminBackend;
use std::sync::Arc;

async fn pg() -> Option<SettingsStore> {
    let dsn = std::env::var("MCPFS_TEST_PG_DSN").ok().filter(|v| !v.trim().is_empty())?;
    let id = uuid::Uuid::new_v4().to_string().replace('-', "");
    let schema = format!("fsa_p127_{}", &id[..12]);
    let db = Arc::new(
        PostgresRelationalDb::connect(&dsn, &schema, PoolSettings::default())
            .await
            .expect("MCPFS_TEST_PG_DSN is set but connection failed"),
    );
    let admin = RelationalAdminStore::new(db);
    admin.connect().await.unwrap();
    admin.settings()
}

#[tokio::test]
async fn e2e_0127_040_pg_a_row_is_stored_read_back_and_superseded() {
    let Some(store) = pg().await else { return };
    s::insert_and_read(&store).await;
    let Some(store) = pg().await else { return };
    s::a_second_submission_supersedes_the_first(&store).await;
}

#[tokio::test]
async fn e2e_0127_041_pg_a_claim_is_exclusive_and_errors_count() {
    let Some(store) = pg().await else { return };
    s::claim_is_exclusive_until_released_or_stale(&store).await;
    let Some(store) = pg().await else { return };
    s::errors_count_and_a_good_poll_resets_them(&store).await;
}

#[tokio::test]
async fn e2e_0127_042_pg_a_row_ends_once_and_status_reads_the_newest() {
    let Some(store) = pg().await else { return };
    s::a_row_ends_once_and_its_result_goes_with_it(&store).await;
    let Some(store) = pg().await else { return };
    s::status_is_the_newest_row_per_path_and_project_scoped(&store).await;
}

#[tokio::test]
async fn e2e_0127_043_pg_supersede_purge_and_ordering() {
    let Some(store) = pg().await else { return };
    s::supersede_and_purge(&store).await;
    let Some(store) = pg().await else { return };
    s::pending_rows_come_oldest_first(&store).await;
}
