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
    isWebKitBrowser,
    queueWriteTexture,
    queueWriteTextureStaged,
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

test('isWebKitBrowser detects Safari, iOS WebKit wrappers, and WKWebView while excluding Chromium and Firefox', () => {
    // 1. userAgentData.brands takes precedence when populated.
    assert.equal(isWebKitBrowser({
        userAgentData: { brands: [{ brand: 'Not/A)Brand', version: '8' }, { brand: 'Chromium', version: '131' }] },
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3 Safari/605.1.15',
    }), false);
    assert.equal(isWebKitBrowser({
        userAgentData: { brands: [{ brand: 'Microsoft Edge', version: '131' }] },
        userAgent: '',
    }), false);
    assert.equal(isWebKitBrowser({
        userAgentData: { brands: [{ brand: 'WebKit', version: '605' }] },
        userAgent: '',
    }), true);
    assert.equal(isWebKitBrowser({
        userAgentData: { brands: [{ brand: 'Safari', version: '27' }] },
        userAgent: '',
    }), true);

    // 2. Empty userAgentData.brands falls back to userAgent.
    assert.equal(isWebKitBrowser({
        userAgentData: { brands: [] },
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3 Safari/605.1.15',
    }), true);

    // 3. Safari (macOS/iOS), iOS WebKit wrappers (CriOS, EdgiOS, FxiOS, OPiOS), WKWebView -> true.
    for (const ua of [
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.3 Safari/605.1.15',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 EdgiOS/131.0.2903.51 Mobile/15E148 Safari/605.1.15',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/132.0 Mobile/15E148 Safari/605.1.15',
        'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) OPiOS/16.0.14 Mobile/15E148 Safari/9537.53',
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
    ]) {
        assert.equal(isWebKitBrowser({ userAgent: ua }), true, `expected true for ${ua}`);
    }

    // 4. Chromium/Blink (Chrome, Edge, Electron, Android Chrome, HeadlessChrome) and Firefox -> false.
    for (const ua of [
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0',
        'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
        'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Electron/33.0.0',
        'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36',
        'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0',
        'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) AppleWebKit/537.36 Firefox/133.0',
    ]) {
        assert.equal(isWebKitBrowser({ userAgent: ua }), false, `expected false for ${ua}`);
    }

    assert.equal(isWebKitBrowser(null), false);
    assert.equal(isWebKitBrowser({}), false);
});

function createMockStagingGpu({
    withWorkDone = true,
    rejectWorkDone = false,
    throwOnCreateBuffer = false,
    throwOnCopy = false,
} = {}) {
    const buffers = [];
    const copies = [];
    const submits = [];
    const writeTextureCalls = [];
    const workDoneResolvers = [];

    const device = {
        createBuffer(desc) {
            if (throwOnCreateBuffer) throw new RangeError('mappedAtCreation OOM');
            const backing = new ArrayBuffer(desc.size);
            const buf = {
                desc,
                backing,
                unmapped: false,
                destroyed: false,
                getMappedRange() {
                    return backing;
                },
                unmap() {
                    this.unmapped = true;
                },
                destroy() {
                    this.destroyed = true;
                },
            };
            buffers.push(buf);
            return buf;
        },
        createCommandEncoder() {
            const cmd = { tag: 'cmd', copies: [] };
            return {
                copyBufferToTexture(src, dst, size) {
                    if (throwOnCopy) throw new Error('mock copy failure');
                    const entry = { src, dst, size };
                    copies.push(entry);
                    cmd.copies.push(entry);
                },
                finish() {
                    return cmd;
                },
            };
        },
    };

    const queue = {
        submit(cmds) {
            submits.push(cmds);
        },
        writeTexture(dst, data, layout, size) {
            writeTextureCalls.push({ dst, data, layout, size });
        },
    };
    if (withWorkDone) {
        queue.onSubmittedWorkDone = () => new Promise((resolve, reject) => {
            workDoneResolvers.push(() => (rejectWorkDone ? reject(new Error('device lost')) : resolve()));
        });
    }

    return { device, queue, buffers, copies, submits, writeTextureCalls, workDoneResolvers };
}

test('queueWriteTextureStaged repacks unaligned rows with 256-byte stride and defers destroy until work done', async () => {
    const { device, queue, buffers, copies, submits, writeTextureCalls, workDoneResolvers } = createMockStagingGpu();
    const tex = { tag: 'glyph-atlas' };
    // 5x3 R8 upload starting at offset 2 with src stride 7 (2 padding bytes per row).
    const src = new Uint8Array([
        0xee, 0xee,
        1, 2, 3, 4, 5, 0xaa, 0xaa,
        6, 7, 8, 9, 10, 0xbb, 0xbb,
        11, 12, 13, 14, 15,
    ]);

    queueWriteTextureStaged(
        device, queue,
        tex, 0, 10, 20, 0, 'all',
        src,
        2, true, 7, false, 0,
        5, 7, 3, 256, 3, 2 * 7 + 5, 256 * 3,
        5, 3, 1,
    );

    assert.equal(writeTextureCalls.length, 0);
    assert.equal(buffers.length, 1);
    const buf = buffers[0];
    assert.deepEqual(buf.desc, { size: 768, usage: 0x0004, mappedAtCreation: true });
    assert.equal(buf.unmapped, true);
    assert.equal(buf.destroyed, false, 'staging buffer stays alive until submitted work completes');

    const bytes = new Uint8Array(buf.backing);
    assert.deepEqual(Array.from(bytes.subarray(0, 5)), [1, 2, 3, 4, 5]);
    assert.equal(bytes.subarray(5, 256).every((b) => b === 0), true);
    assert.deepEqual(Array.from(bytes.subarray(256, 261)), [6, 7, 8, 9, 10]);
    assert.equal(bytes.subarray(261, 512).every((b) => b === 0), true);
    assert.deepEqual(Array.from(bytes.subarray(512, 517)), [11, 12, 13, 14, 15]);
    assert.equal(bytes.subarray(517, 768).every((b) => b === 0), true);

    assert.equal(copies.length, 1);
    assert.deepEqual(copies[0].src, { buffer: buf, offset: 0, bytesPerRow: 256 });
    assert.equal('rowsPerImage' in copies[0].src, false);
    assert.deepEqual(copies[0].dst, { texture: tex, mipLevel: 0, origin: { x: 10, y: 20, z: 0 }, aspect: 'all' });
    assert.deepEqual(copies[0].size, { width: 5, height: 3, depthOrArrayLayers: 1 });
    assert.equal(submits.length, 1);
    assert.equal(submits[0].length, 1);

    assert.equal(workDoneResolvers.length, 1);
    workDoneResolvers[0]();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(buf.destroyed, true);
});

test('queueWriteTextureStaged handles aligned fast-path, single-row fast-path, multi-slice rowsPerImage, and fallback on error', async () => {
    // 1. Aligned multi-row fast path with tight last row (srcBpr === dstBpr === 256, rowBytes === 12).
    {
        const { device, queue, buffers, writeTextureCalls, workDoneResolvers } = createMockStagingGpu();
        const tex = { tag: 'aligned' };
        const src = new Uint8Array(4 + 256 + 12);
        src.fill(0x11, 4, 4 + 12);
        src.fill(0x22, 4 + 256, 4 + 256 + 12);

        queueWriteTextureStaged(
            device, queue,
            tex, 1, 0, 0, 0, 'all',
            src,
            4, true, 256, false, 0,
            12, 256, 2, 256, 2, 256 + 12, 512,
            3, 2, 1,
        );
        assert.equal(writeTextureCalls.length, 0);
        const bytes = new Uint8Array(buffers[0].backing);
        assert.equal(bytes.subarray(0, 12).every((b) => b === 0x11), true);
        assert.equal(bytes.subarray(256, 268).every((b) => b === 0x22), true);
        assert.equal(bytes.subarray(268, 512).every((b) => b === 0), true);
        workDoneResolvers[0]();
        await Promise.resolve();
    }

    // 2. Single-row fast path (heightInBlocks === 1, depth === 1).
    {
        const { device, queue, buffers, writeTextureCalls } = createMockStagingGpu({ withWorkDone: false });
        const tex = { tag: 'one-row' };
        const src = new Uint8Array([0, 0, 9, 8, 7, 6]);

        queueWriteTextureStaged(
            device, queue,
            tex, 0, 0, 0, 0, 'all',
            src,
            2, false, 0, false, 0,
            4, 4, 1, 256, 1, 4, 256,
            1, 1, 1,
        );
        assert.equal(writeTextureCalls.length, 0);
        const bytes = new Uint8Array(buffers[0].backing);
        assert.deepEqual(Array.from(bytes.subarray(0, 4)), [9, 8, 7, 6]);
        assert.equal(buffers[0].destroyed, true, 'immediate destroy fallback when onSubmittedWorkDone is absent');
    }

    // 3. Multi-slice upload with srcRpi > heightInBlocks sets rowsPerImage on copyBufferToTexture.
    {
        const { device, queue, buffers, copies, writeTextureCalls, workDoneResolvers } = createMockStagingGpu({ rejectWorkDone: true });
        const tex = { tag: 'array-tex' };
        // 2 slices, 2 block-rows per slice, rowBytes=4, srcBpr=8, srcRpi=3 -> slice stride 24.
        const src = new Uint8Array(24 + 8 + 4);
        src.set([1, 2, 3, 4], 0);
        src.set([5, 6, 7, 8], 8);
        src.set([9, 10, 11, 12], 24);
        src.set([13, 14, 15, 16], 32);

        queueWriteTextureStaged(
            device, queue,
            tex, 0, 0, 0, 1, 'all',
            src,
            0, true, 8, true, 3,
            4, 8, 3, 256, 2, 24 + 8 + 4, 256 * 2 * 2,
            1, 2, 2,
        );
        assert.equal(writeTextureCalls.length, 0);
        assert.deepEqual(copies[0].src, { buffer: buffers[0], offset: 0, bytesPerRow: 256, rowsPerImage: 2 });
        assert.deepEqual(copies[0].size, { width: 1, height: 2, depthOrArrayLayers: 2 });
        const bytes = new Uint8Array(buffers[0].backing);
        assert.deepEqual(Array.from(bytes.subarray(0, 4)), [1, 2, 3, 4]);
        assert.deepEqual(Array.from(bytes.subarray(256, 260)), [5, 6, 7, 8]);
        assert.deepEqual(Array.from(bytes.subarray(512, 516)), [9, 10, 11, 12]);
        assert.deepEqual(Array.from(bytes.subarray(768, 772)), [13, 14, 15, 16]);

        workDoneResolvers[0]();
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(buffers[0].destroyed, true, 'staging buffer still destroys when onSubmittedWorkDone rejects');
    }

    // 4. Mid-copy throw destroys staging buffer and falls back to queue.writeTexture with caller's original layout.
    {
        const { device, queue, buffers, submits, writeTextureCalls } = createMockStagingGpu({ throwOnCopy: true });
        const tex = { tag: 'err-tex' };
        const src = new Uint8Array([0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

        queueWriteTextureStaged(
            device, queue,
            tex, 1, 3, 4, 0, 'all',
            src,
            2, true, 6, false, 0,
            4, 6, 2, 256, 2, 10, 512,
            1, 2, 1,
        );
        assert.equal(buffers.length, 1);
        assert.equal(buffers[0].destroyed, true);
        assert.equal(submits.length, 0);
        assert.equal(writeTextureCalls.length, 1);
        assert.deepEqual(writeTextureCalls[0].dst, { texture: tex, mipLevel: 1, origin: { x: 3, y: 4, z: 0 }, aspect: 'all' });
        assert.equal(writeTextureCalls[0].data, src);
        assert.deepEqual(writeTextureCalls[0].layout, { offset: 2, bytesPerRow: 6 });
        assert.equal('rowsPerImage' in writeTextureCalls[0].layout, false);
        assert.deepEqual(writeTextureCalls[0].size, { width: 1, height: 2, depthOrArrayLayers: 1 });
    }

    // 5. createBuffer throwing RangeError (OOM on mappedAtCreation) falls back to queue.writeTexture without throwing.
    {
        const { device, queue, buffers, submits, writeTextureCalls } = createMockStagingGpu({ throwOnCreateBuffer: true });
        const tex = { tag: 'oom-tex' };
        const src = new Uint8Array([10, 20, 30, 40, 50, 60, 70, 80]);

        queueWriteTextureStaged(
            device, queue,
            tex, 0, 0, 0, 2, 'depth-only',
            src,
            4, false, 999, false, 888,
            4, 4, 1, 256, 1, 4, 256,
            1, 1, 1,
        );
        assert.equal(buffers.length, 0);
        assert.equal(submits.length, 0);
        assert.equal(writeTextureCalls.length, 1);
        assert.deepEqual(writeTextureCalls[0].dst, { texture: tex, mipLevel: 0, origin: { x: 0, y: 0, z: 2 }, aspect: 'depth-only' });
        assert.equal(writeTextureCalls[0].data, src);
        assert.deepEqual(writeTextureCalls[0].layout, { offset: 4 });
        assert.equal('bytesPerRow' in writeTextureCalls[0].layout, false);
        assert.equal('rowsPerImage' in writeTextureCalls[0].layout, false);
        assert.deepEqual(writeTextureCalls[0].size, { width: 1, height: 1, depthOrArrayLayers: 1 });
    }
});
