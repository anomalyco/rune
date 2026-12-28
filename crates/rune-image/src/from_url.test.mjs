import assert from 'node:assert/strict';
import test from 'node:test';

import {
    cancelFetch,
    closeAnimatedDecoder,
    decodeAnimatedFrame,
    decodeImage,
    decodeSvg,
    fetchBytes,
    fetchBytesStrict,
    openAnimatedDecoder,
} from './from_url.js';

function makeFakeCanvasEnv() {
    const clearCalls = [];
    const drawCalls = [];

    class FakeOffscreenCanvas {
        constructor(width, height) {
            this.width = width;
            this.height = height;
            this.pixels = new Uint8ClampedArray(width * height * 4);
        }

        getContext(kind) {
            assert.equal(kind, '2d');
            return {
                clearRect: (x, y, w, h) => {
                    clearCalls.push([x, y, w, h]);
                    this.pixels.fill(0);
                },
                drawImage: (source, x, y, w, h) => {
                    drawCalls.push({ x, y, w, h, tag: source.tag });
                    this.pixels.set(source.rgba);
                },
                getImageData: () => ({ data: new Uint8ClampedArray(this.pixels) }),
            };
        }
    }

    return { FakeOffscreenCanvas, clearCalls, drawCalls };
}

function withGlobals(overrides, fn) {
    const saved = new Map();
    for (const [key, value] of Object.entries(overrides)) {
        saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
        if (value === undefined) {
            delete globalThis[key];
        } else {
            Object.defineProperty(globalThis, key, {
                value,
                configurable: true,
                writable: true,
            });
        }
    }
    return Promise.resolve()
        .then(fn)
        .finally(() => {
            for (const [key, desc] of saved.entries()) {
                if (desc === undefined) delete globalThis[key];
                else Object.defineProperty(globalThis, key, desc);
            }
        });
}

test('openAnimatedDecoder + decodeAnimatedFrame decodes multi-frame GIF/WebP, copies bytes synchronously, clears canvas, and closes frames and decoder', async () => {
    const { FakeOffscreenCanvas, clearCalls, drawCalls } = makeFakeCanvasEnv();
    const closedFrames = [];
    let decoderClosed = 0;
    let receivedData;
    let receivedInit;

    const red = new Uint8Array([255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255]);
    const blue = new Uint8Array([0, 0, 255, 128, 0, 0, 255, 128, 0, 0, 255, 128, 0, 0, 255, 128]);

    class FakeImageDecoder {
        static async isTypeSupported(mime) {
            return mime === 'image/gif' || mime === 'image/webp';
        }

        constructor(init) {
            receivedInit = init;
            receivedData = init.data;
            this.tracks = {
                ready: Promise.resolve(),
                selectedTrack: {
                    animated: true,
                    frameCount: 2,
                    repetitionCount: Infinity,
                },
            };
        }

        async decode({ frameIndex }) {
            const rgba = frameIndex === 0 ? red : blue;
            const duration = frameIndex === 0 ? 120_000 : 250_000;
            return {
                image: {
                    displayWidth: 2,
                    displayHeight: 2,
                    duration,
                    rgba,
                    tag: frameIndex,
                    close() {
                        closedFrames.push(frameIndex);
                    },
                },
            };
        }

        close() {
            decoderClosed += 1;
        }
    }

    await withGlobals({ ImageDecoder: FakeImageDecoder, OffscreenCanvas: FakeOffscreenCanvas }, async () => {
        // Simulate wasm linear memory buffer mutated immediately after synchronous entry.
        const wasmView = new Uint8Array([0x47, 0x49, 0x46, 0x38, 0x39, 0x61]);
        const openPromise = openAnimatedDecoder(wasmView, 'image/gif');
        wasmView.fill(0);

        const opened = await openPromise;
        assert.ok(Array.isArray(opened));
        const [session, frameCount, repetitionCount] = opened;
        assert.equal(frameCount, 2);
        assert.equal(repetitionCount, Infinity);
        assert.equal(receivedInit.type, 'image/gif');
        assert.equal(receivedInit.colorSpaceConversion, 'default');
        assert.equal(receivedInit.preferAnimation, true);
        assert.deepEqual([...receivedData], [0x47, 0x49, 0x46, 0x38, 0x39, 0x61]);

        const f0 = await decodeAnimatedFrame(session, 0, 8192);
        assert.equal(f0[0], 2);
        assert.equal(f0[1], 2);
        assert.equal(f0[2], 120_000);
        assert.deepEqual([...f0[3]], [...red]);

        const f1 = await decodeAnimatedFrame(session, 1, 8192);
        assert.equal(f1[0], 2);
        assert.equal(f1[1], 2);
        assert.equal(f1[2], 250_000);
        assert.deepEqual([...f1[3]], [...blue]);

        assert.deepEqual(clearCalls, [[0, 0, 2, 2], [0, 0, 2, 2]], 'canvas must clear before every frame');
        assert.deepEqual(drawCalls.map((c) => c.tag), [0, 1]);
        assert.deepEqual(closedFrames, [0, 1], 'every VideoFrame must close in finally');

        closeAnimatedDecoder(session);
        assert.equal(decoderClosed, 1);
        assert.equal(session.decoder, null);
        assert.equal(session.canvas, null);
    });
});

test('openAnimatedDecoder returns null cleanly when ImageDecoder is absent, unsupported, single-frame, or fails metadata parse', async () => {
    const sample = new Uint8Array([0x47, 0x49, 0x46, 0x38, 0x39, 0x61]);

    // 1. Missing ImageDecoder (Safari fallback).
    await withGlobals({ ImageDecoder: undefined }, async () => {
        assert.equal(await openAnimatedDecoder(sample, 'image/gif'), null);
    });

    // 2. Unsupported MIME type.
    await withGlobals({
        ImageDecoder: class {
            static async isTypeSupported() { return false; }
        },
    }, async () => {
        assert.equal(await openAnimatedDecoder(sample, 'image/webp'), null);
    });

    // 3. Single-frame image closes decoder and returns null.
    let closedSingle = 0;
    await withGlobals({
        ImageDecoder: class {
            static async isTypeSupported() { return true; }
            constructor() {
                this.tracks = {
                    ready: Promise.resolve(),
                    selectedTrack: { animated: false, frameCount: 1, repetitionCount: 0 },
                };
            }
            close() { closedSingle += 1; }
        },
    }, async () => {
        assert.equal(await openAnimatedDecoder(sample, 'image/gif'), null);
        assert.equal(closedSingle, 1);
    });

    // 4. Rejecting tracks.ready closes decoder and returns null.
    let closedError = 0;
    await withGlobals({
        ImageDecoder: class {
            static async isTypeSupported() { return true; }
            constructor() {
                this.tracks = { ready: Promise.reject(new Error('corrupt')) };
            }
            close() { closedError += 1; }
        },
    }, async () => {
        assert.equal(await openAnimatedDecoder(sample, 'image/gif'), null);
        assert.equal(closedError, 1);
    });
});

test('decodeAnimatedFrame distinguishes dimension limit violations from decoder failures and always closes VideoFrame', async () => {
    const { FakeOffscreenCanvas } = makeFakeCanvasEnv();
    let frameClosed = 0;

    await withGlobals({ OffscreenCanvas: FakeOffscreenCanvas }, async () => {
        const oversizedSession = {
            decoder: {
                async decode() {
                    return {
                        image: {
                            displayWidth: 100,
                            displayHeight: 4,
                            duration: 50_000,
                            close() { frameClosed += 1; },
                        },
                    };
                },
            },
            canvas: null,
            context: null,
            width: 0,
            height: 0,
        };

        await assert.rejects(
            () => decodeAnimatedFrame(oversizedSession, 0, 64),
            (err) => err.runeLimit === true && /over 64 pixels/.test(err.message),
        );
        assert.equal(frameClosed, 1, 'oversized VideoFrame must still be closed');

        const truncatedSession = {
            decoder: {
                async decode() {
                    throw new RangeError('frame out of range');
                },
            },
            canvas: null,
            context: null,
            width: 0,
            height: 0,
        };

        await assert.rejects(
            () => decodeAnimatedFrame(truncatedSession, 1, 8192),
            (err) => err.runeLimit !== true,
        );
    });
});

test('decodeImage still path continues to decode via createImageBitmap', async () => {
    const { FakeOffscreenCanvas } = makeFakeCanvasEnv();
    let bitmapClosed = 0;
    const rgba = new Uint8Array([10, 20, 30, 255]);

    await withGlobals({
        OffscreenCanvas: FakeOffscreenCanvas,
        createImageBitmap: async () => ({
            width: 1,
            height: 1,
            rgba,
            tag: 'still',
            close() { bitmapClosed += 1; },
        }),
    }, async () => {
        const [w, h, out] = await decodeImage(new Uint8Array([1, 2, 3]), 'image/webp', 8192);
        assert.equal(w, 1);
        assert.equal(h, 1);
        assert.deepEqual([...out], [10, 20, 30, 255]);
        assert.equal(bitmapClosed, 1);
    });
});

test('decodeImage passes resizeWidth/resizeHeight to createImageBitmap when provided and falls back to canvas scaling for maxSourceSide', async () => {
    const { FakeOffscreenCanvas, drawCalls } = makeFakeCanvasEnv();
    const seenOpts = [];
    let closed = 0;

    // 1. Direct createImageBitmap resize path (resizeWidth/resizeHeight provided).
    await withGlobals({
        OffscreenCanvas: FakeOffscreenCanvas,
        createImageBitmap: async (_blob, opts) => {
            seenOpts.push(opts);
            return {
                width: opts.resizeWidth,
                height: opts.resizeHeight,
                rgba: new Uint8Array(opts.resizeWidth * opts.resizeHeight * 4).fill(99),
                tag: 'resized',
                close() { closed += 1; },
            };
        },
    }, async () => {
        const [w, h, out] = await decodeImage(new Uint8Array([1, 2, 3]), 'image/jpeg', 8192, 16384, 1600, 4, 2);
        assert.equal(w, 4);
        assert.equal(h, 2);
        assert.equal(out.length, 4 * 2 * 4);
        assert.equal(seenOpts[0].resizeWidth, 4);
        assert.equal(seenOpts[0].resizeHeight, 2);
        assert.equal(seenOpts[0].resizeQuality, 'high');
        assert.equal(closed, 1);
    });

    // 2. Fallback path (no resizeWidth/resizeHeight, source > maxSide but <= maxSourceSide, scaled onto canvas).
    await withGlobals({
        OffscreenCanvas: FakeOffscreenCanvas,
        createImageBitmap: async (_blob, opts) => {
            seenOpts.push(opts);
            return {
                width: 10000,
                height: 5000,
                rgba: new Uint8Array(4 * 2 * 4).fill(77),
                tag: 'fallback-scaled',
                close() { closed += 1; },
            };
        },
    }, async () => {
        const [w, h] = await decodeImage(new Uint8Array([1, 2, 3]), 'image/avif', 8192, 16384, 4, 0, 0);
        assert.equal(w, 4);
        assert.equal(h, 2);
        assert.equal(seenOpts[1].resizeWidth, undefined);
        const lastDraw = drawCalls[drawCalls.length - 1];
        assert.equal(lastDraw.w, 4);
        assert.equal(lastDraw.h, 2);
        assert.equal(closed, 2);
    });
});

function makeStreamResponse({
    ok = true,
    status = 200,
    headers = {},
    url = 'https://example.test/assets/photo.png',
    chunks = [],
    stallAfter = -1,
} = {}) {
    const headerMap = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
    let getReaderCalls = 0;
    let bodyCancelCalls = 0;
    let readerCancelCalls = 0;
    let pulledChunks = 0;
    let lockReleased = false;

    const body = {
        async cancel() {
            bodyCancelCalls += 1;
        },
        getReader() {
            getReaderCalls += 1;
            let index = 0;
            let cancelled = false;
            return {
                async read() {
                    if (cancelled) return { done: true, value: undefined };
                    if (stallAfter >= 0 && index === stallAfter) {
                        return new Promise(() => {});
                    }
                    if (index >= chunks.length) return { done: true, value: undefined };
                    const value = chunks[index++];
                    pulledChunks += 1;
                    return { done: false, value };
                },
                async cancel() {
                    cancelled = true;
                    readerCancelCalls += 1;
                },
                releaseLock() {
                    lockReleased = true;
                },
            };
        },
    };

    return {
        response: {
            ok,
            status,
            url,
            headers: { get: (name) => headerMap.get(name.toLowerCase()) ?? null },
            body,
            async arrayBuffer() {
                throw new Error('arrayBuffer must not be called when streaming body is present');
            },
        },
        stats: () => ({ getReaderCalls, bodyCancelCalls, readerCancelCalls, pulledChunks, lockReleased }),
    };
}

test('fetchBytes streams multi-chunk responses, detects SVG, and enforces exact byte-cap boundary', async () => {
    const calls = [];
    await withGlobals({
        document: { baseURI: 'https://example.test/app/' },
        fetch: async (target, init) => {
            calls.push({ href: target.href, signal: init?.signal });
            if (target.pathname.endsWith('.svg')) {
                return makeStreamResponse({
                    url: target.href,
                    headers: { 'content-type': 'image/svg+xml; charset=utf-8', 'content-length': '6' },
                    chunks: [new Uint8Array([60, 115, 118]), new Uint8Array([103, 47, 62])],
                }).response;
            }
            return makeStreamResponse({
                url: target.href,
                headers: { 'content-type': 'image/png', 'content-length': '4' },
                chunks: [new Uint8Array([1, 2]), new Uint8Array([3, 4])],
            }).response;
        },
    }, async () => {
        const [isSvg, mime, bytes] = await fetchBytes('icons/logo.svg', 6, 5000);
        assert.equal(isSvg, true);
        assert.equal(mime, 'image/svg+xml');
        assert.deepEqual([...bytes], [60, 115, 118, 103, 47, 62]);
        assert.equal(calls[0].href, 'https://example.test/app/icons/logo.svg');
        assert.ok(calls[0].signal instanceof AbortSignal);

        const [isSvg2, mime2, bytes2] = await fetchBytes('photo.png', 4, 5000);
        assert.equal(isSvg2, false);
        assert.equal(mime2, 'image/png');
        assert.deepEqual([...bytes2], [1, 2, 3, 4]);
    });
});

test('fetchBytes rejects Content-Length over maxBytes before reading body and aborts controller', async () => {
    let seenSignal = null;
    const mock = makeStreamResponse({
        headers: { 'content-type': 'image/png', 'content-length': '1025' },
        chunks: [new Uint8Array(1025)],
    });

    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async (_target, init) => {
            seenSignal = init?.signal;
            return mock.response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('big.png', 1024, 5000),
            (err) => err.runeLimit === true && /1024 bytes/.test(err.message),
        );
        const s = mock.stats();
        assert.equal(s.getReaderCalls, 0, 'body reader must not be opened when Content-Length exceeds cap');
        assert.equal(s.bodyCancelCalls, 1, 'oversized response body must be cancelled');
        assert.equal(seenSignal.aborted, true, 'AbortController must abort on Content-Length rejection');
    });
});

test('fetchBytes aborts chunked stream without Content-Length as soon as cumulative bytes exceed maxBytes', async () => {
    let seenSignal = null;
    const mock = makeStreamResponse({
        headers: { 'content-type': 'image/webp' },
        chunks: [
            new Uint8Array([1, 2, 3, 4]),
            new Uint8Array([5, 6, 7, 8]),
            new Uint8Array([9, 10, 11]),
            new Uint8Array([12, 13, 14, 15]),
        ],
    });

    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async (_target, init) => {
            seenSignal = init?.signal;
            return mock.response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('chunked.webp', 10, 5000),
            (err) => err.runeLimit === true && /10 bytes/.test(err.message),
        );
        const s = mock.stats();
        assert.equal(s.pulledChunks, 3, 'must stop immediately on the overflowing chunk without reading chunk 4');
        assert.equal(s.readerCancelCalls, 1, 'reader must be cancelled on overflow');
        assert.equal(s.lockReleased, true, 'reader lock must be released');
        assert.equal(seenSignal.aborted, true, 'AbortController must abort on stream overflow');
    });
});

test('fetchBytes enforces streaming byte cap even when Content-Length lies with a smaller value', async () => {
    const mock = makeStreamResponse({
        headers: { 'content-type': 'image/png', 'content-length': '4' },
        chunks: [new Uint8Array(6), new Uint8Array(6)],
    });

    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async () => mock.response,
    }, async () => {
        await assert.rejects(
            () => fetchBytes('lied.png', 10, 5000),
            (err) => err.runeLimit === true && /10 bytes/.test(err.message),
        );
        assert.equal(mock.stats().readerCancelCalls, 1);
    });
});

test('fetchBytes rejects stalled headers and stalled streams on timeout and cleans up timer', async () => {
    // 1. Stalled fetch() waiting for headers.
    let headerSignal = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: (_target, init) => {
            headerSignal = init?.signal;
            return new Promise((_resolve, reject) => {
                init?.signal?.addEventListener('abort', () => reject(init.signal.reason), { once: true });
            });
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('hang-headers.png', 1024, 25),
            (err) => err.name === 'TimeoutError' && /timed out/.test(err.message),
        );
        assert.equal(headerSignal.aborted, true);
    });

    // 2. Stalled stream mid-body.
    let bodySignal = null;
    const stalled = makeStreamResponse({
        headers: { 'content-type': 'image/png' },
        chunks: [new Uint8Array([1, 2]), new Uint8Array([3, 4])],
        stallAfter: 1,
    });
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async (_target, init) => {
            bodySignal = init?.signal;
            return stalled.response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('hang-body.png', 1024, 25),
            (err) => err.name === 'TimeoutError' && /timed out/.test(err.message),
        );
        assert.equal(bodySignal.aborted, true);
        assert.ok(stalled.stats().readerCancelCalls >= 1);
        assert.equal(stalled.stats().lockReleased, true);
    });
});

test('cancelFetch and external AbortSignal abort in-flight fetches and prevent starting pre-aborted fetches', async () => {
    // 1. cancelFetch(cancelId) aborts an in-flight fetch (mirrors State::drop on wasm32).
    let seenSignal = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: (_target, init) => {
            seenSignal = init?.signal;
            return new Promise((_resolve, reject) => {
                init?.signal?.addEventListener('abort', () => reject(init.signal.reason), { once: true });
            });
        },
    }, async () => {
        const promise = fetchBytes('cancelled.png', 1024, 5000, 42);
        cancelFetch(42);
        cancelFetch(42); // idempotent second call
        await assert.rejects(() => promise, (err) => err.name === 'AbortError');
        assert.equal(seenSignal.aborted, true);
    });

    // 2. Pre-aborted external AbortSignal never invokes fetch.
    let fetchCalls = 0;
    const preAborted = new AbortController();
    preAborted.abort(new Error('caller gone'));
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async () => {
            fetchCalls += 1;
            return makeStreamResponse().response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('never.png', 1024, 5000, 0, preAborted.signal),
            /caller gone/,
        );
        assert.equal(fetchCalls, 0);
    });

    // 3. External AbortSignal aborting mid-flight cancels fetch.
    const ext = new AbortController();
    let midSignal = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: (_target, init) => {
            midSignal = init?.signal;
            return new Promise(() => {});
        },
    }, async () => {
        const promise = fetchBytes('ext-cancel.png', 1024, 5000, 0, ext.signal);
        ext.abort();
        await assert.rejects(() => promise, (err) => err.name === 'AbortError');
        assert.equal(midSignal.aborted, true);
    });
});

test('fetchBytes cancels non-OK response bodies and rejects invalid cap/timeout arguments', async () => {
    const mock = makeStreamResponse({ ok: false, status: 404 });
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async () => mock.response,
    }, async () => {
        await assert.rejects(() => fetchBytes('missing.png', 1024, 5000), /HTTP 404/);
        assert.equal(mock.stats().bodyCancelCalls, 1);
        await assert.rejects(() => fetchBytes('a.png', Number.NaN, 5000), RangeError);
        await assert.rejects(() => fetchBytes('a.png', -1, 5000), RangeError);
        await assert.rejects(() => fetchBytes('a.png', 1024, 0), RangeError);
        await assert.rejects(() => fetchBytes('a.png', 1024, Number.POSITIVE_INFINITY), RangeError);
    });
});

test('fetchBytesStrict enforces redirect: error and rejects redirected responses', async () => {
    const seenInits = [];
    await withGlobals({
        document: { baseURI: 'https://example.test/app/' },
        fetch: async (target, init) => {
            seenInits.push(init);
            if (target.pathname.endsWith('/ok.json')) {
                return makeStreamResponse({
                    url: target.href.split('#')[0],
                    headers: { 'content-type': 'application/json', 'content-length': '2' },
                    chunks: [new Uint8Array([123, 125])],
                }).response;
            }
            const mock = makeStreamResponse({
                url: 'https://169.254.169.254/latest/meta-data/',
                headers: { 'content-type': 'application/json' },
                chunks: [new Uint8Array([123, 125])],
            });
            mock.response.redirected = true;
            return mock.response;
        },
    }, async () => {
        const [, , bytes] = await fetchBytesStrict('ok.json', 1024, 5000);
        assert.deepEqual([...bytes], [123, 125]);
        assert.equal(seenInits[0]?.redirect, 'error');

        const [, , fragBytes] = await fetchBytesStrict('ok.json#section', 1024, 5000);
        assert.deepEqual([...fragBytes], [123, 125]);
        assert.equal(seenInits[1]?.redirect, 'error');

        await assert.rejects(
            () => fetchBytesStrict('redirect.json', 1024, 5000),
            (err) => err.runeRedirect === true && /redirects are disallowed/.test(err.message),
        );
        assert.equal(seenInits[2]?.redirect, 'error');
    });
});

test('decodeSvg rasterizes SVG via isolated Image + Canvas 2D, enforces natural dims/timeout, falls back from null OffscreenCanvas 2D, and revokes URLs', async () => {
    const { FakeOffscreenCanvas, clearCalls, drawCalls } = makeFakeCanvasEnv();
    const createdBlobs = [];
    const revokedUrls = [];
    const clearedSrcs = [];
    const rgba = new Uint8Array(4 * 2 * 4);
    for (let i = 0; i < rgba.length; i += 4) {
        rgba[i] = 32;
        rgba[i + 1] = 96;
        rgba[i + 2] = 160;
        rgba[i + 3] = 255;
    }

    let nextUrlId = 0;
    const origCreateObjectURL = URL.createObjectURL;
    const origRevokeObjectURL = URL.revokeObjectURL;
    URL.createObjectURL = (blob) => {
        createdBlobs.push(blob);
        return `blob:fake-svg-${++nextUrlId}`;
    };
    URL.revokeObjectURL = (u) => {
        revokedUrls.push(u);
    };

    let mode = 'ok';
    let fakeNatW = 8;
    let fakeNatH = 4;
    let fakeRgba = rgba;
    class FakeImage {
        set src(value) {
            this._src = value;
            if (value === '') {
                clearedSrcs.push(true);
                return;
            }
            this.naturalWidth = fakeNatW;
            this.naturalHeight = fakeNatH;
            this.rgba = fakeRgba;
            this.tag = 'svg-img';
            if (mode === 'hang') return;
            queueMicrotask(() => {
                if (mode === 'error') this.onerror?.(new Error('bad svg'));
                else this.onload?.();
            });
        }
        get src() {
            return this._src;
        }
    }

    try {
        await withGlobals({ OffscreenCanvas: FakeOffscreenCanvas, Image: FakeImage }, async () => {
            const svgText = '<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"/>';
            const wasmView = new TextEncoder().encode(svgText);
            const promise = decodeSvg(wasmView, 4, 2, 4096);
            // Simulate wasm linear memory mutation immediately after synchronous entry.
            wasmView.fill(0);

            const [w, h, out] = await promise;
            assert.equal(w, 4);
            assert.equal(h, 2);
            assert.deepEqual([...out], [...rgba]);
            assert.equal(createdBlobs.length, 1);
            assert.equal(createdBlobs[0].type, 'image/svg+xml;charset=utf-8');
            assert.equal(await createdBlobs[0].text(), svgText);
            assert.deepEqual(revokedUrls, ['blob:fake-svg-1']);
            assert.equal(clearedSrcs.length, 1);
            assert.deepEqual(clearCalls, [[0, 0, 4, 2]]);
            assert.deepEqual(drawCalls, [{ x: 0, y: 0, w: 4, h: 2, tag: 'svg-img' }]);

            // decodeImage with explicit resizeWidth/resizeHeight routes to decodeSvg.
            const [w2, h2] = await decodeImage(new TextEncoder().encode(svgText), 'image/svg+xml', 4096, 4096, 0, 4, 2);
            assert.equal(w2, 4);
            assert.equal(h2, 2);

            // decodeImage with resizeWidth == 0 && resizeHeight == 0 preserves natural aspect ratio
            // (both unclamped and clamped by maxRasterPx).
            fakeNatW = 8;
            fakeNatH = 4;
            fakeRgba = new Uint8Array(8 * 4 * 4).fill(77);
            const [nw1, nh1] = await decodeImage(new TextEncoder().encode(svgText), 'image/svg+xml', 4096, 4096, 0, 0, 0);
            assert.equal(nw1, 8);
            assert.equal(nh1, 4);
            fakeRgba = rgba;
            const [nw2, nh2] = await decodeImage(new TextEncoder().encode(svgText), 'image/svg+xml', 4096, 4096, 4, 0, 0);
            assert.equal(nw2, 4);
            assert.equal(nh2, 2);

            // Zero natural dimensions fail cleanly and revoke object URL.
            fakeNatW = 0;
            fakeNatH = 0;
            await assert.rejects(() => decodeSvg(new Uint8Array([60, 115]), 4, 2, 4096), /zero natural dimensions/);
            fakeNatW = 8;
            fakeNatH = 4;

            // Failed SVG load still revokes the object URL and clears img.src.
            mode = 'error';
            await assert.rejects(() => decodeSvg(new Uint8Array([60, 115]), 4, 2, 4096), /SVG failed to decode/);

            // Stalled SVG load times out cleanly and revokes the object URL.
            mode = 'hang';
            await assert.rejects(
                () => decodeSvg(new Uint8Array([60, 115]), 4, 2, 4096, 25),
                (err) => err.name === 'TimeoutError' && /timed out/.test(err.message),
            );
            mode = 'ok';
            assert.equal(revokedUrls.length, createdBlobs.length);
            assert.equal(clearedSrcs.length, createdBlobs.length);

            // Sub-pixel (< 1 after trunc), oversized, and invalid maxSide reject before creating a Blob URL.
            const beforeRejects = createdBlobs.length;
            await assert.rejects(() => decodeSvg(new Uint8Array([60]), 5000, 2, 4096), /over 4096 pixels/);
            await assert.rejects(() => decodeSvg(new Uint8Array([60]), 0.5, 2, 4096), /invalid SVG target dimensions/);
            await assert.rejects(() => decodeSvg(new Uint8Array([60]), 4, 2, 0), /invalid SVG maxSide/);
            await assert.rejects(() => decodeSvg(new Uint8Array([60]), 4, 2, Number.NaN), /invalid SVG maxSide/);
            assert.equal(createdBlobs.length, beforeRejects);
        });

        // Safari 16.4-16.6: OffscreenCanvas exists but getContext('2d') returns null -> fall back to document canvas.
        let domCanvasUsed = 0;
        class Null2dOffscreenCanvas {
            constructor(width, height) {
                this.width = width;
                this.height = height;
            }
            getContext() {
                return null;
            }
        }
        const fakeDocument = {
            createElement(tag) {
                assert.equal(tag, 'canvas');
                domCanvasUsed += 1;
                return {
                    width: 0,
                    height: 0,
                    getContext(kind) {
                        assert.equal(kind, '2d');
                        const inner = new FakeOffscreenCanvas(this.width, this.height);
                        return inner.getContext(kind);
                    },
                };
            },
        };
        await withGlobals(
            { OffscreenCanvas: Null2dOffscreenCanvas, document: fakeDocument, Image: FakeImage },
            async () => {
                fakeNatW = 4;
                fakeNatH = 2;
                fakeRgba = rgba;
                const [w, h, out] = await decodeSvg(new Uint8Array([60, 115]), 4, 2, 4096);
                assert.equal(w, 4);
                assert.equal(h, 2);
                assert.deepEqual([...out], [...rgba]);
                assert.equal(domCanvasUsed, 1);
            },
        );
    } finally {
        URL.createObjectURL = origCreateObjectURL;
        URL.revokeObjectURL = origRevokeObjectURL;
    }
});
