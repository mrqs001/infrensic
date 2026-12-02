/* SPDX-License-Identifier: (LGPL-2.1 OR BSD-2-Clause) */
/* Key and value of the NAT map. Mirrored by `CtKey` and `CtBackend` in src/conntrack.rs. */
#ifndef INFR_CONNTRACK_H
#define INFR_CONNTRACK_H

struct ct_key {
    __u32 netns;
    __u16 family; /* 2 or 10 */
    __u16 sport;  /* host byte order */
    __u16 dport;  /* host byte order */
    __u8 pad[6];
    __u8 saddr[16]; /* IPv4 in the first 4 bytes, rest zero */
    __u8 daddr[16];
};

struct ct_backend {
    __u8 addr[16];
    __u16 port; /* host byte order */
    __u16 family;
    __u8 pad[4];
};

_Static_assert(sizeof(struct ct_key) == 48, "ct_key layout changed: update CtKey in src/conntrack.rs");
_Static_assert(sizeof(struct ct_backend) == 24, "ct_backend layout changed: update CtBackend in src/conntrack.rs");

#endif
