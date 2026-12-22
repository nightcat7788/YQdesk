//! The audio pipeline: the codec abstraction now; the playout buffer, the
//! sender and the receiver land in their own tasks. Each task adds its
//! module declaration and the merge keeps the sorted union.

pub mod codec;
#[cfg(feature = "testutil")]
pub mod fakes;
