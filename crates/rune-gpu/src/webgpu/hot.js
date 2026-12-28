// Stateless ES module helpers for hot-path direct WebGPU descriptor construction.
// Zero module-scope mutable state so `releaseInstance()` / page restarts are always clean.
// Strictly CSP `script-src 'self'` compliant (no `eval`, no `new Function`).

const WEBKIT_BRAND_RE = /\b(?:webkit|safari)\b/i;
const NON_WEBKIT_UA_RE = /\b(?:chrome|chromium|headlesschrome|edg|edga|opr|electron|firefox)\//i;
const APPLE_WEBKIT_UA_RE = /\bapplewebkit\//i;
const BUFFER_USAGE_COPY_SRC = 0x0004;

// Whether `nav` identifies a WebKit engine (Safari on macOS/iOS/iPadOS, iOS WebKit wrappers
// `CriOS`/`EdgiOS`/`FxiOS`/`OPiOS`, WKWebView, or WebKitGTK) rather than Blink/Chromium or
// Gecko/Firefox. Checks `userAgentData.brands` first when populated, mirroring
// `isChromiumBrowser` in `crates/rune/src/platform/web/health.js`.
export function isWebKitBrowser(nav = globalThis.navigator) {
    if (!nav || typeof nav !== 'object') return false;
    const brands = nav.userAgentData?.brands;
    if (Array.isArray(brands) && brands.length > 0) {
        return brands.some((entry) => typeof entry?.brand === 'string' && WEBKIT_BRAND_RE.test(entry.brand));
    }
    const ua = typeof nav.userAgent === 'string' ? nav.userAgent : '';
    if (!ua || !APPLE_WEBKIT_UA_RE.test(ua)) return false;
    return !NON_WEBKIT_UA_RE.test(ua);
}

function texCopy(texture, mipLevel, ox, oy, oz, aspect) {
    return { texture, mipLevel, origin: { x: ox, y: oy, z: oz }, aspect };
}

function bufLayout(offset, hasBpr, bpr, hasRpi, rpi) {
    const layout = { offset };
    if (hasBpr) layout.bytesPerRow = bpr;
    if (hasRpi) layout.rowsPerImage = rpi;
    return layout;
}

function bufCopy(buffer, offset, hasBpr, bpr, hasRpi, rpi) {
    const info = { buffer, offset };
    if (hasBpr) info.bytesPerRow = bpr;
    if (hasRpi) info.rowsPerImage = rpi;
    return info;
}

export function beginRenderPass1(
    encoder,
    label,
    view,
    hasDepthSlice,
    depthSlice,
    resolveTarget,
    loadClear,
    r,
    g,
    b,
    a,
    storeDiscard,
) {
    const att = loadClear
        ? {
            view,
            loadOp: 'clear',
            clearValue: [r, g, b, a],
            storeOp: storeDiscard ? 'discard' : 'store',
        }
        : {
            view,
            loadOp: 'load',
            storeOp: storeDiscard ? 'discard' : 'store',
        };
    if (hasDepthSlice) att.depthSlice = depthSlice;
    if (resolveTarget !== undefined && resolveTarget !== null) att.resolveTarget = resolveTarget;
    const desc = label !== undefined && label !== null
        ? { label, colorAttachments: [att] }
        : { colorAttachments: [att] };
    return encoder.beginRenderPass(desc);
}

export function createViewFormat(texture, format) {
    return texture.createView({ format });
}

export function createCommandEncoderLabeled(device, label) {
    return device.createCommandEncoder({ label });
}

export function queueWriteTexture(
    queue,
    texture, mipLevel, ox, oy, oz, aspect,
    data,
    offset, hasBpr, bpr, hasRpi, rpi,
    width, height, depth,
) {
    queue.writeTexture(
        texCopy(texture, mipLevel, ox, oy, oz, aspect),
        data,
        bufLayout(offset, hasBpr, bpr, hasRpi, rpi),
        { width, height, depthOrArrayLayers: depth },
    );
}

function copyPaddedSliceRows(mapped, data, rowBytes, srcBpr, dstBpr, heightInBlocks, y, srcRow, dstRow) {
    while (y < heightInBlocks) {
        mapped.set(data.subarray(srcRow, srcRow + rowBytes), dstRow);
        y += 1;
        srcRow += srcBpr;
        dstRow += dstBpr;
    }
}

function copyPaddedSlices(mapped, data, rowBytes, srcBpr, dstBpr, heightInBlocks, depth, srcSliceBytes, dstSliceBytes, z, srcSliceBase, dstSliceBase) {
    while (z < depth) {
        copyPaddedSliceRows(mapped, data, rowBytes, srcBpr, dstBpr, heightInBlocks, 0, srcSliceBase, dstSliceBase);
        z += 1;
        srcSliceBase += srcSliceBytes;
        dstSliceBase += dstSliceBytes;
    }
}

function tryStageWriteTexture(
    device,
    queue,
    texture, mipLevel, ox, oy, oz, aspect,
    data,
    srcOffset, rowBytes, srcBpr, srcRpi, dstBpr, heightInBlocks, requiredSrcBytes, stagingSize,
    width, height, depth,
) {
    const staging = device.createBuffer({
        size: stagingSize,
        usage: BUFFER_USAGE_COPY_SRC,
        mappedAtCreation: true,
    });
    try {
        const mapped = new Uint8Array(staging.getMappedRange());
        if (heightInBlocks === 1 && depth === 1) {
            mapped.set(data.subarray(srcOffset, srcOffset + rowBytes), 0);
        } else if (srcBpr === dstBpr && (depth === 1 || srcRpi === heightInBlocks)) {
            mapped.set(data.subarray(srcOffset, srcOffset + requiredSrcBytes), 0);
        } else {
            copyPaddedSlices(
                mapped, data, rowBytes, srcBpr, dstBpr, heightInBlocks, depth,
                srcBpr * srcRpi, dstBpr * heightInBlocks, 0, srcOffset, 0,
            );
        }
        staging.unmap();
        const encoder = device.createCommandEncoder();
        encoder.copyBufferToTexture(
            bufCopy(staging, 0, true, dstBpr, depth > 1, heightInBlocks),
            texCopy(texture, mipLevel, ox, oy, oz, aspect),
            { width, height, depthOrArrayLayers: depth },
        );
        queue.submit([encoder.finish()]);
    } catch {
        try {
            staging.destroy();
        } catch {
            // Best-effort cleanup before falling back to direct writeTexture.
        }
        return false;
    }
    if (typeof queue.onSubmittedWorkDone === 'function') {
        try {
            const done = queue.onSubmittedWorkDone();
            if (done && typeof done.then === 'function') {
                done.then(() => staging.destroy(), () => staging.destroy());
                return true;
            }
        } catch {
            // Fall through to synchronous destroy if onSubmittedWorkDone threw.
        }
    }
    try {
        staging.destroy();
    } catch {
        // Ignore cleanup errors once submit already succeeded.
    }
    return true;
}

// WebKit workaround for intermittent silent drops in `GPUQueue.writeTexture`: copies texels
// synchronously into a 256-byte-row-aligned `mappedAtCreation` `COPY_SRC` staging buffer,
// submits `copyBufferToTexture`, and destroys the buffer once submitted GPU work finishes.
// If `createBuffer`, `getMappedRange`, or staging submission throws (for example `RangeError`
// under OOM), cleans up and falls back to `queue.writeTexture` with the caller's original layout
// so no exception unwinds across Wasm frames.
export function queueWriteTextureStaged(
    device,
    queue,
    texture, mipLevel, ox, oy, oz, aspect,
    data,
    srcOffset, origHasBpr, origBpr, origHasRpi, origRpi,
    rowBytes, srcBpr, srcRpi, dstBpr, heightInBlocks, requiredSrcBytes, stagingSize,
    width, height, depth,
) {
    try {
        if (tryStageWriteTexture(
            device, queue,
            texture, mipLevel, ox, oy, oz, aspect,
            data,
            srcOffset, rowBytes, srcBpr, srcRpi, dstBpr, heightInBlocks, requiredSrcBytes, stagingSize,
            width, height, depth,
        )) {
            return;
        }
    } catch {
        // `device.createBuffer({ mappedAtCreation: true })` threw (e.g. `RangeError` on OOM);
        // fall back to `queue.writeTexture` so WebGPU reports `GPUOutOfMemoryError` via the
        // device error timeline instead of unwinding across Wasm.
    }
    queueWriteTexture(
        queue,
        texture, mipLevel, ox, oy, oz, aspect,
        data,
        srcOffset, origHasBpr, origBpr, origHasRpi, origRpi,
        width, height, depth,
    );
}

export function copyBufferToTexture(
    encoder,
    buffer, offset, hasBpr, bpr, hasRpi, rpi,
    texture, mipLevel, ox, oy, oz, aspect,
    width, height, depth,
) {
    encoder.copyBufferToTexture(
        bufCopy(buffer, offset, hasBpr, bpr, hasRpi, rpi),
        texCopy(texture, mipLevel, ox, oy, oz, aspect),
        { width, height, depthOrArrayLayers: depth },
    );
}

export function copyTextureToBuffer(
    encoder,
    texture, mipLevel, ox, oy, oz, aspect,
    buffer, offset, hasBpr, bpr, hasRpi, rpi,
    width, height, depth,
) {
    encoder.copyTextureToBuffer(
        texCopy(texture, mipLevel, ox, oy, oz, aspect),
        bufCopy(buffer, offset, hasBpr, bpr, hasRpi, rpi),
        { width, height, depthOrArrayLayers: depth },
    );
}

export function copyTextureToTexture(
    encoder,
    srcTex, srcMip, sx, sy, sz, srcAspect,
    dstTex, dstMip, dx, dy, dz, dstAspect,
    width, height, depth,
) {
    encoder.copyTextureToTexture(
        texCopy(srcTex, srcMip, sx, sy, sz, srcAspect),
        texCopy(dstTex, dstMip, dx, dy, dz, dstAspect),
        { width, height, depthOrArrayLayers: depth },
    );
}

export function bindEntryResource(binding, resource) {
    return { binding, resource };
}

export function bindEntryBuffer(binding, buffer, offset, hasSize, size) {
    const resource = hasSize ? { buffer, offset, size } : { buffer, offset };
    return { binding, resource };
}

export function createBindGroup(device, label, layout, entries) {
    const desc = label !== undefined && label !== null
        ? { label, layout, entries }
        : { layout, entries };
    return device.createBindGroup(desc);
}
