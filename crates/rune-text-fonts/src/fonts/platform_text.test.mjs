import test from 'node:test';
import assert from 'node:assert/strict';

import {
    _resetCanvasForTests,
    measurePrefixes,
    measureRun,
    rasterize,
    rasterizeBatch,
} from './platform_text.js';

function makeMockCanvas2d({ charWidth = 8, colorPixel = null, empty = false, huge = false } = {}) {
    const calls = [];
    const canvas = { width: 64, height: 64 };
    const ctx = {
        canvas,
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        measureText(text) {
            calls.push({ op: 'measure', font: this.font, direction: this.direction, lang: this.lang, text });
            const width = text.length * charWidth;
            if (huge) {
                return {
                    width,
                    actualBoundingBoxLeft: 0,
                    actualBoundingBoxRight: 5000,
                    actualBoundingBoxAscent: 12,
                    actualBoundingBoxDescent: 4,
                };
            }
            return {
                width,
                actualBoundingBoxLeft: 0,
                actualBoundingBoxRight: Math.max(width, 4),
                actualBoundingBoxAscent: 10,
                actualBoundingBoxDescent: 3,
            };
        },
        clearRect() {},
        fillText(text, x, y) {
            calls.push({ op: 'fillText', font: this.font, text, x, y });
        },
        getImageData(_x, _y, w, h) {
            const data = new Uint8ClampedArray(w * h * 4);
            if (!empty) {
                if (colorPixel) {
                    const [r, g, b, a] = colorPixel;
                    data[0] = r;
                    data[1] = g;
                    data[2] = b;
                    data[3] = a;
                } else {
                    // White monochrome coverage pixel.
                    data[0] = 255;
                    data[1] = 255;
                    data[2] = 255;
                    data[3] = 200;
                }
            }
            return { data };
        },
    };
    return { canvas, ctx, calls };
}

test('measurePrefixes forwards browser sans/mono/custom CSS families, RTL, and lang', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const mock = makeMockCanvas2d({ charWidth: 7.5 });
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen {
                getContext() { return mock.ctx; }
            },
            configurable: true,
            writable: true,
        });

        const monoWidths = measurePrefixes(
            '400 13px "Geist Mono", ui-monospace, monospace',
            'abc',
            false,
            'en',
            new Uint32Array([1, 2, 3]),
        );
        assert.deepEqual(Array.from(monoWidths), [7.5, 15, 22.5]);
        assert.equal(mock.calls[0].font, '400 13px "Geist Mono", ui-monospace, monospace');
        assert.equal(mock.calls[0].direction, 'ltr');
        assert.equal(mock.calls[0].lang, 'en');

        const rtlWidths = measurePrefixes(
            '600 16px system-ui, sans-serif',
            'שלום',
            true,
            'he',
            new Uint32Array([2, 4]),
        );
        assert.deepEqual(Array.from(rtlWidths), [15, 30]);
        assert.equal(mock.calls[3].font, '600 16px system-ui, sans-serif');
        assert.equal(mock.calls[3].direction, 'rtl');
        assert.equal(mock.calls[3].lang, 'he');
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('rasterize falls back from missing OffscreenCanvas to document canvas and encodes alpha vs color RGBA', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const origDoc = Object.getOwnPropertyDescriptor(globalThis, 'document');
    try {
        // 1. Monochrome text via document.createElement('canvas') fallback.
        const monoMock = makeMockCanvas2d({ charWidth: 8 });
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: undefined,
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'document', {
            value: {
                createElement(tag) {
                    assert.equal(tag, 'canvas');
                    return { width: 0, height: 0, getContext: () => monoMock.ctx };
                },
            },
            configurable: true,
            writable: true,
        });

        const mask = rasterize('400 14px system-ui, sans-serif', 'A', false, '', 0.25);
        assert.ok(mask.length > 20);
        const maskHead = new DataView(mask.buffer);
        const w = maskHead.getInt32(0, true);
        const h = maskHead.getInt32(4, true);
        const isColor = maskHead.getInt32(16, true);
        assert.equal(isColor, 0);
        assert.equal(mask.length, 20 + w * h);
        assert.equal(mask[20], 200);

        // 2. Colour emoji produces premultiplied RGBA payload.
        const colorMock = makeMockCanvas2d({ charWidth: 16, colorPixel: [255, 100, 0, 128] });
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'document', {
            value: {
                createElement() {
                    return { width: 0, height: 0, getContext: () => colorMock.ctx };
                },
            },
            configurable: true,
            writable: true,
        });
        const emoji = rasterize('400 16px system-ui, sans-serif', '🔥', false, '', 0);
        const emojiHead = new DataView(emoji.buffer);
        const ew = emojiHead.getInt32(0, true);
        const eh = emojiHead.getInt32(4, true);
        assert.equal(emojiHead.getInt32(16, true), 1);
        assert.equal(emoji.length, 20 + ew * eh * 4);
        assert.equal(emoji[20], Math.floor((255 * 128 + 127) / 255));
        assert.equal(emoji[21], Math.floor((100 * 128 + 127) / 255));
        assert.equal(emoji[22], 0);
        assert.equal(emoji[23], 128);

        // 3. Oversized glyph bounds (> 4096px) are rejected cleanly with empty buffer.
        const hugeMock = makeMockCanvas2d({ huge: true });
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'document', {
            value: {
                createElement() {
                    return { width: 0, height: 0, getContext: () => hugeMock.ctx };
                },
            },
            configurable: true,
            writable: true,
        });
        assert.equal(rasterize('400 16px system-ui, sans-serif', 'X', false, '', 0).length, 0);

        // 4. Completely unavailable canvas context returns zeroes/empty without throwing.
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'document', {
            value: undefined,
            configurable: true,
            writable: true,
        });
        assert.deepEqual(
            Array.from(measurePrefixes('400 14px system-ui, sans-serif', 'hi', false, '', new Uint32Array([1, 2]))),
            [0, 0],
        );
        assert.equal(rasterize('400 14px system-ui, sans-serif', 'hi', false, '', 0).length, 0);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
        if (origDoc) Object.defineProperty(globalThis, 'document', origDoc);
        else delete globalThis.document;
    }
});

test('measureRun batches multiple words and spaces into one call matching measurePrefixes', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const mock = makeMockCanvas2d({ charWidth: 6.25 });
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen {
                getContext() { return mock.ctx; }
            },
            configurable: true,
            writable: true,
        });

        const text = 'hello world';
        // Span 0: "hello" [0..5], 5 prefixes; Span 1: " " [5..6], 1 prefix; Span 2: "world" [6..11], 5 prefixes.
        const spans = new Uint32Array([0, 5, 5, 5, 6, 1, 6, 11, 5]);
        const ends = new Uint32Array([1, 2, 3, 4, 5, 1, 1, 2, 3, 4, 5]);
        const widths = measureRun('400 14px system-ui, sans-serif', text, false, 'en', spans, ends);
        assert.deepEqual(
            Array.from(widths),
            [6.25, 12.5, 18.75, 25, 31.25, 6.25, 6.25, 12.5, 18.75, 25, 31.25],
        );
        assert.equal(mock.calls.filter((c) => c.op === 'measure').length, 11);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('rasterizeBatch packs multiple glyphs onto one canvas strip with a single getImageData readback', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    let readbacks = 0;
    const canvas = { width: 64, height: 64 };
    const draws = [];
    const ctx = {
        canvas,
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        measureText(text) {
            if (text === 'HUGE') {
                return { width: 5000, actualBoundingBoxLeft: 0, actualBoundingBoxRight: 5000, actualBoundingBoxAscent: 12, actualBoundingBoxDescent: 4 };
            }
            const w = text === '🔥' ? 16 : 8;
            return { width: w, actualBoundingBoxLeft: 0, actualBoundingBoxRight: w, actualBoundingBoxAscent: 10, actualBoundingBoxDescent: 3 };
        },
        clearRect() { draws.length = 0; },
        fillText(text, x, y) { draws.push({ text, x, y }); },
        getImageData(_x, _y, w, h) {
            readbacks += 1;
            const data = new Uint8ClampedArray(w * h * 4);
            for (const d of draws) {
                const px = Math.max(0, Math.min(w - 1, Math.floor(d.x)));
                const off = px * 4;
                if (d.text === '🔥') {
                    data[off] = 255; data[off + 1] = 100; data[off + 2] = 0; data[off + 3] = 128;
                } else if (d.text === 'A') {
                    data[off] = 255; data[off + 1] = 255; data[off + 2] = 255; data[off + 3] = 210;
                } else if (d.text === 'B') {
                    data[off] = 255; data[off + 1] = 255; data[off + 2] = 255; data[off + 3] = 175;
                }
            }
            return { data };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen {
                getContext() { return ctx; }
            },
            configurable: true,
            writable: true,
        });

        // Pure monochrome strip completes in a single getImageData readback (no #000 probe).
        rasterizeBatch(
            '400 14px system-ui, sans-serif',
            false,
            '',
            'A B',
            new Uint32Array([1, 2, 3]),
            new Float64Array([0.0, 0.0, 0.5]),
        );
        assert.equal(readbacks, 1, 'monochrome strip must complete in one getImageData call');
        readbacks = 0;

        // Mix mono ('A'), colour emoji ('🔥' = 2 UTF-16 units), oversized ('HUGE'), empty (' '), mono ('B').
        const texts = 'A🔥HUGE B';
        const textEnds = new Uint32Array([1, 3, 7, 8, 9]);
        const phases = new Float64Array([0.0, 0.25, 0.0, 0.0, 0.5]);
        const packed = rasterizeBatch('400 14px system-ui, sans-serif', false, '', texts, textEnds, phases);
        assert.equal(readbacks, 2, 'strip with a suspect glyph uses one #fff readback plus one batched #000 probe');

        const view = new DataView(packed.buffer);
        const records = [];
        let off = 0;
        for (let i = 0; i < 5; i++) {
            const w = view.getInt32(off, true);
            const h = view.getInt32(off + 4, true);
            const left = view.getInt32(off + 8, true);
            const top = view.getInt32(off + 12, true);
            const color = view.getInt32(off + 16, true);
            off += 20;
            const len = w > 0 && h > 0 ? w * h * (color ? 4 : 1) : 0;
            records.push({ w, h, left, top, color, data: packed.slice(off, off + len) });
            off += len;
        }
        assert.equal(off, packed.length);
        // 'A' monochrome coverage
        assert.equal(records[0].color, 0);
        assert.ok(records[0].w > 0 && records[0].data.includes(210));
        // '🔥' colour premultiplied RGBA
        assert.equal(records[1].color, 1);
        assert.ok(records[1].w > 0 && records[1].data.includes(Math.floor((255 * 128 + 127) / 255)));
        // 'HUGE' rejected -> empty
        assert.equal(records[2].w, 0);
        // ' ' blank -> empty
        assert.equal(records[3].w, 0);
        // 'B' monochrome coverage
        assert.equal(records[4].color, 0);
        assert.ok(records[4].w > 0 && records[4].data.includes(175));
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('rasterizeBatch isolates glyphs wider than 2048px into solo strips and shrinks canvas back', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const stripDims = [];
    const canvas = { width: 64, height: 64 };
    const draws = [];
    const ctx = {
        canvas,
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        measureText(text) {
            const w = text === 'WIDE' ? 2400 : 12;
            return { width: w, actualBoundingBoxLeft: 0, actualBoundingBoxRight: w, actualBoundingBoxAscent: 10, actualBoundingBoxDescent: 3 };
        },
        clearRect() { draws.length = 0; },
        fillText(text, x, y) { draws.push({ text, x, y }); },
        getImageData(_x, _y, w, h) {
            stripDims.push([w, h, draws.map((d) => d.text)]);
            const data = new Uint8ClampedArray(w * h * 4);
            for (const d of draws) {
                const px = Math.max(0, Math.min(w - 1, Math.floor(d.x)));
                const off = px * 4;
                data[off] = 255; data[off + 1] = 255; data[off + 2] = 255; data[off + 3] = 220;
            }
            return { data };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen {
                getContext() { return ctx; }
            },
            configurable: true,
            writable: true,
        });

        const texts = 'AWIDEB';
        const textEnds = new Uint32Array([1, 5, 6]);
        const phases = new Float64Array([0, 0, 0]);
        const packed = rasterizeBatch('400 14px system-ui, sans-serif', false, '', texts, textEnds, phases);
        assert.equal(stripDims.length, 3, 'wide glyph splits into dedicated solo strip between A and B');
        assert.deepEqual(stripDims[0][2], ['A']);
        assert.deepEqual(stripDims[1][2], ['WIDE']);
        assert.ok(stripDims[1][0] > 2048);
        assert.deepEqual(stripDims[2][2], ['B']);
        assert.ok(canvas.width <= 2048, 'oversized canvas width shrinks back after solo strip');
        assert.ok(packed.length > 60);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('measureRun keeps exact prefix calls at boundary 64 and switches to deduplicated linear fallback above 64', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const calls = [];
    let fullOverride = null;
    let segOverride = null;
    const ctx = {
        canvas: { width: 64, height: 64 },
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        measureText(t) {
            calls.push({ text: t, direction: this.direction, len: t.length });
            if (fullOverride !== null && t.length > 64) return { width: fullOverride(t) };
            if (segOverride !== null) return { width: segOverride(t) };
            return { width: t.length * 5 };
        },
    };
    const install = () => {
        _resetCanvasForTests();
        calls.length = 0;
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });
    };
    const makeEnds = (n) => Uint32Array.from({ length: n }, (_, i) => i + 1);
    const assertMonotonic = (arr, expectedFull, label) => {
        assert.equal(arr[arr.length - 1], expectedFull, `${label}: exact final advance`);
        for (let i = 1; i < arr.length; i++) {
            assert.ok(arr[i] >= arr[i - 1], `${label}: non-monotonic at ${i}: ${arr[i - 1]} > ${arr[i]}`);
        }
    };
    try {
        // Boundary 64: exact prefix-by-prefix path (64 measureText calls).
        install();
        const w64 = 'a'.repeat(64);
        const out64 = measureRun('400 14px sans-serif', w64, false, 'en', new Uint32Array([0, 64, 64]), makeEnds(64));
        assert.equal(calls.length, 64);
        assertMonotonic(out64, 320, 'len-64');

        // Boundary 65: deduplicated linear path (full + 'a' = 2 calls).
        install();
        const w65 = 'a'.repeat(65);
        const out65 = measureRun('400 14px sans-serif', w65, false, 'en', new Uint32Array([0, 65, 65]), makeEnds(65));
        assert.equal(calls.length, 2);
        assertMonotonic(out65, 325, 'len-65');

        // 800 repeated Arabic letters (RTL): joined width scaled cleanly in 2 calls (801 UTF-16 units, not 320k).
        install();
        fullOverride = () => 2400.25;
        segOverride = () => 7.5;
        const ar800 = '\u0628'.repeat(800);
        const outAr = measureRun('400 14px sans-serif', ar800, true, 'ar', new Uint32Array([0, 800, 800]), makeEnds(800));
        assert.equal(calls.length, 2);
        assert.equal(calls.reduce((a, c) => a + c.len, 0), 801);
        assert.equal(calls[0].direction, 'rtl');
        assertMonotonic(outAr, 2400.25, 'ar-800');
        assert.ok(Math.abs(outAr[0] - 2400.25 / 800) < 1e-6);

        // Mixed distinct graphemes (200 chars): O(n) UTF-16 units and exact final width.
        install();
        fullOverride = () => 999.5;
        segOverride = (t) => (t.charCodeAt(0) % 7) + 1;
        const mixed = Array.from({ length: 200 }, (_, i) => String.fromCharCode(0x0620 + (i % 40))).join('');
        const outMix = measureRun('400 14px sans-serif', mixed, true, 'ar', new Uint32Array([0, 200, 200]), makeEnds(200));
        assert.equal(calls.length, 41);
        assert.equal(calls.reduce((a, c) => a + c.len, 0), 240);
        assertMonotonic(outMix, 999.5, 'mixed-200');

        // sum === 0 with full > 0 distributes evenly and ends at full.
        install();
        fullOverride = () => 140;
        segOverride = () => 0;
        const outZeroSum = measureRun('400 14px sans-serif', 'b'.repeat(70), false, '', new Uint32Array([0, 70, 70]), makeEnds(70));
        assertMonotonic(outZeroSum, 140, 'zero-sum');
        assert.ok(Math.abs(outZeroSum[34] - 70) < 1e-9);

        // full === 0 (or NaN / negative) returns all zeros without measuring isolated graphemes.
        for (const bad of [0, Number.NaN, -5]) {
            install();
            fullOverride = () => bad;
            segOverride = () => 10;
            const outBad = measureRun('400 14px sans-serif', 'c'.repeat(70), false, '', new Uint32Array([0, 70, 70]), makeEnds(70));
            assert.equal(calls.length, 1);
            assert.ok(outBad.every((v) => v === 0));
        }
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('measureRun preserves decreasing short-word prefixes and tracks outIdx across mixed short/long/short spans', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const calls = [];
    const ctx = {
        canvas: { width: 64, height: 64 },
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        measureText(t) {
            calls.push(t);
            if (t === '\u0915') return { width: 10 };
            if (t === '\u0915\u094D') return { width: 8 };
            if (t.length === 80) return { width: 400 };
            if (t === '\u0628') return { width: 7 };
            if (t === '\u0916') return { width: 12 };
            if (t === '\u0916\u094D') return { width: 9 };
            return { width: t.length * 5 };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });

        const longWord = '\u0628'.repeat(80);
        const text = `\u0915\u094D ${longWord} \u0916\u094D`;
        // Span 0: non-Latin [0..2], count 2; Span 1: longWord [3..83], count 80; Span 2: non-Latin [84..86], count 2.
        const spans = new Uint32Array([0, 2, 2, 3, 83, 80, 84, 86, 2]);
        const ends = new Uint32Array([
            1, 2,
            ...Array.from({ length: 80 }, (_, i) => i + 1),
            1, 2,
        ]);
        const out = measureRun('400 14px sans-serif', text, false, 'en', spans, ends);
        assert.equal(out.length, 84);
        // Short span 0 preserves exact decreasing widths `[10, 8]`.
        assert.deepEqual(Array.from(out.slice(0, 2)), [10, 8]);
        // Long span 1 uses deduplicated linear path (full + single grapheme) ending at exact 400.
        assert.equal(out[2], 5);
        assert.equal(out[81], 400);
        for (let i = 3; i <= 81; i++) {
            assert.ok(out[i] >= out[i - 1], `non-monotonic at ${i}`);
        }
        // Short span 2 starts cleanly at outIdx 82 and preserves `[12, 9]`.
        assert.deepEqual(Array.from(out.slice(82, 84)), [12, 9]);
        // Total measureText calls: 2 ("A","AB") + 2 (longWord,"\u0628") + 2 ("X","XY") = 6.
        assert.equal(calls.length, 6);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('measureRun with 1-grapheme spans matches isolated rasterizeBatch widths under CJK chws narrowing', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const narrowed = new Map([
        ['（主', 24],
        ['點）', 24],
        ['點）：', 40],
        ['）：', 24],
    ]);
    const measured = [];
    const draws = [];
    const ctx = {
        canvas: { width: 64, height: 64 },
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        measureText(text) {
            measured.push(text);
            const width = narrowed.get(text) ?? text.length * 16;
            return {
                width,
                actualBoundingBoxLeft: 0,
                actualBoundingBoxRight: width,
                actualBoundingBoxAscent: 14,
                actualBoundingBoxDescent: 2,
            };
        },
        clearRect() { draws.length = 0; },
        fillText(text, x, y) { draws.push({ text, x, y }); },
        getImageData(_x, _y, w, h) {
            const data = new Uint8ClampedArray(w * h * 4);
            for (const d of draws) {
                const px = Math.max(0, Math.min(w - 1, Math.floor(d.x)));
                const off = px * 4;
                data[off] = 255;
                data[off + 1] = 255;
                data[off + 2] = 255;
                data[off + 3] = 220;
            }
            return { data };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });

        const font = '400 16px system-ui, sans-serif';
        const text = '（主論點）：';

        // Contextual prefix spans under `chws` narrow `（主` to 24px (leaving only 8px for `主`).
        const prefixWidths = measureRun(
            font,
            text,
            false,
            'zh-Hant',
            new Uint32Array([0, 2, 2, 2, 3, 1, 3, 6, 3]),
            new Uint32Array([1, 2, 1, 1, 2, 3]),
        );
        assert.deepEqual(Array.from(prefixWidths), [16, 24, 16, 16, 24, 40]);

        // Batched 1-grapheme spans measure every grapheme in isolation (matching `rasterizeBatch`).
        measured.length = 0;
        const isoWidths = measureRun(
            font,
            text,
            false,
            'zh-Hant',
            new Uint32Array([0, 1, 1, 1, 2, 1, 2, 3, 1, 3, 4, 1, 4, 5, 1, 5, 6, 1]),
            new Uint32Array([1, 1, 1, 1, 1, 1]),
        );
        assert.deepEqual(Array.from(isoWidths), [16, 16, 16, 16, 16, 16]);
        assert.deepEqual(measured, ['（', '主', '論', '點', '）', '：']);

        const packed = rasterizeBatch(
            font,
            false,
            'zh-Hant',
            text,
            new Uint32Array([1, 2, 3, 4, 5, 6]),
            new Float64Array(6),
        );
        const view = new DataView(packed.buffer);
        let off = 0;
        for (let i = 0; i < 6; i++) {
            const w = view.getInt32(off, true);
            const h = view.getInt32(off + 4, true);
            const left = view.getInt32(off + 8, true);
            const color = view.getInt32(off + 16, true);
            off += 20;
            assert.equal(color, 0);
            assert.equal(left, -1);
            assert.equal(w - 2, isoWidths[i], `glyph ${i} isolated raster width matches advance`);
            off += w * h;
        }
        assert.equal(off, packed.length);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('rasterize and rasterizeBatch keep subpixel-AA monochrome text as alpha masks while preserving colour emoji', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const glyphs = new Map([
        // Plain grayscale-AA monochrome glyph.
        ['a', { mono: true, pixels: [[255, 255, 255, 210]] }],
        // Subpixel-AA monochrome glyphs with unequal RGB edge fringes on the #fff pass.
        ['n', { mono: true, pixels: [[255, 255, 255, 255], [255, 80, 255, 110], [117, 47, 117, 180]] }],
        ['r', { mono: true, pixels: [[57, 142, 255, 230], [255, 255, 255, 240]] }],
        ['@', { mono: true, pixels: [[255, 120, 40, 200], [15, 0, 0, 60]] }],
        // Genuine colour glyphs ignore fillStyle (chromatic, greyscale, and pure black).
        ['🔥', { mono: false, pixels: [[255, 100, 0, 128]] }],
        ['⚙', { mono: false, pixels: [[140, 140, 140, 255]] }],
        ['🖤', { mono: false, pixels: [[0, 0, 0, 255]] }],
    ]);
    const readbackDims = [];
    const draws = [];
    const probeDraws = [];
    const canvas = { width: 64, height: 64 };
    const ctx = {
        canvas,
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        measureText(text) {
            const w = text === '🔥' || text === '🖤' ? 12 : 8;
            return { width: w, actualBoundingBoxLeft: 0, actualBoundingBoxRight: w, actualBoundingBoxAscent: 10, actualBoundingBoxDescent: 3 };
        },
        clearRect() { draws.length = 0; },
        fillText(text, x, y) {
            draws.push({ text, x, y, fillStyle: this.fillStyle });
            if (this.fillStyle === '#000') probeDraws.push({ text, x });
        },
        getImageData(_x, _y, w, h) {
            readbackDims.push([w, h]);
            const data = new Uint8ClampedArray(w * h * 4);
            for (const d of draws) {
                const spec = glyphs.get(d.text);
                if (!spec) continue;
                const baseX = Math.max(0, Math.floor(d.x));
                for (let i = 0; i < spec.pixels.length && baseX + i < w; i++) {
                    const [r, g, b, a] = spec.pixels[i];
                    const off = (baseX + i) * 4;
                    if (spec.mono && d.fillStyle === '#000') {
                        data[off] = 0;
                        data[off + 1] = 0;
                        data[off + 2] = 0;
                        data[off + 3] = a;
                    } else {
                        data[off] = r;
                        data[off + 1] = g;
                        data[off + 2] = b;
                        data[off + 3] = a;
                    }
                }
            }
            return { data };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });

        const font = '400 14px Roboto, sans-serif';
        for (const [ch, expectedColor] of [['a', 0], ['n', 0], ['r', 0], ['@', 0], ['🔥', 1], ['⚙', 1], ['🖤', 1]]) {
            const out = rasterize(font, ch, false, '', 0.25);
            const head = new DataView(out.buffer);
            const w = head.getInt32(0, true);
            const h = head.getInt32(4, true);
            const color = head.getInt32(16, true);
            assert.equal(color, expectedColor, `rasterize('${ch}') color flag`);
            assert.equal(out.length, 20 + w * h * (expectedColor ? 4 : 1));
            if (ch === 'n') {
                assert.ok(out.slice(20).includes(180), 'alpha mask retains fringe pixel coverage');
            }
        }

        // Batched strip packs all suspect glyphs into one #000 confirmation readback.
        readbackDims.length = 0;
        probeDraws.length = 0;
        const seq = ['a', 'n', 'r', '@', '🔥', '⚙', '🖤'];
        const phases = new Float64Array([0, 0.25, 0.5, 0.75, 0.25, 0, 0.5]);
        let texts = '';
        const ends = [];
        for (const ch of seq) {
            texts += ch;
            ends.push(texts.length);
        }
        const packed = rasterizeBatch(font, false, '', texts, new Uint32Array(ends), phases);
        assert.equal(readbackDims.length, 2, 'one #fff strip readback plus one batched #000 probe');
        assert.ok(readbackDims[1][0] < readbackDims[0][0], 'probe strip excludes non-suspect glyph a');
        assert.deepEqual(probeDraws.map((d) => d.text), ['n', 'r', '@', '🔥', '⚙', '🖤']);
        for (let i = 0; i < probeDraws.length; i++) {
            const expectedPhase = phases[i + 1];
            const actualFrac = probeDraws[i].x - Math.floor(probeDraws[i].x);
            assert.ok(Math.abs(actualFrac - expectedPhase) < 1e-9, `probe preserves phase for ${probeDraws[i].text}`);
        }

        const view = new DataView(packed.buffer);
        const expected = [0, 0, 0, 0, 1, 1, 1];
        let off = 0;
        for (let i = 0; i < seq.length; i++) {
            const w = view.getInt32(off, true);
            const h = view.getInt32(off + 4, true);
            const color = view.getInt32(off + 16, true);
            off += 20;
            assert.equal(color, expected[i], `rasterizeBatch('${seq[i]}') color flag`);
            off += w * h * (color ? 4 : 1);
        }
        assert.equal(off, packed.length);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('HiDPI scale keeps logical CSS font, scales transform, and returns device-px widths and bounds', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const transforms = [];
    const clears = [];
    const draws = [];
    let curScale = 1;
    let canvasW = 64;
    let canvasH = 64;
    let suspect = false;
    const canvas = {
        get width() { return canvasW; },
        set width(v) { canvasW = v; curScale = 1; },
        get height() { return canvasH; },
        set height(v) { canvasH = v; curScale = 1; },
    };
    const ctx = {
        canvas,
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        fillStyle: '',
        setTransform(a, b, c, d, e, f) {
            assert.deepEqual([b, c, e, f], [0, 0, 0, 0]);
            assert.equal(a, d);
            curScale = a;
            transforms.push(a);
        },
        measureText(text) {
            // Simulate optical sizing: 12px is wider per em than 24px (untransformed CSS px).
            const perChar = this.font.includes(' 12px ') ? 6.0 : 10.5;
            const width = text.length * perChar;
            return {
                width,
                actualBoundingBoxLeft: 1,
                actualBoundingBoxRight: width,
                actualBoundingBoxAscent: 9,
                actualBoundingBoxDescent: 3,
            };
        },
        clearRect(x, y, w, h) {
            clears.push({ x, y, w, h, scale: curScale });
            draws.length = 0;
        },
        fillText(text, x, y) {
            draws.push({ text, x, y, scale: curScale, font: this.font, fillStyle: this.fillStyle });
        },
        getImageData(_x, _y, w, h) {
            const data = new Uint8ClampedArray(w * h * 4);
            for (const d of draws) {
                const px = Math.max(0, Math.min(w - 1, Math.floor(d.x * d.scale)));
                const off = px * 4;
                if (suspect) {
                    data[off] = 255;
                    data[off + 1] = 80;
                    data[off + 2] = 0;
                    data[off + 3] = 255;
                } else {
                    data[off] = 255;
                    data[off + 1] = 255;
                    data[off + 2] = 255;
                    data[off + 3] = 200;
                }
            }
            return { data };
        },
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });

        const font12 = '440 12px system-ui, sans-serif';
        // 1. measurePrefixes & measureRun at 2x keep 12px CSS font and return device px.
        assert.deepEqual(
            Array.from(measurePrefixes(font12, 'To', false, 'en', new Uint32Array([1, 2]), 2)),
            [12, 24],
        );
        assert.equal(ctx.font, font12);
        assert.equal(curScale, 2);

        const short2x = measureRun(font12, 'Tools', false, 'en', new Uint32Array([0, 5, 5]), new Uint32Array([1, 2, 3, 4, 5]), 2);
        assert.deepEqual(Array.from(short2x), [12, 24, 36, 48, 60]);

        // Long-word (> 64) fallback also scales to exact device px at fractional 1.5x.
        const longEnds = Uint32Array.from({ length: 70 }, (_, i) => i + 1);
        const long15 = measureRun(font12, 'a'.repeat(70), false, 'en', new Uint32Array([0, 70, 70]), longEnds, 1.5);
        assert.equal(long15[69], 70 * 6 * 1.5);
        assert.equal(curScale, 1.5);

        // 2. rasterize at 2x with canvas growth restores setTransform(2) and clears at identity.
        clears.length = 0;
        const wide = rasterize(font12, 'ABCDEF', false, 'en', 0.5, 2);
        const wh = new DataView(wide.buffer);
        // left = floor(0.5 - 2) - 1 = -3, right = ceil(0.5 + 72) + 1 = 74 => w = 77 (> 64, grows canvas).
        // top = ceil(18) + 1 = 19, bottom = ceil(6) + 1 = 7 => h = 26.
        assert.deepEqual([wh.getInt32(0, true), wh.getInt32(4, true), wh.getInt32(8, true), wh.getInt32(12, true)], [77, 26, -3, 19]);
        assert.equal(clears[0].scale, 1);
        assert.deepEqual([clears[0].w, clears[0].h], [77, 26]);
        assert.equal(draws[0].scale, 2);
        assert.equal(draws[0].font, font12);
        assert.ok(Math.abs(draws[0].x * 2 - (0.5 - (-3))) < 1e-9);
        assert.ok(Math.abs(draws[0].y * 2 - 19) < 1e-9);

        // 3. rasterizeBatch at 2x with #000 colour-glyph probe scales both passes accurately.
        suspect = true;
        clears.length = 0;
        const packed = rasterizeBatch(font12, false, 'en', 'AB', new Uint32Array([1, 2]), new Float64Array([0, 0.25]), 2);
        const pv = new DataView(packed.buffer);
        // Each glyph: left = floor(phase - 2) - 1 = -3, right = ceil(phase + 12) + 1 => 13 (phase 0) or 14 (phase 0.25).
        assert.equal(pv.getInt32(0, true), 16);
        assert.equal(pv.getInt32(4, true), 26);
        assert.equal(pv.getInt32(16, true), 1);
        assert.equal(clears.length, 2);
        assert.ok(clears.every((cl) => cl.scale === 1));
        assert.equal(draws.length, 2);
        assert.ok(draws.every((d) => d.scale === 2 && d.fillStyle === '#000'));
        assert.ok(Math.abs(draws[1].x * 2 - (16 + 0.25 - (-3))) < 1e-9);

        // 4. Sub-1x (0.5x) clears full device rect at identity; returning to 1x resets transform to 1.
        suspect = false;
        clears.length = 0;
        const half = rasterize(font12, 'A', false, 'en', 0, 0.5);
        assert.ok(half.length > 20);
        assert.equal(clears[0].scale, 1);
        assert.equal(draws[0].scale, 0.5);

        const back1x = measureRun(font12, 'A', false, 'en', new Uint32Array([0, 1, 1]), new Uint32Array([1]), 1);
        assert.deepEqual(Array.from(back1x), [6]);
        assert.equal(curScale, 1);
        assert.equal(transforms[transforms.length - 1], 1);

        // Invalid scales normalize to 1x.
        for (const bad of [0, -2, Number.NaN, Number.POSITIVE_INFINITY]) {
            assert.deepEqual(
                Array.from(measureRun(font12, 'A', false, 'en', new Uint32Array([0, 1, 1]), new Uint32Array([1]), bad)),
                [6],
            );
        }
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});

test('measureRun attributes LTR Latin pair kerning to the left glyph via suffix widths', () => {
    const origOffscreen = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    const base = new Map([
        ['T', 14.32], ['o', 13.2], ['l', 5.31], ['s', 10.0],
        ['u', 12.0], ['r', 8.0], ['n', 12.0],
        ['A', 10.0], ['V', 10.0], ['e', 11.0], ['\u0301', 0.0], [' ', 5.0],
    ]);
    const kern = new Map([
        ['To', -2.97],
        ['Tu', -2.5],
        ['Te', -2.0],
        ['AV', -2.0],
        ['VA', -2.0],
    ]);
    const calls = [];
    const ctx = {
        canvas: { width: 64, height: 64 },
        font: '',
        direction: 'ltr',
        lang: 'inherit',
        textAlign: 'left',
        textBaseline: 'alphabetic',
        fontKerning: 'normal',
        setTransform() {},
        measureText(t) {
            calls.push(t);
            let w = 0;
            for (let i = 0; i < t.length; i++) {
                w += base.get(t[i]) ?? 10;
                if (i + 1 < t.length) w += kern.get(t[i] + t[i + 1]) ?? 0;
            }
            return { width: w };
        },
    };
    const assertClose = (actual, expected, label) => {
        assert.equal(actual.length, expected.length, `${label}: length`);
        for (let i = 0; i < expected.length; i++) {
            assert.ok(Math.abs(actual[i] - expected[i]) < 1e-9, `${label}[${i}]: got ${actual[i]}, want ${expected[i]}`);
        }
    };
    try {
        _resetCanvasForTests();
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class MockOffscreen { getContext() { return ctx; } },
            configurable: true,
            writable: true,
        });

        const font = '440 24px system-ui, sans-serif';
        // "Tools": kerning between T and o (-2.97) lands on T (11.35), leaving both o's at 13.2.
        const tools = measureRun(font, 'Tools', false, 'en', new Uint32Array([0, 5, 5]), new Uint32Array([1, 2, 3, 4, 5]));
        assertClose(tools, [11.35, 24.55, 37.75, 43.06, 53.06], 'Tools');
        assert.deepEqual(calls, ['Tools', 'ools', 'ols', 'ls', 's']);

        // "Turns": kerning between T and u (-2.5) lands on T (11.82), not u.
        calls.length = 0;
        const turns = measureRun(font, 'Turns', false, 'en', new Uint32Array([0, 5, 5]), new Uint32Array([1, 2, 3, 4, 5]));
        assertClose(turns, [11.82, 23.82, 31.82, 43.82, 53.82], 'Turns');
        assert.equal(calls.length, 5);

        // Consecutive kerned pairs ("AVA") + space + "Too" at 2x scale.
        calls.length = 0;
        const mixed = measureRun(
            font,
            'AVA Too',
            false,
            'en',
            new Uint32Array([0, 3, 3, 3, 4, 1, 4, 7, 3]),
            new Uint32Array([1, 2, 3, 1, 1, 2, 3]),
            2,
        );
        assertClose(mixed, [16, 32, 52, 10, 22.7, 49.1, 75.5], 'AVA Too @ 2x');
        assert.equal(calls.length, 7);

        // Decomposed Latin grapheme cluster ("Te\u0301o") slices on UTF-16 grapheme boundaries.
        calls.length = 0;
        const accented = measureRun(font, 'Te\u0301o', false, 'en', new Uint32Array([0, 4, 3]), new Uint32Array([1, 3, 4]));
        assertClose(accented, [12.32, 23.32, 36.52], 'Te\\u0301o');
        assert.deepEqual(calls, ['Te\u0301o', 'e\u0301o', 'o']);

        // RTL runs keep the prefix-measurement path.
        calls.length = 0;
        const rtlOut = measureRun(font, 'Too', true, 'en', new Uint32Array([0, 3, 3]), new Uint32Array([1, 2, 3]));
        assertClose(rtlOut, [14.32, 24.55, 37.75], 'RTL Too');
        assert.deepEqual(calls, ['T', 'To', 'Too']);
    } finally {
        _resetCanvasForTests();
        if (origOffscreen) Object.defineProperty(globalThis, 'OffscreenCanvas', origOffscreen);
        else delete globalThis.OffscreenCanvas;
    }
});
