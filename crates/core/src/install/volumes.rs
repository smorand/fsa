//! The old volume check (SPEC-0119 FR-NEW-014): a project volume written before `volume_id`
//! scoped every row cannot be opened by the current schema. It is reported once per start and
//! skipped by the purge cycle; its file is only read, never repaired, moved or deleted (hard stop
//! S-90). The file is opened read only and immutable: no lock, no journal, no extra file, so
//! its bytes cannot change.

use crate::config::ServerConfig;
use crate::storage::StoreManager;
use crate::storage::traits::AdminBackend;
use rusqlite::{Connection, OpenFlags};
use std::fmt::Write;
use std::path::Path;

/// `path` as the path of a SQLite URI: every byte but the unreserved ones and `/` is escaped.
fn uri_path(path: &Path) -> String {
    let mut out = String::new();
    for b in path.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(*b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Whether the file opens as a database whose `nodes` table has no `volume_id` column. A file
/// that is absent, not a database, corrupt, locked or without a `nodes` table is not old: it
/// keeps whatever the purge cycle says about it today.
pub fn is_old(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    // An immutable open ignores the write ahead log: a healthy volume migrated just now may
    // still hold its new column there. Not telling is safer than flagging it.
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    if std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0) {
        return false;
    }
    let uri = format!("file:{}?immutable=1", uri_path(path));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let Ok(conn) = Connection::open_with_flags(uri, flags) else { return false };
    let Ok(mut stmt) = conn.prepare("PRAGMA table_info(nodes)") else { return false };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else { return false };
    let Ok(columns) = rows.collect::<Result<Vec<_>, _>>() else { return false };
    !columns.is_empty() && !columns.iter().any(|c| c == "volume_id")
}

/// The one warning line per old volume found now; each such project is marked on `stores` so
/// the purge cycle skips it without a line of its own. Only SQLite volumes can be old.
pub async fn warn_old(
    config: &ServerConfig,
    admin: &dyn AdminBackend,
    stores: &StoreManager,
) -> Vec<String> {
    if config.infra.meta.backend != crate::config::backend::SQLITE {
        return Vec::new();
    }
    let projects = match admin.list_all_projects().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "the old volume check could not list the projects");
            return Vec::new();
        }
    };
    let mut lines = Vec::new();
    for project in projects {
        let path = config.volume_meta_path(&project.id);
        if is_old(&path) {
            stores.mark_old_volume(&project.id);
            lines.push(format!(
                "warning: the volume of project '{}' ({}) was written by an older version and is skipped; its data is untouched",
                project.id,
                path.display()
            ));
        }
    }
    lines
}
