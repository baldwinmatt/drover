#ifndef __APPLE__
#define _GNU_SOURCE
#endif
// Filesystem fault boundaries for e2e regressions. Interposition keeps fault
// injection out of production code. macOS sync_all uses F_FULLFSYNC.
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#ifdef __APPLE__
#include <sys/cdefs.h>
#else
#include <dlfcn.h>
#endif
static void wait_path_gate(const char *path, const char *entered_suffix, const char *release_suffix);

static int faulty_rename(const char *from, const char *to) {
    const char *hold = getenv("TEST_HOLD_RENAME");
    if (hold && strcmp(hold, to) == 0) wait_path_gate(hold, ".entered", ".release");
    const char *purge = getenv("TEST_FAIL_LEDGER_PURGE");
    if (purge && access(purge, F_OK) == 0 && strstr(to, "ledger.jsonl") && strstr(from, ".tmp")) {
        FILE *attempts = fopen(purge, "a");
        if (attempts) {
            fputs("purge attempt\n", attempts);
            fclose(attempts);
        }
        errno = EIO;
        return -1;
    }
    // TEST_FAIL_TAB_LABEL_SAVE: fail the one state write that records a launch
    // tab label (`"tab_label": "..."`), then disarm. A resume's save cannot be
    // told from the launch label already in the state, so TEST_FAIL_TAB_LABEL_NEEDLE
    // names the exact text of the one write to fail instead (for example
    // ` resume req-1"`, the end of the new `resume_tab_label` value).
    const char *label_fault = getenv("TEST_FAIL_TAB_LABEL_SAVE");
    const char *label_needle = getenv("TEST_FAIL_TAB_LABEL_NEEDLE");
    if (!label_needle) label_needle = "\"tab_label\": \"";
    if (label_fault && access(label_fault, F_OK) == 0 && strstr(from, "state.json.tmp")) {
        FILE *f = fopen(from, "r");
        if (f) {
            char line[4096];
            int matched = 0;
            while (fgets(line, sizeof(line), f)) {
                if (strstr(line, label_needle)) matched = 1;
            }
            fclose(f);
            if (matched) { unlink(label_fault); errno = EIO; return -1; }
        }
    }
    const char *armed = getenv("TEST_FAIL_STARTING_SAVE");
    const char *stage = "\"source_stage\": \"starting\"";
    const char *claimed = getenv("TEST_FAIL_CLAIMED_SAVE");
    if (claimed) {
        armed = claimed;
        stage = "\"source_stage\": \"claimed\"";
    }
    if (armed && access(armed, F_OK) == 0 && strstr(from, "state.json.tmp")) {
        FILE *f = fopen(from, "r");
        if (f) {
            char line[4096];
            int matched = 0;
            while (fgets(line, sizeof(line), f)) {
                if (strstr(line, stage)) matched = 1;
            }
            fclose(f);
            if (matched) { unlink(armed); errno = EIO; return -1; }
        }
    }
#ifdef __APPLE__
    return rename(from, to);
#else
    int (*real_rename)(const char *, const char *) = dlsym(RTLD_NEXT, "rename");
    return real_rename(from, to);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_rename __attribute__((section("__DATA,__interpose"))) = { (const void *)faulty_rename, (const void *)rename };
#else
int rename(const char *from, const char *to) { return faulty_rename(from, to); }
#endif

#include <fcntl.h>
#include <sys/stat.h>
#include <sys/file.h>
static int observed_flock(int fd, int operation) {
    if (getenv("TEST_FAIL_FLOCK")) {
        errno = EOPNOTSUPP;
        return -1;
    }
#ifdef __APPLE__
    return flock(fd, operation);
#else
    int (*real_flock)(int, int) = dlsym(RTLD_NEXT, "flock");
    return real_flock(fd, operation);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_flock __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_flock, (const void *)flock };
#else
int flock(int fd, int operation) { return observed_flock(fd, operation); }
#endif
static int directory_sync(int fd) {
    const char *file_path = getenv("TEST_FAIL_FILE_SYNC_PATH");
    struct stat target, current;
    if (file_path && stat(file_path, &target) == 0 && fstat(fd, &current) == 0
        && target.st_dev == current.st_dev && target.st_ino == current.st_ino) {
        if (getenv("TEST_HOLD_FILE_SYNC_FAILURE")) wait_path_gate(file_path, ".entered", ".release");
        errno = EIO; return -1;
    }
    struct stat status;
    if (fstat(fd, &status) != 0 || !S_ISDIR(status.st_mode)) return 0;
    const char *log = getenv("TEST_DIR_SYNC_LOG");
    if (log) {
        int out = open(log, O_WRONLY | O_CREAT | O_APPEND, 0600);
        if (out >= 0) { write(out, "directory sync\n", 15); close(out); }
    }
    const char *armed = getenv("TEST_FAIL_DIR_SYNC");
    if (armed && access(armed, F_OK) == 0) { errno = EIO; return -1; }
    return 0;
}
static int observed_fsync(int fd) {
    if (directory_sync(fd) != 0) return -1;
#ifdef __APPLE__
    return fsync(fd);
#else
    int (*real_fsync)(int) = dlsym(RTLD_NEXT, "fsync");
    return real_fsync(fd);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_fsync __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_fsync, (const void *)fsync };
#else
int fsync(int fd) { return observed_fsync(fd); }
#endif
#ifdef __APPLE__
#include <stdarg.h>
static int observed_fcntl(int fd, int command, ...) {
    if (command == F_FULLFSYNC) {
        if (directory_sync(fd) != 0) return -1;
        return fcntl(fd, command);
    }
    if (command == F_GETFD || command == F_GETFL || command == F_GETOWN) return fcntl(fd, command);
    va_list args;
    va_start(args, command);
    void *arg = va_arg(args, void *);
    va_end(args);
    return fcntl(fd, command, arg);
}
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_fcntl __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_fcntl, (const void *)fcntl };
#endif

static void wait_path_gate(const char *path, const char *entered_suffix, const char *release_suffix) {
    char entered[4096], release[4096];
    snprintf(entered, sizeof(entered), "%s%s", path, entered_suffix);
    snprintf(release, sizeof(release), "%s%s", path, release_suffix);
    int fd = open(entered, O_WRONLY | O_CREAT, 0600);
    if (fd >= 0) close(fd);
    for (int i = 0; i < 200 && access(release, F_OK) != 0; i++) usleep(10000);
}

// A bounded filesystem stall models an unavailable network mount without
// requiring one in CI. Other paths and all state writes remain usable.
static void stall_path(const char *path) {
    const char *target = getenv("TEST_FS_STALL_PATH");
    if (!target || strcmp(target, path) != 0) return;
    wait_path_gate(target, ".entered", ".release");
}
static int stalled_lstat(const char *path, struct stat *status) {
    stall_path(path);
#ifdef __APPLE__
    return lstat(path, status);
#else
    int (*real_lstat)(const char *, struct stat *) = dlsym(RTLD_NEXT, "lstat");
    return real_lstat(path, status);
#endif
}
static int stalled_stat(const char *path, struct stat *status) {
    stall_path(path);
#ifdef __APPLE__
    return stat(path, status);
#else
    int (*real_stat)(const char *, struct stat *) = dlsym(RTLD_NEXT, "stat");
    return real_stat(path, status);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_lstat __attribute__((section("__DATA,__interpose"))) = { (const void *)stalled_lstat, (const void *)lstat };
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_stat __attribute__((section("__DATA,__interpose"))) = { (const void *)stalled_stat, (const void *)stat };
#else
int lstat(const char *path, struct stat *status) { return stalled_lstat(path, status); }
int stat(const char *path, struct stat *status) { return stalled_stat(path, status); }
#endif

#ifndef __APPLE__
// Recent Linux Rust uses statx rather than stat/lstat for metadata probes.
int statx(int dirfd, const char *path, int flags, unsigned int mask, struct statx *status) {
    stall_path(path);
    int (*real_statx)(int, const char *, int, unsigned int, struct statx *) = dlsym(RTLD_NEXT, "statx");
    return real_statx(dirfd, path, flags, mask, status);
}
#endif

// Gate the second, content-classification realpath of an artifact alias. The
// identity walk has already expanded the alias and canonicalized its old target.
static char *raced_artifact_realpath(const char *path, char *resolved) {
    const char *map = getenv("TEST_HOLD_MAP_READ");
    if (map && strcmp(map, path) == 0) {
        char armed[4096], entered[4096];
        snprintf(armed, sizeof(armed), "%s.armed", map);
        snprintf(entered, sizeof(entered), "%s.entered", map);
        if (access(armed, F_OK) == 0) {
            int log = open(entered, O_WRONLY | O_CREAT | O_APPEND, 0600);
            if (log >= 0) { write(log, "read\n", 5); close(log); }
            for (int i = 0; i < 2500 && access(armed, F_OK) == 0; i++) usleep(10000);
        }
    }
    const char *alias = getenv("TEST_ARTIFACT_CLASSIFY_ALIAS");
    if (alias && strcmp(alias, path) == 0) {
        wait_path_gate(alias, ".classify-entered", ".classify-release");
    }
#ifdef __APPLE__
    return realpath(path, resolved);
#else
    char *(*real_realpath)(const char *, char *) = dlsym(RTLD_NEXT, "realpath");
    return real_realpath(path, resolved);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_realpath __attribute__((section("__DATA,__interpose"))) = { (const void *)raced_artifact_realpath, (const void *)realpath };
#else
char *realpath(const char *path, char *resolved) { return raced_artifact_realpath(path, resolved); }
#endif

#include <sys/socket.h>
#include <sys/un.h>
#include <netinet/in.h>
static int observed_bind(int fd, const struct sockaddr *address, socklen_t length) {
    if (getenv("TEST_REQUIRE_EPHEMERAL_LISTEN") && address->sa_family == AF_INET
        && ((const struct sockaddr_in *)address)->sin_port != 0) {
        errno = EADDRINUSE;
        return -1;
    }
#ifdef __APPLE__
    int result = bind(fd, address, length);
#else
    int (*real_bind)(int,const struct sockaddr *,socklen_t) = dlsym(RTLD_NEXT,"bind");
    int result = real_bind(fd,address,length);
#endif
    const char *log = getenv("TEST_SOCKET_BIND_MODE_LOG");
    if (result == 0 && log && address->sa_family == AF_UNIX) {
        const struct sockaddr_un *unix_address = (const struct sockaddr_un *)address;
        char parent[sizeof(unix_address->sun_path)];
        snprintf(parent,sizeof(parent),"%s",unix_address->sun_path);
        char *slash = strrchr(parent,'/');
        if (slash) *slash = 0;
        struct stat socket_stat, parent_stat;
        if (stat(unix_address->sun_path,&socket_stat)==0 && stat(parent,&parent_stat)==0) {
            FILE *out = fopen(log,"a");
            if (out) {fprintf(out,"%o %o\n",socket_stat.st_mode & 0777,parent_stat.st_mode & 0777);fclose(out);}
        }
    }
    return result;
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_bind __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_bind, (const void *)bind };
#else
int bind(int fd,const struct sockaddr *address,socklen_t length) {return observed_bind(fd,address,length);}
#endif

// TEST_FAIL_LINK: model a filesystem that creates socket inodes but rejects
// hard links (std::fs::hard_link uses link or linkat depending on the OS).
static int observed_link(const char *from, const char *to) {
    if (getenv("TEST_FAIL_LINK")) {
        errno = EPERM;
        return -1;
    }
#ifdef __APPLE__
    return link(from, to);
#else
    int (*real_link)(const char *, const char *) = dlsym(RTLD_NEXT, "link");
    return real_link(from, to);
#endif
}
static int observed_linkat(int from_dir, const char *from, int to_dir, const char *to, int flags) {
    if (getenv("TEST_FAIL_LINK")) {
        errno = EPERM;
        return -1;
    }
#ifdef __APPLE__
    return linkat(from_dir, from, to_dir, to, flags);
#else
    int (*real_linkat)(int, const char *, int, const char *, int) = dlsym(RTLD_NEXT, "linkat");
    return real_linkat(from_dir, from, to_dir, to, flags);
#endif
}
#ifdef __APPLE__
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_link __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_link, (const void *)link };
__attribute__((used)) static struct { const void *replacement; const void *original; }
interpose_linkat __attribute__((section("__DATA,__interpose"))) = { (const void *)observed_linkat, (const void *)linkat };
#else
int link(const char *from, const char *to) { return observed_link(from, to); }
int linkat(int from_dir, const char *from, int to_dir, const char *to, int flags) { return observed_linkat(from_dir, from, to_dir, to, flags); }
#endif
