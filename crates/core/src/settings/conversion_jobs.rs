//! The tracker of the conversions a doco converter runs in the background
//! (SPEC-0127 FR-5): one row per submitted document in the admin table
//! `conversion_job`, on [`SettingsStore`]'s handle so SQLite and PostgreSQL share
//! every query.
//!
//! A row is `pending` until it ends `done`, `failed` or `superseded` (the source
//! changed, or a newer conversion of the same file replaced it). The one result
//! the service gives is kept in `result_json` until the companion is written, so
//! a failed write is retried without a second `/result` call.

use super::store::SettingsStore;
use crate::errors::Result;
use crate::storage::rel::{Query, RowValues};

pub const PENDING: &str = "pending";
pub const DONE: &str = "done";
pub const FAILED: &str = "failed";
pub const SUPERSEDED: &str = "superseded";

const COLS: &str = "job_id, project_id, path, source_sha256, converter_id, doco_job_id, state, \
     doco_state, attempts, errors, error, created_at, updated_at, finished_at, \
     CAST(CASE WHEN result_json IS NULL THEN 0 ELSE 1 END AS BIGINT), claimed_by, claimed_at";

/// One tracked conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionJob {
    pub job_id: String,
    pub project_id: String,
    pub path: String,
    pub source_sha256: String,
    pub converter_id: String,
    pub doco_job_id: String,
    pub state: String,
    pub doco_state: Option<String>,
    pub attempts: i64,
    pub errors: i64,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
    /// The result was fetched and waits for its companion write.
    pub has_result: bool,
    pub claimed_by: Option<String>,
    pub claimed_at: Option<String>,
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn read(r: &RowValues) -> Result<ConversionJob> {
    Ok(ConversionJob {
        job_id: r.text(0)?,
        project_id: r.text(1)?,
        path: r.text(2)?,
        source_sha256: r.text(3)?,
        converter_id: r.text(4)?,
        doco_job_id: r.text(5)?,
        state: r.text(6)?,
        doco_state: r.opt_text(7)?,
        attempts: r.i64(8)?,
        errors: r.i64(9)?,
        error: r.opt_text(10)?,
        created_at: r.text(11)?,
        updated_at: r.text(12)?,
        finished_at: r.opt_text(13)?,
        has_result: r.i64(14)? != 0,
        claimed_by: r.opt_text(15)?,
        claimed_at: r.opt_text(16)?,
    })
}

impl SettingsStore {
    /// Records a submitted document. A pending row of the same file is
    /// superseded in the same transaction: the newest submission is the one
    /// whose result may land.
    pub async fn insert_conversion_job(&self, job: &ConversionJob) -> Result<()> {
        let mut tx = self.db.begin().await?;
        tx.execute(
            &Query::new(
                "UPDATE conversion_job SET state=?1, updated_at=?2, finished_at=?2, result_json=NULL \
                 WHERE project_id=?3 AND path=?4 AND state=?5",
            )
            .bind(SUPERSEDED)
            .bind(&job.created_at)
            .bind(&job.project_id)
            .bind(&job.path)
            .bind(PENDING),
        )
        .await?;
        tx.execute(
            &Query::new(
                "INSERT INTO conversion_job (job_id, project_id, path, source_sha256, converter_id, \
                 doco_job_id, state, doco_state, attempts, errors, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 0, ?9, ?9)",
            )
            .bind(&job.job_id)
            .bind(&job.project_id)
            .bind(&job.path)
            .bind(&job.source_sha256)
            .bind(&job.converter_id)
            .bind(&job.doco_job_id)
            .bind(PENDING)
            .bind(job.doco_state.clone())
            .bind(&job.created_at),
        )
        .await?;
        tx.commit().await
    }

    pub async fn conversion_job(&self, job_id: &str) -> Result<Option<ConversionJob>> {
        let q =
            Query::new(format!("SELECT {COLS} FROM conversion_job WHERE job_id=?1")).bind(job_id);
        self.db.query_opt(&q).await?.as_ref().map(read).transpose()
    }

    /// Every pending row, oldest first.
    pub async fn pending_conversion_jobs(&self) -> Result<Vec<ConversionJob>> {
        let q = Query::new(format!(
            "SELECT {COLS} FROM conversion_job WHERE state=?1 ORDER BY created_at, job_id"
        ))
        .bind(PENDING);
        self.db.query(&q).await?.iter().map(read).collect()
    }

    pub async fn pending_conversion_count(&self) -> Result<i64> {
        let q = Query::new("SELECT COUNT(*) FROM conversion_job WHERE state=?1").bind(PENDING);
        Ok(self.db.query_opt(&q).await?.map(|r| r.i64(0)).transpose()?.unwrap_or(0))
    }

    /// Takes the row for `owner`: true when this call got it. A claim older
    /// than `stale_before` is taken over (its owner died).
    pub async fn claim_conversion_job(
        &self,
        job_id: &str,
        owner: &str,
        stale_before: &str,
    ) -> Result<bool> {
        let n = self
            .db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET claimed_by=?1, claimed_at=?2, attempts=attempts+1 \
                     WHERE job_id=?3 AND state=?4 AND (claimed_by IS NULL OR claimed_at<?5)",
                )
                .bind(owner)
                .bind(now())
                .bind(job_id)
                .bind(PENDING)
                .bind(stale_before),
            )
            .await?;
        Ok(n == 1)
    }

    pub async fn release_conversion_job(&self, job_id: &str) -> Result<()> {
        self.db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET claimed_by=NULL, claimed_at=NULL WHERE job_id=?1",
                )
                .bind(job_id),
            )
            .await?;
        Ok(())
    }

    /// The state doco reported; a good poll clears the run of errors.
    pub async fn note_doco_state(&self, job_id: &str, doco_state: &str) -> Result<()> {
        self.db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET doco_state=?1, errors=0, updated_at=?2 \
                     WHERE job_id=?3 AND state=?4",
                )
                .bind(doco_state)
                .bind(now())
                .bind(job_id)
                .bind(PENDING),
            )
            .await?;
        Ok(())
    }

    /// One more consecutive failed poll; the new count.
    pub async fn note_poll_error(&self, job_id: &str, text: &str) -> Result<i64> {
        self.db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET errors=errors+1, error=?1, updated_at=?2 \
                     WHERE job_id=?3 AND state=?4",
                )
                .bind(text)
                .bind(now())
                .bind(job_id)
                .bind(PENDING),
            )
            .await?;
        Ok(self.conversion_job(job_id).await?.map_or(0, |j| j.errors))
    }

    /// Keeps the one result the service gave, until the companion is written.
    pub async fn store_conversion_result(&self, job_id: &str, json: &str) -> Result<()> {
        self.db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET result_json=?1, updated_at=?2 WHERE job_id=?3",
                )
                .bind(json)
                .bind(now())
                .bind(job_id),
            )
            .await?;
        Ok(())
    }

    pub async fn conversion_result(&self, job_id: &str) -> Result<Option<String>> {
        let q = Query::new("SELECT result_json FROM conversion_job WHERE job_id=?1").bind(job_id);
        Ok(self.db.query_opt(&q).await?.map(|r| r.opt_text(0)).transpose()?.flatten())
    }

    /// Ends a pending row (`done`, `failed` or `superseded`); the kept result
    /// and the claim go with it. False when the row was no longer pending.
    pub async fn finish_conversion_job(
        &self,
        job_id: &str,
        state: &str,
        error: Option<&str>,
    ) -> Result<bool> {
        let at = now();
        let n = self
            .db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET state=?1, error=?2, updated_at=?3, finished_at=?3, \
                     result_json=NULL, claimed_by=NULL, claimed_at=NULL \
                     WHERE job_id=?4 AND state=?5",
                )
                .bind(state)
                .bind(error)
                .bind(at)
                .bind(job_id)
                .bind(PENDING),
            )
            .await?;
        Ok(n == 1)
    }

    /// The newest row of each of `paths` in `project`, or of every file of the
    /// project that has a pending row or ended in the last day when none is given.
    pub async fn conversion_status(
        &self,
        project: &str,
        paths: &[String],
    ) -> Result<Vec<ConversionJob>> {
        let rows = if paths.is_empty() {
            let q = Query::new(format!(
                "SELECT {COLS} FROM conversion_job WHERE project_id=?1 AND (state=?2 OR updated_at>=?3) \
                 ORDER BY created_at DESC, job_id DESC LIMIT 1000"
            ))
            .bind(project)
            .bind(PENDING)
            .bind((chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            self.db.query(&q).await?
        } else {
            let marks: Vec<String> = (0..paths.len()).map(|i| format!("?{}", i + 2)).collect();
            let q = Query::new(format!(
                "SELECT {COLS} FROM conversion_job WHERE project_id=?1 AND path IN ({}) \
                 ORDER BY created_at DESC, job_id DESC",
                marks.join(", ")
            ))
            .bind(project)
            .bind_all(paths.iter().cloned());
            self.db.query(&q).await?
        };
        // Two submissions of one file can share a second, so the order alone does
        // not say which is the newer: a row that was not superseded is the live
        // one, the newest superseded row only stands in when there is no other.
        let mut by_path: std::collections::BTreeMap<String, ConversionJob> = Default::default();
        for row in rows.iter().map(read) {
            let job = row?;
            let same_second_newer = |kept: &ConversionJob| {
                kept.created_at == job.created_at && job.state == PENDING && kept.state != PENDING
            };
            match by_path.get(&job.path) {
                Some(kept)
                    if (kept.state != SUPERSEDED || job.state == SUPERSEDED)
                        && !same_second_newer(kept) => {}
                _ => {
                    by_path.insert(job.path.clone(), job);
                }
            }
        }
        Ok(by_path.into_values().collect())
    }

    /// Marks every pending row of `path` superseded: the source was deleted or
    /// replaced by a file the row was not made from.
    pub async fn supersede_conversion_jobs(&self, project: &str, path: &str) -> Result<u64> {
        let at = now();
        self.db
            .execute(
                &Query::new(
                    "UPDATE conversion_job SET state=?1, updated_at=?2, finished_at=?2, \
                     result_json=NULL, claimed_by=NULL, claimed_at=NULL \
                     WHERE project_id=?3 AND path=?4 AND state=?5",
                )
                .bind(SUPERSEDED)
                .bind(at)
                .bind(project)
                .bind(path)
                .bind(PENDING),
            )
            .await
    }

    /// Drops the rows that ended before `before`, so the table does not grow for ever.
    pub async fn purge_conversion_jobs(&self, before: &str) -> Result<u64> {
        self.db
            .execute(
                &Query::new("DELETE FROM conversion_job WHERE state<>?1 AND finished_at<?2")
                    .bind(PENDING)
                    .bind(before),
            )
            .await
    }
}

#[cfg(test)]
impl SettingsStore {
    /// Runs a statement the tests need and no operation offers (a form change).
    pub(crate) async fn raw_execute(&self, query: &Query) -> Result<u64> {
        self.db.execute(query).await
    }
}
