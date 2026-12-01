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
    "05_quicksort",
    "06_struct_heap",
    "07_order_pipeline",
    "08_nbody_f64",
    "09_map_lookup",
    "10_matrix_mul",
    "11_game_ecs_tick",
]

luna_sources = [
    ("00_noop", 1),
    ("01_int_loop", 1_000_000),
    ("02_fib", 1_028_457),
    ("03_struct_loop", 200_000),
    ("04_arena_alloc", 200_000),
    ("05_quicksort", 10_000),
    ("06_struct_heap", 4_000),
    ("07_order_pipeline", 30_000),
    ("08_nbody_f64", 40),
    ("09_map_lookup", 50_000),
    ("10_matrix_mul", 262_144),
    ("11_game_ecs_tick", 122_880),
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

rows = [(name, name, name) for name, _ in luna_sources if name != "04_arena_alloc"]
rows[4:4] = [
    ("04_arena_alloc", "04b_c_malloc_free_200k", "04_arena_alloc"),
    ("04b_vm_arena_alloc", "04a_c_arena_bump_2k", "04b_vm_arena_alloc"),
]
ops_by_name = dict(luna_sources)
ops_by_name["04b_vm_arena_alloc"] = 2000
for label, ck, lk in rows:
    c_exe = "04_arena_alloc" if label.startswith("04") else label
    c_cmd = [os.path.join(build_dir, c_exe)]
    luna_cmd = [lunac, "run", os.path.join(build_dir, f"{lk}.lbc"), "--fuel", "1000000000", "--json"]
    c_samples, luna_samples = [], []
    expected = None
    for i in range(23):
        outputs = {}
        commands = [("c", c_cmd), ("luna", luna_cmd)]
        if i % 2:
            commands.reverse()
        for language, cmd in commands:
            t0 = time.perf_counter_ns()
            res = subprocess.run(cmd, check=True, capture_output=True, text=True)
            outputs[language] = (res.stdout, time.perf_counter_ns() - t0)
        c = next(row for row in map(json.loads, outputs["c"][0].splitlines()) if row["name"] == ck)
        luna = json.loads(outputs["luna"][0])
        if not label.startswith("04"):
            assert c["result"] >= 0 and c["result"] == luna["result"], (label, c, luna)
            if expected is None:
                expected = c["result"]
            assert c["result"] == expected and c["ops"] == ops_by_name[lk], (label, c)
        if i >= 3:
            c_samples.append(c["median_ns"])
            luna_samples.append(outputs["luna"][1])
    c_results[ck] = dict(c, median_ns=int(statistics.median(c_samples)), samples_ns=c_samples)
    luna_results[lk] = {
        "result": luna["result"], "fuel_remaining": luna["fuel_remaining"],
        "ops": ops_by_name[lk], "min_ns": min(luna_samples),
        "median_ns": int(statistics.median(luna_samples)), "samples_ns": luna_samples,
    }
    print(f"  {label}: C={c['result']} Luna={luna['result']}", flush=True)

noop_med_ns = luna_results["00_noop"]["median_ns"]
noop_min_ns = luna_results["00_noop"]["min_ns"]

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
print(f"{'Benchmark':<23} {'Ops/N':>10} {'C ms':>10} {'Luna total ms':>14} {'Luna net ms':>12} {'Luna/C':>10} {'% of C':>10}")
for label, ck, lk in rows:
    c_ns = c_results[ck]["median_ns"]
    raw = luna_results[lk]["median_ns"]
    net = raw - noop_med_ns
    # CLI startup jitter dominates the sub-millisecond arena probe.
    resolved = lk not in ("00_noop", "04b_vm_arena_alloc") and net > 0
    ratio = net / c_ns if resolved and c_ns else None
    net_str = f"{net/1e6:.3f}" if resolved else "0.000" if lk == "00_noop" else "unresolved"
    ratio_str = f"{ratio:.2f}x" if ratio is not None else "-"
    pct_str = f"{ratio*100:.0f}%" if ratio is not None else "-"
    print(f"{label:<23} {luna_results[lk]['ops']:>10,} {c_ns/1e6:>10.6f} "
          f"{raw/1e6:>14.3f} {net_str:>12} {ratio_str:>10} {pct_str:>10}")
PY
