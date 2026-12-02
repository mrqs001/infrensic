//! Writing: `infr dashboard check|put|restore`, `infr generate`, `infr project put` and
//! `infr token make`. Every write is a person's write: the same `PUT`, its
//! check, and `If-Match` on the version it was made from, or `If-None-Match: *`.
//!
//! - **The bytes sent are the bytes given:** `document` is the file's text, and it is sent as it
//!   is, never parsed and written again: its spacing, key order and number spelling are the
//!   author's.
//! - **`dashboard check`** is `POST /v1/check/dashboard?project=P`: the `PUT`'s own check, at the
//!   project's current version. Each problem is said at its JSON pointer and, where the text has
//!   the value it names (or the nearest value on its way), at its line and column.
//! - **`dashboard put`** never guesses a version: it takes `base_version` (sent as `If-Match`)
//!   or `new` (`If-None-Match: *`), and a note that says why. With a base, it first reads the
//!   current version: a file that is that version byte for byte is not sent, and nothing is
//!   written. Then the check: a document with problems is not sent. Then the `PUT`. Its answer
//!   says the version written, the one before, the command that restores that one, and the next
//!   step, `infr dashboard verify`. A 412 says the current version, who wrote it and when (from
//!   the history), and stops: it never tries again by itself over someone else's change.
//! - **`dashboard restore`** takes the version to restore and the current one as read
//!   (`base_version`, sent as `If-Match`), and says what it made and how to undo it.
//! - **`generate`** is `POST /v1/projects/{p}/generate`, with the window when a time is given,
//!   else the server's hour before V; it reports what the server answered, in its words.
//! - **`project put`** and **`token make`** need the scope `admin`; a 403 says which scope the
//!   token has. `token make` writes the new ingest token to a new file of mode 600, made before
//!   the token is asked for and removed when it is refused, and never prints it.
//!
//! A refusal that says more than the server's words (problems with their places, who wrote the
//! current version, the scope needed) carries its answer: `Refusal::to_json` with each problem's
//! `line` and `column`, `said` (lines under the server's words) and `then` (what was not done,
//! and what to run). Each text form prints it on standard error, as `Refusal::text` would, then
//! those lines; with `--json` it is printed whole, with `status` and `exit`.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Value, json};

use crate::client::{self, Answer, Client, Exit, Refusal};
use crate::ops::{self, Args};
use crate::out::Text;
use crate::read::{count, utc};

// ---- What every write shares. ----

/// A word as a shell reads it: as it is when it holds nothing a shell reads otherwise.
fn sh(word: &str) -> String {
    if !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+:@%=,".contains(&b)) { word.to_string() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

/// The command and the MCP call that restore `version` of a dashboard now at `head`.
fn restore_call(project: &str, slug: &str, version: u64, head: u64) -> Value {
    json!({
        "command": format!("infr dashboard restore {} {} {version} --base-version {head}", sh(project), sh(slug)),
        "tool": "restore_dashboard",
        "arguments": { "project": project, "slug": slug, "version": version, "base_version": head },
    })
}

/// The command and the MCP call that verify the version a write made: of that version, never of
/// whatever is current when it is run, which another writer may have changed since.
fn verify_of(project: &str, slug: &str, version: Option<u64>) -> (String, Value) {
    let at = version.map(|n| format!(" --version {n}")).unwrap_or_default();
    let mut arguments = json!({ "project": project, "slug": slug });
    if let Some(n) = version {
        arguments["version"] = json!(n);
    }
    (format!("infr dashboard verify {} {}{at}", sh(project), sh(slug)), json!({ "tool": "verify_dashboard", "arguments": arguments }))
}

/// The precondition of a change: `base_version`, or `new`; never both, never neither.
fn base_of(a: &Args) -> Result<Option<u64>, Refusal> {
    match (a.opt_u64("base_version")?, a.flag("new")?) {
        (Some(_), true) => Err(Refusal::usage("give base_version or new, not both")),
        (None, false) => Err(Refusal::usage("give base_version, the version the change was made from as read, or new to make it: infr never guesses a version")),
        (base, _) => Ok(base),
    }
}

fn precondition(base: Option<u64>) -> (&'static str, String) {
    match base {
        Some(n) => ("if-match", format!("\"{n}\"")),
        None => ("if-none-match", "*".into()),
    }
}

const JSON: (&str, &str) = ("content-type", "application/json");

/// The refusal, with its answer: the server's body, `status` and `exit`, each problem's place in
/// `text` when it is given, and lines to say under it (`said`) and after it (`then`).
fn told(r: Refusal, text: Option<&str>, said: Vec<String>, then: Vec<String>, more: Value) -> Refusal {
    let mut v = r.to_json();
    if let Some(problems) = v.get_mut("problems").and_then(Value::as_array_mut) {
        for p in problems.iter_mut() {
            if let (Some(text), Some(at)) = (text, p["at"].as_str())
                && let Some((line, column)) = crate::diff::position(text, at)
            {
                p["line"] = json!(line);
                p["column"] = json!(column);
            }
        }
    }
    if let (Some(o), Some(m)) = (v.as_object_mut(), more.as_object()) {
        o.extend(m.clone());
    }
    v["said"] = json!(said);
    v["then"] = json!(then);
    Refusal { answer: Some(Box::new(v)), ..r }
}

/// Whether an answer is a refusal's (it has a status that is not 0).
fn is_refusal(v: &Value) -> bool {
    v["exit"].as_u64().is_some_and(|e| e != 0)
}

/// A refusal's answer in words, on standard error: the server's after its status, each problem
/// at its pointer with its line and column, then what `said` and `then` hold.
fn refusal_text(v: &Value) -> Text {
    let error = v["error"].as_str().unwrap_or("");
    let mut out = match v["status"].as_u64() {
        Some(status) => {
            let class = match status {
                422 => "not taken",
                412 => "stale",
                409 => "conflict",
                400..=499 => "refused",
                _ => "not now",
            };
            format!("infr: {class} ({status}): {error}\n")
        }
        None => format!("infr: {error}\n"),
    };
    for p in v["problems"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let place = match (p["line"].as_u64(), p["column"].as_u64()) {
            (Some(l), Some(c)) => format!(" (line {l}, column {c})"),
            _ => String::new(),
        };
        out.push_str(&format!("  {}  {}{place}\n", p["at"].as_str().unwrap_or(""), p["why"].as_str().unwrap_or("")));
    }
    for s in v["said"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str) {
        out.push_str(&format!("  {s}\n"));
    }
    for s in v["then"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str) {
        out.push_str(&format!("{s}\n"));
    }
    Text::err(out)
}

/// A 403's words, and what scope the work needs: `what` is "a project", "an ingest token".
fn needs_admin(r: Refusal, what: &str) -> Refusal {
    if r.http != Some(403) {
        return r;
    }
    let has = r.body.as_deref().and_then(|b| b["scope"].as_str()).map(str::to_string);
    let Some(has) = has else { return r };
    let line = format!("{what} needs a token of scope admin, and this one's is {has}: the owner's token, or one made on the server's machine with infr-server api-token --name NAME --scope admin --to FILE");
    told(r, None, vec![line], Vec::new(), Value::Null)
}

/// The newest version of a document's history, as `{ version, author, note, at_ns }`, and the
/// line that says it; none when the history is not read.
fn newest(c: &Client, history: &str) -> Option<(Value, String)> {
    let v = c.get_json(&format!("{history}?limit=1")).ok()?;
    let x = v["versions"].as_array()?.first()?.clone();
    let note = x["note"].as_str().filter(|n| !n.is_empty()).map(|n| format!(": {n}")).unwrap_or_default();
    let line = format!("version {} is by {}, {}{note}", x["version"], x["author"].as_str().unwrap_or("?"), utc(x["at_ns"].as_u64().unwrap_or(0)));
    let kept = json!({ "version": x["version"], "author": x["author"], "note": x["note"], "at_ns": x["at_ns"] });
    Some((kept, line))
}

/// A 412: the server's words, then who wrote the version that is current and when, then `then`
/// with the current version put in it. Nothing is sent again.
fn stale(c: &Client, r: Refusal, history: &str, then: impl Fn(Option<u64>) -> String) -> Refusal {
    let found = newest(c, history);
    let current = r.current().and_then(Value::as_u64).or_else(|| found.as_ref().and_then(|(k, _)| k["version"].as_u64()));
    let (kept, said) = match found {
        Some((k, line)) => (k, vec![line]),
        None => (Value::Null, Vec::new()),
    };
    told(r, None, said, vec![then(current)], json!({ "current_version": kept }))
}

fn file_of(a: &Args) -> Result<Option<&str>, Refusal> {
    a.opt_str("file")
}

// ---- dashboard check ----

/// `POST /v1/check/dashboard?project=P` of the text as it is.
fn check(c: &Client, project: &str, document: &str) -> Result<Answer, Refusal> {
    c.send("POST", &client::path(&["v1", "check", "dashboard"], &[("project", project)]), &[JSON], Some(document.as_bytes()))
}

/// Args: `project`, `document`, `file`. Answers `{ ok: true, project, file, project_version,
/// schema, problems: [] }`; a document with problems is refused with status 1, each problem at
/// its pointer, line and column.
pub fn check_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, document) = (a.str("project")?, a.str("document")?);
    let file = file_of(a)?.unwrap_or("the document");
    let answer = check(c, project, document)?;
    if answer.status == 422 {
        return Err(told(Refusal::from_answer(&answer), Some(document), Vec::new(), Vec::new(), json!({ "ok": false, "project": project, "file": file })));
    }
    let v = answer.ok()?.json()?;
    Ok(json!({ "ok": true, "project": project, "file": file, "project_version": v["project_version"], "schema": v["schema"], "problems": [] }))
}

pub fn check_dashboard_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    Text::out(format!("{} is taken: checked against {} at project version {}\n", v["file"].as_str().unwrap_or(""), v["project"].as_str().unwrap_or(""), v["project_version"]))
}

// ---- dashboard put ----

/// Args: `project`, `slug`, `document`, `file`, `base_version` or `new`, `note`. Answers `{
/// project, slug, file, version, previous, created, note, sent, unchanged, restore, verify }`:
/// `restore` is the command and the MCP call that restore `previous` (null for a new one), and
/// `verify` the command that asks every panel as the page does. A file that is the current
/// version byte for byte is not sent: `{ unchanged: true, sent: false, version }`.
pub fn put_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug, document) = (a.str("project")?, a.str("slug")?, a.str("document")?);
    let note = a.opt_str("note")?.unwrap_or("").trim();
    let base = base_of(a)?;
    if note.is_empty() {
        return Err(Refusal::usage("give a note that says why the change is made: it is kept with the version, for whoever reads the history"));
    }
    let given = file_of(a)?;
    let file = given.unwrap_or("the document");
    let here = client::path(&["v1", "projects", project, "dashboards", slug], &[]);
    let answer = |version: Value, previous: Option<u64>, sent: bool, unchanged: bool| {
        let (verify, verify_call) = verify_of(project, slug, version.as_u64());
        json!({
            "project": project, "slug": slug, "file": file, "version": version, "previous": previous,
            "created": previous.is_none() && !unchanged, "note": note, "sent": sent, "unchanged": unchanged,
            "restore": match (previous, version.as_u64()) { (Some(p), Some(v)) if !unchanged => restore_call(project, slug, p, v), _ => Value::Null },
            "verify": verify, "verify_call": verify_call,
        })
    };
    if let Some(b) = base {
        let head = c.get(&here)?;
        if head.status != 404 {
            let head = head.ok()?;
            if head.version() == Some(b) && head.text().ok() == Some(document) {
                return Ok(answer(json!(b), Some(b), false, true));
            }
        }
    }
    let checked = check(c, project, document)?;
    if checked.status == 422 {
        let then = format!("nothing was written: fix each problem in {file}, then put it again");
        return Err(told(Refusal::from_answer(&checked), Some(document), Vec::new(), vec![then], Value::Null));
    }
    checked.ok()?.json()?;
    let (h, value) = precondition(base);
    let put = c.send("PUT", &client::path(&["v1", "projects", project, "dashboards", slug], &[("note", note)]), &[(h, &value), JSON], Some(document.as_bytes()))?;
    match put.status {
        200..=299 => {
            let v = put.json()?;
            Ok(answer(v["version"].clone(), base, true, v["unchanged"] == true))
        }
        412 => Err(stale(c, Refusal::from_answer(&put), &format!("{here}/versions"), |current| {
            let on = current.map(|n| format!("version {n}")).unwrap_or_else(|| "the current version".into());
            match given {
                Some(f) => format!("nothing was written: infr dashboard diff {} {} {} shows what the file would change on {on}", sh(project), sh(slug), sh(f)),
                None => {
                    format!("nothing was written: read {on} again, and make the change on it")
                }
            }
        })),
        422 => Err(told(Refusal::from_answer(&put), Some(document), Vec::new(), vec![format!("nothing was written: fix each problem in {file}, then put it again")], Value::Null)),
        _ => Err(Refusal::from_answer(&put)),
    }
}

pub fn put_dashboard_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    let (project, slug) = (v["project"].as_str().unwrap_or(""), v["slug"].as_str().unwrap_or(""));
    if v["unchanged"] == true {
        return Text::out(match v["sent"] == true {
            false => format!("nothing was written: {} is version {} of {slug} in {project}, byte for byte\n", v["file"].as_str().unwrap_or(""), v["version"]),
            true => format!("nothing was written: version {} of {slug} in {project} holds this text already\n", v["version"]),
        });
    }
    let first = match v["restore"]["command"].as_str() {
        Some(undo) => format!("version {} of {slug} in {project} (was {}); undo: {undo}", v["version"], v["previous"]),
        None => format!("version {} of {slug} in {project}, made new: there is no version before it to restore", v["version"]),
    };
    Text::out(format!("{first}\nnext: {}, which asks every panel as the page does\n", v["verify"].as_str().unwrap_or("")))
}

// ---- dashboard restore ----

/// Args: `project`, `slug`, `version` (the one to restore), `base_version` (the current one, as
/// read). Answers `{ project, slug, version, restored, previous, unchanged, restore }`: the
/// version made, the one restored, the one it was made on, and how to undo it.
pub fn restore_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug, n) = (a.str("project")?, a.str("slug")?, a.u64("version")?);
    let base = a.opt_u64("base_version")?.ok_or_else(|| Refusal::usage("give base_version, the dashboard's current version as read: infr never guesses a version"))?;
    let here = client::path(&["v1", "projects", project, "dashboards", slug], &[]);
    let (h, value) = precondition(Some(base));
    let sent = c.send("POST", &client::path(&["v1", "projects", project, "dashboards", slug, "versions", &n.to_string(), "restore"], &[]), &[(h, &value)], None)?;
    match sent.status {
        200..=299 => {
            let v = sent.json()?;
            let unchanged = v["unchanged"] == true;
            // The server says what undoes it: restoring the version it was made on, or, when that
            // was the dashboard's removal, removing it again, which no infr command does.
            let removal = v["undo"]["method"] == "DELETE";
            let restore = match v["version"].as_u64() {
                Some(made) if !unchanged && !removal => restore_call(project, slug, base, made),
                _ => Value::Null,
            };
            let remove = if removal && !unchanged { json!({ "method": "DELETE", "path": v["undo"]["path"], "if_match": v["undo"]["if_match"] }) } else { Value::Null };
            let (verify, verify_call) = verify_of(project, slug, v["version"].as_u64());
            Ok(json!({ "project": project, "slug": slug, "version": v["version"], "restored": n, "previous": base, "unchanged": unchanged, "restore": restore, "remove": remove, "verify": verify, "verify_call": verify_call }))
        }
        // Stale: the version now current is one the caller has not read. It is said, with how to
        // read it, and no ready-made restore on it is offered: that would write over a change unread.
        412 => Err(stale(c, Refusal::from_answer(&sent), &format!("{here}/versions"), |current| match current {
            Some(cur) => format!("nothing was written: version {cur} is current, made since version {base} was read: read it first (infr dashboard get {p} {s} --version {cur}, or infr dashboard history {p} {s}), and restore on it only if it should still be undone", p = sh(project), s = sh(slug)),
            None => format!("nothing was written: read the dashboard's history again first (infr dashboard history {} {})", sh(project), sh(slug)),
        })),
        _ => Err(Refusal::from_answer(&sent)),
    }
}

pub fn restore_dashboard_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    let (project, slug) = (v["project"].as_str().unwrap_or(""), v["slug"].as_str().unwrap_or(""));
    if v["unchanged"] == true {
        return Text::out(format!("nothing was written: version {} of {slug} in {project} is version {}'s text already\n", v["version"], v["restored"]));
    }
    let undo = match (v["restore"]["command"].as_str(), v["remove"]["path"].as_str()) {
        (Some(command), _) => command.to_string(),
        (None, Some(path)) => format!("version {} was its removal, so removing it again undoes this: DELETE {path} with If-Match: \"{}\", which no infr command sends", v["previous"], v["remove"]["if_match"]),
        (None, None) => "not known: read the dashboard's history".into(),
    };
    Text::out(format!("version {} of {slug} in {project}, restored from version {} (was {}); undo: {undo}\n", v["version"], v["restored"], v["previous"]))
}

// ---- generate ----

/// The server's word for a generate answer whose write is this request's own
/// (`api_projects.rs`'s `Ran::answer`): false for another call's run given again.
const MADE_HERE: &str = "made_by_this_call";

/// `POST /v1/projects/{p}/generate`. Args: `project`; the times, sent as the window when one is
/// given, else the server reads the hour before its V. A held address (`at`) sends its project
/// version (`project_version`), and its dashboard and that one's version (`landing` and
/// `landing_version`): the server writes only on those, and else refuses with 409 and what is
/// current. Answers the server's answer as it is, with `project`, and, when this call wrote,
/// `undo`: the command and call that restore the version before, which is the one written on
/// (a version is always its base's next), from the answer alone. A write of another call has
/// no undo here (`undo_why` says so). Nothing written because the evidence was not enough is
/// status 1, with the server's words.
pub fn generate(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let project = a.str("project")?;
    let timed = ["at", "from", "to", "last", "k"].iter().any(|n| a.get(n).is_some());
    let mut query: Vec<(&str, String)> = Vec::new();
    if timed {
        let w = ops::window(c, a, project)?;
        query = vec![("from", w.from.to_string()), ("to", w.to.to_string()), ("k", w.k.to_string())];
        if a.get("at").is_some() {
            query.extend(w.project_version.map(|v| ("project_version", v.to_string())));
            query.extend(w.dashboard.clone().map(|d| ("landing", d)));
            query.extend(w.dashboard_version.map(|v| ("landing_version", v.to_string())));
        }
    }
    let query: Vec<(&str, &str)> = query.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let send = |query: &[(&str, &str)]| c.send("POST", &client::path(&["v1", "projects", project, "generate"], query), &[], None);
    let mut sent = send(&query)?;
    // Creation can cache the empty starter for a minute. If exports arrived
    // since that answer, ask once at the new cut, still on the same starter.
    if !timed && sent.status == 200 {
        let first = sent.json()?;
        if first["version"] == 1 && first["none"].is_string()
            && let Some(previous) = first["k"].as_u64()
        {
            let frame = ops::window(c, a, project)?;
            if frame.k > previous {
                sent = send(&[("from", &frame.from.to_string()), ("to", &frame.to.to_string()),
                    ("k", &frame.k.to_string()), ("landing_version", "1")])?;
            }
        }
    }
    if sent.status == 409 {
        let r = Refusal::from_answer(&sent);
        // The held address's versions are not what is current: nothing was written.
        if r.body.as_deref().is_some_and(|b| b.get("project_version").is_some() && b.get("landing").is_some()) {
            let then = format!("nothing was written: read the project and its landing again (infr discover {p}, infr dashboard get {p} SLUG), and generate at an address of their versions", p = sh(project));
            return Err(told(r, None, Vec::new(), vec![then], Value::Null));
        }
        return Err(r);
    }
    let mut v = sent.ok()?.json()?;
    v["project"] = json!(project);
    v["undo"] = Value::Null;
    v["undo_why"] = Value::Null;
    if let Some(why) = v["none"].as_str().map(str::to_string) {
        return Err(Refusal::with_answer(Exit::NotTaken, format!("nothing was written: {why}"), v));
    }
    if v["unchanged"] != true {
        let slug = v["landing"].as_str().unwrap_or("").to_string();
        match (v[MADE_HERE].as_bool(), v["version"].as_u64()) {
            (Some(false), _) => v["undo_why"] = json!("another call of generate wrote this version, not this one: it is not this call's to undo; read the landing's history to see it"),
            (_, Some(made)) if made > 1 => v["undo"] = restore_call(project, &slug, made - 1, made),
            (_, Some(_)) => v["undo_why"] = json!("it is the landing's first version: there is none before it to restore"),
            (_, None) => v["undo_why"] = json!(format!("the server named no version written: read the landing's history to see it (infr dashboard history {} {})", sh(project), sh(&slug))),
        }
    }
    Ok(v)
}

pub fn generate_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    let (project, landing) = (v["project"].as_str().unwrap_or(""), v["landing"].as_str().unwrap_or(""));
    let mut out = if let Some(why) = v["none"].as_str() {
        format!("nothing was written: {}. The landing {landing} stays at version {}\n", why.trim_end_matches('.'), v["version"])
    } else if v["unchanged"] == true {
        format!("nothing was written: what the project sent makes no panel the landing lacks: the landing {landing} is kept as it is, at version {}\n", v["version"])
    } else if v[MADE_HERE] == false {
        format!("version {} of the landing {landing} in {project} was written by another call of generate, from what the project sent from {} to {}, at K {}: {}\n", v["version"], utc(v["from"].as_u64().unwrap_or(0)), utc(v["to"].as_u64().unwrap_or(0)), v["k"], count(v["panels"].as_u64().unwrap_or(0), "panel", "panels"))
    } else {
        format!("version {} of the landing {landing} in {project} was written from what the project sent from {} to {}, at K {}: {}\n", v["version"], utc(v["from"].as_u64().unwrap_or(0)), utc(v["to"].as_u64().unwrap_or(0)), v["k"], count(v["panels"].as_u64().unwrap_or(0), "panel", "panels"))
    };
    for l in v["left_out"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str) {
        out.push_str(&format!("left out: {l}\n"));
    }
    match (v["undo"]["command"].as_str(), v["undo_why"].as_str()) {
        (Some(undo), _) => out.push_str(&format!("undo: {undo}\n")),
        (None, Some(why)) => out.push_str(&format!("no undo: {why}\n")),
        (None, None) => {}
    }
    Text::out(out)
}

// ---- project put ----

/// Args: `name`, `document`, `file`, `base_version` or `new`, and `note`, which is optional.
/// Checked first (`POST /v1/check/project`); then `PUT /v1/projects/{name}`. Answers `{ name,
/// version, previous, created, unchanged, starter, generated }`, `starter` and `generated` as the
/// server says them for a project made new. It needs the scope admin.
pub fn put_project(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (name, document) = (a.str("name")?, a.str("document")?);
    let base = base_of(a)?;
    let file = file_of(a)?.unwrap_or("the document");
    let note = a.opt_str("note")?.unwrap_or("").trim();
    let fix = || vec![format!("nothing was written: fix each problem in {file}, then put it again")];
    let checked = c.send("POST", &client::path(&["v1", "check", "project"], &[]), &[JSON], Some(document.as_bytes()))?;
    if checked.status == 422 {
        return Err(told(Refusal::from_answer(&checked), Some(document), Vec::new(), fix(), Value::Null));
    }
    checked.ok()?.json()?;
    let query: Vec<(&str, &str)> = if note.is_empty() { Vec::new() } else { vec![("note", note)] };
    let (h, value) = precondition(base);
    let put = c.send("PUT", &client::path(&["v1", "projects", name], &query), &[(h, &value), JSON], Some(document.as_bytes()))?;
    match put.status {
        200..=299 => {
            let v = put.json()?;
            Ok(json!({ "name": name, "version": v["version"], "previous": base, "created": base.is_none(), "unchanged": v["unchanged"] == true, "starter": v["starter"], "generated": v["generated"] }))
        }
        412 => Err(stale(c, Refusal::from_answer(&put), &client::path(&["v1", "projects", name, "versions"], &[]), |current| match current {
            Some(n) => format!("nothing was written: make the change on version {n}"),
            None => "nothing was written: read the project again".into(),
        })),
        422 => Err(told(Refusal::from_answer(&put), Some(document), Vec::new(), fix(), Value::Null)),
        _ => Err(needs_admin(Refusal::from_answer(&put), "a project")),
    }
}

pub fn put_project_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    let name = v["name"].as_str().unwrap_or("");
    if v["unchanged"] == true {
        return Text::out(format!("nothing was written: version {} of the project {name} holds this text already\n", v["version"]));
    }
    if v["created"] != true {
        return Text::out(format!("version {} of the project {name} (was {})\n", v["version"], v["previous"]));
    }
    let mut out = format!("version {} of the project {name}, made new, with its landing {}\n", v["version"], v["starter"].as_str().unwrap_or("?"));
    let g = &v["generated"];
    if let Some(n) = g["version"].as_u64() {
        out.push_str(&format!("the generator wrote version {n} of it from what the project sent: {}\n", count(g["panels"].as_u64().unwrap_or(0), "panel", "panels")));
    } else if let Some(why) = g["none"].as_str() {
        out.push_str(&format!("the generator wrote nothing yet: {why}\n"));
    }
    Text::out(out)
}

// ---- token make ----

/// A private file beside `to`, made new with mode 600, that the token is written to before it is
/// published at `to`: `DIR/.NAME.infr-PID-N`.
fn staged_beside(to: &std::path::Path) -> Result<(std::path::PathBuf, std::fs::File), Refusal> {
    let dir = match to.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let base = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "token".into());
    for n in 0..100u32 {
        let path = dir.join(format!(".{base}.infr-{}-{n}", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(Refusal::usage(format!("{} is not made: {e}: the private file beside it, where the token is put first, could not be made, so nothing was made", to.display()))),
        }
    }
    Err(Refusal::usage(format!("no private file could be made beside {}, so nothing was made", to.display())))
}

/// Args: `project`, `name`, `to` (the file the token is written to, new, mode 600). Before the
/// token is asked for, `to` must not be there, and a private file beside it is made; the token
/// is written there and synced, then published at `to` by a link that never replaces a file,
/// and the private name removed. Nothing is ever left at `to` but the whole token. When the server
/// has made the token and it cannot be published, the words say so, and how to recover: revoke
/// it and make it again. Answers `{ project, name, sender, scope, to }`: never the token.
pub fn make_token(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, name, to) = (a.str("project")?, a.str("name")?, a.str("to")?);
    let path = std::path::Path::new(to);
    if path.symlink_metadata().is_ok() {
        return Err(Refusal::usage(format!("{to} is there already: a token is written to a new file only, so nothing was made")));
    }
    let (staged, mut f) = staged_beside(path)?;
    let gone = || _ = std::fs::remove_file(&staged);
    let body = json!({ "name": name }).to_string();
    let answer = match c.send("POST", &client::path(&["v1", "projects", project, "tokens"], &[]), &[JSON], Some(body.as_bytes())) {
        Ok(a) => a,
        Err(r) => {
            gone();
            return Err(r);
        }
    };
    if !(200..300).contains(&answer.status) {
        gone();
        return Err(needs_admin(Refusal::from_answer(&answer), "an ingest token"));
    }
    // Made: from here on, a failure leaves a token alive on the server, and says how to recover.
    let made = |exit: Exit, sender: &str, what: String| {
        let sender = if sender.is_empty() { String::new() } else { format!("?sender={}", client::encode(sender)) };
        Refusal::new(exit, format!("the server made the ingest token {name}, and {what}: nothing is at {to}. Revoke it (DELETE /v1/projects/{project}/tokens/{name}{sender}) and make it again"))
    };
    let v = match answer.json() {
        Ok(v) => v,
        Err(r) => {
            gone();
            return Err(made(Exit::Refused, "", format!("its answer could not be read ({})", r.error)));
        }
    };
    let Some(token) = v["token"].as_str() else {
        gone();
        return Err(made(Exit::Refused, v["sender"].as_str().unwrap_or(""), "gave no token back".into()));
    };
    // Registered with the scrubber before anything else is done with the answer, so no output can
    // hold it.
    client::register_secret(token);
    let sender = v["sender"].as_str().unwrap_or("").to_string();
    if let Err(e) = f.write_all(format!("{token}\n").as_bytes()).and_then(|()| f.sync_all()) {
        gone();
        return Err(made(Exit::Usage, &sender, format!("it was not written whole ({e})")));
    }
    drop(f);
    // Published with no replacing: a file put at `to` meanwhile is kept, and this one is not.
    let published = std::fs::hard_link(&staged, path);
    gone();
    if let Err(e) = published {
        let what = if e.kind() == std::io::ErrorKind::AlreadyExists { format!("a file was put at {to} meanwhile, which is kept as it is") } else { format!("it was not published at {to} ({e})") };
        return Err(made(Exit::Usage, &sender, what));
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(json!({ "project": v["project"].as_str().unwrap_or(project), "name": v["name"].as_str().unwrap_or(name), "sender": sender, "scope": v["scope"], "to": to }))
}

pub fn make_token_text(v: &Value) -> Text {
    if is_refusal(v) {
        return refusal_text(v);
    }
    Text::out(format!("made the ingest token {} of {}, sender {}, written to {}, which only you can read\n", v["name"].as_str().unwrap_or(""), v["project"].as_str().unwrap_or(""), v["sender"].as_str().unwrap_or(""), v["to"].as_str().unwrap_or("")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_a_shell_reads_as_they_are() {
        assert_eq!(sh("ai-copy"), "ai-copy");
        assert_eq!(sh("/tmp/o.json"), "/tmp/o.json");
        assert_eq!(sh("my file.json"), "'my file.json'");
        assert_eq!(sh("it's"), r"'it'\''s'");
    }

    #[test]
    fn a_refusal_says_each_problem_where_it_is() {
        let text = "{\n  \"panels\": [ { \"fn\": \"rates\" } ]\n}\n";
        let mut r = Refusal::new(Exit::NotTaken, "the dashboard is not taken: 1 problem, each said at its JSON pointer");
        r.http = Some(422);
        r.body = Some(Box::new(json!({ "error": r.error, "problems": [{ "at": "/panels/0/fn", "why": "not rates" }, { "at": "/", "why": "whole" }] })));
        let told = told(r, Some(text), vec!["said".into()], vec!["then".into()], Value::Null);
        let v = told.answer.unwrap();
        assert_eq!(refusal_text(&v).stderr, "infr: not taken (422): the dashboard is not taken: 1 problem, each said at its JSON pointer\n  /panels/0/fn  not rates (line 2, column 23)\n  /  whole\n  said\nthen\n");
        assert_eq!((v["status"].clone(), v["exit"].clone()), (json!(422), json!(1)));
    }
}
