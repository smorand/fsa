//! Runs backups one at a time, records each in `backup_run` and follows the schedule.

use super::run;
use crate::activity::{ActivityRow, ActivityStore};
use crate::errors::{Result, ToolError};
use crate::state::AppState;
use crate::storage::rel::{Query, RelationalDb, RowValues};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const COLS: &str = "run_id, trigger_kind, state, started_at, ended_at, size, row_count, \
                    files_sent, error";
/// How often the loop looks whether a backup is due.
const POLL: std::time::Duration = std::time::Duration::from_secs(60);
/// Who the activity log names when no person asked for the run.
const SYSTEM: &str = "system:backup";

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Run {
    pub run_id: String,
    pub trigger: String,
    /// `running`, `success` or `failed`.
    pub state: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub size: i64,
    pub rows: i64,
    pub files_sent: i64,
    pub error: Option<String>,
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse(row: &RowValues) -> Result<Run> {
    Ok(Run {
        run_id: row.text(0)?,
        trigger: row.text(1)?,
        state: row.text(2)?,
        started_at: row.text(3)?,
        ended_at: row.opt_text(4)?,
        size: row.i64(5)?,
        rows: row.i64(6)?,
        files_sent: row.i64(7)?,
        error: row.opt_text(8)?,
    })
}

/// The rows of `backup_run`, over the admin database.
#[derive(Clone)]
pub struct RunStore {
    db: Arc<dyn RelationalDb>,
}

impl RunStore {
    pub fn new(db: Arc<dyn RelationalDb>) -> Self {
        Self { db }
    }

    /// Newest first.
    pub(crate) async fn recent(&self, limit: u32) -> Result<Vec<Run>> {
        let sql = format!(
            "SELECT {COLS} FROM backup_run ORDER BY started_at DESC, run_id DESC LIMIT {limit}"
        );
        self.db.query(&Query::new(sql)).await?.iter().map(parse).collect()
    }

    async fn insert(&self, run: &Run) -> Result<()> {
        let sql =
            format!("INSERT INTO backup_run ({COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)");
        let query = Query::new(sql)
            .bind(&run.run_id)
            .bind(&run.trigger)
            .bind(&run.state)
            .bind(&run.started_at)
            .bind(run.ended_at.clone())
            .bind(run.size)
            .bind(run.rows)
            .bind(run.files_sent)
            .bind(run.error.clone());
        self.db.execute(&query).await.map(|_| ())
    }

    async fn finish(&self, run: &Run) -> Result<()> {
        let query = Query::new(
            "UPDATE backup_run SET state=?1, ended_at=?2, size=?3, row_count=?4, files_sent=?5, \
             error=?6 WHERE run_id=?7",
        )
        .bind(&run.state)
        .bind(run.ended_at.clone())
        .bind(run.size)
        .bind(run.rows)
        .bind(run.files_sent)
        .bind(run.error.clone())
        .bind(&run.run_id);
        self.db.execute(&query).await.map(|_| ())
    }

    /// The one activity row of an ended run. The run is already recorded, so a
    /// log that cannot be written does not change its outcome.
    async fn log(&self, person: &str, run: &Run) {
        let detail = match &run.error {
            Some(error) => format!("{}: {error}", run.state),
            None => run.state.clone(),
        };
        let row = ActivityRow::now(person, "", "backup.run", "", &detail);
        if let Err(e) = ActivityStore::new(self.db.clone()).insert_batch(&[row]).await {
            tracing::warn!(error = %e.message, "backup activity row not written");
        }
    }

    /// Ends the runs a stopped server left `running`.
    pub(crate) async fn fail_interrupted(&self) -> Result<u64> {
        let sql = format!("SELECT {COLS} FROM backup_run WHERE state='running'");
        let left = self.db.query(&Query::new(sql)).await?;
        for row in &left {
            let mut run = parse(row)?;
            run.state = "failed".into();
            run.error = Some("interrupted: the server stopped during the backup".into());
            self.finish(&run).await?;
            self.log(SYSTEM, &run).await;
        }
        Ok(left.len() as u64)
    }
}

/// One backup at a time per server, keyed by its stores.
static BUSY: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

pub(crate) struct Claim(usize);

impl Claim {
    pub(crate) fn take(state: &AppState) -> Result<Self> {
        let key = Arc::as_ptr(&state.stores) as usize;
        let mut busy = BUSY.lock().expect("backup mutex");
        if !busy.get_or_insert_default().insert(key) {
            return Err(ToolError::no_clobber("a backup is already running"));
        }
        Ok(Self(key))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(busy) = BUSY.lock().expect("backup mutex").as_mut() {
            busy.remove(&self.0);
        }
    }
}

fn store(state: &AppState) -> Result<RunStore> {
    state.admin.backup_runs().ok_or_else(|| ToolError::not_supported("backup is not supported"))
}

/// Claims the server and records the run as `running`.
async fn open(state: &AppState, trigger: &str, now: DateTime<Utc>) -> Result<(Claim, Run)> {
    let claim = Claim::take(state)?;
    let run = Run {
        run_id: format!("bkp-{}", uuid::Uuid::new_v4().simple()),
        trigger: trigger.into(),
        state: "running".into(),
        started_at: stamp(now),
        ended_at: None,
        size: 0,
        rows: 0,
        files_sent: 0,
        error: None,
    };
    store(state)?.insert(&run).await?;
    Ok((claim, run))
}

/// Makes the backup of an opened run and records how it ended.
async fn complete(state: &AppState, person: &str, mut run: Run, now: DateTime<Utc>) -> Result<Run> {
    let started = std::time::Instant::now();
    match run::backup(state, now).await {
        Ok(out) => {
            run.state = "success".into();
            run.size = i64::try_from(out.size).unwrap_or(i64::MAX);
            run.rows = i64::try_from(out.rows).unwrap_or(i64::MAX);
            run.files_sent = i64::try_from(out.files_sent).unwrap_or(i64::MAX);
            run.error = out.warning;
        }
        Err(e) => {
            tracing::warn!(error = %e.message, "backup failed");
            run.state = "failed".into();
            run.error = Some(e.message);
        }
    }
    let took = Duration::from_std(started.elapsed()).unwrap_or_default();
    run.ended_at = Some(stamp(now + took));
    let runs = store(state)?;
    runs.finish(&run).await?;
    runs.log(person, &run).await;
    Ok(run)
}

/// One backup now. A failed backup is a recorded run, not an error.
pub(crate) async fn run_now(state: &AppState, trigger: &str, now: DateTime<Utc>) -> Result<Run> {
    let (_claim, run) = open(state, trigger, now).await?;
    complete(state, SYSTEM, run, now).await
}

/// A backup asked for by `person`: recorded at once, made in the background.
pub(crate) async fn start(state: &Arc<AppState>, person: &str) -> Result<Run> {
    let backup = &state.config.backup;
    if backup.endpoint.trim().is_empty()
        || backup.bucket.trim().is_empty()
        || backup.access_key.is_empty()
        || backup.secret_key.is_empty()
    {
        return Err(ToolError::invalid_argument(
            "set the backup endpoint, bucket and keys, then restart the server",
        ));
    }
    let now = Utc::now();
    let (claim, run) = open(state, "manual", now).await?;
    let (state, person, opened) = (state.clone(), person.to_string(), run.clone());
    tokio::spawn(async move {
        let _claim = claim;
        if let Err(e) = complete(&state, &person, opened, now).await {
            tracing::warn!(error = %e.message, "backup run not recorded");
        }
    });
    Ok(run)
}

/// Starts a backup when one is due, and says whether it did.
pub(crate) async fn tick(state: &AppState, now: DateTime<Utc>) -> Result<bool> {
    let backup = &state.config.backup;
    if !backup.enabled {
        return Ok(false);
    }
    let last = store(state)?.recent(1).await?;
    let started = last.first().and_then(|r| DateTime::parse_from_rfc3339(&r.started_at).ok());
    if started
        .is_some_and(|s| now.signed_duration_since(s) < Duration::hours(backup.interval_hours))
    {
        return Ok(false);
    }
    match run_now(state, "schedule", now).await {
        Ok(_) => Ok(true),
        // A manual run is in progress, and it counts as the last attempt.
        Err(e) if e.code == crate::errors::code::NO_CLOBBER => Ok(false),
        Err(e) => Err(e),
    }
}

/// The schedule loop of the running server.
pub(crate) fn spawn_loop(
    state: Arc<AppState>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(POLL);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = ticker.tick() => {
                    if let Err(e) = tick(&state, Utc::now()).await {
                        tracing::warn!(error = %e.message, "backup schedule failed");
                    }
                }
            }
        }
    })
}
