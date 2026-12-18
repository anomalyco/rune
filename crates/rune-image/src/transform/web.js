// Browser `createImageBitmap` + `OffscreenCanvas`/`HTMLCanvasElement` backend for `rune-image`
// async transform and encode helpers. Runs even when Rust codec features are disabled.

function unsharedView(bytes) {
    if (typeof SharedArrayBuffer === 'function' && bytes?.buffer instanceof SharedArrayBuffer) {
        return bytes.slice();
    }
    return bytes;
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

function createCanvas2d(width, height, willReadFrequently) {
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

function releaseCanvas(canvas) {
    if (!canvas) return;
    try {
        canvas.width = 0;
        canvas.height = 0;
    } catch {}
}

function assertValidBudgets(maxSideLimit, maxPixelsLimit, maxSourceSide, maxSourcePixels) {
    if (!Number.isFinite(maxSideLimit) || maxSideLimit <= 0 || !Number.isFinite(maxPixelsLimit) || maxPixelsLimit <= 0) {
        throw new Error('image exceeds pixel budget');
    }
    if (!Number.isFinite(maxSourceSide) || maxSourceSide <= 0 || !Number.isFinite(maxSourcePixels) || maxSourcePixels <= 0) {
        throw new Error('image exceeds source pixel budget');
    }
}

function safeClose(bitmap) {
    if (bitmap && typeof bitmap.close === 'function') {
        try {
            bitmap.close();
        } catch {}
    }
}

async function canvasToBytes(canvas, outMime, quality) {
    const q = outMime === 'image/jpeg' ? quality / 100 : undefined;
    let blob;
    if (typeof canvas.convertToBlob === 'function') {
        const opts = q === undefined ? { type: outMime } : { type: outMime, quality: q };
        blob = await canvas.convertToBlob(opts);
    } else if (typeof canvas.toBlob === 'function') {
        blob = await new Promise((resolve, reject) => {
            canvas.toBlob(
                (result) => (result ? resolve(result) : reject(new Error(`failed to encode ${outMime}`))),
                outMime,
                q,
            );
        });
    } else {
        throw new Error('canvas blob encoding unavailable');
    }
    if (!blob) {
        throw new Error(`failed to encode ${outMime}`);
    }
    const actual = (blob.type || '').toLowerCase().split(';')[0].trim();
    if (actual !== outMime) {
        throw new Error(`browser does not support ${outMime} encoding (returned ${actual || 'unknown'})`);
    }
    return new Uint8Array(await blob.arrayBuffer());
}

export async function decodeRgbaScaled(
    bytes,
    mime,
    maxSide,
    maxSideLimit,
    maxPixelsLimit,
    maxSourceSide,
    maxSourcePixels,
    resizeWidth,
    resizeHeight,
) {
    if (typeof createImageBitmap !== 'function') {
        throw new Error('createImageBitmap unavailable');
    }
    assertValidBudgets(maxSideLimit, maxPixelsLimit, maxSourceSide, maxSourcePixels);
    const src = unsharedView(bytes);
    const blob = mime ? new Blob([src], { type: mime }) : new Blob([src]);
    const opts = { imageOrientation: 'from-image', colorSpaceConversion: 'default' };
    const useResize = resizeWidth > 0 && resizeHeight > 0;
    if (useResize) {
        opts.resizeWidth = resizeWidth;
        opts.resizeHeight = resizeHeight;
        opts.resizeQuality = 'high';
    }
    const bitmap = await createImageBitmap(blob, opts);
    let canvas = null;
    try {
        const { width, height } = bitmap;
        if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
            throw new Error('decoded image has zero dimension');
        }
        if (width > maxSourceSide || height > maxSourceSide || width * height > maxSourcePixels) {
            throw new Error('image exceeds source pixel budget');
        }
        const honoredResize = useResize && width === resizeWidth && height === resizeHeight;
        const [outW, outH] = honoredResize ? [width, height] : scaledDimensions(width, height, maxSide);
        if (outW <= 0 || outH <= 0 || outW > maxSideLimit || outH > maxSideLimit || outW * outH > maxPixelsLimit) {
            throw new Error('image exceeds pixel budget');
        }
        const pair = createCanvas2d(outW, outH, true);
        canvas = pair.canvas;
        const { context } = pair;
        context.imageSmoothingEnabled = true;
        context.imageSmoothingQuality = 'high';
        if (outW !== width || outH !== height) {
            context.drawImage(bitmap, 0, 0, outW, outH);
        } else {
            context.drawImage(bitmap, 0, 0);
        }
        const data = context.getImageData(0, 0, outW, outH).data;
        return [outW, outH, new Uint8Array(data.buffer, data.byteOffset, data.byteLength)];
    } finally {
        releaseCanvas(canvas);
        safeClose(bitmap);
    }
}

export async function cropAndEncode(
    bytes,
    mime,
    hasCrop,
    cropX,
    cropY,
    cropW,
    cropH,
    maxSide,
    maxSideLimit,
    maxPixelsLimit,
    maxSourceSide,
    maxSourcePixels,
    resizeWidth,
    resizeHeight,
    outMime,
    quality,
    hasMatte,
    matteR,
    matteG,
    matteB,
) {
    if (typeof createImageBitmap !== 'function') {
        throw new Error('createImageBitmap unavailable');
    }
    assertValidBudgets(maxSideLimit, maxPixelsLimit, maxSourceSide, maxSourcePixels);
    const src = unsharedView(bytes);
    const blob = mime ? new Blob([src], { type: mime }) : new Blob([src]);
    const opts = { imageOrientation: 'from-image', colorSpaceConversion: 'default' };
    const useResize = !hasCrop && resizeWidth > 0 && resizeHeight > 0;
    if (useResize) {
        opts.resizeWidth = resizeWidth;
        opts.resizeHeight = resizeHeight;
        opts.resizeQuality = 'high';
    }
    const bitmap = await createImageBitmap(blob, opts);
    let canvas = null;
    try {
        const { width, height } = bitmap;
        if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
            throw new Error('decoded image has zero dimension');
        }
        if (width > maxSourceSide || height > maxSourceSide || width * height > maxSourcePixels) {
            throw new Error('image exceeds source pixel budget');
        }
        const sx = hasCrop ? cropX : 0;
        const sy = hasCrop ? cropY : 0;
        const sw = hasCrop ? cropW : width;
        const sh = hasCrop ? cropH : height;
        if (sw <= 0 || sh <= 0) {
            throw new Error('crop rectangle must have non-zero width and height');
        }
        if (sx < 0 || sy < 0 || sx + sw > width || sy + sh > height) {
            throw new Error('crop rectangle exceeds upright image bounds');
        }
        const honoredResize = useResize && width === resizeWidth && height === resizeHeight;
        const [outW, outH] = honoredResize ? [width, height] : scaledDimensions(sw, sh, maxSide);
        if (outW <= 0 || outH <= 0 || outW > maxSideLimit || outH > maxSideLimit || outW * outH > maxPixelsLimit) {
            throw new Error('image exceeds pixel budget');
        }
        const pair = createCanvas2d(outW, outH, false);
        canvas = pair.canvas;
        const { context } = pair;
        if (hasMatte) {
            context.fillStyle = `rgb(${matteR}, ${matteG}, ${matteB})`;
            context.fillRect(0, 0, outW, outH);
        }
        context.imageSmoothingEnabled = true;
        context.imageSmoothingQuality = 'high';
        context.drawImage(bitmap, sx, sy, sw, sh, 0, 0, outW, outH);
        return await canvasToBytes(canvas, outMime, quality);
    } finally {
        releaseCanvas(canvas);
        safeClose(bitmap);
    }
}

// Encodes straight-alpha RGBA8 asynchronously via Canvas 2D convertToBlob/toBlob so browser
// encodes stay off the UI thread without linking a Rust PNG encoder.
// Note: 2D canvas backing stores premultiply straight RGBA, so RGB channels where alpha == 0
// can be cleared and low-alpha RGB precision can be quantized.
export async function encodeRgbaPng(rgba, width, height) {
    if (typeof ImageData !== 'function') {
        throw new Error('ImageData unavailable');
    }
    const copy = unsharedView(rgba);
    const clamped = new Uint8ClampedArray(copy.buffer, copy.byteOffset, copy.byteLength);
    let canvas = null;
    try {
        const pair = createCanvas2d(width, height, false);
        canvas = pair.canvas;
        pair.context.putImageData(new ImageData(clamped, width, height), 0, 0);
        return await canvasToBytes(canvas, 'image/png', 0);
    } finally {
        releaseCanvas(canvas);
    }
}
