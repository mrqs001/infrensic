//! Version 2 records: what the agent reads from a host and writes as evidence.
//!
//! Nothing here names or groups. `docs/design/record-contract.md` says what each record means.

pub mod snapshot;
pub mod safe_dir;
pub mod stores;
pub mod units;
pub mod conns;
pub mod ctnetlink;
pub mod identity;
pub mod ledger;
pub mod metrics;
pub mod samples;
pub mod observe;
pub mod sender;
pub mod spool;
