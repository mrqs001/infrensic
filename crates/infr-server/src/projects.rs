//! A project, as its document says it once the document is checked: `schema/project/1/`.
//!
//! A project has a name and parts. A part is a workload on the map, a telemetry source by its
//! resource attributes, or a part with no counterpart. Its clusters are each cluster its
//! workloads name, with the producers that are its nodes, versioned with the project. Its
//! enrichers say which fields each enricher reads.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::v2::Id128;
use infr_resolve::tie::Tie;
use infr_resolve::{Association, WorkloadKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::{Scope, SenderRow, SourceSeen, SourcesRead};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Project {
    pub name: String,
    pub title: String,
    pub clusters: Vec<Cluster>,
    pub parts: Vec<Part>,
    pub landing: String,
    pub enrichers: Vec<EnricherSetting>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cluster {
    pub name: String,
    pub producers: Vec<Id128>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Part {
    pub id: String,
    pub title: Option<String>,
    pub is: Counterpart,
    /// A source part's matching sources of any sender, not only the project's own.
    pub from_any_sender: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Counterpart {
    Workload(WorkloadKey),
    /// Every one of these resource attributes, as a source has them.
    Source(BTreeMap<String, String>),
    /// A name with queries behind it, such as a pipeline's stage.
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum EnricherKind {
    #[serde(rename = "geo")]
    Geo,
    #[serde(rename = "user-agent")]
    UserAgent,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EnricherSetting {
    pub kind: EnricherKind,
    /// The fields read, the first a row has first: `attr.KEY` or `resource.KEY`.
    pub fields: Vec<String>,
}

impl Project {
    /// The project a checked document says. Only a document its schema took is read here.
    pub fn of(doc: &Value) -> Result<Project, String> {
        let text = |v: &Value, key: &str| v[key].as_str().map(str::to_string).ok_or_else(|| format!("{key} is not text"));
        let clusters = doc["clusters"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|c| {
                let producers = c["producers"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|p| p.as_str().and_then(|p| u128::from_str_radix(p, 16).ok()).map(Id128).ok_or("a producer is 32 hexadecimal digits")).collect::<Result<Vec<_>, _>>()?;
                Ok(Cluster { name: text(c, "name")?, producers })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let parts = doc["parts"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|p| {
                let is = if let Some(w) = p.get("workload") {
                    Counterpart::Workload(serde_json::from_value(w.clone()).map_err(|e| format!("a workload: {e}"))?)
                } else if let Some(s) = p.get("source").and_then(Value::as_object) {
                    Counterpart::Source(s.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect())
                } else {
                    Counterpart::None
                };
                Ok(Part { id: text(p, "id")?, title: p["title"].as_str().map(str::to_string), is, from_any_sender: p["from_any_sender"].as_bool().unwrap_or(false) })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let enrichers = doc["enrichers"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .map(|e| {
                let kind = serde_json::from_value(e["kind"].clone()).map_err(|e| format!("an enricher's kind: {e}"))?;
                Ok(EnricherSetting { kind, fields: e["fields"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_string).collect() })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Project { name: text(doc, "name")?, title: text(doc, "title")?, clusters, parts, landing: text(doc, "landing")?, enrichers })
    }

    pub fn part(&self, id: &str) -> Option<&Part> {
        self.parts.iter().find(|p| p.id == id)
    }

    pub(crate) fn workload_part(&self, key: &WorkloadKey) -> Option<&Part> {
        self.parts.iter().find(|p| matches!(&p.is, Counterpart::Workload(w) if w == key))
    }

    /// Each part that holds members of this workload on the project's own map at V.
    pub(crate) fn parts_of(&self, key: &WorkloadKey, hosts: &BTreeSet<Id128>) -> Vec<(&Part, &WorkloadKey)> {
        let keys = keyed_again(key, hosts, &self.clusters);
        self.parts.iter().filter_map(|part| match &part.is {
            Counterpart::Workload(key) if keys.contains(key) => Some((part, key)),
            _ => None,
        }).collect()
    }

    /// Its clusters, as the map and the ties are made with them.
    pub fn associations(&self) -> Vec<Association> {
        self.clusters.iter().map(|c| Association { k: 0, cluster: c.name.clone(), producers: c.producers.clone() }).collect()
    }

    /// About how many bytes it holds: what a copy kept with a placement costs.
    pub fn bytes(&self) -> usize {
        let part = |p: &Part| {
            let is = match &p.is {
                Counterpart::Workload(w) => 96 + w.authority.len() + w.namespace.len() + w.name.len(),
                Counterpart::Source(attrs) => attrs.iter().map(|(k, v)| 48 + k.len() + v.len()).sum(),
                Counterpart::None => 0,
            };
            96 + p.id.len() + p.title.as_ref().map_or(0, String::len) + is
        };
        let cluster = |c: &Cluster| 48 + c.name.len() + 16 * c.producers.len();
        let enricher = |e: &EnricherSetting| 48 + e.fields.iter().map(|f| 24 + f.len()).sum::<usize>();
        std::mem::size_of::<Project>() + self.name.len() + self.title.len() + self.landing.len() + self.parts.iter().map(part).sum::<usize>() + self.clusters.iter().map(cluster).sum::<usize>() + self.enrichers.iter().map(enricher).sum::<usize>()
    }
}

// ---- One workload, as two maps key it. ----

/// Producers of the workload's actual members at V by K, including possible members.
pub(crate) fn member_hosts(workload: Option<&infr_resolve::Workload>) -> BTreeSet<Id128> {
    workload.into_iter().flat_map(|w| w.members.iter().map(|m| m.producer)).collect()
}

/// The destination map's keys. Only pods change authority between maps, and only a producer
/// that contributed a member can give a pod a destination key.
pub(crate) fn keyed_again(key: &WorkloadKey, hosts: &BTreeSet<Id128>, to: &[Cluster]) -> BTreeSet<WorkloadKey> {
    if key.kind != infr_resolve::WorkloadKind::K8s {
        return [key.clone()].into();
    }
    hosts.iter().map(|h| {
        let cluster = to.iter().find(|a| a.producers.contains(h));
        let authority = cluster.map_or_else(|| Scope::Host(*h).to_string(), |c| format!("cluster:{}", c.name));
        WorkloadKey { authority, ..key.clone() }
    }).collect()
}

// ---- Which sources are a project's, and in which part. ----

/// At most this many sources a project's placement holds, and this many rows it examines to
/// find them: past either, the question is refused before anything is used.
pub const MAX_SOURCES: usize = 10_000;
pub const MAX_ROWS_EXAMINED: u64 = 50_000_000;

/// Where a source is placed: the part that claims it, whether it is in the project, and why.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Placed {
    pub part: Option<String>,
    pub in_project: bool,
    pub why: String,
}

/// What a project's sources are, by its document and its senders:
/// - the first part, in the document's order, that claims a source holds it;
/// - a workload part claims the sources tied to its workload;
/// - a source part claims the matching sources of the project's own senders, and of any
///   sender when it says `from_any_sender`;
/// - a source of one of the project's tokens that no part claims is in the project with no
///   part, and every other source is outside.
pub struct Membership {
    project: Project,
    /// The project's own senders: its tokens, live or not.
    own: BTreeSet<Id128>,
    /// Other senders whose scope reaches one of its workload parts.
    reaching: BTreeSet<Id128>,
}

impl Membership {
    /// The scopes whose senders may be tied to one of the project's workload parts: each part's
    /// authority, and each host in the roster of the cluster a part names.
    pub fn scopes(project: &Project) -> Vec<String> {
        let mut out = BTreeSet::new();
        for part in &project.parts {
            let Counterpart::Workload(w) = &part.is else { continue };
            out.insert(w.authority.clone());
            if let Some(name) = w.authority.strip_prefix("cluster:") {
                out.extend(project.clusters.iter().filter(|c| c.name == name).flat_map(|c| c.producers.iter().map(|p| Scope::Host(*p).to_string())));
            }
        }
        out.into_iter().collect()
    }

    /// The project's membership, from its senders and those whose scope reaches one of its
    /// workload parts: `Registry::ingest_senders_for` of `scopes`. Any other row given is left
    /// out.
    pub fn new(project: &Project, senders: &[SenderRow]) -> Membership {
        let scopes = Membership::scopes(project);
        let own = senders.iter().filter(|r| r.sender.project.as_deref() == Some(project.name.as_str())).map(|r| r.sender.id).collect();
        let reaching = senders.iter().filter(|r| Scope::parse(&r.sender.scope).is_ok_and(|s| s != Scope::None && scopes.contains(&s.to_string()))).map(|r| r.sender.id).collect();
        Membership { project: project.clone(), own, reaching }
    }

    /// The read that finds every source the project can hold in a window: its senders' and the
    /// reaching senders', and the sources its `from_any_sender` parts match, within the bounds.
    pub fn read(&self, from_ns: u64, to_ns: u64, k: u64) -> SourcesRead {
        let resources = self.project.parts.iter().filter(|p| p.from_any_sender).filter_map(|p| if let Counterpart::Source(attrs) = &p.is { Some(attrs.clone()) } else { None }).collect();
        SourcesRead { from_ns, to_ns, k, senders: self.own.union(&self.reaching).copied().collect(), resources, max_sources: MAX_SOURCES, max_rows: MAX_ROWS_EXAMINED }
    }

    /// About how many bytes it holds: its copy of the project, and its senders' IDs.
    pub fn bytes(&self) -> usize {
        self.project.bytes() + 48 * (self.own.len() + self.reaching.len())
    }

    /// Whether placing a source needs its tie: when the project has a workload part.
    pub fn needs_ties(&self) -> bool {
        self.project.parts.iter().any(|p| matches!(p.is, Counterpart::Workload(_)))
    }

    /// The project's clusters, as the map and the ties are made with them.
    pub fn associations(&self) -> Vec<Association> {
        self.project.associations()
    }

    /// The hosts the project's workloads are on: its clusters' rosters, and the hosts its
    /// host-named parts name.
    pub fn hosts(&self) -> BTreeSet<Id128> {
        let mut out: BTreeSet<Id128> = self.project.clusters.iter().flat_map(|c| c.producers.iter().copied()).collect();
        for part in &self.project.parts {
            if let Counterpart::Workload(w) = &part.is
                && let Ok(Scope::Host(id)) = Scope::parse(&w.authority)
            {
                out.insert(id);
            }
        }
        out
    }

    /// The project's workload parts: what of the map is its own. A workload is the project's
    /// when it is one of these, at the version the membership was made from.
    pub fn part_keys(&self) -> BTreeSet<&WorkloadKey> {
        workload_parts(&self.project)
    }

    /// Whether this workload is one of the project's workload parts.
    pub fn holds(&self, key: &WorkloadKey) -> bool {
        self.project.workload_part(key).is_some()
    }

    /// Where a source is placed, by its tie when the project needs one.
    pub fn place(&self, source: &SourceSeen, tie: Option<&Tie>) -> Placed {
        let own = self.own.contains(&source.sender_id);
        let claimed = |part: &Part, why: String| Placed { part: Some(part.id.clone()), in_project: true, why };
        for part in &self.project.parts {
            match &part.is {
                Counterpart::Workload(w) => {
                    if let Some(Tie::Tied { workload, rule }) = tie
                        && workload == w
                    {
                        return claimed(part, format!("tied to {}/{} of {} by {rule}: part {}'s workload", w.namespace, w.name, w.authority, part.id));
                    }
                }
                Counterpart::Source(attrs) if (own || part.from_any_sender) && attrs.iter().all(|(k, v)| source.resource.get(k) == Some(v)) => {
                    let has = attrs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                    return claimed(part, if own { format!("sent with the project's token {}, and its resource has {has}, as part {} asks", source.sender, part.id) } else { format!("sent by {}, and its resource has {has}, which part {} takes from any sender", source.sender, part.id) });
                }
                _ => {}
            }
        }
        if own {
            Placed { part: None, in_project: true, why: format!("sent with the project's token {}, and no part claims it", source.sender) }
        } else {
            Placed { part: None, in_project: false, why: format!("sent by {}, not one of the project's tokens, and no part claims it", source.sender) }
        }
    }
}

// ---- A project's parts on the map. ----

/// A part as the map shows it at V. A workload part has a state that says how sure it is, and
/// says when its hosts could not see all of its connections.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PartState {
    pub id: String,
    /// What the part is: `workload`, `source`, or `none`, for a part with no counterpart.
    pub is: &'static str,
    /// `running`, `maybe running`, `gone` or `not covered`: a workload part's alone.
    pub state: Option<&'static str>,
    pub why: Option<String>,
    /// `not seen` or `partly seen` when some of its hosts cannot see connections.
    pub edges: Option<&'static str>,
}

/// A workload at the other end of a part's edge, and whether it had a member present at V.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outside {
    pub workload: WorkloadKey,
    pub present: bool,
    pub in_everything: BTreeSet<WorkloadKey>,
}

impl Outside {
    pub(crate) fn on_map(key: &WorkloadKey, graph: &infr_resolve::Graph) -> Self {
        let workload = graph.workloads.iter().find(|w| w.key == *key);
        let present = workload.is_some_and(|w| w.members.iter().any(|m| m.presence == infr_resolve::Presence::Present));
        Self { workload: key.clone(), present, in_everything: keyed_again(key, &member_hosts(workload), &[]) }
    }
}

/// The hosts a workload part's authority names: its host, or its cluster's roster.
fn roster(project: &Project, key: &WorkloadKey) -> Vec<Id128> {
    match Scope::parse(&key.authority) {
        Ok(Scope::Host(id)) => vec![id],
        Ok(Scope::Cluster(name)) => project.clusters.iter().find(|c| c.name == name).map(|c| c.producers.clone()).unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Why a host of the roster could not have shown the workload at V, if it could not: it was
/// not covered, or, for a workload in containers, it could not see them.
fn unseen(roster: &[Id128], key: &WorkloadKey, graph: &infr_resolve::Graph) -> Option<String> {
    use infr_model::v2::CapState;
    use infr_resolve::{Covered, WorkloadKind};
    let in_containers = matches!(key.kind, WorkloadKind::K8s | WorkloadKind::Compose | WorkloadKind::Container);
    for host in roster {
        let Some(view) = graph.producers.iter().find(|p| p.producer == *host) else { return Some(format!("host {host} is in its roster, and none of its records reach V")) };
        if let Covered::Uncertain(why) | Covered::No(why) = &view.coverage {
            return Some(format!("host {host} was not covered at V: {why}"));
        }
        if in_containers && let Some(cap) = view.capabilities.iter().find(|c| c.name == "containers" && c.state != CapState::Ok) {
            return Some(match cap.state {
                CapState::ExpectedMissing => format!("host {host} has containers it could not describe"),
                _ => format!("host {host} could not see its containers{}", cap.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default()),
            });
        }
    }
    None
}

/// Whether a host's agent saw its connections at V.
fn sees_connections(graph: &infr_resolve::Graph, host: Id128) -> bool {
    graph.producers.iter().find(|p| p.producer == host).is_some_and(|p| p.capabilities.iter().any(|c| c.name == "connections" && c.state == infr_model::v2::CapState::Ok))
}

/// Each part's state on the map at V:
/// - `running`, with a member present;
/// - `maybe running`, with only members that may have been;
/// - `gone`, with no member, while its roster is not empty and every host it names was covered
///   at V and could see that kind of workload: containers, when the agent said it could not;
/// - `not covered`, otherwise, with why.
pub fn part_states(project: &Project, graph: &infr_resolve::Graph) -> Vec<PartState> {
    use infr_resolve::Presence;
    project
        .parts
        .iter()
        .map(|part| {
            let key = match &part.is {
                Counterpart::Workload(key) => key,
                Counterpart::Source(_) => return PartState { id: part.id.clone(), is: "source", state: None, why: None, edges: None },
                Counterpart::None => return PartState { id: part.id.clone(), is: "none", state: None, why: None, edges: None },
            };
            let members: Vec<&infr_resolve::Member> = graph.workloads.iter().filter(|w| w.key == *key).flat_map(|w| &w.members).collect();
            let roster = roster(project, key);
            let (state, why) = if members.iter().any(|m| m.presence == Presence::Present) {
                ("running", None)
            } else if !members.is_empty() {
                ("maybe running", Some(format!("none of its {} members was seen both before and after V: each may have begun or ended around it", members.len())))
            } else if roster.is_empty() {
                ("not covered", Some(format!("its authority {} names no host", key.authority)))
            } else {
                match unseen(&roster, key, graph) {
                    Some(why) => ("not covered", Some(why)),
                    None => ("gone", Some(format!("no member at V, and each host it may run on was covered then: {}", roster.iter().map(Id128::to_string).collect::<Vec<_>>().join(", ")))),
                }
            };
            // Its hosts: those of its members, or its roster's when it has none.
            let hosts: BTreeSet<Id128> = if members.is_empty() { roster.iter().copied().collect() } else { members.iter().map(|m| m.producer).collect() };
            let seeing = hosts.iter().filter(|h| sees_connections(graph, **h)).count();
            let edges = match seeing {
                n if n == hosts.len() => None,
                0 => Some("not seen"),
                _ => Some("partly seen"),
            };
            PartState { id: part.id.clone(), is: "workload", state: Some(state), why, edges }
        })
        .collect()
}

/// The workloads a party names: itself, or each holder or candidate.
fn named_in(party: &infr_resolve::Party) -> &[WorkloadKey] {
    use infr_resolve::Party;
    match party {
        Party::Workload(k) => std::slice::from_ref(k),
        Party::Candidates(keys) | Party::Holders(keys) => keys,
        _ => &[],
    }
}

/// A project's workload parts, by their workloads: `Membership::part_keys`, and what the map's
/// share of a project is cut by.
fn workload_parts(project: &Project) -> BTreeSet<&WorkloadKey> {
    project.parts.iter().filter_map(|p| if let Counterpart::Workload(k) = &p.is { Some(k) } else { None }).collect()
}

/// Flags in a slice of the map belong to a selected host or, for a process flag,
/// to a member of a selected workload on that host.
pub(crate) fn scoped_graph(graph: &infr_resolve::Graph, workloads: Vec<infr_resolve::Workload>, edges: Vec<infr_resolve::Edge>, hosts: &BTreeSet<Id128>) -> infr_resolve::Graph {
    use infr_resolve::Flag;
    let processes: BTreeSet<_> = workloads.iter().flat_map(|w| w.members.iter().map(|m| (m.producer, m.process.pid))).collect();
    let flags = graph.flags.iter().filter(|flag| match flag {
        Flag::Conflict { producer, .. } | Flag::OverlappingEpochs { producer } | Flag::ClockStep { producer, .. } => hosts.contains(producer),
        Flag::ImpossibleStart { producer, pid } => processes.contains(&(*producer, *pid)),
    }).cloned().collect();
    let producers = graph.producers.iter().filter(|p| hosts.contains(&p.producer)).cloned().collect();
    infr_resolve::Graph { resolver: graph.resolver, rules: graph.rules.clone(), workloads, edges, producers, flags }
}

/// The project's share of the map: its part workloads, every edge with an end among them as the
/// resolver gives it, the hosts its parts are on, and the workloads at those edges' other ends.
pub fn of_project(project: &Project, graph: &infr_resolve::Graph) -> (infr_resolve::Graph, Vec<Outside>) {
    let keys = workload_parts(project);
    let edges: Vec<infr_resolve::Edge> = graph.edges.iter().filter(|e| named_in(&e.client).iter().chain(named_in(&e.server)).any(|k| keys.contains(k))).cloned().collect();
    let others: BTreeSet<&WorkloadKey> = edges.iter().flat_map(|e| named_in(&e.client).iter().chain(named_in(&e.server))).filter(|k| !keys.contains(k)).collect();
    let outside = others.into_iter().map(|k| Outside::on_map(k, graph)).collect();
    let workloads: Vec<infr_resolve::Workload> = graph.workloads.iter().filter(|w| keys.contains(&w.key)).cloned().collect();
    let mut hosts: BTreeSet<Id128> = keys.iter().flat_map(|k| roster(project, k)).collect();
    hosts.extend(workloads.iter().flat_map(|w| w.members.iter().map(|m| m.producer)));
    (scoped_graph(graph, workloads, edges, &hosts), outside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use infr_resolve::WorkloadKind;

    fn pod(authority: &str) -> WorkloadKey {
        WorkloadKey { authority: authority.into(), kind: WorkloadKind::K8s, namespace: "shop".into(), name: "api".into() }
    }

    fn cluster(name: &str, hosts: &[u128]) -> Cluster {
        Cluster { name: name.into(), producers: hosts.iter().map(|h| Id128(*h)).collect() }
    }

    #[test]
    fn a_pod_is_keyed_again_by_the_clusters_of_the_other_map() {
        let (h1, h2) = (Scope::Host(Id128(1)).to_string(), Scope::Host(Id128(2)).to_string());
        let c = [cluster("c", &[1, 2])];
        let both = [Id128(1), Id128(2)].into();
        assert_eq!(keyed_again(&pod(&h1), &[Id128(1)].into(), &c), [pod("cluster:c")].into());
        assert_eq!(keyed_again(&pod("cluster:c"), &both, &[]), [pod(&h1), pod(&h2)].into());
        assert_eq!(keyed_again(&pod("cluster:c"), &[Id128(2)].into(), &[]), [pod(&h2)].into());
        assert!(keyed_again(&pod("cluster:c"), &BTreeSet::new(), &[]).is_empty());
        let unit = WorkloadKey { kind: WorkloadKind::Unit, ..pod(&h1) };
        assert_eq!(keyed_again(&unit, &both, &c), [unit.clone()].into());
    }
}
