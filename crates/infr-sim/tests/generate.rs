use std::collections::BTreeSet;

use infr_sim::reference::*;
use infr_sim::*;

const T0: i64 = 1_800_000_000_000_000_000;
const S: i64 = 1_000_000_000;

fn generator() -> Generator {
    let p = Profile::tiny();
    Generator::new(Fleet::generate(&p, 42, T0), p, 42, T0)
}

/// The whole backfill of the tiny profile, held in memory.
fn run_backfill() -> (Generator, RowStore) {
    run_until(Profile::tiny().backfill_s as i64 * S)
}

fn run_until(elapsed_ns: i64) -> (Generator, RowStore) {
    let mut g = generator();
    let mut rows = RowStore::default();
    for b in g.catalogue() {
        rows.push(&b);
    }
    let mut at = T0;
    while at < T0 + elapsed_ns {
        let next = (at + 300 * S).min(T0 + elapsed_ns);
        for b in g.tick(at, next) {
            rows.push(&b);
        }
        at = next;
    }
    (g, rows)
}

fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort();
    v
}

#[test]
fn ticks_are_deterministic_and_seamless() {
    let (a, b, c) = (T0 + 600 * S, T0 + 733 * S, T0 + 900 * S);
    let mut whole = RowStore::default();
    for batch in generator().tick(a, c) {
        whole.push(&batch);
    }
    let mut parts = RowStore::default();
    let mut g = generator();
    for batch in g.tick(a, b).into_iter().chain(g.tick(b, c)) {
        parts.push(&batch);
    }
    assert_eq!(whole.digest(), parts.digest());
    let mut again = RowStore::default();
    for batch in generator().tick(a, c) {
        again.push(&batch);
    }
    assert_eq!(whole.digest(), again.digest());
}

#[test]
fn sample_count_matches_series_times_scrapes() {
    let mut rows = RowStore::default();
    for b in generator().tick(T0, T0 + 60 * S) {
        rows.push(&b);
    }
    assert_eq!(rows.samples.len(), 2_000 * 4);
}

#[test]
fn row_rates_follow_the_profile() {
    let mut rows = RowStore::default();
    for b in generator().tick(T0 + 60 * S, T0 + 120 * S) {
        rows.push(&b);
    }
    // 10 hosts: 2 full log lines and 20 spans per host per second, for one minute
    assert_eq!((rows.logs.len(), rows.spans.len()), (10 * 2 * 60, 10 * 20 * 60));
    assert!(!rows.pattern_counts.is_empty() && !rows.flows.is_empty());
}

#[test]
fn f1_reference_finds_exactly_the_planted_deploys_and_all_are_live() {
    let (g, rows) = run_backfill();
    let t = g.plan().fault_time_ns;
    assert_eq!(sorted(ref_deploys(&rows, t - 90 * S, t)), sorted(g.plan().deploy_entities.clone()));
    assert!(g.plan().deploy_entities.len() >= 8);
    assert!(g.plan().deploy_entities.iter().all(|e| g.is_live(*e, t)));
    // every deploy row is one of the planted ones, each exactly once
    assert_eq!(rows.changes.iter().filter(|c| c.kind == "deploy").count(), g.plan().deploy_entities.len());
}

#[test]
fn f2_new_template_is_absent_before_and_top_after() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    assert_eq!(ref_pattern_count(&rows, p.new_template_id, i64::MIN, p.fault_time_ns), 0);
    assert!(ref_pattern_count(&rows, p.new_template_id, p.fault_time_ns, i64::MAX) > 0);
    assert_eq!(ref_top_new_template(&rows, &p.new_template_service, p.fault_time_ns, 600 * S), Some(p.new_template_id));
    // the full lines exist as well as the counts
    assert!(rows.logs.iter().any(|l| l.template_id == p.new_template_id && l.ts_ns >= p.fault_time_ns));
}

#[test]
fn f2_recurrence_uses_a_template_id_never_seen_before() {
    let backfill = Profile::tiny().backfill_s as i64 * S;
    let (g, rows) = run_until(backfill + 31 * 60 * S);
    let again = g.plan_at(T0 + backfill + 31 * 60 * S);
    assert_ne!(again.new_template_id, g.plan().new_template_id);
    assert!(again.fault_time_ns > g.plan().fault_time_ns);
    assert_eq!(ref_pattern_count(&rows, again.new_template_id, i64::MIN, again.fault_time_ns), 0);
    assert!(ref_pattern_count(&rows, again.new_template_id, again.fault_time_ns, i64::MAX) > 0);
    assert_eq!(g.plan_at(T0 + backfill - S).new_template_id, g.plan().new_template_id);
}

#[test]
fn f3_region_and_version_lead_by_lift_with_enough_support_and_tier_does_not() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    let ranked = ref_attr_lift(&rows, &p.skew_service, p.fault_time_ns, p.fault_time_ns + 900 * S, 50);
    let top2: Vec<(String, String)> = ranked[..2].iter().map(|r| r.attr.clone()).collect();
    assert_eq!(sorted(top2), sorted(p.skew_attrs.clone()));
    assert!(ranked[..2].iter().all(|r| r.failing_support >= 50 && r.attr.0 != "tier"), "{:?}", &ranked[..2]);
    assert!(ranked[1].lift > 1.5, "{:?}", &ranked[..3.min(ranked.len())]);
    // every other value is clearly behind the planted pair
    assert!(ranked.get(2).is_none_or(|r| r.lift < ranked[1].lift / 1.2), "{:?}", &ranked[..3.min(ranked.len())]);
}

#[test]
fn f4_both_topology_states_are_rebuilt_from_edge_events() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    let before = ref_neighbours_valid_at(&rows, p.topology_probe_entity, p.fault_time_ns - S);
    let after = ref_neighbours_valid_at(&rows, p.topology_probe_entity, p.fault_time_ns + S);
    assert_ne!(before.one_hop, after.one_hop);
    assert!(after.one_hop.contains(&p.edge_added.1) && !before.one_hop.contains(&p.edge_added.1));
    assert!(before.one_hop.contains(&p.edge_removed.1) && !after.one_hop.contains(&p.edge_removed.1));
    assert!(!before.two_hop.is_empty() || !after.two_hop.is_empty());
}

#[test]
fn f4_late_edge_is_valid_but_not_yet_known_fifteen_minutes_before_the_fault() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    let t = p.fault_time_ns - 15 * 60 * S;
    assert!(p.late_valid_from_ns < t && t < p.late_recorded_ns);
    assert!(ref_neighbours_valid_at(&rows, p.late_edge.0, t).one_hop.contains(&p.late_edge.1));
    assert!(!ref_neighbours_known_at(&rows, p.late_edge.0, t).one_hop.contains(&p.late_edge.1));
    assert!(ref_neighbours_known_at(&rows, p.late_edge.0, p.late_recorded_ns + S).one_hop.contains(&p.late_edge.1));
}

#[test]
fn f5_three_correlated_series_rank_top_and_the_anomaly_is_not_a_candidate() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    assert!(!p.candidate_pool.contains(&p.anomaly_series));
    assert_eq!(p.correlated_series.len(), 3);
    let top = ref_top_correlated(&rows, p.anomaly_series, &p.candidate_pool, p.fault_time_ns - 600 * S, p.fault_time_ns + 600 * S, 3);
    assert_eq!(sorted(top.iter().map(|(id, _)| *id).collect()), sorted(p.correlated_series.clone()));
    assert!(top.iter().all(|(_, r)| *r > 0.9), "{top:?}");
}

#[test]
fn histogram_buckets_are_cumulative_in_le_and_reset_once() {
    let (g, rows) = run_backfill();
    assert!(ref_buckets_monotone_in_le(&rows));
    // The reference reports a reset where it is observed: at the first scrape after it.
    let group: BTreeSet<u64> = g.plan().reset_series_group.iter().copied().collect();
    let first_scrape_after = rows.samples.iter().filter(|s| group.contains(&s.series_id) && s.ts_ms * 1_000_000 >= g.plan().reset_ns).map(|s| s.ts_ms * 1_000_000).min().unwrap();
    assert_eq!(ref_resets(&rows, &g.plan().reset_series_group), vec![first_scrape_after]);
    assert!(first_scrape_after - g.plan().reset_ns < 15 * S);
    // no other histogram series ever goes down
    let group: BTreeSet<u64> = g.plan().reset_series_group.iter().copied().collect();
    let others: Vec<u64> = rows.histogram_series().into_iter().filter(|id| !group.contains(id)).collect();
    assert!(ref_resets(&rows, &others).is_empty());
}

#[test]
fn all_three_needles_occur_exactly_once() {
    let (g, rows) = run_backfill();
    let p = g.plan();
    assert_eq!(
        (ref_count_trace(&rows, &p.needle_trace_id), ref_count_attr(&rows, "request_id", &p.needle_request_id), ref_count_token(&rows, &p.needle_token)),
        (1, 1, 1)
    );
}

#[test]
fn churn_replaces_instances_and_announces_their_series() {
    let (g, rows) = run_backfill();
    // 40 instances at 5 percent an hour is two replacements in the tiny backfill
    let born: Vec<_> = rows.entity_events.iter().filter(|e| e.present && e.valid_from_ns > T0).collect();
    let died: Vec<_> = rows.entity_events.iter().filter(|e| !e.present).collect();
    assert_eq!((born.len(), died.len()), (2, 2));
    assert!(rows.series.len() > 2_000, "new instances bring new series");
    assert!(!g.is_live(died[0].entity_id, died[0].valid_from_ns + S));
    // a dead instance's series stop, and every sample belongs to an announced series
    let known: BTreeSet<u64> = rows.series.iter().map(|s| s.id).collect();
    assert!(rows.samples.iter().all(|s| known.contains(&s.series_id)));
}

#[test]
fn metric_quantiles_come_out_of_bucket_increases() {
    let (g, rows) = run_backfill();
    let service = &g.plan().skew_service;
    let q = ref_histogram_quantiles(&rows, service, T0 + 600 * S, T0 + 1200 * S);
    assert_eq!(q.len(), 10, "one row per minute");
    assert!(q.iter().all(|r| r.p50 > 0.0 && r.p50 <= r.p95 && r.p95 <= r.p99), "{:?}", q[0]);
}

#[test]
fn topk_endpoints_are_ordered_by_count_then_name() {
    let (_, rows) = run_backfill();
    let top = ref_topk_endpoints(&rows, T0, T0 + 1800 * S, 100);
    assert!(!top.is_empty() && top.len() <= 100);
    assert!(top.windows(2).all(|w| w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0)));
}

fn run_profile(profile: Profile) -> (Generator, RowStore, Fleet) {
    let fleet = Fleet::generate(&profile, 42, T0);
    let mut g = Generator::new(fleet.clone(), profile.clone(), 42, T0);
    let mut rows = RowStore::default();
    for b in g.catalogue() {
        rows.push(&b);
    }
    let end = T0 + profile.backfill_s as i64 * S;
    let mut at = T0;
    while at < end {
        let next = (at + 300 * S).min(end);
        for b in g.tick(at, next) {
            rows.push(&b);
        }
        at = next;
    }
    (g, rows, fleet)
}

#[test]
fn routine_log_counts_add_up_to_one_hundred_lines_per_host_per_second() {
    let (g, rows) = run_backfill();
    let p = Profile::tiny();
    let routine: u64 = rows.pattern_counts.iter().filter(|r| r.template_id != g.plan().new_template_id).map(|r| r.count).sum();
    let per_host_minute = routine as f64 / (f64::from(p.hosts) * p.backfill_s as f64 / 60.0);
    assert!((per_host_minute - 6_000.0).abs() < 600.0, "{per_host_minute} routine lines per host per minute");
}

#[test]
fn planted_template_counts_equal_its_stored_lines_on_every_instance_even_when_instances_are_replaced() {
    // Enough churn that instances of the planted service are replaced while the fault is active.
    let (g, rows, _) = run_profile(Profile { churn_per_hour: 3.0, ..Profile::tiny() });
    let template = g.plan().new_template_id;
    let mut counted: std::collections::BTreeMap<u64, u64> = Default::default();
    for r in rows.pattern_counts.iter().filter(|r| r.template_id == template) {
        *counted.entry(r.entity_id).or_default() += r.count;
    }
    let mut stored: std::collections::BTreeMap<u64, u64> = Default::default();
    for l in rows.logs.iter().filter(|l| l.template_id == template) {
        *stored.entry(l.entity_id).or_default() += 1;
    }
    assert!(stored.len() > 8, "the test needs replaced instances, got {} instances", stored.len());
    assert_eq!(counted, stored);
}

#[test]
fn flows_stop_on_the_removed_edge_and_start_on_the_added_one() {
    let (g, rows, fleet) = run_profile(Profile::tiny());
    let p = g.plan();
    // Instance to service, from the entity events. Service names to the ids the plan uses, from the fleet.
    let service_of: std::collections::HashMap<u64, u64> = rows
        .entity_events
        .iter()
        .map(|e| (e.entity_id, fleet.services.iter().find(|s| s.name == e.name).unwrap().id.0))
        .collect();
    let on = |edge: (u64, u64, u16), after: bool| {
        rows.flows
            .iter()
            .filter(|f| (f.minute_s * S >= p.fault_time_ns) == after)
            .filter(|f| (service_of[&f.src_entity], service_of[&f.dst_entity], f.port) == edge)
            .count()
    };
    assert!(on(p.edge_removed, false) > 0, "the edge carried traffic before it was removed");
    assert_eq!(on(p.edge_removed, true), 0, "a removed edge carries nothing");
    assert_eq!(on(p.edge_added, false), 0, "an edge carries nothing before it exists");
    assert!(on(p.edge_added, true) > 0, "the added edge carries traffic");
}

#[test]
fn background_changes_arrive_at_about_one_per_host_per_day() {
    // The tiny profile has too few hosts to see one in an hour. This keeps the 300 hosts of the
    // small profile and thins everything else out, so the hour is quick to generate.
    let light = Profile { series_per_host: 20, full_log_lines_per_host_s: 0.2, spans_per_host_s: 0.2, backfill_s: 3_600, ..Profile::small() };
    let (g, rows, _) = run_profile(light);
    let background: Vec<_> = rows.changes.iter().filter(|c| c.kind == "config").collect();
    // 300 hosts for one hour of a day is 12.5 expected.
    assert!((5..=22).contains(&background.len()), "{} background changes", background.len());
    assert!(background.iter().all(|c| g.is_live(c.entity_id, c.ts_ns)));
}

/// The fleets this is really built for: one person's two hosts, and a team's thirty.
mod small_fleets {
    use super::*;

    fn hour_of(profile: Profile) -> (Generator, RowStore) {
        let (g, rows, _) = run_profile(Profile { backfill_s: 3_600, ..profile });
        (g, rows)
    }

    #[test]
    fn the_two_small_profiles_exist_and_keep_a_day_of_history() {
        let (solo, team) = (Profile::by_name("solo").unwrap(), Profile::by_name("team").unwrap());
        assert_eq!((solo.hosts, team.hosts), (2, 30));
        assert_eq!((solo.backfill_s, team.backfill_s), (86_400, 86_400));
    }

    #[test]
    fn every_planted_fault_can_be_found_on_two_hosts_and_on_thirty() {
        for profile in [Profile::solo(), Profile::team()] {
            let name = profile.name;
            let (g, rows) = hour_of(profile);
            let p = g.plan();
            let t = p.fault_time_ns;
            // F1: the deploys.
            assert_eq!(sorted(ref_deploys(&rows, t - 90 * S, t)), sorted(p.deploy_entities.clone()), "{name}");
            assert!(!p.deploy_entities.is_empty(), "{name}");
            // F2: the new template.
            assert_eq!(ref_top_new_template(&rows, &p.new_template_service, t, 600 * S), Some(p.new_template_id), "{name}");
            // F3: the attribute pair, ahead of everything else and with enough failing spans.
            let ranked = ref_attr_lift(&rows, &p.skew_service, t, t + 900 * S, 50);
            assert!(ranked.len() >= 2, "{name}: only {} attribute values have 50 failing spans", ranked.len());
            assert_eq!(sorted(ranked[..2].iter().map(|r| r.attr.clone()).collect()), sorted(p.skew_attrs.clone()), "{name}: {:?}", &ranked[..2]);
            assert!(ranked.get(2).is_none_or(|r| r.lift < ranked[1].lift / 1.2), "{name}: {:?}", &ranked[..3.min(ranked.len())]);
            // F4: the topology change shows in the neighbours.
            assert_ne!(ref_neighbours_valid_at(&rows, p.topology_probe_entity, t - S), ref_neighbours_valid_at(&rows, p.topology_probe_entity, t + S), "{name}");
            assert_ne!(ref_neighbours_valid_at(&rows, p.late_edge.0, t - 900 * S), ref_neighbours_known_at(&rows, p.late_edge.0, t - 900 * S), "{name}");
            // F5: the correlated series.
            let top = ref_top_correlated(&rows, p.anomaly_series, &p.candidate_pool, t - 600 * S, t + 600 * S, 3);
            assert_eq!(sorted(top.iter().map(|(id, _)| *id).collect()), sorted(p.correlated_series.clone()), "{name}");
            assert!(top.iter().all(|(_, r)| *r > 0.9), "{name}: {top:?}");
            // The reset and the needles.
            assert_eq!(ref_resets(&rows, &p.reset_series_group).len(), 1, "{name}");
            assert_eq!((ref_count_trace(&rows, &p.needle_trace_id), ref_count_attr(&rows, "request_id", &p.needle_request_id), ref_count_token(&rows, &p.needle_token)), (1, 1, 1), "{name}");
        }
    }
}
