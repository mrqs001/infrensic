//! What each panel type reads: `x-reads` in each panel type's schema, the same
//! kinds the page's `reads` names in `ui/src/paneltypes/NAME.tsx`, and the check's refusal of a
//! query of a kind its panel does not read, at `/panels/N/queries/M/kind`. `"any"` is a type that
//! reads every kind, as html does: a new query kind is then read by it with no edit.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use infr_server::projects::Project;
use infr_server::schema::{Problem, Schemas};
use serde_json::{Value, json};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    let path = root().join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json_of(path: &str) -> Value {
    serde_json::from_str(&read(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The names of a directory's `*.schema.json` files, sorted.
fn names(dir: &str) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(root().join(dir)).unwrap().filter_map(|e| e.unwrap().file_name().to_str()?.strip_suffix(".schema.json").map(str::to_string)).collect();
    n.sort();
    n
}

/// What a page file says its type reads: the kinds of its `reads: [...]` line, sorted, or None
/// when it reads every kind the page knows (`Object.keys(SCHEMAS[...].queries)`).
fn page_reads(tsx: &str, name: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = tsx.lines().filter(|l| l.trim_start().starts_with("reads:")).collect();
    assert_eq!(lines.len(), 1, "ui/src/paneltypes/{name}.tsx has one reads line: {lines:?}");
    let line = lines[0];
    if line.contains("Object.keys(") {
        assert!(line.contains(".queries)"), "{name}: its reads is every query kind's: {line}");
        return None;
    }
    let mut kinds: Vec<String> = line.split('"').skip(1).step_by(2).map(str::to_string).collect();
    kinds.sort();
    Some(kinds)
}

/// The published `x-reads` of a type, as the page's: sorted kinds, or None for `"any"`.
fn published_reads(schema: &Value, name: &str) -> Option<Vec<String>> {
    match &schema["x-reads"] {
        Value::String(s) if s == "any" => None,
        Value::Array(kinds) => {
            let mut kinds: Vec<String> = kinds.iter().map(|k| k.as_str().unwrap_or_else(|| panic!("{name}: a kind is a string")).to_string()).collect();
            kinds.sort();
            Some(kinds)
        }
        other => panic!("{name}: x-reads is a list of kinds or \"any\", not {other}"),
    }
}

#[test]
fn each_types_x_reads_is_what_the_page_reads() {
    let types = names("schema/dashboard/1/panels");
    let mut pages: Vec<String> = std::fs::read_dir(root().join("ui/src/paneltypes")).unwrap().filter_map(|e| e.unwrap().file_name().to_str()?.strip_suffix(".tsx").map(str::to_string)).collect();
    pages.sort();
    assert_eq!(types, pages, "each panel type is a page file and each page file a panel type");
    assert_eq!(types.len(), 12);
    let kinds = names("schema/dashboard/1/queries");
    for name in &types {
        let schema = json_of(&format!("schema/dashboard/1/panels/{name}.schema.json"));
        let published = published_reads(&schema, name);
        let page = page_reads(&read(&format!("ui/src/paneltypes/{name}.tsx")), name);
        assert_eq!(published, page, "{name}: schema/dashboard/1/panels/{name}.schema.json's x-reads is not the reads of ui/src/paneltypes/{name}.tsx");
        for kind in published.iter().flatten() {
            assert!(kinds.contains(kind), "{name} reads {kind}, which is no query kind");
        }
    }
    // The server serves them as published.
    let served = Schemas::embedded().panels(None).unwrap();
    for name in &types {
        assert_eq!(served[name]["x-reads"], json_of(&format!("schema/dashboard/1/panels/{name}.schema.json"))["x-reads"], "{name}");
    }
}

#[test]
fn any_is_every_query_kind_and_html_alone_reads_any() {
    let schemas = Schemas::embedded();
    let reads = schemas.panel_reads(None).unwrap();
    let kinds: BTreeSet<String> = names("schema/dashboard/1/queries").into_iter().collect();
    assert_eq!(reads["html"].iter().cloned().collect::<BTreeSet<_>>(), kinds);
    let any: Vec<&String> = schemas.panels(None).unwrap().iter().filter(|(_, s)| s["x-reads"] == "any").map(|(n, _)| n).collect();
    assert_eq!(any, ["html"]);
    // A kind added to the schemas is read by html with no edit, and by no type that lists its kinds.
    let dir = tempfile::tempdir().unwrap();
    copy(&root().join("schema/dashboard"), &dir.path().join("dashboard"));
    copy(&root().join("schema/project"), &dir.path().join("project"));
    let mut sources = json_of("schema/dashboard/1/queries/sources.schema.json");
    sources["$id"] = json!("https://infrensic.invalid/schema/dashboard/1/queries/new-kind.schema.json");
    std::fs::write(dir.path().join("dashboard/1/queries/new-kind.schema.json"), sources.to_string()).unwrap();
    let grown = Schemas::from_dir(dir.path()).unwrap_or_else(|e| panic!("the grown set loads: {e}"));
    let reads = grown.panel_reads(None).unwrap();
    assert!(reads["html"].contains(&"new-kind".to_string()), "{:?}", reads["html"]);
    assert!(reads.iter().filter(|(t, _)| *t != "html").all(|(_, k)| !k.contains(&"new-kind".to_string())));
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() { copy(&path, &target) } else { std::fs::copy(&path, &target).map(|_| ()).unwrap() }
    }
}

/// The published schemas with one panel type's file changed, loaded.
fn loaded_with(name: &str, change: impl Fn(&mut Value)) -> Result<Schemas, String> {
    let dir = tempfile::tempdir().unwrap();
    copy(&root().join("schema/dashboard"), &dir.path().join("dashboard"));
    copy(&root().join("schema/project"), &dir.path().join("project"));
    let path = dir.path().join(format!("dashboard/1/panels/{name}.schema.json"));
    let mut schema: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    change(&mut schema);
    std::fs::write(&path, schema.to_string()).unwrap();
    Schemas::from_dir(dir.path())
}

#[test]
fn a_panel_type_that_does_not_say_what_it_reads_is_not_loaded() {
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: [(&str, Change, &str); 5] = [
        ("bars", Box::new(|s: &mut Value| drop(s.as_object_mut().unwrap().remove("x-reads"))), "dashboard/1/panels/bars.schema.json has no x-reads"),
        ("bars", Box::new(|s: &mut Value| s["x-reads"] = json!(["app-series", "promql"])), "promql, which is no query kind"),
        ("bars", Box::new(|s: &mut Value| s["x-reads"] = json!([])), "no x-reads"),
        ("bars", Box::new(|s: &mut Value| s["x-reads"] = json!(["log-stats", "log-stats"])), "log-stats twice"),
        ("html", Box::new(|s: &mut Value| s["x-reads"] = json!("all")), "\"any\""),
    ];
    for (name, change, words) in cases {
        match loaded_with(name, change) {
            Ok(_) => panic!("{name}: loaded, and {words:?} was wanted"),
            Err(why) => assert!(why.contains(words), "{name}: {why:?} does not say {words:?}"),
        }
    }
}

// ---- The check. ----

fn project_at(path: &str) -> Project {
    let text = read(path).replace("@K3S1@", "0123456789abcdef0123456789abcdef").replace("@K3S2@", "fedcba9876543210fedcba9876543210");
    Schemas::embedded().check_project(&text).unwrap_or_else(|p| panic!("{path} is taken: {p:?}"))
}

fn standin() -> Project {
    project_at("schema/examples/standin.project.json")
}

fn set(doc: &Value, pointer: &str, value: Value) -> String {
    let mut doc = doc.clone();
    *doc.pointer_mut(pointer).unwrap_or_else(|| panic!("no {pointer}")) = value;
    serde_json::to_string_pretty(&doc).unwrap()
}

fn refused(text: &str, project: &Project) -> Vec<Problem> {
    Schemas::embedded().check_dashboard(text, Some(project)).expect_err("refused")
}

#[test]
fn a_bars_panel_with_a_trace_query_is_refused_at_its_kind() {
    let doc = json_of("schema/examples/every-type.dashboard.json");
    assert_eq!(doc["panels"][3]["type"], "bars");
    let problems = refused(&set(&doc, "/panels/3/queries/0", json!({ "id": "by-route", "kind": "trace", "trace_id": "$trace" })), &standin());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].at, "/panels/3/queries/0/kind");
    assert_eq!(problems[0].why, "a bars panel reads app-series or log-stats queries, not trace");
}

#[test]
fn each_type_that_lists_its_kinds_refuses_a_kind_it_does_not_list() {
    let doc = json_of("schema/examples/every-type.dashboard.json");
    let reads = Schemas::embedded().panel_reads(None).unwrap();
    // Queries valid by themselves, of kinds the example writes.
    let pool = [
        json!({ "id": "x", "kind": "traces", "order": "duration", "limit": 20 }),
        json!({ "id": "x", "kind": "app-series", "name": "standin_http_server_requests_total", "fn": "rate" }),
        json!({ "id": "x", "kind": "trace", "trace_id": "$trace" }),
    ];
    let mut refused_types = BTreeSet::new();
    for (i, p) in doc["panels"].as_array().unwrap().iter().enumerate() {
        let name = p["type"].as_str().unwrap();
        let Some(q) = pool.iter().find(|q| !reads[name].iter().any(|k| *k == q["kind"])) else {
            assert_eq!(name, "html", "only html reads every kind of the pool");
            continue;
        };
        let kind = q["kind"].as_str().unwrap();
        let mut one = doc.clone();
        one["panels"][i]["queries"].as_array_mut().unwrap().push(q.clone());
        let checked = Schemas::embedded().check_dashboard(&one.to_string(), Some(&standin()));
        let problems = checked.expect_err(name);
        let at = format!("/panels/{i}/queries/{}/kind", p["queries"].as_array().unwrap().len());
        let said = problems.iter().find(|p| p.at == at).unwrap_or_else(|| panic!("{name}: nothing at {at}: {problems:?}"));
        assert!(said.why.starts_with(&format!("a {name} panel reads ")) && said.why.ends_with(&format!(" queries, not {kind}")), "{name}: {}", said.why);
        for k in &reads[name] {
            assert!(said.why.contains(k.as_str()), "{name}: {} does not name {k}", said.why);
        }
        refused_types.insert(name);
    }
    assert_eq!(refused_types.len(), 11, "every type but html is refused once: {refused_types:?}");
}

#[test]
fn html_reads_any_kind() {
    let doc = json_of("schema/examples/every-type.dashboard.json");
    assert_eq!(doc["panels"][11]["type"], "html");
    for q in [
        json!({ "id": "items", "kind": "traces", "order": "duration", "limit": 20 }),
        json!({ "id": "items", "kind": "trace", "trace_id": "$trace" }),
        json!({ "id": "items", "kind": "app-logs", "part": "web", "limit": 10 }),
        json!({ "id": "items", "kind": "log-values", "field": "trace_id" }),
    ] {
        let checked = Schemas::embedded().check_dashboard(&set(&doc, "/panels/11/queries/0", q.clone()), Some(&standin()));
        assert!(checked.is_ok(), "{q}: {checked:?}");
    }
}

#[test]
fn a_drawer_panel_is_held_to_what_its_type_reads() {
    let project = project_at("lab/targets/app/orchard.project.json");
    let doc = json_of("lab/tests/replay/drawer.dashboard.json");
    let index = doc["panels"].as_array().unwrap().iter().position(|p| p["id"] == "request").unwrap();
    let p = &doc["panels"][index];
    assert!(p["type"] == "trace" && p["drawer"] == true, "{p}");
    let query = format!("/panels/{index}/queries/0");
    let problems = refused(&set(&doc, &query, json!({ "id": "trace", "kind": "traces", "order": "duration", "limit": 5 })), &project);
    assert!(problems.iter().any(|p| p.at == format!("{query}/kind") && p.why == "a trace panel reads trace queries, not traces"), "{problems:?}");
}

#[test]
fn a_heatmap_of_another_kind_is_said_once_at_its_kind() {
    let doc = json_of("schema/examples/every-type.dashboard.json");
    assert_eq!(doc["panels"][10]["type"], "heatmap");
    let problems = refused(&set(&doc, "/panels/10/queries/0", json!({ "id": "q", "kind": "log-stats", "agg": ["count"] })), &standin());
    let at: Vec<&Problem> = problems.iter().filter(|p| p.at == "/panels/10/queries/0/kind").collect();
    assert_eq!(at.len(), 1, "{problems:?}");
    assert_eq!(at[0].why, "a heatmap panel reads app-series queries, not log-stats");
}

// ---- Nothing kept breaks. ----

#[test]
fn every_kept_document_reads_only_what_its_panels_read() {
    let schemas = Schemas::embedded();
    let lab = project_at("lab/targets/app/orchard.project.json");
    let mut kept: Vec<(String, String, Project)> = vec![
        ("schema/examples/every-type.dashboard.json".into(), read("schema/examples/every-type.dashboard.json"), standin()),
        ("schema/examples/standin.dashboard.json".into(), read("schema/examples/standin.dashboard.json"), standin()),
        ("schema/examples/orchard.dashboard.json".into(), read("schema/examples/orchard.dashboard.json"), project_at("schema/examples/orchard.project.json")),
    ];
    // Each generated dashboard is checked against its fixture's project.
    for entry in std::fs::read_dir(root().join("crates/infr-server/tests/generated")).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        let Some(case) = file.strip_suffix(".dashboard.json") else { continue };
        let path = format!("crates/infr-server/tests/generated/{file}");
        // A service page's golden has no project file: it is of a one-part project made from its
        // evidence, and tests/service_page.rs holds each to the whole check, this rule in it.
        if !root().join(format!("crates/infr-server/tests/generated/{case}.project.json")).exists() {
            continue;
        }
        kept.push((path.clone(), read(&path), project_at(&format!("crates/infr-server/tests/generated/{case}.project.json"))));
    }
    // The lab replay's boards, against the lab's project.
    for entry in std::fs::read_dir(root().join("lab/tests/replay")).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        if file.ends_with(".dashboard.json") {
            let path = format!("lab/tests/replay/{file}");
            kept.push((path.clone(), read(&path), lab.clone()));
        }
    }
    // The skill's worked example.
    let skill = read("skills/infrensic/SKILL.md");
    let example = skill.split("```json backend.json\n").nth(1).and_then(|rest| rest.split("\n```").next()).expect("the skill's worked example");
    kept.push(("skills/infrensic/SKILL.md backend.json".into(), example.to_string(), lab.clone()));
    // Three examples, nine goldens, six replay boards and the skill's: more as they are added.
    assert!(kept.len() >= 19, "{} documents", kept.len());
    for (path, text, project) in &kept {
        let checked = schemas.check_dashboard(text, Some(project));
        assert!(checked.is_ok(), "{path}: {checked:?}");
    }
}
