//! What infr prints: an operation's answer as text or as JSON, and a refusal.
//!
//! Everything infr prints goes through here. Each value is scrubbed of every credential infr
//! holds (`scrub`) before it is formatted, and every byte written passes `client::redact` too,
//! as a last guard. A write that fails is status 5, said on standard error.
//! - **An answer** with `--json` is its `Value`, pretty, with a final newline, on standard
//!   output. Without, it is the operation's text form (`Op::text`): a `Text`, whose `stdout`
//!   and `stderr` are written as they are, so a form that must be byte for byte (a dashboard's
//!   text, the skill) is. A form ends its own lines.
//! - **A refusal** with `--json` is `Refusal::to_json` on standard output; without, its words on
//!   standard error (`Refusal::text`). A refusal that carries an answer (`verify`'s) prints the
//!   answer instead, as an answer is printed. The exit status is the refusal's either way.

use std::io::Write;

use serde_json::Value;

use crate::client::{self, Problem, Refusal};
use crate::ops::Op;

/// An answer in words: what goes to standard output, and what to standard error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Text {
    pub stdout: String,
    pub stderr: String,
}

impl Text {
    /// Words for standard output.
    pub fn out(text: impl Into<String>) -> Text {
        Text { stdout: text.into(), stderr: String::new() }
    }

    /// Words for standard error.
    pub fn err(text: impl Into<String>) -> Text {
        Text { stdout: String::new(), stderr: text.into() }
    }

    /// The value as pretty JSON: the text form of an operation that has none of its own yet.
    pub fn json(v: &Value) -> Text {
        Text::out(json_text(v))
    }
}

/// A value as `--json` prints it.
pub fn json_text(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".into());
    s.push('\n');
    s
}

// ---- Credentials, hidden before anything is formatted. ----

/// The value with every credential this process holds (`client::register_secret`) put as
/// `[token]`: each text, each key, and each number whose digits hold one, which becomes the text
/// it scrubs to. Apply it to a decoded value before it is formatted, escaped as JSON or cut: a
/// token is looked for in what the value says, never in JSON's own text, where an escape would
/// hide it, and never after a cut, which would leave all of it but its last characters.
pub fn scrub(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(scrub_text(&s)),
        Value::Number(n) if client::holds_secret(&n.to_string()) => Value::String(scrub_text(&n.to_string())),
        Value::Array(a) => Value::Array(a.into_iter().map(scrub).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (scrub_text(&k), scrub(v))).collect()),
        other => other,
    }
}

/// `scrub` of one decoded text: every credential this process holds put as `[token]`. For a
/// text before it is cut to a width, such as a log line.
pub fn scrub_text(text: &str) -> String {
    client::redact(text)
}

/// Whether a value, or any text, key or number in it, holds a credential this process holds.
pub fn holds_secret(v: &Value) -> bool {
    match v {
        Value::String(s) => client::holds_secret(s),
        Value::Number(n) => client::holds_secret(&n.to_string()),
        Value::Array(a) => a.iter().any(holds_secret),
        Value::Object(o) => o.iter().any(|(k, v)| client::holds_secret(k) || holds_secret(v)),
        _ => false,
    }
}

/// The refusal with each of its texts and values scrubbed.
fn scrubbed_refusal(r: &Refusal) -> Refusal {
    Refusal {
        exit: r.exit,
        http: r.http,
        error: scrub_text(&r.error),
        problems: r.problems.iter().map(|p| Problem { at: scrub_text(&p.at), why: scrub_text(&p.why) }).collect(),
        body: r.body.as_deref().map(|b| Box::new(scrub(b.clone()))),
        answer: r.answer.as_deref().map(|a| Box::new(scrub(a.clone()))),
    }
}

// ---- Printing. ----

/// Writes both, each through `client::redact` as a last guard. A write or a flush that fails (a
/// full disk, a closed pipe) is the error: never a panic, and never status 0.
fn write(stdout: &str, stderr: &str) -> std::io::Result<()> {
    if !stdout.is_empty() {
        let mut o = std::io::stdout().lock();
        o.write_all(client::redact(stdout).as_bytes()).and_then(|()| o.flush())?;
    }
    if !stderr.is_empty() {
        let mut e = std::io::stderr().lock();
        e.write_all(client::redact(stderr).as_bytes()).and_then(|()| e.flush())?;
    }
    Ok(())
}

/// What an answer prints, its value scrubbed first: `(stdout, stderr)`.
pub fn answer_text(op: &Op, v: &Value, json: bool) -> Text {
    let v = scrub(v.clone());
    if json { Text::out(json_text(&v)) } else { (op.text)(&v) }
}

/// What a refusal prints, its words and values scrubbed first.
pub fn refusal_text(op: Option<&Op>, r: &Refusal, json: bool) -> Text {
    let r = scrubbed_refusal(r);
    match (r.answer.as_deref(), op) {
        (Some(v), Some(op)) => answer_text(op, v, json),
        _ if json => Text::out(json_text(&r.to_json())),
        _ => Text::err(r.text()),
    }
}

/// Prints an answer. A write that fails is the refusal `output_failed` gives.
pub fn answer(op: &Op, v: &Value, json: bool) -> Result<(), Refusal> {
    let t = answer_text(op, v, json);
    write(&t.stdout, &t.stderr).map_err(|e| output_failed(&e))
}

/// Prints a refusal. `op` is the operation refused, when there was one.
pub fn refusal(op: Option<&Op>, r: &Refusal, json: bool) -> Result<(), Refusal> {
    let t = refusal_text(op, r, json);
    write(&t.stdout, &t.stderr).map_err(|e| output_failed(&e))
}

/// Prints a refusal on standard error alone, whatever `--json` says: for `infr mcp`, whose
/// standard output is the protocol's, and for a write of standard output that failed.
pub fn refusal_to_stderr(r: &Refusal) {
    // Standard error is where a failure is said: when it cannot be written, nothing can be.
    _ = write("", &scrubbed_refusal(r).text());
}

/// A write of infr's output that failed: status 5, not now.
pub fn output_failed(e: &std::io::Error) -> Refusal {
    Refusal::not_now(format!("what infr had to say was not written whole ({e}): run it again where its standard output can be written"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::client::Exit;

    /// A credential registered for one test alone: the registry is the process's, and these
    /// tests run beside others.
    fn registered(token: &str) -> &str {
        client::register_secret(token);
        token
    }

    #[test]
    fn a_token_is_hidden_before_json_escapes_it() {
        // A token is any visible ASCII: one with a quote and a backslash is escaped in JSON's
        // text, where a search of the bytes written would miss it.
        let token = registered(r#"Qx"esc\aped-1f0e9d"#);
        let escaped = serde_json::to_string(token).unwrap();
        let escaped = escaped.trim_matches('"');
        let op = crate::ops::find("projects").unwrap();
        let v = json!({ "error": format!("the token {token} is not this server's"), "projects": [] });
        for json in [true, false] {
            let t = answer_text(op, &v, json);
            for said in [&t.stdout, &t.stderr] {
                assert!(!said.contains(token) && !said.contains(escaped), "{said}");
            }
        }
        let mut r = Refusal::new(Exit::Refused, format!("said back: {token}"));
        r.http = Some(401);
        r.body = Some(Box::new(json!({ "error": format!("said back: {token}"), "problems": [{ "at": format!("/{token}"), "why": token }] })));
        r.problems = vec![Problem { at: format!("/{token}"), why: token.into() }];
        for json in [true, false] {
            let t = refusal_text(None, &r, json);
            let said = format!("{}{}", t.stdout, t.stderr);
            assert!(!said.contains(token) && !said.contains(escaped), "{said}");
            assert!(said.contains("said back: [token]"), "{said}");
        }
    }

    #[test]
    fn a_token_is_hidden_before_a_line_is_cut_to_its_width() {
        // ask's text form cuts a log line at 120 characters: a token from the 57th would lose
        // its last character to the cut, and the other 63 would show.
        let token = registered("b7e4c1a9d2f6083b5e7a1c4d9f2b6e0a8c3d5f7b9e1a2c4d6f8b0e3a5c7d9f1b");
        let body = format!("{}{token} and after", "x".repeat(56));
        let v = json!({ "project": "p", "kind": "log-lines", "query": { "kind": "log-lines" }, "window": {}, "read": { "shape": "lines" }, "answer": { "lines": [{ "time_ns": 0, "severity": "INFO", "service": "s", "body": body }] }, "said": [], "complete": true });
        let t = answer_text(crate::ops::find("ask").unwrap(), &v, false);
        assert!(t.stdout.contains("[token] and after"), "{}", t.stdout);
        assert!(!t.stdout.contains(&token[..32]), "{}", t.stdout);
    }

    #[test]
    fn a_token_of_digits_is_hidden_in_a_number_and_an_issued_one_of_any_length() {
        let digits = registered("80917263544536271");
        let v = scrub(json!({ "n": 1_809_172_635_445_362_719_u64, "k": 3, format!("key {digits}"): true }));
        assert_eq!(v, json!({ "n": "1[token]9", "k": 3, "key [token]": true }));
        assert!(!holds_secret(&v));
        // A secret the server issued is registered whatever its length.
        let short = registered("~|^");
        assert_eq!(scrub(json!(["a~|^b"])), json!(["a[token]b"]));
        assert!(holds_secret(&json!({ "deep": [{ "x": short }] })));
        // An empty text is no secret: it would be found between every two characters.
        client::register_secret("");
        assert_eq!(scrub_text("plain words"), "plain words");
    }
}
