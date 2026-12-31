//! YQdesk core: wire protocol, tickets, and session state shared by every crate.

pub mod agent_client;
pub mod audio;
pub mod auth;
pub mod clipboard;
pub mod clock;
pub mod directory;
pub mod discovery;
pub mod doctor;
pub mod file;
pub mod gamepad;
pub mod gnb;
pub mod input;
pub mod media;
pub mod net_iface;
pub mod overlay;
pub mod panel;
pub mod pin;
pub mod platform;
pub mod port_forward;
pub mod protocol;
pub mod settings;
pub mod skill;
pub mod stats;
#[cfg(any(test, feature = "testutil"))]
pub mod testutil;
#[cfg(windows)]
#[doc(hidden)]
pub mod thread_priority;
pub mod ticket;
pub mod transport;
pub mod wol;
