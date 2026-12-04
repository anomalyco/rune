// Fetch `url` (relative to the page) as `[isSvg, mimeType, bytes]` so Rust can validate
// declared image dimensions before the browser decodes its raster.
export async function fetchBytes(url) {
    const response = await fetch(new URL(url, document.baseURI));
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const type = (response.headers.get('content-type') || '').split(';')[0].trim().toLowerCase();
    const path = response.url ? new URL(response.url).pathname : '';
    const bytes = new Uint8Array(await response.arrayBuffer());
    return [type === 'image/svg+xml' || /\.svgz?$/i.test(path), type, bytes];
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
    const blob = mime ? new Blob([bytes], { type: mime }) : new Blob([bytes]);
    const reply = await blobRgba(blob, maxSide, maxSourceSide, maxRasterPx, resizeWidth, resizeHeight);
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
            session.canvas = createCanvas(width, height);
            session.context = session.canvas.getContext('2d', { willReadFrequently: true });
            if (!session.context) throw new Error('2d canvas context unavailable');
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

function createCanvas(width, height) {
    return typeof OffscreenCanvas === 'function'
        ? new OffscreenCanvas(width, height)
        : Object.assign(document.createElement('canvas'), { width, height });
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
        const canvas = createCanvas(outW, outH);
        const context = canvas.getContext('2d', { willReadFrequently: true });
        if (!context) throw new Error('2d canvas context unavailable');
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
