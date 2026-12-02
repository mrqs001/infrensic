//! `infr-server load`: a file of one host's records, stored as many hosts and many playings,
//! through the gateway's own storing, without the agent's sender or its clock.

use std::collections::{BTreeMap, BTreeSet};

use infr_model::v2::replay::Playing;
use infr_model::v2::{Body, Id128, Record};
use infr_resolve::testkit::Host;
use infr_resolve::{Evidence, Rules, graph};
use infr_server::load::{Load, load};
use infr_server::store::{Registry, Store};
use infr_server::store_memory::MemoryStore;

const TENANT: &str = "default";

/// Ten minutes of one host: a scan every 5 s, a checkpoint every 100 s, a connection that opens and closes.
fn file() -> Vec<Record> {
    let mut h = Host::new(1);
    h.producer_info("one", "0.5.0");
    let front = h.pkey(100, 1);
    h.see(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"));
    let mut t = 0.0;
    while t <= 600.0 {
        h.at(t).scan();
        if (t as u64).is_multiple_of(100) {
            let all = h.current_scan();
            h.checkpoint(vec![(h.process(100, 1, "/usr/bin/front", "/system.slice/front.service"), all)]);
        }
        if t == 50.0 {
            h.at(51.0).opened(1, Some(front.clone()), "10.77.0.31:40001", "10.77.0.32:7002");
            h.at(52.0).closed(1, "10.77.0.31:40001", "10.77.0.32:7002");
        }
        t += 5.0;
    }
    h.records()
}

async fn stored(store: &MemoryStore) -> Vec<infr_resolve::Stored> {
    store.read(TENANT, None).await.unwrap()
}

#[tokio::test]
async fn every_host_gets_every_playing_as_one_run_numbered_without_a_gap() {
    let records = file();
    let store = MemoryStore::default();
    let how = Load { hosts: 3, playing: Playing { plays: 4, ..Playing::default() }, batch_ns: 30_000_000_000 };
    let loaded = load(&store, TENANT, &records, &how).await.unwrap();
    let all = stored(&store).await;
    assert_eq!(all.len(), 3 * 4 * records.len());
    assert_eq!(loaded.records as usize, all.len());
    assert!(loaded.batches > 3 * 4, "stored in many batches, as an agent sends: {}", loaded.batches);
    assert_eq!(store.published(TENANT).await.unwrap(), all.len() as u64);
    let mut runs: BTreeMap<(Id128, Id128), Vec<u64>> = BTreeMap::new();
    for s in &all {
        runs.entry((s.record.producer, s.record.epoch)).or_default().push(s.record.seq);
    }
    assert_eq!(runs.len(), 3, "one run per host");
    for seqs in runs.values() {
        let mut sorted = seqs.clone();
        sorted.sort();
        assert_eq!(sorted, (0..(4 * records.len()) as u64).collect::<Vec<_>>());
    }
    // Each host is enrolled, so the page lists it.
    let enrolled: BTreeSet<Id128> = store.producers(TENANT).await.unwrap().into_iter().collect();
    assert_eq!(enrolled, runs.keys().map(|(p, _)| *p).collect());
    // One host's first record, once per run: the run says who it is once.
    assert_eq!(all.iter().filter(|s| matches!(s.record.body, Body::Producer(_))).count(), 3);
}

#[tokio::test]
async fn the_records_of_many_hosts_are_interleaved_in_the_log_as_they_would_arrive() {
    let records = file();
    let store = MemoryStore::default();
    let how = Load { hosts: 2, playing: Playing { plays: 1, ..Playing::default() }, batch_ns: 30_000_000_000 };
    load(&store, TENANT, &records, &how).await.unwrap();
    let mut all = stored(&store).await;
    all.sort_by_key(|s| s.k);
    // By K, the log goes back and forth between the hosts, and never runs far ahead in time.
    let switches = all.windows(2).filter(|w| w[0].record.producer != w[1].record.producer).count();
    assert!(switches >= 600 / 30, "{switches} switches between the hosts");
    let late = all.iter().scan(0u64, |newest, s| {
        *newest = (*newest).max(s.record.wall_ns);
        Some(*newest - s.record.wall_ns)
    });
    assert!(late.max().unwrap() <= 30_000_000_000, "a record stored more than a batch behind the newest");
}

#[tokio::test]
async fn restarts_and_cut_short_checkpoints_are_played_as_asked() {
    let records = file();
    let store = MemoryStore::default();
    let how = Load { hosts: 1, playing: Playing { plays: 3, restart: true, truncated: true }, batch_ns: 30_000_000_000 };
    load(&store, TENANT, &records, &how).await.unwrap();
    let all = stored(&store).await;
    let epochs: BTreeSet<Id128> = all.iter().map(|s| s.record.epoch).collect();
    assert_eq!(epochs.len(), 3, "a run of its own each playing");
    let ends: Vec<bool> = all.iter().filter_map(|s| if let Body::CheckpointEnd(c) = &s.record.body { Some(c.truncated) } else { None }).collect();
    assert!(!ends.is_empty() && ends.iter().all(|&t| t));
    // The answer over what was loaded is an answer: the host's service is there at the last scan.
    let v = all.iter().map(|s| s.record.wall_ns).max().unwrap();
    let g = graph(&Evidence { records: &all, associations: &[] }, v, u64::MAX, &Rules::default());
    assert!(g.workloads.iter().any(|w| w.key.name == "front.service"));
}

#[tokio::test]
async fn two_loads_of_one_file_are_the_same_hosts() {
    let records = file();
    let how = Load { hosts: 2, playing: Playing { plays: 1, ..Playing::default() }, batch_ns: 30_000_000_000 };
    let (a, b) = (MemoryStore::default(), MemoryStore::default());
    load(&a, TENANT, &records, &how).await.unwrap();
    load(&b, TENANT, &records, &how).await.unwrap();
    let ids = |s: Vec<infr_resolve::Stored>| s.into_iter().map(|s| (s.record.producer, s.record.epoch)).collect::<BTreeSet<_>>();
    assert_eq!(ids(stored(&a).await), ids(stored(&b).await));
}

#[tokio::test]
async fn recorded_files_are_imported_as_they_are_both_streams_and_once() {
    use infr_model::v2::{Samples, Subject, Tick, V2};
    use infr_server::load::import;
    use infr_server::store::Stream;
    let records = file();
    let run = &records[0];
    let samples: Vec<Record> = (0..6u64)
        .map(|i| {
            let body = if i % 2 == 0 { Body::Samples(Samples { subject: Subject::Host, values: BTreeMap::from([("load1".to_string(), i as f64)]) }) } else { Body::Tick(Tick { id: i / 2 + 1, interval_s: 15, late_s: 0.0, scopes: vec![] }) };
            Record { v: V2, producer: run.producer, epoch: run.epoch, seq: i, boot_id: run.boot_id.clone(), boot_ns: i * 1_000_000_000, wall_ns: run.wall_ns + i, body }
        })
        .collect();
    let store = MemoryStore::default();
    for _ in 0..2 {
        import(&store, TENANT, &records, Stream::Records, 50).await.unwrap();
        import(&store, TENANT, &samples, Stream::Samples, 4).await.unwrap();
    }
    let stored = stored(&store).await;
    assert_eq!(stored.iter().map(|s| s.record.clone()).collect::<Vec<_>>(), records, "the records as recorded, once");
    let k = store.published(TENANT).await.unwrap();
    assert_eq!(k as usize, records.len() + samples.len(), "imported twice, stored once");
    let rows = store.read_samples(TENANT, &infr_server::store::SampleQuery { producer: Some(run.producer), subjects: None, subject_prefixes: None, limit: None, from_wall_ns: 0, to_wall_ns: u64::MAX, k }).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.metric == "load1").count(), 3);
    assert_eq!(rows.iter().filter(|r| r.metric == "tick").count(), 3);
    assert!(store.producers(TENANT).await.unwrap().contains(&run.producer));
}
