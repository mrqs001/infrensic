// SPDX-License-Identifier: (LGPL-2.1 OR BSD-2-Clause)
// Remembers where the kernel's connection tracker sent a TCP flow, so a connection made to a
// virtual address can be attributed to the real backend. Read-only: nothing about the flow changes.
#include <bpfcore/vmlinux.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_endian.h>
#include "conntrack.h"

#define K_IPPROTO_TCP 6

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 65536);
    __type(key, struct ct_key);
    __type(value, struct ct_backend);
} ct_nat SEC(".maps");

// Called when a new flow is confirmed, which happens before its first packet leaves.
SEC("kprobe/__nf_conntrack_confirm")
int BPF_KPROBE(infr_ct_confirm, struct sk_buff *skb)
{
    unsigned long nfct = BPF_CORE_READ(skb, _nfct);
    struct nf_conn *ct = (struct nf_conn *)(nfct & ~7UL);
    if (!ct)
        return 0;

    struct nf_conntrack_tuple orig = {};
    struct nf_conntrack_tuple reply = {};
    BPF_CORE_READ_INTO(&orig, ct, tuplehash[0].tuple);
    BPF_CORE_READ_INTO(&reply, ct, tuplehash[1].tuple);
    if (orig.dst.protonum != K_IPPROTO_TCP)
        return 0;

    struct ct_key key = {};
    key.netns = BPF_CORE_READ(ct, ct_net.net, ns.inum);
    key.family = orig.src.l3num;
    key.sport = bpf_ntohs(orig.src.u.all);
    key.dport = bpf_ntohs(orig.dst.u.all);
    __builtin_memcpy(key.saddr, &orig.src.u3, sizeof(key.saddr));
    __builtin_memcpy(key.daddr, &orig.dst.u3, sizeof(key.daddr));

    // Untranslated flows answer from the address they were sent to. Only translated ones are kept.
    // An older, translated flow may have used the same addresses and ports, and its entry must not
    // answer for this one, so it is removed.
    if (orig.dst.u.all == reply.src.u.all && orig.dst.u3.all[0] == reply.src.u3.all[0] &&
        orig.dst.u3.all[1] == reply.src.u3.all[1] && orig.dst.u3.all[2] == reply.src.u3.all[2] &&
        orig.dst.u3.all[3] == reply.src.u3.all[3]) {
        bpf_map_delete_elem(&ct_nat, &key);
        return 0;
    }

    struct ct_backend backend = {};
    backend.family = orig.src.l3num;
    backend.port = bpf_ntohs(reply.src.u.all);
    __builtin_memcpy(backend.addr, &reply.src.u3, sizeof(backend.addr));

    bpf_map_update_elem(&ct_nat, &key, &backend, BPF_ANY);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
