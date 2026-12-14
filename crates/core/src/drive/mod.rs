//! Google Drive linked folder (SPEC-0137): one way, read only copy of a Drive folder into a
//! project. `store` holds the rows, `google` the client, `sync` the copy, `service` the schedule.

pub(crate) mod google;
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
mod e2e_tools;
#[cfg(test)]
pub(crate) mod fake;
#[cfg(test)]
pub(crate) mod harness;

/// The `state` query value of a Google URL, for the tests of other modules.
#[cfg(test)]
pub(crate) fn harness_state_of(url: &str) -> String {
    harness::Dk::state_of(url)
}
