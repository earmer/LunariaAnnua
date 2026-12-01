#include "bench_common.h"
#include <stdlib.h>

__attribute__((noinline))
static int64_t bench(int64_t n) {
    int64_t nn = n * n;
    int64_t *a = (int64_t *)malloc((size_t)nn * sizeof(int64_t));
    int64_t *b = (int64_t *)malloc((size_t)nn * sizeof(int64_t));
    int64_t *c = (int64_t *)malloc((size_t)nn * sizeof(int64_t));

    int64_t state = 123456789;
    for (int64_t i = 0; i < nn; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        a[i] = (state >> 16) & 63;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        b[i] = (state >> 16) & 63;
        c[i] = 0;
    }

    for (int64_t i = 0; i < n; i++) {
        int64_t row = i * n;
        for (int64_t j = 0; j < n; j++) {
            int64_t acc = 0;
            for (int64_t k = 0; k < n; k++) {
                acc = acc + a[row + k] * b[k * n + j];
            }
            c[row + j] = acc;
        }
    }

    int64_t h = 0;
    for (int64_t i = 0; i < nn; i++) {
        h = (h * 31 + c[i]) & 0x7fffffff;
    }
    free(a);
    free(b);
    free(c);
    return h;
}

int main(void) {
    volatile int64_t n = 64;
    RUN_BENCH("10_matrix_mul", 5, 21, n * n * n, bench(n));
    return 0;
}
