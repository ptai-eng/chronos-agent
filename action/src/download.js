'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

const VERSION_RE = /^v\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/;
const SHA256_RE = /^[0-9a-f]{64}$/;
const DEFAULT_REPO = 'ptai-eng/chronos-agent';

function validateVersion(version) {
  if (typeof version !== 'string' || !VERSION_RE.test(version)) {
    throw new Error(
      `Invalid version '${String(version)}'. Must match semantic tag format ^vX.Y.Z (e.g. v1.10.0).`
    );
  }
  return version;
}

function archiveNameForPlatform(platform = process.platform, arch = process.arch) {
  if (platform === 'linux' && arch === 'x64') {
    return { archive: 'chronos-linux-x64.tar.gz', binary: 'chronos', isZip: false };
  }
  if (platform === 'darwin' && arch === 'arm64') {
    return { archive: 'chronos-macos-arm64.tar.gz', binary: 'chronos', isZip: false };
  }
  if (platform === 'win32' && arch === 'x64') {
    return { archive: 'chronos-windows-x64.zip', binary: 'chronos.exe', isZip: true };
  }
  throw new Error(
    `Unsupported runner platform ${platform}/${arch}. Supported: linux/x64, darwin/arm64, win32/x64.`
  );
}

function isAllowedUrl(parsedUrl, allowLoopbackHttp) {
  if (parsedUrl.protocol === 'https:') {
    return true;
  }
  if (
    allowLoopbackHttp &&
    parsedUrl.protocol === 'http:' &&
    (parsedUrl.hostname === '127.0.0.1' || parsedUrl.hostname === 'localhost')
  ) {
    return true;
  }
  return false;
}

/**
 * Fetch raw bytes enforcing HTTPS-only redirects and stripping Authorization cross-origin.
 */
async function fetchBytes(urlStr, opts = {}) {
  const fetchImpl = opts.fetchImpl || globalThis.fetch;
  const maxRedirects = opts.maxRedirects ?? 5;
  const allowLoopbackHttp = Boolean(opts.allowLoopbackHttp);
  let currentUrl = new URL(urlStr);
  let headers = Object.assign({ 'User-Agent': 'chronos-action' }, opts.headers || {});

  for (let hop = 0; hop <= maxRedirects; hop += 1) {
    if (!isAllowedUrl(currentUrl, allowLoopbackHttp)) {
      throw new Error(`Blocked non-HTTPS URL: ${currentUrl.toString()}`);
    }
    const res = await fetchImpl(currentUrl.toString(), {
      method: 'GET',
      redirect: 'manual',
      headers,
    });
    if ([301, 302, 303, 307, 308].includes(res.status)) {
      const loc = res.headers.get('location');
      if (!loc) {
        throw new Error(`Redirect (${res.status}) missing Location header from ${currentUrl.origin}`);
      }
      const nextUrl = new URL(loc, currentUrl);
      if (!isAllowedUrl(nextUrl, allowLoopbackHttp)) {
        throw new Error(`Blocked insecure redirect to ${nextUrl.protocol}//${nextUrl.host}`);
      }
      if (nextUrl.origin !== currentUrl.origin) {
        const cleaned = {};
        for (const [k, v] of Object.entries(headers)) {
          if (k.toLowerCase() !== 'authorization') {
            cleaned[k] = v;
          }
        }
        headers = cleaned;
      }
      currentUrl = nextUrl;
      continue;
    }
    if (!res.ok) {
      throw new Error(`HTTP ${res.status} downloading ${currentUrl.toString()}`);
    }
    return Buffer.from(await res.arrayBuffer());
  }
  throw new Error(`Exceeded maximum redirects (${maxRedirects}) downloading ${urlStr}`);
}

/**
 * Parse SHA256SUMS.txt strictly for the requested archive filename (fail-closed).
 */
function parseChecksumLine(sumsText, archiveName) {
  const escaped = archiveName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`^([0-9a-f]{64})\\s+\\*?${escaped}$`);
  for (const rawLine of String(sumsText).split(/\r?\n/)) {
    const line = rawLine.trim();
    const match = re.exec(line);
    if (match) {
      return match[1];
    }
  }
  throw new Error(`Fail-closed checksum error: '${archiveName}' not found in SHA256SUMS.txt`);
}

function computeFileSha256(filePath) {
  const data = fs.readFileSync(filePath);
  return crypto.createHash('sha256').update(data).digest('hex');
}

/**
 * Constant-time SHA-256 verification. Deletes `filePath` immediately on mismatch.
 */
function verifySha256FailClosed(filePath, expectedHex) {
  if (!SHA256_RE.test(expectedHex)) {
    fs.rmSync(filePath, { force: true });
    throw new Error(`Invalid expected SHA-256 hex digest: '${expectedHex}'`);
  }
  const actualHex = computeFileSha256(filePath);
  const actualBuf = Buffer.from(actualHex, 'hex');
  const expectedBuf = Buffer.from(expectedHex, 'hex');
  if (actualBuf.length !== expectedBuf.length || !crypto.timingSafeEqual(actualBuf, expectedBuf)) {
    fs.rmSync(filePath, { force: true });
    throw new Error(
      `SHA-256 mismatch (fail-closed): expected ${expectedHex}, got ${actualHex}. Deleted untrusted archive.`
    );
  }
  return actualHex;
}

/**
 * Reject any Zip-Slip or Tar-Slip path traversal, absolute path, drive letter, or symlink/hardlink.
 */
function validateArchiveEntryPath(entryName, isLink, destDir) {
  if (isLink) {
    throw new Error(`Archive security violation: symlink/hardlink entry '${entryName}' rejected`);
  }
  if (typeof entryName !== 'string' || entryName.length === 0 || entryName.includes('\0')) {
    throw new Error(`Archive security violation: invalid entry name`);
  }
  if (entryName.startsWith('/') || entryName.startsWith('\\') || /^[A-Za-z]:/.test(entryName)) {
    throw new Error(`Archive security violation: absolute path '${entryName}' rejected`);
  }
  const normalized = entryName.replace(/\\/g, '/');
  const parts = normalized.split('/');
  if (parts.some((p) => p === '..')) {
    throw new Error(`Archive security violation: path traversal '${entryName}' rejected`);
  }
  const resolvedDest = path.resolve(destDir);
  const resolvedTarget = path.resolve(resolvedDest, normalized);
  if (resolvedTarget !== resolvedDest && !resolvedTarget.startsWith(resolvedDest + path.sep)) {
    throw new Error(`Archive security violation: entry '${entryName}' escapes destination directory`);
  }
}

/**
 * Pure-JS ZIP Central Directory parser detecting filenames and Unix symlink mode bits.
 */
function listZipEntries(zipBuf) {
  // Locate End of Central Directory (EOCD) signature 0x06054b50 from end of buffer.
  let eocdOffset = -1;
  const minOffset = Math.max(0, zipBuf.length - 65557);
  for (let i = zipBuf.length - 22; i >= minOffset; i -= 1) {
    if (zipBuf.readUInt32LE(i) === 0x06054b50) {
      eocdOffset = i;
      break;
    }
  }
  if (eocdOffset < 0) {
    throw new Error('Invalid ZIP archive: EOCD signature not found');
  }
  const cdSize = zipBuf.readUInt32LE(eocdOffset + 12);
  const cdOffset = zipBuf.readUInt32LE(eocdOffset + 16);
  const cdEnd = cdOffset + cdSize;
  if (cdEnd > zipBuf.length) {
    throw new Error('Invalid ZIP archive: central directory out of bounds');
  }

  const entries = [];
  let cursor = cdOffset;
  while (cursor < cdEnd) {
    if (cursor + 46 > zipBuf.length || zipBuf.readUInt32LE(cursor) !== 0x02014b50) {
      throw new Error('Invalid ZIP archive: malformed central directory entry');
    }
    const nameLen = zipBuf.readUInt16LE(cursor + 28);
    const extraLen = zipBuf.readUInt16LE(cursor + 30);
    const commentLen = zipBuf.readUInt16LE(cursor + 32);
    const externalAttr = zipBuf.readUInt32LE(cursor + 38);
    const nameStart = cursor + 46;
    const nameEnd = nameStart + nameLen;
    if (nameEnd > zipBuf.length) {
      throw new Error('Invalid ZIP archive: entry name out of bounds');
    }
    const name = zipBuf.subarray(nameStart, nameEnd).toString('utf8');
    const unixMode = (externalAttr >>> 16) & 0o170000;
    const isLink = unixMode === 0o120000;
    entries.push({ name, isLink });
    cursor = nameEnd + extraLen + commentLen;
  }
  return entries;
}

function listTarEntries(archivePath) {
  const verbose = execFileSync('tar', ['-tvzf', archivePath], {
    encoding: 'utf8',
    shell: false,
  });
  const names = execFileSync('tar', ['-tzf', archivePath], {
    encoding: 'utf8',
    shell: false,
  })
    .split(/\r?\n/)
    .filter((l) => l.length > 0);
  const verboseLines = verbose.split(/\r?\n/).filter((l) => l.length > 0);
  return names.map((name, idx) => {
    const vLine = verboseLines[idx] || '';
    const typeChar = vLine.charAt(0);
    const isLink = typeChar === 'l' || typeChar === 'h' || vLine.includes(' -> ');
    return { name, isLink };
  });
}

function extractArchiveSafely(archivePath, destDir, isZip) {
  const entries = isZip
    ? listZipEntries(fs.readFileSync(archivePath))
    : listTarEntries(archivePath);

  if (entries.length === 0) {
    throw new Error('Archive security violation: archive contains no entries');
  }
  for (const entry of entries) {
    validateArchiveEntryPath(entry.name, entry.isLink, destDir);
  }

  fs.mkdirSync(destDir, { recursive: true });
  if (isZip) {
    if (process.platform === 'win32') {
      execFileSync(
        'powershell.exe',
        [
          '-NoProfile',
          '-NonInteractive',
          '-Command',
          'Expand-Archive -LiteralPath $env:CHRONOS_ZIP -DestinationPath $env:CHRONOS_DEST -Force',
        ],
        {
          shell: false,
          env: Object.assign({}, process.env, {
            CHRONOS_ZIP: archivePath,
            CHRONOS_DEST: destDir,
          }),
        }
      );
    } else {
      execFileSync('unzip', ['-q', '-o', archivePath, '-d', destDir], { shell: false });
    }
  } else {
    execFileSync('tar', ['-xzf', archivePath, '-C', destDir], { shell: false });
  }
}

/**
 * Anti-poisoning cache key bound to the expected SHA-256 prefix from SHA256SUMS.txt.
 */
function buildCacheKey(platform, arch, version, expectedSha) {
  return `chronos-bin-${platform}-${arch}-${version}-${expectedSha.slice(0, 12)}`;
}

async function acquireChronosBinary(opts = {}) {
  const version = validateVersion(opts.version);
  const platform = opts.platform || process.platform;
  const arch = opts.arch || process.arch;
  const repo = opts.repo || DEFAULT_REPO;
  const { archive, binary, isZip } = archiveNameForPlatform(platform, arch);

  const baseUrl =
    opts.baseUrl || `https://github.com/${repo}/releases/download/${version}`;

  const sumsBytes = await fetchBytes(`${baseUrl}/SHA256SUMS.txt`, opts);
  const expectedSha = parseChecksumLine(sumsBytes.toString('utf8'), archive);

  const cacheRoot =
    opts.cacheRoot ||
    path.join(process.env.RUNNER_TOOL_CACHE || os.tmpdir(), 'chronos-action-cache');
  const cacheKey = buildCacheKey(platform, arch, version, expectedSha);
  const installDir = path.join(cacheRoot, cacheKey);
  const binaryPath = path.join(installDir, binary);
  const markerPath = path.join(installDir, '.verified-sha256');

  if (
    fs.existsSync(binaryPath) &&
    fs.existsSync(markerPath) &&
    fs.readFileSync(markerPath, 'utf8').trim() === expectedSha
  ) {
    return { binaryPath, cacheKey, expectedSha, cacheHit: true };
  }

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-dl-'));
  const archivePath = path.join(tmpDir, archive);
  try {
    const archiveBytes = await fetchBytes(`${baseUrl}/${archive}`, opts);
    fs.writeFileSync(archivePath, archiveBytes);
    verifySha256FailClosed(archivePath, expectedSha);

    const stagingDir = path.join(tmpDir, 'extracted');
    extractArchiveSafely(archivePath, stagingDir, isZip);

    const stagedBin = path.join(stagingDir, binary);
    if (!fs.existsSync(stagedBin)) {
      throw new Error(`Expected binary '${binary}' not found after extracting ${archive}`);
    }

    fs.mkdirSync(installDir, { recursive: true });
    fs.copyFileSync(stagedBin, binaryPath);
    if (platform !== 'win32') {
      fs.chmodSync(binaryPath, 0o755);
    }
    fs.writeFileSync(markerPath, expectedSha, 'utf8');
    return { binaryPath, cacheKey, expectedSha, cacheHit: false };
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}

module.exports = {
  VERSION_RE,
  SHA256_RE,
  validateVersion,
  archiveNameForPlatform,
  fetchBytes,
  parseChecksumLine,
  verifySha256FailClosed,
  validateArchiveEntryPath,
  listZipEntries,
  extractArchiveSafely,
  buildCacheKey,
  acquireChronosBinary,
};
