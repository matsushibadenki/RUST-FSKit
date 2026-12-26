// SPDX-License-Identifier: MIT
// libfuse3 low-level adapter. Serialize backend access while allowing interrupts.
#define _GNU_SOURCE
#define FUSE_USE_VERSION 312
#include <fuse_lowlevel.h>
#include "fs_core.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

#define INITIAL_BUCKETS 64
#define MAX_READ (1U << 20)
#define DEFAULT_READ_TIMEOUT_MS 30000U
struct inode {
    fs_node key;
    uint64_t refs, opens;
    struct inode *next;
};
struct volume {
    fs_session *core;
    fs_request request;
    int writable;
    struct inode **nodes;
    size_t buckets, node_count;
    pthread_mutex_t lock;
    struct fuse_session *session;
    unsigned timeout_ms;
};

static int status(int code) {
    static const int codes[] = {0, ENOENT, ESTALE, EACCES, EIO, EINVAL, EROFS,
        EBUSY, ENOTSUP, ENOSPC, ECANCELED, EFBIG, ENOTDIR, EISDIR, EEXIST, ENOTEMPTY, ENODATA, ERANGE, ETIMEDOUT};
    return (unsigned)code < sizeof(codes)/sizeof(*codes) ? codes[code] : EIO;
}

struct read_request {
    fuse_req_t req;
    uint64_t deadline;
#ifdef RUSTFS_TEST_READ_PAUSE
    int paused;
#endif
};

static struct read_request begin_read(fuse_req_t req);
static int32_t check_read(void *context);
static int pause_read(struct read_request *read, const char *operation);

static int read_status(int code) {
    return code == FS_CANCELLED ? EINTR : status(code);
}

static fs_request next(struct volume *v) {
    v->request.request_id++;
    return v->request;
}

static size_t bucket(fuse_ino_t id, size_t buckets) {
    return (id ^ (id >> 32)) & (buckets - 1);
}

static int init_nodes(struct volume *v, struct inode *root) {
    v->nodes = calloc(INITIAL_BUCKETS,sizeof *v->nodes);
    if (!v->nodes) return ENOMEM;
    v->buckets = INITIAL_BUCKETS;
    v->nodes[bucket(root->key.id,v->buckets)] = root;
    v->node_count = 1;
    return 0;
}

static int grow_nodes(struct volume *v) {
    if (v->buckets > SIZE_MAX / sizeof *v->nodes / 2) return ENOMEM;
    size_t buckets = v->buckets * 2;
    struct inode **nodes = calloc(buckets,sizeof *nodes);
    if (!nodes) return ENOMEM;
    for (size_t i=0; i<v->buckets; i++) {
        for (struct inode *n=v->nodes[i], *next_node; n; n=next_node) {
            next_node = n->next;
            size_t index = bucket(n->key.id,buckets);
            n->next = nodes[index];
            nodes[index] = n;
        }
    }
    free(v->nodes);
    v->nodes = nodes;
    v->buckets = buckets;
    return 0;
}

static struct inode **slot(struct volume *v, fuse_ino_t id) {
    struct inode **p = &v->nodes[bucket(id,v->buckets)];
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

static struct stat attributes(const struct volume *v, const fs_entry_v2 *e) {
    int dir = e->entry.stat.kind == 2;
    return (struct stat){
        .st_ino = e->entry.stat.node.id, .st_uid = geteuid(), .st_gid = getegid(),
        .st_mode = (dir ? S_IFDIR : S_IFREG) | (e->entry.stat.mode & (dir ? (v->writable ? 0700 : 0500) : (v->writable ? 0600 : 0400))),
        .st_size = e->entry.stat.size, .st_nlink = !e->entry.parent ? 0 : (dir ? 2 : 1), .st_blksize = 65536,
        .st_atim = stamp(e->atime_ns), .st_mtim = stamp(e->entry.mtime_ns), .st_ctim = stamp(e->entry.ctime_ns)
    };
}

static void drop(struct volume *v, fuse_ino_t id, uint64_t count) {
    struct inode **p = slot(v,id), *n = *p;
    if (!n || id == FUSE_ROOT_ID || count > n->refs) return;
    if (count && fs_forget_v1(v->core,next(v),n->key,count)) return;
    n->refs -= count;
    if (!n->opens && !n->refs) {
        *p = n->next;
        free(n);
        v->node_count--;
    }
}
static void forget(fuse_req_t req, fuse_ino_t id, uint64_t count) {
    drop(fuse_req_userdata(req),id,count);
    fuse_reply_none(req);
}
static void forget_many(fuse_req_t req, size_t count, struct fuse_forget_data *batch) {
    for (size_t i=0; i<count; i++) drop(fuse_req_userdata(req),batch[i].ino,batch[i].nlookup);
    fuse_reply_none(req);
}

static int allocate_inode(struct volume *v, struct inode **inode) {
    if (v->node_count == v->buckets) {
        int error = grow_nodes(v);
        if (error) return error;
    }
    *inode = calloc(1,sizeof **inode);
    return *inode ? 0 : ENOMEM;
}

static void insert_inode(struct volume *v, struct inode *inode, fs_node key) {
    inode->key = key;
    inode->refs = 1;
    *slot(v,key.id) = inode;
    v->node_count++;
}

// The core already owns one lookup reference for this entry.
static int register_lookup(struct volume *v, fs_node key) {
    struct inode **p = slot(v,key.id);
    if (*p) {
        // Later FUSE requests carry only the node ID. A live slot must
        // continue to address the same generation until release and forget.
        if ((*p)->key.generation != key.generation) return ESTALE;
        if ((*p)->refs == UINT64_MAX) return EOVERFLOW;
        (*p)->refs++;
        return 0;
    }
    struct inode *n;
    int error = allocate_inode(v,&n);
    if (error) return error;
    insert_inode(v,n,key);
    return 0;
}

static struct fuse_entry_param entry_reply(const struct volume *v, const fs_entry_v2 *e) {
    return (struct fuse_entry_param){.ino=e->entry.stat.node.id,.generation=e->entry.stat.node.generation,
        .attr=attributes(v,e),.attr_timeout=v->writable ? 0 : 60,.entry_timeout=v->writable ? 0 : 60};
}

static void lookup(fuse_req_t req, fuse_ino_t id, const char *name, struct read_request *read) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *parent = get(req,id);
    if (!parent) return;
    fs_entry_v2 e;
    int rc = fs_lookup_controlled_v1(v->core,next(v),parent->key,(const uint8_t *)name,
                                     strlen(name),&e,(fs_read_control_v1){check_read,read});
    if (rc) { fuse_reply_err(req,read_status(rc)); return; }
    fs_node key = e.entry.stat.node;
    rc = register_lookup(v,key);
    if (rc) {
        fs_forget_v1(v->core,next(v),key,1);
        fuse_reply_err(req,rc);
        return;
    }
    struct fuse_entry_param reply = entry_reply(v,&e);
    rc = pause_read(read,"lookup");
    if (!rc) rc = check_read(read);
    if (rc) {
        drop(v,key.id,1);
#ifdef RUSTFS_TEST_READ_PAUSE
        if (read->paused) {
            struct inode *remaining = *slot(v,key.id);
            fprintf(stderr,"lookup refs %llu\n",(unsigned long long)(remaining ? remaining->refs : 0));
        }
#endif
        fuse_reply_err(req,read_status(rc));
        return;
    }
    if (fuse_reply_entry(req,&reply) < 0) drop(v,key.id,1);
}

static void getattr_cb(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi,
                       struct read_request *read) {
    (void)fi;
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    fs_entry_v2 e;
    int rc = fs_stat_controlled_v1(v->core,next(v),n->key,&e,(fs_read_control_v1){check_read,read});
    if (!rc) rc = pause_read(read,"getattr");
    if (!rc) rc = check_read(read);
    if (rc) { fuse_reply_err(req,read_status(rc)); return; }
    struct stat st = attributes(v,&e);
    fuse_reply_attr(req,&st,v->writable ? 0 : 60);
}

static unsigned access_mode(int flags) {
    switch (flags & O_ACCMODE) {
        case O_RDONLY: return 1;
        case O_WRONLY: return 2;
        case O_RDWR: return 3;
        default: return 0;
    }
}

static int open_regular(struct volume *v, fs_node node, struct fuse_file_info *fi) {
    unsigned mode = access_mode(fi->flags);
    if (!mode || ((fi->flags & O_TRUNC) && !(mode & 2))) return EINVAL;
    int rc = fs_open_file_v1(v->core,next(v),node,mode,&fi->fh);
    if (rc) return status(rc);
    if (fi->flags & O_TRUNC) {
        fs_entry_v2 entry;
        rc = fs_set_v3(v->core,next(v),node,fi->fh,FS_SET_SIZE,0,0,
                       (fs_time_v1){0},(fs_time_v1){0},&entry);
        if (rc) fs_release_file_v1(v->core,next(v),node,fi->fh);
    }
    return status(rc);
}

static void acquire(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi, int dir) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if (!dir && v->writable) {
        int error = open_regular(v,n->key,fi);
        if (error) { fuse_reply_err(req,error); return; }
    } else {
        fs_stat_v1 st;
        int rc = fs_stat_node_v1(v->core,next(v),n->key,&st);
        if (rc) { fuse_reply_err(req,status(rc)); return; }
        if ((fi->flags & (O_ACCMODE | O_TRUNC)) != O_RDONLY) { fuse_reply_err(req,EROFS); return; }
        if (dir != (st.kind == 2)) { fuse_reply_err(req,dir ? ENOTDIR : EISDIR); return; }
        uint32_t required = dir ? 0500 : 0400;
        if ((st.mode & required) != required) { fuse_reply_err(req,EACCES); return; }
        fi->fh = id;
    }
#ifdef RUSTFS_TEST_READ_PAUSE
    const char *selected = getenv("RUSTFS_TEST_PAUSE");
    if (!dir && selected && !strcmp(selected,"read")) fi->direct_io = 1;
#endif
    if (!fuse_reply_open(req,fi)) n->opens++;
    else if (!dir && v->writable) fs_release_file_v1(v->core,next(v),n->key,fi->fh);
}
static void open_file(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { acquire(req,id,fi,0); }
static void open_dir(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { acquire(req,id,fi,1); }

static void release_open(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi, int dir) {
    struct volume *v = fuse_req_userdata(req);
    // Kernel cleanup may run without the credentials of the originating open.
    struct inode *n = *slot(v,id);
    if (!n || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (v->writable && !dir) {
        int rc = fs_release_file_v1(v->core,next(v),n->key,fi->fh);
        if (rc) { fuse_reply_err(req,status(rc)); return; }
    } else if (fi->fh != id) {
        fuse_reply_err(req,EBADF);
        return;
    }
    n->opens--;
    drop(v,id,0);
    fuse_reply_err(req,0);
}
static void release(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { release_open(req,id,fi,0); }
static void release_dir(fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi) { release_open(req,id,fi,1); }

static uint64_t monotonic_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC,&now);
    return (uint64_t)now.tv_sec*1000 + now.tv_nsec/1000000;
}

static struct read_request begin_read(fuse_req_t req) {
    const struct volume *v = fuse_req_userdata(req);
    unsigned timeout = v->timeout_ms ? v->timeout_ms : DEFAULT_READ_TIMEOUT_MS;
    return (struct read_request){.req=req,.deadline=monotonic_ms()+timeout};
}

static int32_t check_read(void *context) {
    struct read_request *read = context;
    struct volume *v = fuse_req_userdata(read->req);
    if ((v->session && fuse_session_exited(v->session)) || fuse_req_interrupted(read->req))
        return FS_CANCELLED;
    return monotonic_ms() >= read->deadline ? FS_TIMED_OUT : FS_OK;
}

#ifdef RUSTFS_TEST_READ_PAUSE
// Development binary only. Report one in-flight request and hold it until cancelled.
static int pause_read(struct read_request *read, const char *operation) {
    static int paused;
    const char *selected = getenv("RUSTFS_TEST_PAUSE");
    if (paused || !selected || strcmp(selected,operation)) return FS_OK;
    paused = 1;
    read->paused = 1;
    fprintf(stderr,"paused %s\n",operation);
    int rc;
    while (!(rc = check_read(read))) {
        const struct timespec interval = {.tv_nsec=1000000};
        nanosleep(&interval,NULL);
    }
    fprintf(stderr,"stopped %s %d\n",operation,status(rc));
    return rc;
}
#else
static int pause_read(struct read_request *read, const char *operation) {
    (void)read;
    (void)operation;
    return FS_OK;
}
#endif

static void read_file(fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi,
                      struct read_request *read) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if ((!v->writable && fi->fh != id) || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (off < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    uint8_t *data = malloc(size ? size : 1);
    if (!data) { fuse_reply_err(req,ENOMEM); return; }
    uint32_t count = 0;
    int rc = pause_read(read,"read");
    if (!rc) rc = fs_read_controlled_v1(v->core,next(v),n->key,v->writable ? fi->fh : 0,
        off,data,size,&count,(fs_read_control_v1){check_read,read});
    if (!rc) rc = check_read(read);
    if (rc) fuse_reply_err(req,rc == FS_CANCELLED ? EINTR : status(rc));
    else fuse_reply_buf(req,(char *)data,count);
    free(data);
}

static void read_dir(fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi,
                     struct read_request *read) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if (fi->fh != id || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (off < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    char *data = malloc(size ? size : 1);
    if (!data) { fuse_reply_err(req,ENOMEM); return; }
    size_t used = 0;
    int rc = pause_read(read,"readdir");
    if (rc) goto done;
    // Children start at 2. Reserve 1 and 2 for dot cookies, encode IDs as id+1.
    if (off < 2) {
        fs_entry_v2 dir;
        rc = fs_stat_entry_v2(v->core,next(v),n->key,&dir);
        if (rc) goto done;
        while (off < 2) {
            struct stat st = {.st_ino=off ? dir.entry.parent : id,.st_mode=S_IFDIR};
            size_t len = fuse_add_direntry(req,data+used,size-used,off ? ".." : ".",&st,off+1);
            if (len > size-used) goto done;
            used += len;
            off++;
        }
    }
    uint64_t cookie = off == 2 ? 0 : (uint64_t)off-1;
    while (used < size) {
        fs_entry_v2 entries[128];
        uint32_t count;
        rc = fs_list_linux_controlled_v1(v->core,next(v),n->key,cookie,0,entries,128,&count,
                                        (fs_read_control_v1){check_read,read});
        if (rc || !count) break;
        for (uint32_t i=0; i<count; i++) {
            rc = check_read(read);
            if (rc) goto done;
            fs_entry_v2 *e = entries+i;
            struct stat st = attributes(v,e);
            char name[256] = {0};
            memcpy(name,e->entry.name,e->entry.name_len);
            cookie = e->entry.stat.node.id;
            if (cookie >= INT64_MAX) { rc=FS_TOO_LARGE; goto done; }
            size_t len = fuse_add_direntry(req,data+used,size-used,name,&st,cookie+1);
            if (len > size-used) goto done;
            used += len;
        }
        if (count < 128) break;
    }
done:
    if (!rc) rc = check_read(read);
    if (rc) fuse_reply_err(req,rc == FS_CANCELLED ? EINTR : status(rc));
    else fuse_reply_buf(req,data,used);
    free(data);
}
static void read_dir_plus(fuse_req_t req, fuse_ino_t id, size_t size, off_t off,
                          struct fuse_file_info *fi, struct read_request *read) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *n = get(req,id);
    if (!n) return;
    if (fi->fh != id || !n->opens) { fuse_reply_err(req,EBADF); return; }
    if (off < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    if (!size) { fuse_reply_buf(req,NULL,0); return; }
    char *data = malloc(size);
    if (!data) { fuse_reply_err(req,ENOMEM); return; }

    size_t used = 0;
    uint32_t packed = 0, count = 0;
    fs_entry_v2 entries[128];
    int error = 0;
    if (off < 2) {
        fs_entry_v2 dir;
        error = status(fs_stat_entry_v2(v->core,next(v),n->key,&dir));
        if (error) goto reply;
        while (off < 2) {
            // Dot records do not acquire lookup references.
            struct fuse_entry_param dot = {0};
            dot.attr.st_ino = off ? dir.entry.parent : id;
            dot.attr.st_mode = S_IFDIR;
            size_t length = fuse_add_direntry_plus(req,data+used,size-used,off ? ".." : ".", &dot,off+1);
            if (length > size-used) goto reply;
            used += length;
            off++;
        }
    }
    uint64_t cookie = off == 2 ? 0 : (uint64_t)off-1;
    int rc = fs_list_linux_controlled_v1(v->core,next(v),n->key,cookie,1,entries,128,&count,
                                        (fs_read_control_v1){check_read,read});
    error = rc == FS_CANCELLED ? EINTR : status(rc);
    if (error) goto reply;
    // Return at most one bounded page per reply. It already contains all attributes.
    for (; packed<count; packed++) {
        rc = check_read(read);
        if (rc) { error = rc == FS_CANCELLED ? EINTR : status(rc); break; }
        fs_entry_v2 *entry = entries+packed;
        fs_node key = entry->entry.stat.node;
        if (key.id >= INT64_MAX) { error=EFBIG; break; }
        struct fuse_entry_param item = entry_reply(v,entry);
        char name[256] = {0};
        memcpy(name,entry->entry.name,entry->entry.name_len);
        size_t length = fuse_add_direntry_plus(req,data+used,size-used,name,&item,key.id+1);
        if (length > size-used) break;
        error = register_lookup(v,key);
        if (error) break;
        used += length;
    }
    if (!error && packed) {
        rc = pause_read(read,"readdirplus");
        error = rc == FS_CANCELLED ? EINTR : status(rc);
    }
reply:
    for (uint32_t i=packed; i<count; i++)
        fs_forget_v1(v->core,next(v),entries[i].entry.stat.node,1);
    int delivered = 0;
    if (!error) {
        int rc = check_read(read);
        error = rc == FS_CANCELLED ? EINTR : status(rc);
    }
    if (error) fuse_reply_err(req,error);
    else delivered = fuse_reply_buf(req,data,used) == 0;
    if (!delivered)
        for (uint32_t i=0; i<packed; i++)
            drop(v,entries[i].entry.stat.node.id,1);
    free(data);
}

static void initialize(void *userdata, struct fuse_conn_info *connection) {
    (void)userdata;
    connection->want &= ~FUSE_CAP_WRITEBACK_CACHE;
    connection->want |= connection->capable & FUSE_CAP_READDIRPLUS;
#ifdef RUSTFS_TEST_READ_PAUSE
    const char *selected = getenv("RUSTFS_TEST_PAUSE");
    if (selected && !strcmp(selected,"readdir"))
        connection->want &= ~(FUSE_CAP_READDIRPLUS | FUSE_CAP_READDIRPLUS_AUTO);
    if (selected && !strcmp(selected,"readdirplus"))
        connection->want &= ~FUSE_CAP_READDIRPLUS_AUTO;
    if (selected && !strcmp(selected,"read"))
        connection->want &= ~(FUSE_CAP_ASYNC_READ | FUSE_CAP_ASYNC_DIO);
#endif
}

static void write_file(fuse_req_t req, fuse_ino_t id, const char *data, size_t size, off_t offset,
                       struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *file = get(req,id);
    if (!file) return;
    if (!v->writable) { fuse_reply_err(req,EROFS); return; }
    if (!file->opens || !fi->fh) { fuse_reply_err(req,EBADF); return; }
    if (offset < 0 || size > MAX_READ) { fuse_reply_err(req,EINVAL); return; }
    fs_entry_v2 result;
    if (fi->flags & O_APPEND) {
            // The volume lock serializes this size query with the write.
        int rc = fs_stat_entry_v2(v->core,next(v),file->key,&result);
        if (rc) { fuse_reply_err(req,status(rc)); return; }
        offset = result.entry.stat.size;
    }
    int rc = fs_write_v2(v->core,next(v),file->key,fi->fh,offset,(const uint8_t *)data,size,&result);
    if (rc) fuse_reply_err(req,status(rc));
    else fuse_reply_write(req,size);
}

static void create_entry(fuse_req_t req, fuse_ino_t id, const char *name, mode_t mode,
                         struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *parent = get(req,id);
    if (!parent) return;
    if (!v->writable) { fuse_reply_err(req,EROFS); return; }
    unsigned access = fi ? access_mode(fi->flags) : 0;
    if (fi && !access) { fuse_reply_err(req,EINVAL); return; }
    // Allocate before committing a new name, so ENOMEM leaves no entry behind.
    struct inode *inode;
    int error = allocate_inode(v,&inode);
    if (error) { fuse_reply_err(req,error); return; }
    fs_entry_v2 entry;
    int rc;
    if (fi) {
        fs_opened_entry_v1 opened;
        rc = fs_create_open_v1(v->core,next(v),parent->key,(const uint8_t *)name,strlen(name),
                               mode,access,&opened);
        entry = opened.entry;
        fi->fh = opened.fh;
    } else {
        rc = fs_create_v2(v->core,next(v),parent->key,(const uint8_t *)name,strlen(name),2,mode,&entry);
    }
    if (rc) {
        free(inode);
        fuse_reply_err(req,status(rc));
        return;
    }
    fs_node key = entry.entry.stat.node;
    if (*slot(v,key.id)) {
        if (fi) fs_release_file_v1(v->core,next(v),key,fi->fh);
        fs_forget_v1(v->core,next(v),key,1);
        free(inode);
        fuse_reply_err(req,ESTALE);
        return;
    }
    insert_inode(v,inode,key);
    struct fuse_entry_param reply = entry_reply(v,&entry);
    if (!fi) {
        if (fuse_reply_entry(req,&reply) < 0) drop(v,key.id,1);
        return;
    }
    if (fuse_reply_create(req,&reply,fi) < 0) {
        fs_release_file_v1(v->core,next(v),key,fi->fh);
        drop(v,key.id,1);
    } else {
        inode->opens++;
    }
}
static void create_file(fuse_req_t req, fuse_ino_t parent, const char *name, mode_t mode,
                        struct fuse_file_info *fi) { create_entry(req,parent,name,mode,fi); }
static void mkdir_cb(fuse_req_t req, fuse_ino_t id, const char *name, mode_t mode) {
    create_entry(req,id,name,mode,NULL);
}

static void remove_entry(fuse_req_t req, fuse_ino_t id, const char *name, uint32_t kind) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *parent = get(req,id);
    if (!parent) return;
    int rc = fs_remove_v1(v->core,next(v),parent->key,(const uint8_t *)name,strlen(name),kind,(fs_node){0});
    fuse_reply_err(req,status(rc));
}
static void unlink_cb(fuse_req_t req, fuse_ino_t id, const char *name) { remove_entry(req,id,name,1); }
static void rmdir_cb(fuse_req_t req, fuse_ino_t id, const char *name) { remove_entry(req,id,name,2); }

static void rename_cb(fuse_req_t req, fuse_ino_t from, const char *src,
                      fuse_ino_t to, const char *dst, unsigned flags) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *source = get(req,from);
    if (!source) return;
    struct inode *target = get(req,to);
    if (!target) return;
    if (!v->writable) { fuse_reply_err(req,EROFS); return; }
    // renameat2's no-replace flag is available in the Linux C headers.
    if (flags & ~RENAME_NOREPLACE) { fuse_reply_err(req,ENOTSUP); return; }
    int rc = fs_rename_v1(v->core,next(v),source->key,(const uint8_t *)src,strlen(src),
                          target->key,(const uint8_t *)dst,strlen(dst),(fs_node){0},(fs_node){0},!flags);
    fuse_reply_err(req,status(rc));
}

static void setattr_cb(fuse_req_t req, fuse_ino_t id, struct stat *st, int mask, struct fuse_file_info *fi) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *file = get(req,id);
    if (!file) return;
    if (!v->writable) { fuse_reply_err(req,EROFS); return; }
    if (mask & (FUSE_SET_ATTR_UID | FUSE_SET_ATTR_GID)) {
        fuse_reply_err(req,ENOTSUP);
        return;
    }
    uint32_t bits = (mask & FUSE_SET_ATTR_SIZE ? FS_SET_SIZE : 0)
                  | (mask & FUSE_SET_ATTR_MODE ? FS_SET_MODE : 0);
    // libfuse can supply both the explicit and NOW bits. NOW takes precedence.
    if (mask & FUSE_SET_ATTR_ATIME_NOW) bits |= FS_SET_ATIME_NOW;
    else if (mask & FUSE_SET_ATTR_ATIME) bits |= FS_SET_ATIME;
    if (mask & FUSE_SET_ATTR_MTIME_NOW) bits |= FS_SET_MTIME_NOW;
    else if (mask & FUSE_SET_ATTR_MTIME) bits |= FS_SET_MTIME;
    if (!bits) {
        struct read_request read = begin_read(req);
        getattr_cb(req,id,fi,&read);
        return;
    }
    if ((bits & FS_SET_SIZE) && st->st_size < 0) { fuse_reply_err(req,EINVAL); return; }
    fs_time_v1 accessed = {0}, modified = {0};
    if (bits & FS_SET_ATIME) accessed = (fs_time_v1){st->st_atim.tv_sec,st->st_atim.tv_nsec};
    if (bits & FS_SET_MTIME) modified = (fs_time_v1){st->st_mtim.tv_sec,st->st_mtim.tv_nsec};
    fs_entry_v2 result;
    uint64_t fh = (bits & FS_SET_SIZE) && fi ? fi->fh : 0;
    int rc = fs_set_v3(v->core,next(v),file->key,fh,bits,st->st_size,st->st_mode,accessed,modified,&result);
    if (rc) { fuse_reply_err(req,status(rc)); return; }
    struct stat reply = attributes(v,&result);
    fuse_reply_attr(req,&reply,0);
}

static void sync_cb(fuse_req_t req, fuse_ino_t id, int data_only, struct fuse_file_info *fi) {
    (void)id; (void)data_only; (void)fi;
    struct volume *v = fuse_req_userdata(req);
    uint64_t seq;
    fuse_reply_err(req,status(fs_barrier_v1(v->core,next(v),&seq)));
}

static void statfs_cb(fuse_req_t req, fuse_ino_t id) {
    (void)id;
    struct volume *v = fuse_req_userdata(req);
    if (fuse_req_ctx(req)->uid != geteuid()) { fuse_reply_err(req,EACCES); return; }
    fs_space_v1_record space;
    int rc = fs_space_v1(v->core,next(v),&space);
    if (rc) { fuse_reply_err(req,status(rc)); return; }
    struct statvfs st = {.f_bsize=space.fragment,.f_frsize=space.fragment,
        .f_blocks=space.blocks,.f_bfree=space.free,.f_bavail=v->writable ? space.available : 0,
        .f_files=space.files,.f_ffree=space.free_files,.f_namemax=255};
    fuse_reply_statfs(req,&st);
}

static int xattr_error(int code) {
    return code == FS_TOO_LARGE ? E2BIG : status(code);
}

static void read_xattrs(fuse_req_t req, fuse_ino_t id, const char *name, size_t size,
                        struct read_request *read) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *file = get(req,id);
    if (!file) return;
    uint32_t capacity = size > FS_XATTR_SIZE_LIMIT ? FS_XATTR_SIZE_LIMIT : size;
    uint8_t *buf = capacity ? malloc(capacity) : NULL;
    if (capacity && !buf) { fuse_reply_err(req,ENOMEM); return; }
    uint32_t count;
    int rc;
    fs_read_control_v1 control = {check_read,read};
    if (name) {
        rc = fs_get_xattr_controlled_v1(v->core,next(v),file->key,FS_XATTR_LINUX_USER,
            (const uint8_t *)name,strlen(name),buf,capacity,&count,control);
    } else {
        rc = fs_list_xattrs_controlled_v1(v->core,next(v),file->key,FS_XATTR_LINUX_USER,
                                          buf,capacity,&count,control);
    }
    if (!rc) rc = pause_read(read,name ? "getxattr" : "listxattr");
    if (!rc) rc = check_read(read);
    if (rc) fuse_reply_err(req,rc == FS_TOO_LARGE ? E2BIG : read_status(rc));
    else if (!size) fuse_reply_xattr(req,count);
    else fuse_reply_buf(req,(const char *)buf,count);
    free(buf);
}

static void getxattr_cb(fuse_req_t req, fuse_ino_t id, const char *name, size_t size,
                        struct read_request *read) {
    read_xattrs(req,id,name,size,read);
}

static void listxattr_cb(fuse_req_t req, fuse_ino_t id, size_t size, struct read_request *read) {
    read_xattrs(req,id,NULL,size,read);
}

static void change_xattr(fuse_req_t req, fuse_ino_t id, const char *name, const char *value,
                         size_t size, uint32_t policy) {
    struct volume *v = fuse_req_userdata(req);
    struct inode *file = get(req,id);
    if (!file) return;
    if (!v->writable) { fuse_reply_err(req,EROFS); return; }
    if (size > FS_XATTR_SIZE_LIMIT) { fuse_reply_err(req,E2BIG); return; }
    int rc = fs_set_xattr_v1(v->core,next(v),file->key,FS_XATTR_LINUX_USER,
        (const uint8_t *)name,strlen(name),(const uint8_t *)value,size,policy);
    fuse_reply_err(req,xattr_error(rc));
}

static void setxattr_cb(fuse_req_t req, fuse_ino_t id, const char *name, const char *value,
                        size_t size, int flags) {
    uint32_t policy;
    switch (flags) {
        case 0: policy=FS_XATTR_SET; break;
        case XATTR_CREATE: policy=FS_XATTR_CREATE; break;
        case XATTR_REPLACE: policy=FS_XATTR_REPLACE; break;
        default: fuse_reply_err(req,EINVAL); return;
    }
    change_xattr(req,id,name,value,size,policy);
}

static void removexattr_cb(fuse_req_t req, fuse_ino_t id, const char *name) {
    change_xattr(req,id,name,NULL,0,FS_XATTR_REMOVE);
}

#define SERIALIZE(name, params, args) \
    static void serial_##name params { \
        struct volume *v = fuse_req_userdata(req); \
        pthread_mutex_lock(&v->lock); \
        name args; \
        pthread_mutex_unlock(&v->lock); \
    }
SERIALIZE(forget, (fuse_req_t req, fuse_ino_t id, uint64_t count), (req,id,count))
SERIALIZE(forget_many, (fuse_req_t req, size_t count, struct fuse_forget_data *batch), (req,count,batch))
SERIALIZE(open_file, (fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi), (req,id,fi))
SERIALIZE(open_dir, (fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi), (req,id,fi))
SERIALIZE(release, (fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi), (req,id,fi))
SERIALIZE(release_dir, (fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi), (req,id,fi))
SERIALIZE(create_file, (fuse_req_t req, fuse_ino_t id, const char *name, mode_t mode, struct fuse_file_info *fi), (req,id,name,mode,fi))
SERIALIZE(mkdir_cb, (fuse_req_t req, fuse_ino_t id, const char *name, mode_t mode), (req,id,name,mode))
SERIALIZE(unlink_cb, (fuse_req_t req, fuse_ino_t id, const char *name), (req,id,name))
SERIALIZE(rmdir_cb, (fuse_req_t req, fuse_ino_t id, const char *name), (req,id,name))
SERIALIZE(setxattr_cb, (fuse_req_t req, fuse_ino_t id, const char *name, const char *value, size_t size, int flags), (req,id,name,value,size,flags))
SERIALIZE(removexattr_cb, (fuse_req_t req, fuse_ino_t id, const char *name), (req,id,name))
SERIALIZE(rename_cb, (fuse_req_t req, fuse_ino_t from, const char *src, fuse_ino_t to, const char *dst, unsigned flags), (req,from,src,to,dst,flags))
SERIALIZE(setattr_cb, (fuse_req_t req, fuse_ino_t id, struct stat *st, int mask, struct fuse_file_info *fi), (req,id,st,mask,fi))
SERIALIZE(write_file, (fuse_req_t req, fuse_ino_t id, const char *data, size_t size, off_t off, struct fuse_file_info *fi), (req,id,data,size,off,fi))
SERIALIZE(statfs_cb, (fuse_req_t req, fuse_ino_t id), (req,id))
SERIALIZE(sync_cb, (fuse_req_t req, fuse_ino_t id, int data_only, struct fuse_file_info *fi), (req,id,data_only,fi))
#undef SERIALIZE

#define CONTROL_READ(name, params, args) \
    static void controlled_##name params { \
        struct volume *v = fuse_req_userdata(req); \
        struct read_request read = begin_read(req); \
        pthread_mutex_lock(&v->lock); \
        int rc = check_read(&read); \
        if (rc) fuse_reply_err(req,read_status(rc)); \
        else name args; \
        pthread_mutex_unlock(&v->lock); \
    }
CONTROL_READ(lookup, (fuse_req_t req, fuse_ino_t id, const char *name), (req,id,name,&read))
CONTROL_READ(getattr_cb, (fuse_req_t req, fuse_ino_t id, struct fuse_file_info *fi), (req,id,fi,&read))
CONTROL_READ(getxattr_cb, (fuse_req_t req, fuse_ino_t id, const char *name, size_t size), (req,id,name,size,&read))
CONTROL_READ(listxattr_cb, (fuse_req_t req, fuse_ino_t id, size_t size), (req,id,size,&read))
CONTROL_READ(read_file, (fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi), (req,id,size,off,fi,&read))
CONTROL_READ(read_dir, (fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi), (req,id,size,off,fi,&read))
CONTROL_READ(read_dir_plus, (fuse_req_t req, fuse_ino_t id, size_t size, off_t off, struct fuse_file_info *fi), (req,id,size,off,fi,&read))
#undef CONTROL_READ

static const struct fuse_lowlevel_ops ops = {
    .init=initialize, .lookup=controlled_lookup, .getattr=controlled_getattr_cb,
    .forget=serial_forget, .forget_multi=serial_forget_many,
    .open=serial_open_file, .opendir=serial_open_dir, .release=serial_release,
    .releasedir=serial_release_dir, .create=serial_create_file, .mkdir=serial_mkdir_cb,
    .unlink=serial_unlink_cb, .rmdir=serial_rmdir_cb, .getxattr=controlled_getxattr_cb,
    .listxattr=controlled_listxattr_cb, .setxattr=serial_setxattr_cb,
    .removexattr=serial_removexattr_cb, .rename=serial_rename_cb, .setattr=serial_setattr_cb,
    .write=serial_write_file, .statfs=serial_statfs_cb, .read=controlled_read_file,
    .readdir=controlled_read_dir, .readdirplus=controlled_read_dir_plus,
    .fsync=serial_sync_cb, .fsyncdir=serial_sync_cb
};

static int contains(const char *a, const char *b) {
    size_t n = strlen(a);
    return n == 1 || (!strncmp(a,b,n) && (!b[n] || b[n]=='/'));
}

int main(int argc, char **argv) {
    uint32_t version = fs_abi_version();
    int writable = 0, index = 1;
    unsigned timeout = 0;
    while (index < argc && argv[index][0] == '-') {
        if (!writable && !strcmp(argv[index],"--experimental-write")) {
            writable = 1;
            index++;
        } else if (!timeout && !strcmp(argv[index],"--request-timeout-ms") && index+1 < argc) {
            const char *value = argv[index+1];
            char *end;
            errno = 0;
            unsigned long parsed = strtoul(value,&end,10);
            if (*value < '0' || *value > '9' || *end || errno || !parsed || parsed > UINT_MAX) break;
            timeout = (unsigned)parsed;
            index += 2;
        } else break;
    }
    if (argc-index != 2 || argv[index][0] == '-' || (version >> 16) != 1 || (version & 0xffff) < 8) {
        fprintf(stderr,"rustfs [--experimental-write] [--request-timeout-ms MILLISECONDS] SOURCE MOUNTPOINT\n");
        return 2;
    }
    const char *source_arg = argv[index], *mount_arg = argv[index+1];
    char source[PATH_MAX], mountpoint[PATH_MAX];
    struct stat st;
    if (!realpath(source_arg,source) || !realpath(mount_arg,mountpoint) ||
        contains(source,mountpoint) || contains(mountpoint,source) ||
        lstat(mount_arg,&st) || !S_ISDIR(st.st_mode) || st.st_uid != geteuid()) return 2;
    int fd = open(source_arg,O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
    if (fd < 0) { perror("open"); return 1; }
    struct volume v = {.writable=writable,.lock=PTHREAD_MUTEX_INITIALIZER,.timeout_ms=timeout};
    struct inode root = {.key={FUSE_ROOT_ID,1}};
    if (init_nodes(&v,&root)) { close(fd); errno=ENOMEM; perror("inode cache"); return 1; }
    int rc = fs_open_reference_v1(fd,!writable,&v.core,&v.request);
    close(fd);
    if (rc) { free(v.nodes); errno=status(rc); perror("volume"); return 1; }
    char *options[] = {argv[0],writable ? "-orw,nodev,nosuid,noexec,noatime,default_permissions"
        : "-oro,nodev,nosuid,noexec,noatime,default_permissions",NULL};
    struct fuse_args args = FUSE_ARGS_INIT(2,options);
    struct fuse_session *session = fuse_session_new(&args,&ops,sizeof ops,&v);
    v.session = session;
    int result = 1;
    struct fuse_loop_config *loop = fuse_loop_cfg_create();
    if (loop) fuse_loop_cfg_set_max_threads(loop,16);
    if (session && loop && !fuse_set_signal_handlers(session)) {
        if (!fuse_session_mount(session,mountpoint)) {
            int loop_error = fuse_session_loop_mt(session,loop);
            result = loop_error < 0;
            if (loop_error < 0) fprintf(stderr,"FUSE session loop: %s\n",strerror(-loop_error));
            fuse_session_unmount(session);
        }
        fuse_remove_signal_handlers(session);
    }
    if (loop) fuse_loop_cfg_destroy(loop);
    if (session) fuse_session_destroy(session);
    fuse_opt_free_args(&args);
    // FUSE can omit FORGET on unmount.
    for (size_t i=0;i<v.buckets;i++) {
        for (struct inode *p=v.nodes[i], *q; p; p=q) {
            q=p->next;
            if (p->refs && fs_forget_v1(v.core,next(&v),p->key,p->refs)) result=1;
            if (p != &root) free(p);
        }
    }
    free(v.nodes);
    pthread_mutex_destroy(&v.lock);
    uint64_t seq;
    rc = fs_drain_open_files_v1(v.core,next(&v));
    if (!rc) rc = fs_barrier_v1(v.core,next(&v),&seq);
    if (!rc) rc = fs_close_v1(&v.core);
    if (rc) {
        fprintf(stderr,"Closing volume: %s\n",strerror(status(rc)));
        fs_abandon_v1(&v.core);
        result=1;
    }
    return result;
}
