import test from 'node:test';
import assert from 'node:assert/strict';

import {
    _resetCanvasForTests,
    measurePrefixes,
    rasterize,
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
