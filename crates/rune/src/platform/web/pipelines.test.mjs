import assert from 'node:assert/strict';
import test from 'node:test';
import {
    beginPartialReplay,
    beginRangeReplay,
    beginReplay,
    canDivert,
    compilesAsync,
    divert,
    endReplay,
    entriesCount,
    groupScopeOk,
    pauseReplay,
    popGroupScope,
    pushGroupScope,
    rangeReady,
    replayMissed,
    settle,
    settleGroupScopes,
    settleRange,
} from './pipelines.js';

async function withGlobals(overrides, fn) {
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
        return await fn();
    } finally {
        for (const [key, desc] of saved) {
            if (desc === undefined) delete globalThis[key];
            else Object.defineProperty(globalThis, key, desc);
        }
    }
}

test('compilesAsync requires navigator.gpu.requestAdapter and GPUDevice.prototype.createRenderPipelineAsync', async () => {
    class FakeGpuDevice {}
    FakeGpuDevice.prototype.createRenderPipelineAsync = () => Promise.resolve({});

    // Missing navigator.gpu (WebGL2-only or insecure origin): must wait for QUIET.
    await withGlobals({ navigator: {}, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });
    await withGlobals({ navigator: { gpu: null }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // Stub navigator.gpu without requestAdapter: cannot probe WebGPU.
    await withGlobals({ navigator: { gpu: {} }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // navigator.gpu present, but WebGPU lacks createRenderPipelineAsync: must wait for QUIET.
    class SyncGpuDevice {}
    await withGlobals({ navigator: { gpu: { requestAdapter: async () => ({}) } }, GPUDevice: SyncGpuDevice }, () => {
        assert.equal(compilesAsync(), false);
    });

    // Full WebGPU surface: safe to probe WebGPU early (adapter presence is checked asynchronously;
    // fallback to WebGL2 is still gated on QUIET in Rust).
    await withGlobals({ navigator: { gpu: { requestAdapter: async () => ({}) } }, GPUDevice: FakeGpuDevice }, () => {
        assert.equal(compilesAsync(), true);
    });
    await withGlobals({ navigator: { gpu: { requestAdapter: async () => null } }, GPUDevice: FakeGpuDevice }, () => {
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

test('beginReplay/endReplay returns cached shader modules, layouts, and async pipelines without unchecked sync fallback on miss', async () => {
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
        const standIn = device.createRenderPipeline(fillDesc);
        device.createRenderPipeline(uberDesc);

        const settled = await settle(diverted);
        // Verify withGlobals kept GPUDevice mocked across await settle.
        assert.equal(globalThis.GPUDevice, FakeGpuDevice);
        assert.equal(counts.bgl, 1);
        assert.equal(counts.layout, 1);
        assert.equal(counts.shader, 2); // uber + stand-in
        assert.equal(counts.syncPipe, 1); // stand-in only
        assert.equal(counts.asyncPipe, 2);

        // Pass 2 (replay): exact identity reuse, even when queried in reverse order, with zero new GPU calls.
        assert.equal(beginReplay(diverted, settled), true);
        assert.equal(replayMissed(diverted), false);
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
        assert.equal(replayMissed(diverted), false);
        assert.equal(counts.syncPipe, 1, 'replayed pipelines must not invoke synchronous createRenderPipeline');
        assert.equal(counts.shader, 2, 'replayed shader module must not invoke createShaderModule again');

        // Different target format misses replay: must NOT invoke synchronous createRenderPipeline;
        // returns stand-in and flags replayMissed so Rust evicts instead of caching unvalidated state.
        const missedPipe = device.createRenderPipeline({
            label: 'uber',
            layout: layout2,
            vertex: { module: mod2, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod2, entryPoint: 'fs', targets: [{ format: 'bgra8unorm-srgb' }] },
        });
        assert.equal(missedPipe, standIn);
        assert.equal(replayMissed(diverted), true);
        assert.equal(counts.syncPipe, 1, 'replay miss must not call synchronous createRenderPipeline');

        endReplay(diverted);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.equal(Object.hasOwn(device, 'createShaderModule'), false);
        assert.equal(Object.hasOwn(device, 'createBindGroupLayout'), false);
        assert.equal(Object.hasOwn(device, 'createPipelineLayout'), false);
    });
});

test('divert/settle and beginReplay/endReplay restore pre-existing own property descriptors on device', async () => {
    class FakeGpuDevice {
        createShaderModule(desc) { return { code: desc.code }; }
        createRenderPipeline(desc) { return { proto: true, label: desc.label }; }
        createRenderPipelineAsync(desc) { return Promise.resolve({ async: true, label: desc.label }); }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        const customCreatePipeline = function (desc) {
            return { customOwn: true, label: desc.label };
        };
        const customCreateShader = function (desc) {
            return { customShader: true, code: desc.code };
        };
        Object.defineProperty(device, 'createRenderPipeline', {
            value: customCreatePipeline,
            writable: true,
            enumerable: false,
            configurable: true,
        });
        Object.defineProperty(device, 'createShaderModule', {
            value: customCreateShader,
            writable: true,
            enumerable: true,
            configurable: true,
        });

        const diverted = divert(device);
        const mod = device.createShaderModule({ code: 'fn a() {}' });
        assert.equal(mod.customShader, true);
        const standIn = device.createRenderPipeline({ label: 'uber' });
        assert.equal(standIn.customOwn, true);

        const settled = await settle(diverted);
        const afterSettlePipe = Object.getOwnPropertyDescriptor(device, 'createRenderPipeline');
        const afterSettleShader = Object.getOwnPropertyDescriptor(device, 'createShaderModule');
        assert.equal(afterSettlePipe?.value, customCreatePipeline);
        assert.equal(afterSettlePipe?.enumerable, false);
        assert.equal(afterSettleShader?.value, customCreateShader);
        assert.equal(afterSettleShader?.enumerable, true);

        assert.equal(beginReplay(diverted, settled), true);
        assert.equal(device.createRenderPipeline({ label: 'uber' }), settled[0]);
        endReplay(diverted);

        const afterReplayPipe = Object.getOwnPropertyDescriptor(device, 'createRenderPipeline');
        const afterReplayShader = Object.getOwnPropertyDescriptor(device, 'createShaderModule');
        assert.equal(afterReplayPipe?.value, customCreatePipeline);
        assert.equal(afterReplayPipe?.enumerable, false);
        assert.equal(afterReplayShader?.value, customCreateShader);
        assert.equal(afterReplayShader?.enumerable, true);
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

test('Pass 2 replay yields directly usable async pipelines and preserves unhooked GPU resources without a 3rd Renderer::try_new', async () => {
    const counts = { buffer: 0, texture: 0, bindGroup: 0, syncPipe: 0, asyncPipe: 0 };
    class FakeGpuDevice {
        createBindGroupLayout(desc) { return { kind: 'bgl', desc }; }
        createPipelineLayout(desc) { return { kind: 'layout', desc }; }
        createShaderModule(desc) { return { kind: 'shader', code: desc.code }; }
        createBuffer(desc) { counts.buffer += 1; return { kind: 'buffer', id: counts.buffer, desc }; }
        createTexture(desc) { counts.texture += 1; return { kind: 'texture', id: counts.texture, desc }; }
        createBindGroup(desc) { counts.bindGroup += 1; return { kind: 'bg', id: counts.bindGroup, desc }; }
        createRenderPipeline(desc) {
            counts.syncPipe += 1;
            return { kind: 'standIn', label: desc.label };
        }
        createRenderPipelineAsync(desc) {
            counts.asyncPipe += 1;
            return Promise.resolve({ kind: 'async', id: counts.asyncPipe, label: desc.label });
        }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        const bglDesc = { entries: [{ binding: 0, visibility: 3, buffer: { type: 'uniform' } }] };
        const wgsl = '@vertex fn vs() -> @builtin(position) vec4f { return vec4f(); }';

        // Pass 1 (discovery scaffold, dropped before await)
        const diverted = divert(device);
        const bgl1 = device.createBindGroupLayout(bglDesc);
        const layout1 = device.createPipelineLayout({ bindGroupLayouts: [bgl1] });
        const mod1 = device.createShaderModule({ label: 'uber', code: wgsl });
        const uberDesc = {
            label: 'uber',
            layout: layout1,
            vertex: { module: mod1, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod1, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        };
        device.createRenderPipeline(uberDesc);
        const settled = await settle(diverted);

        // Pass 2 (directly returned live Renderer): reuses async pipeline + creates real buffers/textures/bind groups once.
        assert.equal(beginReplay(diverted, settled), true);
        const bgl2 = device.createBindGroupLayout(bglDesc);
        const layout2 = device.createPipelineLayout({ bindGroupLayouts: [bgl2] });
        const mod2 = device.createShaderModule({ label: 'uber', code: wgsl });
        const livePipeline = device.createRenderPipeline({
            label: 'uber',
            layout: layout2,
            vertex: { module: mod2, entryPoint: 'vs', buffers: [] },
            fragment: { module: mod2, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        });
        const globals = device.createBuffer({ label: 'globals', size: 256 });
        const atlas = device.createTexture({ label: 'atlas', size: [2048, 256] });
        const bindGroup = device.createBindGroup({ layout: bgl2, entries: [globals, atlas] });
        assert.equal(livePipeline, settled[0]);
        assert.equal(bgl2, bgl1);
        assert.equal(bindGroup.desc.layout, bgl1);
        assert.equal(counts.buffer, 1);
        assert.equal(counts.texture, 1);
        assert.equal(counts.bindGroup, 1);
        assert.equal(counts.syncPipe, 1);
        assert.equal(counts.asyncPipe, 1);
        assert.equal(replayMissed(diverted), false);

        endReplay(diverted);
        assert.equal(replayMissed(diverted), false);
        assert.equal(diverted.bgls.size, 0);
        assert.equal(diverted.layouts.size, 0);
        assert.equal(diverted.modules.size, 0);
        assert.equal(diverted.entries.length, 0);
        assert.equal(diverted.standIn, null);
    });
});

test('beginPartialReplay isolates optional effect failures while replaying core and healthy optional pipelines', async () => {
    const counts = { syncPipe: 0, asyncPipe: 0 };
    class FakeGpuDevice {
        createBindGroupLayout(desc) { return { kind: 'bgl', desc }; }
        createPipelineLayout(desc) { return { kind: 'layout', desc }; }
        createShaderModule(desc) { return { kind: 'shader', code: desc.code }; }
        createRenderPipeline(desc) {
            counts.syncPipe += 1;
            return { kind: 'standIn', label: desc.label };
        }
        createRenderPipelineAsync(desc) {
            counts.asyncPipe += 1;
            if (desc.label === 'blur atlas pass') {
                return Promise.reject(new Error('driver rejected optional blur atlas'));
            }
            return Promise.resolve({ kind: 'async', label: desc.label });
        }
    }

    await withGlobals({ GPUDevice: FakeGpuDevice }, async () => {
        const device = new FakeGpuDevice();
        const diverted = divert(device);
        const mod = device.createShaderModule({ label: 'shared', code: 'fn x() {}' });
        const desc = (label) => ({
            label,
            layout: 'auto',
            vertex: { module: mod, entryPoint: 'vs' },
            fragment: { module: mod, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        });
        device.createRenderPipeline(desc('uber'));
        const coreEnd = entriesCount(diverted);
        device.createRenderPipeline(desc('compact glyph'));
        const compactEnd = entriesCount(diverted);
        device.createRenderPipeline(desc('blur atlas pass'));
        const blurEnd = entriesCount(diverted);

        const settled = await settle(diverted);
        assert.equal(coreEnd, 1);
        assert.equal(compactEnd, 2);
        assert.equal(blurEnd, 3);
        assert.equal(rangeReady(diverted, settled, 0, coreEnd), true);
        assert.equal(rangeReady(diverted, settled, coreEnd, compactEnd), true);
        assert.equal(rangeReady(diverted, settled, compactEnd, blurEnd), false);
        assert.equal(rangeReady(diverted, settled, compactEnd, compactEnd), true);

        // Full beginReplay rejects because an optional pipeline failed, whereas beginPartialReplay
        // succeeds for core + healthy optional ranges.
        assert.equal(beginReplay(diverted, settled), false);
        assert.equal(beginPartialReplay(diverted, settled, coreEnd), true);
        assert.equal(device.createRenderPipeline(desc('uber')), settled[0]);
        assert.equal(device.createRenderPipeline(desc('compact glyph')), settled[1]);
        assert.equal(replayMissed(diverted), false);
        assert.equal(counts.syncPipe, 1);

        // Replaying the failed optional descriptor still trips replayMissed instead of falling back synchronously.
        device.createRenderPipeline(desc('blur atlas pass'));
        assert.equal(replayMissed(diverted), true);
        assert.equal(counts.syncPipe, 1);
        endReplay(diverted);
    });
});

test('pushGroupScope/popGroupScope isolates optional group validation errors per group', async () => {
    class ScopedGpuDevice {
        constructor() {
            this.stack = [];
            this.pendingError = null;
        }
        pushErrorScope(filter) {
            this.stack.push({ filter, error: null });
        }
        recordValidationError(message) {
            for (let i = this.stack.length - 1; i >= 0; i--) {
                if (this.stack[i].filter === 'validation' && !this.stack[i].error) {
                    this.stack[i].error = { message };
                    return;
                }
            }
            this.pendingError = message;
        }
        popErrorScope() {
            const top = this.stack.pop();
            return Promise.resolve(top ? top.error : null);
        }
        createRenderPipeline() { return { standIn: true }; }
        createRenderPipelineAsync(desc) { return Promise.resolve({ async: desc.label }); }
    }

    await withGlobals({ GPUDevice: ScopedGpuDevice }, async () => {
        const device = new ScopedGpuDevice();
        const diverted = divert(device);

        const pushedOk = pushGroupScope(device);
        assert.equal(pushedOk, true);
        const okScopeIdx = popGroupScope(diverted, pushedOk);

        const pushedBad = pushGroupScope(device);
        assert.equal(pushedBad, true);
        device.recordValidationError('invalid optional shader module');
        const badScopeIdx = popGroupScope(diverted, pushedBad);

        assert.equal(device.stack.length, 0);
        assert.equal(device.pendingError, null);
        const settledScopes = await settleGroupScopes(diverted);
        assert.equal(groupScopeOk(settledScopes, okScopeIdx), true);
        assert.equal(groupScopeOk(settledScopes, badScopeIdx), false);
        assert.equal(groupScopeOk(settledScopes, -1), true);
        endReplay(diverted);
        assert.equal(diverted.groupScopes.length, 0);
    });
});

function deferred() {
    let resolve;
    let reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

test('two-phase core-first handover: zero effects start before core+compact unhook, device stays unhooked mid-flight, and groups replay independently via settleRange', async () => {
    const started = [];
    const syncCalls = [];
    const gates = new Map();

    class DeferredScopedGpuDevice {
        constructor() {
            this.stack = [];
            this.pendingError = null;
        }
        pushErrorScope(filter) {
            this.stack.push({ filter, error: null });
        }
        recordValidationError(message) {
            for (let i = this.stack.length - 1; i >= 0; i--) {
                if (this.stack[i].filter === 'validation' && !this.stack[i].error) {
                    this.stack[i].error = { message };
                    return;
                }
            }
            this.pendingError = message;
        }
        popErrorScope() {
            const top = this.stack.pop();
            return Promise.resolve(top ? top.error : null);
        }
        createBindGroupLayout(desc) { return { kind: 'bgl', desc }; }
        createPipelineLayout(desc) { return { kind: 'layout', desc }; }
        createShaderModule(desc) { return { kind: 'shader', code: desc.code }; }
        createRenderPipeline(desc) {
            syncCalls.push(desc.label ?? 'standIn');
            return { kind: 'realSync', label: desc.label ?? 'standIn' };
        }
        createRenderPipelineAsync(desc) {
            started.push(desc.label);
            const gate = deferred();
            gates.set(desc.label, gate);
            return gate.promise;
        }
    }

    await withGlobals({ GPUDevice: DeferredScopedGpuDevice }, async () => {
        const device = new DeferredScopedGpuDevice();
        const mod = device.createShaderModule({ label: 'shared', code: 'fn x() {}' });
        const bgl = device.createBindGroupLayout({ entries: [{ binding: 0 }] });
        const layout = device.createPipelineLayout({ label: 'uber', bindGroupLayouts: [bgl] });
        const mkDesc = (label, format = 'bgra8unorm') => ({
            label,
            layout,
            vertex: { module: mod, entryPoint: 'vs' },
            fragment: { module: mod, entryPoint: 'fs', targets: [{ format }] },
        });

        // --- Phase 1 (blocks handover): ONLY core + compact ---
        const phase1 = divert(device);
        const mod1 = device.createShaderModule({ label: 'uber', code: 'fn uber() {}' });
        const bgl1 = device.createBindGroupLayout({ entries: [{ binding: 0, visibility: 3 }] });
        const layout1 = device.createPipelineLayout({ label: 'uber', bindGroupLayouts: [bgl1] });
        const coreDesc = {
            label: 'core uber',
            layout: layout1,
            vertex: { module: mod1, entryPoint: 'vs' },
            fragment: { module: mod1, entryPoint: 'fs', targets: [{ format: 'bgra8unorm' }] },
        };
        const compactDesc = {
            label: 'compact glyph',
            layout: layout1,
            vertex: { module: mod1, entryPoint: 'vs_g' },
            fragment: { module: mod1, entryPoint: 'fs_g', targets: [{ format: 'bgra8unorm' }] },
        };

        device.createRenderPipeline(coreDesc);
        const coreEnd = entriesCount(phase1);
        const pushedCompact = pushGroupScope(device);
        device.createRenderPipeline(compactDesc);
        const compactScope = popGroupScope(phase1, pushedCompact);
        const compactEnd = entriesCount(phase1);

        // (a) Zero effect compiles started during Phase 1; settle() unhooks device synchronously before await.
        assert.deepEqual(started, ['core uber', 'compact glyph']);
        const phase1Promise = settle(phase1);
        const phase1ScopesPromise = settleGroupScopes(phase1);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);

        gates.get('core uber').resolve({ kind: 'async', label: 'core uber' });
        gates.get('compact glyph').resolve({ kind: 'async', label: 'compact glyph' });
        const [p1Pipes, p1Scopes] = await Promise.all([phase1Promise, phase1ScopesPromise]);
        assert.equal(groupScopeOk(p1Scopes, compactScope), true);
        assert.equal(rangeReady(phase1, p1Pipes, coreEnd, compactEnd), true);
        assert.equal(beginPartialReplay(phase1, p1Pipes, coreEnd), true);
        assert.equal(device.createRenderPipeline(coreDesc), p1Pipes[0]);
        assert.equal(device.createRenderPipeline(compactDesc), p1Pipes[1]);
        assert.equal(replayMissed(phase1), false);
        endReplay(phase1);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);

        // --- Phase 2 (detached post-handover): optional effect groups ---
        const phase2 = divert(device);
        const isoDesc = { ...coreDesc, label: 'isolation rgba16f', fragment: { module: mod1, entryPoint: 'fs', targets: [{ format: 'rgba16float' }] } };
        const backdropDesc = { ...coreDesc, label: 'backdrop blur down' };
        const badScopeDesc = { ...coreDesc, label: 'blur atlas broken scope' };
        const slowLayerBlurDesc = { ...coreDesc, label: 'layer blur slow' };

        const isoStart = entriesCount(phase2);
        const isoPushed = pushGroupScope(device);
        device.createRenderPipeline(isoDesc);
        const isoScope = popGroupScope(phase2, isoPushed);
        const isoEnd = entriesCount(phase2);

        const bdStart = entriesCount(phase2);
        const bdPushed = pushGroupScope(device);
        device.createRenderPipeline(backdropDesc);
        const bdScope = popGroupScope(phase2, bdPushed);
        const bdEnd = entriesCount(phase2);

        const badStart = entriesCount(phase2);
        const badPushed = pushGroupScope(device);
        device.createRenderPipeline(badScopeDesc);
        device.recordValidationError('driver rejected blur atlas shader');
        const badScope = popGroupScope(phase2, badPushed);
        const badEnd = entriesCount(phase2);

        const lbStart = entriesCount(phase2);
        const lbPushed = pushGroupScope(device);
        device.createRenderPipeline(slowLayerBlurDesc);
        const lbScope = popGroupScope(phase2, lbPushed);
        const lbEnd = entriesCount(phase2);

        // Unhook device synchronously BEFORE awaiting any group.
        settle(phase2);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.equal(Object.hasOwn(device, 'createShaderModule'), false);
        assert.equal(device.pendingError, null);

        const isoRangePromise = settleRange(phase2, isoStart, isoEnd, isoScope);
        const bdRangePromise = settleRange(phase2, bdStart, bdEnd, bdScope);
        const badRangePromise = settleRange(phase2, badStart, badEnd, badScope);
        const lbRangePromise = settleRange(phase2, lbStart, lbEnd, lbScope);

        // (b) While all Phase-2 effect compiles are still pending, a mid-flight Frame-1 draw hits
        // the real `device.createRenderPipeline` directly (not diverted / not stand-in).
        const syncBefore = syncCalls.length;
        const frame1Pipe = device.createRenderPipeline(mkDesc('frame1 ad-hoc'));
        assert.equal(frame1Pipe.kind, 'realSync');
        assert.equal(frame1Pipe.label, 'frame1 ad-hoc');
        assert.equal(syncCalls.length, syncBefore + 1);

        // (c) Resolve BACKDROP_BLUR first while ISOLATION and LAYER_BLUR are still pending!
        const asyncBackdrop = { kind: 'async', label: 'backdrop blur down' };
        gates.get('backdrop blur down').resolve(asyncBackdrop);
        const bdResolved = await bdRangePromise;
        assert.deepEqual(bdResolved, [asyncBackdrop]);
        assert.equal(beginRangeReplay(phase2, bdResolved, bdStart, bdEnd), true);
        assert.equal(device.createRenderPipeline(backdropDesc), asyncBackdrop);
        assert.equal(replayMissed(phase2), false);
        pauseReplay(phase2);
        // Device is unhooked again immediately after pauseReplay while sibling maps stay intact.
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
        assert.ok(phase2.entries.length > 0);

        // Failed error-scope group resolves to null even when its pipeline promise resolves.
        gates.get('blur atlas broken scope').resolve({ kind: 'async', label: 'blur atlas broken scope' });
        assert.equal(await badRangePromise, null);

        // Resolve ISOLATION and LAYER_BLUR independently and replay each cleanly.
        const asyncIso = { kind: 'async', label: 'isolation rgba16f' };
        gates.get('isolation rgba16f').resolve(asyncIso);
        const isoResolved = await isoRangePromise;
        assert.deepEqual(isoResolved, [asyncIso]);
        assert.equal(beginRangeReplay(phase2, isoResolved, isoStart, isoEnd), true);
        assert.equal(device.createRenderPipeline(isoDesc), asyncIso);
        assert.equal(replayMissed(phase2), false);
        pauseReplay(phase2);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);

        const asyncLb = { kind: 'async', label: 'layer blur slow' };
        gates.get('layer blur slow').resolve(asyncLb);
        const lbResolved = await lbRangePromise;
        assert.deepEqual(lbResolved, [asyncLb]);
        assert.equal(beginRangeReplay(phase2, lbResolved, lbStart, lbEnd), true);
        assert.equal(device.createRenderPipeline(slowLayerBlurDesc), asyncLb);
        assert.equal(replayMissed(phase2), false);
        pauseReplay(phase2);

        // Final cleanup clears all transient Pass-1 maps.
        endReplay(phase2);
        assert.equal(phase2.entries.length, 0);
        assert.equal(phase2.started.length, 0);
        assert.equal(phase2.groupScopes.length, 0);
        assert.equal(phase2.modules.size, 0);
        assert.equal(Object.hasOwn(device, 'createRenderPipeline'), false);
    });
});
