//! Loading OBI's vendored generic tracer through libbpf.
//!
//! This mirrors what OBI's Go loader does for the generic tracer, under a fixed
//! load policy. kprobe, kretprobe and tracepoint programs are loaded and
//! attached. OBI's uprobe, USDT and iterator programs are compiled into the
//! object but never reach the kernel. Its socket-filter programs are loaded and
//! never attached: OBI's tail-call tables name them, and libbpf fills those
//! tables at load time whether or not anything can reach them.

use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd};
use std::os::raw::{c_int, c_long};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use libbpf_rs::skel::{OpenSkel, Skel, SkelBuilder};
use libbpf_rs::libbpf_sys;
use libbpf_rs::{AsRawLibbpf, Link, MapCore, MapFlags, RingBuffer, RingBufferBuilder};

#[allow(clippy::all, dead_code, non_camel_case_types, non_snake_case, non_upper_case_globals)]
mod skel {
    include!(concat!(env!("OUT_DIR"), "/obi_generic.skel.rs"));
}

/// The layouts of OBI's ring-buffer events, generated from the object's own type information.
/// Decoders read events through these, so no offset is maintained by hand.
pub mod types {
    pub use super::skel::types::{connection_info, http_info, tcp_req};
}

/// The first byte of every OBI event. From `bpf/common/event_defs.h`.
pub const EVENT_K_HTTP_REQUEST: u8 = 6;
pub const EVENT_TCP_REQUEST: u8 = 8;
/// `http_info.type` for a request the process served and for one it made.
pub const HTTP_TYPE_SERVER: u8 = 1;
pub const HTTP_TYPE_CLIENT: u8 = 3;

/// Size the agent gives OBI's event ring buffer.
const OBI_RING_BYTES: u32 = 4 << 20;

/// Section prefixes that may be loaded. Everything else stays out of the kernel.
pub const LOADABLE_SECTIONS: &[&str] = &["kprobe", "kretprobe", "tracepoint", "socket"];
/// Of those, the ones that are loaded and never attached, so nothing can run them.
pub const LOADED_NEVER_ATTACHED: &[&str] = &["socket"];

/// One attachment OBI's Go loader makes for the generic tracer.
struct Attach {
    /// Kernel function, or `category/name` for a tracepoint.
    target: &'static str,
    program: &'static str,
    kind: Kind,
    required: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Kprobe,
    Kretprobe,
    Tracepoint,
}

const fn k(target: &'static str, program: &'static str, required: bool) -> Attach {
    Attach { target, program, kind: Kind::Kprobe, required }
}

const fn kr(target: &'static str, program: &'static str, required: bool) -> Attach {
    Attach { target, program, kind: Kind::Kretprobe, required }
}

/// The attach list from `Tracer.KProbes()` and `Tracer.Tracepoints()` in OBI's
/// `pkg/internal/ebpf/generictracer/generictracer.go`, with context propagation off.
const ATTACH: &[Attach] = &[
    kr("sys_accept", "obi_kretprobe_sys_accept4", true),
    kr("sys_accept4", "obi_kretprobe_sys_accept4", true),
    k("security_socket_accept", "obi_kprobe_security_socket_accept", true),
    k("sys_connect", "obi_kprobe_sys_connect", true),
    kr("sys_connect", "obi_kretprobe_sys_connect", true),
    k("sock_recvmsg", "obi_kprobe_sock_recvmsg", true),
    kr("sock_recvmsg", "obi_kretprobe_sock_recvmsg", true),
    k("tcp_connect", "obi_kprobe_tcp_connect", true),
    k("udp_sendmsg", "obi_kprobe_udp_sendmsg", true),
    kr("udp_sendmsg", "obi_kretprobe_udp_sendmsg", true),
    k("udp_destroy_sock", "obi_kprobe_udp_destroy_sock", false),
    k("tcp_close", "obi_kprobe_tcp_close", true),
    k("sock_def_error_report", "obi_kprobe_sock_def_error_report", true),
    k("tcp_sendmsg", "obi_kprobe_tcp_sendmsg", true),
    kr("tcp_sendmsg", "obi_kretprobe_tcp_sendmsg", true),
    k("tcp_recvmsg", "obi_kprobe_tcp_recvmsg", true),
    kr("tcp_recvmsg", "obi_kretprobe_tcp_recvmsg", true),
    k("tcp_cleanup_rbuf", "obi_kprobe_tcp_cleanup_rbuf", false),
    kr("sys_clone", "obi_kretprobe_sys_clone", true),
    kr("sys_clone3", "obi_kretprobe_sys_clone", false),
    k("sys_exit", "obi_kprobe_sys_exit", true),
    k("unix_stream_recvmsg", "obi_kprobe_unix_stream_recvmsg", true),
    kr("unix_stream_recvmsg", "obi_kretprobe_unix_stream_recvmsg", true),
    k("unix_stream_sendmsg", "obi_kprobe_unix_stream_sendmsg", true),
    kr("unix_stream_sendmsg", "obi_kretprobe_unix_stream_sendmsg", true),
    k("inet_csk_listen_stop", "obi_kprobe_inet_csk_listen_stop", true),
    k("sys_ioctl", "obi_kprobe_sys_ioctl", true),
    Attach { target: "sched/sched_process_exit", program: "obi_tp_sched_process_exit", kind: Kind::Tracepoint, required: false },
];

/// Programs that call the `bpf_loop` helper unconditionally. On kernels before 5.17 OBI's Go
/// loader (`FixupSpec`) swaps the first two for their `_legacy` versions and replaces the other
/// two with a stub. libbpf cannot swap programs by name, so they are stubbed out just before
/// load and the two HTTP tail-call slots are pointed at the legacy programs afterwards.
const NEEDS_BPF_LOOP: &[&str] = &[
    "obi_protocol_http",
    "obi_continue_protocol_http",
    "obi_protocol_http2_grpc_handle_start_frame_server_huffman",
    "obi_protocol_http2_grpc_handle_start_frame_server_huffscan",
];

/// `jump_table` slots and the legacy programs that take them over, from
/// `bpf/generictracer/k_tracer_tailcall.h` (`k_tail_protocol_http`, `k_tail_continue_protocol_http`).
const LEGACY_SLOTS: &[(u32, &str)] = &[(0, "obi_protocol_http_legacy"), (1, "obi_continue_protocol_http_legacy")];

/// Called by libbpf for each program in the `kprobe/http` and `kprobe/http2` sections just
/// before it is sent to the kernel. Replaces the programs in `NEEDS_BPF_LOOP` with
/// `r0 = 0; exit`, and drops their BTF function and line records, which describe the old code.
unsafe extern "C" fn stub_out_bpf_loop_programs(
    prog: *mut libbpf_sys::bpf_program,
    opts: *mut libbpf_sys::bpf_prog_load_opts,
    _cookie: c_long,
) -> c_int {
    // SAFETY: libbpf passes a live program and its load options for the duration of the call.
    unsafe {
        let name = CStr::from_ptr(libbpf_sys::bpf_program__name(prog));
        if !NEEDS_BPF_LOOP.iter().any(|n| n.as_bytes() == name.to_bytes()) {
            return 0;
        }
        let mut stub: [libbpf_sys::bpf_insn; 2] = std::mem::zeroed();
        stub[0].code = 0xb7; // BPF_ALU64 | BPF_MOV | BPF_K: r0 = 0
        stub[1].code = 0x95; // BPF_JMP | BPF_EXIT
        let rc = libbpf_sys::bpf_program__set_insns(prog, stub.as_mut_ptr(), stub.len() as libbpf_sys::size_t);
        if rc != 0 {
            return rc;
        }
        (*opts).func_info = std::ptr::null();
        (*opts).func_info_cnt = 0;
        (*opts).func_info_rec_size = 0;
        (*opts).line_info = std::ptr::null();
        (*opts).line_info_cnt = 0;
        (*opts).line_info_rec_size = 0;
        (*opts).prog_btf_fd = 0;
    }
    0
}

/// Registers the stub-out callback for the two sections that hold `bpf_loop` programs.
/// Must run before the object is opened, because libbpf picks a section handler at open.
/// Sets libbpf up for this kernel. Every function of this crate that opens an object calls it
/// first, so the one-time registration below never runs while another object is being opened.
pub(crate) fn prepare_libbpf() -> Result<()> {
    if kernel_version() < (5, 17) {
        register_legacy_kernel_handlers()?;
    }
    Ok(())
}

fn register_legacy_kernel_handlers() -> Result<()> {
    // Registration changes a table inside libbpf that every open reads, so it happens once, and
    // every later caller waits for it and gets the same answer, a failure included.
    static REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            for section in [c"kprobe/http", c"kprobe/http2"] {
                let opts = libbpf_sys::libbpf_prog_handler_opts {
                    sz: size_of::<libbpf_sys::libbpf_prog_handler_opts>() as libbpf_sys::size_t,
                    cookie: 0,
                    prog_setup_fn: None,
                    prog_prepare_load_fn: Some(stub_out_bpf_loop_programs),
                    prog_attach_fn: None,
                };
                // SAFETY: the section name is a static C string and libbpf copies the options.
                let handle = unsafe {
                    libbpf_sys::libbpf_register_prog_handler(section.as_ptr(), libbpf_sys::BPF_PROG_TYPE_KPROBE, 0, &opts)
                };
                if handle < 0 {
                    return Err(format!("registering a libbpf handler for {section:?}: error {handle}"));
                }
            }
            Ok(())
        })
        .clone()
        .map_err(|e| anyhow!(e))
}

/// What happened while loading, for the agent's stats record and the gate.
#[derive(Clone, Debug, Default)]
pub struct LoadReport {
    /// Programs the kernel accepted.
    pub loaded: Vec<String>,
    /// Programs kept out of the kernel by the load policy, as `section name`.
    pub excluded: Vec<String>,
    /// Attachments made, as `kprobe/tcp_sendmsg`.
    pub attached: Vec<String>,
    /// Optional attachments that failed, with the reason.
    pub skipped: Vec<String>,
    /// Programs replaced by a stub because the kernel has no `bpf_loop`.
    pub stubbed: Vec<String>,
}

/// The loaded and attached tracer. Dropping it detaches everything.
pub struct Obi {
    skel: skel::ObiGenericSkel<'static>,
    _links: Vec<Link>,
    pub report: LoadReport,
}

/// Opens the embedded OBI object and reports its programs as `(name, section)`.
/// Opening parses the ELF and its BTF. It does not touch the kernel.
pub fn open_report() -> Result<Vec<(String, String)>> {
    // Same order as `Obi::load`: on a kernel that needs the handlers, no object opens before they exist.
    if kernel_version() < (5, 17) {
        register_legacy_kernel_handlers()?;
    }
    let mut open_object = MaybeUninit::uninit();
    let open = skel::ObiGenericSkelBuilder::default()
        .open(&mut open_object)
        .context("opening the embedded OBI generic tracer object")?;
    Ok(open
        .open_object()
        .progs()
        .map(|p| (p.name().to_string_lossy().into_owned(), p.section().to_string_lossy().into_owned()))
        .collect())
}

fn kernel_version() -> (u32, u32) {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    let mut parts = release.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok());
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// Kernel symbols a syscall may be probed through, most specific first.
fn symbol_candidates(target: &str) -> Vec<String> {
    match target.strip_prefix("sys_") {
        Some(call) => vec![format!("__x64_sys_{call}"), format!("__se_sys_{call}"), target.to_string()],
        None => vec![target.to_string()],
    }
}

impl Obi {
    pub fn load() -> Result<Obi> {
        let has_bpf_loop = kernel_version() >= (5, 17);
        if !has_bpf_loop {
            register_legacy_kernel_handlers()?;
        }
        // The object lives as long as the process, so leak its storage and take a static borrow.
        let storage: &'static mut MaybeUninit<libbpf_rs::OpenObject> = Box::leak(Box::new(MaybeUninit::uninit()));
        let mut open = skel::ObiGenericSkelBuilder::default()
            .open(storage)
            .context("opening the embedded OBI generic tracer object")?;

        let mut report = LoadReport::default();
        for mut prog in open.open_object_mut().progs_mut() {
            let section = prog.section().to_string_lossy().into_owned();
            let kind = section.split('/').next().unwrap_or("");
            let allowed = LOADABLE_SECTIONS.contains(&kind);
            prog.set_autoload(allowed);
            if kind == "socket" {
                // libbpf only recognises the bare section name "socket". OBI uses "socket/<name>".
                prog.set_prog_type(libbpf_rs::ProgramType::SocketFilter);
            }
            if !allowed {
                report.excluded.push(format!("{section} {}", prog.name().to_string_lossy()));
            }
        }
        // The agent pins nothing. OBI declares `traces_ctx_v1` as pinned by name, and libbpf would
        // then create /sys/fs/bpf/traces_ctx_v1: a write outside the agent's state directory that
        // outlives the process. OBI's Go loader only pins that map when a feature we leave off is on.
        for map in open.open_object_mut().maps_mut() {
            // SAFETY: the map belongs to the open object, and a null path means "do not pin".
            let rc = unsafe { libbpf_sys::bpf_map__set_pin_path(map.as_libbpf_object().as_ptr(), std::ptr::null()) };
            if rc != 0 {
                return Err(anyhow!("clearing the pin path of map {}: error {rc}", map.name().to_string_lossy()));
            }
        }

        // OBI's event ring buffer is 1 MiB, about 2,400 HTTP events. At 30,000 events a second a
        // 100 ms pause in the reader, such as a scan of /proc, overflows it. 4 MiB is the size the
        // agent uses for its own buffer too.
        for mut map in open.open_object_mut().maps_mut() {
            if map.name().to_string_lossy() == "events" {
                map.set_max_entries(OBI_RING_BYTES).context("resizing OBI's event ring buffer")?;
            }
        }

        // Constants the Go loader rewrites before load (`Tracer.constants()`), at OBI's defaults.
        let ro = open.maps.rodata_data.as_deref_mut().context("the OBI object has no .rodata")?;
        ro.filter_pids = 0; // capture every process; OBI's default filters by discovered PID
        ro.g_bpf_loop_enabled = has_bpf_loop;
        ro.g_bpf_debug = false;
        ro.g_bpf_traceparent_enabled = false;
        ro.g_traces_ctx_v1_enabled = false;
        ro.capture_header_buffer = 0;
        ro.high_request_volume = 0;
        ro.disable_black_box_cp = 0;
        // OBI's default: wake user space once 500 events are waiting. The reader must also drain
        // on a timer, or the last events before a quiet spell would sit in the buffer.
        ro.wakeup_data_bytes = 500 * size_of::<types::http_info>() as u32;
        ro.max_transaction_time = Duration::from_secs(300).as_nanos() as u64;
        ro.ringbuf_metrics_enabled = true; // count events the ring buffer had no room for

        let skel = open.load().context("loading the OBI programs into the kernel")?;

        if !has_bpf_loop {
            report.stubbed = NEEDS_BPF_LOOP.iter().map(|s| s.to_string()).collect();
            for (slot, legacy) in LEGACY_SLOTS {
                let fd = skel
                    .object()
                    .progs()
                    .find(|p| p.name().to_string_lossy() == *legacy)
                    .with_context(|| format!("the OBI object has no program {legacy}"))?
                    .as_fd()
                    .as_raw_fd();
                skel.maps
                    .jump_table
                    .update(&slot.to_ne_bytes(), &fd.to_ne_bytes(), MapFlags::ANY)
                    .with_context(|| format!("pointing tail-call slot {slot} at {legacy}"))?;
            }
        }

        let mut links = Vec::new();
        for prog in skel.object().progs_mut() {
            let name = prog.name().to_string_lossy().into_owned();
            if prog.autoload() {
                report.loaded.push(name.clone());
            }
            for a in ATTACH.iter().filter(|a| a.program == name) {
                let attached = match a.kind {
                    Kind::Tracepoint => {
                        let (category, tp) = a.target.split_once('/').unwrap_or(("", a.target));
                        prog.attach_tracepoint(libbpf_rs::TracepointCategory::Custom(category.to_string()), tp)
                            .map_err(|e| anyhow!("{e}"))
                    }
                    kind => {
                        let mut last = anyhow!("no candidate symbol");
                        let mut link = None;
                        for symbol in symbol_candidates(a.target) {
                            match crate::attach::kprobe(&prog, kind == Kind::Kretprobe, &symbol) {
                                Ok(l) => {
                                    link = Some(l);
                                    break;
                                }
                                Err(e) => last = anyhow!("{symbol}: {e}"),
                            }
                        }
                        link.ok_or(last)
                    }
                };
                let label = match a.kind {
                    Kind::Kprobe => format!("kprobe/{}", a.target),
                    Kind::Kretprobe => format!("kretprobe/{}", a.target),
                    Kind::Tracepoint => format!("tracepoint/{}", a.target),
                };
                match attached {
                    Ok(link) => {
                        links.push(link);
                        report.attached.push(label);
                    }
                    Err(e) if a.required => return Err(e.context(format!("attaching required {label}"))),
                    Err(e) => report.skipped.push(format!("{label}: {e:#}")),
                }
            }
        }
        report.attached.sort();
        Ok(Obi { skel, _links: links, report })
    }

    /// OBI's event ring buffer, for a caller that polls several buffers together.
    pub fn events_map(&self) -> &dyn MapCore {
        &self.skel.maps.events
    }

    /// Builds a reader for OBI's event ring buffer. The callback gets each raw event.
    pub fn ring_buffer<F>(&self, on_event: F) -> Result<RingBuffer<'_>>
    where
        F: FnMut(&[u8]) -> i32 + 'static,
    {
        let mut builder = RingBufferBuilder::new();
        builder.add(&self.skel.maps.events, on_event).context("registering OBI's event ring buffer")?;
        builder.build().context("building the ring buffer reader")
    }

    /// Runs of these programs that the kernel skipped, per program.
    pub fn missed(&self) -> Vec<(String, u64)> {
        crate::progstats::missed(self.skel.object())
    }

    /// Events OBI's programs could not place in a ring buffer, summed over buffers and CPUs.
    /// OBI keeps `{writes, failures}` per ring buffer in a per-CPU array.
    pub fn kernel_dropped(&self) -> u64 {
        let stats = &self.skel.maps.ringbuf_write_stats_storage;
        let mut dropped = 0;
        for ringbuf in 0..stats.max_entries() {
            if let Ok(Some(per_cpu)) = stats.lookup_percpu(&ringbuf.to_ne_bytes(), MapFlags::ANY) {
                dropped += per_cpu
                    .iter()
                    .filter_map(|v| v.get(8..16).and_then(|b| b.try_into().ok()).map(u64::from_ne_bytes))
                    .sum::<u64>();
            }
        }
        dropped
    }
}
