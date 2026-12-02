use std::collections::{BTreeMap, BTreeSet};

use infr_sim::*;

const T0: i64 = 1_800_000_000_000_000_000;

fn is_acyclic(edges: &[Edge]) -> bool {
    // Kahn's algorithm over service indexes.
    let mut indegree: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for e in edges {
        *indegree.entry(e.server).or_default() += 1;
        indegree.entry(e.client).or_default();
        out.entry(e.client).or_default().push(e.server);
    }
    let mut ready: Vec<usize> = indegree.iter().filter(|(_, d)| **d == 0).map(|(n, _)| *n).collect();
    let mut seen = 0;
    while let Some(n) = ready.pop() {
        seen += 1;
        for m in out.get(&n).into_iter().flatten() {
            let d = indegree.get_mut(m).unwrap();
            *d -= 1;
            if *d == 0 {
                ready.push(*m);
            }
        }
    }
    seen == indegree.len()
}

#[test]
fn same_seed_same_fleet() {
    assert_eq!(Fleet::generate(&Profile::tiny(), 42, T0).digest(), Fleet::generate(&Profile::tiny(), 42, T0).digest());
}

#[test]
fn different_seed_or_origin_gives_a_different_fleet() {
    let base = Fleet::generate(&Profile::tiny(), 42, T0).digest();
    assert_ne!(base, Fleet::generate(&Profile::tiny(), 43, T0).digest());
    assert_ne!(base, Fleet::generate(&Profile::tiny(), 42, T0 + 1).digest());
}

#[test]
fn sizes_follow_profile() {
    let f = Fleet::generate(&Profile::tiny(), 42, T0);
    assert_eq!((f.hosts.len(), f.services.len(), f.templates.len()), (10, 5, 200));
    assert_eq!(f.instances.iter().filter(|i| i.died_ns.is_none()).count(), 40);
    assert_eq!(f.series.len(), 2_000);
}

#[test]
fn five_percent_of_series_are_histogram_buckets_in_whole_groups_of_ten() {
    let f = Fleet::generate(&Profile::tiny(), 42, T0);
    let buckets: Vec<&Series> = f.series.iter().filter(|s| matches!(s.kind, SeriesKind::HistogramBucket { .. })).collect();
    assert_eq!((buckets.len(), buckets.len() % 10), (100, 0));
    assert!(buckets.iter().all(|s| s.labels.iter().any(|(k, _)| k == "endpoint") && s.labels.iter().any(|(k, _)| k == "le")));
    // each group of ten shares an entity and an endpoint and has ten distinct bounds
    let mut groups: BTreeMap<(u64, String), BTreeSet<String>> = BTreeMap::new();
    for s in &buckets {
        let label = |k: &str| s.labels.iter().find(|(key, _)| key == k).unwrap().1.clone();
        groups.entry((s.entity.0, label("endpoint"))).or_default().insert(label("le"));
    }
    assert!(groups.values().all(|les| les.len() == 10));
}

#[test]
fn region_version_and_tier_vary_independently_within_a_service() {
    let f = Fleet::generate(&Profile::small(), 42, T0);
    for service in 0..f.services.len() {
        let mut combos = BTreeSet::new();
        for i in f.instances.iter().filter(|i| i.service == service) {
            combos.insert((f.hosts[i.host].region, i.version.as_str(), i.tier));
        }
        // 3 regions x 2 versions x 2 tiers
        assert_eq!(combos.len(), 12, "service {service} has only {} combinations", combos.len());
    }
}

#[test]
fn service_graph_has_no_cycles_and_reaches_every_service() {
    let f = Fleet::generate(&Profile::small(), 42, T0);
    assert!(is_acyclic(&f.edges));
    let touched: BTreeSet<usize> = f.edges.iter().flat_map(|e| [e.client, e.server]).collect();
    assert_eq!(touched.len(), f.services.len());
}

#[test]
fn every_service_has_a_live_instance_at_the_origin() {
    let f = Fleet::generate(&Profile::tiny(), 42, T0);
    assert!((0..f.services.len()).all(|s| !f.live_instances(s, T0).is_empty()));
    assert!(f.live_instances(0, T0 - 1).is_empty(), "nothing is alive before the origin");
}

#[test]
fn stats_match_the_profile_arithmetic() {
    let s = stats(&Fleet::generate(&Profile::small(), 42, T0), &Profile::small());
    assert_eq!((s.active_series, s.samples_per_s), (600_000, 40_000.0));
    assert_eq!((s.log_lines_per_s, s.spans_per_s), (3_000.0, 1_500.0));
    assert!(s.endpoint_values > 100);
}

#[test]
fn series_ids_are_unique_and_templates_have_two_to_six_parameters() {
    let f = Fleet::generate(&Profile::tiny(), 42, T0);
    let ids: BTreeSet<u64> = f.series.iter().map(|s| s.id).collect();
    assert_eq!(ids.len(), f.series.len());
    for t in &f.templates {
        let params = t.pattern.matches("<").count();
        assert!((2..=6).contains(&params), "template {} has {params} parameters: {}", t.id, t.pattern);
    }
    let total: f64 = f.templates.iter().map(|t| t.weight).sum();
    assert!((total - 1.0).abs() < 1e-9);
    assert!(f.templates[0].weight > f.templates[199].weight);
}

#[test]
fn profiles_are_found_by_name() {
    assert_eq!(Profile::by_name("medium").unwrap().hosts, 3_000);
    assert_eq!(Profile::by_name("tiny").unwrap().backfill_s, 3_600);
    assert!(Profile::by_name("huge").is_none());
}
