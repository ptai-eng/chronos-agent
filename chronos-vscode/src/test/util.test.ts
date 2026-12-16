import * as assert from 'node:assert/strict';
import * as crypto from 'node:crypto';
import * as test from 'node:test';
import {
    SUPPORTED_LANGUAGE_IDS,
    escapeHtml,
    isSupportedLanguage,
    parseSha256Sums,
    renderPanelHtml,
    resolveAsset,
    verifySha256,
} from '../util';

test.describe('escapeHtml & renderPanelHtml (XSS prevention)', () => {
    test.it('escapes HTML meta-characters and XSS payloads', () => {
        const payload = `<img src=x onerror=alert(1)></pre><script>evil("x",'y')&z</script>`;
        const escaped = escapeHtml(payload);
        assert.ok(!escaped.includes('<img'), 'must escape <img tag');
        assert.ok(!escaped.includes('<script'), 'must escape <script tag');
        assert.ok(!escaped.includes('</pre>'), 'must escape </pre> breakout');
        assert.equal(
            escaped,
            '&lt;img src=x onerror=alert(1)&gt;&lt;/pre&gt;&lt;script&gt;evil(&quot;x&quot;,&#39;y&#39;)&amp;z&lt;/script&gt;'
        );
    });

    test.it('renders strict CSP and escapes both title and body', () => {
        const xssTitle = `Blast Radius: <img src=x onerror=alert(1)>`;
        const xssBody = `line1\n</pre><script>fetch('https://evil.test')</script>`;
        const html = renderPanelHtml(xssTitle, xssBody);

        assert.ok(
            html.includes(`Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline';"`),
            'must include strict CSP header'
        );
        assert.ok(!html.includes('<img '), 'title XSS payload must be escaped');
        assert.ok(!html.includes('<script>'), 'body script tag must be escaped');
        assert.ok(html.includes('&lt;img src=x onerror=alert(1)&gt;'));
        assert.ok(html.includes('&lt;/pre&gt;&lt;script&gt;'));
    });
});

test.describe('SUPPORTED_LANGUAGE_IDS', () => {
    test.it('covers all supported polyglot languages and rejects unsupported ones', () => {
        for (const lang of [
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
        ]) {
            assert.ok(SUPPORTED_LANGUAGE_IDS.has(lang), `expected ${lang} to be supported`);
            assert.equal(isSupportedLanguage(lang), true);
        }
        assert.equal(isSupportedLanguage('markdown'), false);
        assert.equal(isSupportedLanguage('plaintext'), false);
    });
});

test.describe('resolveAsset', () => {
    test.it('resolves release.yml assets for supported platforms', () => {
        assert.deepEqual(resolveAsset('win32', 'x64'), {
            archive: 'chronos-windows-x64.zip',
            ext: '.exe',
            kind: 'zip',
        });
        assert.deepEqual(resolveAsset('linux', 'x64'), {
            archive: 'chronos-linux-x64.tar.gz',
            ext: '',
            kind: 'tgz',
        });
        assert.deepEqual(resolveAsset('darwin', 'arm64'), {
            archive: 'chronos-macos-arm64.tar.gz',
            ext: '',
            kind: 'tgz',
        });
    });

    test.it('throws clear error for unsupported platform/arch combinations', () => {
        assert.throws(() => resolveAsset('darwin', 'x64'), /Unsupported platform 'darwin:x64'/);
        assert.throws(() => resolveAsset('linux', 'arm64'), /Unsupported platform 'linux:arm64'/);
    });
});

test.describe('parseSha256Sums & verifySha256', () => {
    const sampleData = Buffer.from('chronos-binary-payload-v1.8.2', 'utf8');
    const sampleHash = crypto.createHash('sha256').update(sampleData).digest('hex');

    test.it('parses standard, binary-mode (*), and path-prefixed SHA256SUMS lines', () => {
        const text = [
            '# Release checksums',
            `${sampleHash}  chronos-linux-x64.tar.gz`,
            `${sampleHash.toUpperCase()} *chronos-windows-x64.zip`,
            `${sampleHash}  dist/chronos-macos-arm64.tar.gz`,
            'not-a-hash  ignored.bin',
            '',
        ].join('\n');

        const map = parseSha256Sums(text);
        assert.equal(map.size, 3);
        assert.equal(map.get('chronos-linux-x64.tar.gz'), sampleHash);
        assert.equal(map.get('chronos-windows-x64.zip'), sampleHash);
        assert.equal(map.get('chronos-macos-arm64.tar.gz'), sampleHash);
    });

    test.it('accepts valid checksum and rejects 1-byte tamper or invalid hex', () => {
        assert.equal(verifySha256(sampleData, sampleHash), true);
        assert.equal(verifySha256(sampleData, sampleHash.toUpperCase()), true);

        const tampered = Buffer.from(sampleData);
        tampered[0] ^= 0x01;
        assert.equal(verifySha256(tampered, sampleHash), false);
        assert.equal(verifySha256(sampleData, 'deadbeef'), false);
        assert.equal(verifySha256(sampleData, 'z'.repeat(64)), false);
    });
});
