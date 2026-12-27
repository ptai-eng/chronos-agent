"""Verify release version parity across all release manifests and bundled action sources.

Checked surfaces: Cargo.toml, npm/chronos-mcp/package.json, chronos-vscode/package.json,
server.json, Dockerfile, action/action.yml, action/package.json, action/src/index.js,
and action/dist/index.js.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main() -> int:
    cargo_toml = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    m = re.search(r'^version\s*=\s*"([^"]+)"', cargo_toml, re.MULTILINE)
    if not m:
        print("ERROR: Could not find workspace version in Cargo.toml", file=sys.stderr)
        return 1
    cargo_ver = m.group(1)

    pkg = json.loads(
        (ROOT / "npm" / "chronos-mcp" / "package.json").read_text(encoding="utf-8")
    )
    vscode_pkg = json.loads(
        (ROOT / "chronos-vscode" / "package.json").read_text(encoding="utf-8")
    )
    srv = json.loads((ROOT / "server.json").read_text(encoding="utf-8"))
    dockerfile = (ROOT / "Dockerfile").read_text(encoding="utf-8")
    action_yml = (ROOT / "action" / "action.yml").read_text(encoding="utf-8")
    action_pkg = json.loads(
        (ROOT / "action" / "package.json").read_text(encoding="utf-8")
    )
    action_src = (ROOT / "action" / "src" / "index.js").read_text(encoding="utf-8")
    action_dist = (ROOT / "action" / "dist" / "index.js").read_text(encoding="utf-8")

    errors: list[str] = []
    if pkg.get("version") != cargo_ver:
        errors.append(
            f"npm/chronos-mcp/package.json version={pkg.get('version')} != Cargo.toml {cargo_ver}"
        )
    if vscode_pkg.get("version") != cargo_ver:
        errors.append(
            f"chronos-vscode/package.json version={vscode_pkg.get('version')} != Cargo.toml {cargo_ver}"
        )
    if srv.get("version") != cargo_ver:
        errors.append(
            f"server.json version={srv.get('version')} != Cargo.toml {cargo_ver}"
        )

    oci_id = (srv.get("packages") or [{}])[0].get("identifier", "")
    expected_suffix = f":{cargo_ver}"
    if not oci_id.endswith(expected_suffix):
        errors.append(
            f"server.json packages[0].identifier='{oci_id}' must end with '{expected_suffix}'"
        )

    dm = re.search(r"^ARG\s+CHRONOS_VERSION=v([^\s]+)", dockerfile, re.MULTILINE)
    docker_ver = dm.group(1) if dm else None
    if docker_ver != cargo_ver:
        errors.append(f"Dockerfile CHRONOS_VERSION=v{docker_ver} != v{cargo_ver}")

    am = re.search(
        r"^\s*version:\s*\r?\n(?:\s+(?:description|required):.*\r?\n)*\s+default:\s*['\"]?v([^\s'\"]+)['\"]?",
        action_yml,
        re.MULTILINE,
    )
    action_yml_ver = am.group(1) if am else None
    if action_yml_ver != cargo_ver:
        errors.append(
            f"action/action.yml default version=v{action_yml_ver} != v{cargo_ver}"
        )

    if action_pkg.get("version") != cargo_ver:
        errors.append(
            f"action/package.json version={action_pkg.get('version')} != Cargo.toml {cargo_ver}"
        )

    src_m = re.search(
        r"""getInput\(\s*['"]version['"]\s*,\s*[\w$]+\s*\)\s*\|\|\s*['"]v([^'"]+)['"]""",
        action_src,
    )
    action_src_ver = src_m.group(1) if src_m else None
    if action_src_ver != cargo_ver:
        errors.append(
            f"action/src/index.js fallback version=v{action_src_ver} != v{cargo_ver}"
        )

    dist_m = re.search(
        r"""\(\s*['"]version['"]\s*,\s*[\w$]+\s*\)\s*\|\|\s*['"]v([^'"]+)['"]""",
        action_dist,
    )
    action_dist_ver = dist_m.group(1) if dist_m else None
    if action_dist_ver != cargo_ver:
        errors.append(
            f"action/dist/index.js bundled fallback version=v{action_dist_ver} != v{cargo_ver} (run `npm run build` in action/)"
        )

    if errors:
        for e in errors:
            print(f"VERSION MISMATCH: {e}", file=sys.stderr)
        return 1

    print(
        f"version_sync_ok: Cargo.toml == npm/package.json == chronos-vscode/package.json == server.json == Dockerfile == action/action.yml == action/package.json == action/src/index.js == action/dist/index.js ({cargo_ver})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
