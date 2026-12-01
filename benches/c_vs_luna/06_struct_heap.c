#include "bench_common.h"

typedef struct { int64_t priority, id; } Entry;

static void push(Entry *a, int64_t i, Entry item) {
    while (i > 0) {
        int64_t parent = (i - 1) / 2;
        if (a[parent].priority <= item.priority) break;
        a[i] = a[parent];
        i = parent;
    }
    a[i] = item;
}

static Entry pop(Entry *a, int64_t size) {
    Entry result = a[0], item = a[size - 1];
    size--;
    int64_t i = 0, child = 1;
    while (child < size) {
        if (child + 1 < size) {
            if (a[child + 1].priority < a[child].priority) child++;
        }
        if (item.priority <= a[child].priority) break;
        a[i] = a[child];
        i = child;
        child = 2 * i + 1;
    }
    a[i] = item;
    return result;
}

__attribute__((noinline))
static int64_t bench(int64_t n) {
    Entry a[n];
    int64_t state = 123456789, h = 0, prev = 0;
    for (int64_t i = 0; i < n; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        a[i] = (Entry){0, 0};
        push(a, i, (Entry){state & 0xfffff, i});
    }
    for (int64_t i = 0; i < n; i++) {
        Entry item = pop(a, n);
        h = (h * 31 + item.priority * 17 + item.id) & 0x7fffffff;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        push(a, n - 1, (Entry){state & 0xfffff, n + i});
    }
    for (int64_t size = n; size > 0; size--) {
        Entry item = pop(a, size);
        if (prev > item.priority) return -1;
        h = (h * 31 + item.priority * 17 + item.id) & 0x7fffffff;
        prev = item.priority;
    }
    return h;
}

int main(void) {
    volatile int64_t n = 4000;
    RUN_BENCH("06_struct_heap", 5, 21, n, bench(n));
    return 0;
}
