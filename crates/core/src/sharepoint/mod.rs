//! Microsoft SharePoint linked folder (SPEC-0144): one way, read only copy of a SharePoint folder
//! into a project, the same shape as the Google Drive one (`crate::drive`). `store` holds the rows,
//! `graph` the Microsoft Graph client, `sync` the copy, `service` the connection and the links.

pub(crate) mod graph;
pub(crate) mod service;
pub(crate) mod store;
pub(crate) mod sync;

#[cfg(test)]
mod e2e_account;
#[cfg(test)]
mod e2e_link;
#[cfg(test)]
mod e2e_screen;
#[cfg(test)]
mod e2e_sync;
#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
pub(crate) mod harness;
