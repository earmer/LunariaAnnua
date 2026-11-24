#ifndef BENCH_COMMON_H
#define BENCH_COMMON_H

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static inline uint64_t bench_now_ns(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static int cmp_u64(const void *a, const void *b) {
    uint64_t va = *(const uint64_t *)a;
    uint64_t vb = *(const uint64_t *)b;
    if (va < vb) return -1;
    if (va > vb) return 1;
    return 0;
}

/* Prevent compiler from optimizing away computed result across iterations. */
static volatile int64_t g_bench_sink = 0;

#define RUN_BENCH(NAME, WARMUP, RUNS, OPS_PER_RUN, EXPR)                      \
    do {                                                                      \
        int64_t last_res = 0;                                                 \
        for (int w = 0; w < (WARMUP); w++) {                                  \
            last_res = (EXPR);                                                \
            g_bench_sink = last_res;                                          \
        }                                                                     \
        uint64_t samples[(RUNS)];                                             \
        for (int r = 0; r < (RUNS); r++) {                                    \
            uint64_t t0 = bench_now_ns();                                     \
            last_res = (EXPR);                                                \
            uint64_t t1 = bench_now_ns();                                     \
            g_bench_sink = last_res;                                          \
            samples[r] = t1 - t0;                                             \
        }                                                                     \
        qsort(samples, (RUNS), sizeof(uint64_t), cmp_u64);                    \
        uint64_t min_ns = samples[0];                                         \
        uint64_t med_ns = samples[(RUNS) / 2];                                \
        printf("{\"name\":\"%s\",\"result\":%lld,\"ops\":%lld,"               \
               "\"min_ns\":%llu,\"median_ns\":%llu}\n",                       \
               (NAME), (long long)last_res, (long long)(OPS_PER_RUN),         \
               (unsigned long long)min_ns, (unsigned long long)med_ns);       \
    } while (0)

#endif
