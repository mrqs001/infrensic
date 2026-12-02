//! Every operation infr has: what its commands and its MCP tools call.
//!
//! **One shape:** an operation is `fn(&Client, &Args) -> Result<Value, Refusal>`. Its `Value` is
//! what `--json` prints, what an MCP tool returns, and what its text form is drawn from; its
//! `Refusal` carries the exit status (`client::Exit`).
//!
//! **Args** is one JSON object of named arguments, the same for a command and a tool: `main.rs`
//! builds it from the flags, and `infr mcp` from a tool's `arguments`. The names, per operation,
//! are in `OPS` below. Two rules:
//! - a document or query given as a file is given as its text, unchanged (`document`, `query`),
//!   with the file's path beside it (`file`) for words; an MCP tool writes the JSON it is given
//!   as `serde_json::to_string_pretty` with a final newline, and passes that text;
//! - a time is `last` (a length such as `1h`), `at` (a page address), or `from`, `to` and `k`
//!   (nanoseconds, and K): `window` reads them.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::client::{self, Client, Refusal};
use crate::out::Text;

// ---- Arguments. ----

/// One operation's named arguments: a JSON object. A missing argument is absent, never null.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args(pub Map<String, Value>);

impl Args {
    /// Arguments from a JSON object, as an MCP tool's `arguments` are. A null is never taken for
    /// an argument not given: it is refused, by name, before anything is asked, as a value of the
    /// wrong type is when the operation reads it.
    pub fn from_value(v: Value) -> Result<Args, Refusal> {
        match v {
            Value::Object(o) => {
                if let Some((name, _)) = o.iter().find(|(_, v)| v.is_null()) {
                    return Err(Refusal::usage(format!("{name} is null: give it a value of its type, or leave it out")));
                }
                Ok(Args(o))
            }
            Value::Null => Ok(Args::default()),
            _ => Err(Refusal::usage("the arguments are a JSON object of names and values")),
        }
    }

    /// Arguments from pairs; a null value is left out.
    pub fn of(pairs: Vec<(&str, Value)>) -> Args {
        Args(pairs.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.to_string(), v)).collect())
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    fn wrong(name: &str, what: &str) -> Refusal {
        Refusal::usage(format!("{name} takes {what}"))
    }

    pub fn opt_str(&self, name: &str) -> Result<Option<&str>, Refusal> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(Args::wrong(name, "text")),
        }
    }

    /// A required argument; its absence is a usage refusal that names it.
    pub fn str(&self, name: &str) -> Result<&str, Refusal> {
        self.opt_str(name)?.ok_or_else(|| Refusal::usage(format!("give {name}")))
    }

    /// A whole number: a JSON number, or text of one (as an address holds it).
    pub fn opt_u64(&self, name: &str) -> Result<Option<u64>, Refusal> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| Args::wrong(name, "a whole number")),
            Some(Value::String(s)) => s.parse().map(Some).map_err(|_| Args::wrong(name, "a whole number")),
            Some(_) => Err(Args::wrong(name, "a whole number")),
        }
    }

    pub fn u64(&self, name: &str) -> Result<u64, Refusal> {
        self.opt_u64(name)?.ok_or_else(|| Refusal::usage(format!("give {name}")))
    }

    /// A flag: absent is false.
    pub fn flag(&self, name: &str) -> Result<bool, Refusal> {
        match self.get(name) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(Args::wrong(name, "true or false")),
        }
    }

    /// A list of text: absent is empty.
    pub fn strs(&self, name: &str) -> Result<Vec<&str>, Refusal> {
        match self.get(name) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => items.iter().map(|v| v.as_str().ok_or_else(|| Args::wrong(name, "a list of text"))).collect(),
            Some(_) => Err(Args::wrong(name, "a list of text")),
        }
    }
}

// ---- The operations. ----

/// An operation: its name, what runs it, and its text form.
pub struct Op {
    pub name: &'static str,
    pub run: fn(&Client, &Args) -> Result<Value, Refusal>,
    pub text: fn(&Value) -> Text,
}

/// Each entry connects a command and its text output to the operation its MCP tool also calls, when available.
pub static OPS: &[Op] = &[
    // `infr projects`. Args: none.
    Op { name: "projects", run: projects, text: projects_text },
    // `infr discover PROJECT`. Tool `discover`. Args: project; the times.
    Op { name: "discover", run: discover, text: crate::discover::discover_text },
    // `infr schema [WHAT]`. Tool `schema`. Args: what (panels, queries or a KIND).
    Op { name: "schema", run: schema, text: crate::read::schema_text },
    // `infr dashboard get P SLUG [--version N] [-o FILE]`. Tool `get_dashboard`.
    // Args: project, slug, version, output (a path to write the text to; never from a tool).
    Op { name: "get_dashboard", run: get_dashboard, text: crate::read::get_dashboard_text },
    // `infr dashboard history P SLUG`. Tool `history`. Args: project, slug.
    Op { name: "history", run: history, text: crate::read::history_text },
    // `infr generate P --dry`. Tool `generate` with dry. Args: project; the times.
    Op { name: "generated", run: generated, text: crate::read::generated_text },
    // `infr ask KIND FIELD=VALUE… --project P [--query FILE] [-v]`. Tool `ask`.
    // Args: project, kind, fields (each `FIELD=VALUE`, as typed, repeats kept), query (one
    // query's JSON text), file, verbose; the times.
    Op { name: "ask", run: ask, text: crate::ask::ask_text },
    // `infr dashboard verify P SLUG [--version N] [--var NAME=VALUE]…`. Tool
    // `verify_dashboard`. Args: project, slug, version, vars (each `NAME=VALUE`); the times.
    Op { name: "verify_dashboard", run: verify_dashboard, text: crate::verify::verify_dashboard_text },
    // `infr dashboard check P FILE`. Tool `check_dashboard`. Args: project,
    // document, file.
    Op { name: "check_dashboard", run: check_dashboard, text: crate::write::check_dashboard_text },
    // `infr dashboard put P SLUG FILE (--base N | --new) --note TEXT`. Tool
    // `put_dashboard`. Args: project, slug, document, file, base_version or new, note.
    Op { name: "put_dashboard", run: put_dashboard, text: crate::write::put_dashboard_text },
    // `infr dashboard diff P SLUG FILE`. Args: project, slug, document, file.
    Op { name: "diff_dashboard", run: diff_dashboard, text: crate::diff::diff_dashboard_text },
    // `infr dashboard restore P SLUG N --base-version M`. Tool `restore_dashboard`.
    // Args: project, slug, version, base_version.
    Op { name: "restore_dashboard", run: restore_dashboard, text: crate::write::restore_dashboard_text },
    // `infr generate P`. Tool `generate`. Args: project; the times.
    Op { name: "generate", run: generate, text: crate::write::generate_text },
    // `infr project put NAME FILE (--base N | --new)`. Args: name, document, file,
    // base_version or new.
    Op { name: "put_project", run: put_project, text: crate::write::put_project_text },
    // `infr token make P NAME --to FILE`. Args: project, name, to.
    Op { name: "make_token", run: make_token, text: crate::write::make_token_text },
    // `infr skill`. Tool `guide`. Args: none.
    Op { name: "skill", run: skill, text: crate::skill::skill_text },
    // `infr skill install [DIR] [--force]`. Args: dir (optional), force.
    Op { name: "install_skill", run: install_skill, text: crate::skill::install_skill_text },
    // `infr login`, which reads the token from standard input. Args: none (`--url` is the
    // client's).
    Op { name: "login", run: login, text: login_text },
];

/// The operation of a name.
pub fn find(name: &str) -> Option<&'static Op> {
    OPS.iter().find(|op| op.name == name)
}

pub fn discover(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::discover::discover(c, a)
}
pub fn schema(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::read::schema(c, a)
}
pub fn get_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::read::get_dashboard(c, a)
}
pub fn history(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::read::history(c, a)
}
pub fn generated(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::read::generated(c, a)
}
pub fn ask(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::ask::ask(c, a)
}
pub fn verify_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::verify::verify_dashboard(c, a)
}
pub fn check_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::check_dashboard(c, a)
}
pub fn put_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::put_dashboard(c, a)
}
pub fn diff_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::diff::diff_dashboard(c, a)
}
pub fn restore_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::restore_dashboard(c, a)
}
pub fn generate(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::generate(c, a)
}
pub fn put_project(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::put_project(c, a)
}
pub fn make_token(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::write::make_token(c, a)
}
pub fn skill(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::skill::skill(c, a)
}
pub fn install_skill(c: &Client, a: &Args) -> Result<Value, Refusal> {
    crate::skill::install_skill(c, a)
}

// ---- Projects and login. ----

/// Every project, every page of `GET /v1/projects` read: `{ projects: [ { name, title,
/// version, author, note, at_ns, parts, landing } ] }`, each entry as the server gives it.
pub fn projects(c: &Client, _: &Args) -> Result<Value, Refusal> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let mut query = vec![("limit", "500")];
        if let Some(a) = &after {
            query.push(("after", a));
        }
        let page = c.get_json(&client::path(&["v1", "projects"], &query))?;
        let items = page["projects"].as_array().ok_or_else(|| Refusal::new(client::Exit::Refused, "the server's list of projects holds no projects field"))?;
        all.extend(items.iter().cloned());
        match page["next"].as_str() {
            Some(next) if !items.is_empty() && after.as_deref() != Some(next) => after = Some(next.to_string()),
            _ => break,
        }
    }
    Ok(json!({ "projects": all }))
}

/// One line a project: `orchard  Orchard  version 1  5 parts  landing overview`, the names and
/// titles in columns.
pub fn projects_text(v: &Value) -> Text {
    let list = v["projects"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return Text::out("no projects yet: make one with infr project put NAME FILE --new\n");
    }
    let s = |p: &Value, k: &str| p[k].as_str().unwrap_or("").to_string();
    let wide = |k: &str| list.iter().map(|p| s(p, k).chars().count()).max().unwrap_or(0);
    let (name_w, title_w) = (wide("name"), wide("title"));
    let mut out = String::new();
    for p in &list {
        let parts = p["parts"].as_u64().unwrap_or(0);
        let line = format!("{:name_w$}  {:title_w$}  version {}  {parts} part{}  landing {}", s(p, "name"), s(p, "title"), p["version"], if parts == 1 { "" } else { "s" }, s(p, "landing"));
        out.push_str(line.trim_end());
        out.push('\n');
    }
    Text::out(out)
}

/// `infr login`: see `client::login`.
pub fn login(c: &Client, _: &Args) -> Result<Value, Refusal> {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    let terminal = stdin.is_terminal();
    client::login(c.sources(), &mut stdin.lock(), terminal)
}

pub fn login_text(v: &Value) -> Text {
    let config = v["config"].as_str().unwrap_or("");
    if let Some(path) = v["token_file"].as_str() {
        Text::out(format!("{config} points to the login file {path}\n"))
    } else {
        Text::out(format!("the token is kept in {config}, which only you can read\n"))
    }
}

// ---- Times. ----

/// The frame a question is asked at, as the page holds it (`ui/src/state.ts`): its range and V
/// in nanoseconds, its K, and, from a held address, its project, dashboard, versions and
/// variables. Time-based operations share this window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Window {
    pub from: u64,
    pub to: u64,
    pub v: u64,
    pub k: u64,
    /// The project the address or `/v1/now` names.
    pub project: Option<String>,
    /// The address's dashboard (`dash`).
    pub dashboard: Option<String>,
    /// `pv`, or the project's version `/v1/now` answered at.
    pub project_version: Option<u64>,
    /// `dv`.
    pub dashboard_version: Option<u64>,
    /// `var.NAME=VALUE`, each variable the address chose.
    pub vars: BTreeMap<String, String>,
    /// `any=NAME`, each variable set to any.
    pub any: Vec<String>,
    /// The K a held frame asked for, when it was past the end of the server's log and `k` is
    /// that end instead, as the page clamps it (`ui/src/dash/clock.ts`'s `linkK`).
    pub link_k: Option<u64>,
}

/// The longest range the page holds: 24 hours.
pub const MAX_RANGE_NS: u64 = 24 * 3_600 * 1_000_000_000;
/// The length `--last` gives when no time is given.
pub const DEFAULT_LAST: &str = "1h";

/// A length: a whole number and one of `s`, `m`, `h`, `d`. In nanoseconds.
pub fn length_ns(text: &str) -> Result<u64, Refusal> {
    let bad = || Refusal::usage(format!("a length is a whole number and s, m, h or d, such as 1h or 30m, not {text:?}"));
    let unit = text.chars().last().ok_or_else(bad)?;
    let n: u64 = text[..text.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    let secs = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        _ => return Err(bad()),
    };
    n.checked_mul(secs * 1_000_000_000).filter(|ns| *ns > 0).ok_or_else(bad)
}

/// A query's text decoded as a browser's `URLSearchParams` reads it: `+` a space, `%XX` a byte.
fn decode(text: &str) -> String {
    let b = text.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'+', _, _) => out.push(b' '),
            (b'%', Some(hi), Some(lo)) => {
                out.push(hi << 4 | lo);
                i += 2;
            }
            (c, _, _) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A held page address, whole (`http://…/?view=board&…`) or its query alone (`?view=…`): its
/// `from`, `to` and `k` are required, with `to` after `from` and at most 24 hours on; `v` is
/// `to` when absent or outside the range, as the page reads it.
pub fn held(address: &str) -> Result<Window, Refusal> {
    let query = address.split_once('?').map(|(_, q)| q).unwrap_or(address);
    let query = query.split('#').next().unwrap_or("");
    let mut w = Window::default();
    let mut times: BTreeMap<String, Option<u64>> = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    let named = |v: &str| (!v.is_empty() && v.len() <= 63 && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !v.starts_with('-')).then(|| v.to_string());
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (decode(k), decode(v));
        match k.as_str() {
            // The first of a name, as `URLSearchParams.get` reads it; a variable's last.
            "from" | "to" | "v" | "k" => _ = times.entry(k.clone()).or_insert(v.parse().ok()),
            "project" if !seen.contains(&k) => w.project = named(&v),
            "dash" if !seen.contains(&k) => w.dashboard = named(&v),
            "pv" if !seen.contains(&k) => w.project_version = v.parse().ok(),
            "dv" if !seen.contains(&k) => w.dashboard_version = v.parse().ok(),
            "any" => w.any.push(v),
            _ => {
                if let Some(name) = k.strip_prefix("var.") {
                    w.vars.insert(name.to_string(), v);
                }
            }
        }
        seen.insert(k);
    }
    let get = |k: &str| times.get(k).copied().flatten();
    let (Some(from), Some(to), Some(k)) = (get("from"), get("to"), get("k")) else {
        return Err(Refusal::usage("--at takes a held page address, with from, to and k in it: hold the page at a moment, then copy its address"));
    };
    if to <= from || to - from > MAX_RANGE_NS {
        return Err(Refusal::usage("the address's range is not one the page holds: to after from, and at most 24 hours on"));
    }
    w.any.retain(|n| !w.vars.contains_key(n));
    w.any.dedup();
    let v = get("v").filter(|v| (from..=to).contains(v)).unwrap_or(to);
    Ok(Window { from, to, v, k, ..w })
}

/// The frame of a question about `project`, from the arguments' times, resolved once, so
/// that every question of one command is asked at one V, K and project version:
/// - `at`: the held address, exactly; refused when it names another project;
/// - `from` and `to`: those, V at `to`, and K given or from `/v1/now`;
/// - else `last` (`1h` when absent): V and K from `/v1/now?project=`, the range the length
///   before V, and the project's version `/v1/now` answered at. A `k` alone names no frame.
///
/// A K given (by the address, or `k`) that is past the end of the server's log is that end, as
/// the page clamps it (`ui/src/dash/clock.ts`'s `boardFrame`): `/v1/now` is asked once, the K
/// asked is kept in `link_k`, and the end is what every question is asked at and what is said.
pub fn window(c: &Client, a: &Args, project: &str) -> Result<Window, Refusal> {
    let given = ["at", "from", "to", "last"].iter().filter(|n| a.get(n).is_some()).count();
    let now = |c: &Client| c.get_json(&client::path(&["v1", "now"], &[("project", project)]));
    let end_of = |now: &Value| now["k"].as_u64().ok_or_else(|| Refusal::new(client::Exit::Refused, "the server's /v1/now gave no k"));
    // A held frame's K, clamped once to the end of the log.
    let clamped = |c: &Client, w: Window| -> Result<Window, Refusal> {
        let end = end_of(&now(c)?)?;
        Ok(if w.k > end { Window { k: end, link_k: Some(w.k), ..w } } else { w })
    };
    if let Some(at) = a.opt_str("at")? {
        if given > 1 || a.get("k").is_some() {
            return Err(Refusal::usage("give --at alone, or --from and --to, or --last"));
        }
        let w = held(at)?;
        if let Some(p) = &w.project
            && p != project
        {
            return Err(Refusal::usage(format!("the address is project {p}'s, not {project}'s")));
        }
        return clamped(c, Window { project: Some(project.to_string()), ..w });
    }
    match (a.opt_u64("from")?, a.opt_u64("to")?) {
        (Some(from), Some(to)) => {
            if a.get("last").is_some() {
                return Err(Refusal::usage("give --from and --to, or --last, not both"));
            }
            if to <= from {
                return Err(Refusal::usage("--to is after --from"));
            }
            let w = Window { from, to, v: to, project: Some(project.to_string()), ..Window::default() };
            match a.opt_u64("k")? {
                Some(k) => clamped(c, Window { k, ..w }),
                None => Ok(Window { k: end_of(&now(c)?)?, ..w }),
            }
        }
        (None, None) => {
            if a.get("k").is_some() {
                return Err(Refusal::usage("--k is given with --from and --to: alone it names no frame"));
            }
            let length = length_ns(a.opt_str("last")?.unwrap_or(DEFAULT_LAST))?;
            let at = now(c)?;
            let (Some(v), Some(k)) = (at["v"].as_u64(), at["k"].as_u64()) else {
                return Err(Refusal::new(client::Exit::Refused, "the server's /v1/now gave no v or k"));
            };
            Ok(Window { from: v.saturating_sub(length), to: v, v, k, project: Some(project.to_string()), project_version: at["project"]["version"].as_u64(), ..Window::default() })
        }
        _ => Err(Refusal::usage("give --from and --to together")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(length_ns("1h").unwrap(), 3_600_000_000_000);
        assert_eq!(length_ns("30m").unwrap(), 1_800_000_000_000);
        assert_eq!(length_ns("90s").unwrap(), 90_000_000_000);
        assert_eq!(length_ns("2d").unwrap(), 172_800_000_000_000);
        for bad in ["", "h", "1", "1x", "-1h", "0h", "1.5h", "1h30m"] {
            assert_eq!(length_ns(bad).unwrap_err().exit, client::Exit::Usage, "{bad}");
        }
    }

    #[test]
    fn a_held_address() {
        let w = held("?view=board&project=orchard&dash=overview&dv=2&pv=1&from=1795793590000000000&to=1795797190000000000&v=1795797130000000000&k=72834&var.route=%2Fapi%2Fx&any=part&any=route").unwrap();
        assert_eq!((w.from, w.to, w.v, w.k), (1795793590000000000, 1795797190000000000, 1795797130000000000, 72834));
        assert_eq!((w.project.as_deref(), w.dashboard.as_deref(), w.project_version, w.dashboard_version), (Some("orchard"), Some("overview"), Some(1), Some(2)));
        assert_eq!(w.vars.get("route").map(String::as_str), Some("/api/x"));
        // A variable chosen is not also any.
        assert_eq!(w.any, vec!["part".to_string()]);
        let whole = held("http://127.0.0.1:7480/?from=10&to=20&k=3#x").unwrap();
        assert_eq!((whole.from, whole.to, whole.v, whole.k), (10, 20, 20, 3));
        // V outside the range is its end, as the page reads it.
        assert_eq!(held("?from=10&to=20&v=99&k=3").unwrap().v, 20);
        for bad in ["?range=1h", "?from=10&to=20", "?from=20&to=10&k=1", "?from=0&to=86400000000001&k=1"] {
            assert_eq!(held(bad).unwrap_err().exit, client::Exit::Usage, "{bad}");
        }
    }

    #[test]
    fn args_read_as_named() {
        let a = Args::from_value(json!({ "project": "orchard", "version": "3", "new": true, "fields": ["by=route", "by=status"] })).unwrap();
        assert_eq!(a.str("project").unwrap(), "orchard");
        assert_eq!(a.u64("version").unwrap(), 3);
        assert!(a.flag("new").unwrap());
        assert!(!a.flag("dry").unwrap());
        assert_eq!(a.strs("fields").unwrap(), vec!["by=route", "by=status"]);
        assert_eq!(a.str("slug").unwrap_err().error, "give slug");
        assert_eq!(a.u64("project").unwrap_err().exit, client::Exit::Usage);
    }

    // A null dry-run flag is invalid and must never select a write.
    #[test]
    fn a_null_or_a_value_of_another_type_is_refused_by_its_name() {
        for (args, words) in [
            (json!({ "project": "orchard", "dry": null }), "dry is null: give it a value of its type, or leave it out"),
            (json!({ "project": null }), "project is null: give it a value of its type, or leave it out"),
        ] {
            let r = Args::from_value(args).unwrap_err();
            assert_eq!((r.exit, r.error.as_str()), (client::Exit::Usage, words));
        }
        let a = Args::from_value(json!({ "dry": "yes", "fields": "by=route", "version": -1, "project": 7 })).unwrap();
        assert_eq!(a.flag("dry").unwrap_err().error, "dry takes true or false");
        assert_eq!(a.strs("fields").unwrap_err().error, "fields takes a list of text");
        assert_eq!(a.opt_u64("version").unwrap_err().error, "version takes a whole number");
        assert_eq!(a.str("project").unwrap_err().error, "project takes text");
        // Arguments built from flags leave out a flag not given: that is not a null given.
        assert!(Args::of(vec![("dry", Value::Null)]).get("dry").is_none());
    }

    #[test]
    fn every_operation_once() {
        let mut names: Vec<_> = OPS.iter().map(|o| o.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), OPS.len());
        assert!(find("put_dashboard").is_some() && find("nothing").is_none());
    }

    #[test]
    fn projects_in_columns() {
        let v = json!({ "projects": [
            { "name": "orchard", "title": "Orchard", "version": 1, "parts": 5, "landing": "overview" },
            { "name": "p", "title": "P", "version": 12, "parts": 1, "landing": "home" } ] });
        assert_eq!(projects_text(&v).stdout, "orchard  Orchard  version 1  5 parts  landing overview\np        P        version 12  1 part  landing home\n");
    }
}
