// Filesystem fault boundary for the source-launch e2e regression. Fail exactly
// the rename containing a Starting intent, without adding production failpoints.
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
static int faulty_rename(const char *from, const char *to) {
    const char *purge = getenv("TEST_FAIL_LEDGER_PURGE");
    if (purge && access(purge, F_OK) == 0 && strstr(to, "ledger.jsonl") && strstr(from, ".tmp")) { errno = EIO; return -1; }
    const char *armed = getenv("TEST_FAIL_STARTING_SAVE");
    if (armed && access(armed, F_OK) == 0 && strstr(from, "state.json.tmp")) {
        FILE *f = fopen(from, "r");
        if (f) {
            char line[4096];
            int starting = 0;
            while (fgets(line, sizeof(line), f)) {
                if (strstr(line, "\"source_stage\": \"starting\"")) starting = 1;
            }
            fclose(f);
            if (starting) { unlink(armed); errno = EIO; return -1; }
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
static int observed_fsync(int fd) {
    const char *log = getenv("TEST_DIR_SYNC_LOG");
    struct stat stat;
    if (log && fstat(fd, &stat) == 0 && S_ISDIR(stat.st_mode)) {
        int out = open(log, O_WRONLY | O_CREAT | O_APPEND, 0600);
        if (out >= 0) { write(out, "directory sync\n", 15); close(out); }
    }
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
        const char *log = getenv("TEST_DIR_SYNC_LOG");
        struct stat stat;
        if (log && fstat(fd, &stat) == 0 && S_ISDIR(stat.st_mode)) {
            int out = open(log, O_WRONLY | O_CREAT | O_APPEND, 0600);
            if (out >= 0) { write(out, "directory sync\n", 15); close(out); }
        }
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
