"use strict";

const { spawn, execFileSync } = require("node:child_process");
const crypto = require("node:crypto");
const fs = require("node:fs");
const https = require("node:https");
const os = require("node:os");
const path = require("node:path");

const pkg = require("../package.json");
const REPO = "ptai-eng/chronos-agent";
const SHA256_HEX_RE = /^[0-9a-fA-F]{64}$/;
const REQUEST_TIMEOUT_MS = 60_000;

function resolvePlatformAsset(platform = process.platform, arch = process.arch) {
  const key = `${platform}:${arch}`;
  switch (key) {
    case "win32:x64":
      return { archive: "chronos-windows-x64.zip", ext: ".exe", kind: "zip" };
    case "linux:x64":
      return { archive: "chronos-linux-x64.tar.gz", ext: "", kind: "tgz" };
    case "darwin:arm64":
      return { archive: "chronos-macos-arm64.tar.gz", ext: "", kind: "tgz" };
    default:
      throw new Error(
        `Unsupported platform '${key}'. Prebuilt archives support win32-x64, linux-x64, and darwin-arm64. Build from source with: cargo build --release`
      );
  }
}

function resolveCacheRoot() {
  if (process.env.CHRONOS_CACHE_DIR && process.env.CHRONOS_CACHE_DIR.trim() !== "") {
    return process.env.CHRONOS_CACHE_DIR.trim();
  }
  return path.join(os.homedir(), ".cache", "chronos-agent");
}

function parseSha256Sums(text) {
  const sums = new Map();
  for (const rawLine of String(text).split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
    if (!match) {
      continue;
    }
    const digest = match[1].toLowerCase();
    const normalized = match[2].trim().replace(/\\/g, "/");
    const filename = path.posix.basename(normalized);
    if (filename) {
      sums.set(filename, digest);
    }
  }
  return sums;
}

function sha256File(filePath) {
  const buf = fs.readFileSync(filePath);
  return crypto.createHash("sha256").update(buf).digest("hex");
}

function verifyFileSha256(filePath, expectedHex) {
  const cleaned = String(expectedHex || "").trim();
  if (!SHA256_HEX_RE.test(cleaned)) {
    return false;
  }
  const actual = Buffer.from(sha256File(filePath), "hex");
  const expected = Buffer.from(cleaned.toLowerCase(), "hex");
  if (actual.length !== expected.length) {
    return false;
  }
  return crypto.timingSafeEqual(actual, expected);
}

function assertHttpsUrl(url) {
  const parsed = new URL(url);
  if (parsed.protocol !== "https:") {
    throw new Error(`Refusing non-HTTPS download URL: ${url}`);
  }
  return parsed;
}

function downloadText(url, redirectsLeft = 6) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = assertHttpsUrl(url);
    } catch (err) {
      reject(err);
      return;
    }
    const req = https.get(
      parsed,
      { headers: { "User-Agent": `chronos-mcp-npx/${pkg.version}` }, timeout: REQUEST_TIMEOUT_MS },
      (res) => {
        if (
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location &&
          redirectsLeft > 0
        ) {
          res.resume();
          const nextUrl = new URL(res.headers.location, parsed).toString();
          downloadText(nextUrl, redirectsLeft - 1).then(resolve, reject);
          return;
        }
        if (res.statusCode !== 200) {
          res.resume();
          reject(new Error(`HTTP ${res.statusCode} while downloading ${url}`));
          return;
        }
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
        res.on("error", reject);
      }
    );
    req.on("timeout", () => req.destroy(new Error(`Timed out downloading ${url}`)));
    req.on("error", reject);
  });
}

function downloadFile(url, destPath, redirectsLeft = 6) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = assertHttpsUrl(url);
    } catch (err) {
      reject(err);
      return;
    }
    const req = https.get(
      parsed,
      { headers: { "User-Agent": `chronos-mcp-npx/${pkg.version}` }, timeout: REQUEST_TIMEOUT_MS },
      (res) => {
        if (
          res.statusCode >= 300 &&
          res.statusCode < 400 &&
          res.headers.location &&
          redirectsLeft > 0
        ) {
          res.resume();
          const nextUrl = new URL(res.headers.location, parsed).toString();
          downloadFile(nextUrl, destPath, redirectsLeft - 1).then(resolve, reject);
          return;
        }
        if (res.statusCode !== 200) {
          res.resume();
          reject(new Error(`HTTP ${res.statusCode} while downloading ${url}`));
          return;
        }
        const file = fs.createWriteStream(destPath);
        res.pipe(file);
        file.on("finish", () => file.close(resolve));
        file.on("error", (err) => {
          fs.rmSync(destPath, { force: true });
          reject(err);
        });
      }
    );
    req.on("timeout", () => {
      fs.rmSync(destPath, { force: true });
      req.destroy(new Error(`Timed out downloading ${url}`));
    });
    req.on("error", (err) => {
      fs.rmSync(destPath, { force: true });
      reject(err);
    });
  });
}

async function verifyArchiveIntegrity(archivePath, archiveName, versionTag, options = {}) {
  const env = options.env || process.env;
  const warn = options.warn || ((msg) => console.error(msg));
  if (env.CHRONOS_SKIP_CHECKSUM === "1") {
    warn(
      `[chronos-mcp] WARNING: CHRONOS_SKIP_CHECKSUM=1 is set; skipping SHA-256 verification for ${archiveName} (${versionTag}).`
    );
    return { skipped: true };
  }

  const sumsUrl = `https://github.com/${REPO}/releases/download/${versionTag}/SHA256SUMS.txt`;
  const fetchSumsText = options.fetchSumsText || (() => downloadText(sumsUrl));
  let sumsText;
  try {
    sumsText = await fetchSumsText(sumsUrl);
  } catch (err) {
    fs.rmSync(archivePath, { force: true });
    throw new Error(
      `Failed to fetch SHA256SUMS.txt for ${versionTag}: ${err.message}. Set CHRONOS_SKIP_CHECKSUM=1 only for trusted internal mirrors.`
    );
  }

  const sums = parseSha256Sums(sumsText);
  const expected = sums.get(archiveName);
  if (!expected) {
    fs.rmSync(archivePath, { force: true });
    throw new Error(`Checksum for '${archiveName}' missing in SHA256SUMS.txt (${versionTag}).`);
  }

  if (!verifyFileSha256(archivePath, expected)) {
    const actual = sha256File(archivePath);
    fs.rmSync(archivePath, { force: true });
    throw new Error(
      `SHA-256 mismatch for ${archiveName}: expected ${expected}, got ${actual}. Refusing to extract archive.`
    );
  }

  return { skipped: false, sha256: expected };
}

function extractArchive(archivePath, destDir, kind) {
  fs.mkdirSync(destDir, { recursive: true });
  if (kind === "zip") {
    execFileSync(
      "powershell.exe",
      [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Expand-Archive -LiteralPath $env:CHRONOS_ZIP_SRC -DestinationPath $env:CHRONOS_ZIP_DST -Force",
      ],
      {
        stdio: "ignore",
        env: {
          ...process.env,
          CHRONOS_ZIP_SRC: archivePath,
          CHRONOS_ZIP_DST: destDir,
        },
      }
    );
  } else {
    execFileSync("tar", ["-xzf", archivePath, "-C", destDir], { stdio: "ignore" });
  }
}

async function ensureBinary(binaryBaseName) {
  const versionTag = process.env.CHRONOS_VERSION || `v${pkg.version}`;
  const asset = resolvePlatformAsset();
  const installDir = path.join(
    resolveCacheRoot(),
    `${versionTag}-${process.platform}-${process.arch}`
  );
  const targetExe = path.join(installDir, `${binaryBaseName}${asset.ext}`);

  if (fs.existsSync(targetExe)) {
    return targetExe;
  }

  fs.mkdirSync(path.dirname(installDir), { recursive: true });
  const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), "chronos-npx-"));
  try {
    const archivePath = path.join(stageDir, asset.archive);
    const extractDir = path.join(stageDir, "bin");
    const downloadUrl = `https://github.com/${REPO}/releases/download/${versionTag}/${asset.archive}`;
    await downloadFile(downloadUrl, archivePath);
    await verifyArchiveIntegrity(archivePath, asset.archive, versionTag);
    extractArchive(archivePath, extractDir, asset.kind);

    if (!fs.existsSync(path.join(extractDir, `${binaryBaseName}${asset.ext}`))) {
      throw new Error(`Expected binary ${binaryBaseName}${asset.ext} missing after extraction.`);
    }

    // Atomic move into final cache dir (tolerant of concurrent invocations)
    if (!fs.existsSync(installDir)) {
      fs.renameSync(extractDir, installDir);
    }

    if (process.platform !== "win32") {
      for (const bin of ["chronos", "chronos-mcp"]) {
        const p = path.join(installDir, bin);
        if (fs.existsSync(p)) {
          fs.chmodSync(p, 0o755);
        }
      }
    }
    return targetExe;
  } finally {
    fs.rmSync(stageDir, { recursive: true, force: true });
  }
}

async function runBinary(binaryBaseName, args) {
  const exePath = await ensureBinary(binaryBaseName);
  const child = spawn(exePath, args, { stdio: "inherit" });
  child.on("error", (err) => {
    console.error(`[chronos-mcp] Failed to launch '${exePath}': ${err.message}`);
    process.exit(1);
  });
  for (const sig of ["SIGINT", "SIGTERM"]) {
    process.on(sig, () => {
      if (!child.killed) child.kill(sig);
    });
  }
  child.on("exit", (code, signal) => {
    if (signal) {
      process.kill(process.pid, signal);
    } else {
      process.exit(code ?? 0);
    }
  });
}

module.exports = {
  ensureBinary,
  runBinary,
  resolvePlatformAsset,
  parseSha256Sums,
  sha256File,
  verifyFileSha256,
  verifyArchiveIntegrity,
};
