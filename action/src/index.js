'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const { DefaultArtifactClient } = require('@actions/artifact');

const { acquireChronosBinary, validateVersion } = require('./download');
const { renderPrComment, upsertStickyComment } = require('./comment');
const { uploadSarif } = require('./sarif');

const SHA_RE = /^[0-9a-f]{40}$/i;
const VALID_FAIL_ON = new Set(['none', 'medium', 'high', 'critical']);
const ARTIFACT_NAME = 'chronos-blast-radius-report';

function escapeCmdValue(val) {
  return String(val ?? '')
    .replace(/%/g, '%25')
    .replace(/\r/g, '%0D')
    .replace(/\n/g, '%0A');
}

function logWarning(msg) {
  process.stdout.write(`::warning::${escapeCmdValue(msg)}\n`);
}

function logNotice(msg) {
  process.stdout.write(`::notice::${escapeCmdValue(msg)}\n`);
}

function getInput(name, env = process.env) {
  const key = `INPUT_${name.replace(/ /g, '_').toUpperCase()}`;
  return (env[key] ?? '').trim();
}

function parseBool(raw, fallback) {
  if (!raw) return fallback;
  return raw.toLowerCase() === 'true';
}

function setOutput(name, value, env = process.env) {
  const outFile = env.GITHUB_OUTPUT;
  if (!outFile) return;
  const delim = `ghadelim_${Date.now()}_${Math.random().toString(16).slice(2)}`;
  fs.appendFileSync(outFile, `${name}<<${delim}\n${String(value ?? '')}\n${delim}\n`, 'utf8');
}

function appendStepSummary(markdown, env = process.env) {
  const summaryFile = env.GITHUB_STEP_SUMMARY;
  if (!summaryFile) return false;
  fs.appendFileSync(summaryFile, `${markdown}\n`, 'utf8');
  return true;
}

function validateSha(sha, label) {
  if (typeof sha !== 'string' || !SHA_RE.test(sha)) {
    throw new Error(`Invalid ${label} SHA '${String(sha)}': expected 40-char hex commit SHA.`);
  }
  return sha;
}

function validateFailOn(raw) {
  const val = (raw || 'none').toLowerCase();
  if (!VALID_FAIL_ON.has(val)) {
    throw new Error(`Invalid fail-on '${raw}'. Expected one of: none, medium, high, critical.`);
  }
  return val;
}

function validateMinCochange(raw) {
  const parsed = Number.parseInt(raw || '60', 10);
  if (!Number.isInteger(parsed) || parsed < 0 || parsed > 100) {
    throw new Error(`Invalid min-cochange '${raw}'. Expected an integer between 0 and 100.`);
  }
  return parsed;
}

function validateOptionalPathInput(raw, label) {
  const val = String(raw ?? '').trim();
  if (!val) return '';
  if (/[\0\r\n]/.test(val)) {
    throw new Error(`Invalid ${label}: contains control characters.`);
  }
  if (val.startsWith('-')) {
    throw new Error(`Invalid ${label} '${val}': path must not start with '-'.`);
  }
  return val;
}

function loadEventPayload(env = process.env) {
  if (!env.GITHUB_EVENT_PATH || !fs.existsSync(env.GITHUB_EVENT_PATH)) {
    return {};
  }
  return JSON.parse(fs.readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
}

function detectForkPr(event, env = process.env) {
  const pr = event.pull_request;
  if (!pr) return false;
  const headRepo = pr.head && pr.head.repo && pr.head.repo.full_name;
  const baseRepo = (pr.base && pr.base.repo && pr.base.repo.full_name) || env.GITHUB_REPOSITORY;
  if (!headRepo) return true;
  return Boolean(baseRepo && headRepo.toLowerCase() !== baseRepo.toLowerCase());
}

function ensureGitHistory(cwd, baseSha) {
  let shallowWarning = null;
  try {
    const isShallow = execFileSync('git', ['rev-parse', '--is-shallow-repository'], {
      cwd,
      encoding: 'utf8',
      shell: false,
    }).trim();
    if (isShallow === 'true' && baseSha && SHA_RE.test(baseSha)) {
      try {
        execFileSync('git', ['fetch', '--no-tags', '--depth=200', 'origin', baseSha], {
          cwd,
          stdio: 'pipe',
          shell: false,
        });
      } catch {
        // Non-fatal: chronos diff has built-in shallow fallback + residual_unknowns
      }
    }
    const countRaw = execFileSync('git', ['rev-list', '--count', 'HEAD'], {
      cwd,
      encoding: 'utf8',
      shell: false,
    }).trim();
    const commitCount = Number.parseInt(countRaw, 10);
    if (Number.isInteger(commitCount) && commitCount < 50) {
      shallowWarning = `Git history contains only ${commitCount} commit(s); use actions/checkout@v5 with fetch-depth: 200 for full CO_CHANGES_WITH coupling.`;
    }
  } catch {
    // Ignore when git metadata is unavailable
  }
  return shallowWarning;
}

function invokeChronosDiff({
  binPath,
  workspaceDir,
  baseSha,
  headSha,
  failOn,
  minCochange,
  coveragePath,
  policyConfig,
  jsonPath,
  markdownPath,
  sarifPath,
  htmlPath,
  execImpl,
}) {
  const args = [
    '--workspace',
    workspaceDir,
    'diff',
    '--format',
    'json',
    '--json-out',
    jsonPath,
    '--markdown-out',
    markdownPath,
    '--sarif-out',
    sarifPath,
    '--html-out',
    htmlPath,
    '--min-cochange',
    String(minCochange),
  ];

  const safeCoverage = validateOptionalPathInput(coveragePath, 'coverage-path');
  if (safeCoverage) {
    args.push('--coverage', safeCoverage);
  }
  const safePolicy = validateOptionalPathInput(policyConfig, 'policy-config');
  if (safePolicy) {
    args.push('--policy-config', safePolicy);
  }

  if (baseSha && headSha) {
    args.push('--base', validateSha(baseSha, 'base'), '--head', validateSha(headSha, 'head'));
  } else {
    args.push('--range', 'HEAD~1...HEAD');
  }

  if (failOn !== 'none') {
    args.push('--ci', '--fail-on', failOn);
  }

  const runner = execImpl || execFileSync;
  try {
    runner(binPath, args, { cwd: workspaceDir, encoding: 'utf8', shell: false, stdio: 'pipe' });
    return 0;
  } catch (err) {
    if (typeof err.status === 'number' && err.status === 1 && fs.existsSync(jsonPath)) {
      return 1;
    }
    const stderr = err.stderr ? String(err.stderr) : err.message;
    throw new Error(`chronos diff failed (exit ${err.status ?? 'unknown'}): ${stderr}`);
  }
}

async function run(deps = {}) {
  const env = deps.env || process.env;
  const version = validateVersion(getInput('version', env) || 'v2.2.0');
  const failOn = validateFailOn(getInput('fail-on', env) || 'none');
  const minCochange = validateMinCochange(getInput('min-cochange', env) || '60');
  const wantSarif = parseBool(getInput('upload-sarif', env), true);
  const wantArtifact = parseBool(getInput('html-artifact', env), true);
  const wantComment = parseBool(getInput('comment', env), true);
  const workDirInput = getInput('working-directory', env) || '.';
  const coveragePath = validateOptionalPathInput(getInput('coverage-path', env), 'coverage-path');
  const policyConfig = validateOptionalPathInput(getInput('policy-config', env), 'policy-config');
  const token = getInput('github-token', env) || env.GITHUB_TOKEN || '';

  const workspaceRoot = path.resolve(env.GITHUB_WORKSPACE || process.cwd());
  const targetDir = path.resolve(workspaceRoot, workDirInput);
  if (targetDir !== workspaceRoot && !targetDir.startsWith(workspaceRoot + path.sep)) {
    throw new Error(`working-directory '${workDirInput}' escapes GITHUB_WORKSPACE`);
  }

  const event = deps.event || loadEventPayload(env);
  const pr = event.pull_request || null;
  const isFork = detectForkPr(event, env);
  const [owner = '', repo = ''] = String(env.GITHUB_REPOSITORY || '').split('/');

  let baseSha = null;
  let headSha = null;
  if (pr && pr.base && pr.head) {
    baseSha = validateSha(pr.base.sha, 'pull_request.base.sha');
    headSha = validateSha(pr.head.sha, 'pull_request.head.sha');
  }

  const shallowWarning = deps.skipGitHistory
    ? null
    : ensureGitHistory(targetDir, baseSha);

  const binPath = deps.chronosBin
    ? deps.chronosBin
    : (await acquireChronosBinary({ version, fetchImpl: deps.fetchImpl })).binaryPath;

  const outDir = deps.outputDir || fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-pr-out-'));
  fs.mkdirSync(outDir, { recursive: true });
  const jsonPath = path.join(outDir, 'chronos-diff.json');
  const markdownPath = path.join(outDir, 'chronos-diff.md');
  const sarifPath = path.join(outDir, 'chronos-diff.sarif');
  const htmlPath = path.join(outDir, 'chronos-blast-radius.html');

  const diffExitCode = invokeChronosDiff({
    binPath,
    workspaceDir: targetDir,
    baseSha,
    headSha,
    failOn,
    minCochange,
    coveragePath,
    policyConfig,
    jsonPath,
    markdownPath,
    sarifPath,
    htmlPath,
    execImpl: deps.execImpl,
  });

  const payload = JSON.parse(fs.readFileSync(jsonPath, 'utf8'));
  const riskLevel = String(payload.summary?.overall_risk_label || 'SAFE');
  const impactScore = String((Number(payload.summary?.impact_score) || 0).toFixed(4));

  setOutput('risk-level', riskLevel, env);
  setOutput('impact-score', impactScore, env);
  setOutput('sarif-file', sarifPath, env);
  setOutput('html-file', htmlPath, env);
  setOutput('json-file', jsonPath, env);

  // Upload SARIF to GitHub Code Scanning (degrade gracefully on fork PR or 403/404)
  let sarifUploaded = false;
  if (wantSarif && fs.existsSync(sarifPath)) {
    if (isFork) {
      logNotice('Fork PR detected: skipping Code Scanning SARIF upload (available in workflow artifact).');
    } else if (token && owner && repo) {
      const commitSha = headSha || env.GITHUB_SHA || '';
      const ref = env.GITHUB_REF || (pr ? `refs/pull/${pr.number}/merge` : '');
      const sarifRes = await uploadSarif({
        apiUrl: env.GITHUB_API_URL,
        token,
        owner,
        repo,
        commitSha,
        ref,
        sarifPath,
        fetchImpl: deps.fetchImpl,
      });
      if (sarifRes.ok) {
        sarifUploaded = true;
      } else {
        logWarning(sarifRes.message || `SARIF upload returned HTTP ${sarifRes.status}`);
      }
    }
  }

  // Upload HTML + JSON + SARIF artifact
  let uploadedArtifactName = null;
  if (wantArtifact) {
    try {
      const files = [htmlPath, jsonPath, sarifPath].filter((f) => fs.existsSync(f));
      if (files.length > 0) {
        const artifactClient = deps.artifactClient || new DefaultArtifactClient();
        await artifactClient.uploadArtifact(ARTIFACT_NAME, files, outDir);
        uploadedArtifactName = ARTIFACT_NAME;
      }
    } catch (err) {
      logWarning(`Workflow artifact upload skipped: ${err.message}`);
    }
  }

  const commentBody = renderPrComment(payload, {
    shallowWarning,
    sarifUploaded,
    htmlArtifactName: uploadedArtifactName,
  });

  // Always write concise Step Summary on fork PRs or non-PR runs; also fallback on 403
  let wroteSummary = false;
  if (wantComment && pr && pr.number && token && owner && repo && !isFork) {
    const res = await upsertStickyComment({
      apiUrl: env.GITHUB_API_URL,
      token,
      owner,
      repo,
      prNumber: pr.number,
      body: commentBody,
      fetchImpl: deps.fetchImpl,
    });
    if (!res.ok) {
      logWarning(
        `Could not post PR comment (HTTP ${res.status}); falling back to GITHUB_STEP_SUMMARY.`
      );
      wroteSummary = appendStepSummary(commentBody, env);
    }
  } else if (wantComment) {
    if (isFork) {
      logNotice('Fork PR detected (read-only token): writing full report to GITHUB_STEP_SUMMARY.');
    }
    wroteSummary = appendStepSummary(commentBody, env);
  }

  if (failOn !== 'none' && diffExitCode === 1) {
    process.exitCode = 1;
  }

  return {
    riskLevel,
    impactScore,
    diffExitCode,
    sarifUploaded,
    wroteSummary,
    gateBlocked: failOn !== 'none' && diffExitCode === 1,
    files: { jsonPath, markdownPath, sarifPath, htmlPath },
  };
}

if (require.main === module) {
  run().catch((err) => {
    process.stdout.write(`::error::${escapeCmdValue(err.message)}\n`);
    process.exitCode = 1;
  });
}

module.exports = {
  run,
  validateSha,
  validateFailOn,
  validateMinCochange,
  validateOptionalPathInput,
  detectForkPr,
  invokeChronosDiff,
};
