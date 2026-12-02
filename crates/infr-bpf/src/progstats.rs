//! What the kernel says about the agent's loaded programs.

use libbpf_rs::{AsRawLibbpf, libbpf_sys};

/// Runs the kernel skipped, per program, for every program of `object` that has any.
///
/// A tracing program is not run when another eBPF program is already running on the same CPU.
/// The usual victim is a program in interrupt context, such as one on a socket state change that
/// arrives while a probe on a system call is running. Kernels from 6.7 count these skips.
pub fn missed(object: &libbpf_rs::Object) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    for prog in object.progs() {
        // Programs the loader kept out of the kernel have no descriptor. The raw call says so
        // with a negative number, where the safe wrapper would hand out an invalid descriptor.
        // SAFETY: the pointer comes from a live program of this object.
        let fd = unsafe { libbpf_sys::bpf_program__fd(prog.as_libbpf_object().as_ptr()) };
        if fd < 0 {
            continue;
        }
        // SAFETY: `info` is a zeroed struct of the size passed, which the kernel fills up to.
        let misses = unsafe {
            let mut info: libbpf_sys::bpf_prog_info = std::mem::zeroed();
            let mut len = size_of::<libbpf_sys::bpf_prog_info>() as u32;
            if libbpf_sys::bpf_prog_get_info_by_fd(fd, &mut info, &mut len) != 0 {
                continue;
            }
            info.recursion_misses
        };
        if misses > 0 {
            out.push((prog.name().to_string_lossy().into_owned(), misses));
        }
    }
    out
}
