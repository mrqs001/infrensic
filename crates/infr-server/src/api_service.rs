//! A workload's page as a generated dashboard:
//! `GET /v1/service?workload=AUTH,KIND,NS,NAME&from&to[&k][&project[&project_version]|&unclaimed=yes]`,
//! answered `{ project, k, from, to, evidence, document, problems, in_projects }`, and `projects`
//! under `unclaimed=yes`.
//!
//! - **The window** is the page's range, `from` and `to`, at most 24 hours, read at the page's
//!   K: so a held link makes the same page, byte for byte, as it made when it was held. K is the
//!   one given, never past the end of the published log, or that end.
//! - **The scope:** under `project=P`, at `project_version` or its current version, the
//!   workload must be one of P's workload parts at that version, else it is 404 in `/v1/workload`'s
//!   words; its evidence is then read of P's sources tied to it, with P's clusters. Under
//!   `unclaimed=yes`, the workload is keyed as the map of what no project claims keys it, with
//!   every project's clusters at one moment (`unclaimed::listed`), which `projects` names; one a
//!   project claims is 404 in words; its evidence is of the sources no project claims tied to it,
//!   with those clusters. With neither, of every source tied to it, as the map of everything ties
//!   them, with no cluster.
//! - **The evidence** is `generate::service::evidence`, and **the document** `generate::service::page`
//!   of it, checked as it would be kept (against P under P, else as a dashboard of no project's
//!   parts): `problems` are the check's, none when it passes. Evidence not read whole, refused or
//!   past the reading's 10 s, gives no document: its `said` says why.
//! - **Destinations:** `in_projects` gives each matching part, its project's current version and
//!   that map's workload key. It is null past 100 projects. `in_everything` gives the keys on the
//!   map without clusters. Both are null when membership could not be read from the map.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use infr_model::v2::Id128;
use infr_resolve::{Workload, WorkloadKey, WorkloadKind};
use serde_json::{Value, json};

use crate::api::{Api, Early, not_now_early, one, refuse};
use crate::projects::Project;
use crate::store::{DocKind, Registry, Scope, Store};

/// The longest range a page is read over.
const MAX_WINDOW_NS: u64 = 24 * 3_600 * 1_000_000_000;

/// The keys this route takes.
const TAKES: [&str; 7] = ["workload", "from", "to", "k", "project", "project_version", "unclaimed"];

pub(crate) fn routes<S: Store + Registry>() -> Router<Arc<Api<S>>> {
    Router::new().route("/v1/service", get(service::<S>))
}

/// The key to read on the destination map. When a pod was named by its host on
/// Everything's map, that host must contribute a member to the cluster part at V by K.
pub(crate) struct ScopedWorkload<'a> {
    pub(crate) key: &'a WorkloadKey,
    from_host: Option<(Id128, &'a Project, u64)>,
}

impl<'a> ScopedWorkload<'a> {
    pub(crate) fn new(key: &'a WorkloadKey, project: Option<(u64, &'a Project)>) -> Result<Self, Early> {
        let Some((version, project)) = project else { return Ok(Self { key, from_host: None }) };
        if let (WorkloadKind::K8s, Ok(Scope::Host(host))) = (key.kind, Scope::parse(&key.authority)) {
            // The roster identifies a candidate part. Only its members can confirm the host.
            if let Some((_, destination)) = project.parts_of(key, &[host].into()).into_iter().next() {
                return Ok(Self { key: destination, from_host: (key != destination).then_some((host, project, version)) });
            }
        } else if project.workload_part(key).is_some() {
            return Ok(Self { key, from_host: None });
        }
        Err(not_a_part(key, project, version))
    }

    pub(crate) fn needs_member_host(&self) -> bool {
        self.from_host.is_some()
    }

    pub(crate) fn member_hosts(&self, found: Option<&Workload>) -> Result<BTreeSet<Id128>, Early> {
        let hosts = crate::projects::member_hosts(found);
        if let Some((host, project, version)) = self.from_host
            && !hosts.contains(&host)
        {
            return Err(not_a_part(self.key, project, version));
        }
        Ok(hosts)
    }
}

fn not_a_part(key: &WorkloadKey, project: &Project, version: u64) -> Early {
    crate::api::early(refuse(StatusCode::NOT_FOUND, &format!("{} is not a part of project {} at version {version}: open it in Everything", key.name, project.name)))
}

fn bad(why: &str) -> Response {
    refuse(StatusCode::BAD_REQUEST, why)
}

async fn service<S: Store + Registry>(State(api): State<Arc<Api<S>>>, headers: HeaderMap, RawQuery(raw): RawQuery) -> Response {
    crate::api::check!(api, headers);
    let q = crate::api::pairs(&raw);
    let asked = match read(&q) {
        Ok(a) => a,
        Err(r) => return r,
    };
    // The project at the version asked, through the resolver every scoped route reads it by.
    let project = match &asked.project {
        Some(name) => match crate::api_projects::project_at(&api, name, asked.version).await {
            Ok(found) => Some(found),
            Err(r) => return *r,
        },
        None => None,
    };
    let k = match crate::api::k_for(&api, asked.k).await {
        Ok(k) => k,
        Err(r) => return *r,
    };
    if !asked.unclaimed {
        return page(&api, &asked, k, project.as_ref(), None).await;
    }
    for _ in 0..crate::unclaimed::MADE_AGAIN {
        let listed = match crate::unclaimed::listed(&api, None).await {
            Ok(l) => l,
            Err(r) => return *r,
        };
        let answer = page(&api, &asked, k, None, Some(&listed)).await;
        match crate::unclaimed::moment(&api).await {
            Ok(now) if now == listed.moment => return answer,
            Ok(_) => continue,
            Err(r) => return *r,
        }
    }
    refuse(StatusCode::SERVICE_UNAVAILABLE, &crate::unclaimed::moved_words())
}

async fn page<S: Store + Registry>(api: &Api<S>, asked: &Asked, k: u64, project: Option<&(u64, crate::projects::Project)>, listed: Option<&crate::unclaimed::Listed>) -> Response {
    let workload = match ScopedWorkload::new(&asked.workload, project.map(|(v, p)| (*v, p))) {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let scope = crate::generate::service::Scope { project: project.map(|(v, p)| (p.name.as_str(), *v, p)), unclaimed: listed };
    let (evidence, hosts) = match crate::generate::service::evidence(api, &workload, &scope, asked.from, asked.to, k).await {
        Ok(found) => found,
        Err(r) => return *r,
    };
    let (document, problems) = if evidence.complete {
        let doc = crate::generate::service::page(&evidence, workload.key);
        let text = serde_json::to_string_pretty(&doc).expect("a document is JSON") + "\n";
        let problems = api.schemas.check_dashboard(&text, project.map(|(_, p)| p)).err().unwrap_or_default();
        (doc, problems)
    } else {
        (Value::Null, Vec::new())
    };
    let in_everything = hosts.as_ref().map(|hosts| crate::projects::keyed_again(workload.key, hosts, &[]));
    let in_projects = match &hosts {
        None => None,
        // The workload passed the claims of every project in this moment.
        Some(_) if listed.is_some() => Some(Vec::new()),
        Some(hosts) => match in_projects(api, workload.key, hosts).await {
            Ok(found) => found,
            Err(r) => return *r,
        },
    };
    let said = project.map(|(v, p)| json!({ "name": p.name, "version": v }));
    let out = json!({ "project": said, "k": k, "from": asked.from, "to": asked.to, "evidence": evidence, "document": document, "problems": problems, "in_projects": in_projects, "in_everything": in_everything });
    Json(crate::unclaimed::with_moment(out, listed.map(|l| &l.moment))).into_response()
}

/// What a page is asked for.
struct Asked {
    workload: WorkloadKey,
    from: u64,
    to: u64,
    k: Option<u64>,
    project: Option<String>,
    version: Option<u64>,
    unclaimed: bool,
}

/// The question, or the answer that refuses it, before anything is read.
fn read(q: &[(String, String)]) -> Result<Asked, Response> {
    let number = |key: &str| crate::api_projects::number_of(q, key);
    let (from, to, k, version) = (number("from")?, number("to")?, number("k")?, number("project_version")?);
    let project = one(q, "project").map(str::to_string);
    let workload = one(q, "workload");
    if let Some(key) = q.iter().map(|(k, _)| k.as_str()).find(|k| !TAKES.contains(k)) {
        return Err(bad(&format!("this route takes workload, from, to, k, project, project_version and unclaimed, not {key}")));
    }
    let unclaimed = match one(q, "unclaimed") {
        None | Some("no") => false,
        Some("yes") => true,
        Some(other) => return Err(bad(&format!("unclaimed is yes or no, not {other}"))),
    };
    if unclaimed && project.is_some() {
        return Err(bad(crate::questions::UNCLAIMED_ALONE));
    }
    let Some(text) = workload else { return Err(bad("a workload's page names it: workload=AUTHORITY,KIND,NAMESPACE,NAME, as the map names it")) };
    let Some(workload) = crate::questions::workload_of(text) else { return Err(bad("workload is AUTHORITY,KIND,NAMESPACE,NAME, as the map names it")) };
    let (Some(from), Some(to)) = (from, to) else { return Err(bad("a workload's page is read over the page's range: give from and to, in nanoseconds since 1970")) };
    if to < from {
        return Err(bad("to is not before from: give a window, in nanoseconds since 1970"));
    }
    if to - from < 1_000_000_000 {
        return Err(bad("the window is at least a second long"));
    }
    if to - from > MAX_WINDOW_NS {
        return Err(bad("a workload's page is read over at most 24 hours: give a shorter range"));
    }
    if project.is_none() && version.is_some() {
        return Err(bad("project_version is of a project: give project too"));
    }
    Ok(Asked { workload, from, to, k, project, version, unclaimed })
}

/// Each current project part which holds this workload's members at V, or None past the bound.
async fn in_projects<S: Store + Registry>(api: &Api<S>, key: &WorkloadKey, hosts: &std::collections::BTreeSet<Id128>) -> Result<Option<Vec<Value>>, Early> {
    let most = crate::unclaimed::MAX_PROJECTS;
    let listed = api.store.doc_list(&api.tenant, DocKind::Project, None, None, most + 1).await.map_err(not_now_early)?;
    if listed.len() > most {
        return Ok(None);
    }
    let mut out = Vec::new();
    for (doc, meta, _) in listed {
        let (version, project) = match crate::api_projects::project_at(api, &doc.project, Some(meta.version)).await {
            Ok(found) => found,
            // Removed since it was listed: it holds nothing now.
            Err(e) if e.status() == StatusCode::NOT_FOUND => continue,
            Err(e) => return Err(e),
        };
        for (part, destination) in project.parts_of(key, hosts) {
            out.push(json!({ "name": project.name, "version": version, "part": part.id, "workload": destination }));
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn ask(uri: &str) -> (u16, serde_json::Value) {
        let app = crate::api::router(std::sync::Arc::new(crate::store_memory::MemoryStore::default()), "t-service".into(), "t".into());
        let r = app.oneshot(axum::http::Request::get(uri).header("authorization", "Bearer t").body(axum::body::Body::empty()).unwrap()).await.unwrap();
        let status = r.status().as_u16();
        (status, serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap())
    }

    #[tokio::test]
    async fn a_question_is_read_whole_before_anything_is() {
        let w = "workload=host:00000000000000000000000000000001,Unit,-,web.service";
        for (uri, words) in [
            (format!("/v1/service?{w}&from=0&to=1000000000&cluster=lab"), "this route takes workload, from, to, k, project, project_version and unclaimed, not cluster"),
            (format!("/v1/service?{w}&from=0&to=1000000000&unclaimed=maybe"), "unclaimed is yes or no, not maybe"),
            (format!("/v1/service?{w}&from=0&to=1000000000&unclaimed=yes&project=p"), crate::questions::UNCLAIMED_ALONE),
            ("/v1/service?from=0&to=1000000000".into(), "a workload's page names it: workload=AUTHORITY,KIND,NAMESPACE,NAME, as the map names it"),
            ("/v1/service?workload=web&from=0&to=1000000000".into(), "workload is AUTHORITY,KIND,NAMESPACE,NAME, as the map names it"),
            (format!("/v1/service?{w}"), "a workload's page is read over the page's range: give from and to, in nanoseconds since 1970"),
            (format!("/v1/service?{w}&from=0&to=90000000000000"), "a workload's page is read over at most 24 hours: give a shorter range"),
            (format!("/v1/service?{w}&from=0&to=1000000000&project_version=2"), "project_version is of a project: give project too"),
        ] {
            let (status, said) = ask(&uri).await;
            assert_eq!((status, said["error"].as_str().unwrap_or_default()), (400, words), "{uri}");
        }
        let (status, said) = ask(&format!("/v1/service?{w}&from=0&to=1000000000&project=nowhere")).await;
        assert_eq!((status, said["error"].as_str().unwrap_or_default()), (404, "no project named nowhere"));
    }
}
