//! The storage backend registry (SPEC-0138): the places a project's blobs can live, who may use
//! each, and the resolution of a project to its store. Rows are in the admin database; the
//! secrets are encrypted under the master key and never returned.

pub(crate) mod build;
pub(crate) mod connect;
pub(crate) mod legacy;
pub(crate) mod store;

pub use store::{BackendRow, BackendStore};

#[cfg(test)]
mod e2e;
#[cfg(test)]
mod e2e_access;
#[cfg(test)]
mod e2e_create;
#[cfg(test)]
mod e2e_gdrive;
#[cfg(test)]
mod e2e_legacy;
#[cfg(test)]
mod e2e_surfaces;
