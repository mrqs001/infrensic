//! Version 2 of the record model: evidence, with 128-bit IDs.

mod id;
mod record;

pub mod replay;
pub use id::{Id128, IdBuilder};
pub use record::*;
