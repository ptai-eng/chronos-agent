'use strict';

const COMMENT_MARKER = '<!-- chronos-pr-blast-radius -->';
const BOT_LOGIN = 'github-actions[bot]';
const MAX_COMMENT_BYTES = 60_000;

const BIDI_AND_CONTROL_RE = /[\u0000-\u001f\u007f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;

/**
 * Strip CR/LF/NUL, control chars, and Unicode BiDi overrides/isolates.
 */
function stripBidiAndControls(input) {
  return String(input ?? '').replace(BIDI_AND_CONTROL_RE, '');
}

/**
 * Escape Markdown table & link metacharacters after stripping BiDi/control chars.
 */
function escapeMarkdownCell(input) {
  return stripBidiAndControls(input).replace(/([|\\`<>[\]()])/g, '\\$1');
}

/**
 * Dynamic backtick inline-code fence safe against embedded backticks, table pipes, and raw HTML tags.
 */
function safeInlineCode(input) {
  const clean = stripBidiAndControls(input)
    .replace(/\|/g, '\\|')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
  let maxRun = 0;
  let cur = 0;
  for (let i = 0; i < clean.length; i += 1) {
    if (clean[i] === '`') {
      cur += 1;
      if (cur > maxRun) maxRun = cur;
    } else {
      cur = 0;
    }
  }
  const fence = '`'.repeat(maxRun + 1);
  const needsPad = clean.startsWith('`') || clean.endsWith('`');
  return needsPad ? `${fence} ${clean} ${fence}` : `${fence}${clean}${fence}`;
}

function riskBadge(level) {
  switch (String(level || 'SAFE').toUpperCase()) {
    case 'CRITICAL':
      return '🔴 CRITICAL';
    case 'HIGH':
      return '🟠 HIGH';
    case 'MEDIUM':
      return '🟡 MEDIUM';
    default:
      return '🟢 SAFE';
  }
}

function renderSymbolRow(sym) {
  const name = safeInlineCode(sym.symbol);
  const loc = safeInlineCode(`${sym.file}:${Math.max(1, Number(sym.start_line) || 1)}`);
  const risk = escapeMarkdownCell(sym.risk_level || 'SAFE');
  const callers = `${Number(sym.direct_callers) || 0} / ${Number(sym.transitive_callers) || 0}`;
  const score = `${Math.round((Number(sym.impact_score) || 0) * 100)}%`;
  const brk = sym.contract_breaking ? '⚠️ YES' : 'no';
  return `| ${risk} | ${name} | ${loc} | ${callers} | ${score} | ${brk} |`;
}

/**
 * Render sanitized sticky PR comment Markdown (< 60 KB).
 * Intentionally never echoes untrusted PR title, PR body, or commit messages.
 */
function renderPrComment(payload, opts = {}) {
  const summary = payload.summary || {};
  const coverage = payload.coverage || {};
  const riskLabel = String(summary.overall_risk_label || 'SAFE').toUpperCase();
  const scorePct = Math.round((Number(summary.impact_score) || 0) * 100);
  const ciLow = Math.round((Number(summary.confidence_interval?.[0]) || 0) * 100);
  const ciHigh = Math.round((Number(summary.confidence_interval?.[1]) || 0) * 100);
  const gateText = summary.gate_blocked
    ? `❌ BLOCKED (\`fail-on: ${escapeMarkdownCell(summary.fail_on || 'high')}\`)`
    : `✅ PASS (\`fail-on: ${escapeMarkdownCell(summary.fail_on || 'none')}\`)`;

  const lines = [
    COMMENT_MARKER,
    `## ${riskBadge(riskLabel)} — CHRONOS 5D PR Blast-Radius`,
    '',
    `| Metric | Value |`,
    `| :--- | :--- |`,
    `| **Overall Risk** | **${escapeMarkdownCell(riskLabel)}** (${scorePct}% impact, 95% CI: ${ciLow}%–${ciHigh}%) |`,
    `| **PR Gate** | ${gateText} |`,
    `| **Callers Impacted** | ${Number(summary.direct_callers_count) || 0} direct / ${Number(summary.transitive_callers_count) || 0} transitive |`,
    `| **Contract Breaking** | ${summary.contract_breaking ? '⚠️ YES' : 'No'} |`,
    `| **Graph Coverage** | ${escapeMarkdownCell(coverage.completeness || 'Unknown')} (${Number(coverage.resolved_calls) || 0} resolved, ${Number(coverage.unresolved_calls) || 0} unresolved) |`,
    '',
  ];

  const changedSymbols = Array.isArray(payload.changed_symbols) ? payload.changed_symbols : [];
  if (changedSymbols.length > 0) {
    lines.push('### Top Affected Changed Symbols');
    lines.push('');
    lines.push('| Risk | Symbol | Location | Direct/Transitive | Impact | Contract Break |');
    lines.push('| :--- | :--- | :--- | :---: | :---: | :---: |');
    for (const sym of changedSymbols.slice(0, 10)) {
      lines.push(renderSymbolRow(sym));
    }
    if (changedSymbols.length > 10) {
      lines.push('');
      lines.push(`<details><summary>Show ${changedSymbols.length - 10} additional changed symbol(s)</summary>`);
      lines.push('');
      lines.push('| Risk | Symbol | Location | Direct/Transitive | Impact | Contract Break |');
      lines.push('| :--- | :--- | :--- | :---: | :---: | :---: |');
      for (const sym of changedSymbols.slice(10, 60)) {
        lines.push(renderSymbolRow(sym));
      }
      lines.push('');
      lines.push('</details>');
    }
    lines.push('');
  }

  const routes = Array.isArray(payload.affected_routes) ? payload.affected_routes : [];
  if (routes.length > 0) {
    lines.push('### Affected API Routes');
    lines.push('');
    for (const r of routes.slice(0, 15)) {
      lines.push(`- ${safeInlineCode(r)}`);
    }
    lines.push('');
  }

  const cochanges = Array.isArray(payload.missing_co_changes) ? payload.missing_co_changes : [];
  if (cochanges.length > 0) {
    lines.push(
      `### Missing Historical Co-Change Partners (>= ${Number(payload.min_cochange_pct) || 60}%)`
    );
    lines.push('');
    lines.push('| Changed File | Missing Partner | Coupling | Shared Commits |');
    lines.push('| :--- | :--- | :---: | :---: |');
    for (const cc of cochanges.slice(0, 15)) {
      lines.push(
        `| ${safeInlineCode(cc.changed_file)} | ${safeInlineCode(cc.partner_file)} | ${Number(cc.confidence_pct) || 0}% | ${Number(cc.shared_commits) || 0} |`
      );
    }
    lines.push('');
  }

  const surfaces = Array.isArray(payload.verification_surfaces) ? payload.verification_surfaces : [];
  if (surfaces.length > 0) {
    lines.push('### Minimal Verification Surfaces');
    lines.push('');
    for (const s of surfaces.slice(0, 10)) {
      lines.push(
        `- [${escapeMarkdownCell(s.surface_kind)}] ${safeInlineCode(s.name)} (${safeInlineCode(`${s.file}:${Math.max(1, Number(s.line) || 1)}`)}, ${Number(s.hop_distance) || 0} hop)`
      );
    }
    lines.push('');
  }

  const unknowns = Array.isArray(payload.residual_unknowns) ? payload.residual_unknowns : [];
  if (unknowns.length > 0 || opts.shallowWarning) {
    lines.push('> **Coverage & Uncertainty Caveats:**');
    if (opts.shallowWarning) {
      lines.push(`> - ${escapeMarkdownCell(opts.shallowWarning)}`);
    }
    for (const u of unknowns.slice(0, 5)) {
      lines.push(`> - ${escapeMarkdownCell(u)}`);
    }
    lines.push('');
  }

  const extras = [];
  if (opts.sarifUploaded) extras.push('SARIF 2.1.0 uploaded to **Code Scanning**');
  if (opts.htmlArtifactName) {
    extras.push(`Offline interactive HTML map uploaded in artifact ${safeInlineCode(opts.htmlArtifactName)}`);
  }
  if (extras.length > 0) {
    lines.push(`_${extras.join(' · ')}_`);
  }

  let body = lines.join('\n');
  if (Buffer.byteLength(body, 'utf8') > MAX_COMMENT_BYTES) {
    const suffix = '\n\n_(Truncated to stay within GitHub 60 KB comment limit. Download the HTML/JSON artifact for full details.)_';
    const budget = MAX_COMMENT_BYTES - Buffer.byteLength(suffix, 'utf8');
    while (Buffer.byteLength(body, 'utf8') > budget) {
      body = body.slice(0, Math.floor(body.length * 0.9));
    }
    body += suffix;
  }
  return body;
}

/**
 * Find ONLY a sticky comment owned by `github-actions[bot]` whose body begins with COMMENT_MARKER.
 * Prevents comment-slot hijacking by untrusted PR authors/commenters.
 */
function findBotStickyComment(comments) {
  if (!Array.isArray(comments)) return null;
  for (const c of comments) {
    if (
      c &&
      c.user &&
      c.user.login === BOT_LOGIN &&
      typeof c.body === 'string' &&
      c.body.startsWith(COMMENT_MARKER)
    ) {
      return c;
    }
  }
  return null;
}

async function upsertStickyComment({ apiUrl, token, owner, repo, prNumber, body, fetchImpl }) {
  const fetcher = fetchImpl || globalThis.fetch;
  const base = (apiUrl || 'https://api.github.com').replace(/\/+$/, '');
  const headers = {
    Authorization: `Bearer ${token}`,
    Accept: 'application/vnd.github+json',
    'X-GitHub-Api-Version': '2022-11-28',
    'User-Agent': 'chronos-action',
    'Content-Type': 'application/json',
  };

  let existing = null;
  for (let page = 1; page <= 5; page += 1) {
    const listUrl = `${base}/repos/${owner}/${repo}/issues/${prNumber}/comments?per_page=100&page=${page}`;
    const res = await fetcher(listUrl, { method: 'GET', headers });
    if (res.status === 403 || res.status === 404) {
      return { ok: false, status: res.status, forbidden: res.status === 403 };
    }
    if (!res.ok) {
      return { ok: false, status: res.status, forbidden: false };
    }
    const items = await res.json();
    existing = findBotStickyComment(items);
    if (existing || !Array.isArray(items) || items.length < 100) {
      break;
    }
  }

  if (existing && existing.id) {
    const patchUrl = `${base}/repos/${owner}/${repo}/issues/comments/${existing.id}`;
    const res = await fetcher(patchUrl, {
      method: 'PATCH',
      headers,
      body: JSON.stringify({ body }),
    });
    if (!res.ok) {
      return { ok: false, status: res.status, forbidden: res.status === 403 };
    }
    return { ok: true, action: 'updated', id: existing.id };
  }

  const postUrl = `${base}/repos/${owner}/${repo}/issues/${prNumber}/comments`;
  const res = await fetcher(postUrl, {
    method: 'POST',
    headers,
    body: JSON.stringify({ body }),
  });
  if (!res.ok) {
    return { ok: false, status: res.status, forbidden: res.status === 403 };
  }
  const created = await res.json().catch(() => ({}));
  return { ok: true, action: 'created', id: created.id || null };
}

module.exports = {
  COMMENT_MARKER,
  BOT_LOGIN,
  MAX_COMMENT_BYTES,
  stripBidiAndControls,
  escapeMarkdownCell,
  safeInlineCode,
  renderPrComment,
  findBotStickyComment,
  upsertStickyComment,
};
