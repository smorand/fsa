//! The key file (SPEC-0119 FR-NEW-003 to 008): where the master key rests, how it is checked
//! before the database opens and how it is created after (DEC-003). A refused start creates
//! no key file: creation is the last step, and only when the database holds no encrypted value.

use crate::git::oauth::cipher;
use crate::storage::traits::AdminBackend;
use anyhow::{Context, bail};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The variable naming the key file.
pub const ENV_KEY_FILE: &str = "FSA_KEY_FILE";
const ENV_KEY_TEXT: &str = "FSA_TOKEN_KEY";

/// Where the key is read from at this start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPlan {
    pub path: PathBuf,
    /// The person named the file (`FSA_KEY_FILE`), as opposed to the default under the data folder.
    pub explicit: bool,
}

/// What the file held when it was looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspected {
    Absent,
    Present([u8; 32]),
}

/// The plan and what it found, between the file checks and the database.
#[derive(Debug)]
pub struct Pending {
    pub plan: KeyPlan,
    pub inspected: Inspected,
}

/// The key of a start and the lines to print about it.
#[derive(Debug)]
pub struct Opened {
    pub key: [u8; 32],
    pub notes: Vec<String>,
}

fn non_blank(v: Option<String>) -> Option<String> {
    v.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// The key file of this start, if any: `FSA_KEY_FILE` when set (blank is unset), else the
/// default of an install start, but only while no key text is given (the key text then
/// works as before and no file is created). `None` keeps the key text path unchanged.
pub fn plan(env: &dyn Fn(&str) -> Option<String>, default: Option<&Path>) -> Option<KeyPlan> {
    if let Some(p) = non_blank(env(ENV_KEY_FILE)) {
        return Some(KeyPlan { path: PathBuf::from(p), explicit: true });
    }
    let text_given = crate::git::oauth::store::token_key_with(env).is_some();
    match default {
        Some(d) if !text_given => Some(KeyPlan { path: d.to_path_buf(), explicit: false }),
        _ => None,
    }
}

/// Looks at the file: a folder, a mode open to others, an empty or invalid content are
/// refused, naming the path and never the content. A path that does not exist is `Absent`.
pub fn inspect(path: &Path) -> anyhow::Result<Inspected> {
    let shown = path.display();
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if std::fs::symlink_metadata(path).is_ok() {
                bail!("the key file {shown} is a link to a file that does not exist");
            }
            return Ok(Inspected::Absent);
        }
        Err(e) => bail!("the key file {shown} cannot be read: {e}"),
    };
    if meta.is_dir() {
        bail!("the key file {shown} is a folder, not a file");
    }
    if meta.permissions().mode() & 0o077 != 0 {
        bail!("the key file {shown} can be read by other users; run: chmod 600 {shown}");
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("the key file {shown} cannot be read: {e}"))?;
    let text = text.trim();
    if text.is_empty() {
        bail!("the key file {shown} is empty");
    }
    match cipher::decode_key(text) {
        Ok(k) => Ok(Inspected::Present(k)),
        Err(_) => {
            bail!(
                "the key file {shown} does not hold a valid key: expected base64 text of 32 bytes"
            )
        }
    }
}

/// The plan and its inspection, before the database is opened. `None` when no key file is in play.
pub fn pending(
    env: &(dyn Fn(&str) -> Option<String> + Sync),
    default: Option<&Path>,
) -> anyhow::Result<Option<Pending>> {
    let Some(plan) = plan(env, default) else { return Ok(None) };
    let inspected = inspect(&plan.path)?;
    Ok(Some(Pending { plan, inspected }))
}

impl Pending {
    /// The key, once the database is open: the file's key, or a new one created now when
    /// the file is absent and the database holds no encrypted value.
    pub async fn finish(
        self,
        admin: &dyn AdminBackend,
        env: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> anyhow::Result<Opened> {
        let mut notes = Vec::new();
        if self.plan.explicit && crate::git::oauth::store::token_key_with(env).is_some() {
            notes.push(format!("warning: {ENV_KEY_FILE} wins over {ENV_KEY_TEXT}"));
        }
        let key = match self.inspected {
            Inspected::Present(k) => k,
            Inspected::Absent => {
                let shown = self.plan.path.display();
                if admin.holds_encrypted_values().await? {
                    bail!(
                        "the key file {shown} does not exist but the database holds encrypted settings; restore the key file or set {ENV_KEY_FILE} to its path"
                    );
                }
                let key = create(&self.plan.path)?;
                notes.push(format!("created the key file {shown}"));
                key
            }
        };
        Ok(Opened { key, notes })
    }
}

/// Writes a new key, never over an existing file; the folder is made private to the person when
/// it is created here. The key is written to a private temporary file and linked into place, so
/// the key file appears complete or not at all: two starts racing for it end with one key (the
/// loser reads it) and a failed write leaves no empty key file behind.
fn create(path: &Path) -> anyhow::Result<[u8; 32]> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty() && !p.exists()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .with_context(|| format!("cannot create the folder {}", parent.display()))?;
    }
    let text = cipher::generate_key_base64();
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".new-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()));
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, path));
    // The temporary name goes in every case; the key file is the link or it is not there.
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => cipher::decode_key(&text).map_err(|e| anyhow::anyhow!(e.message)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match inspect(path)? {
            Inspected::Present(k) => Ok(k),
            Inspected::Absent => {
                bail!("the key file {} vanished while it was created", path.display())
            }
        },
        Err(e) => bail!("cannot create the key file {}: {e}", path.display()),
    }
}
