"""Reproducible v1.10.0 vs v2.0.0 benchmark harness (ADR-006).

Measures:
  1. Clean uncached release build wall-clock time, binary sizes, zip archive size,
     workspace dependency crate count, and C++/CMake presence (`--measure-build`).
  2. Per-corpus cold index wall-clock time, peak RSS bytes, on-disk `.chronos/` DB size,
     1-file incremental re-index latency, and warm `chronos_query_graph` p50/p95 latency
     over a live stdio `chronos-mcp` session.
  3. Optional baseline comparison (`--compare <baseline.json>`) verifying Gate G7 & G8.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parent.parent
LOCK_FILE = HERE / "corpora.lock.json"
DEFAULT_CORPORA_DIR = Path(
    os.environ.get("CHRONOS_CORPORA_DIR", str(Path.home() / ".cache" / "chronos-v2-corpora"))
)
BASELINES_DIR = HERE / "baselines"

# Add fetch_corpora helpers
sys.path.insert(0, str(HERE))
from fetch_corpora import count_corpus_stats, ensure_corpus, run_git  # noqa: E402


class _ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", ctypes.c_uint32),
        ("PageFaultCount", ctypes.c_uint32),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


def get_peak_rss_bytes_win(proc: subprocess.Popen[Any]) -> int:
    if os.name != "nt":
        return 0
    try:
        counters = _ProcessMemoryCounters()
        counters.cb = ctypes.sizeof(_ProcessMemoryCounters)
        handle = int(proc._handle)  # type: ignore[attr-defined]
        ok = ctypes.windll.kernel32.K32GetProcessMemoryInfo(
            ctypes.c_void_p(handle),
            ctypes.byref(counters),
            counters.cb,
        )
        if ok:
            return int(counters.PeakWorkingSetSize)
    except Exception:
        pass
    return 0


def run_timed_process(
    cmd: list[str],
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    timeout_sec: int = 3600,
) -> dict[str, Any]:
    t0 = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    stdout, stderr = proc.communicate(timeout=timeout_sec)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    peak_rss = get_peak_rss_bytes_win(proc)
    return {
        "returncode": proc.returncode,
        "elapsed_ms": round(elapsed_ms, 2),
        "peak_rss_bytes": peak_rss,
        "stdout": stdout,
        "stderr": stderr,
    }


def dir_size_bytes(path: Path) -> int:
    if not path.exists():
        return 0
    total = 0
    for p in path.rglob("*"):
        if p.is_file():
            try:
                total += p.stat().st_size
            except OSError:
                pass
    return total


def remove_chronos_dir(workspace: Path) -> None:
    chronos_dir = workspace / ".chronos"
    if chronos_dir.exists():
        shutil.rmtree(chronos_dir, ignore_errors=True)


def measure_cargo_tree_stats() -> dict[str, Any]:
    proc = subprocess.run(
        ["cargo", "tree", "-p", "chronos-core", "--prefix", "none", "--no-dedupe"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    unique_crates: set[str] = set()
    has_kuzu = False
    has_cmake = False
    has_cxx_build = False
    for line in proc.stdout.splitlines():
        tok = line.strip().split(" ")[0] if line.strip() else ""
        if tok:
            unique_crates.add(tok)
            if tok == "kuzu":
                has_kuzu = True
            if tok == "cmake":
                has_cmake = True
            if tok == "cxx-build":
                has_cxx_build = True
    return {
        "chronos_core_unique_crates": len(unique_crates),
        "has_kuzu": has_kuzu,
        "has_cmake": has_cmake,
        "has_cxx_build": has_cxx_build,
    }


def measure_clean_release_build(jobs: int | None, keep_target_dir: Path | None) -> tuple[dict[str, Any], Path]:
    temp_root = keep_target_dir or Path(tempfile.mkdtemp(prefix="chronos-clean-release-"))
    if temp_root.exists():
        shutil.rmtree(temp_root, ignore_errors=True)
    temp_root.mkdir(parents=True, exist_ok=True)

    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(temp_root)
    cmd = ["cargo", "build", "--release", "--bin", "chronos", "--bin", "chronos-mcp", "--bin", "chronos-eval"]
    if jobs:
        cmd.extend(["-j", str(jobs)])

    print(f"[build] Running clean uncached release build in {temp_root} ...", flush=True)
    res = run_timed_process(cmd, cwd=REPO_ROOT, env=env, timeout_sec=3600)
    if res["returncode"] != 0:
        raise RuntimeError(
            f"Clean release build failed ({res['returncode']}):\n{res['stderr'][-2000:]}"
        )

    release_dir = temp_root / "release"
    ext = ".exe" if os.name == "nt" else ""
    bins = {}
    archive_path = temp_root / "chronos-release-bundle.zip"
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for name in ("chronos", "chronos-mcp", "chronos-eval"):
            bpath = release_dir / f"{name}{ext}"
            if bpath.is_file():
                size = bpath.stat().st_size
                bins[name] = size
                if name in ("chronos", "chronos-mcp"):
                    zf.write(bpath, arcname=bpath.name)

    archive_bytes = archive_path.stat().st_size
    tree_stats = measure_cargo_tree_stats()
    metrics = {
        "clean_release_build_sec": round(res["elapsed_ms"] / 1000.0, 2),
        "binary_bytes": bins,
        "release_archive_bytes": archive_bytes,
        **tree_stats,
    }
    print(
        f"[build] Clean release build finished in {metrics['clean_release_build_sec']}s | "
        f"archive={archive_bytes / (1024 * 1024):.2f} MiB | "
        f"chronos_core crates={tree_stats['chronos_core_unique_crates']} "
        f"(kuzu={tree_stats['has_kuzu']}, cmake={tree_stats['has_cmake']})",
        flush=True,
    )
    return metrics, release_dir


def rpc_call(proc: subprocess.Popen[str], req_id: int, method: str, params: dict[str, Any]) -> dict[str, Any]:
    assert proc.stdin is not None and proc.stdout is not None
    payload = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
    proc.stdin.write(payload + "\n")
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line:
        stderr_tail = ""
        if proc.stderr:
            try:
                stderr_tail = proc.stderr.read()[-500:]
            except Exception:
                pass
        raise RuntimeError(f"EOF awaiting MCP response for {method}: {stderr_tail}")
    return json.loads(line)


def measure_warm_mcp_queries(
    mcp_bin: Path,
    workspace: Path,
    mode: str,
    warmup: int = 3,
    iterations: int = 15,
) -> dict[str, Any]:
    proc = subprocess.Popen(
        [str(mcp_bin), "--workspace", str(workspace), "--no-watch"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    try:
        rpc_call(proc, 1, "initialize", {"protocolVersion": "2025-11-25"})
        assert proc.stdin is not None
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()

        if mode == "v1":
            query_str = (
                "MATCH (n:ChronosNode) "
                "RETURN n.name, n.kind, n.file, n.fan_in "
                "ORDER BY n.fan_in DESC LIMIT 25"
            )
            args_payload = {"query": query_str, "max_rows": 50}
        else:
            query_str = (
                "SELECT n.name, n.kind, n.file, n.fan_in, "
                "(SELECT COUNT(*) FROM edges e WHERE e.to_id = n.id AND e.kind = 'CALLS') AS callers "
                "FROM nodes n "
                "WHERE n.kind = 'Function' "
                "ORDER BY n.fan_in DESC LIMIT 25"
            )
            args_payload = {"query": query_str, "max_rows": 50}

        req_id = 10
        actual_warmup = 0 if mode == "v1" else warmup
        for _ in range(actual_warmup):
            resp = rpc_call(
                proc,
                req_id,
                "tools/call",
                {"name": "chronos_query_graph", "arguments": args_payload},
            )
            req_id += 1
            if "error" in resp or resp.get("result", {}).get("isError"):
                raise RuntimeError(f"Warmup MCP query failed: {resp}")

        latencies: list[float] = []
        last_rows = 0
        max_iters = 2 if mode == "v1" else iterations
        for idx in range(max_iters):
            t0 = time.perf_counter()
            resp = rpc_call(
                proc,
                req_id,
                "tools/call",
                {"name": "chronos_query_graph", "arguments": args_payload},
            )
            dt_ms = (time.perf_counter() - t0) * 1000.0
            req_id += 1
            if "error" in resp or resp.get("result", {}).get("isError"):
                raise RuntimeError(f"MCP query failed: {resp}")
            latencies.append(dt_ms)
            try:
                text = resp["result"]["content"][0]["text"]
                parsed = json.loads(text)
                last_rows = int(
                    parsed.get("returned_rows", parsed.get("row_count", len(parsed.get("rows", []))))
                )
            except Exception:
                pass
            # Avoid spending 30+ minutes repeating unbatched v1 sync_from_graph calls
            if mode == "v1" and idx == 0 and dt_ms > 15_000.0:
                break

        latencies.sort()
        p50 = statistics.median(latencies)
        p95_idx = min(len(latencies) - 1, int(round(0.95 * (len(latencies) - 1))))
        p95 = latencies[p95_idx]
        return {
            "warm_query_p50_ms": round(p50, 2),
            "warm_query_p95_ms": round(p95, 2),
            "warm_query_min_ms": round(latencies[0], 2),
            "warm_query_max_ms": round(latencies[-1], 2),
            "sample_row_count": last_rows,
            "iterations": len(latencies),
        }
    finally:
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except Exception:
            proc.kill()


def benchmark_corpus(
    entry: dict[str, Any],
    corpus_dir: Path,
    chronos_bin: Path,
    mcp_bin: Path,
    mode: str,
) -> dict[str, Any]:
    name = entry["name"]
    print(f"[bench] Benchmarking {name} (mode={mode}) ...", flush=True)
    stats = count_corpus_stats(corpus_dir)

    # 1. Cold index from clean .chronos/
    remove_chronos_dir(corpus_dir)
    if mode == "v1":
        cold_cmd = [
            str(chronos_bin),
            "--workspace",
            str(corpus_dir),
            "query",
            "MATCH (n:ChronosNode) RETURN count(n)",
            "--max-rows",
            "10",
        ]
    else:
        cold_cmd = [
            str(chronos_bin),
            "--workspace",
            str(corpus_dir),
            "index",
            "--force",
            "--json",
        ]

    cold_res = run_timed_process(cold_cmd, cwd=corpus_dir, timeout_sec=600)
    if cold_res["returncode"] != 0:
        raise RuntimeError(
            f"Cold index failed for {name} ({cold_res['returncode']}):\n"
            f"stdout: {cold_res['stdout'][-500:]}\nstderr: {cold_res['stderr'][-500:]}"
        )

    db_bytes = dir_size_bytes(corpus_dir / ".chronos")
    graph_db_path = corpus_dir / ".chronos" / "graph.db"
    graph_db_bytes = graph_db_path.stat().st_size if graph_db_path.is_file() else 0
    reported_json: dict[str, Any] = {}
    cli_query_ms: float | None = None
    cli_query_nodes: int | None = None
    if mode == "v2":
        try:
            reported_json = json.loads(cold_res["stdout"])
        except Exception:
            reported_json = {}

        # Verify SQLite read-only `chronos query` directly against persisted graph.db
        q_cmd = [
            str(chronos_bin),
            "--workspace",
            str(corpus_dir),
            "query",
            "SELECT COUNT(*) AS nodes FROM nodes",
            "--max-rows",
            "10",
        ]
        q_res = run_timed_process(q_cmd, cwd=corpus_dir, timeout_sec=120)
        if q_res["returncode"] != 0:
            raise RuntimeError(
                f"SQLite read-only chronos query failed for {name} ({q_res['returncode']}):\n"
                f"stdout: {q_res['stdout'][-500:]}\nstderr: {q_res['stderr'][-500:]}"
            )
        cli_query_ms = q_res["elapsed_ms"]
        try:
            q_json = json.loads(q_res["stdout"])
            rows = q_json.get("rows", [])
            if rows and rows[0]:
                cli_query_nodes = int(rows[0][0])
        except Exception:
            cli_query_nodes = None

    # 2. Incremental 1-file re-index
    edit_rel = entry["sample_edit_file"]
    edit_path = corpus_dir / edit_rel
    orig_bytes = edit_path.read_bytes()
    inc_ms = 0.0
    inc_peak_rss = 0
    try:
        comment = f"\n{entry['comment_prefix']} chronos-v2-bench-touch\n".encode("utf-8")
        edit_path.write_bytes(orig_bytes + comment)
        if mode == "v1":
            inc_cmd = [
                str(chronos_bin),
                "--workspace",
                str(corpus_dir),
                "query",
                "MATCH (n:ChronosNode) RETURN count(n)",
                "--max-rows",
                "10",
            ]
        else:
            inc_cmd = [
                str(chronos_bin),
                "--workspace",
                str(corpus_dir),
                "index",
                "--json",
            ]
        inc_res = run_timed_process(inc_cmd, cwd=corpus_dir, timeout_sec=600)
        if inc_res["returncode"] != 0:
            raise RuntimeError(f"Incremental index failed for {name}: {inc_res['stderr'][-500:]}")
        inc_ms = inc_res["elapsed_ms"]
        inc_peak_rss = inc_res["peak_rss_bytes"]
    finally:
        edit_path.write_bytes(orig_bytes)
        try:
            run_git(["checkout", "--", edit_rel], cwd=corpus_dir)
        except Exception:
            pass

    # Re-sync once if needed, then measure warm MCP query p95
    warm_q = measure_warm_mcp_queries(mcp_bin, corpus_dir, mode=mode)

    result: dict[str, Any] = {
        "name": name,
        "repo": entry["repo"],
        "commit": entry["commit"],
        "primary_language": entry["primary_language"],
        "role": entry["role"],
        "source_files": stats["source_files"],
        "total_loc": stats["total_loc"],
        "mode": mode,
        "v1_file_cap_note": "v1.10.0 hard-caps CLI query indexing at 300 files" if mode == "v1" else None,
        "cold_index_ms": cold_res["elapsed_ms"],
        "cold_peak_rss_bytes": max(
            cold_res["peak_rss_bytes"],
            int(reported_json.get("peak_rss_bytes", 0) or 0),
        ),
        "db_bytes": db_bytes,
        "graph_db_bytes": graph_db_bytes,
        "cli_query_ms": cli_query_ms,
        "cli_query_nodes": cli_query_nodes,
        "incremental_1file_ms": inc_ms,
        "incremental_peak_rss_bytes": inc_peak_rss,
        **warm_q,
    }
    if reported_json:
        result["indexer_report"] = reported_json

    print(
        f"  -> {name} ({stats['source_files']} files, {stats['total_loc']:,} LOC): "
        f"cold={result['cold_index_ms']:.1f}ms, rss={result['cold_peak_rss_bytes'] / (1024 * 1024):.1f}MiB, "
        f"db={db_bytes / 1024:.1f}KiB, inc={inc_ms:.1f}ms, warm_q_p95={warm_q['warm_query_p95_ms']:.2f}ms",
        flush=True,
    )
    return result


def print_comparison(baseline: dict[str, Any], current: dict[str, Any]) -> None:
    print("\n=== v1.10.0 vs v2.0.0 Benchmark Comparison ===")
    b_build = baseline.get("build", {})
    c_build = current.get("build", {})
    if b_build and c_build:
        b_sec = b_build.get("clean_release_build_sec", 0)
        c_sec = c_build.get("clean_release_build_sec", 0)
        speedup = (b_sec / c_sec) if c_sec > 0 else 0.0
        print(
            f"Clean Release Build: {b_sec:.2f}s -> {c_sec:.2f}s ({speedup:.2f}x speedup; Gate G7 >= 3.0x)\n"
            f"Archive Size: {b_build.get('release_archive_bytes', 0) / (1024 * 1024):.2f} MiB -> "
            f"{c_build.get('release_archive_bytes', 0) / (1024 * 1024):.2f} MiB\n"
            f"chronos-core Crates: {b_build.get('chronos_core_unique_crates')} -> "
            f"{c_build.get('chronos_core_unique_crates')} (cmake={c_build.get('has_cmake')})"
        )

    b_map = {c["name"]: c for c in baseline.get("corpora", [])}
    print("\n| Corpus | LOC | Cold Index (ms) | Peak RSS (MiB) | DB Size (KiB) | DB Ratio | Inc 1-File (ms) | Query p95 (ms) |")
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for cur in current.get("corpora", []):
        base = b_map.get(cur["name"], {})
        b_db = base.get("db_bytes", 0)
        c_db = cur.get("db_bytes", 1)
        db_ratio = f"{b_db / max(c_db, 1):.2f}x" if b_db > 0 else "n/a"
        print(
            f"| {cur['name']} | {cur['total_loc']:,} | "
            f"{base.get('cold_index_ms', 0):.0f} -> **{cur['cold_index_ms']:.0f}** | "
            f"{cur['cold_peak_rss_bytes'] / (1024 * 1024):.1f} | "
            f"{b_db / 1024:.0f} -> **{c_db / 1024:.0f}** | {db_ratio} | "
            f"{cur['incremental_1file_ms']:.1f} | {cur['warm_query_p95_ms']:.2f} |"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="CHRONOS-AGENT v2.0.0 reproducible benchmark runner.")
    parser.add_argument("--mode", choices=["v1", "v2"], required=True, help="v1 (Kuzu/Cypher) or v2 (SQLite/SQL).")
    parser.add_argument("--label", type=str, required=True, help="Baseline label, e.g. v1.10.0 or v2.0.0.")
    parser.add_argument("--corpora-dir", type=Path, default=DEFAULT_CORPORA_DIR)
    parser.add_argument("--corpora", type=str, default="", help="Comma-separated subset of corpora.")
    parser.add_argument("--bin-dir", type=Path, default=None, help="Directory containing chronos & chronos-mcp.")
    parser.add_argument("--measure-build", action="store_true", help="Measure clean uncached release build.")
    parser.add_argument("--prebuilt-build-sec", type=float, default=None, help="Record already-measured clean build seconds from --bin-dir.")
    parser.add_argument("--jobs", type=int, default=None, help="Cargo -j parallelism for clean build.")
    parser.add_argument("--keep-build-dir", type=Path, default=None, help="Persist clean release build dir here.")
    parser.add_argument("--output", type=Path, default=None, help="Output JSON path.")
    parser.add_argument("--compare", type=Path, default=None, help="Compare against baseline JSON.")
    args = parser.parse_args()

    lock = json.loads(LOCK_FILE.read_text(encoding="utf-8"))
    depth = int(lock.get("clone_depth", 250))
    selected = {x.strip() for x in args.corpora.split(",") if x.strip()}

    build_metrics: dict[str, Any] = {}
    temp_build_dir: Path | None = None
    bin_dir = args.bin_dir

    if args.measure_build:
        build_metrics, release_dir = measure_clean_release_build(args.jobs, args.keep_build_dir)
        bin_dir = release_dir
        if not args.keep_build_dir:
            temp_build_dir = release_dir.parent
    elif args.prebuilt_build_sec is not None and bin_dir is not None:
        ext = ".exe" if os.name == "nt" else ""
        bins = {}
        archive_path = bin_dir.parent / "chronos-release-bundle.zip"
        for name in ("chronos", "chronos-mcp", "chronos-eval"):
            bpath = bin_dir / f"{name}{ext}"
            if bpath.is_file():
                bins[name] = bpath.stat().st_size
        if not archive_path.is_file():
            with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
                for name in ("chronos", "chronos-mcp"):
                    bpath = bin_dir / f"{name}{ext}"
                    if bpath.is_file():
                        zf.write(bpath, arcname=bpath.name)
        build_metrics = {
            "clean_release_build_sec": round(args.prebuilt_build_sec, 2),
            "binary_bytes": bins,
            "release_archive_bytes": archive_path.stat().st_size,
            **measure_cargo_tree_stats(),
        }

    if bin_dir is None:
        bin_dir = REPO_ROOT / "target" / "release"

    ext = ".exe" if os.name == "nt" else ""
    chronos_bin = bin_dir / f"chronos{ext}"
    mcp_bin = bin_dir / f"chronos-mcp{ext}"
    if not chronos_bin.is_file() or not mcp_bin.is_file():
        raise FileNotFoundError(
            f"Missing binaries in {bin_dir}: expected {chronos_bin.name} and {mcp_bin.name}"
        )

    args.corpora_dir.mkdir(parents=True, exist_ok=True)
    corpora_results: list[dict[str, Any]] = []
    try:
        for entry in lock["corpora"]:
            if selected and entry["name"] not in selected:
                continue
            cdir = ensure_corpus(entry, args.corpora_dir, depth)
            corpora_results.append(
                benchmark_corpus(entry, cdir, chronos_bin, mcp_bin, mode=args.mode)
            )
    finally:
        if temp_build_dir and temp_build_dir.exists():
            shutil.rmtree(temp_build_dir, ignore_errors=True)

    git_sha = run_git(["rev-parse", "--short", "HEAD"], cwd=REPO_ROOT)
    plat_tag = "win64" if os.name == "nt" else platform.system().lower()
    report = {
        "schema_version": "2.0",
        "label": args.label,
        "mode": args.mode,
        "git_sha": git_sha,
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "host": {
            "system": platform.system(),
            "release": platform.release(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
        },
        "build": build_metrics,
        "corpora": corpora_results,
    }

    BASELINES_DIR.mkdir(parents=True, exist_ok=True)
    out_path = args.output or (BASELINES_DIR / f"{args.label}-{plat_tag}.json")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"\n[bench] Wrote benchmark report to {out_path}", flush=True)

    if args.compare and args.compare.is_file():
        baseline = json.loads(args.compare.read_text(encoding="utf-8"))
        print_comparison(baseline, report)

    return 0


if __name__ == "__main__":
    sys.exit(main())
