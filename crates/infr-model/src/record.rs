//! The records an agent emits, one JSON object per line.
//!
//! Time: `ts_ns` is UTC nanoseconds since the Unix epoch. `duration_ns` is a
//! difference of monotonic readings. An `Option` that is `None` means "not
//! observed", never zero or false.

use serde::{Deserialize, Serialize};

use crate::{EntityId, SockAddr};

/// Version of the line format. A reader rejects a version it does not know.
pub const SCHEMA_VERSION: u16 = 1;

/// Which naming rule produced a service name, strongest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameRule {
    AppPublished,
    Workload,
    LanguageHeuristic,
    Executable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Client,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnEvent {
    /// The handshake completed while the agent was watching.
    Open,
    /// The connection was already established when the agent first saw it.
    Existing,
    Close,
    /// The connection attempt ended without being established.
    Failed,
}

/// Where a NAT resolution came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedBy {
    ConnectArg,
    Conntrack,
    ConntrackSeed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    Http1,
    Postgres,
}

/// One process incarnation and the service it belongs to. `listen` is empty for
/// a process with no listening socket.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceRecord {
    pub ts_ns: u64,
    pub host: EntityId,
    pub service: EntityId,
    pub instance: EntityId,
    pub scope: String,
    pub namespace: String,
    pub name: String,
    pub name_rule: NameRule,
    /// What the name was read from, such as `systemd:unit` or `kernel:comm`.
    pub name_source: String,
    pub pid: u32,
    pub start_ticks: u64,
    pub boot_id: String,
    pub netns: u32,
    pub exe: String,
    pub container_id: Option<String>,
    pub listen: Vec<SockAddr>,
    /// Set on the last record for a process the agent saw exit.
    pub exited_ts_ns: Option<u64>,
}

/// One event in the life of a TCP connection, seen from one end.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConnRecord {
    pub ts_ns: u64,
    pub host: EntityId,
    pub instance: EntityId,
    pub pid: u32,
    pub comm: String,
    pub netns: u32,
    /// Opaque ID that pairs an `Open` with its `Close`. Zero on `Existing`
    /// records, which come from `/proc` and have no kernel socket to name.
    pub sock_id: u64,
    pub role: Role,
    pub event: ConnEvent,
    pub local: SockAddr,
    /// The peer address on the socket.
    pub remote: SockAddr,
    /// The address the client passed to `connect()`.
    pub requested: Option<SockAddr>,
    /// The real backend after NAT resolution. `None` when no translation was found.
    pub resolved: Option<SockAddr>,
    pub resolved_by: Option<ResolvedBy>,
    pub bytes_sent: u64,
    pub bytes_recv: u64,
    pub retransmits: u32,
    pub srtt_us: u32,
}

/// One request and its response. For PostgreSQL, `method` is the first SQL
/// keyword in upper case, `target` is empty, and `status` is 0 for success and
/// 1 for an error response.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    pub ts_ns: u64,
    pub host: EntityId,
    pub instance: EntityId,
    pub pid: u32,
    pub role: Role,
    pub proto: Proto,
    pub local: SockAddr,
    pub remote: SockAddr,
    pub method: String,
    pub target: String,
    pub status: u16,
    pub duration_ns: u64,
}

/// The agent describing itself. Drops are counted where they happen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentStats {
    pub ts_ns: u64,
    pub rss_kb: u64,
    pub cpu_ms_total: u64,
    /// Kernel memory held by the agent's eBPF maps, which RSS does not show.
    pub bpf_map_bytes: u64,
    pub events_seen: u64,
    pub l7_raw_events: u64,
    /// Events the kernel could not place in a ring buffer.
    pub kernel_dropped: u64,
    /// Events dropped because the user-space queue was full.
    pub queue_dropped: u64,
    /// Records that could not be written to the output.
    pub output_dropped: u64,
    /// NAT lookups where two sources disagreed.
    pub resolve_conflicts: u64,
    pub probes_attached: Vec<String>,
    /// One entry per capability that is not working, as `<area>: <reason>`.
    pub degraded: Vec<String>,
    /// Runs of the agent's own programs that the kernel skipped, because another eBPF program
    /// was already running on that CPU. Each one is an event that was never produced, and no
    /// ring buffer counter sees it. Which skips a kernel counts depends on its version and on the
    /// kind of program, and older kernels count none, so zero means "none counted" and not "none".
    /// A skipped state change may also have been repaired at the socket's next one.
    #[serde(default)]
    pub probe_missed: u64,
    /// The programs behind `probe_missed`, as `<program>=<count>`.
    #[serde(default)]
    pub probe_missed_by: Vec<String>,
}

/// One line of agent output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Line", into = "Line")]
pub enum Record {
    Service(ServiceRecord),
    Conn(ConnRecord),
    Request(RequestRecord),
    Stats(AgentStats),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Body {
    Service(ServiceRecord),
    Conn(ConnRecord),
    Request(RequestRecord),
    Stats(AgentStats),
}

/// The wire form: the record's fields with `kind` and `v` beside them.
#[derive(Clone, Serialize, Deserialize)]
struct Line {
    v: u16,
    #[serde(flatten)]
    body: Body,
}

impl From<Record> for Line {
    fn from(record: Record) -> Self {
        let body = match record {
            Record::Service(r) => Body::Service(r),
            Record::Conn(r) => Body::Conn(r),
            Record::Request(r) => Body::Request(r),
            Record::Stats(r) => Body::Stats(r),
        };
        Line { v: SCHEMA_VERSION, body }
    }
}

impl TryFrom<Line> for Record {
    type Error = String;

    fn try_from(line: Line) -> Result<Self, Self::Error> {
        if line.v != SCHEMA_VERSION {
            return Err(format!("unknown schema version {}, this reader knows {SCHEMA_VERSION}", line.v));
        }
        Ok(match line.body {
            Body::Service(r) => Record::Service(r),
            Body::Conn(r) => Record::Conn(r),
            Body::Request(r) => Record::Request(r),
            Body::Stats(r) => Record::Stats(r),
        })
    }
}
