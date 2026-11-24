#include "bench_common.h"

__attribute__((noinline))
static int64_t bench_loop(int64_t limit) {
    int64_t acc = 1;
    for (int64_t i = 1; i <= limit; i++) {
        int64_t half = acc / 2;
        if ((acc - half * 2) == 0) {
            acc = half + i;
        } else {
            acc = acc * 3 + 1;
        }
        if (acc > 1000000000LL) {
            acc = acc - 1000000000LL;
        }
    }
    return acc;
}

int main(void) {
    volatile int64_t limit = 1000000LL;
    RUN_BENCH("01_int_loop", 5, 21, 1000000LL, bench_loop(limit));
    return 0;
}
