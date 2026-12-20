/* /include/fs_core.h
 * ABI 1.1. The reference backend accepts read_only == 1 only.
 * Pointers are borrowed for one call, not retained. Zero means success.
 * Status is portable; convert to the target platform's errno in its adapter.
 * On failure scalar/record outputs are zero. Discard buffer contents. No callbacks.
 */
#ifndef FS_CORE_H
#define FS_CORE_H
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct fs_session fs_session;
typedef struct { uint64_t id, generation; } fs_node;
typedef struct { uint64_t session_hi, session_lo, request_id; } fs_request;
typedef struct {
    fs_node node;
    uint64_t size, version;
    uint32_t mode, kind; /* 1 regular file, 2 directory */
} fs_stat_v1;
enum fs_status_v1 {
    FS_OK=0, FS_NOENT=1, FS_STALE=2, FS_DENIED=3, FS_IO=4,
    FS_INVALID=5, FS_READ_ONLY=6, FS_BUSY=7, FS_UNSUPPORTED=8,
    FS_NOSPC=9, FS_CANCELLED=10, FS_TOO_LARGE=11, FS_NOTDIR=12, FS_ISDIR=13
};
/* 1.1 additions. Names are not NUL terminated. Only lookup acquires a ref.
 * Start with cookie = verifier = 0. Resume after the last consumed child
 * using its node.id and the returned verifier. Capacity is 1..128.
 * stat_entry returns no name. Root is {1,1}. Maximum read is 1 MiB. */
typedef struct {
    fs_stat_v1 stat;
    uint64_t parent;
    int64_t mtime_ns, ctime_ns;
    uint32_t name_len;
    uint8_t name[255];
} fs_entry_v1;
int32_t fs_volume_id_v1(fs_session *, fs_request, uint8_t out_uuid[16]);
int32_t fs_lookup_entry_v1(fs_session *, fs_request, fs_node parent,
    const uint8_t *name, uint32_t name_len, fs_entry_v1 *out);
int32_t fs_stat_entry_v1(fs_session *, fs_request, fs_node, fs_entry_v1 *out);
int32_t fs_list_v1(fs_session *, fs_request, fs_node parent, uint64_t cookie,
    uint64_t verifier, fs_entry_v1 *dst, uint32_t capacity, uint32_t *out_count,
    uint64_t *out_verifier);
uint32_t fs_abi_version(void); /* major << 16 | minor */
/* Owner-only reference backend. Open existing directory via a borrowed,
 * authorized directory fd. Duplicate it inside if retained. Never format.
 * Caller keeps the resource grant active through shutdown. */
int32_t fs_open_reference_v1(int32_t dir_fd, uint32_t read_only,
    fs_session **out, fs_request *out_identity); /* initial request_id = 0 */
/* Caller validates OS permissions before entry. All live request IDs > 0.
 * Each successful lookup acquires a reference. Balance with forget. */
int32_t fs_lookup_v1(fs_session *, fs_request, fs_node parent,
    const uint8_t *name, uint32_t name_len, fs_stat_v1 *out);
int32_t fs_forget_v1(fs_session *, fs_request, fs_node, uint64_t refs);
int32_t fs_stat_node_v1(fs_session *, fs_request, fs_node, fs_stat_v1 *out);
int32_t fs_read_at_v1(fs_session *, fs_request, fs_node, uint64_t offset,
    uint8_t *dst, uint32_t capacity, uint32_t *out_count);
int32_t fs_barrier_v1(fs_session *, fs_request, uint64_t *out_committed_seq);
/* Caller drains calls and ensures a successful barrier before final close.
 * No concurrent use. On success nulls *session, on failure retains ownership. */
int32_t fs_close_v1(fs_session **session);
#ifdef __cplusplus
}
#endif
#endif
