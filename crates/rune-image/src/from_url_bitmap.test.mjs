import assert from 'node:assert/strict';
import test from 'node:test';

import {
    acquireBitmapGpuSource,
    closeBitmap,
    decodeStillImage,
    liveBitmapCount,
    readBitmapRgba,
    releaseBitmapGpuSource,
} from './from_url.js';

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
            releaseBitmapGpuSource();
            for (const [key, desc] of saved.entries()) {
                if (desc === undefined) delete globalThis[key];
                else Object.defineProperty(globalThis, key, desc);
            }
        });
}

function makeFakeBitmap(width, height, tag = 'bmp', fill = [12, 34, 56, 255]) {
    const bmp = {
        width,
        height,
        tag,
        fill,
        closed: 0,
        close() {
            this.closed += 1;
        },
    };
    return bmp;
}

function makeTrackingCanvasEnv() {
    const created = [];
    const contextOpts = [];
    const draws = [];
    const readbacks = [];

    class FakeOffscreenCanvas {
        constructor(width, height) {
            this.width = width;
            this.height = height;
            this.initialWidth = width;
            this.initialHeight = height;
            created.push(this);
        }

        getContext(kind, opts) {
            assert.equal(kind, '2d');
            contextOpts.push(opts);
            return {
                clearRect: () => {},
                drawImage: (source, x, y, w, h) => {
                    draws.push({ source, x, y, w, h });
                    this._lastSource = source;
                },
                getImageData: (x, y, w, h) => {
                    readbacks.push({ x, y, w, h });
                    const data = new Uint8ClampedArray(w * h * 4);
                    const px = this._lastSource?.fill ?? [0, 0, 0, 255];
                    for (let i = 0; i < data.length; i += 4) {
                        data[i] = px[0];
                        data[i + 1] = px[1];
                        data[i + 2] = px[2];
                        data[i + 3] = px[3];
                    }
                    return { data };
                },
            };
        }
    }

    return { FakeOffscreenCanvas, created, contextOpts, draws, readbacks };
}

test('decodeStillImage keeps > 512 px still as live ImageBitmap with zero canvas or readback', async () => {
    const baseCount = liveBitmapCount();
    let canvasConstructed = false;
    class ForbiddenCanvas {
        constructor() {
            canvasConstructed = true;
            throw new Error('must not construct canvas for > 512 px still');
        }
    }
    const bmp = makeFakeBitmap(1024, 768, 'hero');
    const calls = [];
    await withGlobals(
        {
            OffscreenCanvas: ForbiddenCanvas,
            document: undefined,
            createImageBitmap: async (input, opts) => {
                calls.push({ input, opts });
                return bmp;
            },
        },
        async () => {
            const [w, h, id, rgba] = await decodeStillImage(new Uint8Array([1, 2, 3]), 'image/jpeg', 4096);
            assert.equal(w, 1024);
            assert.equal(h, 768);
            assert.equal(typeof id, 'number');
            assert.ok(Number.isInteger(id) && id >= 1 && id <= 0xffff_ffff);
            assert.equal(rgba, null);
            assert.equal(canvasConstructed, false);
            assert.equal(bmp.closed, 0);
            assert.equal(liveBitmapCount(), baseCount + 1);
            assert.deepEqual(calls[0].opts, {
                imageOrientation: 'from-image',
                colorSpaceConversion: 'default',
            });

            closeBitmap(id);
            assert.equal(bmp.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
            // Double-close and closing 0 / unknown ids are no-ops.
            closeBitmap(id);
            closeBitmap(0);
            closeBitmap(999_999);
            assert.equal(bmp.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
        },
    );
});

test('decodeStillImage keeps <= 512 px still on RGBA path and closes temporary bitmap', async () => {
    const baseCount = liveBitmapCount();
    const env = makeTrackingCanvasEnv();
    const bmp = makeFakeBitmap(4, 2, 'icon', [200, 100, 50, 255]);
    await withGlobals(
        {
            OffscreenCanvas: env.FakeOffscreenCanvas,
            createImageBitmap: async () => bmp,
        },
        async () => {
            const [w, h, id, rgba] = await decodeStillImage(new Uint8Array([9]), 'image/png', 4096);
            assert.equal(w, 4);
            assert.equal(h, 2);
            assert.equal(id, 0);
            assert.ok(rgba instanceof Uint8Array);
            assert.equal(rgba.byteLength, 4 * 2 * 4);
            assert.deepEqual([...rgba.slice(0, 4)], [200, 100, 50, 255]);
            assert.equal(bmp.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
            assert.equal(env.readbacks.length, 1);
            assert.deepEqual(env.contextOpts[0], { willReadFrequently: true });
            assert.equal(env.created[0].width, 0);
            assert.equal(env.created[0].height, 0);
        },
    );
});

test('decodeStillImage resizes off-thread when !useResize and maxRasterPx shrinks > 512 px still', async () => {
    const baseCount = liveBitmapCount();
    const env = makeTrackingCanvasEnv();
    const raw = makeFakeBitmap(4000, 2000, 'raw');
    const resized = makeFakeBitmap(1000, 500, 'resized');
    const calls = [];
    await withGlobals(
        {
            OffscreenCanvas: env.FakeOffscreenCanvas,
            createImageBitmap: async (input, opts) => {
                calls.push({ input, opts });
                if (calls.length === 1) return raw;
                assert.equal(input, raw);
                assert.equal(raw.closed, 0);
                return resized;
            },
        },
        async () => {
            const [w, h, id, rgba] = await decodeStillImage(
                new Uint8Array([7]),
                'image/webp',
                4096,
                8192,
                1000,
                0,
                0,
            );
            assert.equal(w, 1000);
            assert.equal(h, 500);
            assert.ok(id >= 1);
            assert.equal(rgba, null);
            assert.equal(raw.closed, 1, 'unscaled bitmap must close immediately after resize');
            assert.equal(resized.closed, 0);
            assert.equal(env.created.length, 0, 'must not allocate 2D canvas for off-thread resize');
            assert.deepEqual(calls[1].opts, {
                resizeWidth: 1000,
                resizeHeight: 500,
                resizeQuality: 'high',
            });
            closeBitmap(id);
            assert.equal(resized.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
        },
    );
});

test('decodeStillImage closes bitmap on validation errors and second-stage resize failures', async () => {
    const baseCount = liveBitmapCount();
    const env = makeTrackingCanvasEnv();
    const cases = [
        { name: 'zero width', bmp: makeFakeBitmap(0, 600), args: [4096, 4096, 0, 0, 0] },
        { name: 'zero height', bmp: makeFakeBitmap(600, 0), args: [4096, 4096, 0, 0, 0] },
        { name: 'over maxSide', bmp: makeFakeBitmap(4097, 600), args: [4096, 4096, 0, 0, 0] },
        { name: 'over maxSourceSide', bmp: makeFakeBitmap(9000, 600), args: [4096, 8192, 1024, 0, 0] },
        { name: 'over maxSourceSide unscaled', bmp: makeFakeBitmap(2048, 600), args: [4096, 1024, 0, 0, 0] },
    ];
    for (const tc of cases) {
        await withGlobals(
            { OffscreenCanvas: env.FakeOffscreenCanvas, createImageBitmap: async () => tc.bmp },
            async () => {
                await assert.rejects(
                    () => decodeStillImage(new Uint8Array([1]), 'image/png', ...tc.args),
                    Error,
                    tc.name,
                );
                assert.equal(tc.bmp.closed, 1, `${tc.name}: bitmap must be closed on throw`);
                assert.equal(liveBitmapCount(), baseCount);
            },
        );
    }

    const raw = makeFakeBitmap(4000, 2000, 'raw-fail');
    let step = 0;
    await withGlobals(
        {
            OffscreenCanvas: env.FakeOffscreenCanvas,
            createImageBitmap: async () => {
                step += 1;
                if (step === 1) return raw;
                throw new Error('resize boom');
            },
        },
        async () => {
            await assert.rejects(
                () => decodeStillImage(new Uint8Array([1]), 'image/jpeg', 4096, 8192, 1024, 0, 0),
                /resize boom/,
            );
            assert.equal(raw.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
        },
    );
});

test('readBitmapRgba reads scaled RGBA without closing bitmap and clears scratch canvas', async () => {
    const env = makeTrackingCanvasEnv();
    const bmp = makeFakeBitmap(1024, 512, 'photo', [10, 20, 30, 128]);
    await withGlobals(
        { OffscreenCanvas: env.FakeOffscreenCanvas, createImageBitmap: async () => bmp },
        async () => {
            const [, , id] = await decodeStillImage(new Uint8Array([1]), 'image/png', 4096);
            const rgba = readBitmapRgba(id, 64, 32);
            assert.ok(rgba instanceof Uint8Array);
            assert.equal(rgba.byteLength, 64 * 32 * 4);
            assert.deepEqual([...rgba.slice(0, 4)], [10, 20, 30, 128]);
            assert.equal(bmp.closed, 0, 'readBitmapRgba must leave bitmap open');
            assert.deepEqual(env.contextOpts[0], { willReadFrequently: true });
            assert.equal(env.created[0].width, 0);
            assert.equal(env.created[0].height, 0);

            closeBitmap(id);
            assert.equal(readBitmapRgba(id, 64, 32), null);
        },
    );
});

test('acquireBitmapGpuSource returns bitmap directly on exact match and GPU-accelerated canvas when clamped', async () => {
    const env = makeTrackingCanvasEnv();
    const bmp = makeFakeBitmap(2048, 1024, 'wide');
    await withGlobals(
        { OffscreenCanvas: env.FakeOffscreenCanvas, createImageBitmap: async () => bmp },
        async () => {
            const [, , id] = await decodeStillImage(new Uint8Array([1]), 'image/jpeg', 4096);

            const direct = acquireBitmapGpuSource(id, 2048, 1024);
            assert.equal(direct, bmp);
            assert.equal(env.created.length, 0);
            releaseBitmapGpuSource();

            const clamped = acquireBitmapGpuSource(id, 1024, 512);
            assert.equal(env.created.length, 1);
            assert.equal(clamped, env.created[0]);
            assert.equal(clamped.width, 1024);
            assert.equal(clamped.height, 512);
            assert.deepEqual(env.contextOpts[0], { willReadFrequently: false });
            assert.equal(env.readbacks.length, 0);

            releaseBitmapGpuSource();
            assert.equal(clamped.width, 0);
            assert.equal(clamped.height, 0);
            assert.equal(bmp.closed, 0);

            closeBitmap(id);
            assert.equal(acquireBitmapGpuSource(id, 2048, 1024), null);
        },
    );
});

test('decodeStillImage with allowBitmap = false takes RGBA path even above 512 px and closes bitmap', async () => {
    const baseCount = liveBitmapCount();
    const env = makeTrackingCanvasEnv();
    const bmp = makeFakeBitmap(516, 2, 'translucent', [255, 255, 255, 128]);
    await withGlobals(
        { OffscreenCanvas: env.FakeOffscreenCanvas, createImageBitmap: async () => bmp },
        async () => {
            const [w, h, id, rgba] = await decodeStillImage(
                new Uint8Array([1]),
                'image/png',
                4096,
                4096,
                0,
                0,
                0,
                false,
            );
            assert.equal(w, 516);
            assert.equal(h, 2);
            assert.equal(id, 0);
            assert.ok(rgba instanceof Uint8Array);
            assert.equal(rgba.byteLength, 516 * 2 * 4);
            assert.deepEqual([...rgba.slice(0, 4)], [255, 255, 255, 128]);
            assert.equal(bmp.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
            assert.equal(env.readbacks.length, 1);
            assert.equal(env.created[0].width, 0);
            assert.equal(env.created[0].height, 0);
        },
    );
});

test('decodeStillImage registers > 512 px bitmap only after nextTask resolves and closes it if nextTask rejects', async () => {
    const baseCount = liveBitmapCount();
    const bmpOk = makeFakeBitmap(800, 600, 'yield-ok');
    let releaseYield;
    let yieldStarted;
    const yieldGate = new Promise((r) => { yieldStarted = r; });
    await withGlobals(
        {
            OffscreenCanvas: undefined,
            document: undefined,
            createImageBitmap: async () => bmpOk,
            scheduler: {
                yield: () => new Promise((resolve) => {
                    releaseYield = resolve;
                    yieldStarted();
                }),
            },
        },
        async () => {
            const pending = decodeStillImage(new Uint8Array([1]), 'image/jpeg', 4096, 4096, 0, 0, 0, true);
            await yieldGate;
            assert.equal(liveBitmapCount(), baseCount, 'bitmap must not be registered before nextTask resolves');
            assert.equal(bmpOk.closed, 0);
            releaseYield();
            const [w, h, id, rgba] = await pending;
            assert.equal(w, 800);
            assert.equal(h, 600);
            assert.ok(id >= 1);
            assert.equal(rgba, null);
            assert.equal(liveBitmapCount(), baseCount + 1);
            closeBitmap(id);
            assert.equal(bmpOk.closed, 1);
            assert.equal(liveBitmapCount(), baseCount);
        },
    );

    const bmpErr = makeFakeBitmap(800, 600, 'yield-abort');
    await withGlobals(
        {
            OffscreenCanvas: undefined,
            document: undefined,
            createImageBitmap: async () => bmpErr,
            scheduler: {
                yield: () => Promise.reject(new Error('yield aborted')),
            },
        },
        async () => {
            await assert.rejects(
                () => decodeStillImage(new Uint8Array([1]), 'image/jpeg', 4096, 4096, 0, 0, 0, true),
                /yield aborted/,
            );
            assert.equal(bmpErr.closed, 1, 'bitmap must close when nextTask rejects');
            assert.equal(liveBitmapCount(), baseCount, 'liveBitmaps must not leak on rejected yield');
        },
    );
});
