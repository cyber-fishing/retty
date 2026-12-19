// SPDX-License-Identifier: MIT
// Retty optional Linux cgroup v2 transparent network sharing eBPF program.
//
// Scoped strictly to `/sys/fs/cgroup/retty.slice/session-<uid>-<id>`:
// - Only processes whose `cgroup_id` is explicitly registered in `cgroup_cfg`
//   are intercepted; all other host processes pass untouched (`return 1`).
// - Loopback (`127.0.0.0/8`), RFC1918 private LANs (`10/8`, `172.16/12`,
//   `192.168/16`), link-local (`169.254/16`), unspecified (`0/8`), multicast,
//   and broadcast/reserved addresses always bypass directly.
// - External & Fake-IP (`198.18.0.0/15`) TCP connects redirect to Retty's
//   unprivileged `TransparentBridge` on `127.0.0.1:<bridge_port>`.
// - UDP port 53 (DNS) redirects to Retty's unprivileged `FakeDnsServer` on
//   `127.0.0.1:<dns_port>` and rewrites reply source addresses transparently.

#include <linux/bpf.h>
#include <linux/in.h>
#include <linux/socket.h>
#include <linux/types.h>

#define SEC(name) __attribute__((section(name), used))
#define __uint(name, val) int (*name)[val]
#define __type(name, val) typeof(val) *name

#define AF_INET_VAL 2
#define SOCK_STREAM_VAL 1
#define SOCK_DGRAM_VAL 2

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

// Per-session cgroup configuration populated by `retty-net-helper`.
struct retty_cg_cfg {
    __u16 bridge_port; // host byte order
    __u16 dns_port;    // host byte order
    __u32 flags;
};

// Pre-redirect original IPv4 destination (network byte order for ipv4 & port).
struct retty_orig_dst {
    __u32 ipv4;
    __u16 port;
    __u16 family;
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
    __type(key, __u32);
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

    // Never bypass Fake-IP (198.18.0.0/15).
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
            .ipv4 = ctx->user_ip4,
            .port = (__u16)ctx->user_port,
            .family = AF_INET_VAL,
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
        .ipv4 = ctx->user_ip4,
        .port = (__u16)ctx->user_port,
        .family = AF_INET_VAL,
    };
    bpf_map_update_elem(&cookie_orig_dst, &cookie, &orig, BPF_ANY);

    ctx->user_ip4 = htonl_u32(0x7f000001U);
    ctx->user_port = htons_u16(cfg->bridge_port);
    return 1;
}

SEC("cgroup/sock_ops")
int retty_sock_ops(struct bpf_sock_ops *skops) {
    if (skops->op != BPF_SOCK_OPS_ACTIVE_ESTABLISHED_CB) {
        return 1;
    }
    if (skops->family != AF_INET_VAL) {
        return 1;
    }
    __u64 cookie = bpf_get_socket_cookie(skops);
    struct retty_orig_dst *orig = bpf_map_lookup_elem(&cookie_orig_dst, &cookie);
    if (!orig) {
        return 1;
    }
    // `local_port` in `bpf_sock_ops` is stored in host byte order.
    __u32 sport = skops->local_port;
    struct retty_orig_dst copy = *orig;
    bpf_map_update_elem(&sport_orig_dst, &sport, &copy, BPF_ANY);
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
        .ipv4 = ctx->user_ip4,
        .port = (__u16)ctx->user_port,
        .family = AF_INET_VAL,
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
    if (!orig) {
        return 1;
    }
    ctx->user_ip4 = orig->ipv4;
    ctx->user_port = orig->port;
    return 1;
}

char LICENSE[] SEC("license") = "Dual MIT/GPL";
