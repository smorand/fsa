//! Scheduled backup to an S3 compatible bucket and restore (SPEC-0136).

pub(crate) mod archive;
pub(crate) mod dump;
#[cfg(test)]
mod e2e;
#[cfg(test)]
mod e2e_files;
#[cfg(test)]
mod e2e_restore;
#[cfg(test)]
mod e2e_run;
#[cfg(test)]
pub(crate) mod fake_s3;
pub(crate) mod objects;
pub(crate) mod restore;
pub(crate) mod run;
pub(crate) mod service;

pub use service::RunStore;
