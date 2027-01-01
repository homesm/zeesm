/* Small Linux measurement parent: a Python fork would inflate child peak RSS.
 * Build: cc -O2 -Wall -Wextra -Werror tools/measure_child.c -o work/measure-child
 * Usage: measure-child NEW_STATS_FILE COMMAND [ARG ...]
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 3) return 2;
    int fd = open(argv[1], O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (fd < 0) { perror("measurement output"); return 2; }
    struct timespec start, end;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return 2;
    pid_t parent = getpid(), child = fork();
    if (child < 0) { perror("fork"); return 2; }
    if (child == 0) {
        if (prctl(PR_SET_PDEATHSIG, SIGKILL) || getppid() != parent) _exit(125);
        execvp(argv[2], argv + 2);
        perror("measurement exec");
        _exit(127);
    }
    struct rusage usage;
    int status;
    while (wait4(child, &status, 0, &usage) < 0) {
        if (errno != EINTR) { perror("wait4"); return 2; }
    }
    if (clock_gettime(CLOCK_MONOTONIC, &end)) return 2;
    double wall = (end.tv_sec - start.tv_sec) + (end.tv_nsec - start.tv_nsec) / 1e9;
    double cpu = usage.ru_utime.tv_sec + usage.ru_stime.tv_sec
        + (usage.ru_utime.tv_usec + usage.ru_stime.tv_usec) / 1e6;
    FILE *output = fdopen(fd, "w");
    if (!output) return 2;
    int result = fprintf(output, "{\"wall_seconds\":%.9f,\"cpu_seconds\":%.9f,"
        "\"cpu_percent_one_core\":%.9f,\"peak_rss_bytes\":%ld,"
        "\"voluntary_context_switches\":%ld,\"involuntary_context_switches\":%ld}\n",
        wall, cpu, wall > 0 ? 100 * cpu / wall : 0,
        usage.ru_maxrss * 1024L, usage.ru_nvcsw, usage.ru_nivcsw);
    if (fclose(output) || result < 0) return 2;
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
