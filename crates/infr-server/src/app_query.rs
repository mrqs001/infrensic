//! Conditions on app rows: `where` and `or` in every app question.
//!
//! A condition names where its key is looked up: `label.k` a point's attribute, `attr.k` a log
//! line's or span's, `resource.k` the resource's, or one of the row's own fields by name. There is
//! no bare key. Operators: `=` `!=`, `=~` `!~` (RE2), `<` `<=` `>` `>=` (the value read as a
//! number), `@` `!@` (an IP address in a CIDR), and a trailing `?` (present and not empty).
//! Regular expressions are anchored for metrics, as PromQL's are, and not for logs and spans, as
//! LogsQL's are not.

use std::collections::BTreeMap;
use std::net::IpAddr;

#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Label(String),
    Attr(String),
    Resource(String),
    Own(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Re,
    NotRe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    Present,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cond {
    pub field: Field,
    pub op: Op,
    pub value: String,
}

/// The row's own fields a table has, and the column or expression each is.
pub fn own_fields(table: &str) -> &'static [(&'static str, &'static str)] {
    match table {
        "app_logs" => &[("service", "service"), ("severity", "severity_text"), ("event_name", "event_name"), ("body", "body"), ("trace_id", "trace_id"), ("span_id", "span_id")],
        "app_spans" => &[("service", "service"), ("name", "name"), ("status", "status_code"), ("kind", "kind"), ("trace_id", "trace_id"), ("span_id", "span_id"), ("duration_ms", "toString(duration_ns / 1e6)")],
        _ => &[("service", "service"), ("__name__", "name")],
    }
}

impl Cond {
    pub fn parse(text: &str, table: &str) -> Result<Cond, String> {
        // Longest operators first, so `!=` is not read as `!` then `=`.
        let ops = [("!~", Op::NotRe), ("=~", Op::Re), ("!=", Op::Ne), ("<=", Op::Le), (">=", Op::Ge), ("!@", Op::NotIn), ("@", Op::In), ("=", Op::Eq), ("<", Op::Lt), (">", Op::Gt)];
        let found = ops.iter().filter_map(|(s, op)| text.find(s).map(|at| (at, s.len(), *op))).min_by_key(|(at, len, _)| (*at, usize::MAX - len));
        // A trailing `?` is presence only where there is no operator: `attr.route=~ab?` is a
        // regular expression, not the presence of a key `route=~ab`.
        let (key, op, value) = match (found, text.strip_suffix('?')) {
            (Some((at, len, op)), _) => (&text[..at], op, &text[at + len..]),
            (None, Some(key)) => (key, Op::Present, ""),
            (None, None) => return Err(format!("{text:?} has no operator: =, !=, =~, !~, <, <=, >, >=, @, !@ or a trailing ?")),
        };
        let field = if let Some(k) = key.strip_prefix("label.") {
            Field::Label(k.into())
        } else if let Some(k) = key.strip_prefix("attr.") {
            Field::Attr(k.into())
        } else if let Some(k) = key.strip_prefix("resource.") {
            Field::Resource(k.into())
        } else if own_fields(table).iter().any(|(f, _)| *f == key) {
            Field::Own(key.into())
        } else {
            return Err(format!("{key:?} is not label.KEY, attr.KEY, resource.KEY or one of {}", own_fields(table).iter().map(|(f, _)| *f).collect::<Vec<_>>().join(", ")));
        };
        // A point has labels and no attributes; a line or a span has attributes and no labels.
        // A condition on the other would match nothing, and say nothing about why.
        match (&field, table) {
            (Field::Attr(k), "app_points") => {
                let own = own_fields(table).iter().map(|(f, _)| *f).collect::<Vec<_>>().join(", ");
                return Err(format!("{text:?}: on metric points, a condition reads label., resource. or one of {own}; attr.{k} is a log line's or a span's attribute, and a point's is label.{k}"));
            }
            (Field::Label(k), "app_logs" | "app_spans") => return Err(format!("label.{k} is a metric point's attribute: a log line's or a span's is attr.{k}")),
            _ => {}
        }
        match op {
            Op::Lt | Op::Le | Op::Gt | Op::Ge if value.trim().parse::<f64>().is_err() => return Err(format!("{text:?} compares with {value:?}, which is not a number")),
            Op::In | Op::NotIn if parse_cidr(value).is_none() => return Err(format!("{text:?}: {value:?} is not a CIDR such as 10.0.0.0/8")),
            Op::Re | Op::NotRe if regex_syntax(value).is_err() => return Err(format!("{text:?}: {value:?} is not a regular expression")),
            _ => {}
        }
        Ok(Cond { field, op, value: value.into() })
    }

    /// The condition as SQL, its values as parameters `{c<n>_…}`.
    pub fn sql(&self, table: &str, n: usize, anchored: bool, params: &mut Vec<(String, String)>) -> String {
        let key = format!("c{n}k");
        let val = format!("c{n}v");
        let column = crate::app_logs::field_sql(&self.field, table, &key, params);
        let mut value = self.value.clone();
        if matches!(self.op, Op::Re | Op::NotRe) && anchored {
            value = format!("^(?:{value})$");
        }
        params.push((val.clone(), value));
        let ip = || {
            let valid = format!("(isIPv4String({column}) OR isIPv6String({column}))");
            // A LowCardinality dictionary always has an empty value. Give the range
            // function a valid address even when ClickHouse evaluates it before the guard.
            format!("{valid} AND isIPAddressInRange(CAST(if({valid}, {column}, '0.0.0.0') AS String), {{{val}:String}})")
        };
        match self.op {
            Op::Eq => format!("{column} = {{{val}:String}}"),
            Op::Ne => format!("{column} != {{{val}:String}}"),
            Op::Re => format!("match({column}, {{{val}:String}})"),
            Op::NotRe => format!("NOT match({column}, {{{val}:String}})"),
            Op::Lt => format!("toFloat64OrNull({column}) < toFloat64({{{val}:String}})"),
            Op::Le => format!("toFloat64OrNull({column}) <= toFloat64({{{val}:String}})"),
            Op::Gt => format!("toFloat64OrNull({column}) > toFloat64({{{val}:String}})"),
            Op::Ge => format!("toFloat64OrNull({column}) >= toFloat64({{{val}:String}})"),
            Op::In => format!("({})", ip()),
            Op::NotIn => format!("NOT ({})", ip()),
            Op::Present => format!("{column} != ''"),
        }
    }

    /// The condition on a row's values, as the SQL has it: for the store in memory.
    pub fn holds(&self, own: &dyn Fn(&str) -> String, labels: &BTreeMap<String, String>, attrs: &BTreeMap<String, String>, resource: &BTreeMap<String, String>, anchored: bool) -> bool {
        let got = match &self.field {
            Field::Label(k) => labels.get(k).cloned().unwrap_or_default(),
            Field::Attr(k) => attrs.get(k).cloned().unwrap_or_default(),
            Field::Resource(k) => resource.get(k).cloned().unwrap_or_default(),
            Field::Own(f) => own(f),
        };
        let number = |s: &str| s.trim().parse::<f64>().ok();
        let compare = |f: fn(f64, f64) -> bool| matches!((number(&got), number(&self.value)), (Some(a), Some(b)) if f(a, b));
        let in_range = || got.parse::<IpAddr>().ok().zip(parse_cidr(&self.value)).is_some_and(|(ip, (net, bits))| in_cidr(ip, net, bits));
        let re = || {
            let pattern = if anchored { format!("^(?:{})$", self.value) } else { self.value.clone() };
            regex_lite_match(&pattern, &got)
        };
        match self.op {
            Op::Eq => got == self.value,
            Op::Ne => got != self.value,
            Op::Re => re(),
            Op::NotRe => !re(),
            Op::Lt => compare(|a, b| a < b),
            Op::Le => compare(|a, b| a <= b),
            Op::Gt => compare(|a, b| a > b),
            Op::Ge => compare(|a, b| a >= b),
            Op::In => in_range(),
            Op::NotIn => !in_range(),
            Op::Present => !got.is_empty(),
        }
    }
}

/// `where` all hold, and at least one `or` when there are any.
pub fn sql_of(table: &str, wheres: &[Cond], ors: &[Cond], anchored: bool, params: &mut Vec<(String, String)>) -> String {
    let mut out = String::new();
    for (i, c) in wheres.iter().enumerate() {
        out.push_str(&format!(" AND {}", c.sql(table, i, anchored, params)));
    }
    if !ors.is_empty() {
        let any: Vec<String> = ors.iter().enumerate().map(|(i, c)| c.sql(table, wheres.len() + i, anchored, params)).collect();
        out.push_str(&format!(" AND ({})", any.join(" OR ")));
    }
    out
}

fn parse_cidr(text: &str) -> Option<(IpAddr, u8)> {
    let (ip, bits) = text.split_once('/')?;
    let ip: IpAddr = ip.parse().ok()?;
    let bits: u8 = bits.parse().ok()?;
    (bits <= if ip.is_ipv4() { 32 } else { 128 }).then_some((ip, bits))
}

fn in_cidr(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => bits == 0 || (u32::from(a) >> (32 - u32::from(bits))) == (u32::from(b) >> (32 - u32::from(bits))),
        (IpAddr::V6(a), IpAddr::V6(b)) => bits == 0 || (u128::from(a) >> (128 - u32::from(bits))) == (u128::from(b) >> (128 - u32::from(bits))),
        _ => false,
    }
}

/// Whether a pattern is one the memory store can match. ClickHouse checks RE2 itself.
fn regex_syntax(pattern: &str) -> Result<(), ()> {
    regex_lite::Regex::new(pattern).map(|_| ()).map_err(|_| ())
}

fn regex_lite_match(pattern: &str, text: &str) -> bool {
    regex_lite::Regex::new(pattern).is_ok_and(|r| r.is_match(text))
}
