// Only the disposable server receives this library. TLS and retention use the
// fixture's wall time. Timers and every latency measurement keep real elapsed time.
#define _GNU_SOURCE
#include <stdlib.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

static long offset, fixed;

__attribute__((constructor)) static void fixture_clock(void) {
    const char *value = getenv("VOLUME_CLOCK_OFFSET");
    if (value) offset = strtol(value, NULL, 10);
    value = getenv("VOLUME_CLOCK_FIXED");
    if (value) fixed = strtol(value, NULL, 10);
}

int clock_gettime(clockid_t clock, struct timespec *ts) {
    int result = syscall(SYS_clock_gettime, clock, ts);
    if (!result && (clock == CLOCK_REALTIME || clock == CLOCK_REALTIME_COARSE)) {
        if (fixed) { ts->tv_sec = fixed; ts->tv_nsec = 0; }
        else ts->tv_sec += offset;
    }
    return result;
}

int gettimeofday(struct timeval *tv, void *tz) {
    int result = syscall(SYS_gettimeofday, tv, tz);
    if (!result) {
        if (fixed) { tv->tv_sec = fixed; tv->tv_usec = 0; }
        else tv->tv_sec += offset;
    }
    return result;
}

time_t time(time_t *out) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts)) return -1;
    if (out) *out = ts.tv_sec;
    return ts.tv_sec;
}
