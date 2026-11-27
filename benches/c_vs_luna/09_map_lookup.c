#include "bench_common.h"
#include <stdlib.h>

typedef struct MapSlot {
    int64_t key;
    int64_t val;
    uint8_t used;
} MapSlot;

static inline uint64_t hash_u64(uint64_t k) {
    return (k * 0x517cc1b727220a95ULL) ^ (k >> 32);
}

__attribute__((noinline))
static int64_t bench(int64_t ops) {
    const uint64_t cap = 4096;
    const uint64_t mask = cap - 1;
    MapSlot *slots = (MapSlot *)calloc(cap, sizeof(MapSlot));

    for (int64_t i = 0; i < 2048; i++) {
        int64_t k = i * 7 + 3;
        int64_t v = i * 13 + 5;
        uint64_t idx = hash_u64((uint64_t)k) & mask;
        while (slots[idx].used && slots[idx].key != k) {
            idx = (idx + 1) & mask;
        }
        slots[idx].key = k;
        slots[idx].val = v;
        slots[idx].used = 1;
    }

    int64_t state = 123456789;
    int64_t h = 0;
    for (int64_t i = 0; i < ops; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t k = ((state >> 16) & 2047) * 7 + 3;
        uint64_t idx = hash_u64((uint64_t)k) & mask;
        while (slots[idx].used && slots[idx].key != k) {
            idx = (idx + 1) & mask;
        }
        int64_t v = slots[idx].val;
        h = (h * 31 + v) & 0x7fffffff;
        slots[idx].val = v + 1;
    }
    free(slots);
    return h;
}

int main(void) {
    volatile int64_t ops = 50000;
    RUN_BENCH("09_map_lookup", 5, 21, ops, bench(ops));
    return 0;
}
