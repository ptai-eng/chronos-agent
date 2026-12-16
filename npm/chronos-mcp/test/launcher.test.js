"use strict";

const assert = require("node:assert/strict");
const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { describe, it } = require("node:test");

const {
  parseSha256Sums,
  verifyFileSha256,
  verifyArchiveIntegrity,
  resolvePlatformAsset,
} = require("../lib/launcher");

function withTempArchive(content, fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "chronos-launcher-test-"));
  const archivePath = path.join(dir, "chronos-linux-x64.tar.gz");
  fs.writeFileSync(archivePath, content);
  return Promise.resolve()
    .then(() => fn(archivePath))
    .finally(() => fs.rmSync(dir, { recursive: true, force: true }));
}

describe("npm launcher SHA-256 verification", () => {
  const payload = Buffer.from("fake-chronos-release-tarball", "utf8");
  const validHash = crypto.createHash("sha256").update(payload).digest("hex");

  it("parses SHA256SUMS lines including binary-mode '*' prefix", () => {
    const sums = parseSha256Sums(
      `${validHash} *chronos-windows-x64.zip\n${validHash.toUpperCase()}  dist/chronos-linux-x64.tar.gz\n`
    );
    assert.equal(sums.get("chronos-windows-x64.zip"), validHash);
    assert.equal(sums.get("chronos-linux-x64.tar.gz"), validHash);
  });

  it("accepts matching archive checksum and leaves archive intact", async () => {
    await withTempArchive(payload, async (archivePath) => {
      assert.equal(verifyFileSha256(archivePath, validHash), true);
      const res = await verifyArchiveIntegrity(
        archivePath,
        "chronos-linux-x64.tar.gz",
        "v1.8.2",
        {
          env: {},
          fetchSumsText: async () => `${validHash}  chronos-linux-x64.tar.gz\n`,
        }
      );
      assert.deepEqual(res, { skipped: false, sha256: validHash });
      assert.equal(fs.existsSync(archivePath), true);
    });
  });

  it("rejects tampered archive and deletes the file before extraction", async () => {
    const tampered = Buffer.from(payload);
    tampered[0] ^= 0xff;
    await withTempArchive(tampered, async (archivePath) => {
      await assert.rejects(
        () =>
          verifyArchiveIntegrity(archivePath, "chronos-linux-x64.tar.gz", "v1.8.2", {
            env: {},
            fetchSumsText: async () => `${validHash}  chronos-linux-x64.tar.gz\n`,
          }),
        /SHA-256 mismatch/
      );
      assert.equal(fs.existsSync(archivePath), false, "tampered archive must be deleted");
    });
  });

  it("rejects when asset is missing from SHA256SUMS.txt and deletes archive", async () => {
    await withTempArchive(payload, async (archivePath) => {
      await assert.rejects(
        () =>
          verifyArchiveIntegrity(archivePath, "chronos-linux-x64.tar.gz", "v1.8.2", {
            env: {},
            fetchSumsText: async () => `${validHash}  other-file.tar.gz\n`,
          }),
        /missing in SHA256SUMS\.txt/
      );
      assert.equal(fs.existsSync(archivePath), false);
    });
  });

  it("honors CHRONOS_SKIP_CHECKSUM=1 with an explicit warning", async () => {
    const warnings = [];
    await withTempArchive(payload, async (archivePath) => {
      const res = await verifyArchiveIntegrity(
        archivePath,
        "chronos-linux-x64.tar.gz",
        "v1.8.2",
        {
          env: { CHRONOS_SKIP_CHECKSUM: "1" },
          warn: (msg) => warnings.push(msg),
          fetchSumsText: async () => {
            throw new Error("should not fetch sums when skipped");
          },
        }
      );
      assert.deepEqual(res, { skipped: true });
      assert.equal(warnings.length, 1);
      assert.match(warnings[0], /WARNING: CHRONOS_SKIP_CHECKSUM=1/);
      assert.equal(fs.existsSync(archivePath), true);
    });
  });

  it("resolves supported assets and rejects unsupported platforms", () => {
    assert.equal(resolvePlatformAsset("win32", "x64").archive, "chronos-windows-x64.zip");
    assert.equal(resolvePlatformAsset("linux", "x64").archive, "chronos-linux-x64.tar.gz");
    assert.equal(resolvePlatformAsset("darwin", "arm64").archive, "chronos-macos-arm64.tar.gz");
    assert.throws(() => resolvePlatformAsset("darwin", "x64"), /Unsupported platform/);
  });
});
