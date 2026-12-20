// Single-threaded libfuse3 low-level adapter for an immutable snapshot.
#define _GNU_SOURCE
#define FUSE_USE_VERSION 35
#include <fuse_lowlevel.h>
#include "fs_core.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define BUCKETS 4096
#define MAX_READ (1U << 20)
struct inode {
    fs_node key;
    uint64_t refs, opens;
    struct inode *next;
};
struct volume {
    fs_session *core;
    fs_request request;
    struct inode *nodes[BUCKETS];
};

static int status(int code) {
    static const int codes[] = {0, ENOENT, ESTALE, EACCES, EIO, EINVAL, EROFS,
        EBUSY, ENOTSUP, ENOSPC, ECANCELED, EFBIG, ENOTDIR, EISDIR};
    return (unsigned)code < sizeof(codes)/sizeof(*codes) ? codes[code] : EIO;
}

static fs_request next(struct volume *v) {
    v->request.request_id++;
    return v->request;
}

static struct inode **slot(struct volume *v, fuse_ino_t id) {
    struct inode **p = &v->nodes[id % BUCKETS];
    while (*p && (*p)->key.id != id) p = &(*p)->next;
    return p;
}

static struct inode *get(fuse_req_t req, fuse_ino_t id) {
    struct inode *n = *slot(fuse_req_userdata(req),id);
    if (fuse_req_ctx(req)->uid != geteuid()) {
        fuse_reply_err(req,EACCES);
        return NULL;
    }
    if (!n) fuse_reply_err(req,ESTALE);
    return n;
}

static struct timespec stamp(int64_t ns) {
    time_t s = ns/1000000000;
    long n = ns%1000000000;
    if (n < 0) { n += 1000000000; s--; }
    return (struct timespec){s,n};
}

static struct stat attributes(const fs_entry_v1 *e) {
    int dir = e->stat.kind == 2;
    return (struct stat){
        .st_ino = e->stat.node.id, .st_uid = geteuid(), .st_gid = getegid(),
        .st_mode = (dir ? S_IFDIR : S_IFREG) | (e->stat.mode & (dir ? 0500 : 0400)),
        .st_size = e->stat.size, .st_nlink = dir ? 2 : 1, .st_blksize = 65536,
        .st_mtim = stamp(e->mtime_ns), .st_ctim = stamp(e->ctime_ns)
    };
}

static void drop(struct volume *v, fuse_ino_t id, uint64_t count) {
    struct inode **p = slot(v,id), *n = *p;
    if (!n || id == FUSE_ROOT_ID || count > n->refs) return;
    if (count && fs_forget_v1(v->core,next(v),n->key,count)) return;
    n->refs -= count;
    if (!n->opens && !n->refs) { *p = n->next; free(n); }
}
static void forget(fuse_req_t req, fuse_ino_t id, uint64_t count) {
    drop(fuse_req_userdata(req),id,count);
    fuse_reply_none(req);
}
static void forget_many(fuse_req_t req, size_t count, struct fuse_forget_data *batch) {
    for (size_t i=0; i<count; i++) drop(fuse_req_userdata(req),batch[i].ino,batch[i].nlookup);
    fuse_reply_none(req);
}

static void lookup(fuse_req_t req, fuse_ino_t id, const char *name) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *parent = get(req,id);
    if (!parent) return;
    fs_entry_v1 e;
    int rc = fs_lookup_entry_v1(v->core,next(v),parent->key,(const uint8_t *)name,strlen(name),&e);
    if (rc) { fuse_reply_err(req,status(rc)); return; }
    fs_node key = e.stat.node;
    struct inode **p = slot(v,key.id);
    if (!*p) *p = calloc(1,sizeof **p);
    if (!*p) {
        fs_forget_v1(v->core,next(v),key,1);
        fuse_reply_err(req,ENOMEM);
        return;
    }
    (*p)->key = key;
    (*p)->refs++;
    struct fuse_entry_param reply = {.ino=key.id,.generation=key.generation,
        .attr=attributes(&e),.attr_timeout=60,.entry_timeout=60};
    if (fuse_reply_entry(req,&reply) < 0) drop(v,key.id,1);
}

static void getattr_cb(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) {
    (void)fi;
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    fs_entry_v1 e;
    int rc = fs_stat_entry_v1(v->core,next(v),n->key,&e);
    if (rc) { fuse_reply_err(req,status(rc)); return; }
    struct stat st = attributes(&e);
    fuse_reply_attr(req,&st,60);
}

static void acquire(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi, int dir) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    fs_stat_v1 st;
    int rc = fs_stat_node_v1(v->core,next(v),n->key,&st);
    if (rc) { fuse_reply_err(req,status(rc)); return; }
    if ((fi->flags & (O_ACCMODE | O_TRUNC)) != O_RDONLY) { fuse_reply_err(req,EROFS); return; }
    if (dir != (st.kind == 2)) { fuse_reply_err(req,dir ? ENOTDIR : EISDIR); return; }
    if (!(st.mode & 0400)) { fuse_reply_err(req,EACCES); return; }
    // No mutable per-open offset. An open pins this session table entry.
    fi->fh = id;
    if (!fuse_reply_open(req,fi)) n->opens++;
}
static void open_file(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { acquire(req,id,fi,0); }
static void open_dir(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { acquire(req,id,fi,1); }
static void release(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = *slot(v,id);
    if (fi->fh != id || !n || !n->opens) { fuse_reply_err(req,EBADF); return; }
    n->opens--;
    drop(v,id,0);
    fuse_reply_err(req,0);
}

static void read_file(fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if (fi->fh != id || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (off < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    uint8_t *data = malloc(size ? size : 1);
    if (!data) { fuse_reply_err(req,ENOMEM); return; }
    uint32_t count;
    int rc = fs_read_at_v1(v->core,next(v),n->key,off,data,size,&count);
    if (rc) fuse_reply_err(req,status(rc));
    else fuse_reply_buf(req,(char *)data,count);
    free(data);
}

static void read_dir(fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if (fi->fh != id || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (off < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    char *data = malloc(size ? size : 1);
    if (!data) { fuse_reply_err(req,ENOMEM); return; }
    size_t used = 0;
    int rc = 0;
    // Children start at 2. Reserve 1 and 2 for dot cookies, encode IDs as id+1.
    if (off < 2) {
        fs_entry_v1 dir;
        rc = fs_stat_entry_v1(v->core,next(v),n->key,&dir);
        if (rc) goto done;
        while (off < 2) {
            struct stat st = {.st_ino=off ? dir.parent : id,.st_mode=S_IFDIR};
            size_t len = fuse_add_direntry(req,data+used,size-used,off ? ".." : ".",&st,off+1);
            if (len > size-used) goto done;
            used += len;
            off++;
        }
    }
    uint64_t cookie = off == 2 ? 0 : (uint64_t)off-1, verifier = 0;
    while (used < size) {
        fs_entry_v1 entries[128];
        uint32_t count;
        rc = fs_list_v1(v->core,next(v),n->key,cookie,verifier,entries,128,&count,&verifier);
        if (rc || !count) break;
        for (uint32_t i=0; i<count; i++) {
            fs_entry_v1 *e = entries+i;
            struct stat st = attributes(e);
            char name[256] = {0};
            memcpy(name,e->name,e->name_len);
            cookie = e->stat.node.id;
            if (cookie >= INT64_MAX) { rc=FS_TOO_LARGE; goto done; }
            size_t len = fuse_add_direntry(req,data+used,size-used,name,&st,cookie+1);
            if (len > size-used) goto done;
            used += len;
        }
        if (count < 128) break;
    }
done:
    if (rc) fuse_reply_err(req,status(rc));
    else fuse_reply_buf(req,data,used);
    free(data);
}
static void sync_cb(fuse_req_t req, fuse_ino_t id, int data_only, struct fuse_file_info *fi) {
    (void)id; (void)data_only; (void)fi;
    struct volume *v = fuse_req_userdata(req);
    uint64_t seq;
    fuse_reply_err(req,status(fs_barrier_v1(v->core,next(v),&seq)));
}
static const struct fuse_lowlevel_ops ops = {
    .lookup=lookup, .getattr=getattr_cb, .forget=forget, .forget_multi=forget_many,
    .open=open_file, .opendir=open_dir, .release=release, .releasedir=release,
    .read=read_file, .readdir=read_dir, .fsync=sync_cb, .fsyncdir=sync_cb
};

static int contains(const char *a, const char *b) {
    size_t n = strlen(a);
    return n == 1 || (!strncmp(a,b,n) && (!b[n] || b[n]=='/'));
}

int main(int argc, char **argv) {
    if (argc != 3 || fs_abi_version() != 0x10001) {
        fprintf(stderr,"rustfs SOURCE MOUNTPOINT\n");
        return 2;
    }
    char source[PATH_MAX], mountpoint[PATH_MAX];
    struct stat st;
    if (!realpath(argv[1],source) || !realpath(argv[2],mountpoint) ||
        contains(source,mountpoint) || contains(mountpoint,source) ||
        lstat(argv[2],&st) || !S_ISDIR(st.st_mode) || st.st_uid != geteuid()) return 2;
    int fd = open(argv[1],O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
    if (fd < 0) { perror("open"); return 1; }
    struct volume v = {0};
    int rc = fs_open_reference_v1(fd,1,&v.core,&v.request);
    close(fd);
    if (rc) { errno=status(rc); perror("volume"); return 1; }
    struct inode root = {.key={1,1}};
    v.nodes[1] = &root;
    char *options[] = {argv[0],"-oro,nodev,nosuid,noexec,default_permissions",NULL};
    struct fuse_args args = FUSE_ARGS_INIT(2,options);
    struct fuse_session *session = fuse_session_new(&args,&ops,sizeof ops,&v);
    int result = 1;
    if (session && !fuse_set_signal_handlers(session)) {
        if (!fuse_session_mount(session,mountpoint)) {
            result = fuse_session_loop(session) != 0;
            fuse_session_unmount(session);
        }
        fuse_remove_signal_handlers(session);
    }
    if (session) fuse_session_destroy(session);
    fuse_opt_free_args(&args);
    // FUSE can omit FORGET on unmount.
    for (size_t i=0;i<BUCKETS;i++) {
        for (struct inode *p=v.nodes[i], *q; p; p=q) {
            q=p->next;
            if (p->refs && fs_forget_v1(v.core,next(&v),p->key,p->refs)) result=1;
            if (p != &root) free(p);
        }
    }
    uint64_t seq;
    if (fs_barrier_v1(v.core,next(&v),&seq) || fs_close_v1(&v.core)) result=1;
    return result;
}
