#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
BUILD_DIR="$SCRIPT_DIR/build"
LUNAC="$REPO_ROOT/target/release/lunac"

mkdir -p "$BUILD_DIR"

echo "[1/4] Building lunac (--release, offline)..."
cargo build --release -p lunaria-cli --offline --manifest-path "$REPO_ROOT/Cargo.toml"

echo "[2/4] Compiling C11 (-O3) and Lunaria (.luna -> .lbc) benchmarks..."
python3 "$SCRIPT_DIR/gen_arena_lbc.py" "$BUILD_DIR/04b_vm_arena_alloc.lbc"

echo "[3/4] Running benchmarks (warmup + timed runs)..."
python3 - "$SCRIPT_DIR" "$BUILD_DIR" "$LUNAC" <<'PY'
import json
import os
import statistics
import subprocess
import sys
import time

script_dir, build_dir, lunac = sys.argv[1], sys.argv[2], sys.argv[3]

c_sources = [
    "00_noop",
    "01_int_loop",
    "02_fib",
    "03_struct_loop",
    "04_arena_alloc",
]

luna_sources = [
    ("00_noop", 1),
    ("01_int_loop", 1_000_000),
    ("02_fib", 1_028_457),
    ("03_struct_loop", 200_000),
    ("04_arena_alloc", 200_000),
]

compile_times = {"c": {}, "luna": {}}
c_results = {}
luna_results = {}

# Compile C (-O3)
for name in c_sources:
    src = os.path.join(script_dir, f"{name}.c")
    out = os.path.join(build_dir, name)
    t0 = time.perf_counter_ns()
    subprocess.run(
        ["cc", "-std=c11", "-O3", "-Wall", "-Wextra", src, "-o", out],
        check=True,
    )
    t1 = time.perf_counter_ns()
    compile_times["c"][name] = (t1 - t0) / 1e6  # ms

# Compile Luna (.luna -> .lbc)
for name, _ in luna_sources:
    src = os.path.join(script_dir, f"{name}.luna")
    out = os.path.join(build_dir, f"{name}.lbc")
    t0 = time.perf_counter_ns()
    res = subprocess.run(
        [lunac, "build", src, "-o", out, "--json"],
        check=True,
        capture_output=True,
        text=True,
    )
    t1 = time.perf_counter_ns()
    compile_times["luna"][name] = {
        "compile_ms": (t1 - t0) / 1e6,
        "meta": json.loads(res.stdout),
    }

# Run C benchmarks (each binary performs internal warmup + timed runs)
for name in c_sources:
    exe = os.path.join(build_dir, name)
    res = subprocess.run([exe], check=True, capture_output=True, text=True)
    for line in res.stdout.strip().splitlines():
        row = json.loads(line)
        c_results[row["name"]] = row

# Run Lunaria VM benchmarks (.lbc only, excluding compile time)
def bench_lunac(lbc_path: str, ops: int, warmup: int = 3, runs: int = 11):
    cmd = [lunac, "run", lbc_path, "--fuel", "1000000000", "--json"]
    last_out = None
    for _ in range(warmup):
        r = subprocess.run(cmd, check=True, capture_output=True, text=True)
        last_out = json.loads(r.stdout)
    samples = []
    for _ in range(runs):
        t0 = time.perf_counter_ns()
        r = subprocess.run(cmd, check=True, capture_output=True, text=True)
        t1 = time.perf_counter_ns()
        last_out = json.loads(r.stdout)
        samples.append(t1 - t0)
    samples.sort()
    return {
        "result": last_out["result"],
        "fuel_remaining": last_out["fuel_remaining"],
        "ops": ops,
        "min_ns": samples[0],
        "median_ns": int(statistics.median(samples)),
    }

for name, ops in luna_sources:
    lbc = os.path.join(build_dir, f"{name}.lbc")
    luna_results[name] = bench_lunac(lbc, ops, warmup=3, runs=11)

luna_results["04b_vm_arena_alloc"] = bench_lunac(
    os.path.join(build_dir, "04b_vm_arena_alloc.lbc"), 2000, warmup=3, runs=11
)

noop_med_ns = luna_results["00_noop"]["median_ns"]
noop_min_ns = luna_results["00_noop"]["min_ns"]

# Verify result parity
pairs = [
    ("01_int_loop", "01_int_loop"),
    ("02_fib", "02_fib"),
    ("03_struct_loop", "03_struct_loop"),
]
for cname, lname in pairs:
    assert c_results[cname]["result"] == luna_results[lname]["result"], (
        f"Mismatch on {cname}: C={c_results[cname]['result']} vs Luna={luna_results[lname]['result']}"
    )

output = {
    "compile_times": compile_times,
    "c_results": c_results,
    "luna_results": luna_results,
    "luna_noop_median_ns": noop_med_ns,
    "luna_noop_min_ns": noop_min_ns,
}

with open(os.path.join(build_dir, "results.json"), "w") as f:
    json.dump(output, f, indent=2)

print("\n[4/4] Benchmark Summary (median):")
print(f"  lunac noop baseline (process + decode + Vm::new): {noop_med_ns/1e6:.3f} ms (min {noop_min_ns/1e6:.3f} ms)")
print()
header = f"{'Benchmark':<22} {'C -O3 (ms)':>12} {'Luna Raw (ms)':>14} {'Luna Net (ms)':>14} {'Ratio (Net/C)':>14} {'Luna Ops/s':>14}"
print(header)
print("-" * len(header))

rows = [
    ("01_int_loop", "01_int_loop", "01_int_loop"),
    ("02_fib (fib=28)", "02_fib", "02_fib"),
    ("03_struct_loop", "03_struct_loop", "03_struct_loop"),
    ("04_arena_struct_200k", "04b_c_malloc_free_200k", "04_arena_alloc"),
    ("04b_vm_arena_2k", "04a_c_arena_bump_2k", "04b_vm_arena_alloc"),
]

for label, ck, lk in rows:
    c_ns = c_results[ck]["median_ns"]
    l_raw = luna_results[lk]["median_ns"]
    l_net = max(1, l_raw - noop_med_ns)
    ops = luna_results[lk]["ops"]
    ratio = l_net / max(1, c_ns)
    ops_s = ops / (l_net / 1e9)
    print(f"{label:<22} {c_ns/1e6:>12.3f} {l_raw/1e6:>14.3f} {l_net/1e6:>14.3f} {ratio:>13.1f}x {ops_s:>14,.0f}")
PY
