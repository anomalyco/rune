import assert from 'node:assert/strict';
import test from 'node:test';
import {
    beginRenderPass1,
    bindEntryBuffer,
    bindEntryResource,
    copyBufferToTexture,
    copyTextureToBuffer,
    copyTextureToTexture,
    createBindGroup,
    createCommandEncoderLabeled,
    createViewFormat,
    queueWriteTexture,
} from './hot.js';

test('beginRenderPass1 builds exact clear descriptor and strictly omits absent optional keys', () => {
    const calls = [];
    const encoder = {
        beginRenderPass(desc) {
            calls.push(desc);
            return { tag: 'pass' };
        },
    };
    const view = { tag: 'view' };

    const pass = beginRenderPass1(
        encoder,
        undefined,
        view,
        false,
        0,
        undefined,
        true,
        0.1,
        0.2,
        0.3,
        1.0,
        false,
    );
    assert.deepEqual(pass, { tag: 'pass' });
    assert.equal(calls.length, 1);
    const desc = calls[0];
    assert.equal('label' in desc, false);
    assert.equal(desc.colorAttachments.length, 1);
    const att = desc.colorAttachments[0];
    assert.equal(att.view, view);
    assert.equal(att.loadOp, 'clear');
    assert.deepEqual(att.clearValue, [0.1, 0.2, 0.3, 1.0]);
    assert.equal(att.storeOp, 'store');
    assert.equal('depthSlice' in att, false);
    assert.equal('resolveTarget' in att, false);
});

test('beginRenderPass1 omits clearValue on load and includes label, depthSlice=0, resolveTarget, discard', () => {
    const calls = [];
    const encoder = {
        beginRenderPass(desc) {
            calls.push(desc);
            return { tag: 'pass2' };
        },
    };
    const view = { tag: 'msaa-view' };
    const resolve = { tag: 'resolve-view' };

    beginRenderPass1(
        encoder,
        'main-pass',
        view,
        true,
        0,
        resolve,
        false,
        9.0,
        9.0,
        9.0,
        9.0,
        true,
    );
    assert.equal(calls.length, 1);
    const desc = calls[0];
    assert.equal(desc.label, 'main-pass');
    const att = desc.colorAttachments[0];
    assert.equal(att.view, view);
    assert.equal(att.depthSlice, 0);
    assert.equal(att.resolveTarget, resolve);
    assert.equal(att.loadOp, 'load');
    assert.equal('clearValue' in att, false);
    assert.equal(att.storeOp, 'discard');
});

test('createViewFormat and createCommandEncoderLabeled forward exact single-key descriptors', () => {
    const viewCalls = [];
    const texture = {
        createView(desc) {
            viewCalls.push(desc);
            return { tag: 'view' };
        },
    };
    assert.deepEqual(createViewFormat(texture, 'bgra8unorm-srgb'), { tag: 'view' });
    assert.deepEqual(viewCalls, [{ format: 'bgra8unorm-srgb' }]);

    const encCalls = [];
    const device = {
        createCommandEncoder(desc) {
            encCalls.push(desc);
            return { tag: 'enc' };
        },
    };
    assert.deepEqual(createCommandEncoderLabeled(device, 'frame'), { tag: 'enc' });
    assert.deepEqual(encCalls, [{ label: 'frame' }]);
});

test('queueWriteTexture omits bytesPerRow and rowsPerImage when flags are false and includes them when true', () => {
    const calls = [];
    const queue = {
        writeTexture(dst, data, layout, size) {
            calls.push({ dst, data, layout, size });
        },
    };
    const tex = { tag: 'atlas' };
    const bytes = new Uint8Array([1, 2, 3, 4]);

    queueWriteTexture(queue, tex, 0, 4, 8, 0, 'all', bytes, 16, false, 999, false, 888, 64, 32, 1);
    assert.equal(calls.length, 1);
    assert.deepEqual(calls[0].dst, { texture: tex, mipLevel: 0, origin: { x: 4, y: 8, z: 0 }, aspect: 'all' });
    assert.equal(calls[0].data, bytes);
    assert.deepEqual(calls[0].layout, { offset: 16 });
    assert.equal('bytesPerRow' in calls[0].layout, false);
    assert.equal('rowsPerImage' in calls[0].layout, false);
    assert.deepEqual(calls[0].size, { width: 64, height: 32, depthOrArrayLayers: 1 });

    queueWriteTexture(queue, tex, 1, 0, 0, 2, 'depth-only', bytes, 0, true, 256, true, 32, 64, 32, 1);
    assert.equal(calls.length, 2);
    assert.deepEqual(calls[1].layout, { offset: 0, bytesPerRow: 256, rowsPerImage: 32 });
    assert.equal(calls[1].dst.aspect, 'depth-only');
});

test('copyBufferToTexture, copyTextureToBuffer, and copyTextureToTexture preserve WebGPU IDL shapes', () => {
    const b2t = [];
    const t2b = [];
    const t2t = [];
    const encoder = {
        copyBufferToTexture(src, dst, size) { b2t.push({ src, dst, size }); },
        copyTextureToBuffer(src, dst, size) { t2b.push({ src, dst, size }); },
        copyTextureToTexture(src, dst, size) { t2t.push({ src, dst, size }); },
    };
    const buf = { tag: 'buf' };
    const srcTex = { tag: 'src-tex' };
    const dstTex = { tag: 'dst-tex' };

    copyBufferToTexture(encoder, buf, 32, true, 512, false, 0, dstTex, 0, 1, 2, 3, 'all', 128, 64, 1);
    assert.equal(b2t.length, 1);
    assert.deepEqual(b2t[0].src, { buffer: buf, offset: 32, bytesPerRow: 512 });
    assert.equal('rowsPerImage' in b2t[0].src, false);
    assert.deepEqual(b2t[0].dst, { texture: dstTex, mipLevel: 0, origin: { x: 1, y: 2, z: 3 }, aspect: 'all' });
    assert.deepEqual(b2t[0].size, { width: 128, height: 64, depthOrArrayLayers: 1 });

    copyTextureToBuffer(encoder, srcTex, 2, 0, 0, 0, 'stencil-only', buf, 64, false, 0, true, 16, 16, 16, 1);
    assert.equal(t2b.length, 1);
    assert.deepEqual(t2b[0].src, { texture: srcTex, mipLevel: 2, origin: { x: 0, y: 0, z: 0 }, aspect: 'stencil-only' });
    assert.deepEqual(t2b[0].dst, { buffer: buf, offset: 64, rowsPerImage: 16 });
    assert.equal('bytesPerRow' in t2b[0].dst, false);

    copyTextureToTexture(encoder, srcTex, 0, 10, 20, 0, 'all', dstTex, 1, 30, 40, 2, 'depth-only', 8, 9, 3);
    assert.equal(t2t.length, 1);
    assert.deepEqual(t2t[0].src, { texture: srcTex, mipLevel: 0, origin: { x: 10, y: 20, z: 0 }, aspect: 'all' });
    assert.deepEqual(t2t[0].dst, { texture: dstTex, mipLevel: 1, origin: { x: 30, y: 40, z: 2 }, aspect: 'depth-only' });
    assert.deepEqual(t2t[0].size, { width: 8, height: 9, depthOrArrayLayers: 3 });
});

test('bindEntryResource, bindEntryBuffer, and createBindGroup omit absent size and label keys', () => {
    const sampler = { tag: 'sampler' };
    const buffer = { tag: 'ubo' };
    const layout = { tag: 'bgl' };

    const e0 = bindEntryResource(0, sampler);
    assert.deepEqual(e0, { binding: 0, resource: sampler });

    const e1 = bindEntryBuffer(1, buffer, 256, false, 0);
    assert.deepEqual(e1, { binding: 1, resource: { buffer, offset: 256 } });
    assert.equal('size' in e1.resource, false);

    const e2 = bindEntryBuffer(2, buffer, 0, true, 64);
    assert.deepEqual(e2, { binding: 2, resource: { buffer, offset: 0, size: 64 } });

    const calls = [];
    const device = {
        createBindGroup(desc) {
            calls.push(desc);
            return { tag: 'bg' };
        },
    };
    const entries = [e0, e1, e2];

    assert.deepEqual(createBindGroup(device, undefined, layout, entries), { tag: 'bg' });
    assert.equal('label' in calls[0], false);
    assert.equal(calls[0].layout, layout);
    assert.equal(calls[0].entries, entries);

    createBindGroup(device, 'frame-bg', layout, entries);
    assert.equal(calls[1].label, 'frame-bg');
    assert.equal(calls[1].layout, layout);
    assert.equal(calls[1].entries, entries);
});
