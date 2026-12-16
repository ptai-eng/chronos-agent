import { execFile } from 'child_process';
import * as fs from 'fs';
import * as https from 'https';
import * as os from 'os';
import * as path from 'path';
import { promisify } from 'util';
import { PlatformAsset, parseSha256Sums, resolveAsset, sha256Hex, verifySha256 } from './util';

const execFileAsync = promisify(execFile);
const REPO = 'ptai-eng/chronos-agent';
const MAX_REDIRECTS = 6;
const REQUEST_TIMEOUT_MS = 60_000;

function fetchBuffer(url: string, userAgent: string, redirectsLeft = MAX_REDIRECTS): Promise<Buffer> {
    return new Promise((resolve, reject) => {
        let parsedUrl: URL;
        try {
            parsedUrl = new URL(url);
        } catch (err) {
            reject(err);
            return;
        }
        if (parsedUrl.protocol !== 'https:') {
            reject(new Error(`Refusing non-HTTPS download URL: ${url}`));
            return;
        }

        const req = https.get(
            parsedUrl,
            { headers: { 'User-Agent': userAgent }, timeout: REQUEST_TIMEOUT_MS },
            (res) => {
                const status = res.statusCode ?? 0;
                if (status >= 300 && status < 400 && res.headers.location) {
                    res.resume();
                    if (redirectsLeft <= 0) {
                        reject(new Error(`Too many redirects while fetching ${url}`));
                        return;
                    }
                    const nextUrl = new URL(res.headers.location, parsedUrl).toString();
                    fetchBuffer(nextUrl, userAgent, redirectsLeft - 1).then(resolve, reject);
                    return;
                }
                if (status !== 200) {
                    res.resume();
                    reject(new Error(`HTTP ${status} while downloading ${url}`));
                    return;
                }
                const chunks: Buffer[] = [];
                res.on('data', (chunk: Buffer) => chunks.push(chunk));
                res.on('end', () => resolve(Buffer.concat(chunks)));
                res.on('error', reject);
            }
        );

        req.on('timeout', () => {
            req.destroy(new Error(`Timed out downloading ${url}`));
        });
        req.on('error', reject);
    });
}

async function extractArchive(archivePath: string, destDir: string, asset: PlatformAsset): Promise<void> {
    fs.mkdirSync(destDir, { recursive: true });
    const tarArgs = asset.kind === 'tgz' ? ['-xzf', archivePath, '-C', destDir] : ['-xf', archivePath, '-C', destDir];
    try {
        await execFileAsync('tar', tarArgs);
        return;
    } catch (tarErr) {
        if (asset.kind !== 'zip' || process.platform !== 'win32') {
            throw tarErr;
        }
    }

    // Fallback for older Windows installations without bsdtar zip support; pass paths via env to prevent shell injection.
    await execFileAsync(
        'powershell.exe',
        [
            '-NoProfile',
            '-NonInteractive',
            '-Command',
            'Expand-Archive -LiteralPath $env:CHRONOS_ZIP_SRC -DestinationPath $env:CHRONOS_ZIP_DST -Force',
        ],
        {
            env: {
                ...process.env,
                CHRONOS_ZIP_SRC: archivePath,
                CHRONOS_ZIP_DST: destDir,
            },
        }
    );
}

export interface DownloadOptions {
    version: string;
    destDir: string;
    platform?: string;
    arch?: string;
    onProgress?: (message: string) => void;
}

export async function downloadAndVerifyBinary(options: DownloadOptions): Promise<string> {
    const platform = options.platform ?? process.platform;
    const arch = options.arch ?? process.arch;
    const asset = resolveAsset(platform, arch);
    const cleanVersion = options.version.replace(/^v/, '');
    const tag = `v${cleanVersion}`;
    const userAgent = `chronos-vscode/${cleanVersion}`;
    const baseUrl = `https://github.com/${REPO}/releases/download/${tag}`;

    options.onProgress?.(`Fetching SHA256SUMS.txt for ${tag}...`);
    const sumsBuf = await fetchBuffer(`${baseUrl}/SHA256SUMS.txt`, userAgent);
    const sums = parseSha256Sums(sumsBuf.toString('utf8'));
    const expectedHash = sums.get(asset.archive);
    if (!expectedHash) {
        throw new Error(`Checksum entry for '${asset.archive}' not found in SHA256SUMS.txt for ${tag}.`);
    }

    options.onProgress?.(`Downloading ${asset.archive}...`);
    const archiveBuf = await fetchBuffer(`${baseUrl}/${asset.archive}`, userAgent);

    options.onProgress?.('Verifying SHA-256 checksum...');
    if (!verifySha256(archiveBuf, expectedHash)) {
        const actual = sha256Hex(archiveBuf);
        throw new Error(
            `SHA-256 checksum mismatch for ${asset.archive}: expected ${expectedHash}, got ${actual}. Download aborted.`
        );
    }

    const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), 'chronos-vscode-'));
    try {
        const archivePath = path.join(stageDir, asset.archive);
        const extractDir = path.join(stageDir, 'extracted');
        fs.writeFileSync(archivePath, archiveBuf);

        options.onProgress?.(`Extracting ${asset.archive}...`);
        await extractArchive(archivePath, extractDir, asset);

        const mcpBinaryName = `chronos-mcp${asset.ext}`;
        const extractedMcp = path.join(extractDir, mcpBinaryName);
        if (!fs.existsSync(extractedMcp)) {
            throw new Error(`Expected binary '${mcpBinaryName}' was not found inside ${asset.archive}.`);
        }

        fs.mkdirSync(options.destDir, { recursive: true });
        for (const baseName of ['chronos-mcp', 'chronos']) {
            const name = `${baseName}${asset.ext}`;
            const src = path.join(extractDir, name);
            if (!fs.existsSync(src)) {
                continue;
            }
            const dst = path.join(options.destDir, name);
            fs.copyFileSync(src, dst);
            if (platform !== 'win32') {
                fs.chmodSync(dst, 0o755);
            }
        }

        return path.join(options.destDir, mcpBinaryName);
    } finally {
        fs.rmSync(stageDir, { recursive: true, force: true });
    }
}
