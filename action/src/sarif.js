'use strict';

const fs = require('node:fs');
const zlib = require('node:zlib');

/**
 * Upload an OASIS SARIF 2.1.0 file to GitHub Code Scanning via REST API (gzip + base64).
 * Degrades gracefully on 403/404/422 (e.g., fork PRs or repos without Code Scanning enabled).
 */
async function uploadSarif({ apiUrl, token, owner, repo, commitSha, ref, sarifPath, fetchImpl }) {
  if (!token || !owner || !repo || !commitSha || !ref) {
    return { ok: false, status: 0, message: 'Missing GitHub context/token for SARIF upload' };
  }
  const raw = fs.readFileSync(sarifPath);
  const encoded = zlib.gzipSync(raw).toString('base64');
  const base = (apiUrl || 'https://api.github.com').replace(/\/+$/, '');
  const url = `${base}/repos/${owner}/${repo}/code-scanning/sarifs`;

  const fetcher = fetchImpl || globalThis.fetch;
  const res = await fetcher(url, {
    method: 'POST',
    headers: {
      Authorization: `Bearer ${token}`,
      Accept: 'application/vnd.github+json',
      'X-GitHub-Api-Version': '2022-11-28',
      'User-Agent': 'chronos-action',
      'Content-Type': 'application/json',
    },
    body: JSON.stringify({
      commit_sha: commitSha,
      ref,
      sarif: encoded,
      tool_name: 'CHRONOS-AGENT',
    }),
  });

  if (res.ok) {
    const data = await res.json().catch(() => ({}));
    return { ok: true, status: res.status, id: data.id || null };
  }

  const text = await res.text().catch(() => '');
  return {
    ok: false,
    status: res.status,
    degraded: res.status === 403 || res.status === 404 || res.status === 422,
    message: `SARIF upload skipped (HTTP ${res.status}): ${text.slice(0, 200)}`,
  };
}

module.exports = { uploadSarif };
