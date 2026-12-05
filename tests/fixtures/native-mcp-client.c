/* Synthetic native MCP client for process-proof boundary tests. It runs under
 * an owned PTY, advertises fixture clientInfo and keeps real Drover MCP children
 * alive. It never invokes an upstream model or reads credentials. */
#define _POSIX_C_SOURCE 200809L
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t stop_flag, replace_flag, late_flag, exec_flag;
static pid_t children[64], replacement;
static int inputs[64], initialized[64], child_count;
static char **original_argv;
static void signal_handler(int signal) {
    if (signal == SIGUSR1) replace_flag = 1;
    else if (signal == SIGUSR2) late_flag = 1;
    else if (signal == SIGALRM) exec_flag = 1;
    else stop_flag = 1;
}
static void pause_short(void) {
    struct timespec delay = {0, 50000000};
    nanosleep(&delay, NULL);
}
static void initialize(int index) {
    const char *version = getenv("D19_CLIENT_VERSION");
    if (!version) version = "0.173.0";
    dprintf(inputs[index], "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"codex-mcp-client\",\"version\":\"%s\"}}}\n", version);
    initialized[index] = 1;
}
static void start_bridge(const char *executable, const char *socket, const char *run) {
    int channel[2];
    if (child_count >= 64 || pipe(channel)) exit(2);
    pid_t child = fork();
    if (child < 0) exit(2);
    if (!child) {
        dup2(channel[0], STDIN_FILENO);
        int null = open("/dev/null", O_RDWR);
        dup2(null, STDOUT_FILENO); dup2(null, STDERR_FILENO);
        close(channel[0]); close(channel[1]); close(null);
        for (int i = 0; i < child_count; i++) close(inputs[i]);
        execl(executable, executable, "mcp", "--socket", socket, "--run", run, (char *)NULL);
        _exit(127);
    }
    close(channel[0]);
    fcntl(channel[1], F_SETFD, FD_CLOEXEC);
    children[child_count] = child; inputs[child_count] = channel[1];
    if (strcmp(run, "delayed")) initialize(child_count);
    child_count++;
}
static void start_replacement(void) {
    replace_flag = 0;
    if (replacement) return;
    replacement = fork();
    if (replacement < 0) exit(2);
    if (!replacement) {
        setpgid(0, 0);
        tcsetpgrp(STDIN_FILENO, getpgrp());
        setenv("D19_CLIENT_VERSION", "9.9.9", 1);
        setenv("D19_REPLACEMENT", "1", 1);
        for (int i = 0; i < child_count; i++) close(inputs[i]);
        execv(original_argv[0], original_argv);
        _exit(127);
    }
    setpgid(replacement, replacement);
    tcsetpgrp(STDIN_FILENO, replacement);
    const char *directory = getenv("D19_CONTROL_DIR");
    if (directory) {
        char path[4096]; snprintf(path, sizeof(path), "%s/replacement.pid", directory);
        FILE *file = fopen(path, "w");
        if (file) { fprintf(file, "%d", replacement); fclose(file); }
    }
}
int main(int argc, char **argv) {
    if (argc < 4) return 2;
    original_argv = argv;
    signal(SIGTERM, signal_handler); signal(SIGINT, signal_handler);
    signal(SIGUSR1, signal_handler); signal(SIGUSR2, signal_handler);
    signal(SIGALRM, signal_handler);
    signal(SIGPIPE, SIG_IGN); signal(SIGTTOU, SIG_IGN);
    for (int i = 3; i < argc; i++) start_bridge(argv[1], argv[2], argv[i]);
    while (!stop_flag) {
        if (replace_flag && !getenv("D19_REPLACEMENT")) start_replacement();
        if (exec_flag) {
            // Keep old bridge pipes alive across exec to exercise stale evidence
            // with unchanged PID/start/path but a newly mapped executable image.
            for (int i = 0; i < child_count; i++) fcntl(inputs[i], F_SETFD, 0);
            setenv("D19_CLIENT_VERSION", "9.9.9", 1);
            execv(original_argv[0], original_argv);
            return 3;
        }
        if (late_flag) {
            late_flag = 0;
            for (int i = 0; i < child_count; i++) if (!initialized[i]) initialize(i);
        }
        pause_short();
    }
    if (replacement > 0) kill(-replacement, SIGTERM);
    for (int i = 0; i < child_count; i++) { close(inputs[i]); kill(children[i], SIGTERM); }
    for (int i = 0; i < child_count; i++) waitpid(children[i], NULL, 0);
    if (replacement > 0) waitpid(replacement, NULL, 0);
    return 0;
}
