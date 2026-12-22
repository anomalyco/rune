import assert from 'node:assert/strict';
import test from 'node:test';
import { isMobileHost, putRgbaStrip } from './cpu_canvas.js';

function makeImageData(width, height, fill = 0) {
    const data = new Uint8ClampedArray(width * height * 4);
    data.fill(fill);
    return { width, height, data };
}

function makeCtx() {
    const calls = [];
    return {
        calls,
        putImageData(imageData, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH) {
            calls.push({ imageData, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH });
        },
    };
}

function makeVirtualCanvas(cw, ch, fill = 0x33) {
    const pixels = new Uint8ClampedArray(cw * ch * 4);
    pixels.fill(fill);
    const calls = [];
    return {
        pixels,
        calls,
        putImageData(imageData, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH) {
            calls.push({ dx, dy, dirtyX, dirtyY, dirtyW, dirtyH });
            for (let sy = dirtyY; sy < dirtyY + dirtyH; sy++) {
                for (let sx = dirtyX; sx < dirtyX + dirtyW; sx++) {
                    const srcOff = (sy * imageData.width + sx) * 4;
                    const dstOff = ((dy + sy) * cw + (dx + sx)) * 4;
                    pixels[dstOff] = imageData.data[srcOff];
                    pixels[dstOff + 1] = imageData.data[srcOff + 1];
                    pixels[dstOff + 2] = imageData.data[srcOff + 2];
                    pixels[dstOff + 3] = imageData.data[srcOff + 3];
                }
            }
        },
    };
}

test('putRgbaStrip copies a full-width RGBA strip in one putImageData call', () => {
    const w = 4;
    const h = 3;
    const rgba = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            rgba[p] = 200 + x;
            rgba[p + 1] = 20 + y;
            rgba[p + 2] = 10 + x;
            rgba[p + 3] = 0xff;
        }
    }
    const image = makeImageData(w, h, 0xaa);
    const ctx = makeCtx();

    assert.equal(putRgbaStrip(ctx, image, rgba, 0, 0, w, h), true);
    assert.equal(ctx.calls.length, 1);
    assert.deepEqual(ctx.calls[0], {
        imageData: image,
        dx: 0,
        dy: 0,
        dirtyX: 0,
        dirtyY: 0,
        dirtyW: w,
        dirtyH: h,
    });
    assert.deepEqual([...image.data], [...rgba]);
});

test('putRgbaStrip scatters a sub-width strip into ImageData and leaves surrounding pixels untouched', () => {
    const w = 6;
    const stripH = 5;
    const x0 = 2;
    const dstY = 10;
    const rw = 3;
    const chunkH = 2;
    const rgba = new Uint8Array(rw * chunkH * 4);
    for (let row = 0; row < chunkH; row++) {
        for (let col = 0; col < rw; col++) {
            const p = (row * rw + col) * 4;
            rgba[p] = 100 + col;
            rgba[p + 1] = (dstY + row) * 10;
            rgba[p + 2] = (x0 + col) * 20;
            rgba[p + 3] = 250;
        }
    }
    const image = makeImageData(w, stripH, 0x55);
    const ctx = makeCtx();

    assert.equal(putRgbaStrip(ctx, image, rgba, x0, dstY, rw, chunkH), true);
    assert.equal(ctx.calls.length, 1);
    assert.deepEqual(ctx.calls[0], {
        imageData: image,
        dx: 0,
        dy: dstY,
        dirtyX: x0,
        dirtyY: 0,
        dirtyW: rw,
        dirtyH: chunkH,
    });
    for (let sy = 0; sy < stripH; sy++) {
        for (let x = 0; x < w; x++) {
            const p = (sy * w + x) * 4;
            const inside = x >= x0 && x < x0 + rw && sy < chunkH;
            const got = [image.data[p], image.data[p + 1], image.data[p + 2], image.data[p + 3]];
            if (inside) {
                const sp = (sy * rw + (x - x0)) * 4;
                assert.deepEqual(got, [rgba[sp], rgba[sp + 1], rgba[sp + 2], rgba[sp + 3]], `strip (${x},${sy})`);
            } else {
                assert.deepEqual(got, [0x55, 0x55, 0x55, 0x55], `untouched (${x},${sy})`);
            }
        }
    }
});

test('putRgbaStrip handles unaligned byteOffset, oversized input, and does not retain rgbaBytes', () => {
    const w = 3;
    const h = 2;
    const backing = new ArrayBuffer(w * h * 4 + 7);
    const view = new Uint8Array(backing, 1, w * h * 4 + 4);
    view.fill(0x22);
    view.set([0x56, 0x34, 0x12, 0xfe], 0);

    const image = makeImageData(w, h, 0);
    const ctx = makeCtx();

    // Oversized full-width strip slices to exact needBytes without throwing.
    assert.equal(putRgbaStrip(ctx, image, view, 0, 0, w, h), true);
    assert.deepEqual([...image.data.slice(0, 4)], [0x56, 0x34, 0x12, 0xfe]);

    // Mutating caller's view afterwards never corrupts ImageData (no retained reference).
    view.fill(0x00);
    assert.deepEqual([...image.data.slice(0, 4)], [0x56, 0x34, 0x12, 0xfe]);
});

test('putRgbaStrip rejects invalid, empty, out-of-bounds, or null inputs without calling putImageData', () => {
    const image = makeImageData(4, 4, 0);
    const rgba = new Uint8Array(4 * 4 * 4);
    const ctx = makeCtx();

    assert.equal(putRgbaStrip(null, image, rgba, 0, 0, 4, 2), false);
    assert.equal(putRgbaStrip(ctx, null, rgba, 0, 0, 4, 2), false);
    assert.equal(putRgbaStrip(ctx, image, null, 0, 0, 4, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, 0, 0, 0, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, 0, 0, 2, 0), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, -1, 0, 2, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, 0, -1, 2, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, 3, 0, 2, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, 0, 0, 4, 5), false);
    assert.equal(putRgbaStrip(ctx, image, rgba.subarray(0, 4), 0, 0, 4, 2), false);
    assert.equal(putRgbaStrip(ctx, image, rgba, NaN, 0, 2, 2), false);
    assert.equal(ctx.calls.length, 0);
});

test('putRgbaStrip uploads full and partial multi-strip (> 256 rows) frames with exact pixel placement', () => {
    const w = 10;
    const h = 600;
    const stripH = 256;
    const fullRgba = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            fullRgba[p] = (x * 23 + (y >>> 2)) & 0xff;
            fullRgba[p + 1] = (y * 7 + x) & 0xff;
            fullRgba[p + 2] = (x * 19 + y) & 0xff;
            fullRgba[p + 3] = 0xff;
        }
    }

    // 1. Full 10 x 600 upload across 3 strips (256 + 256 + 88).
    const strip = makeImageData(w, stripH, 0xaa);
    const fullCtx = makeVirtualCanvas(w, h, 0x00);
    for (let y0 = 0; y0 < h; y0 += stripH) {
        const chunkH = Math.min(stripH, h - y0);
        const slice = fullRgba.subarray(y0 * w * 4, (y0 + chunkH) * w * 4);
        assert.equal(putRgbaStrip(fullCtx, strip, slice, 0, y0, w, chunkH), true);
    }
    assert.deepEqual(fullCtx.calls, [
        { dx: 0, dy: 0, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 256 },
        { dx: 0, dy: 256, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 256 },
        { dx: 0, dy: 512, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 88 },
    ]);
    assert.deepEqual([...fullCtx.pixels], [...fullRgba]);

    // 2. Partial non-zero dirty rect [2..7) x [40..580) across 3 strips (256 + 256 + 28).
    const x0 = 2;
    const y0 = 40;
    const rw = 5;
    const rh = 540;
    const partialCtx = makeVirtualCanvas(w, h, 0x33);
    for (let rowOff = 0; rowOff < rh; rowOff += stripH) {
        const chunkH = Math.min(stripH, rh - rowOff);
        const packed = new Uint8Array(rw * chunkH * 4);
        for (let r = 0; r < chunkH; r++) {
            const srcStart = ((y0 + rowOff + r) * w + x0) * 4;
            packed.set(fullRgba.subarray(srcStart, srcStart + rw * 4), r * rw * 4);
        }
        assert.equal(putRgbaStrip(partialCtx, strip, packed, x0, y0 + rowOff, rw, chunkH), true);
    }
    assert.deepEqual(partialCtx.calls, [
        { dx: 0, dy: 40, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 256 },
        { dx: 0, dy: 296, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 256 },
        { dx: 0, dy: 552, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 28 },
    ]);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            const inside = x >= x0 && x < x0 + rw && y >= y0 && y < y0 + rh;
            const got = [...partialCtx.pixels.slice(p, p + 4)];
            if (inside) {
                assert.deepEqual(got, [...fullRgba.slice(p, p + 4)], `partial (${x},${y})`);
            } else {
                assert.deepEqual(got, [0x33, 0x33, 0x33, 0x33], `untouched (${x},${y})`);
            }
        }
    }
});

test('putRgbaStrip uploads a native permanent 3x-phone buffer (1320 x 2868) in 12 bounded 256-row strips', () => {
    const w = 1320;
    const h = 2868;
    const stripH = 256;
    const strip = makeImageData(w, stripH, 0);
    const ctx = makeCtx();
    for (let y0 = 0; y0 < h; y0 += stripH) {
        const chunkH = Math.min(stripH, h - y0);
        const rgba = new Uint8Array(w * chunkH * 4);
        if (y0 === 0) rgba.set([33, 22, 11, 255], 0);
        if (y0 + chunkH === h) rgba.set([66, 55, 44, 255], (chunkH - 1) * w * 4);
        assert.equal(putRgbaStrip(ctx, strip, rgba, 0, y0, w, chunkH), true);
    }
    assert.equal(ctx.calls.length, 12);
    assert.deepEqual(ctx.calls[0], { imageData: strip, dx: 0, dy: 0, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 256 });
    assert.deepEqual(ctx.calls[11], { imageData: strip, dx: 0, dy: 11 * 256, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 52 });
    const lastInStrip = 51 * w * 4;
    assert.deepEqual([...strip.data.slice(lastInStrip, lastInStrip + 4)], [66, 55, 44, 255]);
});

test('putRgbaStrip ignores hidden/released ImageData and uploads cleanly into a reallocated strip after resume', () => {
    const w = 16;
    const h = 10;
    const rgba = new Uint8Array(w * h * 4);
    for (let i = 0; i < rgba.length; i += 4) {
        rgba[i] = (100 + (i >>> 2)) & 0xff;
        rgba[i + 1] = 19;
        rgba[i + 2] = 7;
        rgba[i + 3] = 255;
    }
    const ctx = makeCtx();
    assert.equal(putRgbaStrip(ctx, null, new Uint8Array(0), 0, 0, 0, 0), false);
    assert.equal(ctx.calls.length, 0);

    const reallocated = makeImageData(w, 4, 0);
    for (let y0 = 0; y0 < h; y0 += 4) {
        const chunkH = Math.min(4, h - y0);
        assert.equal(putRgbaStrip(ctx, reallocated, rgba.subarray(y0 * w * 4, (y0 + chunkH) * w * 4), 0, y0, w, chunkH), true);
    }
    assert.deepEqual(ctx.calls.map((c) => [c.dy, c.dirtyH]), [[0, 4], [4, 4], [8, 2]]);
    const lastRowInStrip = w * 4;
    const lastRowInSrc = 9 * w * 4;
    assert.deepEqual([...reallocated.data.slice(lastRowInStrip, lastRowInStrip + 4)], [...rgba.slice(lastRowInSrc, lastRowInSrc + 4)]);
});

test('putRgbaStrip copies directly into Uint8ClampedArray without reading data.buffer or dropping byteOffset', () => {
    const w = 4;
    const h = 3;
    const backing = new ArrayBuffer(w * h * 4 + 12);
    const sentinel = new Uint8Array(backing);
    sentinel.fill(0xee);
    const data = new Uint8ClampedArray(backing, 8, w * h * 4);
    data.fill(0x11);
    Object.defineProperty(data, 'buffer', {
        get() {
            throw new Error('putRgbaStrip should not wrap or materialize data.buffer');
        },
    });
    const image = { width: w, height: h, data };
    const ctx = makeCtx();

    // Full-width write.
    const full = new Uint8Array(w * 2 * 4);
    for (let i = 0; i < full.length; i++) full[i] = i;
    assert.equal(putRgbaStrip(ctx, image, full, 0, 0, w, 2), true);
    assert.deepEqual([...data.slice(0, full.length)], [...full]);

    // Sub-width write on row 0 at x0 = 1, rw = 2.
    const sub = new Uint8Array([9, 8, 7, 6, 5, 4, 3, 2]);
    assert.equal(putRgbaStrip(ctx, image, sub, 1, 5, 2, 1), true);
    assert.deepEqual([...data.slice(4, 12)], [...sub]);

    // Guard bytes outside the offset slice stay untouched.
    assert.deepEqual([...sentinel.slice(0, 8)], Array(8).fill(0xee));
    assert.deepEqual([...sentinel.slice(8 + w * h * 4)], Array(4).fill(0xee));
});

test('isMobileHost defaults conservative on mobile, tablet, iPadOS desktop mode, and unknown hosts', () => {
    const mobileCases = [
        null,
        {},
        false,
        { platform: '', userAgent: '' },
        { userAgentData: { mobile: true, platform: 'Android' } },
        { userAgentData: { mobile: true, platform: 'Windows' } },
        { userAgentData: { mobile: false, platform: 'Android' } },
        { userAgentData: { mobile: false, platform: 'iOS' } },
        { platform: 'iPhone', userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)' },
        { platform: 'iPad', userAgent: 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X)' },
        { platform: 'MacIntel', maxTouchPoints: 5, userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)' },
        { platform: 'Linux armv8l', userAgent: 'Mozilla/5.0 (Android 15; Mobile; rv:162.0) Gecko/162.0 Firefox/162.0' },
        { platform: 'Linux aarch64', userAgent: 'Mozilla/5.0 (Android 15; Tablet; rv:162.0) Gecko/162.0 Firefox/162.0' },
    ];
    for (const nav of mobileCases) {
        assert.equal(isMobileHost(nav), true, `expected mobile: ${JSON.stringify(nav)}`);
    }
    const desktopCases = [
        { userAgentData: { mobile: false, platform: 'Windows' }, maxTouchPoints: 10 },
        { userAgentData: { mobile: false, platform: 'macOS' } },
        { userAgentData: { mobile: false, platform: 'Linux' } },
        { userAgentData: { mobile: false, platform: 'Chrome OS' } },
        { userAgentData: { mobile: false, platform: 'Unknown' }, platform: 'Win32' },
        { platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:162.0) Gecko/20100101 Firefox/162.0' },
        { platform: 'MacIntel', maxTouchPoints: 0, userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)' },
        { platform: 'Linux x86_64', userAgent: 'Mozilla/5.0 (X11; Linux x86_64; rv:162.0) Gecko/20100101 Firefox/162.0' },
    ];
    for (const nav of desktopCases) {
        assert.equal(isMobileHost(nav), false, `expected desktop: ${JSON.stringify(nav)}`);
    }
    // Missing globalThis.navigator defaults to mobile (conservative 256-row cap).
    const desc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', { value: undefined, configurable: true });
    try {
        assert.equal(isMobileHost(), true);
    } finally {
        if (desc) Object.defineProperty(globalThis, 'navigator', desc);
        else delete globalThis.navigator;
    }
});