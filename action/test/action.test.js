'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');
const test = require('node:test');

const download = require('../src/download');
const comment = require('../src/comment');
const sarifMod = require('../src/sarif');
const action = require('../src/index');

const ACTION_ROOT = path.resolve(__dirname, '..');

function makeSyntheticZip(entries) {
  // Minimal valid ZIP file with Central Directory & EOCD for Zip-Slip/symlink unit tests.
  const localParts = [];
  const cdParts = [];
  let offset = 0;

  for (const e of entries) {
    const nameBuf = Buffer.from(e.name, 'utf8');
    const dataBuf = Buffer.from(e.data || 'ok', 'utf8');
    const lfh = Buffer.alloc(30);
    lfh.writeUInt32LE(0x04034b50, 0);
    lfh.writeUInt16LE(20, 4);
    lfh.writeUInt32LE(dataBuf.length, 18);
    lfh.writeUInt32LE(dataBuf.length, 22);
    lfh.writeUInt16LE(nameBuf.length, 26);
    localParts.push(lfh, nameBuf, dataBuf);

    const cdfh = Buffer.alloc(46);
    cdfh.writeUInt32LE(0x02014b50, 0);
    cdfh.writeUInt16LE(0x0314, 4); // version made by Unix
    cdfh.writeUInt16LE(20, 6);
    cdfh.writeUInt32LE(dataBuf.length, 20);
    cdfh.writeUInt32LE(dataBuf.length, 24);
    cdfh.writeUInt16LE(nameBuf.length, 28);
    const mode = e.isSymlink ? 0o120777 : 0o100644;
    cdfh.writeUInt32LE((mode << 16) >>> 0, 38);
    cdfh.writeUInt32LE(offset, 42);
    cdParts.push(cdfh, nameBuf);

    offset += lfh.length + nameBuf.length + dataBuf.length;
  }

  const cdBuf = Buffer.concat(cdParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(cdBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);

  return Buffer.concat([...localParts, cdBuf, eocd]);
}

function sampleDiffPayload(overrides = {}) {
  return Object.assign(
    {
      tool_version: '1.10.0',
      workspace_root: '.',
      diff_spec: 'main...HEAD',
      min_cochange_pct: 60,
      changed_files: [],
      changed_symbols: [
        {
          symbol: 'calcPrice',
          file: 'src/pricing.ts',
          start_line: 12,
          end_line: 28,
          change_type: 'Modified',
          risk_level: 'HIGH',
          impact_score: 0.76,
          pagerank_score: 0.042,
          direct_callers: 3,
          transitive_callers: 9,
          contract_breaking: true,
          hot_path_affected: false,
        },
      ],
      affected_routes: ['POST /orders/:id/discount'],
      contract_breaks: [],
      missing_co_changes: [
        {
          changed_file: 'src/pricing.ts',
          partner_file: 'config/pricing.json',
          confidence_pct: 80,
          shared_commits: 6,
        },
      ],
      verification_surfaces: [
        {
          name: 'test_calc_price',
          file: 'tests/pricing.test.ts',
          line: 15,
          surface_kind: 'TestCase',
          hop_distance: 1,
        },
      ],
      findings: [],
      coverage: {
        completeness: 'Partial',
        resolved_calls: 24,
        external_calls: 5,
        unresolved_calls: 2,
      },
      residual_unknowns: ['2 dynamic calls unresolved'],
      summary: {
        overall_risk: 'High',
        overall_risk_label: 'HIGH',
        impact_score: 0.76,
        confidence_interval: [0.62, 0.9],
        pagerank_score: 0.042,
        direct_callers_count: 3,
        transitive_callers_count: 9,
        hot_path_affected: false,
        contract_breaking: true,
        fail_on: 'none',
        gate_blocked: false,
        exit_code: 0,
      },
    },
    overrides
  );
}

test('action.yml uses node24, has no skip-checksum input, and consumer README YAML <= 5 lines', () => {
  const yml = fs.readFileSync(path.join(ACTION_ROOT, 'action.yml'), 'utf8');
  assert.match(yml, /using:\s*'node24'/);
  assert.match(yml, /main:\s*'dist\/index\.js'/);
  assert.equal(yml.includes('skip-checksum'), false);
  assert.match(yml, /default:\s*'none'/);

  const readme = fs.readFileSync(path.join(ACTION_ROOT, 'README.md'), 'utf8');
  const m = /```yaml\r?\n([\s\S]*?)```/.exec(readme);
  assert.ok(m, 'action/README.md must include quickstart YAML snippet');
  const nonEmptyLines = m[1]
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
  assert.ok(
    nonEmptyLines.length <= 5,
    `Consumer YAML snippet must be <= 5 lines, got ${nonEmptyLines.length}`
  );
});

test('SHA-256 fail-closed mismatch aborts and deletes untrusted archive', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-sha-'));
  const file = path.join(tmp, 'chronos-linux-x64.tar.gz');
  fs.writeFileSync(file, 'tampered binary payload');
  const wrongSha = 'a'.repeat(64);

  assert.throws(
    () => download.verifySha256FailClosed(file, wrongSha),
    /SHA-256 mismatch \(fail-closed\)/
  );
  assert.equal(fs.existsSync(file), false, 'Untrusted archive must be deleted immediately');
  fs.rmSync(tmp, { recursive: true, force: true });
});

test('HTTPS-only redirect guard blocks downgrade and strips Authorization cross-origin', async () => {
  const seenHeaders = [];
  const mockFetch = async (url, init) => {
    seenHeaders.push({ url, headers: init.headers });
    if (url === 'https://github.com/ptai-eng/chronos-agent/releases/download/v1.10.0/f') {
      return {
        status: 302,
        ok: false,
        headers: new Headers({ location: 'https://objects.githubusercontent.com/blob/123' }),
      };
    }
    return {
      status: 200,
      ok: true,
      headers: new Headers(),
      arrayBuffer: async () => Buffer.from('verified-content'),
    };
  };

  const out = await download.fetchBytes(
    'https://github.com/ptai-eng/chronos-agent/releases/download/v1.10.0/f',
    { fetchImpl: mockFetch, headers: { Authorization: 'Bearer secret-token' } }
  );
  assert.equal(out.toString('utf8'), 'verified-content');
  assert.equal(seenHeaders.length, 2);
  assert.equal(seenHeaders[0].headers.Authorization, 'Bearer secret-token');
  assert.equal(seenHeaders[1].headers.Authorization, undefined);

  // HTTP downgrade redirect must be blocked
  await assert.rejects(
    () =>
      download.fetchBytes('https://github.com/download', {
        fetchImpl: async () => ({
          status: 302,
          ok: false,
          headers: new Headers({ location: 'http://evil.example/payload' }),
        }),
      }),
    /Blocked insecure redirect/
  );
});

test('Zip-Slip, absolute path, drive path, and symlink entries are rejected before extraction', () => {
  const dest = path.join(os.tmpdir(), 'chronos-safe-dest');
  assert.throws(
    () => download.validateArchiveEntryPath('../escape.sh', false, dest),
    /path traversal/
  );
  assert.throws(
    () => download.validateArchiveEntryPath('/etc/passwd', false, dest),
    /absolute path/
  );
  assert.throws(
    () => download.validateArchiveEntryPath('C:\\Windows\\evil.exe', false, dest),
    /absolute path/
  );
  assert.throws(
    () => download.validateArchiveEntryPath('chronos', true, dest),
    /symlink\/hardlink/
  );

  // Real ZIP buffer with traversal and symlink entries
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-zip-'));
  try {
    const badZip = path.join(tmp, 'slip.zip');
    fs.writeFileSync(badZip, makeSyntheticZip([{ name: '../../evil.exe', data: 'x' }]));
    assert.throws(
      () => download.extractArchiveSafely(badZip, path.join(tmp, 'out'), true),
      /path traversal/
    );

    const symZip = path.join(tmp, 'sym.zip');
    fs.writeFileSync(
      symZip,
      makeSyntheticZip([{ name: 'chronos', data: '/etc/passwd', isSymlink: true }])
    );
    assert.throws(
      () => download.extractArchiveSafely(symZip, path.join(tmp, 'out2'), true),
      /symlink\/hardlink/
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('Anti-poisoning cache key changes when SHA-256 changes & acquire rejects tampered server payload', async () => {
  const k1 = download.buildCacheKey('linux', 'x64', 'v1.10.0', '1'.repeat(64));
  const k2 = download.buildCacheKey('linux', 'x64', 'v1.10.0', '2'.repeat(64));
  assert.notEqual(k1, k2);
  assert.equal(k1, 'chronos-bin-linux-x64-v1.10.0-111111111111');

  const payload = Buffer.from('not-matching-tarball');
  const expectedSha = crypto.createHash('sha256').update('legit-tarball').digest('hex');

  const server = http.createServer((req, res) => {
    if (req.url === '/SHA256SUMS.txt') {
      res.writeHead(200);
      res.end(`${expectedSha}  chronos-linux-x64.tar.gz\n`);
      return;
    }
    res.writeHead(200);
    res.end(payload);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();
  const tmpCache = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-cache-'));
  try {
    await assert.rejects(
      () =>
        download.acquireChronosBinary({
          version: 'v1.10.0',
          platform: 'linux',
          arch: 'x64',
          baseUrl: `http://127.0.0.1:${port}`,
          cacheRoot: tmpCache,
          allowLoopbackHttp: true,
        }),
      /SHA-256 mismatch \(fail-closed\)/
    );
  } finally {
    server.close();
    fs.rmSync(tmpCache, { recursive: true, force: true });
  }
});

test('Version and SHA regexes block CLI flag and shell argument injection', () => {
  assert.throws(() => download.validateVersion('latest'), /Invalid version/);
  assert.throws(() => download.validateVersion('--upload-pack=evil'), /Invalid version/);
  assert.equal(download.validateVersion('v1.10.0'), 'v1.10.0');

  assert.throws(() => action.validateSha('--exec=evil', 'base'), /Invalid base SHA/);
  assert.throws(() => action.validateSha('HEAD; rm -rf /', 'head'), /Invalid head SHA/);
  assert.equal(action.validateSha('a'.repeat(40), 'base'), 'a'.repeat(40));
});

test('Sticky comment finder blocks comment-slot hijacking by non-bot users', () => {
  const attackerComment = {
    id: 101,
    user: { login: 'untrusted-contributor' },
    body: `${comment.COMMENT_MARKER}\nHijacked content`,
  };
  const botOtherComment = {
    id: 102,
    user: { login: 'github-actions[bot]' },
    body: 'Unrelated bot message',
  };
  const realBotSticky = {
    id: 103,
    user: { login: 'github-actions[bot]' },
    body: `${comment.COMMENT_MARKER}\n## CHRONOS report`,
  };

  assert.equal(comment.findBotStickyComment([attackerComment, botOtherComment]), null);
  assert.equal(
    comment.findBotStickyComment([attackerComment, botOtherComment, realBotSticky]).id,
    103
  );
});

test('Adversarial symbol/file Markdown + BiDi + backtick injection sanitized and capped < 60 KB', () => {
  const evil = 'bad|sym`\r\n[click](https://evil.test)\u202E<script>x</script>``end';
  const payload = sampleDiffPayload({
    changed_symbols: Array.from({ length: 15 }, (_, i) => ({
      symbol: i === 0 ? evil : `sym_${i}`,
      file: i === 0 ? `src/${evil}.ts` : `src/f_${i}.ts`,
      start_line: 10,
      end_line: 20,
      change_type: 'Modified',
      risk_level: 'HIGH',
      impact_score: 0.8,
      pagerank_score: 0.05,
      direct_callers: 2,
      transitive_callers: 4,
      contract_breaking: false,
    })),
  });

  const md = comment.renderPrComment(payload, { sarifUploaded: true, htmlArtifactName: 'art' });
  assert.ok(md.startsWith(comment.COMMENT_MARKER));
  assert.equal(md.includes('\u202E'), false, 'BiDi RLO must be stripped');
  assert.equal(md.includes('<script>'), false, 'Raw script tag must not break out of table');
  assert.ok(md.includes('<details>'), 'Overflow > 10 symbols should collapse in <details>');
  assert.ok(Buffer.byteLength(md, 'utf8') <= comment.MAX_COMMENT_BYTES);

  // Oversized payload > 60 KB gets safely truncated
  const giant = sampleDiffPayload({
    changed_symbols: Array.from({ length: 60 }, (_, i) => ({
      symbol: `sym_${i}_${'x'.repeat(1500)}`,
      file: `src/${'y'.repeat(500)}_${i}.ts`,
      start_line: 1,
      end_line: 2,
      risk_level: 'HIGH',
      impact_score: 0.7,
      direct_callers: 1,
      transitive_callers: 1,
      contract_breaking: false,
    })),
  });
  const capped = comment.renderPrComment(giant);
  assert.ok(Buffer.byteLength(capped, 'utf8') <= comment.MAX_COMMENT_BYTES);
  assert.match(capped, /Truncated to stay within GitHub 60 KB/);
});

test('Fork PR and HTTP 403 gracefully fall back to GITHUB_STEP_SUMMARY without failing build', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-run-'));
  const outFile = path.join(tmp, 'github_output.txt');
  const summaryFile = path.join(tmp, 'github_summary.md');
  const outDir = path.join(tmp, 'artifacts');
  fs.writeFileSync(outFile, '');
  fs.writeFileSync(summaryFile, '');

  const fakeExec = (_bin, args) => {
    const jsonOut = args[args.indexOf('--json-out') + 1];
    const mdOut = args[args.indexOf('--markdown-out') + 1];
    const sarifOut = args[args.indexOf('--sarif-out') + 1];
    const htmlOut = args[args.indexOf('--html-out') + 1];
    fs.writeFileSync(jsonOut, JSON.stringify(sampleDiffPayload()));
    fs.writeFileSync(mdOut, '# md');
    fs.writeFileSync(sarifOut, JSON.stringify({ version: '2.1.0', runs: [] }));
    fs.writeFileSync(htmlOut, '<!DOCTYPE html>');
  };

  try {
    // 1. Fork PR -> skips comment API, writes summary, does NOT fail
    const forkRes = await action.run({
      chronosBin: '/fake/chronos',
      skipGitHistory: true,
      outputDir: outDir,
      execImpl: fakeExec,
      artifactClient: { uploadArtifact: async () => ({ id: 1 }) },
      fetchImpl: async () => {
        throw new Error('Fork PR must not call write GitHub APIs');
      },
      event: {
        pull_request: {
          number: 7,
          title: 'UNTRUSTED_PR_TITLE_NEVER_ECHO',
          base: { sha: 'a'.repeat(40), repo: { full_name: 'ptai-eng/chronos-agent' } },
          head: { sha: 'b'.repeat(40), repo: { full_name: 'attacker/chronos-agent' } },
        },
      },
      env: {
        GITHUB_WORKSPACE: tmp,
        GITHUB_REPOSITORY: 'ptai-eng/chronos-agent',
        GITHUB_OUTPUT: outFile,
        GITHUB_STEP_SUMMARY: summaryFile,
        INPUT_VERSION: 'v1.10.0',
        'INPUT_FAIL-ON': 'none',
        'INPUT_GITHUB-TOKEN': 'ghs_fake',
      },
    });
    assert.equal(forkRes.wroteSummary, true);
    assert.equal(forkRes.gateBlocked, false);
    const summaryText = fs.readFileSync(summaryFile, 'utf8');
    assert.ok(summaryText.includes('CHRONOS 5D PR Blast-Radius'));
    assert.equal(summaryText.includes('UNTRUSTED_PR_TITLE_NEVER_ECHO'), false);

    // 2. Non-fork PR receiving HTTP 403 on Comment & SARIF -> graceful degradation to Step Summary
    const summaryFile2 = path.join(tmp, 'github_summary_403.md');
    fs.writeFileSync(summaryFile2, '');
    const res403 = await action.run({
      chronosBin: '/fake/chronos',
      skipGitHistory: true,
      outputDir: path.join(tmp, 'artifacts2'),
      execImpl: fakeExec,
      artifactClient: { uploadArtifact: async () => ({ id: 2 }) },
      fetchImpl: async () => ({
        status: 403,
        ok: false,
        text: async () => 'Resource not accessible by integration',
        json: async () => ({}),
      }),
      event: {
        pull_request: {
          number: 8,
          base: { sha: 'a'.repeat(40), repo: { full_name: 'ptai-eng/chronos-agent' } },
          head: { sha: 'b'.repeat(40), repo: { full_name: 'ptai-eng/chronos-agent' } },
        },
      },
      env: {
        GITHUB_WORKSPACE: tmp,
        GITHUB_REPOSITORY: 'ptai-eng/chronos-agent',
        GITHUB_OUTPUT: outFile,
        GITHUB_STEP_SUMMARY: summaryFile2,
        GITHUB_REF: 'refs/pull/8/merge',
        INPUT_VERSION: 'v1.10.0',
        'INPUT_FAIL-ON': 'none',
        'INPUT_GITHUB-TOKEN': 'ghs_readonly',
      },
    });
    assert.equal(res403.sarifUploaded, false);
    assert.equal(res403.wroteSummary, true);
    assert.ok(fs.readFileSync(summaryFile2, 'utf8').includes('CHRONOS 5D PR Blast-Radius'));

    // 3. Direct SARIF 404 degraded return
    const s404 = await sarifMod.uploadSarif({
      token: 'tok',
      owner: 'o',
      repo: 'r',
      commitSha: 'a'.repeat(40),
      ref: 'refs/pull/1/merge',
      sarifPath: path.join(outDir, 'chronos-diff.sarif'),
      fetchImpl: async () => ({ status: 404, ok: false, text: async () => 'Code scanning disabled' }),
    });
    assert.equal(s404.ok, false);
    assert.equal(s404.degraded, true);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('optional coverage-path and policy-config pass flags only when non-empty and block injection', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-opt-'));
  const jsonPath = path.join(tmp, 'diff.json');
  const mdPath = path.join(tmp, 'diff.md');
  const sarifPath = path.join(tmp, 'diff.sarif');
  const htmlPath = path.join(tmp, 'diff.html');
  const captured = [];

  const captureExec = (_bin, args) => {
    captured.push(args);
    fs.writeFileSync(jsonPath, JSON.stringify(sampleDiffPayload()));
    fs.writeFileSync(mdPath, '# md');
    fs.writeFileSync(sarifPath, JSON.stringify({ version: '2.1.0', runs: [] }));
    fs.writeFileSync(htmlPath, '<!DOCTYPE html>');
  };

  try {
    // Omitted (empty / whitespace) -> neither flag emitted
    action.invokeChronosDiff({
      binPath: '/fake/chronos',
      workspaceDir: tmp,
      failOn: 'none',
      minCochange: 60,
      coveragePath: '   ',
      policyConfig: '',
      jsonPath,
      markdownPath: mdPath,
      sarifPath,
      htmlPath,
      execImpl: captureExec,
    });
    assert.equal(captured[0].includes('--coverage'), false);
    assert.equal(captured[0].includes('--policy-config'), false);

    // Provided via run() env inputs -> both flags forwarded cleanly
    const outDir = path.join(tmp, 'out');
    await action.run({
      chronosBin: '/fake/chronos',
      skipGitHistory: true,
      outputDir: outDir,
      execImpl: (_bin, args) => {
        captured.push(args);
        fs.writeFileSync(args[args.indexOf('--json-out') + 1], JSON.stringify(sampleDiffPayload()));
        fs.writeFileSync(args[args.indexOf('--markdown-out') + 1], '# md');
        fs.writeFileSync(args[args.indexOf('--sarif-out') + 1], JSON.stringify({ version: '2.1.0', runs: [] }));
        fs.writeFileSync(args[args.indexOf('--html-out') + 1], '<!DOCTYPE html>');
      },
      artifactClient: { uploadArtifact: async () => ({ id: 3 }) },
      event: {},
      env: {
        GITHUB_WORKSPACE: tmp,
        INPUT_VERSION: 'v2.2.0',
        'INPUT_FAIL-ON': 'none',
        'INPUT_UPLOAD-SARIF': 'false',
        'INPUT_COMMENT': 'false',
        'INPUT_COVERAGE-PATH': 'coverage/lcov.info',
        'INPUT_POLICY-CONFIG': 'chronos.toml',
      },
    });
    assert.equal(captured[1][captured[1].indexOf('--coverage') + 1], 'coverage/lcov.info');
    assert.equal(captured[1][captured[1].indexOf('--policy-config') + 1], 'chronos.toml');

    // Leading '-' and control characters rejected
    assert.throws(
      () => action.validateOptionalPathInput('--evil-flag', 'coverage-path'),
      /must not start with '-'/
    );
    assert.throws(
      () => action.validateOptionalPathInput('a\nb', 'policy-config'),
      /control characters/
    );
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('dist/index.js bundle exists and matches fresh esbuild output byte-for-byte', () => {
  const committedDist = path.join(ACTION_ROOT, 'dist', 'index.js');
  assert.ok(fs.existsSync(committedDist), 'action/dist/index.js must be built and committed');

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-esbuild-'));
  const freshOut = path.join(tmpDir, 'index.js');
  const esbuildBin = path.join(
    ACTION_ROOT,
    'node_modules',
    '.bin',
    process.platform === 'win32' ? 'esbuild.cmd' : 'esbuild'
  );
  try {
    const esbuildArgs = [
      path.join(ACTION_ROOT, 'src', 'index.js'),
      '--bundle',
      '--minify',
      '--platform=node',
      '--target=node24',
      '--format=cjs',
      `--outfile=${freshOut}`,
    ];
    if (process.platform === 'win32') {
      execFileSync('cmd.exe', ['/c', esbuildBin, ...esbuildArgs], {
        cwd: ACTION_ROOT,
        stdio: 'pipe',
      });
    } else {
      execFileSync(esbuildBin, esbuildArgs, { cwd: ACTION_ROOT, stdio: 'pipe' });
    }
    const committedBuf = fs.readFileSync(committedDist, 'utf8').replace(/\r\n/g, '\n');
    const freshBuf = fs.readFileSync(freshOut, 'utf8').replace(/\r\n/g, '\n');
    assert.equal(
      committedBuf,
      freshBuf,
      'action/dist/index.js is stale — run `npm --prefix action run build`'
    );
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
