// Text Rune's loaded SFNT/WOFF2 fonts can't draw (or browser/system fallback text when bundled
// fonts are omitted or late fonts are loading), shaped, measured and drawn by the browser
// (`text/platform_face.rs`): a 2D canvas with the system's and page's fonts, shaping and colour
// emoji, at zero extra bytes.
let context = null;
// The state last set: setting a font costs a parse each time.
let last = '';
let lastScale = 1;

// Maximum horizontal strip width and decoded RGBA byte budget per `getImageData` readback.
const STRIP_MAX_W = 2048;
const STRIP_MAX_BYTES = 2 * 1024 * 1024;

function createCanvas2d() {
    if (typeof globalThis.OffscreenCanvas === 'function') {
        try {
            const ctx = new globalThis.OffscreenCanvas(64, 64).getContext('2d', { willReadFrequently: true });
            if (ctx) return ctx;
        } catch {}
    }
    if (typeof globalThis.document?.createElement === 'function') {
        const canvas = globalThis.document.createElement('canvas');
        canvas.width = 64;
        canvas.height = 64;
        return canvas.getContext?.('2d', { willReadFrequently: true }) ?? null;
    }
    return null;
}

function normalizeScale(scale) {
    return Number.isFinite(scale) && scale > 0 ? scale : 1;
}

// Clears `[0, 0, w, h]` in backing-store (device) pixels, preserving the active `scale` transform.
function clearDeviceRect(c, w, h, scale) {
    if (scale !== 1) c.setTransform(1, 0, 0, 1, 0, 0);
    c.clearRect(0, 0, w, h);
    if (scale !== 1) c.setTransform(scale, 0, 0, scale, 0, 0);
}

// `font` carries the logical CSS size so optical sizing (such as macOS system-ui) matches page
// text; `scale` applies the device pixel ratio via the canvas transform instead of inflating `font`.
function setup(font, rtl, lang, scale = 1) {
    context ??= createCanvas2d();
    const c = context;
    if (!c) return null;
    const state = `${font}|${rtl}|${lang}|${scale}`;
    if (state === last) return c;
    last = state;
    c.font = font;
    c.direction = rtl ? 'rtl' : 'ltr';
    if ('lang' in c) c.lang = lang || 'inherit';
    c.textAlign = 'left';
    c.textBaseline = 'alphabetic';
    c.fontKerning = 'normal';
    if (scale !== 1 || lastScale !== 1) {
        c.setTransform(scale, 0, 0, scale, 0, 0);
        lastScale = scale;
    }
    return c;
}

// Test-only hook so unit tests can reset cached canvas state cleanly between scenarios.
export function _resetCanvasForTests() {
    context = null;
    last = '';
    lastScale = 1;
}

// The width of each prefix of `text` that ends at the UTF-16 offsets `ends`, in device px.
export function measurePrefixes(font, text, rtl, lang, ends, scale = 1) {
    const pxScale = normalizeScale(scale);
    const c = setup(font, rtl, lang, pxScale);
    if (!c) return new Float64Array(ends.length);
    return Float64Array.from(ends, (end) => c.measureText(text.slice(0, end)).width * pxScale);
}

// Above this grapheme count per word, measure prefixes linearly (whole word + unique isolated
// grapheme slices scaled to the exact whole-word width) to avoid O(n^2) `measureText` work.
const LONG_WORD_PREFIX_LIMIT = 64;

// Left-to-right Latin (plus printable ASCII, combining diacritics, and common typographic
// punctuation) where pair kerning between glyph `i - 1` and glyph `i` belongs on glyph `i - 1`'s
// advance rather than shrinking glyph `i`.
const LTR_LATIN_RE = /^[\u0020-\u007E\u00A0-\u024F\u0300-\u036F\u1E00-\u1EFF\u2010-\u2027]+$/;

// Batched boundary measurements across all words/spaces of one run in a single JS call, in device
// px. `spans` holds triples `[startUtf16, endUtf16, prefixCount]`; `ends` holds the UTF-16
// boundary offsets relative to each span's `startUtf16`.
export function measureRun(font, text, rtl, lang, spans, ends, scale = 1) {
    const out = new Float64Array(ends.length);
    const pxScale = normalizeScale(scale);
    const c = setup(font, rtl, lang, pxScale);
    if (!c || ends.length === 0) return out;
    let outIdx = 0;
    for (let s = 0; s + 2 < spans.length; s += 3) {
        const start = spans[s];
        const count = Math.min(spans[s + 2], ends.length - outIdx);
        if (count <= 0) continue;
        if (count <= LONG_WORD_PREFIX_LIMIT) {
            if (!rtl && count > 1) {
                const wordLen = ends[outIdx + count - 1];
                const word = text.slice(start, start + wordLen);
                if (LTR_LATIN_RE.test(word)) {
                    // Use `width(word) - width(suffix)` so pair kerning (e.g. "To", "Tu", "AV")
                    // adjusts the left glyph's advance instead of pulling the following glyph into
                    // the right glyph, in the same `count` `measureText` calls.
                    const full = c.measureText(word).width;
                    for (let k = 0; k < count - 1; k++) {
                        const end = ends[outIdx + k];
                        const pos = end >= wordLen ? full : full - c.measureText(word.slice(end)).width;
                        out[outIdx + k] = pos * pxScale;
                    }
                    out[outIdx + count - 1] = full * pxScale;
                    outIdx += count;
                    continue;
                }
            }
            for (let k = 0; k < count; k++, outIdx++) {
                out[outIdx] = c.measureText(text.slice(start, start + ends[outIdx])).width * pxScale;
            }
            continue;
        }
        const rawFull = c.measureText(text.slice(start, start + ends[outIdx + count - 1])).width * pxScale;
        const full = Number.isFinite(rawFull) && rawFull > 0 ? rawFull : 0;
        if (full === 0) {
            outIdx += count;
            continue;
        }
        const segWidths = new Map();
        const isolated = new Float64Array(count);
        let prevEnd = 0;
        let sum = 0;
        for (let k = 0; k < count; k++) {
            const end = ends[outIdx + k];
            let w = 0;
            if (end > prevEnd) {
                const seg = text.slice(start + prevEnd, start + end);
                const cached = segWidths.get(seg);
                if (cached !== undefined) {
                    w = cached;
                } else {
                    const rw = c.measureText(seg).width;
                    w = Number.isFinite(rw) && rw > 0 ? rw : 0;
                    segWidths.set(seg, w);
                }
                prevEnd = end;
            }
            isolated[k] = w;
            sum += w;
        }
        let acc = 0;
        let prevOut = 0;
        if (sum > 0) {
            const scale = full / sum;
            for (let k = 0; k < count; k++) {
                acc += isolated[k] * scale;
                const val = Math.max(prevOut, Math.min(full, acc));
                out[outIdx + k] = val;
                prevOut = val;
            }
        } else {
            for (let k = 0; k < count; k++) {
                const val = Math.max(prevOut, Math.min(full, full * ((k + 1) / count)));
                out[outIdx + k] = val;
                prevOut = val;
            }
        }
        out[outIdx + count - 1] = full;
        outIdx += count;
    }
    return out;
}

const GLYPH_EMPTY = 0;
const GLYPH_MONO = 1;
const GLYPH_SUSPECT = 2;

// Scans a glyph rectangle from a `fillStyle = '#fff'` pass. Returns `GLYPH_SUSPECT` when any
// meaningfully covered pixel has a channel below 200 — either a genuine colour glyph or a
// monochrome glyph whose edges carry unequal RGB channels from browser subpixel antialiasing.
function scanWhitePass(rgba, stride, gx, w, h) {
    let any = false;
    const xOff = gx * 4;
    for (let row = 0; row < h; row++) {
        const rowBase = row * stride + xOff;
        for (let col = 0; col < w; col++) {
            const p = rowBase + col * 4;
            const a = rgba[p + 3];
            if (a === 0) continue;
            any = true;
            if (a > 48 && Math.min(rgba[p], rgba[p + 1], rgba[p + 2]) < 200) {
                return GLYPH_SUSPECT;
            }
        }
    }
    return any ? GLYPH_MONO : GLYPH_EMPTY;
}

// Confirms whether a `GLYPH_SUSPECT` glyph is genuinely a colour glyph (emoji, COLR/CPAL, CBDT,
// sbix) by comparing its `#fff` pass against a `fillStyle = '#000'` pass on a cleared transparent
// canvas. Monochrome glyphs follow `fillStyle` and drop to black (even with subpixel AA), whereas
// colour glyphs keep their own RGB — including dark/black emoji that were already near-black on
// the `#fff` pass.
function confirmsColorGlyph(white, whiteStride, whiteGx, black, blackStride, blackGx, w, h) {
    const wOff = whiteGx * 4;
    const bOff = blackGx * 4;
    for (let row = 0; row < h; row++) {
        const wRow = row * whiteStride + wOff;
        const bRow = row * blackStride + bOff;
        for (let col = 0; col < w; col++) {
            const wp = wRow + col * 4;
            const wa = white[wp + 3];
            if (wa <= 48) continue;
            const bp = bRow + col * 4;
            const ba = black[bp + 3];
            if (ba <= 48) continue;
            if (black[bp] > 32 || black[bp + 1] > 32 || black[bp + 2] > 32) return true;
            if (wa > 128 && white[wp] <= 32 && white[wp + 1] <= 32 && white[wp + 2] <= 32) {
                return true;
            }
        }
    }
    return false;
}

// `text` drawn with its pen at x = `phase` (0 to 1 px) on the baseline: a 20-byte header of
// little-endian i32s (width, height, left of the pen, top above the baseline, 1 for a colour
// image) and the pixels, one coverage byte each, or premultiplied RGBA for a colour image
// (emoji). Empty when nothing is drawn.
export function rasterize(font, text, rtl, lang, phase, scale = 1) {
    const pxScale = normalizeScale(scale);
    const c = setup(font, rtl, lang, pxScale);
    if (!c) return new Uint8Array(0);
    const m = c.measureText(text);
    const left = Math.floor(phase - m.actualBoundingBoxLeft * pxScale) - 1;
    const right = Math.ceil(phase + m.actualBoundingBoxRight * pxScale) + 1;
    const top = Math.ceil(m.actualBoundingBoxAscent * pxScale) + 1;
    const bottom = Math.ceil(m.actualBoundingBoxDescent * pxScale) + 1;
    const w = right - left, h = top + bottom;
    if (!(w > 2 && h > 2) || w > 4096 || h > 4096) return new Uint8Array(0);
    const canvas = c.canvas;
    if (canvas.width < w || canvas.height < h) {
        canvas.width = Math.max(canvas.width, w);
        canvas.height = Math.max(canvas.height, h);
        // A resized canvas forgets its state and transform.
        last = '';
        lastScale = 1;
        setup(font, rtl, lang, pxScale);
    }
    clearDeviceRect(c, w, h, pxScale);
    c.fillStyle = '#fff';
    c.fillText(text, (phase - left) / pxScale, top / pxScale);
    const rgba = c.getImageData(0, 0, w, h).data;
    const stride = w * 4;
    const state = scanWhitePass(rgba, stride, 0, w, h);
    if (state === GLYPH_EMPTY) return new Uint8Array(0);
    let color = false;
    if (state === GLYPH_SUSPECT) {
        clearDeviceRect(c, w, h, pxScale);
        c.fillStyle = '#000';
        c.fillText(text, (phase - left) / pxScale, top / pxScale);
        const black = c.getImageData(0, 0, w, h).data;
        color = confirmsColorGlyph(rgba, stride, 0, black, stride, 0, w, h);
    }
    const out = new Uint8Array(20 + (color ? w * h * 4 : w * h));
    const head = new DataView(out.buffer);
    [w, h, left, top, color ? 1 : 0].forEach((v, i) => head.setInt32(i * 4, v, true));
    if (color) {
        for (let i = 0; i < rgba.length; i += 4) {
            const a = rgba[i + 3];
            out[20 + i] = (rgba[i] * a + 127) / 255;
            out[21 + i] = (rgba[i + 1] * a + 127) / 255;
            out[22 + i] = (rgba[i + 2] * a + 127) / 255;
            out[23 + i] = a;
        }
    } else {
        for (let i = 0, p = 20; i < rgba.length; i += 4, p++) out[p] = rgba[i + 3];
    }
    return out;
}

// Batched fallback glyph rasterizer: packs queued glyphs sharing `(font, rtl, lang)` onto
// horizontal canvas strips (up to `STRIP_MAX_W` px wide) so an entire strip completes in one
// `getImageData` readback. Returns concatenated records (one per input): 20-byte LE i32 header
// `[w, h, left, top, color]` followed by `0` (empty), `w*h` (alpha), or `w*h*4` (premul RGBA) bytes.
export function rasterizeBatch(font, rtl, lang, texts, textEnds, phases, scale = 1) {
    const count = textEnds.length;
    if (count === 0) return new Uint8Array(0);
    const pxScale = normalizeScale(scale);
    const c = setup(font, rtl, lang, pxScale);
    if (!c) return new Uint8Array(count * 20);

    const items = new Array(count);
    let prevEnd = 0;
    for (let i = 0; i < count; i++) {
        const end = textEnds[i];
        const slice = texts.slice(prevEnd, end);
        prevEnd = end;
        const phase = phases[i] ?? 0;
        const m = c.measureText(slice);
        const left = Math.floor(phase - m.actualBoundingBoxLeft * pxScale) - 1;
        const right = Math.ceil(phase + m.actualBoundingBoxRight * pxScale) + 1;
        const top = Math.ceil(m.actualBoundingBoxAscent * pxScale) + 1;
        const bottom = Math.ceil(m.actualBoundingBoxDescent * pxScale) + 1;
        const w = right - left, h = top + bottom;
        const valid = (w > 2 && h > 2) && w <= 4096 && h <= 4096;
        items[i] = { slice, phase, left, top, w: valid ? w : 0, h: valid ? h : 0, gx: 0, bx: 0, color: false, data: null };
    }

    // Partition valid glyphs into horizontal strips bounded by `STRIP_MAX_W` and
    // `STRIP_MAX_BYTES`. Glyphs wider than `STRIP_MAX_W` (up to 4096 px) get a dedicated solo strip.
    const strips = [];
    let cur = [], stripW = 0, stripH = 0;
    let maxStripW = 0, maxStripH = 0;
    const pushStrip = (stripItems, w, h) => {
        strips.push({ items: stripItems, w, h });
        if (w > maxStripW) maxStripW = w;
        if (h > maxStripH) maxStripH = h;
    };
    for (let i = 0; i < count; i++) {
        const it = items[i];
        if (it.w === 0) continue;
        if (it.w > STRIP_MAX_W) {
            if (cur.length > 0) {
                pushStrip(cur, stripW, stripH);
                cur = [];
                stripW = 0;
                stripH = 0;
            }
            it.gx = 0;
            pushStrip([it], it.w, it.h);
            continue;
        }
        const nextW = stripW + it.w;
        const nextH = it.h > stripH ? it.h : stripH;
        if (cur.length > 0 && (nextW > STRIP_MAX_W || nextW * nextH * 4 > STRIP_MAX_BYTES)) {
            pushStrip(cur, stripW, stripH);
            cur = [];
            stripW = 0;
            stripH = 0;
        }
        it.gx = stripW;
        cur.push(it);
        stripW += it.w;
        if (it.h > stripH) stripH = it.h;
    }
    if (cur.length > 0) {
        pushStrip(cur, stripW, stripH);
    }

    if (maxStripW > 0 && maxStripH > 0) {
        const canvas = c.canvas;
        if (canvas.width < maxStripW || canvas.height < maxStripH) {
            canvas.width = Math.max(canvas.width, maxStripW);
            canvas.height = Math.max(canvas.height, maxStripH);
            last = '';
            lastScale = 1;
            setup(font, rtl, lang, pxScale);
        }
        for (let s = 0; s < strips.length; s++) {
            const strip = strips[s];
            clearDeviceRect(c, strip.w, strip.h, pxScale);
            c.fillStyle = '#fff';
            for (let k = 0; k < strip.items.length; k++) {
                const it = strip.items[k];
                c.fillText(it.slice, (it.gx + it.phase - it.left) / pxScale, it.top / pxScale);
            }
            const rgba = c.getImageData(0, 0, strip.w, strip.h).data;
            const stride = strip.w * 4;
            const suspects = [];
            let probeW = 0, probeH = 0;
            for (let k = 0; k < strip.items.length; k++) {
                const it = strip.items[k];
                const state = scanWhitePass(rgba, stride, it.gx, it.w, it.h);
                if (state === GLYPH_EMPTY) {
                    it.w = 0;
                    it.h = 0;
                    continue;
                }
                if (state === GLYPH_SUSPECT) {
                    it.bx = probeW;
                    probeW += it.w;
                    if (it.h > probeH) probeH = it.h;
                    suspects.push(it);
                }
            }
            if (suspects.length > 0) {
                clearDeviceRect(c, probeW, probeH, pxScale);
                c.fillStyle = '#000';
                for (let k = 0; k < suspects.length; k++) {
                    const it = suspects[k];
                    c.fillText(it.slice, (it.bx + it.phase - it.left) / pxScale, it.top / pxScale);
                }
                const black = c.getImageData(0, 0, probeW, probeH).data;
                const blackStride = probeW * 4;
                for (let k = 0; k < suspects.length; k++) {
                    const it = suspects[k];
                    it.color = confirmsColorGlyph(rgba, stride, it.gx, black, blackStride, it.bx, it.w, it.h);
                }
            }
            for (let k = 0; k < strip.items.length; k++) {
                const it = strip.items[k];
                if (it.w === 0) continue;
                const color = it.color;
                const payload = new Uint8Array(color ? it.w * it.h * 4 : it.w * it.h);
                if (color) {
                    let dst = 0;
                    for (let row = 0; row < it.h; row++) {
                        const rowBase = row * stride + it.gx * 4;
                        for (let col = 0; col < it.w; col++) {
                            const p = rowBase + col * 4;
                            const a = rgba[p + 3];
                            payload[dst++] = (rgba[p] * a + 127) / 255;
                            payload[dst++] = (rgba[p + 1] * a + 127) / 255;
                            payload[dst++] = (rgba[p + 2] * a + 127) / 255;
                            payload[dst++] = a;
                        }
                    }
                } else {
                    let dst = 0;
                    for (let row = 0; row < it.h; row++) {
                        const rowBase = row * stride + it.gx * 4;
                        for (let col = 0; col < it.w; col++) {
                            payload[dst++] = rgba[rowBase + col * 4 + 3];
                        }
                    }
                }
                it.data = payload;
            }
        }
        if (canvas.width > STRIP_MAX_W || canvas.height > STRIP_MAX_W) {
            canvas.width = Math.min(canvas.width, STRIP_MAX_W);
            canvas.height = Math.min(canvas.height, STRIP_MAX_W);
            last = '';
            lastScale = 1;
        }
    }

    let totalBytes = count * 20;
    for (let i = 0; i < count; i++) {
        if (items[i].data) totalBytes += items[i].data.length;
    }
    const out = new Uint8Array(totalBytes);
    const view = new DataView(out.buffer);
    let offset = 0;
    for (let i = 0; i < count; i++) {
        const it = items[i];
        if (!it.data) {
            offset += 20;
            continue;
        }
        view.setInt32(offset, it.w, true);
        view.setInt32(offset + 4, it.h, true);
        view.setInt32(offset + 8, it.left, true);
        view.setInt32(offset + 12, it.top, true);
        view.setInt32(offset + 16, it.color ? 1 : 0, true);
        out.set(it.data, offset + 20);
        offset += 20 + it.data.length;
    }
    return out;
}
