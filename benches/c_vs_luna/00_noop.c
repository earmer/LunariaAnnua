#include "bench_common.h"

__attribute__((noinline))
static int64_t noop_fn(void) {
    return 0;
}

int main(void) {
    RUN_BENCH("00_noop", 5, 21, 1, noop_fn());
    return 0;
}
