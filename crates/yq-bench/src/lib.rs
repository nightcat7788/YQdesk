//! Support modules for the `yq-bench` measurement tool: the JSON report
//! with its pass/fail thresholds, the quiet-machine wait, the animated
//! scene window that gives the capture something to film, and the helper
//! that keeps the controller's own window out of the capture.
//!
//! The command line only parses arguments; all logic lives here so
//! integration tests can call into it directly (Task 16b builds on this).

pub mod capture_exclude;
pub mod quiet_window;
pub mod report;
pub mod scene;
