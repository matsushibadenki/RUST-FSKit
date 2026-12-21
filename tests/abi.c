#include "fs_core.h"
#include <assert.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

_Static_assert(sizeof(fs_stat_v1) == 40, "stat layout");
_Static_assert(sizeof(fs_entry_v1) == 328, "entry layout");

int main(int argc, char **argv) {
    assert(argc == 2 && fs_abi_version() == 0x10005);
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    assert(fd >= 0);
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
