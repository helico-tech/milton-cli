// Runner-only network boundary for the trusted, fixed probe, not general isolation.
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <unistd.h>

#ifdef __linux__
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#ifdef __aarch64__
#define ARCH AUDIT_ARCH_AARCH64
#else
#define ARCH AUDIT_ARCH_X86_64
#endif

static void offline(void) {
    struct sock_filter rules[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ARCH, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K, 0x40000000, 4, 0), // x32
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_socket, 3, 0),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_io_uring_setup, 2, 0),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_pidfd_getfd, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
    };
    struct sock_fprog filter = {sizeof rules / sizeof rules[0], rules};
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &filter) ||
        socket(AF_INET, SOCK_STREAM, 0) != -1 || errno != EPERM)
        exit(125);
#ifndef MILTON_CLI
    if (setenv("LD_DEBUG", "libs", 1)) exit(125);
#endif
}
#else
#include <netinet/in.h>

static void offline(void) {
    // sandbox-exec must deny even a loopback bind. Send no packets.
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    if ((fd >= 0 && bind(fd, (struct sockaddr *)&addr, sizeof addr) != -1) ||
        errno != EPERM)
        exit(125);
    if (fd >= 0) close(fd);
}
#endif

int main(int argc, char **argv) {
    const char *actions = getenv("GITHUB_ACTIONS");
    if (argc < 2 || !actions) return 125;
#ifdef MILTON_CLI
    if (strcmp(actions, "true")) return 125;
#endif
    struct rlimit cap = {1048576, 1048576};
#if !defined(__linux__) && !defined(MILTON_CLI)
    if (setenv("DYLD_PRINT_LIBRARIES", "1", 1)) return 125;
#endif
    if (setrlimit(RLIMIT_FSIZE, &cap)) return 125;
    unsetenv("GITHUB_ACTIONS");
    offline();
#ifdef MILTON_CLI
    // Separate build: no program argument, tracing or environment forwarded.
    argv[0] = MILTON_CLI;
    char *empty[] = {NULL};
    execve(MILTON_CLI, argv, empty);
#else
    execv(argv[1], argv + 1);
#endif
    return 126;
}
