//! Measurement scenarios driven by the controller (控制端). Each module
//! provides the controller-side run functions plus the host-side loop the
//! `--scenario` dispatch serves.

pub mod connect;
pub mod datagram;
pub mod priority;
pub mod stop;
pub mod switch;
pub mod throughput;
