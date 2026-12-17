#ifndef CGOTATUN_H
#define CGOTATUN_H

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct gotatun_tunnel gotatun_tunnel_t;
typedef struct gotatun_stream gotatun_stream_t;

typedef struct {
    uint8_t private_key[32];
    uint8_t peer_public_key[32];
    uint8_t preshared_key[32];
    int32_t has_preshared_key;
    const char *endpoint_host;
    uint16_t endpoint_port;
    const char *local_ipv4;
    const char *local_ipv6;
    uint16_t mtu;
    uint16_t keepalive_secs;
    uint32_t tcp_buf_kb;
} gotatun_config_t;

typedef struct {
    uint64_t tx_bytes;
    uint64_t rx_bytes;
    int64_t last_handshake_age_ms;
    uint32_t active_streams;
    int32_t last_rtt_ms;
} gotatun_stats_t;

gotatun_tunnel_t *gotatun_tunnel_new(const gotatun_config_t *cfg, char *err_buf, size_t err_len);
void gotatun_tunnel_free(gotatun_tunnel_t *tun);
int32_t gotatun_tunnel_stats(const gotatun_tunnel_t *tun, gotatun_stats_t *out);

gotatun_stream_t *gotatun_tunnel_dial_tcp(gotatun_tunnel_t *tun, const char *ip, uint16_t port,
                                          uint32_t timeout_ms, char *err_buf, size_t err_len);
ssize_t gotatun_stream_read(gotatun_stream_t *s, uint8_t *buf, size_t len);
ssize_t gotatun_stream_write(gotatun_stream_t *s, const uint8_t *buf, size_t len);
int32_t gotatun_stream_close_write(gotatun_stream_t *s);
void gotatun_stream_close(gotatun_stream_t *s);

typedef void (*gotatun_dial_fd_cb)(void *ctx, int32_t fd, const char *err_msg);
void gotatun_tunnel_dial_tcp_fd_async(gotatun_tunnel_t *tun, const char *ip, uint16_t port,
                                      uint32_t timeout_ms, void *ctx, gotatun_dial_fd_cb cb);

typedef void (*gotatun_udp_cb)(void *ctx, const uint8_t *resp, ssize_t resp_len, const char *err_msg);
void gotatun_tunnel_udp_exchange_async(gotatun_tunnel_t *tun, const char *ip, uint16_t port,
                                       const uint8_t *req, size_t req_len, uint32_t timeout_ms,
                                       void *ctx, gotatun_udp_cb cb);

ssize_t gotatun_tunnel_udp_exchange(gotatun_tunnel_t *tun, const char *ip, uint16_t port,
                                    const uint8_t *req, size_t req_len,
                                    uint8_t *resp, size_t resp_cap, uint32_t timeout_ms);

void gotatun_x25519_public_key(const uint8_t private_key[32], uint8_t public_key_out[32]);

#ifdef __cplusplus
}
#endif
#endif
