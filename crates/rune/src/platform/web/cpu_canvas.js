// Batched BGRA->RGBA dirty-rect upload for the web CPU 2D canvas using a bounded reusable strip
// `ImageData` (`w x min(h, 256)`).

const LITTLE_ENDIAN = new Uint8Array(new Uint32Array([1]).buffer)[0] === 1;

// Swizzles one little-endian premultiplied BGRA word into straight RGBA for HTML Canvas 2D
// `ImageData` (WHATWG Canvas 2D stores straight sRGB RGBA; `CpuPainter` writes premultiplied sRGB
// BGRA). Fully opaque and fully transparent pixels avoid division.
function swizzlePremulWord(v) {
    const a = v >>> 24;
    if (a === 255) {
        return (v & 0xff00ff00) | ((v >>> 16) & 0xff) | ((v & 0xff) << 16);
    }
    if (a === 0) {
        return 0;
    }
    const half = a >>> 1;
    let r = ((((v >>> 16) & 0xff) * 255 + half) / a) | 0;
    let g = ((((v >>> 8) & 0xff) * 255 + half) / a) | 0;
    let b = (((v & 0xff) * 255 + half) / a) | 0;
    if (r > 255) r = 255;
    if (g > 255) g = 255;
    if (b > 255) b = 255;
    return r | (g << 8) | (b << 16) | (a << 24);
}

// Swizzles dirty rectangle `[x0, x0 + rw) x [y0, y0 + rh)` from BGRA rows in WASM memory
// (`bgraRows`, covering rows `[y0, y0 + rh)` at `canvasWidth` pixels per row) into a bounded
// reusable JS-heap `ImageData` strip (`w x stripH`, `stripH <= 256`) and uploads horizontal slices
// via `putImageData(imageData, 0, y0 + rowOff, x0, 0, rw, chunkH)`.
//
// When `transparent` is true, unpremultiplies translucent pixels (`0 < a < 255`) from
// `CpuPainter`'s premultiplied sRGB BGRA into `ImageData`'s straight sRGB RGBA so the browser does
// not double-premultiply translucent regions when compositing over the page.
//
// Returns the total swizzle duration in milliseconds when `measure` is true, or `0` otherwise.
export function putCpuRect(ctx, imageData, bgraRows, canvasWidth, x0, y0, rw, rh, measure = false, transparent = false) {
    if (!ctx || !imageData || !bgraRows) return 0;
    if (rw <= 0 || rh <= 0 || canvasWidth <= 0) return 0;
    const dst = imageData.data;
    const imgW = imageData.width;
    const stripH = imageData.height;
    if (!dst || imgW <= 0 || stripH <= 0 || x0 < 0 || y0 < 0 || x0 + rw > imgW || x0 + rw > canvasWidth) {
        return 0;
    }
    const needBytes = rh * canvasWidth * 4;
    if (bgraRows.byteLength < needBytes) return 0;

    const perf = measure ? globalThis.performance : null;
    const aligned = LITTLE_ENDIAN && ((bgraRows.byteOffset & 3) === 0) && ((dst.byteOffset & 3) === 0);
    const src32 = aligned ? new Uint32Array(bgraRows.buffer, bgraRows.byteOffset, needBytes >>> 2) : null;
    const dst32 = aligned ? new Uint32Array(dst.buffer, dst.byteOffset, dst.byteLength >>> 2) : null;
    const fullRow = x0 === 0 && rw === canvasWidth && canvasWidth === imgW;

    let swizzleMs = 0;
    for (let rowOff = 0; rowOff < rh; rowOff += stripH) {
        const chunkH = Math.min(stripH, rh - rowOff);
        const dstY = y0 + rowOff;
        const began = perf ? perf.now() : 0;

        if (aligned) {
            if (fullRow) {
                const srcBase = rowOff * canvasWidth;
                const count = rw * chunkH;
                if (transparent) {
                    for (let i = 0; i < count; i++) {
                        dst32[i] = swizzlePremulWord(src32[srcBase + i]);
                    }
                } else {
                    for (let i = 0; i < count; i++) {
                        const v = src32[srcBase + i];
                        dst32[i] = (v & 0xff00ff00) | ((v >>> 16) & 0xff) | ((v & 0xff) << 16);
                    }
                }
            } else if (transparent) {
                for (let row = 0; row < chunkH; row++) {
                    let s = (rowOff + row) * canvasWidth + x0;
                    let d = row * imgW + x0;
                    const end = s + rw;
                    while (s < end) {
                        dst32[d++] = swizzlePremulWord(src32[s++]);
                    }
                }
            } else {
                for (let row = 0; row < chunkH; row++) {
                    let s = (rowOff + row) * canvasWidth + x0;
                    let d = row * imgW + x0;
                    const end = s + rw;
                    while (s < end) {
                        const v = src32[s++];
                        dst32[d++] = (v & 0xff00ff00) | ((v >>> 16) & 0xff) | ((v & 0xff) << 16);
                    }
                }
            }
        } else if (transparent) {
            for (let row = 0; row < chunkH; row++) {
                let s = ((rowOff + row) * canvasWidth + x0) * 4;
                let d = (row * imgW + x0) * 4;
                const end = s + rw * 4;
                while (s < end) {
                    const a = bgraRows[s + 3];
                    if (a === 255) {
                        dst[d] = bgraRows[s + 2];
                        dst[d + 1] = bgraRows[s + 1];
                        dst[d + 2] = bgraRows[s];
                        dst[d + 3] = 255;
                    } else if (a === 0) {
                        dst[d] = 0;
                        dst[d + 1] = 0;
                        dst[d + 2] = 0;
                        dst[d + 3] = 0;
                    } else {
                        const half = a >>> 1;
                        let r = ((bgraRows[s + 2] * 255 + half) / a) | 0;
                        let g = ((bgraRows[s + 1] * 255 + half) / a) | 0;
                        let b = ((bgraRows[s] * 255 + half) / a) | 0;
                        dst[d] = r > 255 ? 255 : r;
                        dst[d + 1] = g > 255 ? 255 : g;
                        dst[d + 2] = b > 255 ? 255 : b;
                        dst[d + 3] = a;
                    }
                    s += 4;
                    d += 4;
                }
            }
        } else {
            for (let row = 0; row < chunkH; row++) {
                let s = ((rowOff + row) * canvasWidth + x0) * 4;
                let d = (row * imgW + x0) * 4;
                const end = s + rw * 4;
                while (s < end) {
                    dst[d] = bgraRows[s + 2];
                    dst[d + 1] = bgraRows[s + 1];
                    dst[d + 2] = bgraRows[s];
                    dst[d + 3] = bgraRows[s + 3];
                    s += 4;
                    d += 4;
                }
            }
        }

        if (perf) swizzleMs += perf.now() - began;
        ctx.putImageData(imageData, 0, dstY, x0, 0, rw, chunkH);
    }

    return swizzleMs;
}
