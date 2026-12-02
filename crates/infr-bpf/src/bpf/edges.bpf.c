// SPDX-License-Identifier: (LGPL-2.1 OR BSD-2-Clause)
// Connection edges: who opened a TCP connection to whom, and how it ended.
//
// Every program here only reads. No helper that writes to user memory, changes a
// return value, sends a signal or touches a packet is used.
#include <bpfcore/vmlinux.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_endian.h>
#include "edges.h"

#define K_AF_INET 2
#define K_AF_INET6 10
#define K_IPPROTO_TCP 6
#define K_TCP_ESTABLISHED 1
#define K_TCP_SYN_SENT 2
#define K_TCP_SYN_RECV 3
#define K_TCP_FIN_WAIT1 4
#define K_TCP_FIN_WAIT2 5
#define K_TCP_CLOSE 7
#define K_TCP_CLOSE_WAIT 8
#define K_TCP_LAST_ACK 9
#define K_TCP_CLOSING 11
#define K_EINTR 4
#define K_EALREADY 114
#define K_EINPROGRESS 115

struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 1 << 22);
} edge_events SEC(".maps");

// What a thread passed to connect(), kept from syscall entry to syscall exit.
struct conn_args {
    __u8 addr[16];
    __u16 port;
    __u8 family;
    __u8 is_tcp; // the call reached the TCP connect path
    __u8 sent;   // a SYN was sent, so the socket state program will report the outcome
};

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 16384);
    __type(key, __u64);
    __type(value, struct conn_args);
} connect_args SEC(".maps");

// Who owns a socket. Captured in process context, read later in interrupt context.
struct sock_info {
    __u64 start_ns;
    __u32 pid;
    __u16 req_port;
    // The socket's ports when its owner was recorded. The map is keyed by the socket's address in
    // kernel memory, which a later socket can reuse. Different ports mean a different socket.
    __u16 lport;
    __u16 rport; // network byte order, as the kernel stores it
    __u8 role;
    __u8 established;
    __u8 has_req;
    __u8 req_family;
    __u8 open_sent; // the Open reached the ring buffer
    __u8 aborted;   // closed by the application before the handshake finished
    __u8 comm[16];
    __u8 req_addr[16];
};

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 65536);
    __type(key, __u64);
    __type(value, struct sock_info);
} socks SEC(".maps");

// Events the ring buffer had no room for.
struct {
    __uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
    __uint(max_entries, 1);
    __type(key, __u32);
    __type(value, __u64);
} edge_drops SEC(".maps");

// Kernels before 5.5 name the field differently.
struct task_struct___old {
    __u64 real_start_time;
} __attribute__((preserve_access_index));

static __always_inline struct task_struct *process_leader(void)
{
    struct task_struct *task = (struct task_struct *)bpf_get_current_task();
    return BPF_CORE_READ(task, group_leader);
}

static __always_inline __u64 process_start_ns(void)
{
    struct task_struct *leader = process_leader();
    if (bpf_core_field_exists(leader->start_boottime))
        return BPF_CORE_READ(leader, start_boottime);
    struct task_struct___old *old = (void *)leader;
    return BPF_CORE_READ(old, real_start_time);
}

// The name of the process, not of the calling thread. A runtime names its threads
// ("tokio-rt-worker", "wrk:worker_0"), and that says nothing about which program it is.
static __always_inline void process_comm(__u8 *comm)
{
    struct task_struct *leader = process_leader();
    BPF_CORE_READ_STR_INTO((char (*)[16])comm, leader, comm);
}

static __always_inline void count_drop(void)
{
    __u32 zero = 0;
    __u64 *n = bpf_map_lookup_elem(&edge_drops, &zero);
    if (n)
        *n += 1;
}

// The socket's local port, in host byte order. Read from the field that keeps it for the socket's
// whole life. The other copy, `skc_num`, is zeroed when the port is released, and that happens
// before a close is announced.
static __always_inline __u16 local_port(struct sock *sk)
{
    struct inet_sock *inet = (struct inet_sock *)sk;
    return bpf_ntohs(BPF_CORE_READ(inet, inet_sport));
}

static __always_inline void fill_owner(struct sock_info *info, __u8 role, struct sock *sk)
{
    info->lport = local_port(sk);
    info->rport = BPF_CORE_READ(sk, __sk_common.skc_dport);
    info->pid = bpf_get_current_pid_tgid() >> 32;
    info->start_ns = process_start_ns();
    info->role = role;
    process_comm(info->comm);
}

static __always_inline void copy_owner(struct edge_event *e, const struct sock_info *info)
{
    e->pid = info->pid;
    e->start_ns = info->start_ns;
    e->role = info->role;
    e->has_req = info->has_req;
    e->req_family = info->req_family;
    e->req_port = info->req_port;
    __builtin_memcpy(e->comm, info->comm, sizeof(e->comm));
    __builtin_memcpy(e->req_addr, info->req_addr, sizeof(e->req_addr));
}

// Addresses, ports, family and namespace, read from the socket itself. The tracepoint
// context also carries the addresses, but the verifier does not allow copying arrays out of it.
static __always_inline void fill_endpoints(struct edge_event *e, struct sock *sk)
{
    e->family = BPF_CORE_READ(sk, __sk_common.skc_family);
    e->lport = local_port(sk);
    e->rport = bpf_ntohs(BPF_CORE_READ(sk, __sk_common.skc_dport));
    if (e->family == K_AF_INET6) {
        BPF_CORE_READ_INTO(&e->laddr, sk, __sk_common.skc_v6_rcv_saddr);
        BPF_CORE_READ_INTO(&e->raddr, sk, __sk_common.skc_v6_daddr);
    } else {
        // An IPv4 address is four bytes. Reading it straight into the 16-byte field would copy
        // twelve bytes of whatever follows it in the kernel's structure.
        __u32 local = BPF_CORE_READ(sk, __sk_common.skc_rcv_saddr);
        __u32 remote = BPF_CORE_READ(sk, __sk_common.skc_daddr);
        __builtin_memcpy(e->laddr, &local, sizeof(local));
        __builtin_memcpy(e->raddr, &remote, sizeof(remote));
    }
    e->netns = BPF_CORE_READ(sk, __sk_common.skc_net.net, ns.inum);
}

SEC("tracepoint/syscalls/sys_enter_connect")
int infr_connect_enter(struct trace_event_raw_sys_enter *ctx)
{
    __u64 id = bpf_get_current_pid_tgid();
    const void *uaddr = (const void *)ctx->args[1];
    struct conn_args args = {};
    __u16 family = 0;

    if (bpf_probe_read_user(&family, sizeof(family), uaddr))
        return 0;
    if (family == K_AF_INET) {
        struct sockaddr_in sin = {};
        if (bpf_probe_read_user(&sin, sizeof(sin), uaddr))
            return 0;
        args.port = bpf_ntohs(sin.sin_port);
        __builtin_memcpy(args.addr, &sin.sin_addr, 4);
    } else if (family == K_AF_INET6) {
        struct sockaddr_in6 sin6 = {};
        if (bpf_probe_read_user(&sin6, sizeof(sin6), uaddr))
            return 0;
        args.port = bpf_ntohs(sin6.sin6_port);
        __builtin_memcpy(args.addr, &sin6.sin6_addr, 16);
    } else {
        return 0;
    }
    args.family = family;
    bpf_map_update_elem(&connect_args, &id, &args, BPF_ANY);
    return 0;
}

static __always_inline int mark_tcp(void)
{
    __u64 id = bpf_get_current_pid_tgid();
    struct conn_args *args = bpf_map_lookup_elem(&connect_args, &id);
    if (args)
        args->is_tcp = 1;
    return 0;
}

SEC("kprobe/tcp_v4_connect")
int BPF_KPROBE(infr_tcp_v4_connect)
{
    return mark_tcp();
}

SEC("kprobe/tcp_v6_connect")
int BPF_KPROBE(infr_tcp_v6_connect)
{
    return mark_tcp();
}

// The SYN is about to go out. This runs in the connecting process, so it is the
// one place where the socket's owner and the requested address are both known.
SEC("kprobe/tcp_connect")
int BPF_KPROBE(infr_tcp_connect, struct sock *sk)
{
    __u64 id = bpf_get_current_pid_tgid();
    __u64 key = (__u64)sk;
    struct sock_info info = {};

    fill_owner(&info, EDGE_CLIENT, sk);
    struct conn_args *args = bpf_map_lookup_elem(&connect_args, &id);
    if (args) {
        args->sent = 1;
        info.has_req = 1;
        info.req_family = args->family;
        info.req_port = args->port;
        __builtin_memcpy(info.req_addr, args->addr, sizeof(info.req_addr));
    }
    bpf_map_update_elem(&socks, &key, &info, BPF_ANY);
    return 0;
}

// A connect() that failed before any SYN was sent, such as "network unreachable".
// "In progress" is the normal answer for a non-blocking socket and is not a failure:
// its outcome comes from the socket state tracepoint.
SEC("tracepoint/syscalls/sys_exit_connect")
int infr_connect_exit(struct trace_event_raw_sys_exit *ctx)
{
    __u64 id = bpf_get_current_pid_tgid();
    struct conn_args *args = bpf_map_lookup_elem(&connect_args, &id);
    if (!args)
        return 0;
    long ret = ctx->ret;
    if (ret < 0 && args->is_tcp && !args->sent && ret != -K_EINPROGRESS && ret != -K_EALREADY && ret != -K_EINTR) {
        struct edge_event *e = bpf_ringbuf_reserve(&edge_events, sizeof(*e), 0);
        if (e) {
            __builtin_memset(e, 0, sizeof(*e));
            e->ts_ns = bpf_ktime_get_ns();
            e->type = EDGE_FAILED;
            e->role = EDGE_CLIENT;
            e->pid = id >> 32;
            e->start_ns = process_start_ns();
            process_comm(e->comm);
            e->family = args->family;
            e->rport = args->port;
            __builtin_memcpy(e->raddr, args->addr, sizeof(e->raddr));
            e->has_req = 1;
            e->req_family = args->family;
            e->req_port = args->port;
            __builtin_memcpy(e->req_addr, args->addr, sizeof(e->req_addr));
            bpf_ringbuf_submit(e, 0);
        } else {
            count_drop();
        }
    }
    bpf_map_delete_elem(&connect_args, &id);
    return 0;
}

// Sends one event about a tracked socket. Returns whether the ring buffer took it.
static __always_inline int emit(__u8 type, __u64 key, struct sock *sk, const struct sock_info *info)
{
    struct edge_event *e = bpf_ringbuf_reserve(&edge_events, sizeof(*e), 0);
    if (!e) {
        count_drop();
        return 0;
    }
    __builtin_memset(e, 0, sizeof(*e));
    e->ts_ns = bpf_ktime_get_ns();
    e->type = type;
    e->sock = key;
    copy_owner(e, info);
    fill_endpoints(e, sk);
    if (type == EDGE_CLOSE) {
        struct tcp_sock *tp = (struct tcp_sock *)sk;
        e->bytes_sent = BPF_CORE_READ(tp, bytes_acked);
        e->bytes_recv = BPF_CORE_READ(tp, bytes_received);
        e->retransmits = BPF_CORE_READ(tp, total_retrans);
        e->srtt_us = BPF_CORE_READ(tp, srtt_us) >> 3;
    }
    bpf_ringbuf_submit(e, 0);
    return 1;
}

// A TCP socket changed state. Only sockets whose owner was seen are tracked, and those are TCP.
//
// A plain tracepoint or kprobe can miss a handshake that completes in interrupt context
// while another eBPF program runs on the same CPU. Kernels before 6.3 always run this raw
// tracepoint. Later kernels skip it only when it interrupts another instance of itself.
//
// For that remaining case, and for a full ring buffer, a client `Open` is not tied to one exact
// transition. It is sent at the first transition that proves the handshake completed:
//   - entering ESTABLISHED from any state, which also covers a simultaneous open
//   - leaving ESTABLISHED, when the transition into it was not seen
//   - closing from any state other than the two handshake states
SEC("raw_tp/inet_sock_set_state")
int BPF_PROG(infr_sock_state, struct sock *sk, int oldstate, int newstate)
{
    __u64 key = (__u64)sk;
    struct sock_info *info = bpf_map_lookup_elem(&socks, &key);
    if (!info)
        return 0; // not a socket whose owner we saw

    // The entry may describe an earlier socket that lived at this address and whose close was
    // never seen. It says nothing about this one.
    if (info->lport != local_port(sk) || info->rport != BPF_CORE_READ(sk, __sk_common.skc_dport)) {
        bpf_map_delete_elem(&socks, &key);
        return 0;
    }

    if (!info->established) {
        int in_handshake = oldstate == K_TCP_SYN_SENT || oldstate == K_TCP_SYN_RECV;
        if (info->aborted) {
            // The application closed the socket during a simultaneous open. The states it passes
            // through from here look like those of an open connection, and it never was one.
            if (newstate == K_TCP_CLOSE) {
                emit(EDGE_FAILED, key, sk, info);
                bpf_map_delete_elem(&socks, &key);
            }
            return 0;
        }
        int completed = newstate == K_TCP_ESTABLISHED || oldstate == K_TCP_ESTABLISHED || oldstate == K_TCP_FIN_WAIT1 ||
                        oldstate == K_TCP_FIN_WAIT2 || oldstate == K_TCP_CLOSE_WAIT || oldstate == K_TCP_LAST_ACK ||
                        oldstate == K_TCP_CLOSING;
        if (!completed) {
            if (in_handshake && newstate == K_TCP_CLOSE) {
                emit(EDGE_FAILED, key, sk, info);
            } else if (in_handshake && newstate != K_TCP_SYN_RECV && newstate != K_TCP_SYN_SENT) {
                info->aborted = 1;
                return 0;
            }
            // Keep the entry only while the handshake is still under way.
            if (!in_handshake || newstate == K_TCP_CLOSE)
                bpf_map_delete_elem(&socks, &key);
            return 0;
        }
        // The handshake completed, now or at a transition that was missed.
        info->established = 1;
    }
    // The Open is sent once. If the ring buffer had no room for it, the next transition tries
    // again, and a close is delivered whether or not its open was.
    if (!info->open_sent)
        info->open_sent = emit(EDGE_OPEN, key, sk, info);
    if (newstate == K_TCP_CLOSE) {
        emit(EDGE_CLOSE, key, sk, info);
        bpf_map_delete_elem(&socks, &key);
    }
    return 0;
}

// accept() returned a connected socket to the server process.
SEC("kretprobe/inet_csk_accept")
int BPF_KRETPROBE(infr_accept, struct sock *sk)
{
    if (!sk)
        return 0;
    // DCCP accepts through this function too. Only TCP is tracked.
    if (BPF_CORE_READ_BITFIELD_PROBED(sk, sk_protocol) != K_IPPROTO_TCP)
        return 0;
    __u64 key = (__u64)sk;
    struct sock_info info = {};
    fill_owner(&info, EDGE_SERVER, sk);
    info.established = 1;
    // The Open goes out before the socket is entered in the map. Entered first, a reset that
    // lands in between would have its Close sent ahead of this Open.
    info.open_sent = emit(EDGE_OPEN, key, sk, &info);
    // A connection reset while it waited to be accepted is handed over already closed. No state
    // change will follow, so its Close is sent here.
    if (BPF_CORE_READ(sk, __sk_common.skc_state) == K_TCP_CLOSE) {
        emit(EDGE_CLOSE, key, sk, &info);
        return 0;
    }
    bpf_map_update_elem(&socks, &key, &info, BPF_ANY);
    // The reset may also have landed just before the line above, when no owner was known yet.
    // If the entry is still there, nobody sent the Close.
    if (BPF_CORE_READ(sk, __sk_common.skc_state) == K_TCP_CLOSE && bpf_map_delete_elem(&socks, &key) == 0)
        emit(EDGE_CLOSE, key, sk, &info);
    return 0;
}

char LICENSE[] SEC("license") = "Dual BSD/GPL";
