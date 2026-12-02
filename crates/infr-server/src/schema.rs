//! The published schemas of dashboards and projects, by version, and the checks a document goes
//! through before it is kept.
//!
//! Every version's files are embedded (`schema/`), and a document is checked by the version it
//! names. Each check runs only when the ones before it found nothing:
//! 1. the size: at most 1 MiB;
//! 2. JSON, with no key given twice at any depth;
//! 3. the version named, and no page parameter in a query;
//! 4. the schema of that version;
//! 5. the rules a schema cannot say: ids, the grid, references, variables, reductions, clusters;
//! 6. each query, its variables put in, built by its kind's binding and read by its route's own
//!    reader, so it is refused here as its route would refuse it.
//!
//! A refusal lists at most 50 problems, each at a JSON pointer, each `why` at most 300 bytes and
//! quoting at most 60 characters of the document, and the whole of it is at most 32 KiB.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::figures::Reduce;
use crate::projects::Project;
use crate::questions::{AskError, Asked};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/schemas.rs"));
}

/// The largest document taken.
pub const MAX_TEXT: usize = 1024 * 1024;
pub const MAX_PROBLEMS: usize = 50;
pub const MAX_WHY: usize = 300;
pub const MAX_QUOTE: usize = 60;
/// A refusal, serialized whole: its problems, pointers included, and the answer's words around them.
pub const MAX_REFUSAL: usize = 32 * 1024;
/// What the answer around a refusal's problems may take of `MAX_REFUSAL`: its keys and its
/// error's words, which `api::not_taken` keeps within this.
pub const MAX_ENVELOPE: usize = 256;
/// A problem's pointer is cut past this.
const MAX_POINTER: usize = 2 * 1024;
/// Each string of a query once its variables are put in, and the whole query.
pub const MAX_STRING: usize = 4 * 1024;
pub const MAX_QUERY: usize = 16 * 1024;
/// What every schema file is known by: an address that is never fetched.
const BASE: &str = "https://infrensic.invalid/schema/";
/// The grid's width.
const COLUMNS: u64 = 24;
/// What the page gives every question, which a query never names.
const PAGE_TIMES: [&str; 7] = ["from", "to", "at", "k", "step_s", "members_at", "cursor"];
const PAGE_PROJECT: [&str; 2] = ["project", "project_version"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub at: String,
    pub why: String,
}

/// How a query field is sent to its route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum How {
    Once,
    Repeated,
    Path,
    /// `workload=AUTHORITY,KIND,NAMESPACE,NAME`.
    WorkloadJoined,
    /// `authority`, `kind`, `namespace` and `name`, apart.
    WorkloadSplit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    Text,
    Number,
    Hex32,
    Condition,
    Boolean,
    Enum,
    Workload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepMode {
    Required,
    /// Sent only when the panel draws over time.
    OverTime,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldBinding {
    pub from: String,
    pub to: String,
    pub how: How,
    #[serde(rename = "type")]
    pub kind: FieldType,
}

/// How a query kind is asked of its route: `x-binding` in its schema file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub route: String,
    pub fields: Vec<FieldBinding>,
    /// The page's parameters the route takes, in order.
    pub page: Vec<String>,
    pub step: StepMode,
    /// The parameter that takes V, if any.
    pub v: Option<String>,
}

/// What the page gives every question.
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub from: u64,
    pub to: u64,
    pub v: u64,
    pub k: u64,
    pub step_s: Option<f64>,
    /// Whether the panel draws over time.
    pub over_time: bool,
    pub project: Option<String>,
    pub project_version: Option<u64>,
}

/// The page a query is read with at its check: an hour, a minute a step, drawn over time.
const CHECK_PAGE_FROM: u64 = 1_800_000_000_000_000_000;

fn check_page() -> Page {
    // A dashboard is always asked of its project, so each query is read as asked of one: a
    // query naming a part is then a question its route takes. Whether the part is the project's
    // is check 5's.
    Page { from: CHECK_PAGE_FROM, to: CHECK_PAGE_FROM + 3_600_000_000_000, v: CHECK_PAGE_FROM + 1_800_000_000_000, k: 0, step_s: Some(60.0), over_time: true, project: Some("checked".into()), project_version: Some(1) }
}

struct Version {
    id: String,
    family: String,
    root: Value,
    validator: jsonschema::Validator,
    /// The version of the typed readers its queries are read by.
    readers: String,
    bindings: BTreeMap<String, Binding>,
    panels: BTreeMap<String, Value>,
    queries: BTreeMap<String, Value>,
    /// Each panel type's query kinds, from its `x-reads`, in the order written; `"any"` as every
    /// kind of the version, in the order of their names.
    reads: BTreeMap<String, Vec<String>>,
}

pub struct Schemas {
    versions: Vec<Version>,
}

impl Schemas {
    /// The schemas this server was built with.
    pub fn embedded() -> &'static Schemas {
        static SCHEMAS: OnceLock<Schemas> = OnceLock::new();
        SCHEMAS.get_or_init(|| {
            let files = embedded::FILES.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect();
            Schemas::from_files(files).unwrap_or_else(|why| panic!("the embedded schemas do not load: {why}"))
        })
    }

    /// A set of schemas laid out as `schema/` is: `dashboard/N/` and `project/N/`.
    pub fn from_dir(path: impl AsRef<std::path::Path>) -> Result<Schemas, String> {
        fn walk(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) -> Result<(), String> {
            let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.filter_map(|e| e.ok().map(|e| e.path())).collect();
            entries.sort();
            for p in entries {
                if p.is_dir() {
                    walk(&p, root, out)?;
                } else if p.extension().is_some_and(|e| e == "json") {
                    let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                    out.push((p.strip_prefix(root).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/"), text));
                }
            }
            Ok(())
        }
        let root = path.as_ref();
        let mut files = Vec::new();
        for family in ["dashboard", "project"] {
            if root.join(family).is_dir() {
                walk(&root.join(family), root, &mut files)?;
            }
        }
        Schemas::from_files(files)
    }

    fn from_files(files: Vec<(String, String)>) -> Result<Schemas, String> {
        let mut groups: BTreeMap<(String, u64), Vec<(String, Value)>> = BTreeMap::new();
        for (path, text) in files {
            let value: Value = serde_json::from_str(&text).map_err(|e| format!("{path}: not JSON: {e}"))?;
            let mut parts = path.splitn(3, '/');
            let (Some(family), Some(number), Some(_)) = (parts.next(), parts.next().and_then(|n| n.parse::<u64>().ok()), parts.next()) else { return Err(format!("{path}: a schema file is FAMILY/VERSION/FILE")) };
            groups.entry((family.to_string(), number)).or_default().push((path, value));
        }
        let mut versions = Vec::new();
        for ((family, number), files) in groups {
            versions.push(Version::of(&family, number, files)?);
        }
        Ok(Schemas { versions })
    }

    /// Every version this server reads, dashboards first.
    pub fn versions(&self) -> Vec<String> {
        self.versions.iter().map(|v| v.id.clone()).collect()
    }

    fn version(&self, id: &str) -> Option<&Version> {
        self.versions.iter().find(|v| v.id == id)
    }

    fn family(&self, family: &str) -> Vec<&Version> {
        self.versions.iter().filter(|v| v.family == family).collect()
    }

    /// A version of a family, or its newest.
    fn pick(&self, family: &str, version: Option<&str>) -> Result<&Version, String> {
        let all = self.family(family);
        match version {
            None => all.last().copied().ok_or_else(|| format!("this server has no {family} schema")),
            Some(id) => all.into_iter().find(|v| v.id == id).ok_or_else(|| format!("no version {id}: this server reads {}", self.family(family).iter().map(|v| v.id.as_str()).collect::<Vec<_>>().join(" and "))),
        }
    }

    /// A version's own schema file, of a dashboard or a project.
    pub fn document(&self, family: &str, version: Option<&str>) -> Result<&Value, String> {
        self.pick(family, version).map(|v| &v.root)
    }

    /// A dashboard version's panel types, each its options' schema.
    pub fn panels(&self, version: Option<&str>) -> Result<&BTreeMap<String, Value>, String> {
        self.pick("dashboard", version).map(|v| &v.panels)
    }

    /// A dashboard version's query kinds, each its schema with its binding.
    pub fn queries(&self, version: Option<&str>) -> Result<&BTreeMap<String, Value>, String> {
        self.pick("dashboard", version).map(|v| &v.queries)
    }

    /// A dashboard version's panel types, each with the query kinds it reads: its `x-reads`,
    /// with `"any"` as every kind.
    pub fn panel_reads(&self, version: Option<&str>) -> Result<&BTreeMap<String, Vec<String>>, String> {
        self.pick("dashboard", version).map(|v| &v.reads)
    }

    pub fn binding(&self, version: &str, kind: &str) -> Option<&Binding> {
        self.version(version)?.bindings.get(kind)
    }

    /// The dashboard a text is, checked as it would be kept: against a project's parts when one
    /// is given. Without one, a dashboard that names parts is refused where it names them.
    pub fn check_dashboard(&self, text: &str, project: Option<&Project>) -> Result<Value, Vec<Problem>> {
        let doc = parse(text).map_err(|p| vec![p])?;
        let version = self.named(&doc, "dashboard").map_err(|p| vec![p])?;
        // Each check runs only when the ones before it found nothing.
        let checks: [&dyn Fn() -> Vec<Problem>; 4] = [&|| page_parameters(&doc), &|| version.problems(&doc), &|| dashboard_rules(&doc, project, &version.reads), &|| version.reads(&doc)];
        for check in checks {
            let problems = check();
            if !problems.is_empty() {
                return Err(bounded(problems));
            }
        }
        Ok(doc)
    }

    /// The project a text is, checked as it would be kept.
    pub fn check_project(&self, text: &str) -> Result<Project, Vec<Problem>> {
        let doc = parse(text).map_err(|p| vec![p])?;
        let version = self.named(&doc, "project").map_err(|p| vec![p])?;
        let checks: [&dyn Fn() -> Vec<Problem>; 2] = [&|| version.problems(&doc), &|| project_rules(&doc)];
        for check in checks {
            let problems = check();
            if !problems.is_empty() {
                return Err(bounded(problems));
            }
        }
        Project::of(&doc).map_err(|why| vec![Problem { at: "/".into(), why }])
    }

    /// The version a document names, of the family it must be.
    fn named(&self, doc: &Value, family: &str) -> Result<&Version, Problem> {
        let ids: Vec<&str> = self.family(family).iter().map(|v| v.id.as_str()).collect();
        let at = "/schema".to_string();
        match doc.get("schema").and_then(Value::as_str) {
            Some(name) => self.version(name).filter(|v| v.family == family).ok_or_else(|| Problem { at, why: cut(&format!("this server reads {}, not {}", ids.join(" and "), quote(&Value::String(name.into())))) }),
            None => Err(Problem { at, why: format!("name the schema this document follows, such as \"schema\": \"{}\"", ids.last().unwrap_or(&"")) }),
        }
    }
}

/// The query kinds a panel type reads: its schema's `x-reads`, a list of the version's kinds, each
/// once, or `"any"` for every kind, so that a kind added later is read with no edit.
fn reads_of(path: &str, schema: &Value, queries: &BTreeMap<String, Value>) -> Result<Vec<String>, String> {
    let kinds = match &schema["x-reads"] {
        Value::String(s) if s == "any" => return Ok(queries.keys().cloned().collect()),
        Value::Array(kinds) if !kinds.is_empty() => kinds,
        Value::Null | Value::Array(_) => return Err(format!("{path} has no x-reads: say the query kinds this type reads, or \"any\"")),
        other => return Err(format!("{path}: x-reads is a list of query kinds or \"any\", not {other}")),
    };
    let mut out: Vec<String> = Vec::new();
    for kind in kinds {
        let Some(kind) = kind.as_str() else { return Err(format!("{path}: x-reads names {kind}, which is not a query kind's name")) };
        if !queries.contains_key(kind) {
            return Err(format!("{path}: x-reads names {kind}, which is no query kind of this version"));
        }
        if out.iter().any(|k| k == kind) {
            return Err(format!("{path}: x-reads names {kind} twice"));
        }
        out.push(kind.to_string());
    }
    Ok(out)
}

impl Version {
    fn of(family: &str, number: u64, files: Vec<(String, Value)>) -> Result<Version, String> {
        let id = format!("infrensic.{family}/{number}");
        let root_path = format!("{family}/{number}/{family}.schema.json");
        let root = files.iter().find(|(p, _)| *p == root_path).map(|(_, v)| v.clone()).ok_or_else(|| format!("{root_path} is missing"))?;
        if root["x-version"].as_str() != Some(id.as_str()) {
            return Err(format!("{root_path} names x-version {}, not {id}", root["x-version"]));
        }
        let registry = jsonschema::Registry::new()
            .extend(files.iter().map(|(path, value)| (format!("{BASE}{path}"), value.clone())))
            .and_then(|r| r.prepare())
            .map_err(|e| format!("{id}: its files do not refer to each other: {e}"))?;
        let validator = jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .with_base_uri(format!("{BASE}{root_path}"))
            .with_registry(&registry)
            .build(&root)
            .map_err(|e| format!("{root_path}: not a schema: {e}"))?;
        let mut bindings = BTreeMap::new();
        let (mut panels, mut queries) = (BTreeMap::new(), BTreeMap::new());
        for (path, value) in &files {
            let name = |dir: &str| path.strip_prefix(&format!("{family}/{number}/{dir}/")).and_then(|f| f.strip_suffix(".schema.json")).map(str::to_string);
            if let Some(kind) = name("queries") {
                let binding: Binding = serde_json::from_value(value["x-binding"].clone()).map_err(|e| format!("{path}: its x-binding: {e}"))?;
                bindings.insert(kind.clone(), binding);
                queries.insert(kind, value.clone());
            } else if let Some(t) = name("panels") {
                panels.insert(t, value.clone());
            }
        }
        let mut reads = BTreeMap::new();
        for (name, schema) in &panels {
            reads.insert(name.clone(), reads_of(&format!("{family}/{number}/panels/{name}.schema.json"), schema, &queries)?);
        }
        let readers = root["x-readers"].as_str().unwrap_or("1").to_string();
        Ok(Version { id, family: family.to_string(), root, validator, readers, bindings, panels, queries, reads })
    }

    /// Check 4: the schema's own problems with the document.
    fn problems(&self, doc: &Value) -> Vec<Problem> {
        self.validator.iter_errors(doc).map(|e| problem_of(&e)).collect()
    }

    /// Check 6: each query, its variables put in, built by its binding and read by its reader.
    fn reads(&self, doc: &Value) -> Vec<Problem> {
        let defaults: BTreeMap<String, String> = doc["variables"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|v| Some((v["name"].as_str()?.to_string(), v["default"].as_str()?.to_string()))).collect();
        let mut out = Vec::new();
        let mut read = |query: &Value, at: String| {
            let Some(binding) = query["kind"].as_str().and_then(|k| self.bindings.get(k)) else { return };
            let mut var = |name: &str, kind: FieldType, before: &str| Ok::<String, String>(defaults.get(name).cloned().unwrap_or_else(|| placeholder(kind, before)));
            match fill(binding, query, &check_page(), &mut var) {
                Err((field, why)) => out.push(Problem { at: format!("{at}{field}"), why: cut(&why) }),
                Ok(asked) => {
                    if let Err(e) = crate::questions::read(&self.readers, query["kind"].as_str().unwrap_or_default(), &asked) {
                        out.push(Problem { at: pointer_of(&e, binding, &at), why: cut(&shorten_quotes(&e.why)) });
                    }
                }
            }
        };
        for (i, v) in doc["variables"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
            read(&v["query"], format!("/variables/{i}/query"));
        }
        for (i, p) in doc["panels"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
            for (j, q) in p["queries"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
                read(q, format!("/panels/{i}/queries/{j}"));
            }
        }
        out
    }
}

// ---- Checks 1 and 2: the text's size, and JSON with each key once. ----

/// A key of a pointer, written as RFC 6901 writes it: `~` as `~0` and `/` as `~1`.
pub(crate) fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// A pointer as a problem gives it: the root is `/`, and a pointer past its bound is cut.
fn pointer(at: &str) -> String {
    if at.is_empty() {
        return "/".into();
    }
    cut_to(at, MAX_POINTER)
}

fn cut_to(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max - '…'.len_utf8();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn cut(why: &str) -> String {
    cut_to(why, MAX_WHY)
}

/// A value of the document as a refusal quotes it: at most 60 characters.
fn quote(value: &Value) -> String {
    let text = value.to_string();
    if text.chars().count() <= MAX_QUOTE { text } else { format!("{}…", text.chars().take(MAX_QUOTE - 1).collect::<String>()) }
}

/// Text in single quotes, as the schema checker quotes keys, cut to 60 characters.
fn shorten_quotes(why: &str) -> String {
    let mut out = String::new();
    for (i, part) in why.split('\'').enumerate() {
        if i > 0 {
            out.push('\'');
        }
        if i % 2 == 1 && part.chars().count() > MAX_QUOTE {
            out.push_str(&part.chars().take(MAX_QUOTE - 1).collect::<String>());
            out.push('…');
        } else {
            out.push_str(part);
        }
    }
    out
}

/// A step from a value to one inside it: a key of an object, or an index of an array.
enum Step {
    Key(String),
    Index(usize),
}

/// The pointer of the steps from the root, cut a step past its bound: made only for a refusal.
fn pointer_of_steps(steps: &[Step]) -> String {
    let mut at = String::new();
    for step in steps {
        if at.len() > MAX_POINTER {
            break;
        }
        at.push('/');
        match step {
            Step::Key(key) => at.push_str(&escape(key)),
            Step::Index(i) => at.push_str(&i.to_string()),
        }
    }
    at
}

/// A JSON value read as `serde_json` reads it, noting the first key given twice and where. The
/// steps to the value being read are kept once, each pushed on the way in and taken off on the
/// way out, so a key above many values is not copied for each of them.
struct Once<'a> {
    steps: &'a RefCell<Vec<Step>>,
    twice: &'a RefCell<Option<(String, String)>>,
}

impl<'de> DeserializeSeed<'de> for Once<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Once<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        loop {
            self.steps.borrow_mut().push(Step::Index(out.len()));
            let next = seq.next_element_seed(Once { steps: self.steps, twice: self.twice });
            self.steps.borrow_mut().pop();
            match next? {
                Some(v) => out.push(v),
                None => return Ok(Value::Array(out)),
            }
        }
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.contains_key(&key) {
                *self.twice.borrow_mut() = Some((pointer_of_steps(&self.steps.borrow()), key));
                return Err(A::Error::custom("a key is given twice"));
            }
            self.steps.borrow_mut().push(Step::Key(key));
            let value = map.next_value_seed(Once { steps: self.steps, twice: self.twice });
            let Some(Step::Key(key)) = self.steps.borrow_mut().pop() else { unreachable!("the step pushed for this key") };
            out.insert(key, value?);
        }
        Ok(Value::Object(out))
    }
}

/// Checks 1 and 2.
pub(crate) fn parse(text: &str) -> Result<Value, Problem> {
    if text.len() > MAX_TEXT {
        return Err(Problem { at: "/".into(), why: format!("the document is larger than 1 MiB: it is {} bytes", text.len()) });
    }
    let (steps, twice) = (RefCell::new(Vec::new()), RefCell::new(None));
    let mut de = serde_json::Deserializer::from_str(text);
    let read = Once { steps: &steps, twice: &twice }.deserialize(&mut de).and_then(|v| de.end().map(|()| v));
    match (read, twice.into_inner()) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some((at, key))) => Err(Problem { at: pointer(&at), why: cut(&format!("the key {} is given twice here: give each key once", quote(&Value::String(key)))) }),
        (Err(e), None) => Err(Problem { at: "/".into(), why: cut(&format!("not JSON: {e}")) }),
    }
}

// ---- Check 3: the page's parameters, never a query's. ----

/// Each query of a dashboard, panels' and variables', with its pointer.
fn queries_of(doc: &Value) -> Vec<(String, &Value)> {
    let mut out = Vec::new();
    for (i, v) in doc["variables"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
        out.push((format!("/variables/{i}/query"), &v["query"]));
    }
    for (i, p) in doc["panels"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
        for (j, q) in p["queries"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
            out.push((format!("/panels/{i}/queries/{j}"), q));
        }
    }
    out
}

fn page_parameters(doc: &Value) -> Vec<Problem> {
    let mut out = Vec::new();
    for (at, q) in queries_of(doc) {
        let Some(q) = q.as_object() else { continue };
        for key in q.keys() {
            if PAGE_TIMES.contains(&key.as_str()) {
                out.push(Problem { at: format!("{at}/{key}"), why: "the time range, V and K come from the page, never from a query".into() });
            } else if PAGE_PROJECT.contains(&key.as_str()) {
                out.push(Problem { at: format!("{at}/{key}"), why: "the project comes from the dashboard".into() });
            }
        }
    }
    out
}

// ---- Check 4: the schema's problems, in plain words. ----

pub(crate) fn problem_of(e: &jsonschema::ValidationError) -> Problem {
    use jsonschema::error::ValidationErrorKind as Kind;
    let at = e.instance_path().to_string();
    let schema_path = e.schema_path().to_string();
    let (at, why) = match e.kind() {
        // A property missing is said where it would be.
        // A field another needs beside it is said at the object that has the other.
        Kind::Required { property } if schema_path.ends_with("/dependentRequired") => match property.as_str() {
            Some("source") => (at, "from_any_sender needs a source beside it: it widens a source part to the sources of every sender".into()),
            _ => (at, format!("{} is required here, beside the field that needs it", quote(property))),
        },
        Kind::Required { property } => {
            let name = property.as_str().unwrap_or_default();
            (format!("{at}/{}", escape(name)), format!("{} is required here", quote(property)))
        }
        Kind::Not { schema } if *schema == serde_json::json!({ "required": ["workload", "source"] }) => (at, "a part is a workload or a source, not both".into()),
        Kind::Not { .. } => (at, format!("{} is not allowed here", quote(e.instance()))),
        _ => (at, e.masked_with(quote(e.instance())).to_string()),
    };
    Problem { at: pointer(&at), why: cut(&shorten_quotes(&why)) }
}

// ---- Check 5: the rules a schema cannot say. ----

/// The variables a text uses, each with the text before its `$`; `$$` is a dollar.
fn uses(text: &str) -> Vec<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'$') {
            i += 2;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_lowercase() || bytes[end] == b'_' || (end > start && bytes[end].is_ascii_digit())) {
            end += 1;
        }
        if end > start {
            out.push((&text[start..end], &text[..i]));
        }
        i = end.max(i + 1);
    }
    out
}

/// Each string inside a value, with its pointer.
fn strings<'a>(value: &'a Value, at: String, out: &mut Vec<(String, &'a str)>) {
    match value {
        Value::String(s) => out.push((at, s)),
        Value::Array(items) => items.iter().enumerate().for_each(|(i, v)| strings(v, format!("{at}/{i}"), out)),
        Value::Object(map) => map.iter().for_each(|(k, v)| strings(v, format!("{at}/{}", escape(k)), out)),
        _ => {}
    }
}

/// A part a dashboard names: one of its project's. A part a query asks is also one that reads
/// rows, as the route asks it: a part with no workload or source is drawn, never asked.
fn part_ref(name: &str, at: String, project: Option<&Project>, queried: bool, out: &mut Vec<Problem>) {
    match project.map(|p| (p, p.part(name))) {
        None => out.push(Problem { at, why: "it names parts, so check it with ?project=NAME".into() }),
        Some((p, None)) => {
            let parts: Vec<&str> = p.parts.iter().map(|p| p.id.as_str()).collect();
            out.push(Problem { at, why: cut(&format!("no part {name} in project {}: its parts are {}", p.name, parts.join(", "))) });
        }
        Some((_, Some(part))) if queried && part.is == crate::projects::Counterpart::None => {
            out.push(Problem { at, why: cut(&format!("the part {name} reads no rows by itself: ask the project with the conditions that pick its rows")) });
        }
        Some(_) => {}
    }
}

/// What a panel's options name: queries of the panel, parts of the project, other panels.
struct Names<'a> {
    panel: &'a str,
    queries: &'a BTreeMap<&'a str, &'a Value>,
    panels: &'a BTreeSet<&'a str>,
    project: Option<&'a Project>,
}

fn references(value: &Value, at: &str, names: &Names, out: &mut Vec<Problem>) {
    let query_ref = |id: &str, at: String, out: &mut Vec<Problem>| {
        if !names.queries.contains_key(id) {
            let ids: Vec<&str> = names.queries.keys().copied().collect();
            out.push(Problem { at, why: cut(&format!("{} names no query of this panel: its queries are {}", quote(&Value::String(id.into())), ids.join(", "))) });
        }
    };
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                let here = format!("{at}/{}", escape(key));
                match (key.as_str(), v) {
                    ("query", Value::String(id)) => query_ref(id, here.clone(), out),
                    ("ratio", Value::Array(sides)) => {
                        for (i, side) in sides.iter().enumerate() {
                            if let Some(side) = side.as_str() {
                                query_ref(side.split('.').next().unwrap_or(side), format!("{here}/{i}"), out);
                            }
                        }
                    }
                    ("opens", Value::Array(panels)) => {
                        for (i, p) in panels.iter().enumerate() {
                            match p.as_str() {
                                Some(p) if p == names.panel => out.push(Problem { at: format!("{here}/{i}"), why: "a panel cannot open itself".into() }),
                                Some(p) if !names.panels.contains(p) => out.push(Problem { at: format!("{here}/{i}"), why: cut(&format!("no panel {p} in this dashboard")) }),
                                _ => {}
                            }
                        }
                    }
                    (k, Value::String(part)) if k == "part" || k.ends_with("_part") => part_ref(part, here.clone(), names.project, false, out),
                    _ => {}
                }
                references(v, &here, names, out);
            }
        }
        Value::Array(items) => items.iter().enumerate().for_each(|(i, v)| references(v, &format!("{at}/{i}"), names, out)),
        _ => {}
    }
}

/// The `fn` a figure reads of a query, as `figures::reduction_allowed` takes it: an app series'
/// `fn`, or the aggregate a log stats figure reads.
fn func_of<'a>(query: &'a Value, field: Option<&'a str>) -> Result<Option<&'a str>, String> {
    match query["kind"].as_str() {
        Some("app-series") => Ok(query["fn"].as_str()),
        Some("log-stats") => {
            let aggs: Vec<&str> = query["agg"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            match (field, aggs.as_slice()) {
                (Some(f), _) => Ok(Some(f)),
                (None, []) => Ok(Some("count")),
                (None, [one]) => Ok(Some(one)),
                (None, _) => Err("this figure reads a log-stats query of several aggregates: name the one it reads with field".into()),
            }
        }
        _ => Ok(None),
    }
}

/// The field a figure, or a line of a time series, reads of its query, as its answer has it: one
/// of a log-stats query's aggregates, one series of a workload or host answer, which must be
/// named, and none of an app series, whose answer is one value a series. `what` is the reader:
/// "a figure" or "a line".
fn field_of_answer(query: &Value, id: &str, field: Option<&str>, what: &str) -> Result<(), String> {
    let series = |kind: &str, names: Vec<&str>, example: &str| match field {
        None => Err(format!("{what} of {kind} query {id} names the series it reads with field, such as {example}")),
        Some(f) if !names.contains(&f) => Err(format!("a {kind} answer has no series {f}: its series are {}", names.join(", "))),
        Some(_) => Ok(()),
    };
    match (query["kind"].as_str().unwrap_or_default(), field) {
        ("app-series", Some(f)) => Err(format!("an app-series answer is one value a series, with no field {f}: read query {id} without field")),
        ("log-stats", Some(f)) => {
            let mut aggs: Vec<&str> = query["agg"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if aggs.is_empty() {
                aggs.push("count");
            }
            if aggs.contains(&f) { Ok(()) } else { Err(format!("query {id} asks no aggregate {f}: its aggregates are {}", aggs.join(", "))) }
        }
        ("workload-metrics", _) => series("workload-metrics", crate::api::workload_series(), "cpu_cores"),
        ("host-metrics", _) => series("host-metrics", crate::api::host_series(), "cpu_busy_cores"),
        _ => Ok(()),
    }
}

/// A tone beside a threshold, said where both are: a threshold is what gives a state's colour,
/// and a tone colours only what has none.
fn tone_beside_threshold(map: &Map<String, Value>, at: &str, out: &mut Vec<Problem>) {
    if map.contains_key("tone") && (map.contains_key("slow_above") || map.contains_key("failing_above")) {
        out.push(Problem { at: pointer(at), why: "tone colours what has no threshold: with slow_above or failing_above the colour is the state's, so give one or the other".into() });
    }
}

/// Each figure of the options: a field its query's answer has, a reduction its query's kind and
/// `fn` allow, for the query it reads or each side of its ratio, `per_second` only on a count of
/// log lines, and no tone beside a threshold.
fn figures(value: &Value, at: &str, queries: &BTreeMap<&str, &Value>, out: &mut Vec<Problem>) {
    match value {
        Value::Object(map) => {
            if let Some(source) = map.get("value").filter(|v| v.get("query").is_some() || v.get("ratio").is_some()) {
                let here = format!("{at}/value");
                let per_second = map.get("per_second") == Some(&Value::Bool(true));
                tone_beside_threshold(map, at, out);
                let mut allowed = |id: &str, field: Option<&str>, reduce: Option<Reduce>, per_second: bool, field_at: String| {
                    let Some(query) = queries.get(id) else { return };
                    if let Err(why) = field_of_answer(query, id, field, "a figure") {
                        out.push(Problem { at: field_at, why: cut(&why) });
                        return;
                    }
                    let checked = func_of(query, field).and_then(|func| crate::figures::reduction_allowed(query["kind"].as_str().unwrap_or_default(), func, reduce, per_second));
                    if let Err(why) = checked {
                        out.push(Problem { at: here.clone(), why: cut(&why) });
                    }
                };
                if let Some(id) = source["query"].as_str() {
                    let reduce = serde_json::from_value(source["reduce"].clone()).ok();
                    allowed(id, source["field"].as_str(), reduce, per_second, format!("{here}/field"));
                }
                // per_second is the figure's, never a side's: a ratio is refused it once, here.
                for (i, side) in source["ratio"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
                    let Some(side) = side.as_str() else { continue };
                    let (id, field) = side.split_once('.').map_or((side, None), |(id, f)| (id, Some(f)));
                    allowed(id, field, None, false, format!("{here}/ratio/{i}"));
                }
                if per_second && source.get("ratio").is_some() {
                    out.push(Problem { at: here.clone(), why: format!("{}: this figure reads a ratio", crate::figures::PER_SECOND) });
                }
            }
            for (key, v) in map {
                figures(v, &format!("{at}/{}", escape(key)), queries, out);
            }
        }
        Value::Array(items) => items.iter().enumerate().for_each(|(i, v)| figures(v, &format!("{at}/{i}"), queries, out)),
        _ => {}
    }
}

/// Whether a panel is in the board's drawer: `"drawer": true`. With `false`, or none, it is on the grid.
pub fn in_drawer(panel: &Value) -> bool {
    panel["drawer"] == true
}

/// The panel ids every `opens` under a value names: a part's, a table's, a logs panel's.
fn opened_by<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if let ("opens", Value::Array(ids)) = (key.as_str(), v) {
                    out.extend(ids.iter().filter_map(Value::as_str));
                }
                opened_by(v, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| opened_by(v, out)),
        _ => {}
    }
}

fn id_of(p: &Value) -> &str {
    p["id"].as_str().unwrap_or_default()
}

/// Each panel's `opens`, by index.
fn opens_of(panels: &[Value]) -> Vec<Vec<&str>> {
    panels
        .iter()
        .map(|p| {
            let mut ids = Vec::new();
            // Tables open from a row and logs panels from a line. Both draw their first query.
            let reads_rows = matches!(p["type"].as_str(), Some("table" | "logs"));
            if !reads_rows || p["queries"].as_array().is_some_and(|q| !q.is_empty()) {
                opened_by(&p["options"], &mut ids);
            }
            ids
        })
        .collect()
}

/// The ids of the drawer's panels the grid opens: by a panel on the grid, or by one in the drawer
/// that is, however many steps away. A panel the drawer alone opens, in a loop or a chain that
/// begins nowhere on the grid, is never seen. The check refuses a drawer panel not among them, and
/// the generator keeps none.
pub(crate) fn drawer_reached(panels: &[Value]) -> BTreeSet<&str> {
    reached_by(panels, &opens_of(panels))
}

fn reached_by<'a>(panels: &'a [Value], opens: &[Vec<&'a str>]) -> BTreeSet<&'a str> {
    // Each panel on the grid, then what each panel reached opens.
    let mut seen = vec![false; panels.len()];
    let mut reached: BTreeSet<&str> = BTreeSet::new();
    let mut next: Vec<usize> = (0..panels.len()).filter(|&i| !in_drawer(&panels[i])).collect();
    while let Some(i) = next.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        if in_drawer(&panels[i]) {
            reached.insert(id_of(&panels[i]));
        }
        for target in &opens[i] {
            next.extend((0..panels.len()).filter(|&j| !seen[j] && id_of(&panels[j]) == *target && in_drawer(&panels[j])));
        }
    }
    reached
}

/// The drawer's rules, each said at the panel's `drawer`: a living drawing is the board's own, on
/// the grid; and a panel in the drawer is one the grid opens (`drawer_reached`). A panel's own
/// `opens` never opens itself: that is said at the `opens`.
fn drawer_rules(panels: &[Value], out: &mut Vec<Problem>) {
    let opens = opens_of(panels);
    let reached = reached_by(panels, &opens);
    for (i, p) in panels.iter().enumerate().filter(|(_, p)| in_drawer(p)) {
        let (id, at) = (id_of(p), format!("/panels/{i}/drawer"));
        if p["type"] == "living-drawing" {
            out.push(Problem { at, why: "a living drawing is the board's own map of the project: it is on the grid, not in the drawer".into() });
            continue;
        }
        if reached.contains(id) {
            continue;
        }
        let by: Vec<&str> = panels.iter().enumerate().filter(|(j, _)| *j != i && opens[*j].contains(&id)).map(|(_, q)| id_of(q)).collect::<BTreeSet<_>>().into_iter().collect();
        let why = match by.as_slice() {
            [] => format!("panel {id} is in the drawer and nothing opens it: name it in a part's, a table's or a logs panel's opens"),
            [one] => format!("panel {id} is in the drawer and only panel {one} opens it, which is in the drawer and opened from nothing on the grid: name it in the opens of a panel on the grid"),
            many => format!("panel {id} is in the drawer and only panels {} open it, which are in the drawer and opened from nothing on the grid: name it in the opens of a panel on the grid", many.join(", ")),
        };
        out.push(Problem { at, why: cut(&why) });
    }
}

/// What a panel of a type that does not read a query's kind says, at the query's `kind`.
fn not_read(panel_type: &str, kind: &str, reads: &[String]) -> String {
    let list = match reads {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    };
    let article = if panel_type.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" };
    cut(&format!("{article} {panel_type} panel reads {list} queries, not {kind}"))
}

fn dashboard_rules(doc: &Value, project: Option<&Project>, reads: &BTreeMap<String, Vec<String>>) -> Vec<Problem> {
    let mut out = Vec::new();
    let panels = doc["panels"].as_array().map(Vec::as_slice).unwrap_or_default();
    if let (Some(p), Some(named)) = (project, doc["project"].as_str())
        && p.name != named
    {
        out.push(Problem { at: "/project".into(), why: cut(&format!("this dashboard is of project {named}, and it is checked against project {}", p.name)) });
    }
    // Ids, each once.
    let mut first: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, p) in panels.iter().enumerate() {
        let Some(id) = p["id"].as_str() else { continue };
        match first.get(id) {
            Some(&j) => out.push(Problem { at: format!("/panels/{i}/id"), why: format!("the id {id} is given to panel {j} already: each panel has its own") }),
            None => {
                first.insert(id, i);
            }
        }
    }
    let ids: BTreeSet<&str> = first.keys().copied().collect();
    // The grid: inside the columns, and no panel over another. A whole number written with a
    // fraction, such as 0.0, is one of the schema's integers, and placed as it is. A panel in the
    // drawer is not on the grid: its x and y are not read, and nothing is over it.
    let whole = |v: &Value| v.as_u64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0 && (0.0..=u32::MAX as f64).contains(f)).map(|f| f as u64));
    let rect = |p: &Value| if in_drawer(p) { None } else { Some((whole(&p["grid"]["x"])?, whole(&p["grid"]["y"])?, whole(&p["grid"]["w"])?, whole(&p["grid"]["h"])?)) };
    drawer_rules(panels, &mut out);
    for (i, p) in panels.iter().enumerate() {
        let Some((x, y, w, h)) = rect(p) else { continue };
        if x + w > COLUMNS {
            out.push(Problem { at: format!("/panels/{i}/grid"), why: format!("the panel goes past the 24 columns: x + w is {}, and at most 24", x + w) });
            continue;
        }
        if let Some(other) = panels[..i].iter().find(|q| rect(q).is_some_and(|(x2, y2, w2, h2)| x < x2 + w2 && x2 < x + w && y < y2 + h2 && y2 < y + h)) {
            out.push(Problem { at: format!("/panels/{i}/grid"), why: format!("the panel overlaps panel {}", other["id"].as_str().unwrap_or_default()) });
        }
    }
    // Variables: each name once, each used declared, and a variable's query uses only those before it.
    let variables = doc["variables"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut declared: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, v) in variables.iter().enumerate() {
        let Some(name) = v["name"].as_str() else { continue };
        if declared.contains_key(name) {
            out.push(Problem { at: format!("/variables/{i}/name"), why: format!("{name} is declared twice: each variable has its own name") });
        } else {
            declared.insert(name, i);
        }
    }
    // A variable that can be any leaves out each condition that names it, so it is used only
    // in a condition: an item of a query's `where` or `or`.
    let any: BTreeSet<&str> = variables.iter().filter(|v| v["any"] == true).filter_map(|v| v["name"].as_str()).collect();
    for (query_at, query) in queries_of(doc) {
        let of_variable = query_at.strip_prefix("/variables/").and_then(|rest| rest.split('/').next()).and_then(|i| i.parse::<usize>().ok());
        let mut found = Vec::new();
        strings(query, query_at.clone(), &mut found);
        for (at, text) in found {
            let a_condition = at.strip_prefix(query_at.as_str()).is_some_and(|rest| ["/where/", "/or/"].iter().any(|field| rest.strip_prefix(field).is_some_and(|i| i.parse::<usize>().is_ok())));
            for (name, _) in uses(text) {
                match (declared.get(name), of_variable) {
                    (None, _) => out.push(Problem { at: at.clone(), why: cut(&format!("no variable {name}: declare it in variables, or write $$ for a dollar")) }),
                    (Some(&j), Some(i)) if j >= i => out.push(Problem { at: at.clone(), why: cut(&format!("{name} is not declared before this variable: a variable's query uses only those before it")) }),
                    _ if any.contains(name) && !a_condition => out.push(Problem { at: at.clone(), why: cut(&format!("{name} can be any, which leaves a condition out: here one value is needed")) }),
                    _ => {}
                }
            }
        }
    }
    // References, reductions, the kinds each type reads (`x-reads`), and what a heatmap reads.
    for (i, p) in panels.iter().enumerate() {
        let queries: Vec<&Value> = p["queries"].as_array().map(|q| q.iter().collect()).unwrap_or_default();
        let mut by_id: BTreeMap<&str, &Value> = BTreeMap::new();
        for (j, q) in queries.iter().enumerate() {
            let Some(id) = q["id"].as_str() else { continue };
            if let Some(before) = queries[..j].iter().position(|o| o["id"].as_str() == Some(id)) {
                out.push(Problem { at: format!("/panels/{i}/queries/{j}/id"), why: format!("the id {id} is given to query {before} of this panel already") });
            }
            by_id.entry(id).or_insert(q);
            if let Some(part) = q["part"].as_str() {
                part_ref(part, format!("/panels/{i}/queries/{j}/part"), project, true, &mut out);
            }
            // A query its type does not read is said once, at its kind, the type's own rules after.
            if let (Some(kinds), Some(kind)) = (p["type"].as_str().and_then(|t| reads.get(t)), q["kind"].as_str())
                && !kinds.iter().any(|k| k == kind)
            {
                out.push(Problem { at: format!("/panels/{i}/queries/{j}/kind"), why: not_read(p["type"].as_str().unwrap_or_default(), kind, kinds) });
                continue;
            }
            if p["type"] == "heatmap" && !(q["kind"] == "app-series" && q["fn"] == "bucket_rate") {
                let key = if q["kind"] == "app-series" { "fn" } else { "kind" };
                out.push(Problem { at: format!("/panels/{i}/queries/{j}/{key}"), why: "a heatmap reads fn=bucket_rate: one series a bucket, of each bucket's observations a second".into() });
            }
        }
        let names = Names { panel: p["id"].as_str().unwrap_or_default(), queries: &by_id, panels: &ids, project };
        references(&p["options"], &format!("/panels/{i}/options"), &names, &mut out);
        figures(&p["options"], &format!("/panels/{i}/options"), &by_id, &mut out);
        // A line of a time series reads a field its query's answer has, as a figure's does.
        if p["type"] == "timeseries" {
            for (j, entry) in p["options"]["series"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
                let Some((id, query)) = entry["query"].as_str().and_then(|id| Some((id, by_id.get(id)?))) else { continue };
                if let Err(why) = field_of_answer(query, id, entry["field"].as_str(), "a line") {
                    out.push(Problem { at: format!("/panels/{i}/options/series/{j}/field"), why: cut(&why) });
                }
            }
        }
        // Bars wear a state by their thresholds, or one tone with none.
        if let (true, Some(options)) = (p["type"] == "bars", p["options"].as_object()) {
            tone_beside_threshold(options, &format!("/panels/{i}/options"), &mut out);
        }
    }
    for (i, v) in variables.iter().enumerate() {
        if let Some(part) = v["query"]["part"].as_str() {
            part_ref(part, format!("/variables/{i}/query/part"), project, true, &mut out);
        }
    }
    out
}

fn project_rules(doc: &Value) -> Vec<Problem> {
    let mut out = Vec::new();
    let list = |key: &str| doc[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut twice = |key: &str, field: &str, said: &dyn Fn(&str, usize) -> String| {
        let mut first: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, item) in list(key).iter().enumerate() {
            let Some(name) = item[field].as_str() else { continue };
            match first.get(name) {
                Some(&j) => out.push(Problem { at: format!("/{key}/{i}/{field}"), why: cut(&said(name, j)) }),
                None => {
                    first.insert(name, i);
                }
            }
        }
    };
    twice("parts", "id", &|id, j| format!("the id {id} is given to part {j} already: each part has its own"));
    twice("enrichers", "kind", &|kind, j| format!("{kind} is set already, by enricher {j}: each enricher is set once"));
    twice("clusters", "name", &|name, j| format!("the cluster {name} is listed already, as cluster {j}"));
    // A host is a node of one cluster.
    let mut node_of: BTreeMap<&str, &str> = BTreeMap::new();
    for (j, c) in list("clusters").iter().enumerate() {
        let name = c["name"].as_str().unwrap_or_default();
        for (k, p) in c["producers"].as_array().map(Vec::as_slice).unwrap_or_default().iter().enumerate() {
            let Some(p) = p.as_str() else { continue };
            match node_of.get(p) {
                Some(other) if *other != name => out.push(Problem { at: format!("/clusters/{j}/producers/{k}"), why: format!("the producer {p} is in cluster {other} already: a host is a node of one cluster") }),
                _ => {
                    node_of.insert(p, name);
                }
            }
        }
    }
    // A workload of a cluster names one the project lists.
    let clusters: BTreeSet<&str> = list("clusters").iter().filter_map(|c| c["name"].as_str()).collect();
    for (i, part) in list("parts").iter().enumerate() {
        if let Some(cluster) = part["workload"]["authority"].as_str().and_then(|a| a.strip_prefix("cluster:"))
            && !clusters.contains(cluster)
        {
            out.push(Problem { at: format!("/parts/{i}/workload/authority"), why: cut(&format!("no cluster {cluster} in clusters: list it there with the producers that are its nodes")) });
        }
    }
    out
}

// ---- Check 6, and asking: a query's fields to its route's parameters. ----

/// What a variable with no value stands for at the check: a value its place takes.
fn placeholder(kind: FieldType, before: &str) -> String {
    match kind {
        FieldType::Hex32 => "0".repeat(32),
        FieldType::Number => "0".into(),
        FieldType::Condition if [">=", "<=", ">", "<"].iter().any(|op| before.ends_with(op)) => "0".into(),
        FieldType::Condition if before.ends_with('@') => "0.0.0.0/0".into(),
        _ => "x".into(),
    }
}

/// A string of a query with its variables put in, `$$` read as a dollar.
fn filled(text: &str, kind: FieldType, var: &mut dyn FnMut(&str, FieldType, &str) -> Result<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(more) = after.strip_prefix('$') {
            out.push('$');
            rest = more;
            continue;
        }
        let name_len = after.char_indices().take_while(|(j, c)| c.is_ascii_lowercase() || *c == '_' || (*j > 0 && c.is_ascii_digit())).count();
        if name_len == 0 {
            out.push('$');
            rest = after;
            continue;
        }
        let before = format!("{}{}", &text[..text.len() - rest.len()], &rest[..i]);
        out.push_str(&var(&after[..name_len], kind, &before)?);
        rest = &after[name_len..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A number or a flag as a route takes it. A whole number written with a fraction, `20.0`, is
/// sent as `20`, as the page sends it, so that a route that reads a whole number takes it.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 => Some(format!("{}", f as i64)),
            _ => Some(n.to_string()),
        },
        Value::Bool(b) => Some(if *b { "yes" } else { "no" }.into()),
        _ => None,
    }
}

/// A query built into the question its route is asked, by its binding: the fields in the
/// binding's order, then the page's parameters, the step and V. A field's problem is said as its
/// pointer below the query's, and why.
fn fill(binding: &Binding, query: &Value, page: &Page, var: &mut dyn FnMut(&str, FieldType, &str) -> Result<String, String>) -> Result<Asked, (String, String)> {
    let mut asked = Asked::default();
    let mut total = 0;
    let mut text = |value: &Value, kind: FieldType, at: String, total: &mut usize| -> Result<String, (String, String)> {
        let out = match value {
            Value::String(s) => filled(s, kind, var).map_err(|why| (at.clone(), why))?,
            other => scalar(other).ok_or_else(|| (at.clone(), "this is a value the route cannot take".to_string()))?,
        };
        if out.len() > MAX_STRING {
            return Err((at, "with its variables put in, this is longer than 4 KiB".into()));
        }
        *total += out.len();
        Ok(out)
    };
    for f in &binding.fields {
        let Some(value) = query.get(&f.from) else { continue };
        let at = format!("/{}", escape(&f.from));
        match f.how {
            How::Once => {
                let t = text(value, f.kind, at, &mut total)?;
                asked.pairs.push((f.to.clone(), t));
            }
            How::Path => {
                let t = text(value, f.kind, at, &mut total)?;
                asked.path.insert(f.to.clone(), t);
            }
            How::Repeated => {
                for (i, item) in value.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(value)).iter().enumerate() {
                    let t = text(item, f.kind, format!("{at}/{i}"), &mut total)?;
                    asked.pairs.push((f.to.clone(), t));
                }
            }
            How::WorkloadJoined | How::WorkloadSplit => {
                let mut parts = Vec::new();
                for key in ["authority", "kind", "namespace", "name"] {
                    parts.push((key, text(&value[key], FieldType::Text, format!("{at}/{key}"), &mut total)?));
                }
                if f.how == How::WorkloadJoined {
                    asked.pairs.push((f.to.clone(), parts.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(",")));
                } else {
                    asked.pairs.extend(parts.into_iter().map(|(k, v)| (k.to_string(), v)));
                }
            }
        }
    }
    if total > MAX_QUERY {
        return Err((String::new(), "with its variables put in, the query is longer than 16 KiB".into()));
    }
    for p in &binding.page {
        let value = match p.as_str() {
            "from" => Some(page.from.to_string()),
            "to" => Some(page.to.to_string()),
            "k" => Some(page.k.to_string()),
            "project" => page.project.clone(),
            "project_version" => page.project.as_ref().and(page.project_version).map(|v| v.to_string()),
            _ => None,
        };
        if let Some(value) = value {
            asked.pairs.push((p.clone(), value));
        }
    }
    let step = match binding.step {
        StepMode::Required => page.step_s,
        StepMode::OverTime if page.over_time => page.step_s,
        _ => None,
    };
    if let Some(step) = step {
        asked.pairs.push(("step_s".into(), step.to_string()));
    }
    if let Some(v) = &binding.v {
        asked.pairs.push((v.clone(), page.v.to_string()));
    }
    Ok(asked)
}

/// The request a query is asked as, by its kind's binding: the route's path, then the fields in
/// the binding's order, then the page's parameters the binding names. A `$name` left in a query
/// is refused: the page puts every variable's value in first.
pub fn request_of(binding: &Binding, query: &Value, page: &Page) -> Result<String, String> {
    let mut left = |name: &str, _: FieldType, _: &str| Err(format!("${name} is not given a value"));
    let asked = fill(binding, query, page, &mut left).map_err(|(_, why)| why)?;
    let mut path = binding.route.clone();
    for (key, value) in &asked.path {
        path = path.replace(&format!("{{{key}}}"), &form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>());
    }
    if asked.pairs.is_empty() {
        return Ok(path);
    }
    Ok(format!("{path}?{}", form_urlencoded::Serializer::new(String::new()).extend_pairs(&asked.pairs).finish()))
}

/// Where a reader's refusal is in the query: its parameter's field, by the binding's `to` back
/// to its `from`, and for a repeated one, which of them. A page parameter's is the query's own.
fn pointer_of(e: &AskError, binding: &Binding, query_at: &str) -> String {
    let Some(field) = &e.field else { return query_at.to_string() };
    let split = binding.fields.iter().find(|f| f.how == How::WorkloadSplit && ["authority", "kind", "namespace", "name"].contains(&field.as_str()));
    match (binding.fields.iter().find(|f| f.to == *field), split) {
        (Some(f), _) if f.how == How::Repeated => match e.index {
            Some(i) => format!("{query_at}/{}/{i}", escape(&f.from)),
            None => format!("{query_at}/{}", escape(&f.from)),
        },
        (Some(f), _) => format!("{query_at}/{}", escape(&f.from)),
        (None, Some(f)) => format!("{query_at}/{}/{field}", escape(&f.from)),
        (None, None) => query_at.to_string(),
    }
}

// ---- A refusal's bounds. ----

/// At most 50 problems, in at most 32 KiB with the answer around them, pointers included: when
/// more were found, the list ends by saying so.
pub(crate) fn bounded(problems: Vec<Problem>) -> Vec<Problem> {
    let budget = MAX_REFUSAL - MAX_ENVELOPE;
    let size = |p: &Problem| serde_json::to_string(p).map_or(0, |t| t.len()) + 1;
    let total: usize = 2 + problems.iter().map(size).sum::<usize>();
    if problems.len() <= MAX_PROBLEMS && total <= budget {
        return problems;
    }
    let found = problems.len();
    let note = |left: usize| Problem { at: "/".into(), why: format!("and more problems: {left} more were found; fix these and check again") };
    let room = budget - size(&note(found));
    let mut out = Vec::new();
    let mut used = 2;
    for p in problems {
        let s = size(&p);
        if out.len() + 1 >= MAX_PROBLEMS || used + s > room {
            break;
        }
        used += s;
        out.push(p);
    }
    let left = found - out.len();
    out.push(note(left));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_variable_is_its_name_and_a_dollar_twice_is_one() {
        assert_eq!(uses("label.route=$route and $$5 and $_x1 $9"), vec![("route", "label.route="), ("_x1", "label.route=$route and $$5 and ")]);
        let mut var = |name: &str, kind: FieldType, before: &str| Ok(if name == "known" { "/a".into() } else { placeholder(kind, before) });
        assert_eq!(filled("label.price=$$5", FieldType::Condition, &mut var).unwrap(), "label.price=$5");
        assert_eq!(filled("attr.duration_ms>=$min", FieldType::Condition, &mut var).unwrap(), "attr.duration_ms>=0");
        assert_eq!(filled("attr.client_ip@$net", FieldType::Condition, &mut var).unwrap(), "attr.client_ip@0.0.0.0/0");
        assert_eq!(filled("label.route=$known", FieldType::Condition, &mut var).unwrap(), "label.route=/a");
        assert_eq!(filled("$trace", FieldType::Hex32, &mut var).unwrap(), "0".repeat(32));
    }

    #[test]
    fn a_pointer_writes_its_keys_as_rfc_6901_does() {
        assert_eq!(escape("a~b/c"), "a~0b~1c");
        assert_eq!(pointer(""), "/");
    }
}
