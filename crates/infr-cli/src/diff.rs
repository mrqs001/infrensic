//! `infr dashboard diff P SLUG FILE` shows what saving the file changes.
//! Args: `project`, `slug`, `document` (the file's text), `file`.
//!
//! The file is compared with the dashboard's current version (`GET …/dashboards/{slug}`):
//! - **byte for byte equal** says so: putting it would write nothing;
//! - else **by panel**, each known by its `id`: added, removed, moved (`grid` x or y), resized
//!   (`grid` w or h), and for a changed panel each field that differs, by JSON pointer; then the
//!   order of the panels, when only that changed; then every other field of the document, by
//!   pointer. Each is `+`, `-` or `~`. The JSON is compared as written: key order and spacing are
//!   not changes, and a number is its value as written in decimal, so `1e0` is `1` and `0.0` is
//!   `0`, while `9007199254740993` is not `9007199254740992`;
//! - and **the text, line by line**: a unified diff of the two texts, which shows what the
//!   comparison by value does not, such as spacing, key order and number spelling.
//!
//! Answers `{ project, slug, version, file, same_bytes, same, changes: [ { op, what, at, panel?,
//! type?, was?, now? } ], text_diff: [lines], text_lines_differ }`. `what` is `added`, `removed`,
//! `moved`, `resized`, `field` or `order`; `at` is the pointer in the file (in the kept version
//! for what was removed). A file that is not JSON is refused with status 1, at its line and
//! column.
//!
//! The JSON reader here keeps every value's place in the text and each number's spelling, so
//! `write.rs` says a problem's line and column with it ([`position`]).

use serde_json::{Value, json};

use crate::client::{self, Client, Exit, Problem, Refusal};
use crate::ops::Args;
use crate::out::Text;

// ---- JSON as written: each value with its place, each number as spelled. ----

/// A JSON value as written, at its byte offset in the text.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub at: usize,
    pub v: J,
}

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    /// The number as written.
    Num(String),
    Str(String),
    Arr(Vec<Node>),
    /// The members in the order written; a repeated key is read as its last, as JSON readers do.
    Obj(Vec<(String, Node)>),
}

/// Why a text is not JSON, and the byte offset where it stops being so.
#[derive(Clone, Debug, PartialEq)]
pub struct NotJson {
    pub why: String,
    pub at: usize,
}

struct Reader<'t> {
    text: &'t str,
    b: &'t [u8],
    i: usize,
    depth: usize,
}

/// The deepest nesting read: well past any dashboard, and short of the stack's end.
const MAX_DEPTH: usize = 256;

impl<'t> Reader<'t> {
    fn fail<T>(&self, why: impl Into<String>) -> Result<T, NotJson> {
        Err(NotJson { why: why.into(), at: self.i })
    }

    fn space(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Result<Node, NotJson> {
        self.space();
        let at = self.i;
        let Some(&c) = self.b.get(self.i) else {
            return self.fail("the text ends where a value was expected");
        };
        let v = match c {
            b'{' => {
                self.enter()?;
                self.i += 1;
                let mut members = Vec::new();
                self.space();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                } else {
                    loop {
                        self.space();
                        if self.b.get(self.i) != Some(&b'"') {
                            return self.fail("a key, in double quotes, was expected");
                        }
                        let key = self.string()?;
                        self.space();
                        if self.b.get(self.i) != Some(&b':') {
                            return self.fail("a colon after the key was expected");
                        }
                        self.i += 1;
                        let value = self.value()?;
                        members.push((key, value));
                        self.space();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b'}') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.fail("a comma or a closing brace was expected"),
                        }
                    }
                }
                self.depth -= 1;
                J::Obj(members)
            }
            b'[' => {
                self.enter()?;
                self.i += 1;
                let mut items = Vec::new();
                self.space();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                } else {
                    loop {
                        items.push(self.value()?);
                        self.space();
                        match self.b.get(self.i) {
                            Some(b',') => self.i += 1,
                            Some(b']') => {
                                self.i += 1;
                                break;
                            }
                            _ => return self.fail("a comma or a closing bracket was expected"),
                        }
                    }
                }
                self.depth -= 1;
                J::Arr(items)
            }
            b'"' => J::Str(self.string()?),
            b't' => self.word("true", J::Bool(true))?,
            b'f' => self.word("false", J::Bool(false))?,
            b'n' => self.word("null", J::Null)?,
            b'-' | b'0'..=b'9' => J::Num(self.number()?),
            _ => return self.fail("a value was expected"),
        };
        Ok(Node { at, v })
    }

    fn enter(&mut self) -> Result<(), NotJson> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { self.fail(format!("it is nested deeper than {MAX_DEPTH}")) } else { Ok(()) }
    }

    fn word(&mut self, w: &str, v: J) -> Result<J, NotJson> {
        if self.text[self.i..].starts_with(w) {
            self.i += w.len();
            Ok(v)
        } else {
            self.fail("a value was expected")
        }
    }

    fn number(&mut self) -> Result<String, NotJson> {
        let start = self.i;
        let digits = |r: &mut Reader| {
            let s = r.i;
            while r.i < r.b.len() && r.b[r.i].is_ascii_digit() {
                r.i += 1;
            }
            r.i - s
        };
        if self.b[self.i] == b'-' {
            self.i += 1;
        }
        match self.b.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => _ = digits(self),
            _ => return self.fail("a digit was expected"),
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            if digits(self) == 0 {
                return self.fail("a digit after the decimal point was expected");
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return self.fail("a digit of the exponent was expected");
            }
        }
        Ok(self.text[start..self.i].to_string())
    }

    /// A string: its extent found here, its escapes read by serde_json.
    fn string(&mut self) -> Result<String, NotJson> {
        let start = self.i;
        self.i += 1;
        loop {
            match self.b.get(self.i) {
                None => return self.fail("the text ends inside a string"),
                Some(b'"') => break,
                Some(b'\\') => self.i += 2,
                Some(c) if *c < 0x20 => {
                    return self.fail("a control character in a string is written escaped");
                }
                Some(_) => self.i += 1,
            }
        }
        self.i += 1;
        serde_json::from_str::<String>(&self.text[start..self.i]).map_err(|_| NotJson { why: "a string's escape is not one JSON has".into(), at: start })
    }
}

/// The text as JSON, every value with its place.
pub fn parse(text: &str) -> Result<Node, NotJson> {
    let mut r = Reader { text, b: text.as_bytes(), i: 0, depth: 0 };
    if text.starts_with('\u{feff}') {
        r.i = 3;
    }
    let root = r.value()?;
    r.space();
    if r.i < r.b.len() {
        return r.fail("there is more after the document's end");
    }
    Ok(root)
}

/// A byte offset as a line and a column, both from 1, the column in characters (a tab is one).
pub fn line_column(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let before = &text[..at];
    let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
    let start = before.rfind('\n').map_or(0, |n| n + 1);
    (line, text[start..at].chars().count() + 1)
}

impl Node {
    /// A member of an object, as a JSON reader takes it: the last of a repeated key.
    pub fn member(&self, key: &str) -> Option<&Node> {
        match &self.v {
            J::Obj(m) => m.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The child a pointer's one token names.
    fn child(&self, token: &str) -> Option<&Node> {
        match &self.v {
            J::Obj(_) => self.member(token),
            J::Arr(items) => token.parse::<usize>().ok().filter(|_| token == "0" || !token.starts_with('0')).and_then(|i| items.get(i)),
            _ => None,
        }
    }

    /// The members, each key once: the last of a repeated key, in the place of its first.
    fn members(&self) -> Vec<(&str, &Node)> {
        let J::Obj(m) = &self.v else {
            return Vec::new();
        };
        let mut out: Vec<(&str, &Node)> = Vec::new();
        for (k, v) in m {
            match out.iter_mut().find(|(seen, _)| *seen == k) {
                Some(slot) => slot.1 = v,
                None => out.push((k, v)),
            }
        }
        out
    }

    /// The value as compact JSON, each number as it was written.
    pub fn compact(&self) -> String {
        match &self.v {
            J::Null => "null".into(),
            J::Bool(b) => b.to_string(),
            J::Num(n) => n.clone(),
            J::Str(s) => serde_json::to_string(s).unwrap_or_default(),
            J::Arr(items) => format!("[{}]", items.iter().map(Node::compact).collect::<Vec<_>>().join(",")),
            J::Obj(_) => format!("{{{}}}", self.members().iter().map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), v.compact())).collect::<Vec<_>>().join(",")),
        }
    }

    /// The value as serde_json reads it.
    pub fn value(&self) -> Value {
        serde_json::from_str(&self.compact()).unwrap_or(Value::Null)
    }
}

/// A pointer's tokens, `~1` and `~0` read.
fn tokens(pointer: &str) -> Vec<String> {
    if pointer.is_empty() || pointer == "/" {
        return Vec::new();
    }
    pointer.trim_start_matches('/').split('/').map(|t| t.replace("~1", "/").replace("~0", "~")).collect()
}

fn escape(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

/// Where in the text a problem at `pointer` is to be fixed: the value it names, or, for a
/// member not there, the deepest value on its way that is. None for the whole document, or a
/// text that is not JSON.
pub fn position(text: &str, pointer: &str) -> Option<(usize, usize)> {
    let root = parse(text).ok()?;
    let mut node = &root;
    let mut depth = 0;
    for t in tokens(pointer) {
        match node.child(&t) {
            Some(n) => {
                node = n;
                depth += 1;
            }
            None => break,
        }
    }
    (depth > 0).then(|| line_column(text, node.at))
}

// ---- Values compared as written. ----

/// A number in decimal as written, reduced to its value: (negative, digits with no leading or
/// trailing zero, the power of ten after them). Zero is ("", 0), whatever its sign.
fn decimal(n: &str) -> Option<(bool, String, i64)> {
    let (neg, rest) = match n.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, n),
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(i) => (&rest[..i], rest[i + 1..].parse::<i64>().ok()?),
        None => (rest, 0),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all = format!("{int}{frac}");
    let mut exp = exp.checked_sub(frac.len() as i64)?;
    let lead = all.trim_start_matches('0');
    let digits = lead.trim_end_matches('0');
    if digits.is_empty() {
        return Some((false, String::new(), 0));
    }
    exp = exp.checked_add((lead.len() - digits.len()) as i64)?;
    Some((neg, digits.to_string(), exp))
}

fn same_number(a: &str, b: &str) -> bool {
    a == b || matches!((decimal(a), decimal(b)), (Some(x), Some(y)) if x == y)
}

/// Whether two values are the same as JSON reads them: key order and number spelling aside.
pub fn same(a: &Node, b: &Node) -> bool {
    match (&a.v, &b.v) {
        (J::Num(x), J::Num(y)) => same_number(x, y),
        (J::Arr(x), J::Arr(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (J::Obj(_), J::Obj(_)) => {
            let (x, y) = (a.members(), b.members());
            x.len() == y.len() && x.iter().all(|(k, v)| b.member(k).is_some_and(|w| same(v, w)))
        }
        (x, y) => x == y,
    }
}

/// One change, as `--json` gives it.
fn change(op: &str, what: &str, at: &str, was: Option<Value>, now: Option<Value>) -> Value {
    let mut c = json!({ "op": op, "what": what, "at": at });
    if let Some(w) = was {
        c["was"] = w;
    }
    if let Some(n) = now {
        c["now"] = n;
    }
    c
}

/// Every leaf of `a` and `b` that differs, by pointer, `skip` left out at the top: `+` in `b`
/// alone, `-` in `a` alone, `~` in both and not the same. An array of another length, or a
/// value of another kind, is one `~` whole.
fn fields(a: &Node, b: &Node, at: &str, skip: &[&str], out: &mut Vec<Value>) {
    match (&a.v, &b.v) {
        (J::Obj(_), J::Obj(_)) => {
            for (k, v) in a.members() {
                if skip.contains(&k) {
                    continue;
                }
                let p = format!("{at}/{}", escape(k));
                match b.member(k) {
                    Some(w) => fields(v, w, &p, &[], out),
                    None => out.push(change("-", "field", &p, Some(v.value()), None)),
                }
            }
            for (k, w) in b.members() {
                if !skip.contains(&k) && a.member(k).is_none() {
                    out.push(change("+", "field", &format!("{at}/{}", escape(k)), None, Some(w.value())));
                }
            }
        }
        (J::Arr(x), J::Arr(y)) if x.len() == y.len() => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                fields(v, w, &format!("{at}/{i}"), &[], out);
            }
        }
        _ if same(a, b) => {}
        _ => out.push(change("~", "field", if at.is_empty() { "/" } else { at }, Some(a.value()), Some(b.value()))),
    }
}

fn panel_list(doc: &Node) -> Vec<&Node> {
    match doc.member("panels").map(|p| &p.v) {
        Some(J::Arr(items)) => items.iter().collect(),
        _ => Vec::new(),
    }
}

fn id_of(p: &Node) -> Option<&str> {
    match p.member("id").map(|i| &i.v) {
        Some(J::Str(s)) => Some(s),
        _ => None,
    }
}

fn text_of(p: &Node, key: &str) -> String {
    match p.member(key).map(|i| &i.v) {
        Some(J::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

fn grid(p: &Node, keys: &[&str]) -> Value {
    let g = p.member("grid");
    let mut o = serde_json::Map::new();
    for k in keys {
        o.insert((*k).into(), g.and_then(|g| g.member(k)).map_or(Value::Null, Node::value));
    }
    Value::Object(o)
}

/// The changes from `kept` to `now`, both documents as written: by panel, then the rest.
pub fn changes(kept: &Node, now: &Node) -> Vec<Value> {
    let mut out = Vec::new();
    let (was, is) = (panel_list(kept), panel_list(now));
    let unique = |list: &[&Node]| {
        let ids: Vec<Option<&str>> = list.iter().map(|p| id_of(p)).collect();
        ids.iter().all(Option::is_some) && ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id))
    };
    if !(unique(&was) && unique(&is)) {
        // Panels with no id, or one twice: compared by place, as fields.
        let empty = Node { at: 0, v: J::Arr(Vec::new()) };
        fields(kept.member("panels").unwrap_or(&empty), now.member("panels").unwrap_or(&empty), "/panels", &[], &mut out);
    } else {
        let tag = |c: &mut Value, p: &Node| {
            c["panel"] = json!(id_of(p));
            c["type"] = json!(text_of(p, "type"));
        };
        for (i, p) in is.iter().enumerate() {
            let at = format!("/panels/{i}");
            let id = id_of(p);
            let Some(old) = was.iter().find(|o| id_of(o) == id) else {
                let mut c = change("+", "added", &at, None, Some(grid(p, &["x", "y", "w", "h"])));
                tag(&mut c, p);
                out.push(c);
                continue;
            };
            let (gx, gy) = (grid(old, &["x", "y"]), grid(p, &["x", "y"]));
            if gx != gy {
                let mut c = change("~", "moved", &format!("{at}/grid"), Some(gx), Some(gy));
                tag(&mut c, p);
                out.push(c);
            }
            let (sx, sy) = (grid(old, &["w", "h"]), grid(p, &["w", "h"]));
            if sx != sy {
                let mut c = change("~", "resized", &format!("{at}/grid"), Some(sx), Some(sy));
                tag(&mut c, p);
                out.push(c);
            }
            let mut inner = Vec::new();
            fields(old, p, &at, &["grid"], &mut inner);
            // The grid's other members, if any, as fields.
            if let (Some(a), Some(b)) = (old.member("grid"), p.member("grid")) {
                let mut g = Vec::new();
                fields(a, b, &format!("{at}/grid"), &["x", "y", "w", "h"], &mut g);
                inner.extend(g);
            }
            for mut c in inner {
                tag(&mut c, p);
                out.push(c);
            }
        }
        for (i, p) in was.iter().enumerate() {
            if !is.iter().any(|n| id_of(n) == id_of(p)) {
                let mut c = change("-", "removed", &format!("/panels/{i}"), Some(grid(p, &["x", "y", "w", "h"])), None);
                tag(&mut c, p);
                out.push(c);
            }
        }
        let kept_order: Vec<&str> = was.iter().filter_map(|p| id_of(p)).filter(|id| is.iter().any(|n| id_of(n) == Some(id))).collect();
        let now_order: Vec<&str> = is.iter().filter_map(|p| id_of(p)).filter(|id| was.iter().any(|o| id_of(o) == Some(id))).collect();
        if kept_order != now_order {
            out.push(change("~", "order", "/panels", Some(json!(kept_order)), Some(json!(now_order))));
        }
    }
    fields(kept, now, "", &["panels"], &mut out);
    out
}

// ---- The text, line by line. ----

/// The most cells the line comparison takes before it says the middle changed whole.
const MAX_CELLS: usize = 16_000_000;

/// A unified diff of two texts, three lines of context about each change: `@@ -a,b +c,d @@`,
/// then ` `, `-` and `+` lines. And how many lines differ.
pub fn text_diff(a: &str, b: &str) -> (Vec<String>, usize) {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let pre = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    let post = x[pre..].iter().rev().zip(y[pre..].iter().rev()).take_while(|(p, q)| p == q).count();
    let (mx, my) = (&x[pre..x.len() - post], &y[pre..y.len() - post]);
    // Each line: ' ', '-' or '+', with its numbers in a and b.
    let mut ops: Vec<(char, usize, usize)> = (0..pre).map(|i| (' ', i, i)).collect();
    if mx.len().saturating_mul(my.len()) <= MAX_CELLS {
        let (n, m) = (mx.len(), my.len());
        let mut l = vec![0u32; (n + 1) * (m + 1)];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                l[i * (m + 1) + j] = if mx[i] == my[j] { l[(i + 1) * (m + 1) + j + 1] + 1 } else { l[(i + 1) * (m + 1) + j].max(l[i * (m + 1) + j + 1]) };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && mx[i] == my[j] {
                ops.push((' ', pre + i, pre + j));
                i += 1;
                j += 1;
            } else if i < n && (j == m || l[(i + 1) * (m + 1) + j] >= l[i * (m + 1) + j + 1]) {
                ops.push(('-', pre + i, pre + j));
                i += 1;
            } else {
                ops.push(('+', pre + i, pre + j));
                j += 1;
            }
        }
    } else {
        ops.extend((0..mx.len()).map(|i| ('-', pre + i, pre)));
        ops.extend((0..my.len()).map(|j| ('+', pre + mx.len(), pre + j)));
    }
    ops.extend((0..post).map(|k| (' ', x.len() - post + k, y.len() - post + k)));
    let differ = ops.iter().filter(|o| o.0 != ' ').count();
    let mut out = Vec::new();
    let mut k = 0;
    while k < ops.len() {
        if ops[k].0 == ' ' {
            k += 1;
            continue;
        }
        // A hunk: from 3 lines before this change to 3 after the last change within 6 of it.
        let start = k.saturating_sub(3);
        let mut end = k;
        let mut last = k;
        while end < ops.len() && end <= last + 6 {
            if ops[end].0 != ' ' {
                last = end;
            }
            end += 1;
        }
        let end = (last + 4).min(ops.len());
        let hunk = &ops[start..end];
        let (a_n, b_n) = (hunk.iter().filter(|o| o.0 != '+').count(), hunk.iter().filter(|o| o.0 != '-').count());
        let (a0, b0) = (hunk[0].1 + usize::from(a_n > 0), hunk[0].2 + usize::from(b_n > 0));
        out.push(format!("@@ -{a0},{a_n} +{b0},{b_n} @@"));
        for (op, i, j) in hunk {
            out.push(match op {
                '+' => format!("+{}", y[*j]),
                '-' => format!("-{}", x[*i]),
                _ => format!(" {}", x[*i]),
            });
        }
        k = end;
    }
    if a.ends_with('\n') != b.ends_with('\n') && differ == 0 {
        out.push("\\ the final newline differs".into());
    }
    (out, differ)
}

// ---- The command. ----

/// A text that is not JSON, refused with status 1 at its line and column.
pub fn not_json(file: &str, text: &str, e: &NotJson) -> Refusal {
    let (line, column) = line_column(text, e.at);
    let mut r = Refusal::new(Exit::NotTaken, format!("{file} is not JSON, so it is compared with nothing"));
    r.problems = vec![Problem { at: "/".into(), why: format!("{} (line {line}, column {column})", e.why) }];
    r
}

pub fn diff_dashboard(c: &Client, a: &Args) -> Result<Value, Refusal> {
    let (project, slug, document) = (a.str("project")?, a.str("slug")?, a.str("document")?);
    let file = a.opt_str("file")?.unwrap_or("the document");
    let answer = c.get(&client::path(&["v1", "projects", project, "dashboards", slug], &[]))?.ok()?;
    if !answer.is_json() {
        return Err(answer.json().unwrap_err());
    }
    let kept_text = answer.text()?.to_string();
    let version = answer.version();
    let mut out = json!({ "project": project, "slug": slug, "version": version, "file": file, "same_bytes": kept_text == document });
    if kept_text == document {
        out["same"] = json!(true);
        out["changes"] = json!([]);
        out["text_diff"] = json!([]);
        out["text_lines_differ"] = json!(0);
        return Ok(out);
    }
    let now = parse(document).map_err(|e| not_json(file, document, &e))?;
    let kept = parse(&kept_text).map_err(|e| Refusal::new(Exit::Refused, format!("version {} of {slug} is not JSON as kept: {}", version.map_or("?".into(), |v| v.to_string()), e.why)))?;
    let changes = changes(&kept, &now);
    let (lines, differ) = text_diff(&kept_text, document);
    out["same"] = json!(changes.is_empty());
    out["changes"] = json!(changes);
    out["text_diff"] = json!(lines);
    out["text_lines_differ"] = json!(differ);
    Ok(out)
}

/// Text cut to `n` characters, with `…` when it was longer.
pub fn cut(text: &str, n: usize) -> String {
    if text.chars().count() <= n { text.to_string() } else { format!("{}…", text.chars().take(n - 1).collect::<String>()) }
}

fn shown(v: &Value) -> String {
    cut(&serde_json::to_string(v).unwrap_or_default(), 60)
}

/// The lines of the text diff the text form prints; `--json` gives them all.
const TEXT_LINES: usize = 80;

pub fn diff_dashboard_text(v: &Value) -> Text {
    let (project, slug, file) = (v["project"].as_str().unwrap_or(""), v["slug"].as_str().unwrap_or(""), v["file"].as_str().unwrap_or(""));
    let of = format!("version {} of {slug} in {project}", v["version"]);
    if v["same_bytes"] == true {
        return Text::out(format!("{file} is {of}, byte for byte: putting it would write nothing\n"));
    }
    let changes = v["changes"].as_array().cloned().unwrap_or_default();
    let mut out = String::new();
    if changes.is_empty() {
        out.push_str(&format!("{file} against {of}: the same document, written otherwise: its spacing, key order or number spelling differ\n"));
    } else {
        let panels = |what: &[&str]| {
            let mut ids: Vec<&str> = changes.iter().filter(|c| what.contains(&c["what"].as_str().unwrap_or("")) && c["panel"].is_string()).filter_map(|c| c["panel"].as_str()).collect();
            ids.dedup();
            ids.len() as u64
        };
        let mut said = Vec::new();
        let changed = panels(&["moved", "resized", "field"]);
        if changed > 0 {
            said.push(crate::read::count(changed, "panel changed", "panels changed"));
        }
        for (what, word) in [("added", "added"), ("removed", "removed")] {
            let n = panels(&[what]);
            if n > 0 {
                said.push(format!("{n} {word}"));
            }
        }
        if changes.iter().any(|c| c["what"] == "order") {
            said.push("the panels' order".into());
        }
        let other = changes.iter().filter(|c| c["what"] == "field" && !c["panel"].is_string()).count() as u64;
        if other > 0 {
            said.push(crate::read::count(other, "other field", "other fields"));
        }
        let said = match said.len() {
            1 => said[0].clone(),
            _ => format!("{}, and {}", said[..said.len() - 1].join(", "), said[said.len() - 1]),
        };
        out.push_str(&format!("{file} against {of}: {said}\n"));
        let s = |c: &Value, k: &str| c[k].as_str().unwrap_or("").to_string();
        let g = |c: &Value, side: &str, k: &str| c[side][k].to_string();
        for c in &changes {
            let panel = format!("panel {} ({})", s(c, "panel"), s(c, "type"));
            let line = match c["what"].as_str().unwrap_or("") {
                "added" => format!("+ {panel} at x {}, y {}, {} wide and {} high", g(c, "now", "x"), g(c, "now", "y"), g(c, "now", "w"), g(c, "now", "h")),
                "removed" => format!("- {panel}, which was at x {}, y {}", g(c, "was", "x"), g(c, "was", "y")),
                "moved" => format!("~ {panel} moved from x {}, y {} to x {}, y {}", g(c, "was", "x"), g(c, "was", "y"), g(c, "now", "x"), g(c, "now", "y")),
                "resized" => format!("~ {panel} resized from {} by {} to {} by {}", g(c, "was", "w"), g(c, "was", "h"), g(c, "now", "w"), g(c, "now", "h")),
                "order" => format!("~ the panels' order, was {}, now {}", shown(&c["was"]), shown(&c["now"])),
                _ => {
                    let field = match s(c, "op").as_str() {
                        "+" => format!("+ {}  {}", s(c, "at"), shown(&c["now"])),
                        "-" => format!("- {}  {}", s(c, "at"), shown(&c["was"])),
                        _ => format!("~ {}  {} -> {}", s(c, "at"), shown(&c["was"]), shown(&c["now"])),
                    };
                    if c["panel"].is_string() { format!("~ {panel}: {field}") } else { field }
                }
            };
            out.push_str(&line);
            out.push('\n');
        }
    }
    let lines: Vec<&str> = v["text_diff"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(Value::as_str).collect();
    if !lines.is_empty() {
        out.push_str(&format!("\nthe text, line by line: {} differ\n", crate::read::count(v["text_lines_differ"].as_u64().unwrap_or(0), "line", "lines")));
        for l in lines.iter().take(TEXT_LINES) {
            out.push_str(l);
            out.push('\n');
        }
        if lines.len() > TEXT_LINES {
            out.push_str(&format!("… and {} more lines of it: --json gives it whole\n", lines.len() - TEXT_LINES));
        }
    }
    Text::out(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_spellings_are_kept() {
        let text = "{\n\t\"a\": [1e0, 0.0, 9007199254740993],\n\t\"b\": { \"c\": \"x\\ty\" }\n}\n";
        let root = parse(text).unwrap();
        assert_eq!(root.member("a").unwrap().compact(), "[1e0,0.0,9007199254740993]");
        assert_eq!(position(text, "/a/2"), Some((2, 18)));
        assert_eq!(position(text, "/b/c"), Some((3, 14)));
        // A member not there: the deepest value on its way.
        assert_eq!(position(text, "/b/d/e"), Some((3, 7)));
        assert_eq!(position(text, "/"), None);
        assert_eq!(position("{ oops", "/a"), None);
        assert_eq!(position("{\"a/b\": {\"~\": 1}}", "/a~1b/~0"), Some((1, 15)));
        let e = parse("{\n  \"a\": 1,\n  oops\n}").unwrap_err();
        assert_eq!(line_column("{\n  \"a\": 1,\n  oops\n}", e.at), (3, 3));
        assert!(parse("[1,]").is_err() && parse("01").is_err() && parse("1 2").is_err() && parse("\"\u{1}\"").is_err());
    }

    #[test]
    fn numbers_are_their_values_as_written() {
        for (a, b) in [("1", "1e0"), ("0", "0.0"), ("0", "-0"), ("100", "1E2"), ("1.50", "15e-1"), ("0.001", "1e-3")] {
            assert!(same_number(a, b), "{a} {b}");
        }
        for (a, b) in [("9007199254740993", "9007199254740992"), ("1", "-1"), ("1.5", "15"), ("1e400", "1e401")] {
            assert!(!same_number(a, b), "{a} {b}");
        }
    }

    #[test]
    fn key_order_and_spacing_are_not_changes() {
        let a = parse("{\"x\": 1, \"y\": [1, 2]}").unwrap();
        let b = parse("{ \"y\" : [ 1 , 2.0 ] ,\n\t\"x\" : 1e0 }").unwrap();
        assert!(same(&a, &b));
        assert!(changes(&a, &b).is_empty());
        let c = parse("{\"x\": 1, \"y\": [1, 3], \"z\": null}").unwrap();
        let got = changes(&a, &c);
        assert_eq!(got, vec![json!({ "op": "~", "what": "field", "at": "/y/1", "was": 2, "now": 3 }), json!({ "op": "+", "what": "field", "at": "/z", "now": null })]);
    }

    #[test]
    fn the_text_line_by_line() {
        let (lines, n) = text_diff("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
        assert_eq!(lines, vec!["@@ -1,4 +1,5 @@", " a", "-b", "+B", " c", " d", "+e"]);
        assert_eq!(n, 3);
        assert_eq!(text_diff("a\n", "a\n").0, Vec::<String>::new());
    }
}
