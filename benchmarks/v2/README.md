# CHRONOS-AGENT v2.0.0 Reproducible Benchmark & Scale Suite (ADR-006)

This directory pins 6 real-world repositories across Rust, Python, JavaScript (CommonJS), TypeScript, and a `>= 500K LOC` polyglot monorepo (`astral-sh/ruff`) to measure:

1. **Clean uncached release build speed** (`>= 3x` faster than `v1.10.0`, 0 CMake/C++ targets).
2. **Release archive & binary size** (`strip = "symbols"` + Kuzu/CDP removal).
3. **Cold index latency, Peak RSS (`< 1.0 GB` on `ruff`), `.chronos/` DB footprint (`>= 2x` smaller than Kuzu), 1-file incremental re-index (`< 500 ms`), and warm `chronos_query_graph` p95 latency (`< 50 ms`)**.
4. **SCIP call-graph accuracy** across Rust (`ripgrep`, `CHRONOS-AGENT`), Python (`fastapi`), TypeScript (`hono`), and JavaScript (`express`).

## Pinned Corpora (`corpora.lock.json`)

| Corpus | Repository | Language | Role |
| :--- | :--- | :--- | :--- |
| `ripgrep` | `BurntSushi/ripgrep` | Rust | Rust SCIP eval & medium scale |
| `tokio` | `tokio-rs/tokio` | Rust | Large Rust workspace |
| `fastapi` | `fastapi/fastapi` | Python | Python SCIP eval & FastAPI routes |
| `express` | `expressjs/express` | JavaScript (CJS) | CommonJS `require()`/`exports` eval |
| `hono` | `honojs/hono` | TypeScript | Typed TS / JSX / TSX eval |
| `ruff` | `astral-sh/ruff` | Rust + Python | `>= 500K LOC` scale gate |

## Usage

```powershell
# 1. Fetch all 6 pinned corpora into ~/.cache/chronos-v2-corpora (override via CHRONOS_CORPORA_DIR or --dest)
uv run --python 3.12 python benchmarks/v2/fetch_corpora.py --stats

# 2. Measure clean release build + all 6 corpora on v1.10.0 (before removing Kuzu)
uv run --python 3.12 python benchmarks/v2/run_v2_bench.py --mode v1 --label v1.10.0 --measure-build

# 3. Measure v2.0.0 and compare directly against v1.10.0 baseline
uv run --python 3.12 python benchmarks/v2/run_v2_bench.py --mode v2 --label v2.0.0 --measure-build --compare benchmarks/v2/baselines/v1.10.0-win64.json
```
