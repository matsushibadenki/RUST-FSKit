// SPDX-License-Identifier: MIT
// Drive the actual low-level callbacks through libfuse without a kernel mount.
#define main rustfs_main
#include "../crates/adapter-fuse3/main.c"
#undef main
#include <stddef.h>
#include <linux/fuse.h>
#include <assert.h>

static struct {
    struct fuse_out_header header;
    unsigned char data[4096];
} response;
static size_t replies;
static int reject_reply;

static ssize_t collect(int fd, struct iovec *iov, int count, void *userdata) {
    (void)fd; (void)userdata;
    size_t pos = 0;
    assert(!replies++);
    for (int i=0; i<count; i++) {
        assert(iov[i].iov_len <= sizeof(response)-pos);
        if (iov[i].iov_len) memcpy((char *)&response+pos,iov[i].iov_base,iov[i].iov_len);
        pos += iov[i].iov_len;
    }
    if (reject_reply) { errno=ENOENT; return -1; }
    return pos;
}
static ssize_t unused_read(int fd, void *buf, size_t n, void *userdata) {
    (void)fd; (void)buf; (void)n; (void)userdata;
    abort();
}

static void send_request(struct fuse_session *se, int opcode, uint64_t id,
                         const void *data, size_t size, int error) {
    static uint64_t seq = 0;
    struct {
        struct fuse_in_header header;
        unsigned char payload[512];
    } msg = {.header = {.opcode=opcode, .nodeid=id, .unique=++seq, .uid=geteuid(), .gid=getegid(), .pid=getpid()}};
    assert(size <= sizeof msg.payload);
    msg.header.len = sizeof msg.header+size;
    memcpy(msg.payload,data,size);
    struct fuse_buf buf = {.size=msg.header.len, .mem=&msg};
    replies=0;
    memset(&response,0,sizeof response);
    fuse_session_process_buf(se,&buf);
    assert(replies==1 && response.header.unique==seq && response.header.error==-error);
}

static void check_node_cache(void) {
    struct volume v = {.lock=PTHREAD_MUTEX_INITIALIZER};
    struct inode root = {.key={FUSE_ROOT_ID,1}};
    assert(!init_nodes(&v,&root));
    assert(!register_lookup(&v,(fs_node){2,1}));
    struct inode *open = *slot(&v,2);
    open->opens = 1;
    for (uint64_t id=3; id<=100001; id++) assert(!register_lookup(&v,(fs_node){id,1}));
    assert(v.node_count == 100001 && v.buckets >= v.node_count);
    assert(*slot(&v,1) == &root && *slot(&v,2) == open && open->refs == 1);
    assert(register_lookup(&v,(fs_node){2,2}) == ESTALE);
    open->refs = 0;
    drop(&v,2,0);
    assert(*slot(&v,2) == open && register_lookup(&v,(fs_node){2,2}) == ESTALE);
    open->opens = 0;
    drop(&v,2,0);
    assert(!register_lookup(&v,(fs_node){2,2}));
    for (uint64_t id=2; id<=100001; id++) {
        struct inode *n = *slot(&v,id);
        assert(n && n->key.generation == (id == 2 ? 2 : 1) && n->refs == 1);
        n->refs = 0;
        drop(&v,id,0);
        assert(!*slot(&v,id));
    }
    assert(v.node_count == 1 && *slot(&v,1) == &root);
    free(v.nodes);
}

int main(void) {
    check_node_cache();
    struct volume v = {.lock=PTHREAD_MUTEX_INITIALIZER};
    struct inode root = {.key={1,1}};
    assert(!init_nodes(&v,&root));
    int fd = open("target/demo",O_RDONLY|O_DIRECTORY);
    assert(!fs_open_reference_v1(fd,1,&v.core,&v.request));
    close(fd);
    char *argsv[] = {"test",NULL};
    struct fuse_args args = FUSE_ARGS_INIT(1,argsv);
    struct fuse_session *se = fuse_session_new(&args,&ops,sizeof ops,&v);
    assert(se);
    const struct fuse_custom_io io = {.writev=collect,.read=unused_read};
    assert(!fuse_session_custom_io(se,&io,open("/dev/null",O_RDWR)));
    struct fuse_init_in init = {.major=7,.minor=31,.flags=FUSE_DO_READDIRPLUS};
    send_request(se,FUSE_INIT,0,&init,sizeof init,0);
    send_request(se,FUSE_LOOKUP,1,"missing",8,ENOENT);
    send_request(se,FUSE_LOOKUP,1,"hello.txt",10,0);
    struct fuse_entry_out entry;
    memcpy(&entry,response.data,sizeof entry);
    assert(entry.nodeid==2 && entry.attr.size==23);
    struct inode *cached = *slot(&v,2);
    cached->key.generation = entry.generation + 1;
    uint64_t previous_request = v.request.request_id;
    send_request(se,FUSE_LOOKUP,1,"hello.txt",10,ESTALE);
    assert(cached->refs == 1 && v.request.request_id == previous_request + 2);
    cached->key.generation = entry.generation;
    struct fuse_open_in op = {.flags=O_WRONLY};
    send_request(se,FUSE_OPEN,2,&op,sizeof op,EROFS);
    op.flags=O_RDONLY;
    send_request(se,FUSE_OPEN,2,&op,sizeof op,0);
    struct fuse_open_out out;
    memcpy(&out,response.data,sizeof out);
    struct fuse_read_in rd = {.fh=out.fh, .offset=6, .size=100};
    send_request(se,FUSE_READ,2,&rd,sizeof rd,0);
    assert(response.header.len==sizeof response.header+17 && !memcmp(response.data,"from Rust-FSKit!\n",17));
    struct fuse_release_in rel = {.fh=out.fh};
    send_request(se,FUSE_RELEASE,2,&rel,sizeof rel,0);
    send_request(se,FUSE_OPENDIR,1,&op,sizeof op,0);
    memcpy(&out,response.data,sizeof out);
    rd = (struct fuse_read_in){.fh=out.fh,.offset=2,.size=128};
    send_request(se,FUSE_READDIR,1,&rd,sizeof rd,0);
    struct fuse_dirent dir;
    memcpy(&dir,response.data,sizeof dir);
    assert(dir.ino==2 && dir.namelen==9 && !memcmp(response.data+FUSE_NAME_OFFSET,"hello.txt",9));
    rd.offset=dir.off;
    send_request(se,FUSE_READDIR,1,&rd,sizeof rd,0);
    assert(response.header.len==sizeof response.header);
    struct fuse_direntplus plus;
    rd.offset=2;
    rd.size=FUSE_NAME_OFFSET_DIRENTPLUS;
    send_request(se,FUSE_READDIRPLUS,1,&rd,sizeof rd,0);
    assert(response.header.len==sizeof response.header && (*slot(&v,2))->refs==1);
    rd.size=512;
    cached->key.generation = entry.generation + 1;
    send_request(se,FUSE_READDIRPLUS,1,&rd,sizeof rd,ESTALE);
    assert(cached->refs == 1);
    cached->key.generation = entry.generation;
    reject_reply=1;
    send_request(se,FUSE_READDIRPLUS,1,&rd,sizeof rd,0);
    assert((*slot(&v,2))->refs==1);
    reject_reply=0;
    send_request(se,FUSE_READDIRPLUS,1,&rd,sizeof rd,0);
    memcpy(&plus,response.data,sizeof plus);
    assert(plus.entry_out.nodeid==2 && plus.entry_out.attr.size==23 && plus.dirent.namelen==9);
    assert(!memcmp(response.data+FUSE_NAME_OFFSET_DIRENTPLUS,"hello.txt",9) && (*slot(&v,2))->refs==2);
    rd.offset=plus.dirent.off;
    send_request(se,FUSE_READDIRPLUS,1,&rd,sizeof rd,0);
    assert(response.header.len==sizeof response.header && (*slot(&v,2))->refs==2);
    rel.fh=out.fh;
    send_request(se,FUSE_RELEASEDIR,1,&rel,sizeof rel,0);
    drop(&v,2,2);
    assert(v.node_count == 1);
    fuse_session_destroy(se);
    fuse_opt_free_args(&args);
    uint64_t seq;
    assert(!fs_barrier_v1(v.core,next(&v),&seq) && !fs_close_v1(&v.core));
    free(v.nodes);
    puts("libfuse3 protocol, generation checks and 100,000 cached nodes OK");
}
