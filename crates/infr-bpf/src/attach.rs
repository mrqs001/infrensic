//! Attaching kprobes without ever writing to the host.

use std::ffi::CString;
use std::ptr::NonNull;

use anyhow::{Context, Result, anyhow};
use libbpf_rs::{AsRawLibbpf, Link, libbpf_sys};

/// Attaches `program` to the entry of kernel function `symbol`, or to its return.
///
/// libbpf's default mode falls back to creating a named event in tracefs when the kernel's kprobe
/// event source cannot be read. That would be a write to the host, and the event would stay behind
/// if the agent were killed. This asks for the perf event mode and nothing else: the probe lives in
/// a file descriptor of this process and is gone when the process is. Where that mode is not
/// available the attach fails, and the caller reports the capability as degraded.
pub fn kprobe<P>(program: &P, retprobe: bool, symbol: &str) -> Result<Link>
where
    P: AsRawLibbpf<LibbpfType = libbpf_sys::bpf_program>,
{
    let name = CString::new(symbol).with_context(|| format!("kernel symbol {symbol:?}"))?;
    // SAFETY: the options struct is zeroed and sized as libbpf expects, the program pointer comes
    // from a live program, and the returned link is owned from here on.
    unsafe {
        let mut opts: libbpf_sys::bpf_kprobe_opts = std::mem::zeroed();
        opts.sz = size_of::<libbpf_sys::bpf_kprobe_opts>() as libbpf_sys::size_t;
        opts.retprobe = retprobe;
        opts.attach_mode = libbpf_sys::PROBE_ATTACH_MODE_PERF;
        let link = libbpf_sys::bpf_program__attach_kprobe_opts(program.as_libbpf_object().as_ptr(), name.as_ptr(), &opts);
        match NonNull::new(link) {
            Some(link) => Ok(Link::from_ptr(link)),
            None => Err(anyhow!("{}", std::io::Error::last_os_error())),
        }
    }
}
