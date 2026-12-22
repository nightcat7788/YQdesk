//! The local file-transfer layer: the sending source and the directory
//! browser live here; the receiving sink and the transfer engine join
//! from their own tasks. Nothing in this module knows a network exists.

pub mod browse;
pub mod source;

// NOTE: `OfferMeta` is defined in `source` only because Task 2's `sink`
// (the plan's home for it) runs in a parallel lane; the union merge
// replaces this re-export with `sink`'s.
pub use browse::{list_dir, make_dir};
pub use source::{OfferMeta, hash_file, plan_transfer, send_stream, send_stream_into};
