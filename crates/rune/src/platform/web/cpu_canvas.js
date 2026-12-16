// Uploads a pre-swizzled RGBA strip (`rw x chunkH`, tightly packed `rw * chunkH * 4` bytes) from
// WASM memory through a bounded reusable JS-heap `ImageData` strip (`imgW x stripH`,
// `stripH <= 256`) via `putImageData(imageData, 0, dstY, x0, 0, rw, chunkH)`.
//
// Never retains `rgbaBytes` across calls because `wasm-bindgen` hands JS a transient `Uint8Array`
// view into `WebAssembly.Memory` that detaches if Wasm linear memory grows.
export function putRgbaStrip(ctx, imageData, rgbaBytes, x0, dstY, rw, chunkH) {
    if (!ctx || !imageData || !rgbaBytes) return false;
    if (!(rw > 0 && chunkH > 0 && x0 >= 0 && dstY >= 0)) return false;
    const data = imageData.data;
    const imgW = imageData.width;
    const stripH = imageData.height;
    if (!data || !(imgW > 0 && stripH > 0 && chunkH <= stripH && x0 + rw <= imgW)) {
        return false;
    }
    const imgRowBytes = imgW * 4;
    if (data.byteLength < imgRowBytes * stripH) return false;
    const rowBytes = rw * 4;
    const needBytes = rowBytes * chunkH;
    if (rgbaBytes.byteLength < needBytes) return false;

    const dst = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    if (x0 === 0 && rw === imgW) {
        const src = rgbaBytes.byteLength === needBytes ? rgbaBytes : rgbaBytes.subarray(0, needBytes);
        dst.set(src, 0);
        ctx.putImageData(imageData, 0, dstY, 0, 0, rw, chunkH);
    } else {
        const x0Bytes = x0 * 4;
        for (let row = 0; row < chunkH; row++) {
            const s0 = row * rowBytes;
            dst.set(rgbaBytes.subarray(s0, s0 + rowBytes), row * imgRowBytes + x0Bytes);
        }
        ctx.putImageData(imageData, 0, dstY, x0, 0, rw, chunkH);
    }
    return true;
}
