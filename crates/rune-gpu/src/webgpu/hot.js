// Stateless ES module helpers for hot-path direct WebGPU descriptor construction.
// Zero module-scope mutable state so `releaseInstance()` / page restarts are always clean.
// Strictly CSP `script-src 'self'` compliant (no `eval`, no `new Function`).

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
