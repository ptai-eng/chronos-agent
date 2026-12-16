import * as crypto from 'crypto';
import * as path from 'path';

export interface PlatformAsset {
    readonly archive: string;
    readonly ext: '' | '.exe';
    readonly kind: 'zip' | 'tgz';
}

export const SUPPORTED_LANGUAGE_IDS: ReadonlySet<string> = new Set([
    'typescript',
    'typescriptreact',
    'javascript',
    'javascriptreact',
    'python',
    'rust',
    'go',
    'c',
    'cpp',
    'java',
]);

export function isSupportedLanguage(languageId: string): boolean {
    return SUPPORTED_LANGUAGE_IDS.has(languageId);
}

export function escapeHtml(input: string): string {
    return input
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

export function renderPanelHtml(title: string, bodyText: string): string {
    const safeTitle = escapeHtml(title);
    const safeBody = escapeHtml(bodyText);
    return [
        '<!DOCTYPE html>',
        '<html lang="en">',
        '<head>',
        '  <meta charset="UTF-8">',
        `  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline';">`,
        `  <title>${safeTitle}</title>`,
        '  <style>',
        '    body { padding: 20px; font-family: var(--vscode-font-family, sans-serif); color: var(--vscode-foreground); }',
        '    h2 { margin-top: 0; font-size: 1.1rem; }',
        '    pre { white-space: pre-wrap; word-break: break-word; font-family: var(--vscode-editor-font-family, monospace); }',
        '  </style>',
        '</head>',
        '<body>',
        `  <h2>${safeTitle}</h2>`,
        `  <pre>${safeBody}</pre>`,
        '</body>',
        '</html>',
    ].join('\n');
}

export function resolveAsset(platform: string, arch: string): PlatformAsset {
    const key = `${platform}:${arch}`;
    switch (key) {
        case 'win32:x64':
            return { archive: 'chronos-windows-x64.zip', ext: '.exe', kind: 'zip' };
        case 'linux:x64':
            return { archive: 'chronos-linux-x64.tar.gz', ext: '', kind: 'tgz' };
        case 'darwin:arm64':
            return { archive: 'chronos-macos-arm64.tar.gz', ext: '', kind: 'tgz' };
        default:
            throw new Error(
                `Unsupported platform '${key}'. Prebuilt CHRONOS binaries support win32-x64, linux-x64, and darwin-arm64. Build from source with: cargo build --release`
            );
    }
}

const SHA256_HEX_RE = /^[0-9a-fA-F]{64}$/;

export function parseSha256Sums(text: string): Map<string, string> {
    const sums = new Map<string, string>();
    for (const rawLine of text.split(/\r?\n/)) {
        const line = rawLine.trim();
        if (!line || line.startsWith('#')) {
            continue;
        }
        const match = /^([0-9a-fA-F]{64})\s+\*?(.+)$/.exec(line);
        if (!match) {
            continue;
        }
        const digest = match[1].toLowerCase();
        const rawName = match[2].trim();
        const normalized = rawName.replace(/\\/g, '/');
        const filename = path.posix.basename(normalized);
        if (filename) {
            sums.set(filename, digest);
        }
    }
    return sums;
}

export function sha256Hex(buf: Buffer): string {
    return crypto.createHash('sha256').update(buf).digest('hex');
}

export function verifySha256(buf: Buffer, expectedHex: string): boolean {
    const cleaned = expectedHex.trim();
    if (!SHA256_HEX_RE.test(cleaned)) {
        return false;
    }
    const actual = Buffer.from(sha256Hex(buf), 'hex');
    const expected = Buffer.from(cleaned.toLowerCase(), 'hex');
    if (actual.length !== expected.length) {
        return false;
    }
    return crypto.timingSafeEqual(actual, expected);
}
