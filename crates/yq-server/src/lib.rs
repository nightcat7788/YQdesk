//! The self-hosted directory server: HTTP API, SQLite storage and the
//! signature check every request passes. The library form is the product —
//! [`run_api`] binds on the given address (port 0 for an in-process test or
//! benchmark) — and `main.rs` is only the CLI shell around it.

pub mod api;
pub mod auth;
pub mod db;

pub use api::{RunningServer, ServerError, ServerOpts, run_api};
