//! The generator builds a project's landing dashboard from its telemetry. New signals can add
//! panels while the generator owns the landing.
//!
//! [`read`] collects [`evidence`] for the project's members over a window. [`write`] turns
//! that evidence into a dashboard. [`service`] applies the same rules to a single workload.
//! `GET …/generated` returns the evidence and dashboard without saving either.

mod check;
pub mod evidence;
pub mod read;
pub mod service;
pub mod write;

pub use evidence::Evidence;
