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
