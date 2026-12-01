#include "bench_common.h"

typedef struct Body {
    double x, y, vx, vy;
} Body;

__attribute__((noinline))
static int64_t bench(int64_t steps) {
    const int64_t n = 64;
    Body bodies[64];
    int64_t state = 123456789;
    for (int64_t i = 0; i < n; i++) {
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t xi_int = state & 1023;
        state = (state * 1103515245 + 12345) & 0x7fffffff;
        int64_t yi_int = state & 1023;
        double x = -5.0;
        double y = -5.0;
        for (int64_t k = 0; k < xi_int; k++) x = x + 0.01;
        for (int64_t k = 0; k < yi_int; k++) y = y + 0.01;
        bodies[i].x = x;
        bodies[i].y = y;
        bodies[i].vx = y * 0.05;
        bodies[i].vy = -x * 0.05;
    }

    const double dt = 0.01;
    const double eps = 0.25;
    for (int64_t s = 0; s < steps; s++) {
        for (int64_t i = 0; i < n; i++) {
            double xi = bodies[i].x;
            double yi = bodies[i].y;
            double ax = 0.0;
            double ay = 0.0;
            for (int64_t j = 0; j < n; j++) {
                double dx = bodies[j].x - xi;
                double dy = bodies[j].y - yi;
                double inv = 1.0 / (dx * dx + dy * dy + eps);
                ax = ax + dx * inv;
                ay = ay + dy * inv;
            }
            bodies[i].vx = bodies[i].vx + ax * dt;
            bodies[i].vy = bodies[i].vy + ay * dt;
        }
        for (int64_t i = 0; i < n; i++) {
            bodies[i].x = bodies[i].x + bodies[i].vx * dt;
            bodies[i].y = bodies[i].y + bodies[i].vy * dt;
        }
    }

    int64_t h = 0;
    for (int64_t i = 0; i < n; i++) {
        h = h * 17;
        if (bodies[i].x > 0.0) h = h + 1;
        if (bodies[i].y > 0.0) h = h + 2;
        if (bodies[i].vx > 0.0) h = h + 4;
        if (bodies[i].vy > 0.0) h = h + 8;
        h = h & 0x7fffffff;
    }
    return h;
}

int main(void) {
    volatile int64_t steps = 40;
    RUN_BENCH("08_nbody_f64", 5, 21, steps, bench(steps));
    return 0;
}
