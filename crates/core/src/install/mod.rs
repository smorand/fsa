//! Install and first start (SPEC-0119): the key file, the data folder and what a start
//! with no configuration file does. The start mode is a value of its own, never a field of
//! `ServerConfig` (DEC-002), so the settings snapshot tests keep their shape.

pub mod key;
pub mod volumes;

use crate::config::ServerConfig;
use crate::errors::ToolError;
use anyhow::{Context, bail};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The data folder under the person's home folder (SPEC-0119 FR-NEW-009).
const DATA_UNDER_HOME: &str = ".local/share/fsa";
/// The file the hold is taken on, inside the data folder.
const HOLD_FILE: &str = "fsa.lock";

/// What a start with no configuration file adds to the configuration.
#[derive(Debug, Clone)]
pub struct Install {
    pub data_dir: PathBuf,
}

impl Install {
    /// The key file of a start that names none.
    pub fn key_path(&self) -> PathBuf {
        self.data_dir.join("key")
    }

    /// Creates the data folder (private to the person) and takes the hold on it: an OS file
    /// lock, which ends with the process however it ends, so a crash leaves nothing behind
    /// (DEC-004). The returned file must live as long as the server.
    pub fn take_hold(&self) -> anyhow::Result<std::fs::File> {
        let dir = &self.data_dir;
        if dir.exists() && !dir.is_dir() {
            bail!("{} is not a folder", dir.display());
        }
        if !dir.exists() {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create the folder {}", parent.display()))?;
            }
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(dir)
                .with_context(|| format!("cannot create the folder {}", dir.display()))?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join(HOLD_FILE))
            .with_context(|| format!("cannot open {}", dir.join(HOLD_FILE).display()))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("another fsa is already running on {}", dir.display())
            }
            Err(std::fs::TryLockError::Error(e)) => {
                bail!("cannot hold {}: {e}", dir.display())
            }
        }
    }
}

/// The configuration and the install value of a start with no configuration file: defaults
/// for everything but the database (and the database too when no address is given), all of
/// it under the data folder of `home`. Nothing is created here.
pub fn first_start(
    url: Option<&str>,
    home: Option<&str>,
) -> Result<(ServerConfig, Install), ToolError> {
    let home = home
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| ToolError::invalid_argument("cannot find the home folder; set HOME"))?;
    let data_dir = Path::new(home).join(DATA_UNDER_HOME);
    let at = |name: &str| data_dir.join(name).display().to_string();
    let mut config = ServerConfig::default();
    config.infra.meta.dir = at("volumes");
    config.infra.blob.dir = at("blobs");
    config.infra.admin.path = at("admin.db");
    config.search.tantivy_dir = at("search");
    if let Some(url) = url.map(str::trim).filter(|u| !u.is_empty()) {
        config.set_database_url(url)?;
    }
    Ok((config, Install { data_dir }))
}

/// The `--port` option: a number from 1 to 65535.
pub fn parse_port(raw: &str) -> Result<u16, ToolError> {
    raw.trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p >= 1)
        .ok_or_else(|| ToolError::invalid_argument("the port must be a number from 1 to 65535"))
}

#[cfg(test)]
mod e2e;
