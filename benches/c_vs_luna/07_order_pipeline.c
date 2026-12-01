#include "bench_common.h"

typedef struct { int64_t id, status, tier, balance, tx_count, flags; } Account;
typedef struct { int64_t account_id, settled_amount, fee, tier; } Receipt;

static int64_t calc_fee(int64_t amount, int64_t tier, int64_t tx_count) {
    if (tier == 0) return amount * 3 / 100;
    if (tier == 1) return amount * 2 / 100;
    if (tier == 2) {
        if (tx_count > 10) return amount / 200;
        return amount / 100;
    }
    if (amount > 2000) return 5 + amount / 100;
    return 5;
}

static int validate_transition(int64_t status, int64_t op, int64_t balance, int64_t amount) {
    if (op == 2) return status == 1 && balance >= amount;
    return (status == 1 || status == 2) && balance >= amount;
}

static int64_t next_rng(int64_t state) {
    return (state * 1103515245 + 12345) & 0x7fffffff;
}

__attribute__((noinline))
static int64_t bench(int64_t n) {
    Account accounts[1024];
    volatile Receipt arena[65536 / sizeof(Receipt)];
    size_t cursor = sizeof(arena) / sizeof(arena[0]);
    for (int64_t i = 0; i < 1024; i++) accounts[i] = (Account){.id = i};
    int64_t state = 123456789, settled = 0, fees = 0, rejected = 0, receipts = 0;
    for (int64_t i = 0; i < n; i++) {
        state = next_rng(state);
        int64_t slot = (state >> 16) & 1023;
        state = next_rng(state);
        int64_t op = (state >> 16) & 3;
        state = next_rng(state);
        int64_t tier = (state >> 16) & 3;
        state = next_rng(state);
        int64_t amount = ((state >> 16) & 4095) + 1;
        Account account = accounts[slot];
        if (op == 0) {
            if (account.status == 0 || account.status == 3) {
                account = (Account){.id = slot, .status = 1, .tier = tier, .balance = amount};
            }
        } else if (op == 1) {
            if (account.status == 1) {
                account.balance += amount;
                account.tx_count++;
                if (account.balance >= 8192) account.flags |= 1;
            }
        } else {
            int64_t fee = calc_fee(amount, account.tier, account.tx_count);
            if (validate_transition(account.status, op, account.balance, amount + fee)) {
                if (op == 2) {
                    account.balance = account.balance - amount - fee;
                    if (account.balance < 100) account.status = 2;
                } else {
                    if (cursor == 0) return -1;
                    volatile Receipt *receipt = &arena[--cursor];
                    *receipt = (Receipt){account.id, amount, fee, account.tier};
                    settled += receipt->settled_amount;
                    fees += receipt->fee;
                    receipts++;
                    account = (Account){.id = receipt->account_id, .status = 3};
                }
            } else {
                rejected++;
                if (op == 2 && account.status == 1) account.status = 2;
            }
        }
        accounts[slot] = account;
    }
    int64_t h = settled + fees + rejected + receipts;
    for (int64_t i = 0; i < 1024; i++) {
        Account account = accounts[i];
        if (account.balance >= 8192 && account.flags == 0) return -1;
        h += account.balance + account.tx_count;
    }
    return h & 0x7fffffff;
}

int main(void) {
    volatile int64_t n = 30000;
    RUN_BENCH("07_order_pipeline", 5, 21, n, bench(n));
    return 0;
}
