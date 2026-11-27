#include "bench_common.h"

static void sort(int64_t *a, int64_t lo, int64_t hi) {
    if (lo >= hi) return;
    int64_t i = lo, j = hi;
    int64_t pivot = a[lo + (hi - lo) / 2];
    while (i <= j) {
        while (a[i] < pivot) i++;
        while (a[j] > pivot) j--;
        if (i <= j) {
            int64_t tmp = a[i];
            a[i] = a[j];
            a[j] = tmp;
            i++;
            j--;
        }
    }
    sort(a, lo, j);
    sort(a, i, hi);
}

__attribute__((noinline))
static int64_t bench(int64_t n) {
    int64_t a[n], state = 123456789, h = 0;
    for (int64_t i = 0; i < n; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        a[i] = state;
    }
    sort(a, 0, n - 1);
    int64_t prev = 0;
    for (int64_t i = 0; i < n; i++) {
        if (prev > a[i]) return -1;
        h = (h * 31 + a[i]) & 0x7fffffff;
        prev = a[i];
    }
    return h;
}

int main(void) {
    volatile int64_t n = 10000;
    RUN_BENCH("05_quicksort", 5, 21, n, bench(n));
    return 0;
}
