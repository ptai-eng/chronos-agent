# CHRONOS 5D PR Blast-Radius Action

Automated 5D pull-request blast-radius, `chronos.toml` architecture policy (`CHRONOS007`–`009`), and coverage-aware analysis powered by **CHRONOS-AGENT**: transitive caller impact, real `ModuleSignature` contract-break checks, missing Git `CO_CHANGES_WITH` partners, OASIS SARIF 2.1.0 Code Scanning alerts (`CHRONOS001`–`009`), and single-file offline HTML maps (`< 2 MB`).

## Quickstart (`<= 5` Lines)

```yaml
- uses: actions/checkout@v5
  with: { fetch-depth: 200 }
- uses: ptai-eng/chronos-action@v2
  with:
    fail-on: critical # none | medium | high | critical (default: none)
```

## Recommended Workflow Permissions

```yaml
on:
  pull_request:
    types: [opened, synchronize, reopened]

permissions:
  contents: read
  pull-requests: write     # sticky PR blast-radius comment (auto-falls back to Job Summary on fork PRs)
  security-events: write   # optional SARIF 2.1.0 Code Scanning upload (degrades gracefully on 403/404)
```

> **Security Note:** Always trigger this action on `pull_request` — never on `pull_request_target` with PR code checkout.

## Inputs

| Input | Default | Description |
| :--- | :--- | :--- |
| `version` | `v2.2.0` | Pinned CHRONOS-AGENT GitHub Release tag (`^vX.Y.Z`) |
| `fail-on` | `none` | Gate threshold: `none` (advisory), `medium`, `high`, or `critical` |
| `min-cochange` | `60` | Minimum Git co-change coupling percentage (`0`–`100`) |
| `upload-sarif` | `true` | Upload OASIS SARIF 2.1.0 to GitHub Code Scanning |
| `html-artifact` | `true` | Upload single-file offline HTML (`< 2 MB`), JSON, and SARIF artifact |
| `comment` | `true` | Upsert sticky PR blast-radius comment (`github-actions[bot]`-owned) |
| `working-directory` | `.` | Subdirectory inside the repository to analyze |
| `coverage-path` | `''` | Optional coverage report (`lcov`, `llvm-cov`, `cobertura`, `istanbul`) passed as `--coverage` |
| `policy-config` | `''` | Optional explicit `chronos.toml` path inside workspace passed as `--policy-config` |
| `github-token` | `${{ github.token }}` | Token used for PR comments and SARIF upload |

## Outputs

| Output | Description |
| :--- | :--- |
| `risk-level` | `SAFE` \| `MEDIUM` \| `HIGH` \| `CRITICAL` |
| `impact-score` | Normalized impact score (`0.0000`–`1.0000`) |
| `sarif-file` | Path to generated SARIF 2.1.0 report |
| `html-file` | Path to generated offline HTML report |
| `json-file` | Path to generated canonical JSON payload |

## Security Model

- **Bundled Node 24 Runtime:** Zero runtime `npm install`; `dist/index.js` is bundled with `esbuild`.
- **Fail-Closed Binary Verification:** Downloads `SHA256SUMS.txt` over HTTPS-only redirects (stripping `Authorization` headers cross-origin), compares digests with `crypto.timingSafeEqual`, checks every archive entry against Zip/Tar-Slip & symlink attacks prior to extraction, and deletes untrusted archives on any mismatch.
- **Anti-Poisoning Cache Key:** Tool cache directories are keyed by expected release SHA-256 prefix.
- **Fork PR & Injection Hardening:** Never interpolates untrusted inputs into a shell (`execFile`, `shell: false`), validates 40-char commit SHAs, sanitizes BiDi/Markdown metacharacters, ignores non-bot comments to prevent comment-slot hijacking, and gracefully degrades to `$GITHUB_STEP_SUMMARY` on fork PRs or HTTP `403`.
