import assert from 'node:assert/strict';
import test from 'node:test';

import {
    closeAnimatedDecoder,
    decodeAnimatedFrame,
    decodeImage,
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