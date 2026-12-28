function captureControlSelection(el) {
    if (!el || typeof el.setSelectionRange !== 'function') return null;
    try {
        const start = el.selectionStart;
        const end = el.selectionEnd;
        if (typeof start !== 'number' || typeof end !== 'number') return null;
        return { start, end, dir: el.selectionDirection ?? 'none' };
    } catch {
        return null;
    }
}

function restoreControlSelection(el, saved) {
    if (!el || !saved || typeof el.setSelectionRange !== 'function') return;
    try {
        if (el.selectionStart === saved.start
            && el.selectionEnd === saved.end
            && (el.selectionDirection ?? 'none') === saved.dir) {
            return;
        }
        el.setSelectionRange(saved.start, saved.end, saved.dir);
    } catch {}
}

function writeClipboardFallback(text) {
    if (typeof document === 'undefined' || !document.body || typeof document.execCommand !== 'function') {
        throw new Error('Clipboard copy failed.');
    }
    const active = document.activeElement ?? null;
    const savedControlSel = captureControlSelection(active);
    const selection = typeof document.getSelection === 'function' ? document.getSelection() : null;
    const ranges = [];
    if (selection) {
        for (let i = 0; i < selection.rangeCount; i++) {
            ranges.push(selection.getRangeAt(i).cloneRange());
        }
    }
    const field = document.createElement('textarea');
    field.value = text;
    field.readOnly = true;
    field.tabIndex = -1;
    field.setAttribute('aria-hidden', 'true');
    field.setAttribute('data-rune-clipboard', '');
    field.style.cssText = 'position:fixed;left:-9999px;top:0;width:1px;height:1px;padding:0;border:0;opacity:0;pointer-events:none;font-size:16px;';
    document.body.append(field);
    try {
        if (typeof field.focus === 'function') field.focus({ preventScroll: true });
        if (typeof field.select === 'function') field.select();
        if (typeof field.setSelectionRange === 'function') field.setSelectionRange(0, field.value.length);
        if (!document.execCommand('copy')) {
            throw new Error('Clipboard copy failed.');
        }
    } finally {
        field.remove();
        const restoreSelection = () => {
            if (!selection) return;
            try {
                selection.removeAllRanges();
                for (const range of ranges) selection.addRange(range);
            } catch {}
        };
        const restoreFocus = () => {
            if (!active || typeof active.focus !== 'function') return;
            if ((active === document.body || active === document.documentElement) && document.activeElement === active) return;
            try {
                active.focus({ preventScroll: true });
            } catch {}
        };
        if (savedControlSel) {
            restoreSelection();
            restoreFocus();
            restoreControlSelection(active, savedControlSel);
        } else {
            restoreFocus();
            restoreSelection();
        }
    }
}

// Plain text, with HTML and a PNG image (a Uint8Array) beside it when there are some (`html`
// is '' and `png` empty otherwise). Empty text isn't written beside another form. Falls back
// to a temporary off-screen `<textarea>` and `document.execCommand('copy')` when the async
// Clipboard API is absent or rejects and plain text is available.
export async function writeClipboard(text, html, png) {
    const hasHtml = Boolean(html);
    const hasPng = Boolean(png && png.length);
    const rich = hasHtml || hasPng;
    const hasPlain = Boolean(text) || !rich;
    const clipboard = globalThis.navigator?.clipboard;
    if (!clipboard) {
        if (!hasPlain) throw new Error('Clipboard requires HTTPS.');
        writeClipboardFallback(text);
        return;
    }
    if (rich) {
        if (typeof ClipboardItem !== 'undefined' && typeof clipboard.write === 'function') {
            try {
                const forms = {};
                if (text) forms['text/plain'] = new Blob([text], { type: 'text/plain' });
                if (hasHtml) forms['text/html'] = new Blob([html], { type: 'text/html' });
                if (hasPng) forms['image/png'] = new Blob([png.slice()], { type: 'image/png' });
                await clipboard.write([new ClipboardItem(forms)]);
                return;
            } catch (err) {
                if (!hasPlain) throw err;
                const denied = err?.name === 'NotAllowedError' || err?.name === 'SecurityError';
                if (!denied && typeof clipboard.writeText === 'function') {
                    try {
                        await clipboard.writeText(text);
                        return;
                    } catch {}
                }
                writeClipboardFallback(text);
                return;
            }
        }
        if (!hasPlain) {
            throw new Error(typeof ClipboardItem === 'undefined'
                ? 'ClipboardItem is unavailable in this browser.'
                : 'Clipboard.write is unavailable in this browser.');
        }
    }
    if (typeof clipboard.writeText === 'function') {
        try {
            await clipboard.writeText(text);
            return;
        } catch {}
    }
    writeClipboardFallback(text);
}

// Shared PNG encoder source used both inside a Blob Web Worker (off main thread) and as a
// time-sliced CompressionStream fallback when a strict CSP blocks blob: workers. Matches
// `crates/rune-image/src/mips.rs::straight_rgba` (linear-premultiplied mip 0 -> straight sRGB
// RGBA8) and `crates/rune/src/drag_out/mod.rs::encode_png` (8-bit RGBA, Perceptual sRGB chunk).
function pngEncoderCore() {
    const CRC_TABLE = new Uint32Array(256);
    for (let n = 0; n < 256; n++) {
        let c = n;
        for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
        CRC_TABLE[n] = c >>> 0;
    }
    function crc32(parts) {
        let c = 0xffffffff;
        for (let p = 0; p < parts.length; p++) {
            const b = parts[p];
            for (let i = 0; i < b.length; i++) c = CRC_TABLE[(c ^ b[i]) & 0xff] ^ (c >>> 8);
        }
        return (c ^ 0xffffffff) >>> 0;
    }
    let srgbTables = null;
    function getSrgbTables() {
        if (srgbTables) return srgbTables;
        const STEPS = 4096;
        const dec = (s) => (s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4));
        const decode = new Float32Array(256);
        const up = new Float32Array(256);
        for (let i = 0; i < 256; i++) {
            decode[i] = dec(i / 255);
            up[i] = i === 255 ? Infinity : dec((i + 0.5) / 255);
        }
        const coarse = new Uint8Array(STEPS + 1);
        for (let i = 0; i <= STEPS; i++) {
            const t = i / STEPS;
            let lo = 0, hi = 256;
            while (lo < hi) {
                const mid = (lo + hi) >>> 1;
                if (up[mid] <= t) lo = mid + 1; else hi = mid;
            }
            coarse[i] = lo;
        }
        srgbTables = { decode, up, coarse, STEPS };
        return srgbTables;
    }
    function unpremulRow(src, srcOff, rowBytes, dst) {
        const { decode, up, coarse, STEPS } = getSrgbTables();
        for (let i = 0; i < rowBytes; i += 4) {
            const a = src[srcOff + i + 3];
            if (a === 255) {
                dst[i] = src[srcOff + i];
                dst[i + 1] = src[srcOff + i + 1];
                dst[i + 2] = src[srcOff + i + 2];
                dst[i + 3] = 255;
            } else if (a === 0) {
                dst[i] = 0; dst[i + 1] = 0; dst[i + 2] = 0; dst[i + 3] = 0;
            } else {
                const invA = 255 / a;
                for (let c = 0; c < 3; c++) {
                    let v = decode[src[srcOff + i + c]] * invA;
                    if (v < 0) v = 0; else if (v > 1) v = 1;
                    const b = coarse[(v * STEPS) | 0];
                    dst[i + c] = b + (v >= up[b] ? 1 : 0);
                }
                dst[i + 3] = a;
            }
        }
    }
    function writeU32(arr, off, v) {
        arr[off] = (v >>> 24) & 0xff;
        arr[off + 1] = (v >>> 16) & 0xff;
        arr[off + 2] = (v >>> 8) & 0xff;
        arr[off + 3] = v & 0xff;
    }
    function makeChunk(typeStr, data) {
        const type = new Uint8Array([typeStr.charCodeAt(0), typeStr.charCodeAt(1), typeStr.charCodeAt(2), typeStr.charCodeAt(3)]);
        const out = new Uint8Array(12 + data.length);
        writeU32(out, 0, data.length);
        out.set(type, 4);
        out.set(data, 8);
        writeU32(out, 8 + data.length, crc32([type, data]));
        return out;
    }
    async function encodePng(width, height, rgba, premul, maxBytes, yieldBudgetMs) {
        const rowBytes = width * 4;
        if (width <= 0 || height <= 0 || rgba.byteLength !== rowBytes * height) {
            return { code: 'failed', error: 'invalid RGBA dimensions' };
        }
        // Fixed PNG overhead: 8 sig + 25 IHDR + 13 sRGB + 12 IDAT header/crc + 12 IEND = 70 B.
        const OVERHEAD = 70;
        if (maxBytes <= OVERHEAD) return { code: 'too_large', error: 'image exceeds clipboard size limits' };
        const cs = new CompressionStream('deflate');
        const writer = cs.writable.getWriter();
        const reader = cs.readable.getReader();
        const idatParts = [];
        let idatLen = 0;
        let tooLarge = false;
        const readDone = (async () => {
            while (true) {
                const { value, done } = await reader.read();
                if (done) break;
                idatLen += value.byteLength;
                if (idatLen + OVERHEAD > maxBytes) {
                    tooLarge = true;
                    await reader.cancel();
                    break;
                }
                idatParts.push(value);
            }
        })();
        const stripRows = Math.max(1, Math.min(height, Math.floor((256 * 1024) / (rowBytes + 1)) || 1));
        const straightBuf = premul ? new Uint8Array(rowBytes) : null;
        let sliceStart = yieldBudgetMs > 0 ? performance.now() : 0;
        try {
            for (let y = 0; y < height && !tooLarge; y += stripRows) {
                const rows = Math.min(stripRows, height - y);
                const strip = new Uint8Array(rows * (rowBytes + 1));
                for (let r = 0; r < rows; r++) {
                    const srcOff = (y + r) * rowBytes;
                    let src = rgba;
                    let off = srcOff;
                    if (premul) {
                        unpremulRow(rgba, srcOff, rowBytes, straightBuf);
                        src = straightBuf;
                        off = 0;
                    }
                    const dstOff = r * (rowBytes + 1);
                    strip[dstOff] = 1; // PNG Sub filter
                    strip[dstOff + 1] = src[off];
                    strip[dstOff + 2] = src[off + 1];
                    strip[dstOff + 3] = src[off + 2];
                    strip[dstOff + 4] = src[off + 3];
                    for (let i = 4; i < rowBytes; i++) {
                        strip[dstOff + 1 + i] = (src[off + i] - src[off + i - 4]) & 0xff;
                    }
                }
                await writer.write(strip);
                if (yieldBudgetMs > 0 && performance.now() - sliceStart >= yieldBudgetMs) {
                    await new Promise((res) => setTimeout(res, 0));
                    sliceStart = performance.now();
                }
            }
            if (tooLarge) { await writer.abort().catch(() => {}); } else { await writer.close(); }
        } catch (e) {
            if (!tooLarge) throw e;
        }
        await readDone;
        if (tooLarge) return { code: 'too_large', error: 'image exceeds clipboard size limits' };
        const ihdrData = new Uint8Array(13);
        writeU32(ihdrData, 0, width);
        writeU32(ihdrData, 4, height);
        ihdrData[8] = 8; ihdrData[9] = 6; // 8-bit RGBA
        const sig = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        const ihdr = makeChunk('IHDR', ihdrData);
        const srgb = makeChunk('sRGB', new Uint8Array([0]));
        const iend = new Uint8Array([0, 0, 0, 0, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82]);
        const idatType = new Uint8Array([0x49, 0x44, 0x41, 0x54]);
        const total = sig.length + ihdr.length + srgb.length + 12 + idatLen + iend.length;
        if (total > maxBytes) return { code: 'too_large', error: 'image exceeds clipboard size limits' };
        const png = new Uint8Array(total);
        let pos = 0;
        png.set(sig, pos); pos += sig.length;
        png.set(ihdr, pos); pos += ihdr.length;
        png.set(srgb, pos); pos += srgb.length;
        writeU32(png, pos, idatLen); pos += 4;
        png.set(idatType, pos); pos += 4;
        const idatStart = pos - 4;
        for (let i = 0; i < idatParts.length; i++) {
            png.set(idatParts[i], pos);
            pos += idatParts[i].byteLength;
        }
        writeU32(png, pos, crc32([png.subarray(idatStart, pos)])); pos += 4;
        png.set(iend, pos);
        return { png };
    }
    return { encodePng };
}

let pngCore = null;
let pngWorker = null;
let pngWorkerBroken = false;
let pngWorkerSeq = 0;
const pngWorkerPending = new Map();

function getPngWorker() {
    if (pngWorker) return pngWorker;
    if (pngWorkerBroken || typeof Worker !== 'function' || typeof Blob !== 'function' || typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') {
        return null;
    }
    try {
        const src = `const core = (${pngEncoderCore.toString()})();\nself.onmessage = async (ev) => {\n  const { id, width, height, buf, premul, maxBytes } = ev.data;\n  try {\n    const res = await core.encodePng(width, height, new Uint8Array(buf), premul, maxBytes, 0);\n    if (res.png) { self.postMessage({ id, png: res.png.buffer }, [res.png.buffer]); }\n    else { self.postMessage({ id, code: res.code, error: res.error }); }\n  } catch (e) {\n    self.postMessage({ id, code: "failed", error: String(e && e.message || e) });\n  }\n};`;
        const url = URL.createObjectURL(new Blob([src], { type: 'text/javascript' }));
        const w = new Worker(url);
        URL.revokeObjectURL(url);
        w.onmessage = (ev) => {
            const msg = ev.data;
            const entry = pngWorkerPending.get(msg.id);
            if (!entry) return;
            pngWorkerPending.delete(msg.id);
            entry.resolve(msg.png ? { png: new Uint8Array(msg.png) } : { code: msg.code || 'failed', error: msg.error || 'PNG encode failed' });
        };
        w.onerror = () => {
            pngWorkerBroken = true;
            pngWorker = null;
            try { w.terminate(); } catch {}
            for (const entry of pngWorkerPending.values()) entry.resolve({ fallback: true });
            pngWorkerPending.clear();
        };
        pngWorker = w;
        return w;
    } catch {
        pngWorkerBroken = true;
        return null;
    }
}

// Encodes straight or linear-premultiplied mip-0 RGBA8 as PNG off the main thread using a
// Blob Web Worker + CompressionStream('deflate'), falling back to time-sliced async
// CompressionStream if Workers are unavailable or blocked by CSP.
export async function encodePngAsync(width, height, bytes, premul, maxBytes) {
    const w = getPngWorker();
    if (w) {
        const id = ++pngWorkerSeq;
        // Copy only if bytes is a view into a larger backing buffer (e.g. WASM linear memory).
        const owned = (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength) ? bytes : bytes.slice();
        // Keep a fallback copy only if we have not yet confirmed the worker accepts messages (CSP
        // can reject blob: workers asynchronously via onerror on the first message).
        const res = await new Promise((resolve) => {
            pngWorkerPending.set(id, { resolve });
            w.postMessage({ id, width, height, buf: owned.buffer, premul, maxBytes }, [owned.buffer]);
        });
        if (!res.fallback) return res;
        return { fallback: true };
    }
    if (!pngCore) pngCore = pngEncoderCore();
    return pngCore.encodePng(width, height, bytes, premul, maxBytes, 6);
}

// Writes a PNG image inside the active user gesture by creating a `ClipboardItem` holding a
// `Promise<Blob>` synchronously and encoding the PNG off the main thread (Web Worker +
// CompressionStream('deflate') on Chrome 80+, Firefox 113+, Safari 16.4+; time-sliced
// CompressionStream when CSP blocks blob: workers; legacy main-thread Rust encoder where
// CompressionStream is absent).
const activeClipboardCancels = new Set();

// Cancels any deferred `writeClipboardImage` encode timers and mutes in-flight async PNG encodes
// during fatal panic teardown or `rune::web::shutdown()` so Rust closures never fire after release.
export function disposeAllClipboardWrites() {
    for (const cancel of Array.from(activeClipboardCancels)) {
        try { cancel(); } catch {}
    }
    activeClipboardCancels.clear();
}

export function writeClipboardImage(extract, checkOutcome, maxBytes) {
    const clipboard = navigator.clipboard;
    if (!clipboard || typeof clipboard.write !== 'function') {
        return Promise.reject(new Error('Clipboard image write requires HTTPS and Clipboard.write.'));
    }
    if (typeof ClipboardItem === 'undefined') {
        return Promise.reject(new Error('ClipboardItem is unavailable in this browser.'));
    }
    // Cancel the deferred encode if `clipboard.write` settles early (e.g. NotAllowedError)
    // so Rust wasm_bindgen closures dropped on settlement are never invoked afterward.
    let settled = false;
    let timerId = null;
    const blobPromise = new Promise((resolve, reject) => {
        timerId = setTimeout(async () => {
            timerId = null;
            if (settled) { reject(new Error('clipboard write settled')); return; }
            try {
                const hasStream = typeof CompressionStream === 'function';
                const out = extract(hasStream);
                if (!out || out.error) {
                    reject(new Error((out && out.error) || 'Image copy aborted.'));
                    return;
                }
                let png;
                if (out.png && out.png.length) {
                    png = out.png;
                } else if (out.bytes && out.width && out.height) {
                    let encoded = await encodePngAsync(out.width, out.height, out.bytes, !!out.premul, maxBytes);
                    if (settled) { reject(new Error('clipboard write settled')); return; }
                    if (encoded.fallback) {
                        // First-message CSP worker error neutered the transferred buffer; re-extract and use time-sliced stream.
                        const retry = extract(true);
                        if (!retry || retry.error || !retry.bytes) {
                            reject(new Error((retry && retry.error) || 'Image copy aborted.'));
                            return;
                        }
                        if (!pngCore) pngCore = pngEncoderCore();
                        encoded = await pngCore.encodePng(retry.width, retry.height, retry.bytes, !!retry.premul, maxBytes, 6);
                    }
                    if (settled) { reject(new Error('clipboard write settled')); return; }
                    if (!encoded.png) {
                        checkOutcome(encoded.code || 'failed');
                        reject(new Error(encoded.error || 'PNG encode failed.'));
                        return;
                    }
                    png = encoded.png;
                } else {
                    reject(new Error('Image copy aborted.'));
                    return;
                }
                if (settled) { reject(new Error('clipboard write settled')); return; }
                if (!checkOutcome('')) {
                    reject(new Error('copy superseded'));
                    return;
                }
                resolve(new Blob([png], { type: 'image/png' }));
            } catch (e) {
                reject(e);
            }
        }, 0);
    });
    const cancel = () => {
        settled = true;
        activeClipboardCancels.delete(cancel);
        if (timerId !== null) { clearTimeout(timerId); timerId = null; }
        blobPromise.catch(() => {});
    };
    activeClipboardCancels.add(cancel);
    try {
        const writePromise = clipboard.write([new ClipboardItem({ 'image/png': blobPromise })]);
        return writePromise.then(
            (v) => { cancel(); return v; },
            (e) => { cancel(); throw e; },
        );
    } catch (e) {
        cancel();
        return Promise.reject(e);
    }
}

const MAX_IMAGE_PIXELS = 64 * 1024 * 1024;
const MAX_TRANSCODE_PIXELS = 4_000_000;

function fitTranscodeSize(w, h, maxPixels = MAX_TRANSCODE_PIXELS) {
    if (w * h <= maxPixels) return [w, h];
    const scale = Math.sqrt(maxPixels / (w * h));
    let tw = Math.max(1, Math.floor(w * scale));
    let th = Math.max(1, Math.floor(h * scale));
    if (tw * th > maxPixels) {
        if (tw >= th) tw = Math.max(1, Math.floor(maxPixels / th));
        else th = Math.max(1, Math.floor(maxPixels / tw));
    }
    return [tw, th];
}

function isRasterImageType(type) {
    if (typeof type !== 'string') return false;
    const t = type.toLowerCase();
    return t.startsWith('image/') && t !== 'image/svg+xml';
}

// Decodes a non-PNG raster image blob (JPEG, WebP, GIF, AVIF, BMP, etc.) via `createImageBitmap`
// and re-encodes it as PNG bytes within `MAX_IMAGE_PIXELS` and `max` bytes, proportionally scaling
// images above `MAX_TRANSCODE_PIXELS` and retrying once at 0.5x if the PNG still exceeds `max`.
async function transcodeImageToPng(blob, max) {
    if (typeof globalThis.createImageBitmap !== 'function') return undefined;
    let bitmap;
    try {
        bitmap = await globalThis.createImageBitmap(blob);
    } catch {
        return undefined;
    }
    let canvas;
    try {
        const w = bitmap.width | 0, h = bitmap.height | 0;
        if (w <= 0 || h <= 0 || w * h > MAX_IMAGE_PIXELS) return undefined;
        const [tw, th] = fitTranscodeSize(w, h);
        const encode = async (ew, eh) => {
            if (!canvas) {
                if (typeof globalThis.OffscreenCanvas === 'function') {
                    canvas = new globalThis.OffscreenCanvas(ew, eh);
                } else if (typeof globalThis.document?.createElement === 'function') {
                    canvas = globalThis.document.createElement('canvas');
                    canvas.width = ew;
                    canvas.height = eh;
                }
            } else {
                canvas.width = ew;
                canvas.height = eh;
            }
            const ctx = canvas?.getContext('2d');
            if (!ctx) return { done: true, bytes: undefined };
            ctx.drawImage(bitmap, 0, 0, ew, eh);
            if (typeof canvas.convertToBlob === 'function') {
                const out = await canvas.convertToBlob({ type: 'image/png' });
                if (!out || out.size <= 0) return { done: true, bytes: undefined };
                return out.size <= max
                    ? { done: true, bytes: new Uint8Array(await out.arrayBuffer()) }
                    : { done: false, bytes: undefined };
            }
            if (typeof canvas.toBlob === 'function') {
                const out = await new Promise((resolve) => canvas.toBlob(resolve, 'image/png'));
                if (!out || out.size <= 0) return { done: true, bytes: undefined };
                return out.size <= max
                    ? { done: true, bytes: new Uint8Array(await out.arrayBuffer()) }
                    : { done: false, bytes: undefined };
            }
            if (typeof ctx.getImageData === 'function') {
                const data = ctx.getImageData(0, 0, ew, eh)?.data;
                if (!data) return { done: true, bytes: undefined };
                const res = await encodePngAsync(ew, eh, new Uint8Array(data.buffer, data.byteOffset, data.byteLength), false, max);
                if (res?.png) return { done: true, bytes: res.png };
                return res?.code === 'too_large'
                    ? { done: false, bytes: undefined }
                    : { done: true, bytes: undefined };
            }
            return { done: true, bytes: undefined };
        };
        const first = await encode(tw, th);
        if (first.done) return first.bytes;
        const rw = Math.max(1, Math.floor(tw * 0.5));
        const rh = Math.max(1, Math.floor(th * 0.5));
        if (rw === tw && rh === th) return undefined;
        return (await encode(rw, rh)).bytes;
    } catch {
        return undefined;
    } finally {
        if (canvas) { try { canvas.width = 0; canvas.height = 0; } catch {} }
        bitmap.close?.();
    }
}

// `{ text, html, png }`, each undefined when the clipboard lacks it; `html` only when `rich`,
// and `png` (a Uint8Array of at most `maxImage` bytes) only when `image`. `read()` starts
// before the first await, inside the input handler; where it fails, plain `readText()` is the
// fallback.
export async function readClipboard(rich, image, maxImage) {
    const clipboard = navigator.clipboard;
    if (!clipboard) throw new Error('Clipboard requires HTTPS.');
    if (rich && clipboard.read) {
        try {
            let text, html, png;
            for (const item of await clipboard.read()) {
                if (text === undefined && item.types.includes('text/plain')) text = await (await item.getType('text/plain')).text();
                if (html === undefined && item.types.includes('text/html')) html = await (await item.getType('text/html')).text();
                if (image && png === undefined) {
                    const imgType = item.types.includes('image/png') ? 'image/png' : item.types.find(isRasterImageType);
                    if (imgType) png = await pngBytes(await item.getType(imgType), maxImage);
                }
            }
            return { text, html, png };
        } catch {}
    }
    return { text: await clipboard.readText() };
}

// A PNG or raster image blob's PNG bytes, or undefined when unsupported or larger than `max`.
export async function pngBytes(blob, max) {
    if (!blob) return undefined;
    const type = String(blob.type ?? '').toLowerCase();
    if (!type || type === 'image/png') {
        return blob.size <= max ? new Uint8Array(await blob.arrayBuffer()) : undefined;
    }
    if (isRasterImageType(type)) return transcodeImageToPng(blob, max);
    return undefined;
}

// Opens `url` in a new tab with no opener or referrer. False when no click or key press was
// active, which browsers block: with `noopener` the browser returns null whether or not the
// tab opened, so the page's user activation, read before `window.open` spends it, is all there
// is to go on. Browsers without `navigator.userActivation` say true.
export function openLink(url) {
    const parsed = new URL(url);
    if (!['https:', 'http:', 'mailto:', 'tel:', 'sms:'].includes(parsed.protocol)) throw new Error('Unsupported link scheme.');
    const activation = navigator.userActivation;
    const active = !activation || activation.isActive;
    if (parsed.protocol === 'tel:' || parsed.protocol === 'sms:') {
        // Hand off in place so mobile browsers do not leave a blank tab behind.
        location.assign(parsed.href);
    } else {
        window.open(parsed.href, '_blank', 'noopener,noreferrer');
    }
    return active;
}

const activePopups = new Set();

// Returns `[availLeft, availTop, availWidth, availHeight]` for the opener's screen in CSS pixels,
// or `null` when unavailable.
export function screenWorkArea() {
    const s = globalThis.window?.screen ?? globalThis.screen;
    if (!s) return null;
    const w = Number(s.availWidth ?? s.width);
    const h = Number(s.availHeight ?? s.height);
    if (!(Number.isFinite(w) && w > 0 && Number.isFinite(h) && h > 0)) return null;
    const left = Number.isFinite(Number(s.availLeft)) ? Number(s.availLeft) : 0;
    const top = Number.isFinite(Number(s.availTop)) ? Number(s.availTop) : 0;
    return [left, top, w, h];
}

// Opens a same-origin browser popup window via `window.open('', '_blank', features)` and mounts a
// full-viewport `<canvas>` in its document. Returns a handle whose `error` is non-empty when the
// browser blocked the popup or denied access to its document.
export function openPopupWindow(title, features, openInactive, onClose) {
    const openerWin = globalThis.window;
    if (!openerWin || typeof openerWin.open !== 'function') {
        return { error: 'window.open is unavailable' };
    }
    let popup = null;
    try {
        popup = openerWin.open('', '_blank', features || 'popup=yes');
    } catch (err) {
        return { error: `window.open failed: ${err?.message ?? err}` };
    }
    if (!popup || popup.closed) {
        return { error: 'the browser blocked the popup window' };
    }
    let doc = null;
    let canvas = null;
    try {
        doc = popup.document;
        if (!doc || typeof doc.createElement !== 'function') {
            throw new Error('popup document is unavailable');
        }
        doc.title = typeof title === 'string' ? title : '';
        const openerLang = globalThis.document?.documentElement?.getAttribute?.('lang');
        if (openerLang && doc.documentElement && !doc.documentElement.getAttribute?.('lang')) {
            doc.documentElement.setAttribute('lang', openerLang);
        }
        if (doc.head && typeof doc.head.append === 'function') {
            const meta = doc.createElement('meta');
            meta.setAttribute?.('name', 'viewport');
            meta.setAttribute?.('content', 'width=device-width, initial-scale=1');
            doc.head.append(meta);
        }
        if (doc.documentElement?.style) {
            doc.documentElement.style.cssText = 'margin:0;padding:0;width:100%;height:100%;overflow:hidden;';
        }
        if (!doc.body) {
            throw new Error('popup document.body is unavailable');
        }
        if (doc.body.style) {
            doc.body.style.cssText = 'margin:0;padding:0;width:100%;height:100%;overflow:hidden;';
        }
        canvas = doc.createElement('canvas');
        if (canvas.style) {
            canvas.style.cssText = 'position:fixed;inset:0;width:100%;height:100%;display:block;outline:none;';
        }
        doc.body.append(canvas);
    } catch (err) {
        try { popup.close?.(); } catch {}
        return { error: `failed to initialize popup document: ${err?.message ?? err}` };
    }
    const handle = { popup, doc, canvas, error: null, closed: false, disposed: false, detach: null };
    const notifyClose = () => {
        if (handle.closed || handle.disposed) return;
        handle.closed = true;
        handle.detach?.();
        activePopups.delete(handle);
        try { onClose?.(); } catch {}
    };
    const onPageHide = (event) => {
        if (event?.persisted) return;
        notifyClose();
    };
    const onUnload = () => notifyClose();
    try {
        popup.addEventListener?.('pagehide', onPageHide);
        popup.addEventListener?.('unload', onUnload);
    } catch {}
    handle.detach = () => {
        try {
            popup.removeEventListener?.('pagehide', onPageHide);
            popup.removeEventListener?.('unload', onUnload);
        } catch {}
        handle.detach = null;
    };
    activePopups.add(handle);
    try {
        if (openInactive) openerWin.focus?.();
        else popup.focus?.();
    } catch {}
    return handle;
}

export function popupError(handle) {
    return typeof handle?.error === 'string' && handle.error.length > 0 ? handle.error : null;
}

export function popupCanvas(handle) {
    return handle?.canvas ?? null;
}

export function isPopupClosed(handle) {
    if (!handle || handle.closed || handle.disposed || !handle.popup) return true;
    try {
        return Boolean(handle.popup.closed);
    } catch {
        return true;
    }
}

export function focusPopup(handle) {
    if (!handle || handle.closed || handle.disposed || !handle.popup) return;
    try {
        if (!handle.popup.closed) handle.popup.focus?.();
    } catch {}
}

export function movePopup(handle, x, y) {
    if (!handle || handle.closed || handle.disposed || !handle.popup) return;
    if (!Number.isFinite(x) || !Number.isFinite(y)) return;
    try {
        if (!handle.popup.closed) handle.popup.moveTo?.(Math.round(x), Math.round(y));
    } catch {}
}

export function resizePopup(handle, width, height) {
    if (!handle || handle.closed || handle.disposed || !handle.popup) return;
    if (!(Number.isFinite(width) && width > 0 && Number.isFinite(height) && height > 0)) return;
    try {
        if (handle.popup.closed) return;
        const p = handle.popup;
        const dw = Number.isFinite(p.outerWidth) && Number.isFinite(p.innerWidth) ? Math.max(0, p.outerWidth - p.innerWidth) : 0;
        const dh = Number.isFinite(p.outerHeight) && Number.isFinite(p.innerHeight) ? Math.max(0, p.outerHeight - p.innerHeight) : 0;
        p.resizeTo?.(Math.round(width + dw), Math.round(height + dh));
    } catch {}
}

// Returns `[screenX, screenY, innerWidth, innerHeight, outerWidth, outerHeight]` in CSS pixels.
export function popupBounds(handle) {
    if (!handle || handle.closed || handle.disposed || !handle.popup) return null;
    try {
        const p = handle.popup;
        if (p.closed) return null;
        const x = Number(p.screenX ?? p.screenLeft ?? 0);
        const y = Number(p.screenY ?? p.screenTop ?? 0);
        const iw = Number(p.innerWidth ?? 0);
        const ih = Number(p.innerHeight ?? 0);
        const ow = Number(p.outerWidth ?? iw);
        const oh = Number(p.outerHeight ?? ih);
        if (![x, y, iw, ih, ow, oh].every(Number.isFinite)) return null;
        return [x, y, Math.max(0, iw), Math.max(0, ih), Math.max(0, ow), Math.max(0, oh)];
    } catch {
        return null;
    }
}

export function closePopup(handle) {
    if (!handle || handle.disposed) return;
    handle.disposed = true;
    handle.closed = true;
    handle.detach?.();
    activePopups.delete(handle);
    try {
        if (handle.popup && !handle.popup.closed) handle.popup.close?.();
    } catch {}
}

export function disposeAllPopups() {
    for (const handle of Array.from(activePopups)) {
        closePopup(handle);
    }
}

// `url` resolved against the page, and whether it stays on the page's origin.
export function resolveLink(url) {
    const parsed = new URL(url, document.baseURI);
    if (!['https:', 'http:', 'mailto:', 'tel:', 'sms:'].includes(parsed.protocol)) throw new Error('Unsupported link scheme.');
    return [parsed.href, parsed.origin === location.origin];
}

export function assignLink(href) {
    location.assign(href);
}

// Active location watchers updated whenever `pushUrl` / `replaceUrl` or `syncLocation` observes a
// programmatic history mutation, so subsequent Back/Forward `popstate` + `hashchange` events
// compare against the post-navigation URL and double-fires for one navigation deliver once.
const locationWatchers = new Set();

function syncLocationWatchers(href) {
    for (const sync of locationWatchers) sync(href);
}

// Current page URL (`window.location.href`), or '' when unavailable.
export function currentUrl() {
    try {
        const href = globalThis.window?.location?.href ?? globalThis.location?.href;
        return typeof href === 'string' ? href : '';
    } catch {
        return '';
    }
}

function resolveSameOriginHistoryUrl(url) {
    const base = currentUrl() || globalThis.document?.baseURI;
    if (!base) throw new Error('Page location is unavailable.');
    const parsed = new URL(url, base);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        throw new Error('Unsupported history URL scheme.');
    }
    const pageOrigin = globalThis.window?.location?.origin ?? globalThis.location?.origin;
    if (pageOrigin && parsed.origin !== pageOrigin) {
        throw new Error('History URL must match the page origin.');
    }
    return parsed.href;
}

function updateHistory(url, replace) {
    const href = resolveSameOriginHistoryUrl(url);
    const hist = globalThis.window?.history ?? globalThis.history;
    const method = replace ? 'replaceState' : 'pushState';
    if (!hist || typeof hist[method] !== 'function') {
        throw new Error('Browser history API is unavailable.');
    }
    const beforeHref = currentUrl();
    try {
        if (replace) hist.replaceState(null, '', href);
        else hist.pushState(null, '', href);
    } catch (err) {
        throw new Error(err?.message || String(err));
    }
    const afterHref = currentUrl();
    const next = (afterHref && afterHref !== beforeHref) ? afterHref : href;
    syncLocationWatchers(next);
    return next;
}

// Pushes a same-origin URL via `history.pushState`, catching `SecurityError` cleanly and
// returning the resolved absolute URL.
export function pushUrl(url) {
    return updateHistory(url, false);
}

// Replaces the current same-origin URL via `history.replaceState`, catching `SecurityError`
// cleanly and returning the resolved absolute URL.
export function replaceUrl(url) {
    return updateHistory(url, true);
}

// Steps back one entry in browser history via `history.back()`.
export function historyBack() {
    const hist = globalThis.window?.history ?? globalThis.history;
    if (!hist || typeof hist.back !== 'function') return;
    try {
        hist.back();
    } catch {
        // Ignore sandboxed or unavailable history rejections cleanly.
    }
}

// Synchronizes active `watchLocation` deduplication state with the current `window.location.href`
// (e.g. after `App::same_tab_router` mutated `history` directly) and returns it.
export function syncLocation() {
    const href = currentUrl();
    if (href) syncLocationWatchers(href);
    return href;
}

// Subscribes to `popstate` and `hashchange` on `window`. Every non-empty `popstate` is forwarded
// with `isPopstate = true` even when the URL string is unchanged (for same-URL modal Back-guards),
// while `hashchange` is deduplicated against `lastHref` (so a `popstate` + `hashchange` pair for
// one hash navigation delivers once). Returns a dispose callback that removes both listeners.
export function watchLocation(callback) {
    let disposed = false;
    let lastHref = currentUrl();
    const sync = href => { lastHref = href; };
    locationWatchers.add(sync);
    const onPopstate = () => {
        if (disposed) return;
        const href = currentUrl();
        if (!href) return;
        lastHref = href;
        callback(href, true);
    };
    const onHashchange = () => {
        if (disposed) return;
        const href = currentUrl();
        if (!href || href === lastHref) return;
        lastHref = href;
        callback(href, false);
    };
    const target = globalThis.window ?? globalThis;
    target.addEventListener('popstate', onPopstate);
    target.addEventListener('hashchange', onHashchange);
    return () => {
        if (disposed) return;
        disposed = true;
        locationWatchers.delete(sync);
        target.removeEventListener('popstate', onPopstate);
        target.removeEventListener('hashchange', onHashchange);
    };
}

export function objectUrl(bytes, type) {
    // `bytes` may be a view over shared wasm memory (threaded builds), which
    // `Blob` rejects; copy into an unshared buffer first, matching `printPdf`.
    return URL.createObjectURL(new Blob([bytes.slice()], { type }));
}

export function revokeUrl(url) {
    URL.revokeObjectURL(url);
}

// Sets `canvas`'s CSS cursor, or clears it when `css` is empty. Clears first so a rejected
// value never leaves a prior cursor behind: Safari reads `image-set()` in a cursor only with
// its `-webkit-` prefix, and Firefox ignores `image-set()` in `cursor` and falls back to `url()`.
export function setCursor(canvas, css) {
    canvas.style.removeProperty('cursor');
    if (!css) return;
    canvas.style.cursor = css;
    if (!canvas.style.cursor) canvas.style.cursor = `-webkit-${css}`;
    if (!canvas.style.cursor && css.startsWith('image-set(')) {
        const fallback = css.replace(/^image-set\(\s*(url\((?:"[^"]*"|'[^']*'|[^)]*)\))\s+[^)]*\)/, '$1');
        if (fallback !== css) canvas.style.cursor = fallback;
    }
}

// Resolves in the page's next idle time, or after `timeout` ms at the latest.
export function nextIdle(timeout) {
    return new Promise((resolve) => globalThis.requestIdleCallback ? requestIdleCallback(() => resolve(), { timeout }) : setTimeout(resolve, timeout));
}

const activeIdleTaskCancels = new Set();

// Cancels every pending one-shot idle task registered via `scheduleIdleTask`.
export function disposeAllIdleTasks() {
    for (const cancel of Array.from(activeIdleTaskCancels)) {
        try { cancel(); } catch {}
    }
    activeIdleTaskCancels.clear();
}

// Schedules a one-shot idle callback. When `requestIdleCallback` is available, pairs it with a
// `timeout + 50` ms `setTimeout` backstop (250 ms for the default 200 ms timeout) so throttled
// idle queues cannot stall warmup; whichever fires first cancels its twin before invoking `cb`.
// When `requestIdleCallback` is unavailable (e.g. Safari), falls back to `setTimeout(due, fallbackMs)`.
export function scheduleIdleTask(cb, timeoutMs = 200, fallbackMs = 50) {
    const timeout = typeof timeoutMs === 'number' && Number.isFinite(timeoutMs) && timeoutMs >= 0 ? timeoutMs : 200;
    const fallback = typeof fallbackMs === 'number' && Number.isFinite(fallbackMs) && fallbackMs >= 0 ? fallbackMs : 50;
    let done = false;
    let idleId = null;
    let idleCancel = null;
    let timerId = null;
    let timerCancel = null;

    const clearTimers = () => {
        if (idleId !== null) {
            const id = idleId;
            const cancelFn = idleCancel;
            idleId = null;
            idleCancel = null;
            if (typeof cancelFn === 'function') {
                try { cancelFn.call(globalThis, id); } catch {}
            }
        }
        if (timerId !== null) {
            const id = timerId;
            const cancelFn = timerCancel;
            timerId = null;
            timerCancel = null;
            if (typeof cancelFn === 'function') {
                try { cancelFn.call(globalThis, id); } catch {}
            }
        }
    };

    const cancel = () => {
        if (done) return;
        done = true;
        activeIdleTaskCancels.delete(cancel);
        clearTimers();
    };

    const finish = () => {
        if (done) return;
        done = true;
        activeIdleTaskCancels.delete(cancel);
        clearTimers();
        if (typeof cb === 'function') cb();
    };

    const onIdle = () => {
        idleId = null;
        idleCancel = null;
        finish();
    };

    const onTimer = () => {
        timerId = null;
        timerCancel = null;
        finish();
    };

    const armTimeout = (delay) => {
        const setFn = globalThis.setTimeout;
        const cancelFn = typeof globalThis.clearTimeout === 'function' ? globalThis.clearTimeout : null;
        timerCancel = cancelFn;
        timerId = setFn.call(globalThis, onTimer, delay);
        if (done && timerId !== null) clearTimers();
    };

    activeIdleTaskCancels.add(cancel);
    if (typeof globalThis.requestIdleCallback === 'function') {
        try {
            const ricFn = globalThis.requestIdleCallback;
            idleCancel = typeof globalThis.cancelIdleCallback === 'function' ? globalThis.cancelIdleCallback : null;
            idleId = ricFn.call(globalThis, onIdle, { timeout });
            if (!done) armTimeout(timeout + 50);
            else if (idleId !== null) clearTimers();
        } catch {
            idleId = null;
            idleCancel = null;
            if (!done) armTimeout(fallback);
        }
    } else {
        armTimeout(fallback);
    }
    return cancel;
}

// Matches `MAX_FONT_BYTES` in `rune-text-fonts` (`crates/rune-text-fonts/src/fonts/full_faces.rs`).
export const DEFAULT_MAX_FETCH_BYTES = 64 * 1024 * 1024;
export const DEFAULT_FETCH_TIMEOUT_MS = 30_000;

function fetchSizeLimitError(cap) {
    const err = new Error(`response exceeds maximum size of ${cap} bytes`);
    err.runeLimit = true;
    return err;
}

function fetchTimeoutError(timeoutMs) {
    const err = new Error(`fetch timed out after ${timeoutMs}ms`);
    err.name = 'TimeoutError';
    return err;
}

function fetchAbortError(reason) {
    if (reason instanceof Error) return reason;
    const err = new Error(typeof reason === 'string' && reason ? reason : 'fetch aborted');
    err.name = 'AbortError';
    return err;
}

function parseFetchContentLength(headers) {
    const raw = headers?.get?.('content-length');
    if (raw == null) return null;
    let max = null;
    for (const part of String(raw).split(',')) {
        const trimmed = part.trim();
        if (!/^\d+$/.test(trimmed)) return null;
        const n = Number(trimmed);
        if (max === null || n > max) max = n;
    }
    return max;
}

async function cancelFetchBody(body) {
    if (body && typeof body.cancel === 'function') {
        try { await body.cancel(); } catch {}
    }
}

export async function fetchBytes(
    url,
    maxBytes = DEFAULT_MAX_FETCH_BYTES,
    timeoutMs = DEFAULT_FETCH_TIMEOUT_MS,
    signal = undefined,
) {
    const cap = maxBytes == null ? DEFAULT_MAX_FETCH_BYTES : maxBytes;
    if (typeof cap !== 'number' || !Number.isFinite(cap) || cap < 0) {
        throw new RangeError(`invalid maxBytes: ${cap}`);
    }
    const timeout = timeoutMs == null ? DEFAULT_FETCH_TIMEOUT_MS : timeoutMs;
    if (typeof timeout !== 'number' || !Number.isFinite(timeout) || timeout <= 0) {
        throw new RangeError(`invalid timeoutMs: ${timeout}`);
    }
    const externalSignal = signal && typeof signal === 'object' ? signal : null;
    if (externalSignal?.aborted) {
        throw fetchAbortError(externalSignal.reason);
    }

    const base = globalThis.document?.baseURI;
    const target = base ? new URL(url, base) : new URL(url);
    const controller = typeof AbortController === 'function' ? new AbortController() : null;
    let timedOut = false;
    let aborted = false;
    let activeReader = null;
    let abortReject;
    const abortPromise = new Promise((_, reject) => {
        abortReject = reject;
    });
    const abortSettled = abortPromise.catch(() => {});

    // Avoid hanging on a stuck ReadableStream/body cancel after timeout or external abort.
    const settleCancel = (cancel) => {
        let pending;
        try {
            pending = cancel();
        } catch {
            return Promise.resolve();
        }
        const safe = Promise.resolve(pending).catch(() => {});
        if (aborted) return Promise.resolve();
        return Promise.race([safe, abortSettled]);
    };

    const triggerAbort = (reason) => {
        if (aborted) return;
        aborted = true;
        const reader = activeReader;
        activeReader = null;
        // Reject before cancelling/aborting so a native ReadableStream cannot resolve a pending
        // read() with { done: true } ahead of abortPromise and return truncated bytes.
        abortReject(reason);
        if (reader) {
            try { Promise.resolve(reader.cancel(reason)).catch(() => {}); } catch {}
        }
        if (controller && !controller.signal.aborted) {
            controller.abort(reason);
        }
    };

    const raceAbort = (promise) => {
        if (aborted) {
            promise.catch(() => {});
            return abortPromise;
        }
        promise.catch(() => {});
        return Promise.race([promise, abortPromise]);
    };

    const onExternalAbort = externalSignal
        ? () => triggerAbort(fetchAbortError(externalSignal.reason))
        : null;
    if (externalSignal && onExternalAbort) {
        externalSignal.addEventListener('abort', onExternalAbort, { once: true });
    }
    const timer = setTimeout(() => {
        timedOut = true;
        triggerAbort(fetchTimeoutError(timeout));
    }, timeout);

    try {
        const init = controller ? { signal: controller.signal } : undefined;
        const fetchPromise = fetch(target, init);
        fetchPromise.then((res) => {
            if (aborted) cancelFetchBody(res?.body);
        }, () => {});
        const response = await raceAbort(fetchPromise);
        if (!response.ok) {
            await settleCancel(() => cancelFetchBody(response.body));
            throw new Error(`HTTP ${response.status}`);
        }
        const declared = parseFetchContentLength(response.headers);
        if (declared !== null && declared > cap) {
            const err = fetchSizeLimitError(cap);
            if (controller && !controller.signal.aborted) controller.abort(err);
            await settleCancel(() => cancelFetchBody(response.body));
            throw err;
        }
        if (response.body && typeof response.body.getReader === 'function') {
            const reader = response.body.getReader();
            activeReader = reader;
            const chunks = [];
            let total = 0;
            let completed = false;
            try {
                while (true) {
                    const { done, value } = await raceAbort(reader.read());
                    if (done) {
                        completed = true;
                        break;
                    }
                    if (!value) continue;
                    const chunk = value instanceof Uint8Array
                        ? value
                        : ArrayBuffer.isView(value)
                            ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
                            : new Uint8Array(value);
                    if (chunk.byteLength === 0) continue;
                    if (total + chunk.byteLength > cap) {
                        const err = fetchSizeLimitError(cap);
                        if (controller && !controller.signal.aborted) controller.abort(err);
                        throw err;
                    }
                    chunks.push(chunk);
                    total += chunk.byteLength;
                }
            } finally {
                const wasActive = activeReader === reader;
                if (wasActive) activeReader = null;
                try {
                    if (!completed && wasActive) {
                        await settleCancel(() => reader.cancel());
                    }
                } finally {
                    try { reader.releaseLock(); } catch {}
                }
            }
            if (chunks.length === 0) return new Uint8Array(0);
            if (chunks.length === 1) {
                const only = chunks[0];
                return only.byteOffset === 0 && only.byteLength === only.buffer.byteLength
                    ? only
                    : only.slice();
            }
            const out = new Uint8Array(total);
            let offset = 0;
            for (const chunk of chunks) {
                out.set(chunk, offset);
                offset += chunk.byteLength;
            }
            return out;
        }
        const buf = await raceAbort(response.arrayBuffer());
        if (buf.byteLength > cap) {
            const err = fetchSizeLimitError(cap);
            if (controller && !controller.signal.aborted) controller.abort(err);
            throw err;
        }
        return new Uint8Array(buf);
    } catch (err) {
        if (timedOut) throw fetchTimeoutError(timeout);
        throw err;
    } finally {
        clearTimeout(timer);
        if (externalSignal && onExternalAbort) {
            externalSignal.removeEventListener('abort', onExternalAbort);
        }
    }
}

export function resolveUrl(url, base) {
    return new URL(url, base).href;
}

// Browser preferred languages as BCP 47 tags, most preferred first (`Cx::system_languages`).
export function preferredLanguages() {
    const nav = globalThis.navigator;
    if (!nav) return [];
    const raw = nav.languages?.length ? [...nav.languages] : (nav.language ? [nav.language] : []);
    return raw.filter(tag => typeof tag === 'string' && tag.trim().length > 0);
}

// Browser resolved hour cycle (`"h11"`, `"h12"`, `"h23"`, `"h24"`, or `""` when unavailable).
// `{ hour: 'numeric' }` is required by ECMA-402 so `resolvedOptions()` includes `hourCycle`/`hour12`.
export function systemHourCycle() {
    try {
        const opts = new Intl.DateTimeFormat(undefined, { hour: 'numeric' }).resolvedOptions();
        if (typeof opts.hourCycle === 'string' && opts.hourCycle.length > 0) {
            return opts.hourCycle;
        }
        if (typeof opts.hour12 === 'boolean') {
            return opts.hour12 ? 'h12' : 'h23';
        }
    } catch {}
    return '';
}

const activeViewportDisposers = new Set();

export function visualViewportScale() {
    const s = globalThis.window?.visualViewport?.scale;
    return typeof s === 'number' && Number.isFinite(s) && s > 0 ? s : 1;
}

// Detaches all active viewport listeners (calling `clearInlineCanvasStyle` for each tracked
// viewport's canvas) and disconnects any remaining inline-canvas fallback watchers whose viewport
// never started (such as during panic teardown) without altering their fallback style.
export function disposeAllViewports() {
    for (const dispose of Array.from(activeViewportDisposers)) {
        try {
            dispose();
        } catch {}
    }
    for (const cleanup of Array.from(activeInlineCleanups)) {
        try {
            cleanup();
        } catch {}
    }
}

// Host-page caret blink override (`globalThis.rune.setCaretBlink` and pre-mount
// `globalThis.RUNE_CARET_BLINK`). Browsers expose no API to read the OS cursor blink rate, so
// embedders can forward their own user preference here; persistence stays in the host app.
const caretBlinkListeners = new Set();
let installedSetCaretBlink = null;
let hostCaretBlink;

function normalizeCaretBlink(value) {
    if (value === undefined || value === null || value === 'system') {
        return { mode: 'system' };
    }
    if (value === false || value === 'off') {
        return { mode: 'off' };
    }
    if (typeof value === 'number') {
        return Number.isFinite(value) && value > 0
            ? { mode: 'period', onMs: value, offMs: value }
            : { mode: 'off' };
    }
    if (typeof value === 'object') {
        const on = value.on;
        const off = value.off === undefined ? on : value.off;
        if (typeof on === 'number' && typeof off === 'number') {
            return Number.isFinite(on) && Number.isFinite(off) && on > 0 && off > 0
                ? { mode: 'period', onMs: on, offMs: off }
                : { mode: 'off' };
        }
    }
    return null;
}

function currentHostCaretBlink() {
    if (hostCaretBlink !== undefined) return hostCaretBlink;
    if (globalThis.RUNE_CARET_BLINK !== undefined) {
        return normalizeCaretBlink(globalThis.RUNE_CARET_BLINK);
    }
    return null;
}

function ensureCaretBlinkGlobal() {
    if (installedSetCaretBlink) return;
    installedSetCaretBlink = (value) => {
        const next = normalizeCaretBlink(value);
        if (!next) return;
        hostCaretBlink = next;
        for (const listener of Array.from(caretBlinkListeners)) {
            listener(next);
        }
    };
    try {
        if (!globalThis.rune || typeof globalThis.rune !== 'object') {
            globalThis.rune = {};
        }
        globalThis.rune.setCaretBlink = installedSetCaretBlink;
    } catch {}
}

function cleanupCaretBlinkGlobalIfEmpty() {
    if (caretBlinkListeners.size !== 0 || !installedSetCaretBlink) return;
    try {
        if (globalThis.rune && globalThis.rune.setCaretBlink === installedSetCaretBlink) {
            delete globalThis.rune.setCaretBlink;
        }
    } catch {}
    installedSetCaretBlink = null;
}

export function viewport(canvas, callback, embedded) {
    const document = canvas?.ownerDocument ?? globalThis.document;
    const window = document?.defaultView ?? globalThis.window;
    const getComputedStyle = (el) => {
        const target = typeof window?.getComputedStyle === 'function' ? window : globalThis;
        return target.getComputedStyle(el);
    };
    const matchMedia = (query) => {
        const target = typeof window?.matchMedia === 'function' ? window : globalThis;
        return target.matchMedia(query);
    };
    const ResizeObserver = window?.ResizeObserver ?? globalThis.ResizeObserver;
    const viewInnerWidth = () => (Number.isFinite(window?.innerWidth) ? window.innerWidth : globalThis.innerWidth);
    const viewInnerHeight = () => (Number.isFinite(window?.innerHeight) ? window.innerHeight : globalThis.innerHeight);
    const viewScreen = () => window?.screen ?? globalThis.screen;
    const rafHost = () => (typeof window?.requestAnimationFrame === 'function' ? window : globalThis);
    const probe = document.createElement('div');
    probe.style.cssText = 'position:fixed;visibility:hidden;pointer-events:none;padding:env(safe-area-inset-top) env(safe-area-inset-right) env(safe-area-inset-bottom) env(safe-area-inset-left)';
    document.body.append(probe);
    // The largest viewport: on iOS Safari `100lvh` is the viewport with the toolbar collapsed, so
    // a canvas or band sized from it doesn't change as the toolbar comes and goes mid-scroll.
    const largest = document.createElement('div');
    largest.style.cssText = 'position:fixed;top:0;left:0;width:0;height:100lvh;visibility:hidden;pointer-events:none';
    document.body.append(largest);
    // Cached `100lvh` height refreshed by ResizeObserver so visualViewport scroll/resize events
    // never force a synchronous layout via `largest.offsetHeight`.
    let largestHeight = largest.offsetHeight || 0;
    // Full-window canvases keep their layout-viewport CSS box (`position:fixed;inset:0;width:100%;height:100%`)
    // instead of shrinking to `window.visualViewport`: iOS Safari and Chrome on Android (since
    // Chrome 108's default `interactive-widget=resizes-visual`) resize only the visual viewport
    // when the virtual keyboard opens. Leaving the canvas at the layout viewport prevents squash
    // distortion and spurious relayouts; instead report the visual viewport's vertical band
    // (plus `scale` when pinch-zoomed past 1.01) so Rune preserves `keyboard_inset` detection
    // under accessibility pinch-zoom without mistaking pure pinch-zoom for a keyboard.
    const readOrientation = () => {
        const type = viewScreen()?.orientation?.type;
        if (typeof type === 'string' && type.length > 0) return type;
        const angle = viewScreen()?.orientation?.angle;
        if (typeof angle === 'number' && Number.isFinite(angle)) return angle;
        return typeof window?.orientation === 'number' && Number.isFinite(window.orientation)
            ? window.orientation
            : null;
    };
    const readInsets = () => {
        if (embedded) return [0, 0, 0, 0];
        const s = getComputedStyle(probe);
        return [s.paddingTop, s.paddingRight, s.paddingBottom, s.paddingLeft].map(parseFloat);
    };
    let cachedInsets = null;
    let cachedInsetWidth = null;
    let cachedOrientation = readOrientation();
    const readViewport = (freshInsets = false) => {
        const iw = viewInnerWidth();
        const ih = viewInnerHeight();
        const layoutW = Number.isFinite(iw) && iw > 0 ? iw : 0;
        const orientation = readOrientation();
        const rotated = cachedInsetWidth !== layoutW || cachedOrientation !== orientation;
        const insets = freshInsets || cachedInsets === null || rotated
            ? (cachedInsetWidth = layoutW, cachedOrientation = orientation, cachedInsets = readInsets())
            : cachedInsets;
        const layoutH = Number.isFinite(ih) && ih > 0 ? ih : 0;
        const v = window.visualViewport;
        const scale = v && typeof v.scale === 'number' && Number.isFinite(v.scale) && v.scale > 0 ? v.scale : 1;
        let visual = null;
        if (!embedded && v && layoutH > 0) {
            const rawTop = typeof v.offsetTop === 'number' && Number.isFinite(v.offsetTop) ? v.offsetTop : 0;
            const vh = typeof v.height === 'number' && Number.isFinite(v.height) && v.height > 0 ? v.height : layoutH;
            if (scale > 1.01) {
                // Report unclamped `top + vh` so `(bottom - top) * scale == vh * scale` stays exact
                // even during iOS bottom rubber-band overscroll where `top + vh > layoutH`.
                const top = Math.max(0, rawTop);
                visual = [top, top + vh, layoutH, scale];
            } else if (vh > 0) {
                // Emit signed `rawTop` and unclamped `rawTop + vh` so Rust reads exact
                // `vh = bottom - top` and distinguishes stuck closed-keyboard pan from an open keyboard.
                visual = [rawTop, rawTop + vh, layoutH];
            }
        }
        return {
            h: largestHeight || ih,
            insets,
            visual,
        };
    };
    let disposed = false;
    let visualRaf = null;
    const cancelVisualRaf = () => {
        if (visualRaf !== null) {
            const host = typeof window?.cancelAnimationFrame === 'function' ? window : globalThis;
            if (typeof host.cancelAnimationFrame === 'function') host.cancelAnimationFrame(visualRaf);
            visualRaf = null;
        }
    };
    // Emit a viewport snapshot without re-reading `documentElement.fontSize` (already watched by
    // `textScaleObserver` and re-checked on `window.resize` / foreground visibility).
    const emitViewport = (freshInsets = false) => {
        if (disposed) return;
        cancelVisualRaf();
        checkDpr();
        if (disposed) return;
        callback(JSON.stringify({ kind: 'viewport', ...readViewport(freshInsets) }));
    };
    // Coalesce `visualViewport` `resize` + `scroll` bursts into one rAF pass per vsync so iOS
    // Safari keyboard animations and URL-bar collapse never run style reads + JSON serialization
    // twice per frame.
    const onVisualViewport = () => {
        if (disposed) return;
        const host = rafHost();
        if (typeof host.requestAnimationFrame !== 'function') {
            emitViewport(false);
            return;
        }
        if (visualRaf !== null) return;
        visualRaf = host.requestAnimationFrame(() => {
            visualRaf = null;
            emitViewport(false);
        });
    };
    const onInsetsResize = () => emitViewport(true);
    const onOrientationChange = () => {
        cachedInsets = null;
        emitViewport(true);
    };
    const onWindowResize = () => {
        if (disposed) return;
        largestHeight = largest.offsetHeight || 0;
        cancelVisualRaf();
        checkDpr();
        if (disposed) return;
        textScale();
        if (disposed) return;
        callback(JSON.stringify({ kind: 'viewport', ...readViewport(true) }));
    };
    const motion = matchMedia('(prefers-reduced-motion: reduce)');
    const reduced = () => callback(JSON.stringify({ kind: 'motion', reduced: motion.matches }));
    const transparency = matchMedia('(prefers-reduced-transparency: reduce)');
    const reducedTransparency = () => callback(JSON.stringify({ kind: 'transparency', reduced: transparency.matches }));
    // A primary pointer that can't hover (a touch screen): `Cx::hover_none`.
    const hoverNone = matchMedia('(hover: none)');
    const coarse = matchMedia('(pointer: coarse)');
    const pointer = () => callback(JSON.stringify({ kind: 'primary_pointer', hover: !hoverNone.matches, coarse: coarse.matches }));
    // A contrast theme (Windows' Contrast themes: `forced-colors`, with its system colours read
    // off a probe as sRGB bytes for `Cx::system_contrast`) and increased-contrast preference
    // (`prefers-contrast: more` or `forced-colors: active`, for `Cx::system_increased_contrast`).
    const forced = matchMedia('(forced-colors: active)');
    const moreContrast = matchMedia('(prefers-contrast: more)');
    const readContrast = () => {
        if (!forced.matches) return null;
        const swatch = document.createElement('span');
        swatch.style.cssText = 'position:fixed;visibility:hidden;forced-color-adjust:none';
        document.body.append(swatch);
        const colors = ['Canvas', 'CanvasText', 'Highlight', 'HighlightText', 'GrayText', 'ButtonFace', 'ButtonText', 'LinkText'].map((name) => {
            swatch.style.color = name;
            return (getComputedStyle(swatch).color.match(/\d+(\.\d+)?/g) ?? ['0', '0', '0']).slice(0, 3).map(Number);
        });
        swatch.remove();
        return colors;
    };
    const contrast = () => callback(JSON.stringify({
        kind: 'contrast',
        colors: readContrast(),
        increased: moreContrast.matches || forced.matches,
    }));
    // The browser's default font size (root `font-size` / 16px), for `Cx::system_text_scale`.
    // A hidden `10rem` probe observed by ResizeObserver fires whenever the user changes the
    // browser's font-size setting without needing a window resize.
    const readTextScale = () => {
        const root = document.documentElement;
        const px = root ? parseFloat(getComputedStyle(root).fontSize) : NaN;
        return Number.isFinite(px) && px > 0 ? px / 16 : 1;
    };
    let lastTextScale = readTextScale();
    const textScaleProbe = document.createElement('div');
    textScaleProbe.style.cssText = 'position:fixed;top:0;left:0;width:10rem;height:1px;visibility:hidden;pointer-events:none';
    document.body.append(textScaleProbe);
    const textScale = () => {
        if (disposed) return;
        const next = readTextScale();
        if (next === lastTextScale) return;
        lastTextScale = next;
        callback(JSON.stringify({ kind: 'text_scale', scale: next }));
    };
    let focusRetry = false;
    const focus = () => {
        if (disposed) return;
        if (callback(JSON.stringify({ kind: 'focus', focused: document.hasFocus() })) !== false) {
            focusRetry = false;
            return;
        }
        if (disposed || focusRetry) return;
        focusRetry = true;
        queueMicrotask(() => {
            if (!focusRetry || disposed) return;
            focusRetry = false;
            callback(JSON.stringify({ kind: 'focus', focused: document.hasFocus() }));
        });
    };
    let lastHourCycle = null;
    const languageChange = () => {
        if (disposed) return;
        callback(JSON.stringify({ kind: 'languages', languages: preferredLanguages() }));
        const hourCycle = systemHourCycle();
        if (hourCycle && hourCycle !== lastHourCycle) {
            lastHourCycle = hourCycle;
            callback(JSON.stringify({ kind: 'hour_cycle', hourCycle }));
        }
    };
    const CLOCK_DRIFT_THRESHOLD_MS = 2000;
    const sampleClock = () => ({
        wallMs: Date.now(),
        monoMs: performance.now(),
        tzOffsetMin: new Date().getTimezoneOffset(),
    });
    let lastClockSample = sampleClock();
    const checkClockChange = () => {
        if (disposed) return;
        const now = sampleClock();
        const prev = lastClockSample;
        lastClockSample = now;
        const tzChanged = now.tzOffsetMin !== prev.tzOffsetMin;
        const wallDelta = now.wallMs - prev.wallMs;
        const monoDelta = now.monoMs - prev.monoMs;
        const drift = Math.abs(wallDelta - monoDelta);
        if (tzChanged) {
            callback(JSON.stringify({ kind: 'clock_change', change: 'time_zone' }));
        } else if (Number.isFinite(drift) && drift >= CLOCK_DRIFT_THRESHOLD_MS) {
            callback(JSON.stringify({
                kind: 'clock_change',
                change: wallDelta < 0 ? 'system_clock' : 'significant_time',
            }));
        }
    };
    const emitVisibility = (visible, focused = document.hasFocus()) => {
        if (disposed) return;
        if (visible) {
            checkClockChange();
            if (disposed) return;
            checkDpr();
            if (disposed) return;
            textScale();
        } else {
            lastClockSample = sampleClock();
        }
        if (disposed) return;
        callback(JSON.stringify({ kind: 'visibility', visible, focused }));
    };
    const visibility = () => emitVisibility(!document.hidden);
    const hidePage = () => emitVisibility(false, false);
    const readDpr = () => {
        const dpr = window.devicePixelRatio;
        return typeof dpr === 'number' && Number.isFinite(dpr) && dpr > 0 ? dpr : 1;
    };
    let dprMedia = null;
    let lastDpr = readDpr();
    const watchDpr = (dpr = readDpr()) => {
        dprMedia?.removeEventListener('change', onDpr);
        dprMedia = null;
        if (disposed) return;
        let media = matchMedia(`(resolution: ${dpr}dppx)`);
        if (!media.matches) {
            const webkit = matchMedia(`(-webkit-device-pixel-ratio: ${dpr})`);
            if (webkit.matches) media = webkit;
        }
        dprMedia = media;
        dprMedia.addEventListener('change', onDpr, { once: true });
    };
    const emitDpr = (dpr) => {
        if (disposed || dpr === lastDpr) return;
        lastDpr = dpr;
        watchDpr(dpr);
        callback(JSON.stringify({ kind: 'dpr', scale: dpr }));
    };
    // Browser zoom, synthetic DPR overrides, and fractional DPR changes can shift
    // `devicePixelRatio` alongside `resize`, `visualViewport`, `device-pixel-content-box`, or
    // foreground `visibilitychange` without firing `matchMedia`.
    const checkDpr = () => emitDpr(readDpr());
    function onDpr() {
        if (disposed) return;
        const dpr = readDpr();
        if (dpr === lastDpr) {
            watchDpr(dpr);
            return;
        }
        emitDpr(dpr);
    }
    watchDpr(lastDpr);
    const screenOrientation = viewScreen()?.orientation;
    window.visualViewport?.addEventListener('resize', onVisualViewport);
    window.visualViewport?.addEventListener('scroll', onVisualViewport);
    window.addEventListener('resize', onWindowResize);
    window.addEventListener('orientationchange', onOrientationChange);
    screenOrientation?.addEventListener?.('change', onOrientationChange);
    // The safe area can change with no resize (Safari settles env() after a rotation's resize;
    // a Home Screen app's status bar): the probe's padding is the insets, so its border box follows
    // them (its content box is always empty, which is what an observer watches by default).
    const insets = new ResizeObserver(onInsetsResize);
    insets.observe(probe, { box: 'border-box' });
    const largestObserver = new ResizeObserver((entries) => {
        if (disposed) return;
        let next = largestHeight;
        const entry = entries && entries[entries.length - 1];
        const box = entry?.borderBoxSize;
        const blockSize = Array.isArray(box) ? box[0]?.blockSize : box?.blockSize;
        if (typeof blockSize === 'number' && Number.isFinite(blockSize) && blockSize > 0) {
            next = Math.round(blockSize);
        } else if (typeof entry?.contentRect?.height === 'number' && Number.isFinite(entry.contentRect.height) && entry.contentRect.height > 0) {
            next = Math.round(entry.contentRect.height);
        } else {
            next = largest.offsetHeight || 0;
        }
        if (next === largestHeight) return;
        largestHeight = next;
        emitViewport(false);
    });
    largestObserver.observe(largest, { box: 'border-box' });
    const textScaleObserver = new ResizeObserver(textScale);
    textScaleObserver.observe(textScaleProbe, { box: 'border-box' });
    let dprObserver = null;
    if (canvas) {
        try {
            dprObserver = new ResizeObserver(checkDpr);
            dprObserver.observe(canvas, { box: 'device-pixel-content-box' });
        } catch {
            dprObserver?.disconnect();
            dprObserver = null;
        }
    }
    motion.addEventListener('change', reduced);
    transparency.addEventListener('change', reducedTransparency);
    hoverNone.addEventListener('change', pointer);
    coarse.addEventListener('change', pointer);
    forced.addEventListener('change', contrast);
    moreContrast.addEventListener('change', contrast);
    window.addEventListener('focus', focus);
    window.addEventListener('blur', focus);
    window.addEventListener('languagechange', languageChange);
    document.addEventListener('visibilitychange', visibility);
    document.addEventListener('freeze', hidePage);
    document.addEventListener('resume', visibility);
    window.addEventListener('pagehide', hidePage);
    window.addEventListener('pageshow', visibility);
    const onCaretBlink = (payload) => {
        if (disposed) return;
        callback(JSON.stringify({ kind: 'caret_blink', ...payload }));
    };
    caretBlinkListeners.add(onCaretBlink);
    ensureCaretBlinkGlobal();
    // Mount is called while Rust is installing the shell; enter it once after installation with a
    // single snapshot instead of six separate callbacks.
    queueMicrotask(() => {
        if (disposed) return;
        cancelVisualRaf();
        lastTextScale = readTextScale();
        const caretBlink = currentHostCaretBlink();
        callback(JSON.stringify({
            kind: 'init',
            ...readViewport(true),
            reduced: motion.matches,
            reducedTransparency: transparency.matches,
            hover: !hoverNone.matches,
            coarse: coarse.matches,
            colors: readContrast(),
            increased: moreContrast.matches || forced.matches,
            textScale: lastTextScale,
            ...(caretBlink && caretBlink.mode !== 'system' ? { caretBlink } : {}),
            focused: document.hasFocus(),
            visible: !document.hidden,
        }));
        checkDpr();
    });
    const dispose = () => {
        if (disposed) return;
        disposed = true;
        focusRetry = false;
        cancelVisualRaf();
        caretBlinkListeners.delete(onCaretBlink);
        cleanupCaretBlinkGlobalIfEmpty();
        activeViewportDisposers.delete(dispose);
        clearInlineCanvasStyle(canvas);
        dprMedia?.removeEventListener('change', onDpr);
        dprMedia = null;
        dprObserver?.disconnect();
        dprObserver = null;
        window.visualViewport?.removeEventListener('resize', onVisualViewport);
        window.visualViewport?.removeEventListener('scroll', onVisualViewport);
        window.removeEventListener('resize', onWindowResize);
        window.removeEventListener('orientationchange', onOrientationChange);
        screenOrientation?.removeEventListener?.('change', onOrientationChange);
        insets.disconnect();
        largestObserver.disconnect();
        textScaleObserver.disconnect();
        motion.removeEventListener('change', reduced);
        transparency.removeEventListener('change', reducedTransparency);
        hoverNone.removeEventListener('change', pointer);
        coarse.removeEventListener('change', pointer);
        forced.removeEventListener('change', contrast);
        moreContrast.removeEventListener('change', contrast);
        window.removeEventListener('focus', focus);
        window.removeEventListener('blur', focus);
        window.removeEventListener('languagechange', languageChange);
        document.removeEventListener('visibilitychange', visibility);
        document.removeEventListener('freeze', hidePage);
        document.removeEventListener('resume', visibility);
        window.removeEventListener('pagehide', hidePage);
        window.removeEventListener('pageshow', visibility);
        probe.remove();
        largest.remove();
        textScaleProbe.remove();
    };
    activeViewportDisposers.add(dispose);
    return dispose;
}

const AUTO_HEIGHT = new Set(['auto', 'initial', 'unset', 'revert', 'revert-layer']);
const FALLBACK_HEIGHT_ATTR = 'data-rune-fallback-height';
const FALLBACK_HEIGHT_STYLE_ATTR = 'data-rune-fallback-sheet';
const FALLBACK_HEIGHT_VAR = '--rune-fallback-height';
const FALLBACK_HEIGHT_UNLAYERED_RULE = `:where([${FALLBACK_HEIGHT_ATTR}]){height:var(${FALLBACK_HEIGHT_VAR})}`;
const FALLBACK_HEIGHT_LAYERED_RULE = `@layer rune-fallback{${FALLBACK_HEIGHT_UNLAYERED_RULE}}`;
const PROBE_HEIGHT_TOLERANCE_PX = 2;
const fallbackSheetsByDoc = typeof WeakMap === 'function' ? new WeakMap() : null;
const inlineFallbackState = typeof WeakMap === 'function' ? new WeakMap() : null;
const activeInlineCleanups = new Set();

function safeComputedStyle(el) {
    if (!el) return null;
    const win = el.ownerDocument?.defaultView;
    const host = typeof win?.getComputedStyle === 'function' ? win : globalThis;
    if (typeof host.getComputedStyle !== 'function') return null;
    try {
        return host.getComputedStyle(el) ?? null;
    } catch {
        return null;
    }
}

function parseNonNegPx(value) {
    const s = String(value ?? '').trim().toLowerCase();
    if (!s.endsWith('px')) return NaN;
    const n = Number.parseFloat(s);
    return Number.isFinite(n) && n >= 0 ? n : NaN;
}

function horizontalChrome(cs) {
    if (!cs) return 0;
    return (parseNonNegPx(cs.paddingLeft) || 0) + (parseNonNegPx(cs.paddingRight) || 0)
        + (parseNonNegPx(cs.borderLeftWidth) || 0) + (parseNonNegPx(cs.borderRightWidth) || 0);
}

function verticalChrome(cs) {
    if (!cs) return 0;
    return (parseNonNegPx(cs.paddingTop) || 0) + (parseNonNegPx(cs.paddingBottom) || 0)
        + (parseNonNegPx(cs.borderTopWidth) || 0) + (parseNonNegPx(cs.borderBottomWidth) || 0);
}

function hasAutoToken(value) {
    return value.split(/\s+/).includes('auto');
}

// HTML `width`/`height` attributes (including those Rune writes while rendering) yield a computed
// `aspect-ratio: auto W / H`. Only a ratio without an `auto` token is an explicit authored ratio.
function isExplicitAspectRatio(value) {
    return Boolean(value && !AUTO_HEIGHT.has(value) && !hasAutoToken(value));
}

function readComputedMapSizing(el) {
    if (typeof el?.computedStyleMap !== 'function') return null;
    try {
        const map = el.computedStyleMap();
        if (!map || typeof map.get !== 'function') return null;
        return {
            height: String(map.get('height') ?? '').trim().toLowerCase(),
            aspect: String(map.get('aspect-ratio') ?? '').trim().toLowerCase(),
        };
    } catch {
        return null;
    }
}

function findStyleRoot(canvas) {
    if (typeof canvas.getRootNode !== 'function') return null;
    try {
        const root = canvas.getRootNode();
        if (!root || root === canvas) return null;
        const doc = canvas.ownerDocument ?? globalThis.document ?? null;
        if (doc && root === doc) return { root, isShadow: false, doc };
        const Shadow = doc?.defaultView?.ShadowRoot ?? globalThis.ShadowRoot;
        const isShadow = (typeof Shadow === 'function' && root instanceof Shadow)
            || (root.nodeType === 11 && 'host' in root);
        return isShadow ? { root, isShadow: true, doc: root.ownerDocument ?? doc } : null;
    } catch {
        return null;
    }
}

function layoutParentOf(node) {
    if (!node) return null;
    if (node.parentElement) return node.parentElement;
    if (typeof node.getRootNode !== 'function') return null;
    try {
        const root = node.getRootNode();
        if (root && root !== node && root.host) return root.host;
    } catch {}
    return null;
}

function isDisplayNone(canvas, cs) {
    if (String(cs?.display ?? '').trim().toLowerCase() === 'none') return true;
    let node = layoutParentOf(canvas);
    let depth = 0;
    while (node && depth++ < 128) {
        const ncs = safeComputedStyle(node);
        if (String(ncs?.display ?? '').trim().toLowerCase() === 'none') return true;
        node = layoutParentOf(node);
    }
    return false;
}

function isStretchedByParent(canvas, cs) {
    const pos = String(cs?.position ?? '').trim().toLowerCase();
    if (pos === 'absolute' || pos === 'fixed') return false;
    const parent = layoutParentOf(canvas);
    if (!parent) return false;
    const pcs = safeComputedStyle(parent);
    if (!pcs) return false;
    const display = String(pcs.display ?? '').trim().toLowerCase();
    const isFlex = display === 'flex' || display === 'inline-flex';
    const isGrid = display === 'grid' || display === 'inline-grid';
    if (!isFlex && !isGrid) return false;
    if (isFlex) {
        const dir = String(pcs.flexDirection ?? 'row').trim().toLowerCase();
        if (dir.startsWith('column')) {
            const grow = Number.parseFloat(String(cs?.flexGrow ?? '0'));
            if (Number.isFinite(grow) && grow > 0) return true;
            const basis = String(cs?.flexBasis ?? 'auto').trim().toLowerCase();
            return Boolean(basis && !AUTO_HEIGHT.has(basis) && basis !== 'content');
        }
    }
    // Only `auto` (or empty) inherits `align-items`; explicit `normal` overrides `stretch`.
    // In CSS Grid §10.4, `normal` aligns replaced elements as `start`, not `stretch`.
    const alignSelf = String(cs?.alignSelf ?? 'auto').trim().toLowerCase();
    const alignItems = String(pcs.alignItems || 'normal').trim().toLowerCase();
    const effective = !alignSelf || alignSelf === 'auto' ? alignItems : alignSelf;
    return isGrid ? effective === 'stretch' : (effective === 'stretch' || effective === 'normal');
}

function resolveHeightBoundPx(canvas, rawValue) {
    const s = String(rawValue ?? '').trim().toLowerCase();
    if (!s || s === 'none' || AUTO_HEIGHT.has(s)) return NaN;
    const px = parseNonNegPx(s);
    if (Number.isFinite(px)) return px;
    if (s.endsWith('%')) {
        const pct = Number.parseFloat(s);
        if (Number.isFinite(pct) && pct >= 0) {
            const parent = layoutParentOf(canvas);
            if (!parent) return NaN;
            const parentTyped = readComputedMapSizing(parent);
            if (parentTyped?.height && AUTO_HEIGHT.has(parentTyped.height)) return NaN;
            const parentRect = typeof parent.getBoundingClientRect === 'function'
                ? parent.getBoundingClientRect()
                : null;
            const parentH = Number.isFinite(parentRect?.height) ? parentRect.height : NaN;
            if (!(Number.isFinite(parentH) && parentH > 0)) return NaN;
            const contentH = Math.max(0, parentH - verticalChrome(safeComputedStyle(parent)));
            return (contentH * pct) / 100;
        }
    }
    return NaN;
}

// Non-destructive CSS-only check (never mutates `width`/`height` HTML attributes).
function inspectCssSizing(canvas) {
    const style = canvas.style;
    const inlineH = String(style.getPropertyValue?.('height') ?? style.height ?? '').trim().toLowerCase();
    if (inlineH && !AUTO_HEIGHT.has(inlineH)) return { owned: true, typed: null, cs: null };
    const inlineAspect = String(style.getPropertyValue?.('aspect-ratio') ?? style.aspectRatio ?? '').trim().toLowerCase();
    if (isExplicitAspectRatio(inlineAspect)) return { owned: true, typed: null, cs: null };
    const typed = readComputedMapSizing(canvas);
    if (typed && ((typed.height && !AUTO_HEIGHT.has(typed.height)) || isExplicitAspectRatio(typed.aspect))) {
        return { owned: true, typed, cs: null };
    }
    const cs = safeComputedStyle(canvas);
    const csAspect = String(cs?.aspectRatio ?? '').trim().toLowerCase();
    if (isExplicitAspectRatio(csAspect)) return { owned: true, typed, cs };
    return { owned: false, typed, cs };
}

function makeBoxHeightModel(canvas, cs) {
    const chromeX = horizontalChrome(cs);
    const chromeY = verticalChrome(cs);
    const borderBox = String(cs?.boxSizing ?? '').trim().toLowerCase() === 'border-box';
    const minH = resolveHeightBoundPx(canvas, cs?.minHeight);
    const maxH = resolveHeightBoundPx(canvas, cs?.maxHeight);
    const minVal = Number.isFinite(minH) ? minH : 0;
    const ownMinBox = borderBox ? Math.max(minVal, chromeY) : minVal + chromeY;
    const clampBorderBox = rawBorderH => {
        if (borderBox) {
            let total = rawBorderH;
            if (Number.isFinite(maxH)) total = Math.min(total, maxH);
            if (Number.isFinite(minH)) total = Math.max(total, minH);
            return Math.max(total, chromeY);
        }
        let contentH = rawBorderH - chromeY;
        if (Number.isFinite(maxH)) contentH = Math.min(contentH, maxH);
        if (Number.isFinite(minH)) contentH = Math.max(contentH, minH);
        return contentH + chromeY;
    };
    // Natural/intrinsic ratio (HTML `width`/`height` attributes) always applies to the content box.
    const expectedIntrinsicBoxHeight = (rectWidth, ratioW, ratioH) => {
        if (!(Number.isFinite(rectWidth) && rectWidth > 0 && ratioW > 0 && ratioH >= 0)) return NaN;
        return clampBorderBox(Math.max(0, rectWidth - chromeX) * (ratioH / ratioW) + chromeY);
    };
    // Explicit CSS `aspect-ratio` respects `box-sizing` (CSS Sizing Level 4 §5.1).
    const expectedCssAspectBoxHeight = (rectWidth, ratioW, ratioH) => {
        if (!(Number.isFinite(rectWidth) && rectWidth > 0 && ratioW > 0 && ratioH >= 0)) return NaN;
        return clampBorderBox(
            borderBox ? rectWidth * (ratioH / ratioW) : Math.max(0, rectWidth - chromeX) * (ratioH / ratioW) + chromeY,
        );
    };
    return { borderBox, chromeX, ownMinBox, expectedIntrinsicBoxHeight, expectedCssAspectBoxHeight };
}

function probeMatchesExpected(before, afterRect, ratioW, ratioH, direction, expectedBoxHeight) {
    const after = Number.isFinite(afterRect?.height) ? afterRect.height : NaN;
    if (!Number.isFinite(after)) return false;
    if (!((direction < 0 ? before - after : after - before) > 0.5)) return false;
    const expected = expectedBoxHeight(afterRect?.width, ratioW, ratioH);
    if (!Number.isFinite(expected)) return true;
    return Math.abs(after - expected) <= PROBE_HEIGHT_TOLERANCE_PX;
}

function readPositiveDim(raw) {
    if (raw === null || raw === undefined || raw === '') return NaN;
    const n = Number(raw);
    return Number.isFinite(n) && n > 0 ? n : NaN;
}

function readIntrinsicSize(canvas) {
    const attrW = typeof canvas.getAttribute === 'function' ? canvas.getAttribute('width') : null;
    const attrH = typeof canvas.getAttribute === 'function' ? canvas.getAttribute('height') : null;
    const w = readPositiveDim(attrW);
    const h = readPositiveDim(attrH);
    return {
        w: Number.isFinite(w) ? w : (readPositiveDim(canvas.width) || 300),
        h: Number.isFinite(h) ? h : (readPositiveDim(canvas.height) || 150),
    };
}

// Initial-mount-only attribute probe. Never call post-mount: mutating `width`/`height` attributes
// clears the HTML5 2D canvas backing store even when restored to the original dimensions.
function probeTracksIntrinsic(canvas, cs, rect) {
    const before = rect.height;
    const beforeW = Number.isFinite(rect?.width) && rect.width > 0 ? rect.width : 0;
    const { chromeX, ownMinBox, expectedIntrinsicBoxHeight } = makeBoxHeightModel(canvas, cs);
    const contentW = Math.max(0, beforeW - chromeX);
    const probeW = Math.max(1, Math.round(contentW > 0 ? contentW : (beforeW || 100)));
    const shrinkW = Math.max(100, Math.ceil(probeW));
    const origW = canvas.getAttribute('width');
    const origH = canvas.getAttribute('height');
    let tracksIntrinsic = false;
    try {
        canvas.setAttribute('width', String(shrinkW));
        canvas.setAttribute('height', '1');
        const shrinkRect = canvas.getBoundingClientRect();
        if (probeMatchesExpected(before, shrinkRect, shrinkW, 1, -1, expectedIntrinsicBoxHeight)) {
            tracksIntrinsic = true;
        } else {
            const shrinkExpected = expectedIntrinsicBoxHeight(shrinkRect?.width, shrinkW, 1);
            const alreadyAtFloor = Number.isFinite(shrinkExpected) && before <= shrinkExpected + 1;
            if (alreadyAtFloor || ownMinBox >= before - 0.5) {
                // Only nudge upward when already at the shrink floor or clamped by own
                // min-height/border+padding; a modest proportional bump avoids inflating
                // flex/grid ancestors with `min-height: auto`.
                const growH = Math.ceil(before) + 16;
                canvas.setAttribute('width', String(probeW));
                canvas.setAttribute('height', String(growH));
                if (probeMatchesExpected(before, canvas.getBoundingClientRect(), probeW, growH, 1, expectedIntrinsicBoxHeight)) {
                    tracksIntrinsic = true;
                }
            }
        }
    } finally {
        if (origW === null) canvas.removeAttribute('width');
        else canvas.setAttribute('width', origW);
        if (origH === null) canvas.removeAttribute('height');
        else canvas.setAttribute('height', origH);
    }
    return tracksIntrinsic;
}

// Non-destructive post-mount probe using inline CSS `aspect-ratio` (never mutates `width`/`height`
// HTML attributes or clears the canvas backing store). Returns `true` when CSS `aspect-ratio` is
// unavailable or when the box tracks the probed ratio; returns `false` when an explicit stylesheet
// `height` coincidentally matched the current intrinsic height.
function probeTracksIntrinsicViaAspectRatio(canvas, rect, { borderBox, chromeX, ownMinBox, expectedCssAspectBoxHeight }) {
    const style = canvas.style;
    const cssApi = canvas.ownerDocument?.defaultView ? canvas.ownerDocument.defaultView.CSS : globalThis.CSS;
    if (typeof cssApi?.supports !== 'function' || typeof style?.setProperty !== 'function') {
        return true;
    }
    try {
        if (!cssApi.supports('aspect-ratio', '100 / 1')) return true;
    } catch {
        return true;
    }
    const before = rect.height;
    const beforeW = Number.isFinite(rect?.width) && rect.width > 0 ? rect.width : 0;
    const refW = borderBox ? beforeW : Math.max(0, beforeW - chromeX);
    const probeW = Math.max(1, Math.round(refW > 0 ? refW : (beforeW || 100)));
    const shrinkW = Math.max(100, Math.ceil(probeW));
    const prevVal = String(style.getPropertyValue?.('aspect-ratio') ?? '');
    const prevPrio = String(style.getPropertyPriority?.('aspect-ratio') ?? '');
    try {
        style.setProperty('aspect-ratio', `${shrinkW} / 1`, 'important');
        const shrinkRect = canvas.getBoundingClientRect();
        if (probeMatchesExpected(before, shrinkRect, shrinkW, 1, -1, expectedCssAspectBoxHeight)) return true;
        const shrinkExpected = expectedCssAspectBoxHeight(shrinkRect?.width, shrinkW, 1);
        const alreadyAtFloor = Number.isFinite(shrinkExpected) && before <= shrinkExpected + 1;
        if (alreadyAtFloor || ownMinBox >= before - 0.5) {
            const growH = Math.ceil(before) + 16;
            style.setProperty('aspect-ratio', `${probeW} / ${growH}`, 'important');
            return probeMatchesExpected(before, canvas.getBoundingClientRect(), probeW, growH, 1, expectedCssAspectBoxHeight);
        }
        return false;
    } catch {
        return true;
    } finally {
        try {
            if (prevVal) style.setProperty('aspect-ratio', prevVal, prevPrio);
            else style.removeProperty?.('aspect-ratio');
        } catch {}
    }
}

function classifyZeroHeight(canvas, typed, cs) {
    let watchCollapsedZero = false;
    if (!typed?.height) {
        const cssHeight = String(cs?.height ?? '').trim().toLowerCase();
        if (cssHeight && !AUTO_HEIGHT.has(cssHeight)) {
            // Without Typed OM, a rendered collapsed canvas (e.g. inside a 0-width container)
            // reports used height `0px` instead of `auto`. Watch for expansion rather than
            // treating `0px` as an explicit authored height, while honoring `height: 0px` under
            // `display: none`.
            if (parseNonNegPx(cssHeight) === 0 && !isDisplayNone(canvas, cs)) {
                watchCollapsedZero = true;
            } else {
                return 'clear';
            }
        }
    }
    if (isStretchedByParent(canvas, cs)) return 'clear';
    return watchCollapsedZero ? 'pending' : 'apply';
}

function needsInlineFallbackHeight(canvas) {
    const check = inspectCssSizing(canvas);
    if (check.owned) return { needs: false, hidden: false, watchOnly: false };
    const { typed, cs } = check;
    const rect = typeof canvas.getBoundingClientRect === 'function' ? canvas.getBoundingClientRect() : null;
    const before = Number.isFinite(rect?.height) ? rect.height : 0;
    if (before > 0) {
        return { needs: probeTracksIntrinsic(canvas, cs, rect), hidden: false, watchOnly: false };
    }
    const verdict = classifyZeroHeight(canvas, typed, cs);
    return { needs: verdict === 'apply', hidden: true, watchOnly: verdict === 'pending' };
}

// Strictly non-destructive post-mount evaluation (zero `width`/`height` attribute mutations).
function evaluateInlineRecovery(canvas) {
    const check = inspectCssSizing(canvas);
    if (check.owned) return 'clear';
    const { typed, cs } = check;
    if (isStretchedByParent(canvas, cs)) return 'clear';
    const rect = typeof canvas.getBoundingClientRect === 'function' ? canvas.getBoundingClientRect() : null;
    const before = Number.isFinite(rect?.height) ? rect.height : 0;
    if (before <= 0.5) {
        const verdict = classifyZeroHeight(canvas, typed, cs);
        return verdict === 'apply' ? 'keep' : verdict;
    }
    // When `computedStyleMap()` already reported `height` (which passed `inspectCssSizing` as
    // `auto` or another keyword in `AUTO_HEIGHT`), CSS did not declare an explicit `height`.
    if (typed?.height) return 'apply';
    // Without Typed OM (e.g. Firefox + strict CSP inline fallback), compare `before` against the
    // expected box height for the canvas's current read-only backing dimensions; if it coincides,
    // probe via inline CSS `aspect-ratio` when supported without touching `width`/`height` attrs.
    const model = makeBoxHeightModel(canvas, cs);
    const beforeW = Number.isFinite(rect?.width) && rect.width > 0 ? rect.width : 0;
    const { w: curW, h: curH } = readIntrinsicSize(canvas);
    const expected = model.expectedIntrinsicBoxHeight(beforeW, curW, curH);
    if (Number.isFinite(expected) && Math.abs(before - expected) > PROBE_HEIGHT_TOLERANCE_PX) {
        return 'clear';
    }
    return probeTracksIntrinsicViaAspectRatio(canvas, rect, model) ? 'apply' : 'clear';
}

// Installs a shared zero-specificity fallback rule as early in cascade order as possible:
// 1. `<style data-rune-fallback-sheet>` as first child of `head`/`documentElement`/`ShadowRoot`,
//    so `@layer rune-fallback` precedes all author `<link>`, `<style>`, and `adoptedStyleSheets`.
// 2. If `<style>` is blocked (e.g. strict CSP leaves `.sheet == null`), prepends a constructed
//    `CSSStyleSheet` to `adoptedStyleSheets` using `ownerDocument.defaultView.CSSStyleSheet`.
function ensureFallbackStylesheet(canvas) {
    const info = findStyleRoot(canvas);
    if (!info) return false;
    const { root, isShadow, doc } = info;
    if (doc && typeof doc.createElement === 'function') {
        const target = isShadow ? root : (root.head ?? root.documentElement ?? null);
        const hasPrepend = typeof target?.prepend === 'function';
        const hasInsertBefore = typeof target?.insertBefore === 'function';
        const hasAppend = typeof target?.append === 'function';
        if (target && (hasPrepend || hasInsertBefore || hasAppend)) {
            try {
                const existing = typeof target.querySelector === 'function'
                    ? target.querySelector(`style[${FALLBACK_HEIGHT_STYLE_ATTR}]`)
                    : null;
                if (existing && existing.sheet != null) return true;
                const styleEl = doc.createElement('style');
                styleEl.setAttribute(FALLBACK_HEIGHT_STYLE_ATTR, '');
                styleEl.textContent = FALLBACK_HEIGHT_LAYERED_RULE;
                if (hasPrepend) target.prepend(styleEl);
                else if (hasInsertBefore) target.insertBefore(styleEl, target.firstChild ?? null);
                else target.append(styleEl);
                if (styleEl.sheet != null) {
                    try {
                        if (styleEl.sheet.cssRules && typeof styleEl.sheet.cssRules.length === 'number'
                            && styleEl.sheet.cssRules.length === 0) {
                            styleEl.textContent = FALLBACK_HEIGHT_UNLAYERED_RULE;
                        }
                    } catch {}
                    return true;
                }
                styleEl.remove?.();
            } catch {}
        }
    }
    const Sheet = doc?.defaultView ? doc.defaultView.CSSStyleSheet : globalThis.CSSStyleSheet;
    if (typeof Sheet === 'function' && root.adoptedStyleSheets != null) {
        try {
            let sheet = (fallbackSheetsByDoc && doc ? fallbackSheetsByDoc.get(doc) : null) ?? null;
            if (!sheet) {
                const created = new Sheet();
                if (typeof created.replaceSync === 'function') {
                    created.replaceSync(FALLBACK_HEIGHT_LAYERED_RULE);
                    try {
                        if (created.cssRules && typeof created.cssRules.length === 'number'
                            && created.cssRules.length === 0) {
                            created.replaceSync(FALLBACK_HEIGHT_UNLAYERED_RULE);
                        }
                    } catch {}
                    sheet = created;
                    if (fallbackSheetsByDoc && doc) fallbackSheetsByDoc.set(doc, sheet);
                }
            }
            if (sheet) {
                const current = root.adoptedStyleSheets;
                if (typeof current.includes === 'function' && current.includes(sheet)) return true;
                root.adoptedStyleSheets = [sheet, ...current];
                if (typeof root.adoptedStyleSheets?.includes === 'function'
                    && root.adoptedStyleSheets.includes(sheet)) {
                    return true;
                }
            }
        } catch {}
    }
    return false;
}

function applyInlineFallback(canvas, px) {
    const style = canvas.style;
    if (ensureFallbackStylesheet(canvas) && typeof canvas.setAttribute === 'function') {
        style.setProperty(FALLBACK_HEIGHT_VAR, px);
        canvas.setAttribute(FALLBACK_HEIGHT_ATTR, '');
        return 'sheet';
    }
    style.setProperty('height', px);
    return 'inline';
}

function hasInlineFallback(canvas, px, mode) {
    if (mode === 'pending') return true;
    const style = canvas.style;
    if (mode === 'sheet') {
        return typeof canvas.getAttribute === 'function'
            && canvas.getAttribute(FALLBACK_HEIGHT_ATTR) !== null
            && String(style.getPropertyValue?.(FALLBACK_HEIGHT_VAR) ?? '').trim() === px;
    }
    return String(style.getPropertyValue?.('height') ?? style.height ?? '').trim() === px;
}

function clearInlineFallback(canvas, px, mode) {
    if (mode === 'pending') return;
    const style = canvas.style;
    if (mode === 'sheet') {
        if (String(style.getPropertyValue?.(FALLBACK_HEIGHT_VAR) ?? '').trim() === px) {
            style.removeProperty?.(FALLBACK_HEIGHT_VAR);
        }
        canvas.removeAttribute?.(FALLBACK_HEIGHT_ATTR);
    } else if (String(style.getPropertyValue?.('height') ?? style.height ?? '').trim() === px) {
        style.removeProperty?.('height');
    }
}

function isStylesheetLink(node) {
    if (!node || String(node.tagName ?? '').toUpperCase() !== 'LINK') return false;
    const rel = String(node.getAttribute?.('rel') ?? node.rel ?? '').trim().toLowerCase();
    return rel.split(/\s+/).includes('stylesheet');
}

function isAuthorStyleElement(node) {
    return Boolean(node && String(node.tagName ?? '').toUpperCase() === 'STYLE'
        && (typeof node.getAttribute !== 'function' || node.getAttribute(FALLBACK_HEIGHT_STYLE_ATTR) === null));
}

function readParentSnapshot(parent) {
    if (!parent) return null;
    const pcs = safeComputedStyle(parent);
    const rect = typeof parent.getBoundingClientRect === 'function' ? parent.getBoundingClientRect() : null;
    const h = Number.isFinite(rect?.height) ? Math.round(rect.height * 2) / 2 : NaN;
    const display = String(pcs?.display ?? '').trim().toLowerCase();
    const alignItems = String(pcs?.alignItems ?? '').trim().toLowerCase();
    return { h, sig: `${display}|${alignItems}` };
}

// Separate from `watchInlineFallbackRecovery` so no observer or event-listener closure can capture
// `canvas` or its parent strongly; every callback reads through `WeakRef` (when supported) and
// self-detaches once cleared or collected.
function createFallbackWatcher(ref, parentRef, initialParentSnap, entry, pendingLinks, wantReveal, wantResize, mutationTarget) {
    let disposed = false;
    let rechecking = false;
    let waitingReveal = wantReveal;
    let lastParent = initialParentSnap;
    let resizeObserver = null;
    let mutationObserver = null;
    const linkCleanups = new Set();
    const watchedLinks = typeof WeakSet === 'function' ? new WeakSet() : null;

    const cleanup = () => {
        if (disposed) return;
        disposed = true;
        activeInlineCleanups.delete(cleanup);
        if (resizeObserver) {
            try { resizeObserver.disconnect(); } catch {}
            resizeObserver = null;
        }
        if (mutationObserver) {
            try { mutationObserver.disconnect(); } catch {}
            mutationObserver = null;
        }
        for (const detach of Array.from(linkCleanups)) {
            try { detach(); } catch {}
        }
        linkCleanups.clear();
        const c = ref.deref();
        if (c && entry.cleared && inlineFallbackState?.get(c) === entry) {
            inlineFallbackState.delete(c);
        }
    };

    const maybeFinish = () => {
        if (linkCleanups.size === 0 && !resizeObserver && !mutationObserver) cleanup();
    };

    const recheck = () => {
        if (disposed || rechecking) return;
        const c = ref.deref();
        if (!c || c.isConnected === false || !hasInlineFallback(c, entry.px, entry.mode)) {
            entry.cleared = true;
            cleanup();
            return;
        }
        rechecking = true;
        try {
            const prevMode = entry.mode;
            clearInlineFallback(c, entry.px, prevMode);
            const decision = evaluateInlineRecovery(c);
            if (decision === 'clear') {
                entry.mode = 'pending';
                entry.cleared = true;
                cleanup();
            } else if (decision === 'apply' || (decision === 'keep' && prevMode !== 'pending')) {
                entry.mode = applyInlineFallback(c, entry.px);
            } else {
                entry.mode = 'pending';
            }
        } finally {
            rechecking = false;
        }
    };

    const trackPendingLink = (link) => {
        if (disposed || !link || link.sheet != null || typeof link.addEventListener !== 'function') return;
        if (watchedLinks) {
            if (watchedLinks.has(link)) return;
            watchedLinks.add(link);
        }
        let done = false;
        const detach = () => {
            if (done) return;
            done = true;
            linkCleanups.delete(detach);
            try { link.removeEventListener?.('load', onLoad); } catch {}
            try { link.removeEventListener?.('error', onError); } catch {}
        };
        const onLoad = () => {
            detach();
            recheck();
            maybeFinish();
        };
        const onError = () => {
            detach();
            if (!ref.deref()) {
                entry.cleared = true;
                cleanup();
                return;
            }
            maybeFinish();
        };
        linkCleanups.add(detach);
        try {
            link.addEventListener('load', onLoad, { once: true });
            link.addEventListener('error', onError, { once: true });
        } catch {
            detach();
        }
    };

    for (const link of pendingLinks) trackPendingLink(link);

    if (wantResize && typeof globalThis.ResizeObserver === 'function') {
        try {
            resizeObserver = new globalThis.ResizeObserver(() => {
                if (disposed || rechecking) return;
                const c = ref.deref();
                if (!c || c.isConnected === false || !hasInlineFallback(c, entry.px, entry.mode)) {
                    entry.cleared = true;
                    cleanup();
                    return;
                }
                let shouldRecheck = false;
                if (waitingReveal) {
                    const rect = typeof c.getBoundingClientRect === 'function' ? c.getBoundingClientRect() : null;
                    const h = Number.isFinite(rect?.height) ? rect.height : 0;
                    if (h > 0.5) {
                        waitingReveal = false;
                        shouldRecheck = true;
                        try { resizeObserver?.unobserve?.(c); } catch {}
                        if (!parentRef) {
                            const obs = resizeObserver;
                            resizeObserver = null;
                            try { obs?.disconnect(); } catch {}
                        }
                    }
                }
                if (!waitingReveal && parentRef) {
                    const p = parentRef.deref();
                    if (p) {
                        const next = readParentSnapshot(p);
                        const hChanged = Number.isFinite(next.h) && Number.isFinite(lastParent?.h)
                            ? Math.abs(next.h - lastParent.h) > 0.5
                            : Number.isFinite(next.h) !== Number.isFinite(lastParent?.h);
                        if (!lastParent || hChanged || next.sig !== lastParent.sig) {
                            lastParent = next;
                            shouldRecheck = true;
                        }
                    }
                }
                if (shouldRecheck) {
                    recheck();
                    maybeFinish();
                }
            });
        } catch {
            resizeObserver = null;
        }
    }

    if (mutationTarget && typeof globalThis.MutationObserver === 'function') {
        try {
            mutationObserver = new globalThis.MutationObserver((records) => {
                if (disposed || rechecking) return;
                const c = ref.deref();
                if (!c || c.isConnected === false || !hasInlineFallback(c, entry.px, entry.mode)) {
                    entry.cleared = true;
                    cleanup();
                    return;
                }
                let shouldRecheck = false;
                for (const record of records ?? []) {
                    for (const node of record?.addedNodes ?? []) {
                        if (isAuthorStyleElement(node)) {
                            shouldRecheck = true;
                        } else if (isStylesheetLink(node)) {
                            if (node.sheet != null) shouldRecheck = true;
                            else trackPendingLink(node);
                        }
                    }
                }
                if (shouldRecheck) recheck();
            });
            mutationObserver.observe(mutationTarget, { childList: true });
        } catch {
            mutationObserver = null;
        }
    }

    return {
        cleanup,
        resizeObserver,
        hasActive: () => Boolean(resizeObserver || mutationObserver || linkCleanups.size > 0),
    };
}

function watchInlineFallbackRecovery(canvas, entry, wasHidden) {
    if (canvas.isConnected === false) return false;
    const info = findStyleRoot(canvas);
    const detached = !info && typeof canvas.getRootNode === 'function';
    const doc = info?.doc ?? canvas.ownerDocument ?? globalThis.document ?? null;
    const queryRoot = info?.root ?? (detached ? null : doc);
    const pendingLinks = [];
    if (typeof queryRoot?.querySelectorAll === 'function') {
        try {
            for (const link of queryRoot.querySelectorAll('link[rel~="stylesheet"]')) {
                if (link && link.sheet == null && typeof link.addEventListener === 'function') {
                    pendingLinks.push(link);
                }
            }
        } catch {}
    }
    const parent = layoutParentOf(canvas);
    const wantReveal = wasHidden && typeof canvas.getBoundingClientRect === 'function';
    const wantResize = typeof globalThis.ResizeObserver === 'function' && (wantReveal || Boolean(parent));
    const mutationTarget = info
        ? (info.isShadow ? info.root : (info.root.head ?? info.root.documentElement ?? null))
        : (detached ? null : (doc?.head ?? null));
    const wantMutation = typeof globalThis.MutationObserver === 'function' && Boolean(mutationTarget);
    if (pendingLinks.length === 0 && !wantResize && !wantMutation) return false;

    const WR = typeof globalThis.WeakRef === 'function' ? globalThis.WeakRef : null;
    const ref = WR ? new WR(canvas) : { deref: () => canvas };
    const parentRef = parent ? (WR ? new WR(parent) : { deref: () => parent }) : null;
    const initialParentSnap = parent ? readParentSnapshot(parent) : null;
    const watcher = createFallbackWatcher(
        ref,
        parentRef,
        initialParentSnap,
        entry,
        pendingLinks,
        wantReveal,
        wantResize,
        wantMutation ? mutationTarget : null,
    );
    if (watcher.resizeObserver) {
        try {
            if (wantReveal) watcher.resizeObserver.observe(canvas);
            if (parent) watcher.resizeObserver.observe(parent);
        } catch {
            watcher.cleanup();
            return false;
        }
    }
    if (!watcher.hasActive()) return false;
    entry.cleanup = watcher.cleanup;
    activeInlineCleanups.add(watcher.cleanup);
    return true;
}

// Detaches any active inline-canvas fallback height watchers and removes Rune's fallback style or
// attribute (leaving any author-overwritten inline height untouched). Safe to call repeatedly.
export function clearInlineCanvasStyle(canvas) {
    if (!canvas) return;
    const entry = inlineFallbackState?.get(canvas) ?? null;
    if (!entry) return;
    inlineFallbackState.delete(canvas);
    entry.cleared = true;
    try { entry.cleanup(); } catch {}
    clearInlineFallback(canvas, entry.px, entry.mode);
}

// Styles an inline `App::canvas_id` canvas to fill its parent's width while preserving any height
// the page gave it (inline style, stylesheet rule, `aspect-ratio`, or flex/grid stretch). When
// `fitHeight` is false and the page left CSS height unset (which would keep `<canvas>`'s default
// 2:1 intrinsic box), falls back to `specHeight` from `AppSpec::size` via a shared
// `@layer rune-fallback { :where([data-rune-fallback-height]) }` rule (inserted first in `<style>`
// when permitted, prepended to `adoptedStyleSheets` when `<style>` is blocked by CSP, or inline
// `height` when detached or both fail).
export function styleInlineCanvas(canvas, specHeight, fitHeight) {
    clearInlineCanvasStyle(canvas);
    const style = canvas.style;
    const props = [
        ['display', 'block'],
        ['width', '100%'],
        ['touch-action', fitHeight ? 'pan-y pinch-zoom' : 'none'],
        ['outline', 'none'],
        ['user-select', 'none'],
        ['-webkit-user-select', 'none'],
        ['-webkit-touch-callout', 'none'],
        ['-webkit-tap-highlight-color', 'transparent'],
    ];
    for (const [name, value] of props) style.setProperty(name, value);
    if (fitHeight || !Number.isFinite(specHeight) || specHeight <= 0) return;
    const probe = needsInlineFallbackHeight(canvas);
    if (!probe.needs && !probe.watchOnly) return;
    const px = `${specHeight}px`;
    const mode = probe.needs ? applyInlineFallback(canvas, px) : 'pending';
    const entry = { px, mode, cleanup: () => {}, cleared: false };
    inlineFallbackState?.set(canvas, entry);
    const watching = watchInlineFallbackRecovery(canvas, entry, probe.hidden);
    if (mode === 'pending' && !watching) {
        inlineFallbackState?.delete(canvas);
    }
}
const ownedFontFaces = typeof WeakSet === 'function' ? new WeakSet() : null;
const ownedFontFaceKeys = typeof WeakMap === 'function' ? new WeakMap() : null;
const FONT_LOAD_HOOKS = Symbol.for('rune.fontLoadHooks');

function fontFaceKey(family, bytes, weight, style) {
    const len = bytes?.byteLength ?? bytes?.length ?? 0;
    let h1 = 2166136261 ^ len;
    let h2 = 374761393 ^ len;
    if (bytes && len > 0) {
        const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes.buffer ?? bytes, bytes.byteOffset ?? 0, len);
        for (let i = 0; i < len; i++) {
            const b = view[i];
            h1 = Math.imul(h1 ^ b, 16777619);
            h2 = Math.imul(h2 ^ b, 668265263);
        }
    }
    return `${family}\0${weight ?? ''}\0${style ?? ''}\0${len}\0${h1 >>> 0}:${h2 >>> 0}`;
}

// One face of an app font as the page's own, so the semantic mirror's text sets in it.
export function addFontFace(family, bytes, weight, style, notify = false) {
    const fonts = globalThis.document?.fonts;
    if (typeof FontFace !== 'function' || !fonts) return;
    const key = ownedFontFaceKeys ? fontFaceKey(family, bytes, weight, style) : null;
    let byKey = key ? ownedFontFaceKeys.get(fonts) : null;
    const existing = byKey?.get(key);
    if (existing && (typeof fonts.has !== 'function' || fonts.has(existing))) return;
    const face = new FontFace(family, bytes.slice(), { weight, style });
    if (!notify) ownedFontFaces?.add(face);
    if (key) {
        if (!byKey) { byKey = new Map(); ownedFontFaceKeys.set(fonts, byKey); }
        byKey.set(key, face);
    }
    fonts.add(face);
    face.load().then(() => {
        const hooks = globalThis[FONT_LOAD_HOOKS];
        if (!hooks) return;
        for (const fn of hooks) {
            try { fn(); } catch {}
        }
    }, () => {
        if (byKey?.get(key) === face) byKey.delete(key);
        if (typeof fonts.delete === 'function') fonts.delete(face);
    });
}


// Registers a CSS `FontFace` backed by `url(...)` in `document.fonts` without fetching or decoding
// font bytes in Wasm (`App::css_font_url` and `web-platform-text`). Intentionally omitted from
// `ownedFontFaces` so `watchDocumentFonts` notifies Rune once the browser finishes loading it.
export function addFontFaceUrl(family, url, weight, style) {
    const fonts = globalThis.document?.fonts;
    if (typeof FontFace !== 'function' || !fonts || !family || !url) return;
    const key = ownedFontFaceKeys ? `url\0${family}\0${weight ?? ''}\0${style ?? ''}\0${url}` : null;
    let byKey = key ? ownedFontFaceKeys.get(fonts) : null;
    const existing = byKey?.get(key);
    if (existing && (typeof fonts.has !== 'function' || fonts.has(existing))) return;
    const escaped = String(url).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
    const descriptors = {};
    if (weight) descriptors.weight = weight;
    if (style) descriptors.style = style;
    const face = new FontFace(family, `url("${escaped}")`, descriptors);
    if (key) {
        if (!byKey) { byKey = new Map(); ownedFontFaceKeys.set(fonts, byKey); }
        byKey.set(key, face);
    }
    fonts.add(face);
    face.load().then(() => {
        const hooks = globalThis[FONT_LOAD_HOOKS];
        if (!hooks) return;
        for (const fn of hooks) {
            try { fn(); } catch {}
        }
    }, () => {
        if (byKey?.get(key) === face) byKey.delete(key);
        if (typeof fonts.delete === 'function') fonts.delete(face);
    });
}
// Watches `document.fonts` for external host-page CSS `@font-face` completions (skipping faces
// added by Rune's own `addFontFace`) so browser/system fallback text updates when page web fonts
// finish loading. Returns a dispose function.
export function watchDocumentFonts(onChange) {
    const fonts = globalThis.document?.fonts;
    if (!fonts || typeof onChange !== 'function') return () => {};
    let disposed = false;
    const onDone = (event) => {
        if (disposed) return;
        const faces = event?.fontfaces;
        if (Array.isArray(faces) && faces.length > 0 && ownedFontFaces && faces.every((f) => ownedFontFaces.has(f))) {
            return;
        }
        onChange();
    };
    if (typeof fonts.addEventListener === 'function') {
        fonts.addEventListener('loadingdone', onDone);
    }
    if (fonts.status === 'loading' && fonts.ready && typeof fonts.ready.then === 'function') {
        fonts.ready.then(() => {
            if (!disposed) onChange();
        }).catch(() => {});
    }
    return () => {
        disposed = true;
        if (typeof fonts.removeEventListener === 'function') {
            fonts.removeEventListener('loadingdone', onDone);
        }
    };
}

function createHiddenPrintFrame() {
    if (typeof document === 'undefined' || !document.body) return null;
    const iframe = document.createElement('iframe');
    iframe.setAttribute('aria-hidden', 'true');
    iframe.setAttribute('data-rune-print', '1');
    iframe.style.cssText = 'position:fixed;right:0;bottom:0;width:0;height:0;border:0;visibility:hidden;pointer-events:none;';
    document.body.append(iframe);
    return iframe;
}

function triggerFramePrint(iframe, onCleanup) {
    let cleaned = false;
    const cleanup = () => {
        if (cleaned) return;
        cleaned = true;
        try { onCleanup?.(); } catch {}
        try { iframe.remove(); } catch {}
    };
    const trigger = () => {
        const win = iframe.contentWindow;
        if (!win || typeof win.print !== 'function') {
            cleanup();
            return;
        }
        try {
            if (typeof win.addEventListener === 'function') {
                win.addEventListener('afterprint', cleanup, { once: true });
            }
            win.focus?.();
            win.print();
        } catch {
            cleanup();
            return;
        }
        // Fallback cleanup if the browser omits afterprint on hidden iframes.
        if (typeof setTimeout === 'function') setTimeout(cleanup, 60_000);
    };
    return { trigger, cleanup };
}

export function printPdf(bytes, title) {
    const iframe = createHiddenPrintFrame();
    if (!iframe) return false;
    const blob = new Blob([bytes.slice()], { type: 'application/pdf' });
    const url = URL.createObjectURL(blob);
    const { trigger, cleanup } = triggerFramePrint(iframe, () => URL.revokeObjectURL(url));
    if (title) iframe.setAttribute('title', title);
    const onLoad = () => trigger();
    if (typeof iframe.addEventListener === 'function') {
        iframe.addEventListener('load', onLoad, { once: true });
        iframe.addEventListener('error', cleanup, { once: true });
    } else {
        iframe.onload = onLoad;
    }
    iframe.src = url;
    return true;
}

export function printHtml(html) {
    const iframe = createHiddenPrintFrame();
    if (!iframe) return false;
    const { trigger, cleanup } = triggerFramePrint(iframe);
    const onLoad = () => trigger();
    if (typeof iframe.addEventListener === 'function') {
        iframe.addEventListener('load', onLoad, { once: true });
        iframe.addEventListener('error', cleanup, { once: true });
    } else {
        iframe.onload = onLoad;
    }
    iframe.srcdoc = html;
    return true;
}

export function printRgbaPages(dims, buffers, css, title) {
    if (typeof document === 'undefined' || !document.body) return false;
    const pageCount = Math.min(Math.floor(dims.length / 2), buffers.length);
    if (pageCount <= 0) return false;
    const urls = [];
    for (let i = 0; i < pageCount; i++) {
        const w = dims[i * 2];
        const h = dims[i * 2 + 1];
        const rgba = buffers[i];
        const canvas = document.createElement('canvas');
        canvas.width = w;
        canvas.height = h;
        const ctx = typeof canvas.getContext === 'function' ? canvas.getContext('2d') : null;
        if (!ctx || typeof ctx.putImageData !== 'function') return false;
        const clamped = new Uint8ClampedArray(rgba.buffer, rgba.byteOffset, rgba.byteLength);
        const imageData = typeof ImageData === 'function'
            ? new ImageData(clamped, w, h)
            : { data: clamped, width: w, height: h };
        ctx.putImageData(imageData, 0, 0);
        urls.push(canvas.toDataURL('image/png'));
    }
    const pagesHtml = urls
        .map((src) => `<div class="rune-print-page"><img src="${src}" alt=""></div>`)
        .join('');
    const rawLang = String(document.documentElement?.getAttribute?.('lang') ?? document.documentElement?.lang ?? '').trim();
    const lang = /^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$/.test(rawLang) ? rawLang : 'en';
    const html = `<!doctype html><html lang="${lang}"><head><meta charset="utf-8"><title>${title}</title><style data-rune-print>${css}</style></head><body>${pagesHtml}</body></html>`;
    return printHtml(html);
}

const pageLifecyclesByWindow = typeof WeakMap === 'function' ? new WeakMap() : null;

function getWindowLifecycleState(win) {
    if (!win || typeof win.addEventListener !== 'function') return null;
    let state = pageLifecyclesByWindow?.get(win) ?? null;
    if (state) return state;
    state = {
        win,
        entries: new Set(),
        beforeUnloadListener: null,
        pageHideListener: null,
        unloadListener: null,
        pageShowListener: null,
    };
    pageLifecyclesByWindow?.set(win, state);
    return state;
}

function syncWindowBeforeUnload(state) {
    if (!state) return;
    const { win } = state;
    let anyDirty = false;
    for (const entry of state.entries) {
        if (!entry.disposed && entry.confirmLeave) {
            anyDirty = true;
            break;
        }
    }
    if (anyDirty && !state.beforeUnloadListener) {
        state.beforeUnloadListener = (event) => {
            if (!event) return;
            if (typeof event.preventDefault === 'function') event.preventDefault();
            try { event.returnValue = ''; } catch {}
        };
        try {
            win.addEventListener('beforeunload', state.beforeUnloadListener);
        } catch {
            state.beforeUnloadListener = null;
        }
    } else if (!anyDirty && state.beforeUnloadListener) {
        try {
            win.removeEventListener('beforeunload', state.beforeUnloadListener);
        } catch {}
        state.beforeUnloadListener = null;
    }
}

function attachWindowLifecycleListeners(state) {
    const { win } = state;
    if (!state.pageHideListener) {
        state.pageHideListener = () => {
            for (const entry of [...state.entries]) {
                if (entry.disposed || entry.flushed) continue;
                entry.flushed = true;
                try { entry.onPageHide?.(); } catch {}
            }
        };
        try {
            win.addEventListener('pagehide', state.pageHideListener);
        } catch {
            state.pageHideListener = null;
        }
    }
    // Only attach `unload` as a fallback when `pagehide` is not advertised on `window`:
    // attaching `unload` in modern browsers disqualifies the page from bfcache.
    if (!state.unloadListener && !('onpagehide' in win)) {
        state.unloadListener = () => {
            for (const entry of [...state.entries]) {
                if (entry.disposed || entry.flushed) continue;
                entry.flushed = true;
                try { entry.onPageHide?.(); } catch {}
            }
        };
        try {
            win.addEventListener('unload', state.unloadListener);
        } catch {
            state.unloadListener = null;
        }
    }
    if (!state.pageShowListener) {
        state.pageShowListener = (event) => {
            const persisted = Boolean(event?.persisted);
            for (const entry of [...state.entries]) {
                if (entry.disposed) continue;
                if (persisted) entry.flushed = false;
                try { entry.onPageShow?.(persisted); } catch {}
            }
        };
        try {
            win.addEventListener('pageshow', state.pageShowListener);
        } catch {
            state.pageShowListener = null;
        }
    }
}

function detachWindowLifecycleListenersIfEmpty(state) {
    if (!state || state.entries.size > 0) return;
    const { win } = state;
    if (typeof win.removeEventListener === 'function') {
        if (state.beforeUnloadListener) {
            try { win.removeEventListener('beforeunload', state.beforeUnloadListener); } catch {}
        }
        if (state.pageHideListener) {
            try { win.removeEventListener('pagehide', state.pageHideListener); } catch {}
        }
        if (state.unloadListener) {
            try { win.removeEventListener('unload', state.unloadListener); } catch {}
        }
        if (state.pageShowListener) {
            try { win.removeEventListener('pageshow', state.pageShowListener); } catch {}
        }
    }
    state.beforeUnloadListener = null;
    state.pageHideListener = null;
    state.unloadListener = null;
    state.pageShowListener = null;
    pageLifecyclesByWindow?.delete(win);
}

// Registers `pagehide` flush, bfcache `pageshow` re-arming, and an opt-in `beforeunload`
// dirty-state guard for one Rune web app or island. `beforeunload` is only attached while at
// least one live handle has `confirmLeave === true`, preserving browser bfcache eligibility for
// clean tabs.
export function installPageLifecycle(onPageHide, onPageShow) {
    const win = globalThis.window;
    const state = getWindowLifecycleState(win);
    if (!state) {
        return { state: null, onPageHide: null, onPageShow: null, confirmLeave: false, flushed: false, disposed: true };
    }
    const entry = {
        state,
        onPageHide: typeof onPageHide === 'function' ? onPageHide : null,
        onPageShow: typeof onPageShow === 'function' ? onPageShow : null,
        confirmLeave: false,
        flushed: false,
        disposed: false,
    };
    state.entries.add(entry);
    attachWindowLifecycleListeners(state);
    return entry;
}

export function setConfirmLeave(handle, enabled) {
    if (!handle || handle.disposed || !handle.state) return;
    const next = Boolean(enabled);
    if (handle.confirmLeave === next) return;
    handle.confirmLeave = next;
    syncWindowBeforeUnload(handle.state);
}

export function disposePageLifecycle(handle) {
    if (!handle || handle.disposed) return;
    handle.disposed = true;
    handle.confirmLeave = false;
    handle.onPageHide = null;
    handle.onPageShow = null;
    const state = handle.state;
    handle.state = null;
    if (!state) return;
    state.entries.delete(handle);
    syncWindowBeforeUnload(state);
    detachWindowLifecycleListenersIfEmpty(state);
}

// Bounded `localStorage` helpers for runtime `[data-rune-static]` first-frame snapshots.
export function writeStaticSnapshot(key, value) {
    const storage = globalThis.localStorage;
    if (!storage) throw new Error('localStorage unavailable');
    storage.setItem(key, value);
}

export function readStaticSnapshot(key) {
    try {
        const storage = globalThis.localStorage;
        if (!storage) return undefined;
        const value = storage.getItem(key);
        return value === null ? undefined : value;
    } catch {
        return undefined;
    }
}

export function clearStaticSnapshot(key) {
    try {
        globalThis.localStorage?.removeItem(key);
    } catch {}
}

export function keyboardLockSupported() {
    const kb = globalThis.navigator?.keyboard;
    return !!(kb && typeof kb.lock === 'function');
}

export function lockKeyboard() {
    const kb = globalThis.navigator?.keyboard;
    if (!kb || typeof kb.lock !== 'function') return Promise.reject(new Error('unsupported'));
    return Promise.resolve(kb.lock());
}

export function unlockKeyboard() {
    try {
        globalThis.navigator?.keyboard?.unlock?.();
    } catch {}
}
