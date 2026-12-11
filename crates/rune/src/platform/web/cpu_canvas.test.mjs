import assert from 'node:assert/strict';
import test from 'node:test';
import { putCpuRect } from './cpu_canvas.js';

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

test('putCpuRect swizzles a full-canvas BGRA buffer into RGBA in one putImageData call', () => {
    const w = 4;
    const h = 3;
    const bgra = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            bgra[p] = 10 + x;       // B
            bgra[p + 1] = 20 + y;   // G
            bgra[p + 2] = 200 + x;  // R
            bgra[p + 3] = 0xff;     // A (high bit set to verify unsigned shift)
        }
    }
    const image = makeImageData(w, h, 0xaa);
    const ctx = makeCtx();

    putCpuRect(ctx, image, bgra, w, 0, 0, w, h, false);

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
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            assert.deepEqual(
                [image.data[p], image.data[p + 1], image.data[p + 2], image.data[p + 3]],
                [200 + x, 20 + y, 10 + x, 0xff],
            );
        }
    }
});

test('putCpuRect swizzles only the dirty sub-rectangle and leaves surrounding ImageData pixels untouched', () => {
    const w = 6;
    const h = 5;
    const x0 = 2;
    const y0 = 1;
    const rw = 3;
    const rh = 2;
    const fullBgra = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            fullBgra[p] = x * 10;       // B
            fullBgra[p + 1] = y * 20;   // G
            fullBgra[p + 2] = 100 + x;  // R
            fullBgra[p + 3] = 250;      // A
        }
    }
    // Pass only the row slice covering [y0, y0 + rh), matching Rust's &self.buffer[byte_start..byte_end].
    const bgraRows = fullBgra.subarray(y0 * w * 4, (y0 + rh) * w * 4);
    const image = makeImageData(w, h, 0x55);
    const ctx = makeCtx();

    putCpuRect(ctx, image, bgraRows, w, x0, y0, rw, rh, true);

    assert.equal(ctx.calls.length, 1);
    assert.deepEqual(ctx.calls[0], {
        imageData: image,
        dx: 0,
        dy: y0,
        dirtyX: x0,
        dirtyY: 0,
        dirtyW: rw,
        dirtyH: rh,
    });
    for (let sy = 0; sy < h; sy++) {
        for (let x = 0; x < w; x++) {
            const p = (sy * w + x) * 4;
            const inside = x >= x0 && x < x0 + rw && sy < rh;
            const got = [image.data[p], image.data[p + 1], image.data[p + 2], image.data[p + 3]];
            if (inside) {
                const canvasY = y0 + sy;
                assert.deepEqual(got, [100 + x, canvasY * 20, x * 10, 250], `strip pixel (${x},${sy})`);
            } else {
                assert.deepEqual(got, [0x55, 0x55, 0x55, 0x55], `untouched strip pixel (${x},${sy})`);
            }
        }
    }
});

test('putCpuRect handles unaligned Uint8Array byteOffset via the byte-loop fallback', () => {
    const w = 3;
    const h = 2;
    const backing = new ArrayBuffer(w * h * 4 + 3);
    const fullBgra = new Uint8Array(backing, 1, w * h * 4);
    // Pixel (1, 1): B=0x12, G=0x34, R=0x56, A=0xfe
    const srcAt = (1 * w + 1) * 4;
    fullBgra[srcAt] = 0x12;
    fullBgra[srcAt + 1] = 0x34;
    fullBgra[srcAt + 2] = 0x56;
    fullBgra[srcAt + 3] = 0xfe;
    const bgraRows = fullBgra.subarray(1 * w * 4, 2 * w * 4);

    const image = makeImageData(w, h, 0);
    const ctx = makeCtx();

    putCpuRect(ctx, image, bgraRows, w, 1, 1, 1, 1, false);

    assert.equal(ctx.calls.length, 1);
    assert.deepEqual(ctx.calls[0], {
        imageData: image,
        dx: 0,
        dy: 1,
        dirtyX: 1,
        dirtyY: 0,
        dirtyW: 1,
        dirtyH: 1,
    });
    const dstAt = (0 * w + 1) * 4;
    assert.deepEqual(
        [image.data[dstAt], image.data[dstAt + 1], image.data[dstAt + 2], image.data[dstAt + 3]],
        [0x56, 0x34, 0x12, 0xfe],
    );
});

test('putCpuRect ignores empty or out-of-bounds rectangles without calling putImageData', () => {
    const image = makeImageData(4, 4, 0);
    const bgra = new Uint8Array(4 * 4 * 4);
    const ctx = makeCtx();

    assert.equal(putCpuRect(ctx, image, bgra, 4, 0, 0, 0, 2), 0);
    assert.equal(putCpuRect(ctx, image, bgra, 4, 0, 0, 2, 0), 0);
    assert.equal(putCpuRect(ctx, image, bgra, 4, 3, 0, 2, 2), 0);
    assert.equal(putCpuRect(ctx, image, bgra.subarray(0, 4), 4, 0, 0, 4, 2), 0);
    assert.equal(ctx.calls.length, 0);
});

test('putCpuRect with transparent=true unpremultiplies translucent pixels across aligned and unaligned paths', () => {
    // Pixels:
    // (0,0): fully transparent with non-zero RGB junk -> [0, 0, 0, 0]
    // (1,0): 50% premultiplied red (B=0, G=0, R=128, A=128) -> straight [255, 0, 0, 128]
    // (2,0): premultiplied mid-tone (B=32, G=64, R=96, A=128) -> straight [191, 128, 64, 128]
    // (3,0): opaque (B=10, G=20, R=200, A=255) -> straight [200, 20, 10, 255]
    // (0,1): over-clamped premul (B=200, G=200, R=200, A=100) -> clamped [255, 255, 255, 100]
    const w = 4;
    const h = 2;
    const pixels = [
        [10, 20, 30, 0],
        [0, 0, 128, 128],
        [32, 64, 96, 128],
        [10, 20, 200, 255],
        [200, 200, 200, 100],
        [0, 0, 0, 0],
        [50, 100, 150, 255],
        [64, 0, 64, 128],
    ];
    const expected = [
        [0, 0, 0, 0],
        [255, 0, 0, 128],
        [191, 128, 64, 128],
        [200, 20, 10, 255],
        [255, 255, 255, 100],
        [0, 0, 0, 0],
        [150, 100, 50, 255],
        [128, 0, 128, 128],
    ];

    const bgra = new Uint8Array(w * h * 4);
    for (let i = 0; i < pixels.length; i++) {
        bgra.set(pixels[i], i * 4);
    }

    // 1. Aligned full-canvas upload
    const fullImg = makeImageData(w, h, 0x77);
    const fullCtx = makeCtx();
    putCpuRect(fullCtx, fullImg, bgra, w, 0, 0, w, h, false, true);
    assert.equal(fullCtx.calls.length, 1);
    for (let i = 0; i < expected.length; i++) {
        const p = i * 4;
        assert.deepEqual(
            [fullImg.data[p], fullImg.data[p + 1], fullImg.data[p + 2], fullImg.data[p + 3]],
            expected[i],
            `aligned full pixel ${i}`,
        );
    }

    // 2. Aligned dirty sub-rectangle upload ([1..3) x [0..1))
    const subImg = makeImageData(w, h, 0x55);
    const subCtx = makeCtx();
    putCpuRect(subCtx, subImg, bgra.subarray(0, w * 4), w, 1, 0, 2, 1, false, true);
    assert.equal(subCtx.calls.length, 1);
    assert.deepEqual([...subImg.data.slice(0, 4)], [0x55, 0x55, 0x55, 0x55]);
    assert.deepEqual([...subImg.data.slice(4, 8)], expected[1]);
    assert.deepEqual([...subImg.data.slice(8, 12)], expected[2]);
    assert.deepEqual([...subImg.data.slice(12, 16)], [0x55, 0x55, 0x55, 0x55]);

    // 3. Unaligned byteOffset fallback
    const backing = new ArrayBuffer(w * h * 4 + 3);
    const unaligned = new Uint8Array(backing, 1, w * h * 4);
    unaligned.set(bgra);
    const unalignedImg = makeImageData(w, h, 0x77);
    const unalignedCtx = makeCtx();
    putCpuRect(unalignedCtx, unalignedImg, unaligned, w, 0, 0, w, h, false, true);
    assert.equal(unalignedCtx.calls.length, 1);
    for (let i = 0; i < expected.length; i++) {
        const p = i * 4;
        assert.deepEqual(
            [unalignedImg.data[p], unalignedImg.data[p + 1], unalignedImg.data[p + 2], unalignedImg.data[p + 3]],
            expected[i],
            `unaligned pixel ${i}`,
        );
    }
});

test('putCpuRect with transparent=true preserves drop shadows, anti-aliased edges without dark fringes, and clears stale opaque pixels', () => {
    // 256-pixel ramp covering every alpha value 0..=255 for three representative premultiplied
    // colors: pure white glow/edge (r=g=b=a), pure black drop shadow (r=g=b=0), and warm coral
    // edge (straight RGB=[255, 128, 64] premultiplied by a/255).
    const w = 256;
    const h = 3;
    const bgra = new Uint8Array(w * h * 4);
    for (let a = 0; a < 256; a++) {
        // Row 0: white edge/glow (B=a, G=a, R=a, A=a)
        const r0 = a * 4;
        bgra[r0] = a;
        bgra[r0 + 1] = a;
        bgra[r0 + 2] = a;
        bgra[r0 + 3] = a;

        // Row 1: black drop shadow (B=0, G=0, R=0, A=a)
        const r1 = (w + a) * 4;
        bgra[r1] = 0;
        bgra[r1 + 1] = 0;
        bgra[r1 + 2] = 0;
        bgra[r1 + 3] = a;

        // Row 2: coral anti-aliased edge (straight R=255, G=128, B=64 -> premul BGRA)
        const r2 = (2 * w + a) * 4;
        bgra[r2] = Math.round((64 * a) / 255);
        bgra[r2 + 1] = Math.round((128 * a) / 255);
        bgra[r2 + 2] = a;
        bgra[r2 + 3] = a;
    }

    // Seed ImageData with previously opaque pixels to verify putCpuRect overwrites alpha=0 cleanly.
    const img = makeImageData(w, h, 0xff);
    const ctx = makeCtx();
    putCpuRect(ctx, img, bgra, w, 0, 0, w, h, false, true);
    assert.equal(ctx.calls.length, 1);

    for (let a = 0; a < 256; a++) {
        const p0 = a * 4;
        if (a === 0) {
            assert.deepEqual([...img.data.slice(p0, p0 + 4)], [0, 0, 0, 0], 'row 0 alpha=0 clears stale pixel');
        } else {
            // White edge unpremultiplies back to straight [255, 255, 255, a] with zero dark fringe.
            assert.deepEqual([...img.data.slice(p0, p0 + 4)], [255, 255, 255, a], `white edge a=${a}`);
        }

        const p1 = (w + a) * 4;
        assert.deepEqual([...img.data.slice(p1, p1 + 4)], [0, 0, 0, a], `black shadow a=${a}`);

        // Re-premultiplying the emitted straight coral pixel matches the input premul BGRA within 1/255.
        const p2 = (2 * w + a) * 4;
        assert.equal(img.data[p2 + 3], a, `coral alpha a=${a}`);
        const reR = Math.round((img.data[p2] * a) / 255);
        const reG = Math.round((img.data[p2 + 1] * a) / 255);
        const reB = Math.round((img.data[p2 + 2] * a) / 255);
        assert.ok(Math.abs(reR - bgra[p2 + 2]) <= 1, `coral R round-trip a=${a}`);
        assert.ok(Math.abs(reG - bgra[p2 + 1]) <= 1, `coral G round-trip a=${a}`);
        assert.ok(Math.abs(reB - bgra[p2]) <= 1, `coral B round-trip a=${a}`);
    }
});

test('putCpuRect uploads full and partial non-zero dirty rects in <= 256-row strips with exact pixel placement', () => {
    const w = 10;
    const h = 600;
    const stripH = 256;
    const fullBgra = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            fullBgra[p] = (x * 19 + y) & 0xff;          // B
            fullBgra[p + 1] = (y * 7 + x) & 0xff;       // G
            fullBgra[p + 2] = (x * 23 + (y >>> 2)) & 0xff; // R
            fullBgra[p + 3] = 0xff;                     // A
        }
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

    // 1. Full 10 x 600 upload through a 10 x 256 strip: 3 slices (256 + 256 + 88).
    const strip = makeImageData(w, stripH, 0xaa);
    const fullCtx = makeVirtualCanvas(w, h, 0x00);
    putCpuRect(fullCtx, strip, fullBgra, w, 0, 0, w, h, false, false);
    assert.deepEqual(fullCtx.calls, [
        { dx: 0, dy: 0, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 256 },
        { dx: 0, dy: 256, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 256 },
        { dx: 0, dy: 512, dirtyX: 0, dirtyY: 0, dirtyW: w, dirtyH: 88 },
    ]);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            assert.deepEqual(
                [fullCtx.pixels[p], fullCtx.pixels[p + 1], fullCtx.pixels[p + 2], fullCtx.pixels[p + 3]],
                [fullBgra[p + 2], fullBgra[p + 1], fullBgra[p], fullBgra[p + 3]],
                `full pixel (${x},${y})`,
            );
        }
    }

    // 2. Partial non-zero dirty rect [2..7) x [40..580) spanning 3 strips (256 + 256 + 28).
    const x0 = 2;
    const y0 = 40;
    const rw = 5;
    const rh = 540;
    const partialCtx = makeVirtualCanvas(w, h, 0x33);
    const rows = fullBgra.subarray(y0 * w * 4, (y0 + rh) * w * 4);
    putCpuRect(partialCtx, strip, rows, w, x0, y0, rw, rh, false, false);
    assert.deepEqual(partialCtx.calls, [
        { dx: 0, dy: 40, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 256 },
        { dx: 0, dy: 296, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 256 },
        { dx: 0, dy: 552, dirtyX: 2, dirtyY: 0, dirtyW: 5, dirtyH: 28 },
    ]);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            const inside = x >= x0 && x < x0 + rw && y >= y0 && y < y0 + rh;
            const got = [partialCtx.pixels[p], partialCtx.pixels[p + 1], partialCtx.pixels[p + 2], partialCtx.pixels[p + 3]];
            if (inside) {
                assert.deepEqual(got, [fullBgra[p + 2], fullBgra[p + 1], fullBgra[p], fullBgra[p + 3]], `partial pixel (${x},${y})`);
            } else {
                assert.deepEqual(got, [0x33, 0x33, 0x33, 0x33], `untouched canvas pixel (${x},${y})`);
            }
        }
    }
});

test('putCpuRect uploads a 2x-capped 3x-phone boot buffer (880 x 1912) in 8 bounded 256-row strips', () => {
    // 440 x 956 CSS pt capped at 2.0x DPR -> 880 x 1912 px (7 * 256 + 120 = 1912).
    const w = 880;
    const h = 1912;
    const stripH = 256;
    const bgra = new Uint8Array(w * h * 4);
    // Tag first pixel of the first and last rows to verify end-to-end swizzle alignment.
    bgra[0] = 11; bgra[1] = 22; bgra[2] = 33; bgra[3] = 255;
    const lastRow = (h - 1) * w * 4;
    bgra[lastRow] = 44; bgra[lastRow + 1] = 55; bgra[lastRow + 2] = 66; bgra[lastRow + 3] = 255;

    const strip = makeImageData(w, stripH, 0);
    const ctx = makeCtx();
    putCpuRect(ctx, strip, bgra, w, 0, 0, w, h, false, false);

    assert.equal(ctx.calls.length, 8);
    assert.deepEqual(ctx.calls[0], {
        imageData: strip,
        dx: 0,
        dy: 0,
        dirtyX: 0,
        dirtyY: 0,
        dirtyW: w,
        dirtyH: 256,
    });
    assert.deepEqual(ctx.calls[7], {
        imageData: strip,
        dx: 0,
        dy: 7 * 256,
        dirtyX: 0,
        dirtyY: 0,
        dirtyW: w,
        dirtyH: 120,
    });
    // The final strip holds row 1911 at strip row 119.
    const lastInStrip = 119 * w * 4;
    assert.deepEqual(
        [strip.data[lastInStrip], strip.data[lastInStrip + 1], strip.data[lastInStrip + 2], strip.data[lastInStrip + 3]],
        [66, 55, 44, 255],
    );
});

test('putCpuRect ignores hidden/released ImageData and uploads cleanly into a reallocated strip after resume', () => {
    const w = 16;
    const h = 10;
    const bgra = new Uint8Array(w * h * 4);
    for (let y = 0; y < h; y++) {
        for (let x = 0; x < w; x++) {
            const p = (y * w + x) * 4;
            bgra[p] = (x * 7) & 0xff;
            bgra[p + 1] = (y * 19) & 0xff;
            bgra[p + 2] = (100 + x + y) & 0xff;
            bgra[p + 3] = 255;
        }
    }

    const ctx = makeCtx();
    // Hidden state: ImageData released (`null`) and zero-sized upload is a safe no-op.
    assert.equal(putCpuRect(ctx, null, new Uint8Array(0), 0, 0, 0, 0, 0, false, false), 0);
    assert.equal(ctx.calls.length, 0);

    // Resumed state: freshly reallocated bounded strip uploads the full frame cleanly.
    const reallocatedStrip = makeImageData(w, 4, 0);
    putCpuRect(ctx, reallocatedStrip, bgra, w, 0, 0, w, h, false, false);
    assert.equal(ctx.calls.length, 3);
    assert.deepEqual(ctx.calls.map((c) => [c.dy, c.dirtyH]), [[0, 4], [4, 4], [8, 2]]);
    const lastRowInStrip = w * 4; // row 9 lands at row 1 of the final 2-row strip (rows 8..10)
    const lastRowInSrc = 9 * w * 4;
    assert.deepEqual(
        [
            reallocatedStrip.data[lastRowInStrip],
            reallocatedStrip.data[lastRowInStrip + 1],
            reallocatedStrip.data[lastRowInStrip + 2],
            reallocatedStrip.data[lastRowInStrip + 3],
        ],
        [bgra[lastRowInSrc + 2], bgra[lastRowInSrc + 1], bgra[lastRowInSrc], 255],
    );
});
