// Returns true on mobile/tablet (or unknown) hosts — including iPadOS desktop mode
// (`MacIntel` with `maxTouchPoints > 1`) — so `CpuCanvas` keeps the conservative 256-row strip cap.
export function isMobileHost(nav = globalThis.navigator) {
    if (!nav || typeof nav !== 'object') return true;
    if (nav.userAgentData?.mobile === true) return true;
    const uad = typeof nav.userAgentData?.platform === 'string'
        ? nav.userAgentData.platform.trim().toLowerCase()
        : '';
    const plat = typeof nav.platform === 'string' ? nav.platform.trim().toLowerCase() : '';
    const ua = typeof nav.userAgent === 'string' ? nav.userAgent.toLowerCase() : '';
    if (uad && uad !== 'unknown') {
        if (/android|ios|iphone|ipad|ipod/.test(uad)) return true;
        if (uad === 'windows' || uad === 'macos' || uad === 'linux'
            || uad === 'chrome os' || uad === 'chromeos' || uad === 'chromium os') {
            return false;
        }
    }
    if (/iphone|ipad|ipod|android|mobile|windows phone|wince/.test(plat)
        || /iphone|ipad|ipod|android|mobile|windows phone|wince/.test(ua)) {
        return true;
    }
    if (plat === 'macintel' && typeof nav.maxTouchPoints === 'number' && nav.maxTouchPoints > 1) {
        return true;
    }
    if (plat.includes('win') || plat.includes('mac') || plat.includes('linux')
        || plat.includes('x11') || plat.includes('cros')) {
        return false;
    }
    return !/windows|macintosh|mac os x|linux|cros/.test(ua);
}

// Uploads a pre-swizzled RGBA strip (`rw x chunkH`, tightly packed `rw * chunkH * 4` bytes) from
// WASM memory through a bounded reusable JS-heap `ImageData` strip (`imgW x stripH`,
// `stripH <= 256` on mobile/tablet, `<= 512` on desktop, `<= 4 MiB`) via
// `putImageData(imageData, 0, dstY, x0, 0, rw, chunkH)`.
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

    if (x0 === 0 && rw === imgW) {
        const src = rgbaBytes.byteLength === needBytes ? rgbaBytes : rgbaBytes.subarray(0, needBytes);
        data.set(src, 0);
        ctx.putImageData(imageData, 0, dstY, 0, 0, rw, chunkH);
    } else {
        const x0Bytes = x0 * 4;
        for (let row = 0; row < chunkH; row++) {
            const s0 = row * rowBytes;
            data.set(rgbaBytes.subarray(s0, s0 + rowBytes), row * imgRowBytes + x0Bytes);
        }
        ctx.putImageData(imageData, 0, dstY, x0, 0, rw, chunkH);
    }
    return true;
}
