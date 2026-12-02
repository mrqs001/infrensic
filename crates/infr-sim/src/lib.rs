//! A seeded fleet simulator for the storage benchmark.

pub mod faults;
pub mod fleet;
pub mod generate;
pub mod profile;
pub mod reference;
pub mod rng;
pub mod rows;

pub use faults::FaultPlan;
pub use fleet::{Edge, Fleet, FleetStats, Host, Instance, Series, SeriesKind, Service, Template, stats};
pub use generate::Generator;
pub use profile::Profile;
pub use reference::RowStore;
pub use rows::*;
