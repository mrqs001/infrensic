//! Shared record model for the Infrensic agent, lab and server.

mod addr;
mod id;
mod record;
pub mod v2;

pub use addr::SockAddr;
pub use id::{EntityId, EntityKind, host_key, instance_key, service_key};
pub use record::{
    AgentStats, ConnEvent, ConnRecord, NameRule, Proto, Record, RequestRecord, ResolvedBy, Role, SCHEMA_VERSION,
    ServiceRecord,
};

/// Version of this crate, shared by every binary that reports one.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn crate_version_is_exposed() {
        assert_eq!(crate::VERSION, env!("CARGO_PKG_VERSION"));
    }
}
