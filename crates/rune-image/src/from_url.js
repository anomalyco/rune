export const DEFAULT_MAX_FETCH_BYTES = 256 * 1024 * 1024;
export const DEFAULT_FETCH_TIMEOUT_MS = 30_000;
export const DEFAULT_SVG_DECODE_TIMEOUT_MS = 15_000;

const inFlightFetches = new Map();

function sizeLimitError(cap) {
    const err = new Error(`response exceeds maximum size of ${cap} bytes`);
    err.runeLimit = true;
    return err;
}

function timeoutError(timeoutMs) {
    const err = new Error(`fetch timed out after ${timeoutMs}ms`);
    err.name = 'TimeoutError';
    return err;
}

function abortError(reason) {
    if (reason instanceof Error) return reason;
    const err = new Error(typeof reason === 'string' && reason ? reason : 'fetch aborted');
    err.name = 'AbortError';
    return err;
}

function parseContentLength(headers) {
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

async function cancelBody(body) {
    if (body && typeof body.cancel === 'function') {
        try { await body.cancel(); } catch {}
    }
}

// Aborts an in-flight `fetchBytes` request registered under `cancelId`, if still active.
export function cancelFetch(cancelId) {
    if (!cancelId) return;
    const abort = inFlightFetches.get(cancelId);
    if (abort) {
        inFlightFetches.delete(cancelId);
        abort();
    }
}

// Fetch `url` (relative to the page) as `[isSvg, mimeType, bytes]` so Rust can validate
// declared image dimensions before the browser decodes its raster. Enforces `maxBytes` via both
// `Content-Length` preflight and streaming `ReadableStream` chunk accounting, aborts after
// `timeoutMs` ms, and supports cancellation via `cancelFetch(cancelId)` or an external `AbortSignal`.
export async function fetchBytes(
    url,
    maxBytes = DEFAULT_MAX_FETCH_BYTES,
    timeoutMs = DEFAULT_FETCH_TIMEOUT_MS,
    cancelId = 0,
    signal = undefined,
    rejectRedirects = false,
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
        throw abortError(externalSignal.reason);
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
    abortPromise.catch(() => {});

    const triggerAbort = (reason) => {
        if (aborted) return;
        aborted = true;
        const reader = activeReader;
        activeReader = null;
        if (reader) {
            try { reader.cancel(reason).catch(() => {}); } catch {}
        }
        if (controller && !controller.signal.aborted) {
            controller.abort(reason);
        }
        abortReject(reason);
    };

    const raceAbort = (promise) => {
        if (aborted) {
            promise.catch(() => {});
            return abortPromise;
        }
        promise.catch(() => {});
        return Promise.race([promise, abortPromise]);
    };

    const cancelEntry = () => triggerAbort(abortError('fetch aborted'));
    if (cancelId) {
        inFlightFetches.set(cancelId, cancelEntry);
    }
    const onExternalAbort = externalSignal
        ? () => triggerAbort(abortError(externalSignal.reason))
        : null;
    if (externalSignal && onExternalAbort) {
        externalSignal.addEventListener('abort', onExternalAbort, { once: true });
    }
    const timer = setTimeout(() => {
        timedOut = true;
        triggerAbort(timeoutError(timeout));
    }, timeout);

    try {
        let init;
        if (controller || rejectRedirects) {
            init = {};
            if (controller) init.signal = controller.signal;
            if (rejectRedirects) init.redirect = 'error';
        }
        const fetchPromise = fetch(target, init);
        fetchPromise.then((res) => {
            if (aborted) cancelBody(res?.body);
        }, () => {});
        const response = await raceAbort(fetchPromise);
        if (rejectRedirects) {
            const expectedUrl = target.href.split('#')[0];
            const redirected = Boolean(response.redirected)
                || response.type === 'opaqueredirect'
                || (response.status >= 300 && response.status < 400)
                || (Boolean(response.url) && response.url !== expectedUrl);
            if (redirected) {
                await cancelBody(response.body);
                const err = new Error('HTTP redirects are disallowed');
                err.runeRedirect = true;
                throw err;
            }
        }
        if (!response.ok) {
            await cancelBody(response.body);
            throw new Error(`HTTP ${response.status}`);
        }
        const declared = parseContentLength(response.headers);
        if (declared !== null && declared > cap) {
            const err = sizeLimitError(cap);
            await cancelBody(response.body);
            if (controller && !controller.signal.aborted) controller.abort(err);
            throw err;
        }
        const type = (response.headers?.get?.('content-type') || '').split(';')[0].trim().toLowerCase();
        const path = response.url ? new URL(response.url).pathname : '';
        let bytes;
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
                        const err = sizeLimitError(cap);
                        if (controller && !controller.signal.aborted) controller.abort(err);
                        throw err;
                    }
                    chunks.push(chunk);
                    total += chunk.byteLength;
                }
            } finally {
                if (activeReader === reader) activeReader = null;
                if (!completed) {
                    try { await reader.cancel(); } catch {}
                }
                try { reader.releaseLock(); } catch {}
            }
            if (chunks.length === 0) {
                bytes = new Uint8Array(0);
            } else if (chunks.length === 1) {
                const only = chunks[0];
                bytes = only.byteOffset === 0 && only.byteLength === only.buffer.byteLength
                    ? only
                    : only.slice();
            } else {
                bytes = new Uint8Array(total);
                let offset = 0;
                for (const chunk of chunks) {
                    bytes.set(chunk, offset);
                    offset += chunk.byteLength;
                }
            }
        } else {
            const buf = await raceAbort(response.arrayBuffer());
            if (buf.byteLength > cap) {
                const err = sizeLimitError(cap);
                if (controller && !controller.signal.aborted) controller.abort(err);
                throw err;
            }
            bytes = new Uint8Array(buf);
        }
        return [type === 'image/svg+xml' || /\.svgz?$/i.test(path), type, bytes];
    } catch (err) {
        if (timedOut) throw timeoutError(timeout);
        throw err;
    } finally {
        clearTimeout(timer);
        if (externalSignal && onExternalAbort) {
            externalSignal.removeEventListener('abort', onExternalAbort);
        }
        if (cancelId && inFlightFetches.get(cancelId) === cancelEntry) {
            inFlightFetches.delete(cancelId);
        }
    }
}

// Like `fetchBytes`, refusing HTTP redirects (`redirect: 'error'` plus response URL guard) so a
// policy-validated URL cannot redirect to an unvalidated origin or private host.
export function fetchBytesStrict(
    url,
    maxBytes = DEFAULT_MAX_FETCH_BYTES,
    timeoutMs = DEFAULT_FETCH_TIMEOUT_MS,
    cancelId = 0,
    signal = undefined,
) {
    return fetchBytes(url, maxBytes, timeoutMs, cancelId, signal, true);
}

// Encoded image bytes decoded by the browser's own codecs, which run off the main thread:
// `[width, height, rgba]` with straight-alpha sRGB RGBA bytes, upright by EXIF. Images over
// `maxSide` a side are refused again after decode as a second guard. It resolves in a task of
// its own, so Rune's work on one image (its mips) never runs in the same long task as another's
// or a frame's.
export async function decodeImage(
    bytes,
    mime,
    maxSide,
    maxSourceSide = maxSide,
    maxRasterPx = 0,
    resizeWidth = 0,
    resizeHeight = 0,
) {
    if (mime === 'image/svg+xml') {
        if (resizeWidth > 0 && resizeHeight > 0) {
            return decodeSvg(bytes, resizeWidth, resizeHeight, maxSide);
        }
        return decodeSvgNatural(bytes, maxSide, maxRasterPx);
    }
    const blob = mime ? new Blob([bytes], { type: mime }) : new Blob([bytes]);
    const reply = await blobRgba(blob, maxSide, maxSourceSide, maxRasterPx, resizeWidth, resizeHeight);
    await nextTask();
    return reply;
}

function validateMaxSide(maxSide) {
    if (typeof maxSide !== 'number' || !Number.isFinite(maxSide)) {
        throw new Error('invalid SVG maxSide');
    }
    const maxSideInt = Math.trunc(maxSide);
    if (maxSideInt <= 0) {
        throw new Error('invalid SVG maxSide');
    }
    return maxSideInt;
}

async function loadSvgImage(copy, timeoutMs, render) {
    if (typeof globalThis.Image !== 'function') {
        throw new Error('SVG Image decoding is unavailable in this environment');
    }
    const timeout = timeoutMs == null ? DEFAULT_SVG_DECODE_TIMEOUT_MS : timeoutMs;
    if (typeof timeout !== 'number' || !Number.isFinite(timeout) || timeout <= 0) {
        throw new RangeError(`invalid timeoutMs: ${timeout}`);
    }
    const blob = new Blob([copy], { type: 'image/svg+xml;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    try {
        const img = new globalThis.Image();
        img.decoding = 'async';
        let timer = null;
        try {
            await new Promise((resolve, reject) => {
                let settled = false;
                const finish = (fn, arg) => {
                    if (settled) return;
                    settled = true;
                    if (timer !== null) {
                        clearTimeout(timer);
                        timer = null;
                    }
                    fn(arg);
                };
                timer = setTimeout(() => {
                    const err = new Error(`SVG decode timed out after ${timeout}ms`);
                    err.name = 'TimeoutError';
                    finish(reject, err);
                }, timeout);
                img.onload = () => finish(resolve);
                img.onerror = () => finish(reject, new Error('SVG failed to decode'));
                img.src = url;
            });
            if (!(img.naturalWidth > 0 && img.naturalHeight > 0)) {
                throw new Error('SVG has zero natural dimensions');
            }
            return render(img);
        } finally {
            if (timer !== null) clearTimeout(timer);
            img.onload = null;
            img.onerror = null;
            img.src = '';
        }
    } finally {
        URL.revokeObjectURL(url);
    }
}

function drawSvgToRgba(img, outW, outH) {
    const { context } = createCanvas2d(outW, outH);
    context.clearRect(0, 0, outW, outH);
    context.drawImage(img, 0, 0, outW, outH);
    const data = context.getImageData(0, 0, outW, outH).data;
    return [outW, outH, new Uint8Array(data.buffer, data.byteOffset, data.byteLength)];
}

// Rasterizes validated SVG bytes natively through an isolated browser `<img>` + offscreen 2D
// canvas at `(targetWidth, targetHeight)`, returning `[width, height, rgba]` (straight-alpha sRGB
// RGBA8). Loading through `<img>` enforces strict SVG-as-image isolation (zero script execution
// and zero external subresource fetches) while rasterizing vectors natively at the requested DPI.
export async function decodeSvg(
    bytes,
    targetWidth,
    targetHeight,
    maxSide,
    timeoutMs = DEFAULT_SVG_DECODE_TIMEOUT_MS,
) {
    // Copy synchronously out of wasm linear memory before any `await`, since wasm memory growth
    // or returning from the extern call invalidates the borrowed `Uint8Array` view.
    const copy = bytes instanceof Uint8Array ? bytes.slice() : new Uint8Array(bytes);
    const maxSideInt = validateMaxSide(maxSide);
    if (!Number.isFinite(targetWidth) || !Number.isFinite(targetHeight)) {
        throw new Error('invalid SVG target dimensions');
    }
    const outW = Math.trunc(targetWidth);
    const outH = Math.trunc(targetHeight);
    if (outW <= 0 || outH <= 0) {
        throw new Error('invalid SVG target dimensions');
    }
    if (outW > maxSideInt || outH > maxSideInt) {
        throw new Error(`${outW}×${outH} is over ${maxSideInt} pixels a side`);
    }
    const reply = await loadSvgImage(copy, timeoutMs, (img) => drawSvgToRgba(img, outW, outH));
    await nextTask();
    return reply;
}

async function decodeSvgNatural(
    bytes,
    maxSide,
    maxRasterPx = 0,
    timeoutMs = DEFAULT_SVG_DECODE_TIMEOUT_MS,
) {
    const copy = bytes instanceof Uint8Array ? bytes.slice() : new Uint8Array(bytes);
    const maxSideInt = validateMaxSide(maxSide);
    const rasterCap = Number.isFinite(maxRasterPx) && Math.trunc(maxRasterPx) > 0
        ? Math.min(Math.trunc(maxRasterPx), maxSideInt)
        : maxSideInt;
    const reply = await loadSvgImage(copy, timeoutMs, (img) => {
        const natW = Math.max(1, Math.round(img.naturalWidth));
        const natH = Math.max(1, Math.round(img.naturalHeight));
        const [outW, outH] = scaledDimensions(natW, natH, rasterCap);
        return drawSvgToRgba(img, outW, outH);
    });
    await nextTask();
    return reply;
}

// Opens a WebCodecs `ImageDecoder` session for an animated image when the browser supports it
// and the image has at least two frames: `[session, frameCount, repetitionCount]`, or `null`
// when `ImageDecoder` is unavailable, `mime` is unsupported, the image has a single frame, or
// metadata parsing fails so callers fall back to `decodeImage` (`createImageBitmap`, first frame).
export async function openAnimatedDecoder(bytes, mime) {
    // Copy synchronously out of wasm linear memory before any `await`, since wasm memory growth
    // or returning from the extern call invalidates the borrowed `Uint8Array` view.
    const copy = new Uint8Array(bytes);
    if (!mime || typeof globalThis.ImageDecoder !== 'function') return null;
    let supported = false;
    try {
        supported = await globalThis.ImageDecoder.isTypeSupported(mime);
    } catch {
        return null;
    }
    if (!supported) return null;
    let decoder;
    try {
        decoder = new globalThis.ImageDecoder({
            data: copy,
            type: mime,
            colorSpaceConversion: 'default',
            preferAnimation: true,
        });
        await decoder.tracks.ready;
        const track = decoder.tracks.selectedTrack;
        if (!track || !track.animated || !Number.isFinite(track.frameCount)
            || track.frameCount < 2 || track.frameCount > 0x7fffffff) {
            decoder.close();
            return null;
        }
        const frameCount = Math.trunc(track.frameCount);
        const repetitionCount = typeof track.repetitionCount === 'number' ? track.repetitionCount : Infinity;
        const session = { decoder, canvas: null, context: null, width: 0, height: 0 };
        return [session, frameCount, repetitionCount];
    } catch {
        if (decoder) {
            try { decoder.close(); } catch {}
        }
        return null;
    }
}

// Decodes one frame of an open `ImageDecoder` session into straight-alpha sRGB RGBA8:
// `[width, height, durationUs, rgba]`. Throws an Error tagged with `runeLimit = true` when
// decoded dimensions violate `maxSide` or are zero, and yields a task after each frame so
// multi-frame animations never stall the main thread.
export async function decodeAnimatedFrame(session, frameIndex, maxSide) {
    const result = await session.decoder.decode({ frameIndex });
    const frame = result?.image;
    if (!frame) throw new Error('missing decoded frame');
    let reply;
    try {
        const width = frame.displayWidth || frame.codedWidth || 0;
        const height = frame.displayHeight || frame.codedHeight || 0;
        if (width <= 0 || height <= 0) {
            const err = new Error(`${width}×${height} has zero dimension`);
            err.runeLimit = true;
            throw err;
        }
        if (width > maxSide || height > maxSide) {
            const err = new Error(`${width}×${height} is over ${maxSide} pixels a side`);
            err.runeLimit = true;
            throw err;
        }
        if (!session.canvas || session.width !== width || session.height !== height) {
            const { canvas, context } = createCanvas2d(width, height);
            session.canvas = canvas;
            session.context = context;
            session.width = width;
            session.height = height;
        }
        session.context.clearRect(0, 0, width, height);
        session.context.drawImage(frame, 0, 0, width, height);
        const durationUs = typeof frame.duration === 'number' && Number.isFinite(frame.duration) && frame.duration > 0
            ? frame.duration : 0;
        const data = session.context.getImageData(0, 0, width, height).data;
        const rgba = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        reply = [width, height, durationUs, rgba];
    } finally {
        frame.close();
    }
    await nextTask();
    return reply;
}

// Closes an `ImageDecoder` session and releases its scratch canvas immediately (called from
// Rust's Drop guard on completion, fallback, error, or cancellation).
export function closeAnimatedDecoder(session) {
    if (!session) return;
    if (session.decoder) {
        try { session.decoder.close(); } catch {}
        session.decoder = null;
    }
    session.context = null;
    session.canvas = null;
}

const STANDALONE_BITMAP_THRESHOLD = 512;
const MAX_BITMAP_ID = 0xffff_ffff;
const liveBitmaps = new Map();
let nextBitmapId = 1;
let gpuSourceScratchCanvas = null;

// Number of live `ImageBitmap` handles currently registered (exported for unit tests).
export function liveBitmapCount() {
    return liveBitmaps.size;
}

function registerBitmap(bitmap) {
    if (liveBitmaps.size >= MAX_BITMAP_ID) {
        throw new Error('live bitmap registry is full');
    }
    while (nextBitmapId === 0 || liveBitmaps.has(nextBitmapId)) {
        nextBitmapId = nextBitmapId >= MAX_BITMAP_ID ? 1 : nextBitmapId + 1;
    }
    const id = nextBitmapId;
    nextBitmapId = nextBitmapId >= MAX_BITMAP_ID ? 1 : nextBitmapId + 1;
    liveBitmaps.set(id, bitmap);
    return id;
}

function safeCloseBitmap(bitmap) {
    if (bitmap && typeof bitmap.close === 'function') {
        try { bitmap.close(); } catch {}
    }
}

// Closes and removes a registered `ImageBitmap` created by `decodeStillImage`.
export function closeBitmap(id) {
    if (!id) return;
    const bitmap = liveBitmaps.get(id);
    if (bitmap) {
        liveBitmaps.delete(id);
        safeCloseBitmap(bitmap);
    }
}

function validateBitmapSide(value, name) {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
        throw new Error(`invalid ${name}: ${value}`);
    }
    const n = Math.trunc(value);
    if (n <= 0) {
        throw new Error(`invalid ${name}: ${value}`);
    }
    return n;
}

// Decodes a still raster image off the main thread. When `allowBitmap` is true and either side is
// over 512 px, the decoded `ImageBitmap` stays in `liveBitmaps` and returns
// `[width, height, id, null]` (zero `OffscreenCanvas` / `getImageData` readback) so WebGPU uploads
// it directly via `copyExternalImageToTexture`. Smaller images (`<= 512 × 512`) or images with
// `allowBitmap === false` return `[width, height, 0, Uint8Array]` and close their `ImageBitmap`.
export async function decodeStillImage(
    bytes,
    mime,
    maxSide,
    maxSourceSide = maxSide,
    maxRasterPx = 0,
    resizeWidth = 0,
    resizeHeight = 0,
    allowBitmap = true,
) {
    const src = typeof SharedArrayBuffer === 'function' && bytes?.buffer instanceof SharedArrayBuffer
        ? bytes.slice()
        : bytes;
    const blob = mime ? new Blob([src], { type: mime }) : new Blob([src]);
    const opts = { imageOrientation: 'from-image', colorSpaceConversion: 'default' };
    const useResize = resizeWidth > 0 && resizeHeight > 0;
    if (useResize) {
        opts.resizeWidth = resizeWidth;
        opts.resizeHeight = resizeHeight;
        opts.resizeQuality = 'high';
    }
    let bitmap = await createImageBitmap(blob, opts);
    try {
        const maxSideInt = validateBitmapSide(maxSide, 'maxSide');
        const maxSourceInt = validateBitmapSide(maxSourceSide == null ? maxSideInt : maxSourceSide, 'maxSourceSide');
        const rasterCap = Number.isFinite(maxRasterPx) && Math.trunc(maxRasterPx) > 0 ? Math.trunc(maxRasterPx) : 0;
        const { width, height } = bitmap;
        if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
            throw new Error(`${width}×${height} has zero dimension`);
        }
        if (!useResize && (width > maxSourceInt || height > maxSourceInt)) {
            throw new Error(`${width}×${height} is over ${maxSourceInt} pixels a side`);
        }
        const limit = !useResize && rasterCap > 0 ? maxSourceInt : maxSideInt;
        if (width > limit || height > limit) {
            throw new Error(`${width}×${height} is over ${limit} pixels a side`);
        }
        const [outW, outH] = !useResize && rasterCap > 0
            ? scaledDimensions(width, height, rasterCap)
            : [width, height];
        if (outW <= 0 || outH <= 0) {
            throw new Error(`${outW}×${outH} has zero dimension`);
        }
        if (outW > maxSideInt || outH > maxSideInt) {
            throw new Error(`${outW}×${outH} is over ${maxSideInt} pixels a side`);
        }
        if (allowBitmap && (outW > STANDALONE_BITMAP_THRESHOLD || outH > STANDALONE_BITMAP_THRESHOLD)) {
            if (!useResize && rasterCap > 0 && (outW !== width || outH !== height)) {
                const resized = await createImageBitmap(bitmap, {
                    resizeWidth: outW,
                    resizeHeight: outH,
                    resizeQuality: 'high',
                });
                safeCloseBitmap(bitmap);
                bitmap = resized;
                if (!Number.isFinite(bitmap.width) || !Number.isFinite(bitmap.height)
                    || bitmap.width <= 0 || bitmap.height <= 0) {
                    throw new Error(`${bitmap.width}×${bitmap.height} has zero dimension`);
                }
                if (bitmap.width > maxSideInt || bitmap.height > maxSideInt) {
                    throw new Error(`${bitmap.width}×${bitmap.height} is over ${maxSideInt} pixels a side`);
                }
            }
            // Yield before registering so a rejected/aborted scheduler yield closes `bitmap`
            // instead of leaving an unowned entry in `liveBitmaps`.
            await nextTask();
            const finalW = bitmap.width;
            const finalH = bitmap.height;
            const id = registerBitmap(bitmap);
            bitmap = null;
            return [finalW, finalH, id, null];
        }
        let reply;
        const { canvas, context } = createCanvas2d(outW, outH, true);
        try {
            if (outW !== width || outH !== height) {
                context.drawImage(bitmap, 0, 0, outW, outH);
            } else {
                context.drawImage(bitmap, 0, 0);
            }
            const data = context.getImageData(0, 0, outW, outH).data;
            reply = [outW, outH, 0, new Uint8Array(data.buffer, data.byteOffset, data.byteLength)];
        } finally {
            canvas.width = 0;
            canvas.height = 0;
        }
        safeCloseBitmap(bitmap);
        bitmap = null;
        await nextTask();
        return reply;
    } catch (err) {
        safeCloseBitmap(bitmap);
        throw err;
    }
}

// Reads straight-alpha sRGB RGBA8 bytes from live `ImageBitmap` `id` at `(outW, outH)` without
// closing it, returning `null` if `id` is no longer registered.
export function readBitmapRgba(id, outW, outH) {
    const bitmap = liveBitmaps.get(id);
    if (!bitmap) return null;
    const w = validateBitmapSide(outW, 'outW');
    const h = validateBitmapSide(outH, 'outH');
    const { canvas, context } = createCanvas2d(w, h, true);
    try {
        context.clearRect(0, 0, w, h);
        if (w !== bitmap.width || h !== bitmap.height) {
            context.drawImage(bitmap, 0, 0, w, h);
        } else {
            context.drawImage(bitmap, 0, 0);
        }
        const data = context.getImageData(0, 0, w, h).data;
        return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    } finally {
        canvas.width = 0;
        canvas.height = 0;
    }
}

// Returns the registered `ImageBitmap` directly when `(targetW, targetH)` matches its dimensions,
// or blits it onto a temporary GPU-accelerated (`willReadFrequently: false`) canvas when clamped.
export function acquireBitmapGpuSource(id, targetW, targetH) {
    const bitmap = liveBitmaps.get(id);
    if (!bitmap) return null;
    const w = validateBitmapSide(targetW, 'targetW');
    const h = validateBitmapSide(targetH, 'targetH');
    if (w === bitmap.width && h === bitmap.height) {
        return bitmap;
    }
    releaseBitmapGpuSource();
    const { canvas, context } = createCanvas2d(w, h, false);
    try {
        context.clearRect(0, 0, w, h);
        context.drawImage(bitmap, 0, 0, w, h);
    } catch (err) {
        canvas.width = 0;
        canvas.height = 0;
        throw err;
    }
    gpuSourceScratchCanvas = canvas;
    return canvas;
}

// Resets the temporary clamped canvas created by `acquireBitmapGpuSource` so its backing store is
// released immediately after `copyExternalImageToTexture`.
export function releaseBitmapGpuSource() {
    if (gpuSourceScratchCanvas) {
        gpuSourceScratchCanvas.width = 0;
        gpuSourceScratchCanvas.height = 0;
        gpuSourceScratchCanvas = null;
    }
}

function createCanvas2d(width, height, willReadFrequently = true) {
    const opts = { willReadFrequently };
    if (typeof OffscreenCanvas === 'function') {
        try {
            const canvas = new OffscreenCanvas(width, height);
            const context = canvas.getContext('2d', opts);
            if (context) return { canvas, context };
        } catch {}
    }
    if (typeof globalThis.document?.createElement === 'function') {
        const canvas = globalThis.document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext('2d', opts);
        if (context) return { canvas, context };
    }
    throw new Error('2d canvas context unavailable');
}

function scaledDimensions(w, h, maxPx) {
    const longest = Math.max(w, h);
    if (!maxPx || longest <= maxPx) return [w, h];
    if (w >= h) {
        const nh = Math.min(maxPx, Math.max(1, Math.round((h * maxPx) / w)));
        return [maxPx, nh];
    }
    const nw = Math.min(maxPx, Math.max(1, Math.round((w * maxPx) / h)));
    return [nw, maxPx];
}

async function blobRgba(
    blob,
    maxSide,
    maxSourceSide = maxSide,
    maxRasterPx = 0,
    resizeWidth = 0,
    resizeHeight = 0,
) {
    const opts = { imageOrientation: 'from-image', colorSpaceConversion: 'default' };
    const useResize = resizeWidth > 0 && resizeHeight > 0;
    if (useResize) {
        opts.resizeWidth = resizeWidth;
        opts.resizeHeight = resizeHeight;
        opts.resizeQuality = 'high';
    }
    const bitmap = await createImageBitmap(blob, opts);
    try {
        const { width, height } = bitmap;
        const limit = !useResize && maxRasterPx > 0 ? maxSourceSide : maxSide;
        if (width > limit || height > limit) throw new Error(`${width}×${height} is over ${limit} pixels a side`);
        const [outW, outH] = !useResize && maxRasterPx > 0
            ? scaledDimensions(width, height, maxRasterPx)
            : [width, height];
        if (outW > maxSide || outH > maxSide) throw new Error(`${outW}×${outH} is over ${maxSide} pixels a side`);
        const { context } = createCanvas2d(outW, outH);
        if (outW !== width || outH !== height) {
            context.drawImage(bitmap, 0, 0, outW, outH);
        } else {
            context.drawImage(bitmap, 0, 0);
        }
        const data = context.getImageData(0, 0, outW, outH).data;
        return [outW, outH, new Uint8Array(data.buffer, data.byteOffset, data.byteLength)];
    } finally {
        bitmap.close();
    }
}

export function nextTask() {
    return globalThis.scheduler?.yield ? globalThis.scheduler.yield() : new Promise((resolve) => setTimeout(resolve, 0));
}
