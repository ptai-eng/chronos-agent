#!/usr/bin/env bash
set -euo pipefail

WORKSPACE="."
OUTPUT="benchmarks/eval/eval-report.json"
SCIP_PATH="index.scip"
INDEXER="auto"
WITH_SCIP=0
PROJECT_ROOT_PREFIX=""
BUILD_PROFILE="release"
KEEP_SCIP=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --workspace) WORKSPACE="$2"; shift 2 ;;
    --output) OUTPUT="$2"; shift 2 ;;
    --scip) SCIP_PATH="$2"; shift 2 ;;
    --indexer) INDEXER="$2"; shift 2 ;;
    --with-scip) WITH_SCIP=1; shift ;;
    --project-root-prefix) PROJECT_ROOT_PREFIX="$2"; shift 2 ;;
    --debug) BUILD_PROFILE="debug"; shift ;;
    --keep-scip) KEEP_SCIP=1; shift ;;
    *) echo "Unknown argument: $1" >&2; exit 2 ;;
  esac
done

WORKSPACE_ABS="$(cd "$WORKSPACE" && pwd)"
if [[ "$SCIP_PATH" = /* ]]; then
  SCIP_FULL="$SCIP_PATH"
else
  SCIP_FULL="$WORKSPACE_ABS/$SCIP_PATH"
fi

detect_indexer() {
  if [[ "$INDEXER" != "auto" ]]; then
    echo "$INDEXER"
    return
  fi
  if [[ -f "$WORKSPACE_ABS/Cargo.toml" ]]; then
    echo "rust-analyzer"
  elif [[ -f "$WORKSPACE_ABS/tsconfig.json" || -f "$WORKSPACE_ABS/package.json" ]]; then
    echo "scip-typescript"
  elif [[ -f "$WORKSPACE_ABS/pyproject.toml" || -f "$WORKSPACE_ABS/setup.py" || -f "$WORKSPACE_ABS/requirements.txt" ]]; then
    echo "scip-python"
  else
    echo "Unable to auto-detect SCIP indexer for '$WORKSPACE_ABS'. Pass --indexer rust-analyzer|scip-typescript|scip-python." >&2
    exit 2
  fi
}

SELECTED_INDEXER="$(detect_indexer)"

echo "[1/2] Generating SCIP index via $SELECTED_INDEXER in $WORKSPACE_ABS ..."
case "$SELECTED_INDEXER" in
  rust-analyzer)
    rust-analyzer scip "$WORKSPACE_ABS" --output "$SCIP_FULL"
    ;;
  scip-typescript)
    (
      cd "$WORKSPACE_ABS"
      EXTRA_ARGS=()
      if [[ ! -f "$WORKSPACE_ABS/tsconfig.json" ]]; then
        EXTRA_ARGS+=(--infer-tsconfig)
      fi
      if command -v scip-typescript >/dev/null 2>&1; then
        scip-typescript index --output "$SCIP_FULL" "${EXTRA_ARGS[@]}"
      else
        npx --yes @sourcegraph/scip-typescript index --output "$SCIP_FULL" "${EXTRA_ARGS[@]}"
      fi
    )
    ;;
  scip-python)
    (
      cd "$WORKSPACE_ABS"
      if command -v scip-python >/dev/null 2>&1; then
        scip-python index . --output "$SCIP_FULL"
      else
        npx --yes @sourcegraph/scip-python index . --output "$SCIP_FULL"
      fi
    )
    ;;
  *)
    echo "Unsupported --indexer '$SELECTED_INDEXER' (expected auto|rust-analyzer|scip-typescript|scip-python)" >&2
    exit 2
    ;;
esac

run_eval() {
  local json_out="$1"
  local ingest_flag="$2"
  local cargo_args=(run --bin chronos-eval)
  if [[ "$BUILD_PROFILE" == "release" ]]; then
    cargo_args+=(--release)
  fi
  cargo_args+=(-- --workspace "$WORKSPACE_ABS" --scip "$SCIP_FULL" --json "$json_out")
  if [[ "$ingest_flag" -eq 1 ]]; then
    cargo_args+=(--with-scip)
  fi
  if [[ -n "$PROJECT_ROOT_PREFIX" ]]; then
    cargo_args+=(--project-root-prefix "$PROJECT_ROOT_PREFIX")
  fi
  cargo "${cargo_args[@]}"
}

echo "[2/2] Evaluating CHRONOS call graph (AST-only) against $SCIP_FULL ..."
run_eval "$OUTPUT" 0
echo "Wrote AST-only SCIP evaluation report to $OUTPUT"

if [[ "$WITH_SCIP" -eq 1 ]]; then
  OUT_BASE="${OUTPUT%.json}"
  SCIP_OUT="${OUT_BASE}-with-scip.json"
  echo "[2b/2] Evaluating CHRONOS call graph (AST+SCIP) against $SCIP_FULL ..."
  run_eval "$SCIP_OUT" 1
  echo "Wrote AST+SCIP evaluation report to $SCIP_OUT"
fi

if [[ "$KEEP_SCIP" -eq 0 && -f "$SCIP_FULL" ]]; then
  rm -f "$SCIP_FULL"
fi
