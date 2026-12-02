//! Deciding whether a query's result is the right answer.

use std::collections::BTreeSet;

use crate::query::{Expected, QueryCall, QueryClass, QueryOutcome};

/// Why a result was not accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckFailure {
    pub class: QueryClass,
    pub reason: String,
}

fn cell<'a>(row: &'a [String], column: usize) -> Result<&'a str, String> {
    row.get(column).map(String::as_str).ok_or_else(|| format!("a row has no column {column}: {row:?}"))
}

fn integer(row: &[String], column: usize) -> Result<u64, String> {
    let text = cell(row, column)?;
    text.parse().map_err(|_| format!("column {column} is not a whole number: {text:?}"))
}

fn number(row: &[String], column: usize) -> Result<f64, String> {
    let text = cell(row, column)?;
    text.parse().map_err(|_| format!("column {column} is not a number: {text:?}"))
}

fn compare(expect: &Expected, rows: &[Vec<String>]) -> Result<(), String> {
    match expect {
        Expected::Changes { deploy_entities, rows: total } => {
            if rows.len() as u64 != *total {
                return Err(format!("{} rows, expected {total}", rows.len()));
            }
            let mut found = BTreeSet::new();
            for row in rows {
                if cell(row, 1)? == "deploy" {
                    found.insert(integer(row, 0)?);
                }
            }
            let wanted: BTreeSet<u64> = deploy_entities.iter().copied().collect();
            if found != wanted {
                let (extra, missing): (Vec<_>, Vec<_>) = (found.difference(&wanted).collect(), wanted.difference(&found).collect());
                return Err(format!("deployed entities differ: extra {extra:?}, missing {missing:?}"));
            }
            Ok(())
        }
        Expected::NewTemplate { template, count } => {
            let first = rows.first().ok_or("no rows")?;
            let (got, after, before) = (integer(first, 0)?, integer(first, 1)?, integer(first, 2)?);
            if (got, after, before) != (*template, *count, 0) {
                return Err(format!("first row is template {got} with {after} after and {before} before, expected {template} with {count} and 0"));
            }
            Ok(())
        }
        Expected::Lift { top, never } => {
            if rows.len() < top.len() {
                return Err(format!("{} rows, expected at least {}", rows.len(), top.len()));
            }
            for (i, (key, value)) in top.iter().enumerate() {
                let (got_key, got_value) = (cell(&rows[i], 0)?, cell(&rows[i], 1)?);
                if got_key == never {
                    return Err(format!("row {i} is the decoy attribute {never}"));
                }
                if (got_key, got_value) != (key.as_str(), value.as_str()) {
                    return Err(format!("row {i} is {got_key}={got_value}, expected {key}={value}"));
                }
            }
            Ok(())
        }
        Expected::One { value, as_word } => {
            if rows.len() != 1 {
                return Err(format!("{} rows, expected exactly one", rows.len()));
            }
            let got = cell(&rows[0], 0)?;
            let matches = if *as_word { got.split(' ').any(|word| word == value) } else { got == value };
            if !matches {
                return Err(format!("the row holds {got:?}, expected {value:?}"));
            }
            Ok(())
        }
        Expected::Neighbours { one_hop, two_hop } => {
            let (mut one, mut two) = (Vec::new(), Vec::new());
            for row in rows {
                match integer(row, 0)? {
                    1 => one.push(integer(row, 1)?),
                    2 => two.push(integer(row, 1)?),
                    hop => return Err(format!("a row for hop {hop}")),
                }
            }
            one.sort_unstable();
            two.sort_unstable();
            let sorted = |v: &[u64]| {
                let mut v = v.to_vec();
                v.sort_unstable();
                v
            };
            if one != sorted(one_hop) {
                return Err(format!("one-hop neighbours are {one:?}, expected {one_hop:?}"));
            }
            if two != sorted(two_hop) {
                return Err(format!("two-hop neighbours are {two:?}, expected {two_hop:?}"));
            }
            Ok(())
        }
        Expected::Correlated { top, anomaly, above } => {
            if rows.len() < top.len() {
                return Err(format!("{} rows, expected at least {}", rows.len(), top.len()));
            }
            for row in rows {
                if integer(row, 0)? == *anomaly {
                    return Err("the anomaly series is among its own candidates".to_string());
                }
            }
            let mut first = BTreeSet::new();
            for row in &rows[..top.len()] {
                let (series, score) = (integer(row, 0)?, number(row, 1)?);
                // Written this way round so that a score that is not a number fails too.
                if !(score > *above) {
                    return Err(format!("series {series} scores {score}, expected above {above}"));
                }
                if score > 1.0 + 1e-9 {
                    return Err(format!("series {series} scores {score}, and a correlation cannot be above 1"));
                }
                first.insert(series);
            }
            let wanted: BTreeSet<u64> = top.iter().copied().collect();
            if first != wanted {
                return Err(format!("the first {} series are {first:?}, expected {wanted:?}", top.len()));
            }
            Ok(())
        }
        Expected::Quantiles { rows: wanted, tolerance, with_error_rate } => {
            if rows.len() != wanted.len() {
                return Err(format!("{} rows, expected {}", rows.len(), wanted.len()));
            }
            for (row, want) in rows.iter().zip(wanted) {
                let (service, minute) = (cell(row, 0)?, integer(row, 1)? as i64);
                if (service, minute) != (want.service.as_str(), want.minute_s) {
                    return Err(format!("row for {service} at {minute}, expected {} at {}", want.service, want.minute_s));
                }
                let (p50, p95, p99) = (number(row, 2)?, number(row, 3)?, number(row, 4)?);
                if !(p50 <= p95 + 1e-9 && p95 <= p99 + 1e-9) {
                    return Err(format!("{service} at {minute}: {p50}, {p95}, {p99} are not quantiles in order"));
                }
                for (name, column, reference) in [("p50", 2, want.p50), ("p95", 3, want.p95), ("p99", 4, want.p99)] {
                    let got = number(row, column)?;
                    if !((got - reference).abs() <= tolerance * reference.abs() + 1e-9) {
                        return Err(format!("{service} at {minute}: {name} is {got}, reference {reference}, tolerance {tolerance}"));
                    }
                }
                if *with_error_rate {
                    let got = number(row, 5)?;
                    if !((got - want.error_rate).abs() <= 1e-9) {
                        return Err(format!("{service} at {minute}: error rate is {got}, reference {}", want.error_rate));
                    }
                }
            }
            Ok(())
        }
        Expected::TopK { rows: wanted } => {
            if rows.len() != wanted.len() {
                return Err(format!("{} rows, expected {}", rows.len(), wanted.len()));
            }
            for (i, (row, (key, count))) in rows.iter().zip(wanted).enumerate() {
                let (got_key, got_count) = (cell(row, 0)?, integer(row, 1)?);
                if (got_key, got_count) != (key.as_str(), *count) {
                    return Err(format!("row {i} is {got_key} with {got_count}, expected {key} with {count}"));
                }
            }
            Ok(())
        }
    }
}

/// Compares a result with the answer the call expects.
pub fn check(call: &QueryCall, outcome: &QueryOutcome) -> Result<(), CheckFailure> {
    compare(&call.expect, &outcome.rows).map_err(|reason| CheckFailure { class: call.class, reason })
}

/// The rows a correct engine would return for an expectation, in the column layout of the
/// class's query. For tests of the checks, and for reports that show what was expected.
pub fn ideal_rows(expect: &Expected) -> Vec<Vec<String>> {
    let row = |cells: &[String]| cells.to_vec();
    match expect {
        Expected::Changes { deploy_entities, rows } => {
            let mut out: Vec<Vec<String>> = deploy_entities.iter().map(|e| row(&[e.to_string(), "deploy".into(), "0".into()])).collect();
            // The rest of the window's rows are changes of other kinds.
            while (out.len() as u64) < *rows {
                out.push(row(&["0".into(), "config".into(), "0".into()]));
            }
            out
        }
        Expected::NewTemplate { template, count } => vec![row(&[template.to_string(), count.to_string(), "0".into()])],
        Expected::Lift { top, .. } => top.iter().map(|(k, v)| row(&[k.clone(), v.clone(), "2".into(), "100".into(), "200".into()])).collect(),
        Expected::One { value, as_word } => vec![row(&[if *as_word { format!("lookup finished token {value}") } else { value.clone() }, "0".into()])],
        Expected::Neighbours { one_hop, two_hop } => {
            one_hop.iter().map(|n| row(&["1".into(), n.to_string()])).chain(two_hop.iter().map(|n| row(&["2".into(), n.to_string()]))).collect()
        }
        Expected::Correlated { top, .. } => top.iter().map(|s| row(&[s.to_string(), "0.99".into()])).collect(),
        Expected::Quantiles { rows, with_error_rate, .. } => rows
            .iter()
            .map(|r| {
                let mut cells = vec![r.service.clone(), r.minute_s.to_string(), r.p50.to_string(), r.p95.to_string(), r.p99.to_string()];
                if *with_error_rate {
                    cells.push(r.error_rate.to_string());
                }
                cells
            })
            .collect(),
        Expected::TopK { rows } => rows.iter().map(|(k, n)| row(&[k.clone(), n.to_string()])).collect(),
    }
}
