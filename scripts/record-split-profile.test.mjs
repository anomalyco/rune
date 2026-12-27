import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { get as httpGet } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import {
    PROFILE_HEADER_LEN,
    PROFILE_MAGIC,
    countRecordedFunctions,
    createStaticServer,
    parseArgs,
    parseBinaryProfile,
    parseWaitSpec,
    recordSplitProfile,
    unionBinaryProfiles,
} from './record-split-profile.mjs';

function makeProfile(hashLo, hashHi, numDefined, words) {
    const numWords = Math.ceil(numDefined / 32) >>> 0;
    const out = new Uint8Array(PROFILE_HEADER_LEN + numWords * 4);
    out.set(PROFILE_MAGIC, 0);
    const view = new DataView(out.buffer);
    view.setUint32(8, hashLo >>> 0, true);
    view.setUint32(12, hashHi >>> 0, true);
    view.setUint32(16, numDefined >>> 0, true);
    view.setUint32(20, numWords >>> 0, true);
    for (let i = 0; i < numWords; i++) {
        view.setUint32(PROFILE_HEADER_LEN + i * 4, (words[i] ?? 0) >>> 0, true);
    }
    return out;
}

function rawGet(port, path) {
    return new Promise((resolve, reject) => {
        const req = httpGet({ host: '127.0.0.1', port, path }, (res) => {
            const chunks = [];
            res.on('data', (c) => chunks.push(c));
            res.on('end', () => resolve({
                status: res.statusCode,
                headers: res.headers,
                body: Buffer.concat(chunks),
            }));
        });
        req.on('error', reject);
    });
}

test('parseArgs and parseWaitSpec handle defaults, repeated --url, and validation errors', () => {
    const basic = parseArgs(['target/web-inst', '--out', 'start.prof']);
    assert.equal(basic.dir, 'target/web-inst');
    assert.equal(basic.out, 'start.prof');
    assert.deepEqual(basic.urls, ['/']);
    assert.deepEqual(basic.wait, { kind: 'first-frame' });
    assert.equal(basic.timeoutMs, 30_000);
    assert.deepEqual(basic.viewport, { width: 1280, height: 800 });

    const full = parseArgs([
        'dist',
        '--out=merged.prof',
        '--url', '/',
        '--url=?route=docs',
        '--url', 'sub/page.html#top',
        '--wait', 'canvas[data-rune-canvas]',
        '--timeout=15000',
        '--viewport', '800x600',
    ]);
    assert.deepEqual(full.urls, ['/', '/?route=docs', '/sub/page.html#top']);
    assert.deepEqual(full.wait, { kind: 'selector', selector: 'canvas[data-rune-canvas]' });
    assert.equal(full.timeoutMs, 15_000);
    assert.deepEqual(full.viewport, { width: 800, height: 600 });

    assert.deepEqual(parseWaitSpec('0'), { kind: 'ms', ms: 0 });
    assert.deepEqual(parseWaitSpec('250'), { kind: 'ms', ms: 250 });
    assert.deepEqual(parseWaitSpec('#ready'), { kind: 'selector', selector: '#ready' });
    assert.equal(parseArgs(['--help']).help, true);

    assert.throws(() => parseArgs([]), /missing required <dir>/);
    assert.throws(() => parseArgs(['dist']), /missing required --out/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--url', 'https://example.com/']), /relative path/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--url', '//evil.example/']), /relative path/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--timeout', '0']), /invalid --timeout/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--viewport', 'wide']), /invalid --viewport/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--wait', '   ']), /--wait cannot be empty/);
    assert.throws(() => parseArgs(['dist', '--out', 'a.prof', '--bogus']), /unknown option/);
});

test('parseBinaryProfile, unionBinaryProfiles, and countRecordedFunctions validate and merge RPROF v1', () => {
    const a = makeProfile(0x89abcdef, 0x01234567, 35, [0b0000_0101, 0b0000_0001]);
    const b = makeProfile(0x89abcdef, 0x01234567, 35, [0b0000_1001, 0b1111_0100]); // trailing bits above 35 ignored by count

    const parsedA = parseBinaryProfile(a);
    assert.equal(parsedA.hashHex, '0123456789abcdef');
    assert.equal(parsedA.numDefined, 35);
    assert.equal(parsedA.numWords, 2);

    const merged = unionBinaryProfiles([a, b]);
    const parsedM = parseBinaryProfile(merged);
    assert.equal(parsedM.hashHex, '0123456789abcdef');
    assert.equal(parsedM.words[0], 0b0000_1101);
    assert.equal(parsedM.words[1], 0b1111_0101);
    // Bits set within 0..35: 0, 2, 3 (word 0) + 32, 34 (word 1) = 5.
    assert.equal(countRecordedFunctions(merged), 5);

    const wrongHash = makeProfile(0x89abcdee, 0x01234567, 35, [1, 0]);
    assert.throws(() => unionBinaryProfiles([a, wrongHash]), /module hash .* does not match/);

    const wrongCount = makeProfile(0x89abcdef, 0x01234567, 36, [1, 0]);
    assert.throws(() => unionBinaryProfiles([a, wrongCount]), /defined functions/);

    assert.throws(() => parseBinaryProfile(new Uint8Array(10)), /truncated/);
    const badMagic = new Uint8Array(a);
    badMagic[0] = 0x00;
    assert.throws(() => parseBinaryProfile(badMagic), /invalid RPROF v1 magic/);
    assert.throws(() => parseBinaryProfile(a.subarray(0, a.length - 1)), /length is/);
    assert.throws(() => unionBinaryProfiles([]), /at least one profile/);
});

test('createStaticServer serves MIME types and rejects traversal and malformed paths', async () => {
    const parent = mkdtempSync(join(tmpdir(), 'rune-rec-srv-'));
    const root = join(parent, 'site');
    const { mkdirSync } = await import('node:fs');
    mkdirSync(root);
    writeFileSync(join(parent, 'secret.txt'), 'nope');
    writeFileSync(join(root, 'index.html'), '<!doctype html><h1>ok</h1>');
    writeFileSync(join(root, 'app_bg.wasm'), Buffer.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]));
    writeFileSync(join(root, 'app.js'), 'export default 1;');

    const server = createStaticServer(root);
    await new Promise((done) => server.listen(0, '127.0.0.1', done));
    const { port } = server.address();
    try {
        const html = await rawGet(port, '/');
        assert.equal(html.status, 200);
        assert.match(html.headers['content-type'], /^text\/html/);
        assert.equal(html.body.toString('utf8'), '<!doctype html><h1>ok</h1>');

        const wasm = await rawGet(port, '/app_bg.wasm');
        assert.equal(wasm.status, 200);
        assert.equal(wasm.headers['content-type'], 'application/wasm');

        const js = await rawGet(port, '/app.js');
        assert.equal(js.status, 200);
        assert.match(js.headers['content-type'], /^text\/javascript/);

        const trav = await rawGet(port, '/..%2fsecret.txt');
        assert.equal(trav.status, 403);

        const badPct = await rawGet(port, '/%E0%A4%A');
        assert.equal(badPct.status, 400);

        const missing = await rawGet(port, '/missing.wasm');
        assert.equal(missing.status, 404);
    } finally {
        await new Promise((done) => server.close(done));
        rmSync(parent, { recursive: true, force: true });
    }
});

test('recordSplitProfile unions repeated --url starts and supports ms/selector waits via stubbed Chromium', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'rune-rec-run-'));
    try {
        writeFileSync(join(dir, 'index.html'), '<!doctype html>');
        const profiles = [
            makeProfile(0x11223344, 0x55667788, 16, [0b0011]),
            makeProfile(0x11223344, 0x55667788, 16, [0b1010]),
        ];
        const visited = [];
        const waits = [];
        let runIdx = 0;
        let closedContexts = 0;
        let closedBrowser = false;

        const fakeChromium = {
            async launch() {
                return {
                    async newContext() {
                        const myIdx = runIdx++;
                        return {
                            async newPage() {
                                return {
                                    on() {},
                                    async addInitScript() {},
                                    async goto(url) {
                                        visited.push(new URL(url).pathname + new URL(url).search);
                                        // Confirm the local static server is actually serving the build.
                                        const res = await fetch(url);
                                        assert.equal(res.status, 200);
                                    },
                                    async waitForFunction() {
                                        waits.push('fn');
                                    },
                                    async waitForTimeout(ms) {
                                        waits.push(`ms:${ms}`);
                                    },
                                    async waitForSelector(sel) {
                                        waits.push(`sel:${sel}`);
                                    },
                                    async evaluate() {
                                        return Array.from(profiles[myIdx % profiles.length]);
                                    },
                                };
                            },
                            async close() {
                                closedContexts++;
                            },
                        };
                    },
                    async close() {
                        closedBrowser = true;
                    },
                };
            },
        };

        const outPath = join(dir, 'nested', 'start.prof');
        const summary = await recordSplitProfile({
            dir,
            out: outPath,
            urls: ['/', '/?tab=two'],
            wait: '120',
            chromium: fakeChromium,
        });
        assert.equal(summary.runs, 2);
        assert.equal(summary.hashHex, '5566778811223344');
        assert.equal(summary.hotCount, 3);
        assert.equal(summary.numDefined, 16);
        assert.deepEqual(visited, ['/', '/?tab=two']);
        assert.deepEqual(waits, ['fn', 'ms:120', 'fn', 'ms:120']);
        assert.equal(closedContexts, 2);
        assert.equal(closedBrowser, true);

        const saved = parseBinaryProfile(new Uint8Array(readFileSync(outPath)));
        assert.equal(saved.words[0], 0b1011);

        // Selector wait mode.
        waits.length = 0;
        await recordSplitProfile({
            dir,
            out: join(dir, 'sel.prof'),
            urls: ['/'],
            wait: '#app-ready',
            chromium: fakeChromium,
        });
        assert.deepEqual(waits, ['fn', 'sel:#app-ready']);

        // Mismatched module hash across --url runs fails cleanly.
        let badIdx = 0;
        const badProfiles = [
            makeProfile(1, 0, 8, [1]),
            makeProfile(2, 0, 8, [2]),
        ];
        await assert.rejects(
            () => recordSplitProfile({
                dir,
                out: join(dir, 'bad.prof'),
                urls: ['/', '/?other=1'],
                chromium: {
                    async launch() {
                        return {
                            async newContext() {
                                const i = badIdx++;
                                return {
                                    async newPage() {
                                        return {
                                            on() {},
                                            async addInitScript() {},
                                            async goto() {},
                                            async waitForFunction() {},
                                            async evaluate() { return Array.from(badProfiles[i]); },
                                        };
                                    },
                                    async close() {},
                                };
                            },
                            async close() {},
                        };
                    },
                },
            }),
            /module hash .* does not match/,
        );
    } finally {
        rmSync(dir, { recursive: true, force: true });
    }
});
