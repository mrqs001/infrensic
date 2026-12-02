//! A figure is read only where its reduction is right and its answer complete:
//! `schema/examples/figures.cases.json`, which also runs against the page. Each case says the value
//! (to 1e-9), the state, whether the answer was incomplete, and words its why holds.

use std::collections::BTreeMap;

use infr_server::figures::{self, Answer, Figure, Reading, Reduce, State, Whole};
use serde_json::Value;

fn cases() -> Vec<Value> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/examples/figures.cases.json");
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

fn state(text: &str) -> State {
    serde_json::from_value(Value::String(text.into())).unwrap_or_else(|_| panic!("a state, not {text}"))
}

#[test]
fn every_case_reads_as_it_says() {
    let cases = cases();
    assert!(cases.len() >= 32, "the table's cases are all there: {}", cases.len());
    let mut ran: BTreeMap<&str, usize> = BTreeMap::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let answers: BTreeMap<String, Answer> = case["answers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(id, a)| (id.clone(), Answer { kind: a["kind"].as_str().unwrap(), func: a["fn"].as_str(), json: &a["json"] }))
            .collect();
        let v = case["v"].as_u64().unwrap();
        let expect = &case["expect"];
        *ran.entry(case["does"].as_str().unwrap()).or_default() += 1;
        let got = match case["does"].as_str().unwrap() {
            "read" => {
                let figure: Figure = serde_json::from_value(case["figure"].clone()).unwrap_or_else(|e| panic!("{name}: the figure: {e}"));
                figures::read(&figure, &answers, v)
            }
            "share" => {
                let figure: Figure = serde_json::from_value(case["figure"].clone()).unwrap_or_else(|e| panic!("{name}: the figure: {e}"));
                let of: Whole = serde_json::from_value(case["of"].clone()).unwrap_or_else(|e| panic!("{name}: the whole: {e}"));
                figures::share(&figure, &of, &answers, v)
            }
            "health" => {
                let readings: Vec<Reading> = serde_json::from_value(case["readings"].clone()).unwrap_or_else(|e| panic!("{name}: the readings: {e}"));
                Reading { value: None, state: figures::health(&readings, case["workload"].as_str()), incomplete: false, why: None }
            }
            other => panic!("{name}: does {other}"),
        };
        match expect["value"].as_f64() {
            Some(want) => assert!(got.value.is_some_and(|g| (g - want).abs() <= 1e-9), "{name}: value {:?}, not {want}: {got:?}", got.value),
            None => assert_eq!(got.value, None, "{name}: {got:?}"),
        }
        assert_eq!(got.state, state(expect["state"].as_str().unwrap()), "{name}: {got:?}");
        assert_eq!(got.incomplete, expect["incomplete"].as_bool().unwrap(), "{name}: {got:?}");
        match expect["why"].as_str() {
            Some(words) => assert!(got.why.as_deref().is_some_and(|w| w.contains(words)), "{name}: why {:?} does not hold {words:?}", got.why),
            None => assert_eq!(got.why, None, "{name}: {got:?}"),
        }
    }
    // The shared cases cover log rate, ring share and retention.
    assert!(ran["share"] >= 4 && ran["read"] >= 24 && ran["health"] >= 4, "{ran:?}");
    for words in ["per_second divides a count of log lines", "different contributors", "the whole is 0 at V", "rows before the server's retention are gone", "V is before what the server still holds"] {
        assert!(cases.iter().any(|c| c["expect"]["why"].as_str().is_some_and(|w| w.contains(words))), "a case says {words:?}");
    }
}

#[test]
fn a_reduction_the_kind_does_not_allow_is_refused_at_the_check() {
    let refused = figures::reduction_allowed("app-series", Some("quantile"), Some(Reduce::Sum), false).unwrap_err();
    assert!(refused.contains("of several series cannot be added: group them into one, or pick one with where"), "{refused}");
    for f in ["avg", "min", "max", "last"] {
        assert!(figures::reduction_allowed("app-series", Some(f), Some(Reduce::Sum), false).is_err(), "{f} of several series is not added");
        assert_eq!(figures::reduction_allowed("app-series", Some(f), None, false), Ok(()), "{f} of one series");
    }
    for f in ["rate", "increase", "count_rate"] {
        assert_eq!(figures::reduction_allowed("app-series", Some(f), Some(Reduce::Sum), false), Ok(()), "{f} is added over its series");
    }
    assert_eq!(figures::reduction_allowed("app-series", None, None, false), Ok(()), "rate when fn is not said");
    assert!(figures::reduction_allowed("app-series", Some("bucket_rate"), None, false).is_err(), "a heatmap's buckets are not one figure");
    assert_eq!(figures::reduction_allowed("log-stats", Some("count"), Some(Reduce::Sum), false), Ok(()));
    assert!(figures::reduction_allowed("log-stats", Some("avg:attr.duration_ms"), Some(Reduce::Sum), false).is_err());
    assert_eq!(figures::reduction_allowed("workload-metrics", None, Some(Reduce::Sum), false), Ok(()));
    assert!(figures::reduction_allowed("app-logs", None, None, false).is_err(), "a figure is not read from lines");
}

#[test]
fn per_second_is_only_of_a_count_of_log_lines() {
    assert_eq!(figures::reduction_allowed("log-stats", Some("count"), None, true), Ok(()));
    assert_eq!(figures::reduction_allowed("log-stats", None, Some(Reduce::Sum), true), Ok(()), "count when no aggregate is said");
    let refused = figures::reduction_allowed("app-series", Some("rate"), None, true).unwrap_err();
    assert_eq!(refused, "per_second divides a count of log lines by the seconds it was counted over: this figure reads a rate");
    for (kind, func, reads) in [("app-series", Some("increase"), "an increase"), ("app-series", None, "a rate"), ("log-stats", Some("avg:attr.duration_ms"), "an avg"), ("log-stats", Some("count_distinct:attr.client_ip"), "a count_distinct"), ("workload-metrics", None, "a workload-metrics answer"), ("host-metrics", None, "a host-metrics answer")] {
        let refused = figures::reduction_allowed(kind, func, None, true).unwrap_err();
        assert!(refused.starts_with("per_second divides a count of log lines") && refused.ends_with(&format!("this figure reads {reads}")), "{kind} {func:?}: {refused}");
    }
}
