import assert from 'node:assert/strict';
import test from 'node:test';
import { beginReplay, canDivert, compilesAsync, divert, endReplay, settle } from './pipelines.js';

function withGlobals(overrides, fn) {
    const saved = new Map();
    for (const key of Object.keys(overrides)) {
        saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
        if (overrides[key] === undefined) {
            delete globalThis[key];
        } else {
            Object.defineProperty(globalThis, key, {
                value: overrides[key],
                configurable: true,
                writable: true,
            });
        }
    }
    try {
        return fn();
    } finally {
        for (const [key, desc] of saved) {
            if (desc === undefined) delete globalThis[key];
            else Object.defineProperty(globalThis, key, desc);
        }
    }
}

test('compilesAsync requires navigator.gpu.requestAdapter and GPUDevice.prototype.createRenderPipelineAsync', () => {
    class FakeGpuDevice {}
    FakeGpuDevice.prototype.createRenderPipelineAsync = () => Promise.resolve({});

    // Missing navigator.gpu (WebGL2-only or insecure origin): must wait for QUIET.
    withGlobals({ navigator: {}, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });
    withGlobals({ navigator: { gpu: null }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // Stub navigator.gpu without requestAdapter: cannot probe WebGPU.
    withGlobals({ navigator: { gpu: {} }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // navigator.gpu present, but WebGPU lacks createRenderPipelineAsync: must wait for QUIET.
    class SyncGpuDevice {}
    withGlobals({ navigator: { gpu: { requestAdapter: async () => ({}) } }, GPUDevice: SyncGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // Full WebGPU surface: safe to probe WebGPU early (adapter presence is checked asynchronously;
    // fallback to WebGL2 is still gated on QUIET in Rust).
    withGlobals({ navigator: { gpu: { requestAdapter: async () => ({}) } }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), true);
    });
    withGlobals({ navigator: { gpu: { requestAdapter: async () => null } }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), true);
    });
});

test('canDivert and divert/settle redirect createRenderPipeline to createRenderPipelineAsync', async () => {
    assert.equal(canDivert(null), false);
    assert.equal(canDivert({}), false);

    const asyncCalls = [];
    const syncCalls = [];
    class FakeGpuDevice {
        createShaderModule(desc) { return desc; }
        createRenderPipeline(desc) {
            syncCalls.push(desc);
            return { standIn: true };
        }
        createRenderPipelineAsync(desc) {
            asyncCalls.push(desc);
            return Promise.resolve({ asyncPipeline: desc.label });
        }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        assert.equal(canDivert(device), true);

        const diverted = divert(device);
        const first = device.createRenderPipeline({ label: 'uber' });
        const second = device.createRenderPipeline({ label: 'fill' });
        assert.equal(first, second);
        assert.equal(syncCalls.length, 1);
        assert.deepEqual(asyncCalls.map(d => d.label), ['uber', 'fill']);

        const settled = await settle(diverted);
        assert.deepEqual(settled, [{ asyncPipeline: 'uber' }, { asyncPipeline: 'fill' }]);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.equal(Object.hasOwn(device, 'createShaderModule'), false);
    });
});

test('beginReplay/endReplay returns cached shader modules, layouts, and async pipelines by descriptor key', async () => {
    const counts = { bgl: 0, layout: 0, shader: 0, syncPipe: 0, asyncPipe: 0 };
    class FakeGpuDevice {
        createBindGroupLayout(desc) {
            counts.bgl += 1;
            return { kind: 'bgl', id: counts.bgl, desc };
        }
        createPipelineLayout(desc) {
            counts.layout += 1;
            return { kind: 'layout', id: counts.layout, desc };
        }
        createShaderModule(desc) {
            counts.shader += 1;
            return { kind: 'shader', id: counts.shader, code: desc.code };
        }
        createRenderPipeline(desc) {
            counts.syncPipe += 1;
            return { kind: 'sync', id: counts.syncPipe, label: desc.label };
        }
        createRenderPipelineAsync(desc) {
            counts.asyncPipe += 1;
            return Promise.resolve({ kind: 'async', id: counts.asyncPipe, label: desc.label, format: desc.fragment?.targets?.[0]?.format });
        }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        const bglDesc = { entries: [{ binding: 0, visibility: 3, buffer: { type: 'uniform' } }] };
        const wgsl = '@vertex fn vs() -> @builtin(position) vec4f { return vec4f(); }';

        // Pass 1 (diverted)
        const diverted = divert(device);
        const bgl1 = device.createBindGroupLayout(bglDesc);
        const layout1 = device.createPipelineLayout({ bindGroupLayouts: [bgl1] });
        const mod1 = device.createShaderModule({ label: 'uber', code: wgsl });
        const fillDesc = {
            label: 'windfoil fill',
            layout: layout1,
            vertex: { module: mod1, entryPoint: 'vs_fill', buffers: [] },
            fragment: { module: mod1, entryPoint: 'fs_fill', targets: [{ format: 'r8unorm' }] },
        };
        const uberDesc = {
            label: 'uber',
            layout: layout1,
            vertex: { module: mod1, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod1, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        };
        device.createRenderPipeline(fillDesc);
        device.createRenderPipeline(uberDesc);

        const settled = await settle(diverted);
        assert.equal(counts.bgl, 1);
        assert.equal(counts.layout, 1);
        assert.equal(counts.shader, 2); // uber + stand-in
        assert.equal(counts.syncPipe, 1); // stand-in only
        assert.equal(counts.asyncPipe, 2);

        // Pass 2 (replay): exact identity reuse, even when queried in reverse order, with zero new GPU calls.
        assert.equal(beginReplay(diverted, settled), true);
        const bgl2 = device.createBindGroupLayout(bglDesc);
        const layout2 = device.createPipelineLayout({ bindGroupLayouts: [bgl2] });
        const mod2 = device.createShaderModule({ label: 'uber', code: wgsl });
        const replayedUber = device.createRenderPipeline({
            label: 'uber',
            layout: layout2,
            vertex: { module: mod2, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod2, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        });
        const replayedFill = device.createRenderPipeline({
            label: 'windfoil fill',
            layout: layout2,
            vertex: { module: mod2, entryPoint: 'vs_fill', buffers: [] },
            fragment: { module: mod2, entryPoint: 'fs_fill', targets: [{ format: 'r8unorm' }] },
        });
        assert.equal(bgl2, bgl1);
        assert.equal(layout2, layout1);
        assert.equal(mod2, mod1);
        assert.equal(replayedUber, settled[1]);
        assert.equal(replayedFill, settled[0]);
        assert.equal(counts.syncPipe, 1, 'replayed pipelines must not invoke synchronous createRenderPipeline');
        assert.equal(counts.shader, 2, 'replayed shader module must not invoke createShaderModule again');

        // Different target format falls through safely to synchronous prototype creation.
        const srgbPipe = device.createRenderPipeline({
            label: 'uber',
            layout: layout2,
            vertex: { module: mod2, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod2, entryPoint: 'fs', targets: [{ format: 'bgra8unorm-srgb' }] },
        });
        assert.equal(srgbPipe.kind, 'sync');
        assert.equal(counts.syncPipe, 2);

        endReplay(diverted);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.equal(Object.hasOwn(device, 'createShaderModule'), false);
        assert.equal(Object.hasOwn(device, 'createBindGroupLayout'), false);
        assert.equal(Object.hasOwn(device, 'createPipelineLayout'), false);
    });
});

test('beginReplay refuses partial/failed async compilations and leaves device unpatched', async () => {
    class FakeGpuDevice {
        createShaderModule(desc) { return { code: desc.code }; }
        createRenderPipeline() { return { standIn: true }; }
        createRenderPipelineAsync(desc) {
            return desc.label === 'broken' ? Promise.reject(new Error('compile error')) : Promise.resolve({ ok: true });
        }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        const diverted = divert(device);
        device.createRenderPipeline({ label: 'ok' });
        device.createRenderPipeline({ label: 'broken' });
        const settled = await settle(diverted);
        assert.deepEqual(settled, [{ ok: true }, null]);
        assert.equal(beginReplay(diverted, settled), false);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.equal(beginReplay(diverted, []), false);
    });
});
