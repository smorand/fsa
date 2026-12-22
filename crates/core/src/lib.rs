//! fsa: a streamable-HTTP MCP server exposing a simulated multi-project
//! filesystem, over SQLite or PostgreSQL.
//!
//! It began as a strict 1:1 port of a C#/.NET 9 implementation, which is why many
//! comments still explain a shape by pointing at it. That lineage is history, not a
//! constraint: parity was retired deliberately (see `.agent_docs/lineage.md`) and the
//! frozen external contract is now this project's own, pinned by
//! `tool-contract-golden.json`. A reference to the C# explains where a decision came
//! from; it is never a reason to keep or change behaviour.

pub mod accounts;
pub mod activity;
#[cfg(test)]
mod activity_e2e;
pub mod api;
pub mod app;
pub mod app_shell;
pub mod backup;
pub mod chunking;
pub mod cli;
pub mod companion_migration;
pub mod config;
pub mod conversion_poller;
#[cfg(test)]
mod conversion_poller_e2e;
#[cfg(test)]
mod conversion_ui_e2e;
pub mod converters_screen;
pub mod core;
pub mod deleted_projects_screen;
pub mod docs;
pub mod drive;
pub mod drive_screen;
pub mod env_compat;
pub mod errors;
#[cfg(test)]
mod explorer_e2e;
pub mod exports;
pub mod file_metadata_screen;
pub mod git;
pub mod identity;
pub mod install;
pub mod keys;
pub mod logging;
pub mod mcp;
pub mod mcp_mount;
pub mod migrate;
pub mod models_screen;
#[cfg(test)]
mod projects_e2e;
pub mod projects_screen;
pub mod purge;
pub mod quota;
pub mod safety;
pub mod search;
#[cfg(test)]
mod selection_e2e;
pub mod settings;
pub mod settings_screen;
pub mod sharepoint;
pub mod sharepoint_screen;
pub mod state;
pub mod storage;
pub mod storage_screen;
pub mod token_screen;
pub mod tools;
pub mod trash_screen;
pub mod util;

pub use errors::{Result, ToolError};
