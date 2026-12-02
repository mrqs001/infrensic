// SPDX-License-Identifier: (LGPL-2.1 OR BSD-2-Clause)
// Smallest useful program: one ring buffer event per exec. It exists to prove
// that the static binary can open, load and attach an embedded object and read
// a ring buffer on every supported kernel. It needs no vmlinux.h.
#include <linux/bpf.h>
#include <bpf/bpf_helpers.h>

struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 1 << 16);
} events SEC(".maps");

SEC("tracepoint/sched/sched_process_exec")
int on_exec(void *ctx)
{
    __u64 *e = bpf_ringbuf_reserve(&events, sizeof(*e), 0);
    if (!e)
        return 0;
    *e = bpf_ktime_get_ns();
    bpf_ringbuf_submit(e, 0);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
