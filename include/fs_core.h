/* /include/fs_core.h
 * ABI 1.8. Writable open is an explicit opt-in (read_only == 0).
 * Pointers are borrowed for one call, not retained. Zero means success.
 * Status is portable; convert to the target platform's errno in its adapter.
 * On failure scalar/record outputs are zero. Discard buffer contents.
 */
#ifndef FS_CORE_H
#define FS_CORE_H
#include <stdint.h>
#include <stddef.h>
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
    FS_NOSPC=9, FS_CANCELLED=10, FS_TOO_LARGE=11, FS_NOTDIR=12, FS_ISDIR=13,
    FS_EXISTS=14, FS_NOTEMPTY=15, FS_NOATTR=16, FS_RANGE=17, FS_TIMED_OUT=18
};
/* 1.1 additions. Names are not NUL terminated.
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
/* ABI 1.2. Like fs_list_v1, with one lookup reference per returned entry.
 * Balance each reference with forget, including entries the OS did not accept. */
int32_t fs_list_retain_v1(fs_session *, fs_request, fs_node parent, uint64_t cookie,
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
/* ABI 1.2. Drop a read-only session after fatal failure. All calls must be
 * drained and the caller must stop using its node references. Null is a no-op. */
int32_t fs_abort_read_only_v1(fs_session **session);

/* Identify an initialized volume without replaying or creating its WAL. */
int32_t fs_probe_volume_id_v1(int32_t dir_fd, uint8_t out_uuid[16]);
/* ABI 1.3. Create acquires a lookup reference. Only regular files and
 * directories are supported. Pass {0,0} to omit expected source identity. */
int32_t fs_create_v1(fs_session *, fs_request, fs_node parent, const uint8_t *name,
    uint32_t len, uint32_t kind, uint32_t mode, fs_entry_v1 *out);
int32_t fs_remove_v1(fs_session *, fs_request, fs_node parent, const uint8_t *name,
    uint32_t len, uint32_t kind, fs_node expected);
int32_t fs_rename_v1(fs_session *, fs_request, fs_node from, const uint8_t *src,
    uint32_t src_len, fs_node to, const uint8_t *dst, uint32_t dst_len,
    fs_node expected, fs_node expected_target, uint32_t replace);
/* Access bits 1=read, 2=write. fh is session-local and nonzero. */
int32_t fs_open_file_v1(fs_session *, fs_request, fs_node, uint32_t access, uint64_t *fh);
int32_t fs_release_file_v1(fs_session *, fs_request, fs_node, uint64_t fh);
int32_t fs_read_file_v1(fs_session *, fs_request, fs_node, uint64_t fh, uint64_t offset,
    uint8_t *dst, uint32_t cap, uint32_t *out_count);
/* fh=0 is for authorized FSKit item-level writes. Maximum transfer 1 MiB. */
int32_t fs_write_v1(fs_session *, fs_request, fs_node, uint64_t fh, uint64_t offset,
    const uint8_t *src, uint32_t len, fs_entry_v1 *out);
/* Attribute flags 1=size, 2=mode. Mode is restricted to owner permissions. */
int32_t fs_set_v1(fs_session *, fs_request, fs_node, uint32_t flags, uint64_t size,
    uint32_t mode, fs_entry_v1 *out);
typedef struct {
    uint64_t fragment, blocks, free, available, files, free_files;
} fs_space_v1_record;
int32_t fs_space_v1(fs_session *, fs_request, fs_space_v1_record *out);
/* Abandon a drained session after fatal failure. Writable WAL is preserved for recovery. */
int32_t fs_abandon_v1(fs_session **session);

/* ABI 1.4. Attribute names are 1..255 bytes with no NUL. Values are binary.
 * With capacity=0, get/list return the required size in out_count. With a
 * nonzero smaller capacity they return FS_RANGE. Lists are NUL-delimited. */
#define FS_XATTR_SIZE_LIMIT 65536
#define FS_XATTR_LINUX_USER 1
#define FS_XATTR_DARWIN 2
#define FS_XATTR_SET 0
#define FS_XATTR_CREATE 1
#define FS_XATTR_REPLACE 2
#define FS_XATTR_REMOVE 3
int32_t fs_get_xattr_v1(fs_session *, fs_request, fs_node, uint32_t ns,
    const uint8_t *name, uint32_t name_len, uint8_t *dst, uint32_t capacity, uint32_t *out_count);
int32_t fs_list_xattrs_v1(fs_session *, fs_request, fs_node, uint32_t ns,
    uint8_t *dst, uint32_t capacity, uint32_t *out_count);
int32_t fs_set_xattr_v1(fs_session *, fs_request, fs_node, uint32_t ns,
    const uint8_t *name, uint32_t name_len, const uint8_t *value, uint32_t value_len, uint32_t policy);

/* ABI 1.5. v1 layouts and entry points are unchanged. */
typedef struct { fs_entry_v1 entry; int64_t atime_ns; } fs_entry_v2;
typedef struct { int64_t seconds; uint32_t nanos; } fs_time_v1;
#define FS_SET_SIZE 1
#define FS_SET_MODE 2
#define FS_SET_ATIME 4
#define FS_SET_ATIME_NOW 8
#define FS_SET_MTIME 16
#define FS_SET_MTIME_NOW 32
int32_t fs_stat_entry_v2(fs_session *, fs_request, fs_node, fs_entry_v2 *out);
int32_t fs_lookup_entry_v2(fs_session *, fs_request, fs_node parent,
    const uint8_t *name, uint32_t len, fs_entry_v2 *out);
int32_t fs_create_v2(fs_session *, fs_request, fs_node parent, const uint8_t *name,
    uint32_t len, uint32_t kind, uint32_t mode, fs_entry_v2 *out);
int32_t fs_write_v2(fs_session *, fs_request, fs_node, uint64_t fh, uint64_t offset,
    const uint8_t *src, uint32_t len, fs_entry_v2 *out);
/* Times default to unchanged. Explicit and NOW flags for a time are exclusive. */
int32_t fs_set_v2(fs_session *, fs_request, fs_node, uint32_t flags, uint64_t size,
    uint32_t mode, fs_time_v1 atime, fs_time_v1 mtime, fs_entry_v2 *out);
int32_t fs_list_v2(fs_session *, fs_request, fs_node parent, uint64_t cookie,
    uint64_t verifier, fs_entry_v2 *dst, uint32_t cap, uint32_t *count, uint64_t *version);
/* Resume after a returned child ID, or use zero from the start. Writable
 * sessions permit the original child to disappear. retain=1 pins every entry. */
int32_t fs_list_linux_v2(fs_session *, fs_request, fs_node parent, uint64_t after,
    uint32_t retain, fs_entry_v2 *dst, uint32_t cap, uint32_t *count);

/* ABI 1.6. A borrowed, synchronous callback returns FS_OK, FS_CANCELLED or
 * FS_TIMED_OUT. It may be called under the volume lock and must not reenter
 * the session. A failed page transfers no refs. After success, balance any
 * Linux retained entries even if cancellation prevents delivering them. */
typedef struct { int32_t (*check)(void *); void *context; } fs_read_control_v1;
/* fh=0 selects item-level read; otherwise validate the open file handle. */
int32_t fs_read_controlled_v1(fs_session *, fs_request, fs_node, uint64_t fh,
    uint64_t offset, uint8_t *dst, uint32_t cap, uint32_t *count, fs_read_control_v1);
int32_t fs_list_controlled_v1(fs_session *, fs_request, fs_node, uint64_t cookie,
    uint64_t verifier, fs_entry_v2 *dst, uint32_t cap, uint32_t *count, uint64_t *version,
    fs_read_control_v1);
int32_t fs_list_linux_controlled_v1(fs_session *, fs_request, fs_node, uint64_t after,
    uint32_t retain, fs_entry_v2 *dst, uint32_t cap, uint32_t *count, fs_read_control_v1);
/* After draining callbacks and discarding all file handles, release any open
 * instances the OS did not explicitly close. Call before the final barrier. */
int32_t fs_drain_open_files_v1(fs_session *, fs_request);

/* ABI 1.7. A successful lookup transfers one reference to the caller.
 * Return it with fs_forget_v1 if the result cannot be delivered. A failed
 * lookup acquires no reference. Xattr size queries use the same contract as v1. */
int32_t fs_lookup_controlled_v1(fs_session *, fs_request, fs_node parent,
    const uint8_t *name, uint32_t len, fs_entry_v2 *out, fs_read_control_v1);
int32_t fs_stat_controlled_v1(fs_session *, fs_request, fs_node, fs_entry_v2 *out, fs_read_control_v1);
int32_t fs_get_xattr_controlled_v1(fs_session *, fs_request, fs_node, uint32_t ns,
    const uint8_t *name, uint32_t name_len, uint8_t *dst, uint32_t capacity, uint32_t *out_count,
    fs_read_control_v1);
int32_t fs_list_xattrs_controlled_v1(fs_session *, fs_request, fs_node, uint32_t ns,
    uint8_t *dst, uint32_t capacity, uint32_t *out_count, fs_read_control_v1);

/* ABI 1.8. Create a new regular file and transfer one lookup reference and
 * one open handle. Access (1=read, 2=write, 3=both) applies to the creating
 * handle. The stored mode is checked on subsequent opens. */
typedef struct { fs_entry_v2 entry; uint64_t fh; } fs_opened_entry_v1;
int32_t fs_create_open_v1(fs_session *, fs_request, fs_node parent, const uint8_t *name,
    uint32_t len, uint32_t mode, uint32_t access, fs_opened_entry_v1 *out);
/* A nonzero fh must match the node. Size changes require write access on that
 * handle even if the stored mode has changed. With fh=0, use v2 semantics. */
int32_t fs_set_v3(fs_session *, fs_request, fs_node, uint64_t fh, uint32_t flags,
    uint64_t size, uint32_t mode, fs_time_v1 atime, fs_time_v1 mtime, fs_entry_v2 *out);

/* Separate FSKit offload interface. Serialize all calls for a handle.
 * Callbacks are synchronous, never retained, and must not reenter the handle.
 * Keep the same exclusive, immutable medium through final quiescence.
 * kernel_read requires independently confirmed OS media exclusivity and
 * acceptance. A read callback returns zero only after filling the full range. */
typedef struct fs_offload_session fs_offload_session;
typedef struct { uint64_t byte_len, block_size, physical_block_size; } fs_block_geometry;
typedef struct {
    fs_node node;
    uint64_t size;
    uint32_t kernel_read;
    uint8_t short_name[11];
} fs_block_file;
typedef struct { uint64_t next_offset, remaining; } fs_map_progress;
typedef int32_t (*fs_block_read)(void *, uint64_t offset, uint8_t *dst, size_t len);
/* Validate FAT16 metadata and the supported FSKit catalog without opening a
 * session. FS_NOENT means unrecognized; discard the result on any error. */
int32_t fs_fat16_inspect_v1(fs_block_geometry, fs_block_read, void *context);
/* Return 0 if rejected, 1 if accepted with room, 2 if accepted into the last slot. */
typedef uint32_t (*fs_pack_extent)(void *, uint64_t logical, uint64_t physical, uint32_t len);
int32_t fs_offload_open_v1(fs_block_geometry, const uint8_t medium[16],
    uint64_t session_hi, uint64_t session_lo, uint32_t kernel_read,
    fs_block_read, void *context, fs_offload_session **out, uint32_t *file_count);
/* Inspect again and reject a catalog or extent change on the loaded medium. */
int32_t fs_offload_verify_v1(fs_offload_session *, fs_block_read, void *context);
int32_t fs_offload_file_v1(fs_offload_session *, uint32_t index, fs_block_file *out);
/* Normal reads are limited to 1 MiB per call and never extend beyond EOF. */
int32_t fs_offload_read_v1(fs_offload_session *, fs_node, uint64_t offset,
    uint8_t *dst, size_t len, fs_block_read, void *context, size_t *out);
int32_t fs_offload_map_v1(fs_offload_session *, fs_node, uint64_t operation,
    int64_t offset, uint64_t len, fs_pack_extent, void *context, fs_map_progress *out);
/* Success yields 1 for released, 2 for duplicate, 3 for untracked. */
int32_t fs_offload_complete_v1(fs_offload_session *, fs_node, uint64_t operation,
    int64_t offset, uint64_t len, int32_t status, uint32_t *out);
int32_t fs_offload_drain_v1(fs_offload_session *);
/* Call only once the OS has stopped using this medium's cached mappings.
 * Success clears the handle and returns the number of abandoned operations. */
int32_t fs_offload_finish_v1(fs_offload_session **, uint64_t *out_abandoned);
#ifdef __cplusplus
}
#endif
#endif
