#include "bench_common.h"

__attribute__((noinline))
static int64_t fib(int64_t n) {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

int main(void) {
    volatile int64_t n = 28;
    /* fib(28) makes 1,028,457 recursive calls (2*fib(29)-1 = 1028457). */
    RUN_BENCH("02_fib", 3, 15, 1028457LL, fib(n));
    return 0;
}
