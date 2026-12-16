#!/usr/bin/env bash
set -euo pipefail

WORKSPACE="."
OUTPUT="benchmarks/eval/baseline-v1.8.2.json"
SCIP_PATH="index.scip"
BUILD_PROFILE="release"
KEEP_SCIP=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --workspace) WORKSPACE="$2"; shift 2 ;;
    --output) OUTPUT="$2"; shift 2 ;;
    --scip) SCIP_PATH="$2"; shift 2 ;;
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

echo "[1/2] Generating SCIP index via rust-analyzer in $WORKSPACE_ABS ..."
rust-analyzer scip "$WORKSPACE_ABS" --output "$SCIP_FULL"

echo "[2/2] Evaluating CHRONOS call graph against $SCIP_FULL ..."
if [[ "$BUILD_PROFILE" == "release" ]]; then
  cargo run --bin chronos-eval --release -- --workspace "$WORKSPACE_ABS" --scip "$SCIP_FULL" --json "$OUTPUT"
else
  cargo run --bin chronos-eval -- --workspace "$WORKSPACE_ABS" --scip "$SCIP_FULL" --json "$OUTPUT"
fi

if [[ "$KEEP_SCIP" -eq 0 && -f "$SCIP_FULL" ]]; then
  rm -f "$SCIP_FULL"
fi

echo "Wrote SCIP evaluation report to $OUTPUT"
