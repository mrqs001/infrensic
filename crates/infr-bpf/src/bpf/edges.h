/* SPDX-License-Identifier: (LGPL-2.1 OR BSD-2-Clause) */
/* The event the edges programs send to user space. Mirrored by `EdgeEvent` in src/edges.rs. */
#ifndef INFR_EDGES_H
#define INFR_EDGES_H

enum edge_type { EDGE_OPEN = 1, EDGE_CLOSE = 2, EDGE_FAILED = 3 };
enum edge_role { EDGE_CLIENT = 1, EDGE_SERVER = 2 };

struct edge_event {
    __u64 ts_ns;       /* monotonic clock */
    __u64 start_ns;    /* start time of the owning process, since boot. 0 when unknown */
    __u64 sock;        /* kernel socket address. Never leaves the agent as is */
    __u64 bytes_sent;  /* close only */
    __u64 bytes_recv;  /* close only */
    __u32 pid;
    __u32 netns;
    __u32 retransmits; /* close only */
    __u32 srtt_us;     /* close only */
    __u16 family;      /* 2 or 10 */
    __u16 lport;       /* host byte order */
    __u16 rport;       /* host byte order */
    __u16 req_port;    /* host byte order */
    __u8 type;
    __u8 role;
    __u8 has_req;
    __u8 req_family;
    __u8 pad[4];
    __u8 comm[16];
    __u8 laddr[16];    /* IPv4 in the first 4 bytes */
    __u8 raddr[16];
    __u8 req_addr[16]; /* the address passed to connect(), when known */
};

_Static_assert(sizeof(struct edge_event) == 136, "edge_event layout changed: update EdgeEvent in src/edges.rs");

#endif
