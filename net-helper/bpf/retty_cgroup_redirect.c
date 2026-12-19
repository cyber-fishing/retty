// SPDX-License-Identifier: MIT
// Retty optional Linux cgroup v2 transparent network sharing eBPF program.
//
// Scoped strictly to `/sys/fs/cgroup/retty.slice/session-<uid>-<id>`:
// - Only processes whose `cgroup_id` is explicitly registered in `cgroup_cfg`
//   are intercepted; all other host processes pass untouched (`return 1`).
// - Loopback (`127.0.0.0/8`, `::1`), RFC1918 private LANs (`10/8`, `172.16/12`,
//   `192.168/16`), IPv6 ULA (`fc00::/7`), link-local (`169.254/16`, `fe80::/10`),
//   unspecified (`0/8`, `::`), multicast (`224/4`, `ff00::/8`), and reserved
//   addresses always bypass directly.
// - External & Fake-IPv4 (`198.18.0.0/15`) TCP connects redirect to Retty's
//   unprivileged `TransparentBridge` on `127.0.0.1:<bridge_port>`.
// - External, Fake-IPv6 (`2001:2:0:7e77::/64`, RFC 5180 benchmarking block),
//   and non-bypass IPv4-mapped IPv6 (`::ffff:0:0/96`) TCP connects redirect to
//   `[::1]:<bridge6_port>` (or fail closed when `RETTY_CG_FLAG_BLOCK_IPV6` is set
//   and no IPv6 bridge is bound, preventing silent host IPv6 bypass).
// - UDP port 53 (DNS) over IPv4 or IPv6 redirects to Retty's unprivileged
//   `FakeDnsServer` on `127.0.0.1:<dns_port>` / `[::1]:<dns6_port>` and rewrites
//   reply source addresses transparently.

#include <linux/bpf.h>
#include <linux/in.h>
#include <linux/in6.h>
#include <linux/socket.h>
#include <linux/types.h>

#define SEC(name) __attribute__((section(name), used))
#define __uint(name, val) int (*name)[val]
#define __type(name, val) typeof(val) *name

#define AF_INET_VAL 2
#define AF_INET6_VAL 10
#define SOCK_STREAM_VAL 1
#define SOCK_DGRAM_VAL 2

// When set and `bridge6_port == 0`, fail closed on external IPv6 connects rather than
// allowing silent direct host IPv6 bypass.
#define RETTY_CG_FLAG_BLOCK_IPV6 1U

static void *(*bpf_map_lookup_elem)(void *map, const void *key) = (void *)1;
static long (*bpf_map_update_elem)(void *map, const void *key, const void *value, __u64 flags) = (void *)2;
static long (*bpf_map_delete_elem)(void *map, const void *key) = (void *)3;
static __u64 (*bpf_get_socket_cookie)(void *ctx) = (void *)46;
static __u64 (*bpf_get_current_cgroup_id)(void) = (void *)80;

static __always_inline __u16 htons_u16(__u16 v) {
    return (__u16)(((v & 0x00ffU) << 8) | ((v & 0xff00U) >> 8));
}

static __always_inline __u32 htonl_u32(__u32 v) {
    return ((v & 0x000000ffU) << 24) |
           ((v & 0x0000ff00U) << 8) |
           ((v & 0x00ff0000U) >> 8) |
           ((v & 0xff000000U) >> 24);
}

static __always_inline __u32 ntohl_u32(__u32 v) {
    return htonl_u32(v);
}

static __always_inline __u64 sport_map_key(__u32 family, __u32 local_port) {
    return (((__u64)family) << 32) | ((__u64)local_port);
}

// Per-session cgroup configuration populated by `retty-net-helper`.
struct retty_cg_cfg {
    __u16 bridge_port;  // IPv4 bridge on 127.0.0.1 (host byte order)
    __u16 dns_port;     // IPv4 Fake-DNS on 127.0.0.1 (host byte order)
    __u16 bridge6_port; // IPv6 bridge on ::1 (host byte order; 0 if unavailable)
    __u16 dns6_port;    // IPv6 Fake-DNS on ::1 (host byte order; 0 if unavailable)
    __u32 flags;
    __u32 _pad;
};

// Pre-redirect original IPv4 or IPv6 destination (network byte order for addr & port).
struct retty_orig_dst {
    __u32 addr[4]; // AF_INET: addr[0]=ipv4_be, addr[1..3]=0; AF_INET6: 128-bit ipv6_be
    __u16 port;
    __u16 family;
    __u32 _pad; // explicit zero padding before 8-byte aligned cgroup_id (eBPF verifier safe)
    __u64 cgroup_id;
};

struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, 1024);
    __type(key, __u64);
    __type(value, struct retty_cg_cfg);
} cgroup_cfg SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 16384);
    __type(key, __u64);
    __type(value, struct retty_orig_dst);
} cookie_orig_dst SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 16384);
    __type(key, __u64);
    __type(value, struct retty_orig_dst);
} sport_orig_dst SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_LRU_HASH);
    __uint(max_entries, 8192);
    __type(key, __u64);
    __type(value, struct retty_orig_dst);
} dns_orig_dst SEC(".maps");

// Mirrors `retty_net::transparent::is_bypass_ipv4` exactly.
static __always_inline int is_bypass_ipv4_be(__u32 ip_be) {
    __u32 ip = ntohl_u32(ip_be);
    __u8 a = (__u8)((ip >> 24) & 0xffU);
    __u8 b = (__u8)((ip >> 16) & 0xffU);

    // Never bypass Fake-IPv4 (198.18.0.0/15).
    if (a == 198 && (b == 18 || b == 19)) {
        return 0;
    }
    if (a == 0 || a == 127 || a == 10 || a >= 224) {
        return 1;
    }
    if (a == 172 && b >= 16 && b <= 31) {
        return 1;
    }
    if (a == 192 && b == 168) {
        return 1;
    }
    if (a == 169 && b == 254) {
        return 1;
    }
    return 0;
}

// Mirrors `retty_net::fake_dns::is_fake_ipv6` (`2001:2:0:7e77::/64`, RFC 5180).
static __always_inline int is_fake_ipv6_be(const __u32 ip6[4]) {
    return ip6[0] == htonl_u32(0x20010002U) && ip6[1] == htonl_u32(0x00007e77U);
}

// Mirrors `retty_net::transparent::is_bypass_ipv6` exactly.
static __always_inline int is_bypass_ipv6_be(const __u32 ip6[4]) {
    if (is_fake_ipv6_be(ip6)) {
        return 0;
    }
    // IPv4-mapped IPv6 (`::ffff:0:0/96`): classify by embedded IPv4 address.
    if (ip6[0] == 0 && ip6[1] == 0 && ip6[2] == htonl_u32(0x0000ffffU)) {
        return is_bypass_ipv4_be(ip6[3]);
    }
    // Unspecified `::` or loopback `::1`.
    if (ip6[0] == 0 && ip6[1] == 0 && ip6[2] == 0) {
        if (ip6[3] == 0 || ip6[3] == htonl_u32(1U)) {
            return 1;
        }
    }
    __u32 w0 = ntohl_u32(ip6[0]);
    __u16 seg0 = (__u16)((w0 >> 16) & 0xffffU);
    // Multicast ff00::/8
    if ((seg0 & 0xff00U) == 0xff00U) {
        return 1;
    }
    // Link-local fe80::/10 or deprecated site-local fec0::/10
    if ((seg0 & 0xffc0U) == 0xfe80U || (seg0 & 0xffc0U) == 0xfec0U) {
        return 1;
    }
    // Unique Local Address (ULA) fc00::/7
    if ((seg0 & 0xfe00U) == 0xfc00U) {
        return 1;
    }
    return 0;
}

static __always_inline int is_loopback_ipv6_be(const __u32 ip6[4]) {
    return ip6[0] == 0 && ip6[1] == 0 && ip6[2] == 0 && ip6[3] == htonl_u32(1U);
}

static __always_inline void set_loopback_ipv6(struct bpf_sock_addr *ctx) {
    ctx->user_ip6[0] = 0;
    ctx->user_ip6[1] = 0;
    ctx->user_ip6[2] = 0;
    ctx->user_ip6[3] = htonl_u32(1U);
}

SEC("cgroup/connect4")
int retty_connect4(struct bpf_sock_addr *ctx) {
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg) {
        return 1;
    }

    // Redirect connected UDP DNS (port 53) to FakeDnsServer.
    if (ctx->type == SOCK_DGRAM_VAL && ctx->user_port == htons_u16(53) && cfg->dns_port != 0) {
        __u64 cookie = bpf_get_socket_cookie(ctx);
        struct retty_orig_dst orig = {
            .addr = {ctx->user_ip4, 0, 0, 0},
            .port = (__u16)ctx->user_port,
            .family = AF_INET_VAL,
            .cgroup_id = cg_id,
        };
        bpf_map_update_elem(&dns_orig_dst, &cookie, &orig, BPF_ANY);
        ctx->user_ip4 = htonl_u32(0x7f000001U);
        ctx->user_port = htons_u16(cfg->dns_port);
        return 1;
    }

    if (ctx->type != SOCK_STREAM_VAL || cfg->bridge_port == 0) {
        return 1;
    }

    if (is_bypass_ipv4_be(ctx->user_ip4)) {
        return 1;
    }

    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst orig = {
        .addr = {ctx->user_ip4, 0, 0, 0},
        .port = (__u16)ctx->user_port,
        .family = AF_INET_VAL,
        .cgroup_id = cg_id,
    };
    bpf_map_update_elem(&cookie_orig_dst, &cookie, &orig, BPF_ANY);

    ctx->user_ip4 = htonl_u32(0x7f000001U);
    ctx->user_port = htons_u16(cfg->bridge_port);
    return 1;
}

SEC("cgroup/connect6")
int retty_connect6(struct bpf_sock_addr *ctx) {
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg) {
        return 1;
    }

    __u32 dst6[4] = {
        ctx->user_ip6[0],
        ctx->user_ip6[1],
        ctx->user_ip6[2],
        ctx->user_ip6[3],
    };

    // Redirect connected UDP6 DNS (port 53) to IPv6 FakeDnsServer.
    if (ctx->type == SOCK_DGRAM_VAL && ctx->user_port == htons_u16(53) && cfg->dns6_port != 0) {
        __u64 cookie = bpf_get_socket_cookie(ctx);
        struct retty_orig_dst orig = {
            .addr = {dst6[0], dst6[1], dst6[2], dst6[3]},
            .port = (__u16)ctx->user_port,
            .family = AF_INET6_VAL,
            .cgroup_id = cg_id,
        };
        bpf_map_update_elem(&dns_orig_dst, &cookie, &orig, BPF_ANY);
        set_loopback_ipv6(ctx);
        ctx->user_port = htons_u16(cfg->dns6_port);
        return 1;
    }

    if (ctx->type != SOCK_STREAM_VAL) {
        return 1;
    }

    if (is_bypass_ipv6_be(dst6)) {
        return 1;
    }

    if (cfg->bridge6_port == 0) {
        // Never allow silent direct host IPv6 bypass when fail-closed flag is set.
        if (cfg->flags & RETTY_CG_FLAG_BLOCK_IPV6) {
            return 0;
        }
        return 1;
    }

    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst orig = {
        .addr = {dst6[0], dst6[1], dst6[2], dst6[3]},
        .port = (__u16)ctx->user_port,
        .family = AF_INET6_VAL,
        .cgroup_id = cg_id,
    };
    bpf_map_update_elem(&cookie_orig_dst, &cookie, &orig, BPF_ANY);

    set_loopback_ipv6(ctx);
    ctx->user_port = htons_u16(cfg->bridge6_port);
    return 1;
}

SEC("sockops")
int retty_sock_ops(struct bpf_sock_ops *skops) {
    if (skops->op != BPF_SOCK_OPS_ACTIVE_ESTABLISHED_CB) {
        return 1;
    }
    if (skops->family != AF_INET_VAL && skops->family != AF_INET6_VAL) {
        return 1;
    }
    __u64 cookie = bpf_get_socket_cookie(skops);
    struct retty_orig_dst *orig = bpf_map_lookup_elem(&cookie_orig_dst, &cookie);
    if (!orig) {
        return 1;
    }
    // `local_port` in `bpf_sock_ops` is stored in host byte order.
    __u64 key = sport_map_key(skops->family, skops->local_port);
    struct retty_orig_dst copy = *orig;
    bpf_map_update_elem(&sport_orig_dst, &key, &copy, BPF_ANY);
    bpf_map_delete_elem(&cookie_orig_dst, &cookie);
    return 1;
}

SEC("cgroup/sendmsg4")
int retty_sendmsg4(struct bpf_sock_addr *ctx) {
    if (ctx->user_port != htons_u16(53)) {
        return 1;
    }
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg || cfg->dns_port == 0) {
        return 1;
    }

    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst orig = {
        .addr = {ctx->user_ip4, 0, 0, 0},
        .port = (__u16)ctx->user_port,
        .family = AF_INET_VAL,
        .cgroup_id = cg_id,
    };
    bpf_map_update_elem(&dns_orig_dst, &cookie, &orig, BPF_ANY);

    ctx->user_ip4 = htonl_u32(0x7f000001U);
    ctx->user_port = htons_u16(cfg->dns_port);
    return 1;
}

SEC("cgroup/recvmsg4")
int retty_recvmsg4(struct bpf_sock_addr *ctx) {
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg || cfg->dns_port == 0) {
        return 1;
    }
    if (ctx->user_ip4 != htonl_u32(0x7f000001U) || ctx->user_port != htons_u16(cfg->dns_port)) {
        return 1;
    }
    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst *orig = bpf_map_lookup_elem(&dns_orig_dst, &cookie);
    if (!orig || orig->family != AF_INET_VAL) {
        return 1;
    }
    ctx->user_ip4 = orig->addr[0];
    ctx->user_port = orig->port;
    return 1;
}

SEC("cgroup/sendmsg6")
int retty_sendmsg6(struct bpf_sock_addr *ctx) {
    if (ctx->user_port != htons_u16(53)) {
        return 1;
    }
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg || cfg->dns6_port == 0) {
        return 1;
    }

    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst orig = {
        .addr = {
            ctx->user_ip6[0],
            ctx->user_ip6[1],
            ctx->user_ip6[2],
            ctx->user_ip6[3],
        },
        .port = (__u16)ctx->user_port,
        .family = AF_INET6_VAL,
        .cgroup_id = cg_id,
    };
    bpf_map_update_elem(&dns_orig_dst, &cookie, &orig, BPF_ANY);

    set_loopback_ipv6(ctx);
    ctx->user_port = htons_u16(cfg->dns6_port);
    return 1;
}

SEC("cgroup/recvmsg6")
int retty_recvmsg6(struct bpf_sock_addr *ctx) {
    __u64 cg_id = bpf_get_current_cgroup_id();
    struct retty_cg_cfg *cfg = bpf_map_lookup_elem(&cgroup_cfg, &cg_id);
    if (!cfg || cfg->dns6_port == 0) {
        return 1;
    }
    __u32 src6[4] = {
        ctx->user_ip6[0],
        ctx->user_ip6[1],
        ctx->user_ip6[2],
        ctx->user_ip6[3],
    };
    if (!is_loopback_ipv6_be(src6) || ctx->user_port != htons_u16(cfg->dns6_port)) {
        return 1;
    }
    __u64 cookie = bpf_get_socket_cookie(ctx);
    struct retty_orig_dst *orig = bpf_map_lookup_elem(&dns_orig_dst, &cookie);
    if (!orig || orig->family != AF_INET6_VAL) {
        return 1;
    }
    ctx->user_ip6[0] = orig->addr[0];
    ctx->user_ip6[1] = orig->addr[1];
    ctx->user_ip6[2] = orig->addr[2];
    ctx->user_ip6[3] = orig->addr[3];
    ctx->user_port = orig->port;
    return 1;
}

char LICENSE[] SEC("license") = "Dual MIT/GPL";
