"""Fetch and pin the 6 external v2.0.0 benchmark & evaluation corpora.

Uses shallow partial clones (`--depth 250 --filter=blob:none`) pinned to exact SHAs
recorded in `corpora.lock.json` so benchmarks are reproducible across releases (ADR-006).
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
LOCK_FILE = HERE / "corpora.lock.json"
DEFAULT_DEST = Path(
    os.environ.get("CHRONOS_CORPORA_DIR", str(Path.home() / ".cache" / "chronos-v2-corpora"))
)

SOURCE_EXTS = {
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs",
    ".py", ".go", ".c", ".h", ".cpp", ".cc", ".cxx", ".hpp", ".java",
}
SKIP_DIRS = {
    ".git", ".chronos", "node_modules", "target", "dist", "build",
    "__pycache__", ".venv", "venv", ".mypy_cache", ".pytest_cache",
}


def run_git(args: list[str], cwd: Path | None = None) -> str:
    cmd = ["git"]
    if os.name == "nt":
        cmd.extend(["-c", "http.sslBackend=openssl"])
    cmd.extend(args)
    proc = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"git command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"stdout: {proc.stdout[-500:]}\nstderr: {proc.stderr[-500:]}"
        )
    return proc.stdout.strip()


def count_corpus_stats(root: Path) -> dict[str, int]:
    files = 0
    loc = 0
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
        for fname in filenames:
            ext = Path(fname).suffix.lower()
            if ext not in SOURCE_EXTS:
                continue
            fpath = Path(dirpath) / fname
            try:
                if fpath.is_symlink() or fpath.stat().st_size > 2 * 1024 * 1024:
                    continue
                with fpath.open("rb") as fh:
                    loc += fh.read().count(b"\n")
                files += 1
            except OSError:
                continue
    return {"source_files": files, "total_loc": loc}


def ensure_corpus(entry: dict[str, Any], dest_root: Path, depth: int) -> Path:
    name = entry["name"]
    url = entry["url"]
    commit = entry["commit"]
    target = dest_root / name

    if not target.exists():
        print(f"[fetch] Cloning {name} ({entry['repo']} @ {commit[:10]}) ...", flush=True)
        run_git([
            "clone",
            "--depth", str(depth),
            "--filter=blob:none",
            "--no-tags",
            url,
            str(target),
        ])

    head = run_git(["rev-parse", "HEAD"], cwd=target)
    if head != commit:
        print(f"[fetch] Checking out pinned SHA {commit[:10]} in {name} ...", flush=True)
        try:
            run_git(["checkout", "--force", commit], cwd=target)
        except RuntimeError:
            run_git(["fetch", "--depth", str(depth), "origin", commit], cwd=target)
            run_git(["checkout", "--force", commit], cwd=target)

    # Ensure clean working tree
    run_git(["reset", "--hard", commit], cwd=target)
    verified = run_git(["rev-parse", "HEAD"], cwd=target)
    if verified != commit:
        raise RuntimeError(f"{name}: expected HEAD {commit}, got {verified}")
    return target


def main() -> int:
    parser = argparse.ArgumentParser(description="Fetch pinned CHRONOS v2 benchmark corpora.")
    parser.add_argument("--dest", type=Path, default=DEFAULT_DEST, help="Destination root directory.")
    parser.add_argument("--only", type=str, default="", help="Comma-separated corpus names to fetch.")
    parser.add_argument("--stats", action="store_true", help="Count source files and LOC per corpus.")
    args = parser.parse_args()

    lock = json.loads(LOCK_FILE.read_text(encoding="utf-8"))
    depth = int(lock.get("clone_depth", 250))
    selected = {x.strip() for x in args.only.split(",") if x.strip()}

    args.dest.mkdir(parents=True, exist_ok=True)
    summary: list[dict[str, Any]] = []
    for entry in lock["corpora"]:
        if selected and entry["name"] not in selected:
            continue
        path = ensure_corpus(entry, args.dest, depth)
        item: dict[str, Any] = {
            "name": entry["name"],
            "commit": entry["commit"],
            "path": str(path),
        }
        if args.stats:
            item.update(count_corpus_stats(path))
            print(
                f"  -> {entry['name']}: {item['source_files']} source files, "
                f"{item['total_loc']:,} LOC @ {entry['commit'][:10]}",
                flush=True,
            )
        else:
            print(f"  -> {entry['name']} ready @ {entry['commit'][:10]}", flush=True)
        summary.append(item)

    if args.stats:
        print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
