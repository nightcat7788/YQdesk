//! The self-hosted directory server: HTTP API, SQLite storage, the signature
//! check every request passes, and the embedded plain-HTTP relay. The
//! library form is the product — [`run_api`] binds on the given address
//! (port 0 for an in-process test or benchmark) — and `main.rs` is only the
//! CLI shell around it.

mod account_api;
pub mod api;
pub mod auth;
pub mod db;
mod gnb_api;
pub mod relay;
pub mod share_api;
pub mod web_portal;
mod web_portal_session;

pub use api::{RunningServer, ServerError, ServerOpts, run_api};
pub use relay::{RelayAdmission, RelayHandle, RelayOpts, spawn_relay};
