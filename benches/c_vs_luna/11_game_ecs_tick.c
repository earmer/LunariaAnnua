#include "bench_common.h"
#include <stdlib.h>

typedef struct Entity {
    int64_t x, y, vx, vy, hp, alive;
} Entity;

__attribute__((noinline))
static int64_t bench(int64_t ticks) {
    const int64_t n = 2048;
    Entity *ents = (Entity *)malloc((size_t)n * sizeof(Entity));
    int64_t state = 123456789;
    for (int64_t i = 0; i < n; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t x = (state >> 16) & 1023;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t y = (state >> 16) & 1023;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t vx = ((state >> 16) & 15) - 7;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t vy = ((state >> 16) & 15) - 7;
        ents[i].x = x;
        ents[i].y = y;
        ents[i].vx = vx;
        ents[i].vy = vy;
        ents[i].hp = 100 + (i & 63);
        ents[i].alive = 1;
    }

    int64_t bounces = 0;
    for (int64_t t = 0; t < ticks; t++) {
        for (int64_t i = 0; i < n; i++) {
            Entity e = ents[i];
            if (e.alive == 0) {
                continue;
            }
            e.x = e.x + e.vx;
            e.y = e.y + e.vy;
            if (e.x < 0) {
                e.x = -e.x;
                e.vx = -e.vx;
                e.hp = e.hp - 5;
                bounces = bounces + 1;
            } else if (e.x > 1023) {
                e.x = 2046 - e.x;
                e.vx = -e.vx;
                e.hp = e.hp - 5;
                bounces = bounces + 1;
            }
            if (e.y < 0) {
                e.y = -e.y;
                e.vy = -e.vy;
                e.hp = e.hp - 5;
                bounces = bounces + 1;
            } else if (e.y > 1023) {
                e.y = 2046 - e.y;
                e.vy = -e.vy;
                e.hp = e.hp - 5;
                bounces = bounces + 1;
            }
            if (e.hp <= 0) {
                e.alive = 0;
            }
            ents[i] = e;
        }
    }

    int64_t h = bounces;
    for (int64_t i = 0; i < n; i++) {
        h = (h * 31 + ents[i].x + ents[i].y + ents[i].hp + ents[i].alive) & 0x7fffffff;
    }
    free(ents);
    return h;
}

int main(void) {
    volatile int64_t ticks = 60;
    RUN_BENCH("11_game_ecs_tick", 5, 21, ticks * 2048, bench(ticks));
    return 0;
}
