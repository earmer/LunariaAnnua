#include "bench_common.h"

typedef struct Vec2 {
    int64_t x;
    int64_t y;
} Vec2;

static inline int64_t vec2_dot(Vec2 v, Vec2 other) {
    return v.x * other.x + v.y * other.y;
}

static inline Vec2 vec2_step(Vec2 v, int64_t k) {
    return (Vec2){ .x = v.y + k, .y = v.x - k };
}

__attribute__((noinline))
static int64_t bench_struct_loop(int64_t limit) {
    Vec2 a = { .x = 3, .y = 4 };
    Vec2 b = { .x = 5, .y = 7 };
    int64_t acc = 0;
    for (int64_t i = 0; i < limit; i++) {
        acc += vec2_dot(a, b);
        if (acc > 1000000000LL) {
            acc -= 1000000000LL;
        }
        a = vec2_step(a, 1);
        b = vec2_step(b, 2);
    }
    return acc;
}

int main(void) {
    volatile int64_t limit = 200000LL;
    RUN_BENCH("03_struct_loop", 5, 21, 200000LL, bench_struct_loop(limit));
    return 0;
}
