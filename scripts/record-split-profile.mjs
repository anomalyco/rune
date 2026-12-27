#!/usr/bin/env node
// Records an RPROF v1 startup profile from a `scripts/web-build.sh --split --instrument` folder
// in headless Chromium via Playwright, reusing `chromiumArgs()` from `scripts/web-smoke.mjs`.
//
// Usage:
//   node scripts/record-split-profile.mjs <dir> --out start.prof [--url path]... [--wait <selector|ms>] [--timeout ms] [--viewport WxH]

import { realpathSync } from 'node:fs';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { dirname, extname, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromiumArgs } from './web-smoke.mjs';

export const PROFILE_MAGIC = new Uint8Array([0x52, 0x50, 0x52, 0x4f, 0x46, 0x01, 0x00, 0x00]); // "RPROF\x01\x00\x00"
export const PROFILE_HEADER_LEN = 24;
export const DEFAULT_TIMEOUT_MS = 30_000;
export const DEFAULT_VIEWPORT = Object.freeze({ width: 1280, height: 800 });

const MIME_TYPES = Object.freeze({
    '.html': 'text/html; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.mjs': 'text/javascript; charset=utf-8',
    '.wasm': 'application/wasm',
    '.json': 'application/json; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.svg': 'image/svg+xml',
    '.png': 'image/png',
    '.ttf': 'font/ttf',
    '.woff2': 'font/woff2',
    '.txt': 'text/plain; charset=utf-8',
});

const USAGE = [
    'Usage: node scripts/record-split-profile.mjs <dir> --out <file> [--url <path>]... [--wait <selector|ms>] [--timeout <ms>] [--viewport <WxH>]',
    '',
    'Options:',
    '  <dir>                 Directory produced by `scripts/web-build.sh --split --instrument`',
    '  --out <file>          Output path for the RPROF v1 binary profile (required)',
    '  --url <path>          Relative URL path/query/hash to load (repeatable; default: /).',
    '                        Multiple --url starts are recorded in fresh contexts and unioned.',
    '  --wait <selector|ms>  After window.__runeSplitProfile is ready, wait for a CSS selector',
    '                        or a non-negative millisecond delay (default: wait for first frame)',
    '  --timeout <ms>        Per-start wait timeout in milliseconds (default: 30000)',
    '  --viewport <WxH>      Browser viewport dimensions (default: 1280x800)',
    '  -h, --help            Show this help message',
    '',
    'Environment:',
    '  PLAYWRIGHT_MODULE     Module specifier/path for Playwright (default: playwright)',
    '  CHROMIUM_PATH         Optional path to a Chromium executable',
].join('\n');

export function parseWaitSpec(raw) {
    if (raw === undefined || raw === null || raw === '') {
        return { kind: 'first-frame' };
    }
    const text = String(raw).trim();
    if (!text) {
        throw new Error('--wait cannot be empty');
    }
    if (/^\d+$/.test(text)) {
        const ms = Number(text);
        if (!Number.isSafeInteger(ms) || ms < 0) {
            throw new Error(`invalid --wait milliseconds: ${raw}`);
        }
        return { kind: 'ms', ms };
    }
    return { kind: 'selector', selector: text };
}

function normalizeRelativeUrl(raw) {
    if (typeof raw !== 'string' || raw.length === 0) {
        throw new Error('--url needs a non-empty relative path');
    }
    if (raw.startsWith('//') || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {
        throw new Error(`--url must be a relative path on the served build, got: ${raw}`);
    }
    if (raw.startsWith('/') || raw.startsWith('?') || raw.startsWith('#')) {
        return raw.startsWith('/') ? raw : `/${raw}`;
    }
    return `/${raw.replace(/^\.\//, '')}`;
}

function parseViewport(raw) {
    const match = /^([1-9]\d*)x([1-9]\d*)$/i.exec(String(raw ?? '').trim());
    if (!match) {
        throw new Error(`invalid --viewport: ${raw} (expected WxH, for example 1280x800)`);
    }
    return { width: Number(match[1]), height: Number(match[2]) };
}

function takeValue(argv, index, flag) {
    if (index + 1 >= argv.length) {
        throw new Error(`${flag} needs a value`);
    }
    return argv[index + 1];
}

export function parseArgs(argv) {
    const opts = {
        dir: null,
        out: null,
        urls: [],
        wait: { kind: 'first-frame' },
        timeoutMs: DEFAULT_TIMEOUT_MS,
        viewport: { ...DEFAULT_VIEWPORT },
        help: false,
    };
    for (let i = 0; i < argv.length; i++) {
        const arg = argv[i];
        if (arg === '-h' || arg === '--help') {
            opts.help = true;
        } else if (arg === '--out' || arg === '-o') {
            opts.out = takeValue(argv, i, arg);
            i++;
        } else if (arg.startsWith('--out=')) {
            opts.out = arg.slice('--out='.length);
        } else if (arg === '--url') {
            opts.urls.push(normalizeRelativeUrl(takeValue(argv, i, arg)));
            i++;
        } else if (arg.startsWith('--url=')) {
            opts.urls.push(normalizeRelativeUrl(arg.slice('--url='.length)));
        } else if (arg === '--wait') {
            const val = takeValue(argv, i, arg);
            if (!val.trim()) throw new Error('--wait cannot be empty');
            opts.wait = parseWaitSpec(val);
            i++;
        } else if (arg.startsWith('--wait=')) {
            const val = arg.slice('--wait='.length);
            if (!val.trim()) throw new Error('--wait cannot be empty');
            opts.wait = parseWaitSpec(val);
        } else if (arg === '--timeout') {
            const val = takeValue(argv, i, arg);
            if (!/^[1-9]\d*$/.test(val)) throw new Error(`invalid --timeout: ${val} (expected positive integer ms)`);
            opts.timeoutMs = Number(val);
            i++;
        } else if (arg.startsWith('--timeout=')) {
            const val = arg.slice('--timeout='.length);
            if (!/^[1-9]\d*$/.test(val)) throw new Error(`invalid --timeout: ${val} (expected positive integer ms)`);
            opts.timeoutMs = Number(val);
        } else if (arg === '--viewport') {
            opts.viewport = parseViewport(takeValue(argv, i, arg));
            i++;
        } else if (arg.startsWith('--viewport=')) {
            opts.viewport = parseViewport(arg.slice('--viewport='.length));
        } else if (arg.startsWith('-')) {
            throw new Error(`unknown option: ${arg}`);
        } else if (opts.dir === null) {
            opts.dir = arg;
        } else {
            throw new Error(`unexpected positional argument: ${arg}`);
        }
    }
    if (opts.help) return opts;
    if (!opts.dir) throw new Error('missing required <dir> argument');
    if (!opts.out) throw new Error('missing required --out <file> option');
    if (opts.urls.length === 0) opts.urls.push('/');
    return opts;
}

function formatHashHex(hashLo, hashHi) {
    return (hashHi >>> 0).toString(16).padStart(8, '0') + (hashLo >>> 0).toString(16).padStart(8, '0');
}

export function parseBinaryProfile(input, label = 'profile') {
    const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
    if (bytes.byteLength < PROFILE_HEADER_LEN) {
        throw new Error(`truncated RPROF v1 ${label}: ${bytes.byteLength} bytes (need at least ${PROFILE_HEADER_LEN})`);
    }
    for (let i = 0; i < PROFILE_MAGIC.length; i++) {
        if (bytes[i] !== PROFILE_MAGIC[i]) {
            throw new Error(`invalid RPROF v1 magic header in ${label}`);
        }
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const hashLo = view.getUint32(8, true);
    const hashHi = view.getUint32(12, true);
    const numDefined = view.getUint32(16, true);
    const numWords = view.getUint32(20, true);
    const expectedWords = Math.ceil(numDefined / 32) >>> 0;
    if (numWords !== expectedWords) {
        throw new Error(`${label} has ${numWords} bitset words, expected ${expectedWords} for ${numDefined} defined functions`);
    }
    const expectedLen = PROFILE_HEADER_LEN + expectedWords * 4;
    if (bytes.byteLength !== expectedLen) {
        throw new Error(`${label} length is ${bytes.byteLength} bytes, expected ${expectedLen}`);
    }
    const words = new Uint32Array(expectedWords);
    for (let i = 0; i < expectedWords; i++) {
        words[i] = view.getUint32(PROFILE_HEADER_LEN + i * 4, true);
    }
    return {
        hashLo,
        hashHi,
        hashHex: formatHashHex(hashLo, hashHi),
        numDefined,
        numWords,
        words,
    };
}

export function unionBinaryProfiles(profiles) {
    if (!Array.isArray(profiles) || profiles.length === 0) {
        throw new Error('unionBinaryProfiles requires at least one profile');
    }
    const first = parseBinaryProfile(profiles[0], 'profile[0]');
    const mergedWords = new Uint32Array(first.words);
    for (let idx = 1; idx < profiles.length; idx++) {
        const cur = parseBinaryProfile(profiles[idx], `profile[${idx}]`);
        if (cur.hashLo !== first.hashLo || cur.hashHi !== first.hashHi) {
            throw new Error(
                `profile[${idx}] module hash ${cur.hashHex} does not match profile[0] hash ${first.hashHex}`,
            );
        }
        if (cur.numDefined !== first.numDefined) {
            throw new Error(
                `profile[${idx}] has ${cur.numDefined} defined functions, expected ${first.numDefined}`,
            );
        }
        for (let w = 0; w < mergedWords.length; w++) {
            mergedWords[w] |= cur.words[w];
        }
    }
    const out = new Uint8Array(PROFILE_HEADER_LEN + first.numWords * 4);
    out.set(PROFILE_MAGIC, 0);
    const view = new DataView(out.buffer);
    view.setUint32(8, first.hashLo, true);
    view.setUint32(12, first.hashHi, true);
    view.setUint32(16, first.numDefined, true);
    view.setUint32(20, first.numWords, true);
    for (let w = 0; w < first.numWords; w++) {
        view.setUint32(PROFILE_HEADER_LEN + w * 4, mergedWords[w] >>> 0, true);
    }
    return out;
}

export function countRecordedFunctions(input) {
    const parsed = parseBinaryProfile(input);
    let count = 0;
    for (let w = 0; w < parsed.numWords; w++) {
        let word = parsed.words[w];
        if (w === parsed.numWords - 1 && parsed.numDefined % 32 !== 0) {
            const rem = parsed.numDefined % 32;
            word &= (1 << rem) - 1;
        }
        while (word !== 0) {
            word &= word - 1;
            count++;
        }
    }
    return count;
}

export function createStaticServer(rootDir) {
    const root = resolve(rootDir);
    const rootPrefix = root.endsWith(sep) ? root : root + sep;
    return createServer(async (request, response) => {
        let pathname;
        try {
            const reqUrl = new URL(request.url || '/', 'http://127.0.0.1');
            pathname = decodeURIComponent(reqUrl.pathname);
        } catch {
            response.writeHead(400).end();
            return;
        }
        if (pathname.includes('\0')) {
            response.writeHead(400).end();
            return;
        }
        const rel = pathname.replace(/\/$/, '/index.html');
        const filePath = resolve(root, '.' + rel);
        if (filePath !== root && !filePath.startsWith(rootPrefix)) {
            response.writeHead(403).end();
            return;
        }
        try {
            const bytes = await readFile(filePath);
            const contentType = MIME_TYPES[extname(filePath).toLowerCase()] || 'application/octet-stream';
            response.setHeader('Content-Type', contentType);
            response.end(bytes);
        } catch {
            response.writeHead(404).end();
        }
    });
}

function installFrameProbe() {
    window.__runeProfileFrames = { submits: 0, cpuFrames: 0, rafs: 0 };
    if (typeof window.requestAnimationFrame === 'function') {
        const origRaf = window.requestAnimationFrame.bind(window);
        window.requestAnimationFrame = (callback) => origRaf((ts) => {
            try {
                return callback(ts);
            } finally {
                window.__runeProfileFrames.rafs++;
            }
        });
    }
    if (globalThis.GPUQueue && typeof globalThis.GPUQueue.prototype.submit === 'function') {
        const origSubmit = globalThis.GPUQueue.prototype.submit;
        globalThis.GPUQueue.prototype.submit = function (...args) {
            window.__runeProfileFrames.submits++;
            return origSubmit.apply(this, args);
        };
    }
    if (globalThis.CanvasRenderingContext2D) {
        for (const method of ['putImageData', 'drawImage']) {
            const orig = globalThis.CanvasRenderingContext2D.prototype[method];
            if (typeof orig === 'function') {
                globalThis.CanvasRenderingContext2D.prototype[method] = function (...args) {
                    window.__runeProfileFrames.cpuFrames++;
                    return orig.apply(this, args);
                };
            }
        }
    }
    if (globalThis.ImageBitmapRenderingContext && typeof globalThis.ImageBitmapRenderingContext.prototype.transferFromImageBitmap === 'function') {
        const origTransfer = globalThis.ImageBitmapRenderingContext.prototype.transferFromImageBitmap;
        globalThis.ImageBitmapRenderingContext.prototype.transferFromImageBitmap = function (...args) {
            window.__runeProfileFrames.cpuFrames++;
            return origTransfer.apply(this, args);
        };
    }
}

export async function recordSplitProfile({
    dir,
    out,
    urls = ['/'],
    wait = { kind: 'first-frame' },
    timeoutMs = DEFAULT_TIMEOUT_MS,
    viewport = DEFAULT_VIEWPORT,
    chromium: chromiumOverride = null,
    executablePath = process.env.CHROMIUM_PATH,
    launchArgs = chromiumArgs(),
}) {
    const waitSpec = typeof wait === 'string' ? parseWaitSpec(wait) : wait;
    const normalizedUrls = (urls.length > 0 ? urls : ['/']).map(normalizeRelativeUrl);
    const root = resolve(dir);
    let chromium = chromiumOverride;
    if (!chromium) {
        const mod = await import(process.env.PLAYWRIGHT_MODULE || 'playwright');
        chromium = mod.chromium;
    }

    const server = createStaticServer(root);
    await new Promise((done, fail) => {
        server.once('error', fail);
        server.listen(0, '127.0.0.1', done);
    });
    const address = server.address();
    const origin = `http://127.0.0.1:${address.port}`;

    let browser;
    try {
        browser = await chromium.launch({
            headless: true,
            ...(executablePath ? { executablePath } : {}),
            args: launchArgs,
        });
        const captured = [];
        for (const relUrl of normalizedUrls) {
            const context = await browser.newContext({ viewport });
            const errors = [];
            try {
                const page = await context.newPage();
                page.on('pageerror', (err) => errors.push(err?.message ?? String(err)));
                page.on('console', (msg) => {
                    if (msg.type() === 'error') errors.push(msg.text());
                });
                await page.addInitScript(installFrameProbe);
                const targetUrl = new URL(relUrl, origin).href;
                try {
                    await page.goto(targetUrl, { timeout: timeoutMs });
                    if (waitSpec.kind === 'first-frame') {
                        await page.waitForFunction(
                            () => {
                                if (typeof window.__runeSplitProfile !== 'function') return false;
                                if (document.querySelector('#status')) return false;
                                const f = window.__runeProfileFrames;
                                return Boolean(f && (f.submits > 0 || f.cpuFrames > 0 || f.rafs >= 2));
                            },
                            undefined,
                            { timeout: timeoutMs },
                        );
                    } else if (waitSpec.kind === 'ms') {
                        await page.waitForFunction(
                            () => typeof window.__runeSplitProfile === 'function',
                            undefined,
                            { timeout: timeoutMs },
                        );
                        if (waitSpec.ms > 0) {
                            await page.waitForTimeout(waitSpec.ms);
                        }
                    } else if (waitSpec.kind === 'selector') {
                        await page.waitForFunction(
                            () => typeof window.__runeSplitProfile === 'function',
                            undefined,
                            { timeout: timeoutMs },
                        );
                        await page.waitForSelector(waitSpec.selector, { timeout: timeoutMs });
                    } else {
                        throw new Error(`unsupported wait spec kind: ${String(waitSpec.kind)}`);
                    }
                    const raw = await page.evaluate(() => {
                        if (typeof window.__runeSplitProfile !== 'function') {
                            throw new Error('page does not expose window.__runeSplitProfile(); build with `scripts/web-build.sh --split --instrument`');
                        }
                        const bytes = window.__runeSplitProfile();
                        if (!(bytes instanceof Uint8Array)) {
                            throw new Error('window.__runeSplitProfile() must return a Uint8Array');
                        }
                        return Array.from(bytes);
                    });
                    const profileBytes = Uint8Array.from(raw);
                    parseBinaryProfile(profileBytes, relUrl);
                    captured.push(profileBytes);
                } catch (err) {
                    const detail = errors.length > 0 ? `\nPage errors:\n- ${errors.join('\n- ')}` : '';
                    throw new Error(`failed to record split profile for ${relUrl}: ${err?.message ?? err}${detail}`, { cause: err });
                }
            } finally {
                await context.close();
            }
        }

        const merged = unionBinaryProfiles(captured);
        const parsed = parseBinaryProfile(merged, 'merged');
        const hotCount = countRecordedFunctions(merged);
        const outPath = resolve(out);
        await mkdir(dirname(outPath), { recursive: true });
        await writeFile(outPath, merged);
        return {
            outPath,
            runs: normalizedUrls.length,
            hashHex: parsed.hashHex,
            hotCount,
            numDefined: parsed.numDefined,
            bytes: merged.byteLength,
        };
    } finally {
        if (browser) await browser.close();
        await new Promise((done) => server.close(done));
    }
}

function isMain(metaUrl) {
    if (!process.argv[1]) return false;
    try {
        const invoked = realpathSync.native(resolve(process.argv[1]));
        const current = realpathSync.native(fileURLToPath(metaUrl));
        return process.platform === 'win32'
            ? invoked.toLowerCase() === current.toLowerCase()
            : invoked === current;
    } catch {
        return false;
    }
}

if (isMain(import.meta.url)) {
    let opts;
    try {
        opts = parseArgs(process.argv.slice(2));
    } catch (err) {
        console.error(`error: ${err.message}\n\n${USAGE}`);
        process.exit(2);
    }
    if (opts.help) {
        console.log(USAGE);
        process.exit(0);
    }
    const summary = await recordSplitProfile(opts);
    console.log(
        `recorded ${summary.runs} start(s) -> ${summary.outPath} `
        + `(hash=${summary.hashHex}, hot=${summary.hotCount}/${summary.numDefined} funcs, ${summary.bytes} bytes)`,
    );
}
