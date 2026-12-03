// What the API answers, as far as the page uses it. Times are nanoseconds since 1970.

export type Kind = "K8s" | "Compose" | "Container" | "Unit" | "Process" | "Unidentified";

export interface WorkloadKey {
  authority: string;
  kind: Kind;
  namespace: string;
  name: string;
}

export interface SockAddr {
  ip: string;
  port: number;
}

export type Party =
  | { Workload: WorkloadKey }
  | { ManagerSocket: { authority: string; addr: SockAddr; unit_hint: string | null } }
  | { Holders: WorkloadKey[] }
  | { Candidates: WorkloadKey[] }
  | { Address: SockAddr }
  | "UnknownProcess";

export interface Member {
  producer: string;
  process: { boot_id: string; pid: number; start_ticks: number };
  presence: "Present" | "Maybe" | "Gone";
  container: string | null;
  pod: string | null;
  cgroup?: string;
  container_id?: string | null;
  certainty: string;
  basis: string;
}

export interface Workload {
  key: WorkloadKey;
  certainty: string;
  basis: string;
  members: Member[];
}

export interface Edge {
  client: Party;
  client_container: string | null;
  /** The host whose records saw the client end, when the client is a process nobody could name. */
  client_producer?: string | null;
  server: Party;
  server_container: string | null;
  /** The host whose records saw the server end, when the server is a process nobody could name. */
  server_producer?: string | null;
  connections: number;
  possible: number;
  class: "Ordinary" | "NodeAgent";
  basis: string;
  direction_known: boolean;
}

export type Covered = "Yes" | { Uncertain: string } | { No: string };

export interface Capability {
  name: string;
  state: "ok" | "degraded" | "absent" | "expected_missing";
  reason: string | null;
}

export interface ProducerView {
  producer: string;
  coverage: Covered;
  capabilities: Capability[];
  pending: number;
  lost: number;
}

export interface Graph {
  workloads: Workload[];
  edges: Edge[];
  producers: ProducerView[];
}

export interface GraphAnswer {
  at: bigint;
  k: number | bigint;
  records: number;
  took_ms: number;
  graph: Graph;
  /** Each part of the project the question named, with its state at V (PartState). */
  parts?: PartState[];
  /** Under a project: the workloads at its edges' other ends, and whether each is present at V. */
  outside?: { workload: WorkloadKey; present: boolean; in_everything: WorkloadKey[] }[];
  project?: ProjectSaid;
  /** Under Everything else (`unclaimed=yes`): every project's version the answer was made at. */
  projects?: { name: string; version: number | bigint }[];
  moment?: string;
}

export interface ProducerFacts {
  producer: string;
  hostname?: string | null;
  agent_version?: string | null;
  kernel?: string | null;
  coverage?: Covered;
  capabilities?: Capability[];
  pending?: number;
  lost?: number;
  last_scan?: bigint | null;
  last_heartbeat?: bigint | null;
  records: boolean;
  enrolled: boolean;
}

export interface ProducersAnswer {
  at: bigint | null;
  k: number | bigint;
  producers: ProducerFacts[];
  project?: ProjectSaid;
}

export interface WorkloadAnswer {
  at: bigint;
  k: number | bigint;
  workload: Workload;
  edges: Edge[];
  coverage: ProducerView[];
}

/** One bucket of a series: its start, its value or a gap, how much of it is covered, and whether a limit changed in it. */
export interface MetricPoint {
  t: bigint | number;
  value: number | null;
  covered: number;
  changed: boolean;
}

export type ChartState = "ok" | "none" | "off" | "waiting" | { failed: string } | { partly: string };

export interface Incarnation {
  subject: string;
  first: bigint | number | null;
  series: Record<string, MetricPoint[]>;
  cpu_from_processes: boolean;
}

export interface SubjectChart {
  producer: string;
  kind: "unit" | "container" | "pod" | "process";
  label: string;
  path?: string;
  made_again: number;
  incarnations: Incarnation[];
  state: ChartState;
}

export interface HostChart {
  producer: string;
  series: Record<string, MetricPoint[]>;
  devices: { subject: string; series: Record<string, MetricPoint[]> }[];
  state: ChartState;
  could_not_read: { scope: { metrics: { what: string } }; complete: boolean; reason: string | null }[] | null;
}

export interface MetricsAnswer {
  at: bigint;
  k: bigint;
  from: bigint;
  to: bigint;
  interval_ns: bigint | number;
  charts: SubjectChart[];
  hosts: HostChart[];
}

export interface HostMetricsAnswer {
  k: bigint;
  from: bigint;
  to: bigint;
  interval_ns?: bigint | number;
  producer: string;
  series: Record<string, MetricPoint[]>;
  devices?: { subject: string; series: Record<string, MetricPoint[]> }[];
  state: ChartState;
  could_not_read: HostChart["could_not_read"];
}

// ---- Every workload's CPU and memory at once: /v1/metrics/overview. ----

/** Contributors added in each bucket: the sum of those with a value, the least coverage among them, and how many they were. */
export interface Total {
  values: (number | null)[];
  covered: number[];
  reporting: number[];
}

export interface Contributor {
  producer: string;
  kind: "unit" | "container" | "pod" | "process";
  label: string;
  path: string | null;
  memory: "working_set" | "rss";
  cpu_from_processes: boolean;
  made_again: number;
  state: ChartState;
  /** The pod's full name, when the contributor's processes are in one. */
  pod?: string | null;
  /** Its own CPU and memory on the overview's grid, before contributors are added. */
  cpu_cores?: (number | null)[];
  memory_bytes?: (number | null)[];
}

export interface OverviewWorkload {
  workload: WorkloadKey;
  /** How many contributors the workload has: a bucket whose `reporting` is fewer is that much short. */
  of: number;
  contributors: Contributor[];
  cpu_cores: Total;
  cpu_limit_cores: Total;
  memory_bytes: Total;
}

export interface OverviewAnswer {
  at: bigint | number;
  members_at: bigint | number;
  k: bigint | number;
  from: bigint | number;
  to: bigint | number;
  step_ns: bigint | number;
  steps: (bigint | number)[];
  samples_read: number;
  workloads: OverviewWorkload[];
  says: string;
}

// ---- What differs between two times: /v1/diff/at. ----

export interface ListenerView {
  producer: string;
  id: string;
  netns: number;
  bind: SockAddr;
  addresses?: SockAddr[];
  presence: "Present" | "Maybe" | "Gone";
  holders: { process: { pid: number }; workload: WorkloadKey | null }[];
  holders_complete: boolean;
  socket_unit: string | null;
}

export interface DiffAtAnswer {
  from: bigint | number;
  to: bigint | number;
  k: bigint | number;
  lookback_s: number;
  no_data: boolean;
  hosts: { producer: string; from: Covered; to: Covered; changes: "known" | "unknown" }[];
  workloads: {
    from: number;
    to: number;
    appeared: { workload: WorkloadKey; hosts: string[] }[];
    gone: { workload: WorkloadKey; hosts: string[] }[];
    unknown: { workload: WorkloadKey; seen_at: "from" | "to"; hosts: string[] }[];
  };
  sockets: {
    opened: { socket: ListenerView }[];
    closed: { socket: ListenerView }[];
    changed_hands: { socket: ListenerView; holders_before: ListenerView["holders"]; holders_after: ListenerView["holders"] }[];
    unknown: { socket: ListenerView; seen_at: "from" | "to" }[];
  };
  /** Gained and lost for sure, by connections known open; possibly, by connections that may have been, or as one of a socket's candidates. */
  peers: {
    workload: WorkloadKey;
    gained: number;
    lost: number;
    gained_peers: { direction: "in" | "out" | "unknown"; party: Party }[];
    lost_peers: { direction: "in" | "out" | "unknown"; party: Party }[];
    possibly_gained: number;
    possibly_lost: number;
    possibly_gained_peers: { direction: "in" | "out" | "unknown"; party: Party }[];
    possibly_lost_peers: { direction: "in" | "out" | "unknown"; party: Party }[];
    changes: "known" | "unknown";
  }[];
  says: string[];
}

// ---- The applications' own telemetry: /v1/app/*. ----

export type Tie = { Tied: { workload: WorkloadKey; rule: string } } | { Untied: { why: string } };

export interface SourceSeen {
  source_id: string | number | bigint;
  service: string;
  sender: string;
  sender_id: string;
  resource: Record<string, string>;
  log_path: string | null;
  signals: ("metrics" | "logs" | "traces")[];
  first_ns: bigint | number;
  last_ns: bigint | number;
  rows: number;
}

export interface SourcesAnswer {
  k: bigint | number;
  from: bigint | number;
  to: bigint | number;
  tied_at_window_ends: boolean;
  sources: { source: SourceSeen; tie: Tie }[];
}

export interface MetricName {
  name: string;
  kind: "sum" | "gauge" | "histogram" | string;
  unit: string;
  label_keys: string[];
  streams: number;
}

export interface MetricNamesAnswer {
  k: bigint | number;
  metrics: MetricName[];
  truncated: boolean;
}

export interface AppSeriesAnswer {
  k: bigint | number;
  from: bigint | number;
  to: bigint | number;
  step_s: number;
  available_from: bigint | number;
  steps: (bigint | number)[];
  series: { labels: Record<string, string>; values: (number | null)[] }[];
  refused: { labels: Record<string, string>; why: string }[];
}

export interface LogLine {
  time_ns: bigint | number;
  observed_ns?: bigint | number;
  severity: string;
  severity_number?: number;
  event_name?: string;
  service: string;
  body: string;
  attrs: Record<string, string>;
  resource: Record<string, string>;
  trace_id: string;
  span_id: string;
  k: bigint | number;
  ordinal: number;
  source_id: string | number | bigint;
}

export interface LogsAnswer {
  k: bigint | number;
  from: bigint | number;
  to: bigint | number;
  available_from: bigint | number;
  lines: LogLine[];
  cursor: string | null;
}

export interface StatsGroup {
  by: Record<string, string>;
  values: Record<string, number | null>;
  left_out: Record<string, number>;
  buckets?: { values: Record<string, number | null>; left_out: Record<string, number> }[];
}

export interface StatsAnswer {
  k: bigint | number;
  from: bigint | number;
  to: bigint | number;
  step_s: number | null;
  available_from: bigint | number;
  steps: (bigint | number)[];
  aggs: string[];
  groups: StatsGroup[];
  truncated: boolean;
}

export interface ValuesAnswer {
  available_from: bigint | number;
  field: string;
  values: { value: string; count: number }[];
  truncated: boolean;
}

export interface TraceSummary {
  trace_id: string;
  start_ns: bigint | number;
  root_name: string | null;
  root_service: string | null;
  root_duration_ns: bigint | number | null;
  spans: number;
  errors: number;
  missing_root: boolean;
}

export interface TracesAnswer {
  available_from: bigint | number;
  order: string;
  traces: TraceSummary[];
  truncated: boolean;
  note: string;
}

export interface SpanView {
  trace_id: string;
  span_id: string;
  parent_span_id: string;
  name: string;
  kind: string;
  service: string;
  start_ns: bigint | number;
  duration_ns: bigint | number;
  status: string;
  status_message: string;
  attrs: Record<string, string>;
  events: unknown[];
}

export interface TraceAnswer {
  trace_id: string;
  available_from: bigint | number;
  missing_root: boolean;
  spans: SpanView[];
}

// ---- Projects and dashboards: `/v1/projects`, and a board's clock, `/v1/now`. ----

/** A part of a project: a workload on the map, a telemetry source, or neither. */
export interface Part {
  id: string;
  title?: string;
  workload?: { authority: string; kind: string; namespace: string; name: string };
  source?: Record<string, string>;
  from_any_sender?: boolean;
}

/** A project's document, `infrensic.project/1`. */
export interface Project {
  schema: string;
  name: string;
  title: string;
  clusters?: { name: string; producers: string[] }[];
  parts: Part[];
  landing: string;
  enrichers?: { kind: string; fields: string[] }[];
}

/** What an answer says of the project its question named: the version it used. */
export interface ProjectSaid {
  name: string;
  version: number | bigint;
  part?: string;
}

/** One project of the list. */
export interface ProjectRow {
  name: string;
  title: string;
  version: number | bigint;
  author: string;
  note: string;
  at_ns: number | bigint;
  parts: number;
  landing: string | null;
}

export interface ProjectsAnswer {
  projects: ProjectRow[];
  /** The name the next page begins after, when there is one. */
  next: string | null;
}

/** One live dashboard of a project. */
export interface DashboardRow {
  slug: string;
  title: string;
  version: number | bigint;
  author: string;
  note: string;
  at_ns: number | bigint;
  panels: number;
}

export interface DashboardsAnswer {
  project: string;
  landing: string | null;
  dashboards: DashboardRow[];
  next: string | null;
}

/** One version of a document, as a history lists it. A removal has no text. */
export interface VersionRow {
  version: number | bigint;
  author: string;
  note: string;
  at_ns: number | bigint;
  bytes: number;
  removed: boolean;
}

export interface VersionsAnswer {
  project: string;
  dashboard?: string;
  /** Newest first. */
  versions: VersionRow[];
  /** The version the next page is before, when there is one. */
  next: number | bigint | null;
}

/** A following page's clock: the V and K to ask by, and what V follows. */
export interface NowAnswer {
  k: number | bigint;
  v: number | bigint;
  /** `hosts`: the newest scan of the project's hosts. `telemetry`: the server's clock, less the time telemetry takes to arrive. */
  basis: "hosts" | "telemetry";
  settle_ns: number | bigint;
  /** When the project's hosts last scanned, when any has. */
  hosts_last_scan_ns: number | bigint | null;
  project?: ProjectSaid;
}

/** A part's state on the map at V, as `/v1/graph?project=` says it beside the graph. */
export interface PartState {
  id: string;
  is: "workload" | "source" | "none";
  /** `running`, `maybe running`, `gone` or `not covered`, for a workload. */
  state: string | null;
  why: string | null;
  /** Whether its hosts could see its connections: null when all could. */
  edges: "not seen" | "partly seen" | null;
}

export interface StorageTableStat {
  name: string;
  role: string;
  rows: number | bigint;
  bytes_on_disk: number | bigint;
  bytes_uncompressed: number | bigint;
  parts: number | bigint;
}

export interface StorageStatsAnswer {
  engine: string;
  published_k: number | bigint;
  memory_bytes: number | bigint | null;
  memory_limit_bytes: number | bigint | null;
  tables: StorageTableStat[];
  rollups_active: boolean;
}

export interface EnrichersAnswer {
  geo: { database?: string; credit?: string; rows?: Record<string, number> } | null;
  user_agent: { parser?: string; version?: string; rows?: Record<string, number> };
}
