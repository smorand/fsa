//! The persistent activity log (SPEC-0133): every successful mutation of a file or a
//! project, kept in the admin store and searched with the platform setting changes.
//!
//! `SafetyManager::record_audit` forwards each entry to an [`ActivitySink`]. The one
//! production sink is [`ActivityWriter`]: a bounded queue and one background task that
//! inserts in batches, so a request never waits for the database. A full queue drops the
//! oldest entry (and says so in the log) rather than block or grow without bound.
//!
//! Search ([`search`]) merges two sources, `activity_log` (source `file`) and
//! `setting_change` (source `setting`), newest first, with a keyset cursor `(at, id)`.
//! SQL prefilters by date, person, action and project; the target regex runs in the
//! application on a bounded window: pages of 1000 candidates, at most 20000 scanned per
//! call, after which the answer says `truncated: true` and the marker continues the scan.
//! The `regex` crate is linear time, so a pattern cannot be made to backtrack.

use crate::errors::{Result, ToolError};
use crate::storage::rel::{Query, RelationalDb, RowValues};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub const SOURCE_FILE: &str = "file";
pub const SOURCE_SETTING: &str = "setting";
/// Longest accepted `target` pattern, in characters.
pub const MAX_PATTERN_CHARS: usize = 200;
/// Rows read per scan step and total rows read per call when a regex is given.
const SCAN_PAGE: usize = 1000;
const SCAN_CAP: usize = 20_000;
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 200;
/// Most values a facet list returns.
pub const FACET_CAP: usize = 500;
/// Rows per delete statement of the retention purge.
pub const PURGE_BATCH: usize = 5000;
const WRITE_BATCH: usize = 500;
/// Entries the writer queue holds before it drops the oldest.
pub const QUEUE_CAP: usize = 10_000;

const COLS: &str = "id, at, person, project, op, path, detail";

/// One entry to store, as `record_audit` knows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityRow {
    pub id: String,
    pub at: String,
    pub person: String,
    pub project: String,
    pub op: String,
    pub path: String,
    pub detail: String,
}

impl ActivityRow {
    /// A row stamped now, under a fresh id.
    pub fn now(person: &str, project: &str, op: &str, path: &str, detail: &str) -> Self {
        Self {
            id: format!("act-{}", uuid::Uuid::new_v4().simple()),
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            person: person.into(),
            project: project.into(),
            op: op.into(),
            path: path.into(),
            detail: detail.into(),
        }
    }
}

/// Where `record_audit` hands each entry. Never blocks, never fails the caller.
#[async_trait::async_trait]
pub trait ActivitySink: Send + Sync {
    fn record(&self, row: ActivityRow);
    /// Write what is queued; the graceful stop calls it. Nothing to do by default.
    async fn flush(&self) {}
}

/// The rows of `activity_log`, over the admin database.
#[derive(Clone)]
pub struct ActivityStore {
    db: Arc<dyn RelationalDb>,
}

impl ActivityStore {
    pub fn new(db: Arc<dyn RelationalDb>) -> Self {
        Self { db }
    }

    /// [`search`] over this store's database.
    pub async fn search(&self, f: &Filters, marker: &str) -> Result<Value> {
        search(self.db.as_ref(), f, marker).await
    }

    /// Insert every row in one transaction.
    pub async fn insert_batch(&self, rows: &[ActivityRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.db.begin().await?;
        for r in rows {
            tx.execute(
                &Query::new(format!(
                    "INSERT INTO activity_log ({COLS}, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
                ))
                .bind(&r.id)
                .bind(&r.at)
                .bind(&r.person)
                .bind(&r.project)
                .bind(&r.op)
                .bind(&r.path)
                .bind(&r.detail)
                .bind(SOURCE_FILE),
            )
            .await?;
        }
        tx.commit().await
    }

    /// Delete the rows older than `cutoff` (an `at` string), in batches, and
    /// return how many went. Rows at or after the cutoff are never touched.
    pub async fn purge_before(&self, cutoff: &str) -> Result<u64> {
        let mut total = 0;
        loop {
            let n = self
                .db
                .execute(
                    &Query::new(format!(
                        "DELETE FROM activity_log WHERE id IN \
                         (SELECT id FROM activity_log WHERE at < ?1 LIMIT {PURGE_BATCH})"
                    ))
                    .bind(cutoff),
                )
                .await?;
            total += n;
            if (n as usize) < PURGE_BATCH {
                return Ok(total);
            }
        }
    }

    /// Distinct persons, actions and projects seen in the log and in the setting
    /// changes, each sorted and capped at [`FACET_CAP`].
    pub async fn facets(&self) -> Result<Value> {
        let mut sets: [BTreeSet<String>; 3] = Default::default();
        for (sql, slot) in [
            ("SELECT DISTINCT person FROM activity_log", 0),
            ("SELECT DISTINCT person FROM setting_change", 0),
            ("SELECT DISTINCT op FROM activity_log", 1),
            ("SELECT DISTINCT action FROM setting_change", 1),
            ("SELECT DISTINCT project FROM activity_log", 2),
        ] {
            for r in self.db.query(&Query::new(format!("{sql} LIMIT {}", FACET_CAP + 1))).await? {
                let v = r.text(0)?;
                if !v.is_empty() {
                    sets[slot].insert(v);
                }
            }
        }
        let [persons, ops, projects] = sets;
        let cap = |s: BTreeSet<String>| s.into_iter().take(FACET_CAP).collect::<Vec<_>>();
        Ok(json!({"persons": cap(persons), "ops": cap(ops), "projects": cap(projects)}))
    }
}

/// The background writer: a bounded queue and the task that drains it.
pub struct ActivityWriter {
    store: ActivityStore,
    queue: Mutex<VecDeque<ActivityRow>>,
    cap: usize,
    dropped: AtomicU64,
    wake: Notify,
    /// Held for a whole drain, so a `flush` waits for a batch the background task already took
    /// out of the queue: without it the flush saw an empty queue and returned while the insert
    /// was still running, and a graceful stop could lose that batch.
    draining: tokio::sync::Mutex<()>,
}

impl ActivityWriter {
    pub fn new(store: ActivityStore, cap: usize) -> Arc<Self> {
        Arc::new(Self {
            store,
            queue: Mutex::new(VecDeque::new()),
            cap: cap.max(1),
            dropped: AtomicU64::new(0),
            wake: Notify::new(),
            draining: tokio::sync::Mutex::new(()),
        })
    }

    /// Start the one task that writes. Needs a running tokio runtime.
    pub fn spawn(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                me.wake.notified().await;
                me.drain().await;
            }
        })
    }

    /// Entries lost because the queue was full, since start.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Entries waiting to be written.
    pub fn pending(&self) -> usize {
        self.queue.lock().expect("activity queue").len()
    }

    async fn drain(&self) {
        let _one_at_a_time = self.draining.lock().await;
        loop {
            let batch: Vec<ActivityRow> = {
                let mut q = self.queue.lock().expect("activity queue");
                let n = q.len().min(WRITE_BATCH);
                q.drain(..n).collect()
            };
            if batch.is_empty() {
                return;
            }
            if let Err(e) = self.store.insert_batch(&batch).await {
                tracing::warn!(error = %e.message, rows = batch.len(), "activity log write failed, rows dropped");
            }
        }
    }
}

#[async_trait::async_trait]
impl ActivitySink for ActivityWriter {
    async fn flush(&self) {
        self.drain().await;
    }

    fn record(&self, row: ActivityRow) {
        let overflow = {
            let mut q = self.queue.lock().expect("activity queue");
            q.push_back(row);
            let over = q.len() > self.cap;
            if over {
                q.pop_front();
            }
            over
        };
        if overflow && self.dropped.fetch_add(1, Ordering::Relaxed).is_multiple_of(1000) {
            tracing::warn!("activity log queue is full, the oldest entry was dropped");
        }
        self.wake.notify_one();
    }
}

/// Which sources a search reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Setting,
    Both,
}

/// A parsed search request.
#[derive(Debug, Clone)]
pub struct Filters {
    /// Inclusive lower bound, an `at` prefix string.
    from: Option<String>,
    /// Exclusive upper bound, the start of the instant after the inclusive `to`.
    before: Option<String>,
    pub persons: Vec<String>,
    pub ops: Vec<String>,
    pub projects: Vec<String>,
    target: Option<Regex>,
    pub kind: Kind,
    pub page_size: usize,
}

impl Filters {
    /// Read the query parameters of `GET /api/admin/activity`. Every refusal is
    /// `ERR_INVALID_ARGUMENT` (HTTP 400) carrying the reason.
    pub fn from_pairs(pairs: &[(String, String)]) -> Result<Self> {
        let one =
            |k: &str| pairs.iter().find(|(n, v)| n == k && !v.is_empty()).map(|(_, v)| v.as_str());
        let many = |k: &str| -> Vec<String> {
            pairs.iter().filter(|(n, v)| n == k && !v.is_empty()).map(|(_, v)| v.clone()).collect()
        };
        let from = one("from").map(|v| bound(v, false)).transpose()?;
        let before = one("to").map(|v| bound(v, true)).transpose()?;
        if let (Some(f), Some(b)) = (&from, &before)
            && f >= b
        {
            return Err(ToolError::invalid_argument("from is after to"));
        }
        let case_sensitive = matches!(one("case"), Some("1" | "true"));
        let target = one("target").map(|p| compile(p, case_sensitive)).transpose()?;
        let kind = match one("kind") {
            None | Some("all" | "both") => Kind::Both,
            Some("file") => Kind::File,
            Some("setting") => Kind::Setting,
            Some(other) => {
                return Err(ToolError::invalid_argument(format!(
                    "kind must be file, setting or all, got '{other}'"
                )));
            }
        };
        let page_size = match one("page_size") {
            None => DEFAULT_PAGE,
            Some(v) => {
                v.parse::<usize>().ok().filter(|n| (1..=MAX_PAGE).contains(n)).ok_or_else(|| {
                    ToolError::invalid_argument("page_size must be between 1 and 200")
                })?
            }
        };
        Ok(Self {
            from,
            before,
            persons: many("person"),
            ops: many("op"),
            projects: many("project"),
            target,
            kind,
            page_size,
        })
    }
}

fn compile(pattern: &str, case_sensitive: bool) -> Result<Regex> {
    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return Err(ToolError::invalid_argument(format!(
            "target is longer than {MAX_PATTERN_CHARS} characters"
        )));
    }
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(1 << 20)
        .build()
        .map_err(|e| ToolError::invalid_argument(format!("invalid target pattern: {e}")))
}

/// A date (`2025-03-01`) or datetime (RFC 3339, or `2025-03-01T10:30[:00]` read as UTC)
/// as a string comparable with a stored `at`. A lower bound is the instant itself;
/// an upper bound is the first instant after the inclusive value (a day, or a second),
/// so a stored `...:05Z` and `...:05.250Z` both count as the second 05.
fn bound(text: &str, upper: bool) -> Result<String> {
    use chrono::{Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
    let bad = || ToolError::invalid_argument(format!("'{text}' is not an ISO date or datetime"));
    let fmt = "%Y-%m-%dT%H:%M:%S";
    if let Ok(d) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let d = if upper { d.succ_opt().ok_or_else(bad)? } else { d };
        return Ok(format!("{}T00:00:00", d.format("%Y-%m-%d")));
    }
    let dt: NaiveDateTime = if let Ok(t) = chrono::DateTime::parse_from_rfc3339(text) {
        Utc.from_utc_datetime(&t.naive_utc()).naive_utc()
    } else {
        NaiveDateTime::parse_from_str(text, fmt)
            .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M"))
            .map_err(|_| bad())?
    };
    let dt = if upper { dt + Duration::seconds(1) } else { dt };
    Ok(dt.format(fmt).to_string())
}

/// One answer row, before it becomes JSON.
#[derive(Debug, Clone)]
struct Hit {
    id: String,
    at: String,
    person: String,
    project: String,
    op: String,
    path: String,
    detail: String,
    source: &'static str,
}

impl Hit {
    fn key(&self) -> String {
        format!("{}|{}", self.at, self.id)
    }

    fn target(&self) -> String {
        format!("{}:{}", self.project, self.path)
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id, "at": self.at, "person": self.person, "project": self.project,
            "op": self.op, "path": self.path, "detail": self.detail, "source": self.source,
        })
    }
}

fn split_marker(marker: &str) -> Result<Option<(String, String)>> {
    if marker.is_empty() {
        return Ok(None);
    }
    marker
        .split_once('|')
        .map(|(a, i)| Some((a.to_string(), i.to_string())))
        .ok_or_else(|| ToolError::invalid_argument("marker is not valid"))
}

/// The search described in the module docs. Returns
/// `{entries, marker (empty when done), truncated}`.
pub async fn search(db: &dyn RelationalDb, f: &Filters, marker: &str) -> Result<Value> {
    let mut cursor = split_marker(marker)?;
    let batch = if f.target.is_some() { SCAN_PAGE } else { f.page_size + 1 };
    let mut out: Vec<Value> = Vec::new();
    let mut scanned = 0usize;
    loop {
        let (cands, more) = fetch(db, f, cursor.as_ref(), batch).await?;
        for (i, hit) in cands.iter().enumerate() {
            scanned += 1;
            if f.target.as_ref().is_some_and(|re| !re.is_match(&hit.target())) {
                continue;
            }
            out.push(hit.json());
            if out.len() == f.page_size {
                let next = (i + 1 < cands.len() || more).then(|| hit.key());
                return Ok(answer(out, next, false));
            }
        }
        let Some(last) = cands.last() else { return Ok(answer(out, None, false)) };
        if !more {
            return Ok(answer(out, None, false));
        }
        cursor = split_marker(&last.key())?;
        if scanned >= SCAN_CAP {
            return Ok(answer(out, Some(last.key()), true));
        }
    }
}

fn answer(entries: Vec<Value>, marker: Option<String>, truncated: bool) -> Value {
    json!({"entries": entries, "marker": marker.unwrap_or_default(), "truncated": truncated})
}

/// The next `batch` candidates after `cursor`, newest first, from both sources, and
/// whether any source holds more beyond them.
async fn fetch(
    db: &dyn RelationalDb,
    f: &Filters,
    cursor: Option<&(String, String)>,
    batch: usize,
) -> Result<(Vec<Hit>, bool)> {
    let mut hits = Vec::new();
    let mut more = false;
    if f.kind != Kind::Setting {
        hits.extend(file_hits(db, f, cursor, batch + 1).await?);
    }
    // A project filter never matches a setting change: it belongs to no project.
    if f.kind != Kind::File && f.projects.is_empty() {
        hits.extend(setting_hits(db, f, cursor, batch + 1).await?);
    }
    // Each source returned batch + 1 at most, so a source over batch has more; the
    // merged list is cut to batch and what was cut is "more" as well.
    hits.sort_by(|a, b| (&b.at, &b.id).cmp(&(&a.at, &a.id)));
    if hits.len() > batch {
        more = true;
        hits.truncate(batch);
    }
    Ok((hits, more))
}

/// `WHERE` clause pieces shared by both sources, with `?N` numbering from `params`.
fn clause(
    f: &Filters,
    cursor: Option<&(String, String)>,
    person_col: &str,
    op_col: &str,
    project_col: Option<&str>,
    id_col: &str,
    q: &mut Vec<crate::storage::rel::SqlValue>,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push = |parts: &mut Vec<String>, col: &str, op: &str, v: &str| {
        q.push(v.into());
        parts.push(format!("{col} {op} ?{}", q.len()));
    };
    if let Some(from) = &f.from {
        push(&mut parts, "at", ">=", from);
    }
    if let Some(before) = &f.before {
        push(&mut parts, "at", "<", before);
    }
    let mut set = |parts: &mut Vec<String>, col: &str, vals: &[String]| {
        if vals.is_empty() {
            return;
        }
        let marks: Vec<String> = vals
            .iter()
            .map(|v| {
                q.push(v.as_str().into());
                format!("?{}", q.len())
            })
            .collect();
        parts.push(format!("{col} IN ({})", marks.join(", ")));
    };
    set(&mut parts, person_col, &f.persons);
    set(&mut parts, op_col, &f.ops);
    if let Some(col) = project_col {
        set(&mut parts, col, &f.projects);
    }
    if let Some((at, id)) = cursor {
        q.push(at.as_str().into());
        let a1 = q.len();
        q.push(at.as_str().into());
        let a2 = q.len();
        q.push(id.as_str().into());
        let i = q.len();
        parts.push(format!("(at < ?{a1} OR (at = ?{a2} AND {id_col} < ?{i}))"));
    }
    if parts.is_empty() { String::new() } else { format!("WHERE {}", parts.join(" AND ")) }
}

async fn file_hits(
    db: &dyn RelationalDb,
    f: &Filters,
    cursor: Option<&(String, String)>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let mut params = Vec::new();
    let wh = clause(f, cursor, "person", "op", Some("project"), "id", &mut params);
    let q = Query::new(format!(
        "SELECT {COLS} FROM activity_log {wh} ORDER BY at DESC, id DESC LIMIT {limit}"
    ))
    .bind_all(params);
    db.query(&q).await?.iter().map(read_file).collect()
}

fn read_file(r: &RowValues) -> Result<Hit> {
    Ok(Hit {
        id: r.text(0)?,
        at: r.text(1)?,
        person: r.text(2)?,
        project: r.text(3)?,
        op: r.text(4)?,
        path: r.text(5)?,
        detail: r.text(6)?,
        source: SOURCE_FILE,
    })
}

async fn setting_hits(
    db: &dyn RelationalDb,
    f: &Filters,
    cursor: Option<&(String, String)>,
    limit: usize,
) -> Result<Vec<Hit>> {
    let mut params = Vec::new();
    let wh = clause(f, cursor, "person", "action", None, "change_id", &mut params);
    let q = Query::new(format!(
        "SELECT change_id, at, person, action, target_kind, target_name, fields \
         FROM setting_change {wh} ORDER BY at DESC, change_id DESC LIMIT {limit}"
    ))
    .bind_all(params);
    let rows = db.query(&q).await?;
    rows.iter()
        .map(|r| {
            let fields: Vec<String> = serde_json::from_str(&r.text(6)?).unwrap_or_default();
            Ok(Hit {
                id: r.text(0)?,
                at: r.text(1)?,
                person: r.text(2)?,
                project: String::new(),
                op: r.text(3)?,
                path: format!("{} {}", r.text(4)?, r.text(5)?),
                detail: fields.join(", "),
                source: SOURCE_SETTING,
            })
        })
        .collect()
}
