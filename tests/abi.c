#include "fs_core.h"
#include <assert.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

_Static_assert(sizeof(fs_stat_v1) == 40, "stat layout");
_Static_assert(sizeof(fs_entry_v1) == 328, "entry layout");

struct stop_after { unsigned remaining; int32_t status; };
static int32_t stop(void *context) {
    struct stop_after *stop = context;
    return --stop->remaining ? FS_OK : stop->status;
}

static void check_writable_descriptors(int fd) {
    fs_session *s = NULL;
    fs_request r;
    fs_node root = {1,1};
    fs_time_v1 unchanged = {0};
    const uint8_t name[] = "private-descriptor";
    fs_opened_entry_v1 opened;
    assert(fs_open_reference_v1(fd,0,&s,&r) == FS_OK);
    r.request_id++;
    assert(fs_create_open_v1(s,r,root,name,sizeof name-1,0,0,&opened) == FS_INVALID);
    assert(!opened.fh && !opened.entry.entry.stat.node.id);
    r.request_id++;
    assert(fs_create_open_v1(s,r,root,name,sizeof name-1,0,3,&opened) == FS_OK);
    fs_node node = opened.entry.entry.stat.node;
    uint64_t fh = opened.fh, denied = 0, seq;
    fs_entry_v2 entry;
    assert(fh && opened.entry.entry.stat.mode == 0);
    r.request_id++;
    assert(fs_create_open_v1(s,r,root,name,sizeof name-1,0600,3,&opened) == FS_EXISTS);
    assert(!opened.fh && !opened.entry.entry.stat.node.id);
    r.request_id++;
    assert(fs_open_file_v1(s,r,node,1,&denied) == FS_DENIED && !denied);
    r.request_id++;
    assert(fs_write_v2(s,r,node,fh,0,(const uint8_t *)"abc",3,&entry) == FS_OK);
    r.request_id++;
    assert(fs_set_v3(s,r,root,fh,FS_SET_SIZE,2,0,unchanged,unchanged,&entry) == FS_STALE);
    r.request_id++;
    assert(fs_set_v2(s,r,node,FS_SET_SIZE,2,0,unchanged,unchanged,&entry) == FS_DENIED);
    r.request_id++;
    assert(fs_set_v3(s,r,node,fh,FS_SET_SIZE | FS_SET_MODE,1,0400,unchanged,unchanged,&entry) == FS_OK);
    assert(entry.entry.stat.size == 1 && entry.entry.stat.mode == 0400);
    uint64_t read_only;
    r.request_id++;
    assert(fs_open_file_v1(s,r,node,1,&read_only) == FS_OK);
    r.request_id++;
    assert(fs_set_v3(s,r,node,read_only,FS_SET_SIZE,0,0,unchanged,unchanged,&entry) == FS_DENIED);
    r.request_id++;
    assert(fs_remove_v1(s,r,root,name,sizeof name-1,1,node) == FS_OK);
    r.request_id++;
    assert(fs_set_v3(s,r,node,fh,FS_SET_SIZE,3,0,unchanged,unchanged,&entry) == FS_OK);
    uint8_t bytes[3];
    uint32_t count;
    r.request_id++;
    assert(fs_read_file_v1(s,r,node,read_only,0,bytes,sizeof bytes,&count) == FS_OK);
    assert(count == sizeof bytes && !memcmp(bytes,"a\0\0",3));
    r.request_id++;
    assert(fs_release_file_v1(s,r,node,fh) == FS_OK);
    r.request_id++;
    assert(fs_set_v3(s,r,node,fh,FS_SET_SIZE,0,0,unchanged,unchanged,&entry) == FS_STALE);
    r.request_id++;
    assert(fs_release_file_v1(s,r,node,read_only) == FS_OK);
    r.request_id++;
    assert(fs_forget_v1(s,r,node,1) == FS_OK);
    r.request_id++;
    assert(fs_stat_controlled_v1(s,r,node,&entry,(fs_read_control_v1){0}) == FS_STALE);
    r.request_id++;
    assert(fs_barrier_v1(s,r,&seq) == FS_OK && fs_close_v1(&s) == FS_OK);
    puts("C ABI descriptor create, truncate permissions and reclamation OK");
}

int main(int argc, char **argv) {
    assert((argc == 2 || argc == 3) && fs_abi_version() == 0x10008);
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    assert(fd >= 0);
    if (argc == 3) {
        assert(!strcmp(argv[2], "--write"));
        check_writable_descriptors(fd);
        close(fd);
        return 0;
    }
    fs_session *s = NULL, *second = NULL;
    fs_request r, other;

    assert(fs_open_reference_v1(fd, 1, &s, &r) == FS_OK && s && !r.request_id);
    assert(fs_open_reference_v1(fd, 1, &second, &other) == FS_BUSY && !second);
    close(fd);
    fs_node root = {1,1};
    fs_stat_v1 stat = {.size = 77};
    assert(fs_stat_node_v1(s,r,root,&stat) == FS_INVALID && !stat.size);
    r.request_id++;
    other = r;
    other.session_hi++;
    assert(fs_stat_node_v1(s,other,root,&stat) == FS_STALE);
    assert(fs_stat_node_v1(s,r,root,&stat) == FS_OK && stat.kind == 2);
    assert(fs_close_v1(&s) == FS_BUSY && s);
    fs_entry_v2 timed_entry;
    uint32_t timed_count = 99;
    struct stop_after cancel = {3, FS_CANCELLED};
    r.request_id++;
    assert(fs_list_linux_controlled_v1(s,r,root,0,1,&timed_entry,1,&timed_count,
                                      (fs_read_control_v1){stop,&cancel}) == FS_CANCELLED);
    assert(!timed_count && !cancel.remaining);
    cancel = (struct stop_after){3, FS_CANCELLED};
    timed_entry.entry.stat.node.id = 99;
    r.request_id++;
    assert(fs_lookup_controlled_v1(s,r,root,(const uint8_t *)"hello.txt",9,&timed_entry,
                                   (fs_read_control_v1){stop,&cancel}) == FS_CANCELLED);
    assert(!timed_entry.entry.stat.node.id && !cancel.remaining);
    r.request_id++;
    assert(fs_forget_v1(s,r,(fs_node){2,1},1) == FS_STALE);
    struct stop_after expired = {3, FS_TIMED_OUT};
    r.request_id++;
    assert(fs_stat_controlled_v1(s,r,root,&timed_entry,
                                 (fs_read_control_v1){stop,&expired}) == FS_TIMED_OUT);
    assert(!timed_entry.entry.stat.node.id && !expired.remaining);
    expired = (struct stop_after){3, FS_TIMED_OUT};
    timed_count = 99;
    r.request_id++;
    assert(fs_list_xattrs_controlled_v1(s,r,root,FS_XATTR_DARWIN,NULL,0,&timed_count,
                                        (fs_read_control_v1){stop,&expired}) == FS_TIMED_OUT);
    assert(!timed_count && !expired.remaining);
    cancel = (struct stop_after){1, FS_CANCELLED};
    timed_count = 99;
    r.request_id++;
    assert(fs_get_xattr_controlled_v1(s,r,root,FS_XATTR_DARWIN,(const uint8_t *)"user.test",9,
                                       NULL,0,&timed_count,(fs_read_control_v1){stop,&cancel}) == FS_CANCELLED);
    assert(!timed_count && !cancel.remaining);
    fs_entry_v1 e;
    uint64_t version;
    uint32_t count;
    r.request_id++;
    assert(fs_list_v1(s,r,root,0,0,&e,1,&count,&version) == FS_OK);
    assert(count == 1 && e.name_len == 9 && !memcmp(e.name,"hello.txt",9));
    r.request_id++;
    assert(fs_lookup_v1(s,r,root,e.name,e.name_len,&stat) == FS_OK);
    r.request_id++;
    assert(fs_list_v1(s,r,root,e.stat.node.id,version,&e,1,&count,&version) == FS_OK && !count);
    uint8_t buf[30];
    r.request_id++;
    assert(fs_read_at_v1(s,r,stat.node,6,buf,sizeof buf,&count) == FS_OK);
    assert(count == 17 && !memcmp(buf,"from Rust-FSKit!\n",17));
    struct stop_after deadline = {4, FS_TIMED_OUT};
    r.request_id++;
    assert(fs_read_controlled_v1(s,r,stat.node,0,0,buf,sizeof buf,&count,
                                 (fs_read_control_v1){stop,&deadline}) == FS_TIMED_OUT);
    assert(!count && !deadline.remaining);
    r.request_id++;
    assert(fs_read_at_v1(s,r,stat.node,UINT64_MAX,buf,1,&count) == FS_TOO_LARGE && !count);
    r.request_id++;
    assert(fs_read_at_v1(s,r,stat.node,0,NULL,1,&count) == FS_INVALID && !count);
    r.request_id++;
    assert(fs_read_at_v1(s,r,stat.node,0,NULL,0,&count) == FS_OK && !count);
    r.request_id++;
    assert(fs_barrier_v1(s,r,&version) == FS_OK && version == 1);
    assert(fs_close_v1(&s) == FS_BUSY && s);
    r.request_id++;
    assert(fs_forget_v1(s,r,stat.node,2) == FS_INVALID);
    r.request_id++;
    assert(fs_forget_v1(s,r,stat.node,1) == FS_OK);
    r.request_id++;
    assert(fs_list_retain_v1(s,r,root,0,0,&e,1,&count,&version) == FS_OK && count == 1);
    assert(fs_close_v1(&s) == FS_BUSY && s);
    r.request_id++;
    assert(fs_forget_v1(s,r,e.stat.node,1) == FS_OK);
    assert(fs_close_v1(&s) == FS_OK && !s);
    puts("C ABI OK");
}
