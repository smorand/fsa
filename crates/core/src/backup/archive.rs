//! The snapshot object: a manifest and one NDJSON file per table, as `tar.gz`.

use crate::errors::{Result, ToolError};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;

pub(crate) const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct TableEntry {
    pub file: String,
    pub rows: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub(crate) struct Manifest {
    pub format: u32,
    pub app_version: String,
    /// `None` for a server without a master key.
    pub key_fingerprint: Option<String>,
    pub tables: Vec<TableEntry>,
    /// The blob keys of each project; empty when files are not included.
    pub blobs: BTreeMap<String, Vec<String>>,
}

pub(crate) struct Snapshot {
    pub manifest: Manifest,
    /// Read by restore; until then only the tests look at it.
    pub files: BTreeMap<String, Vec<u8>>,
}

pub(crate) fn sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn corrupt(why: impl std::fmt::Display) -> ToolError {
    ToolError::invalid_argument(format!("the snapshot is corrupt: {why}"))
}

pub(crate) fn build(manifest: &Manifest, files: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let head = serde_json::to_vec(manifest).map_err(|e| ToolError::internal(e.to_string()))?;
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    let entries = std::iter::once((MANIFEST, &head))
        .chain(files.iter().map(|(name, data)| (name.as_str(), data)));
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_slice())?;
    }
    Ok(tar.into_inner()?.finish()?)
}

/// Reads a snapshot and verifies every table file against the manifest.
pub(crate) fn read(bytes: &[u8]) -> Result<Snapshot> {
    let mut tar = tar::Archive::new(GzDecoder::new(bytes));
    let mut files = BTreeMap::new();
    for entry in tar.entries().map_err(corrupt)? {
        let mut entry = entry.map_err(corrupt)?;
        let name = entry.path().map_err(corrupt)?.display().to_string();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(corrupt)?;
        files.insert(name, data);
    }
    let head = files.remove(MANIFEST).ok_or_else(|| corrupt("no manifest"))?;
    let value: serde_json::Value = serde_json::from_slice(&head).map_err(corrupt)?;
    // Judged before the rest is parsed: a newer format may not parse at all.
    if value["format"].as_u64().is_some_and(|f| f > u64::from(FORMAT)) {
        return Err(ToolError::invalid_argument("the snapshot was made by a newer version of fsa"));
    }
    let manifest: Manifest = serde_json::from_value(value).map_err(corrupt)?;
    if manifest.tables.len() != files.len() {
        return Err(corrupt("the table files do not match the manifest"));
    }
    for table in &manifest.tables {
        let data = files.get(&table.file).ok_or_else(|| corrupt("a table file is missing"))?;
        if sha256(data) != table.sha256 {
            return Err(corrupt(format!("checksum mismatch on {}", table.file)));
        }
    }
    Ok(Snapshot { manifest, files })
}
