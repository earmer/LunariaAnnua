#include "bench_common.h"

typedef struct DrawItem {
    int64_t a;
    int64_t b;
    int64_t c;
    int64_t d;
} DrawItem;

static uint8_t g_arena_buf[65536];

__attribute__((noinline))
static int64_t bench_arena_bump(int64_t count) {
    /* Downward bump allocation matching FrameArena (64 KiB buffer, 8-byte aligned). */
    uintptr_t base = (uintptr_t)g_arena_buf;
    uintptr_t ptr = base + sizeof(g_arena_buf);
    int64_t acc = 0;
    for (int64_t i = 0; i < count; i++) {
        ptr = (ptr - sizeof(DrawItem)) & ~(uintptr_t)7;
        if (ptr < base) {
            return -1;
        }
        DrawItem *item = (DrawItem *)ptr;
        item->a = i;
        item->b = i + 1;
        item->c = i + 2;
        item->d = i + 3;
        acc += item->a + item->d;
    }
    return acc;
}

__attribute__((noinline))
static int64_t bench_malloc_free(int64_t count) {
    int64_t acc = 0;
    for (int64_t i = 0; i < count; i++) {
        DrawItem * volatile p = (DrawItem *)malloc(sizeof(DrawItem));
        if (!p) return -1;
        p->a = i;
        p->b = i + 1;
        p->c = i + 2;
        p->d = i + 3;
        acc += p->a + p->d;
        free(p);
    }
    return acc;
}

int main(void) {
    volatile int64_t bump_count = 2000LL;   /* 2000 * 32B = 64000B <= 65536B */
    volatile int64_t malloc_count = 200000LL;
    RUN_BENCH("04a_c_arena_bump_2k", 10, 31, 2000LL, bench_arena_bump(bump_count));
    RUN_BENCH("04b_c_malloc_free_200k", 3, 15, 200000LL, bench_malloc_free(malloc_count));
    return 0;
}
