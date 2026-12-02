//! What the memory store's read of a project's sources does, beside what it counts: it copies no
//! request it does not read, and it counts every row it reads. Measured by the bytes this
//! thread allocates during the read, so this file has an allocator of its own.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use common::{lines_request, send, sender_of, wall};
use infr_server::otlp::Signal;
use infr_server::store::{SourcesRead, Store};
use infr_server::store_memory::MemoryStore;

struct Counting;

thread_local! {
    static ALLOCATED: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATED.try_with(|a| a.set(a.get() + layout.size()));
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCATED.try_with(|a| a.set(a.get() + new_size.saturating_sub(layout.size())));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

fn allocated() -> usize {
    ALLOCATED.with(Cell::get)
}

/// 200 outsiders each send 50 lines of 2 KiB in the window: 20 MiB a read that copied them
/// would allocate. The project's own sender sends 3 lines.
#[tokio::test]
async fn a_placement_in_memory_copies_only_what_it_reads() {
    let store = MemoryStore::default();
    let tenant = "t-work";
    let own = sender_of(&store, tenant, "own", 0x9701, "", Some("p")).await;
    send(&store, &own, Signal::Logs, lines_request(&[("service.name", "own")], &[(wall(40), vec![]), (wall(50), vec![]), (wall(60), vec![])])).await;
    let pad = "x".repeat(2048);
    for i in 0..200u64 {
        let outsider = infr_server::store::Sender { tenant: tenant.into(), name: format!("o-{i}"), id: infr_model::v2::Id128(0x20_0000 + u128::from(i)), scope: "cluster:lab".into(), project: None };
        let lines: Vec<(u64, Vec<(&str, &str)>)> = (0..50).map(|j| (wall(40) + j * 1_000_000, vec![("pad", pad.as_str())])).collect();
        send(&store, &outsider, Signal::Logs, lines_request(&[("service.name", &format!("o-{i}"))], &lines)).await;
    }
    let read = SourcesRead { from_ns: wall(0), to_ns: wall(300), k: u64::MAX, senders: vec![own.id], resources: vec![], max_sources: 10_000, max_rows: 5_000_000 };
    let before = allocated();
    let found = store.app_sources_for(tenant, &read).await.unwrap().unwrap();
    let used = allocated() - before;
    assert_eq!((found.sources.len(), found.examined_rows), (1, 3), "{found:?}");
    assert!(used < 256 * 1024, "a read of 3 rows allocated {used} bytes");
}
