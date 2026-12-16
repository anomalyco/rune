import assert from 'node:assert/strict';
import test from 'node:test';
import { canvasHiddenOrDetached, dispatchGpuFallback, dispatchPanic, disposeAllGpuWatches, hasNavigatorGpu, isChromiumBrowser, isSoftwareDevice, popScopes, probeWebGpuCanvas, pushScopes, restoreGpu, unconfigureWebGpuCanvas, watchGpu } from './health.js';

test('restoreGpu clears foreign onuncapturederror without duplicating watchGpu listeners', async () => {
    let resolveLost;
    const listeners = [];
    const device = {
        onuncapturederror: null,
        addEventListener(type, fn) {
            if (type === 'uncapturederror') listeners.push(fn);
        },
        lost: new Promise((resolve) => { resolveLost = resolve; }),
        dispatchUncaptured(error) {
            let prevented = false;
            const event = { error, preventDefault() { prevented = true; } };
            for (const fn of listeners) fn(event);
            if (typeof this.onuncapturederror === 'function') this.onuncapturederror(event);
            return prevented;
        },
    };

    const runeErrors = [];
    const runeLost = [];
    watchGpu(
        device,
        (kind, msg) => runeErrors.push([kind, msg]),
        (reason, msg) => runeLost.push([reason, msg]),
    );

    const foreignErrors = [];
    device.onuncapturederror = (event) => foreignErrors.push(event.error.message);

    // Restoring clears the foreign single-slot handler and adds no duplicate listener.
    restoreGpu(device);
    restoreGpu(device);
    assert.equal(device.onuncapturederror, null);
    assert.equal(listeners.length, 1);

    const err = new Error('validation failed');
    const prevented = device.dispatchUncaptured(err);
    assert.equal(prevented, true);
    assert.deepEqual(runeErrors, [['Error', 'validation failed']]);
    assert.deepEqual(foreignErrors, []);

    resolveLost({ reason: 'unknown', message: 'driver reset' });
    await device.lost;
    assert.deepEqual(runeLost, [['unknown', 'driver reset']]);
});

test('restoreGpu tolerates null or objects without onuncapturederror', () => {
    assert.doesNotThrow(() => restoreGpu(null));
    assert.doesNotThrow(() => restoreGpu({}));
});

test('isSoftwareDevice detects fallback flag and software rasterizer metadata', () => {
    assert.equal(isSoftwareDevice(null), false);
    assert.equal(isSoftwareDevice({}), false);
    assert.equal(isSoftwareDevice({ adapterInfo: { vendor: 'apple', architecture: 'metal-3', isFallbackAdapter: false } }), false);
    assert.equal(isSoftwareDevice({ adapterInfo: { isFallbackAdapter: true } }), true);
    assert.equal(isSoftwareDevice({ adapterInfo: { vendor: 'google', description: 'Google SwiftShader' } }), true);
    assert.equal(isSoftwareDevice({ adapterInfo: { architecture: 'llvmpipe' } }), true);
    assert.equal(isSoftwareDevice({ adapterInfo: { device: 'Mesa Lavapipe' } }), true);
    assert.equal(isSoftwareDevice({ adapterInfo: { description: 'Microsoft Basic Render Driver' } }), true);
});

test('dispatchGpuFallback emits bubbling cancelable runegpufallback CustomEvent and reports preventDefault', () => {
    const dispatched = [];
    const canvas = { dispatchEvent(ev) { dispatched.push(ev); return true; } };
    const prevented = dispatchGpuFallback(canvas, 'init', 'software/fallback GPU adapter rejected');
    assert.equal(prevented, false);
    assert.equal(dispatched.length, 1);
    assert.equal(dispatched[0].type, 'runegpufallback');
    assert.equal(dispatched[0].bubbles, true);
    assert.equal(dispatched[0].cancelable, true);
    assert.deepEqual(dispatched[0].detail, {
        stage: 'init',
        reason: 'software/fallback GPU adapter rejected',
    });

    const canceledCanvas = {
        dispatchEvent(ev) {
            ev.preventDefault();
            return !ev.defaultPrevented;
        },
    };
    assert.equal(dispatchGpuFallback(canceledCanvas, 'init', 'no adapter'), true);

    const preventOnlyCanvas = {
        dispatchEvent(ev) {
            ev.preventDefault();
        },
    };
    assert.equal(dispatchGpuFallback(preventOnlyCanvas, 'device_lost', 'lost'), true);

    assert.equal(dispatchGpuFallback(null, 'device_lost', 'lost'), false);
});

test('canvasHiddenOrDetached detects removed and display:none canvases while preserving visible ones', () => {
    assert.equal(canvasHiddenOrDetached(null), false);
    assert.equal(canvasHiddenOrDetached({ isConnected: true, getClientRects: () => [{ width: 320, height: 240 }] }), false);
    assert.equal(canvasHiddenOrDetached({ isConnected: true, getClientRects: () => [{ width: 0, height: 0 }] }), false);
    assert.equal(canvasHiddenOrDetached({ isConnected: false, getClientRects: () => [{ width: 320, height: 240 }] }), true);
    assert.equal(canvasHiddenOrDetached({ isConnected: true, getClientRects: () => [] }), true);
});

test('unconfigureWebGpuCanvas calls GPUCanvasContext.unconfigure and tolerates missing or throwing contexts', () => {
    assert.equal(unconfigureWebGpuCanvas(null), false);
    assert.equal(unconfigureWebGpuCanvas({}), false);
    assert.equal(unconfigureWebGpuCanvas({ getContext: () => null }), false);
    assert.equal(unconfigureWebGpuCanvas({ getContext: () => ({}) }), false);

    let unconfigured = 0;
    let requestedType = null;
    const canvas = {
        getContext(type) {
            requestedType = type;
            return {
                unconfigure() { unconfigured += 1; },
            };
        },
    };
    assert.equal(unconfigureWebGpuCanvas(canvas), true);
    assert.equal(requestedType, 'webgpu');
    assert.equal(unconfigured, 1);

    const throwingGet = { getContext() { throw new Error('boom'); } };
    assert.equal(unconfigureWebGpuCanvas(throwingGet), false);

    const throwingUnconfigure = {
        getContext: () => ({
            unconfigure() { throw new Error('invalid state'); },
        }),
    };
    assert.equal(unconfigureWebGpuCanvas(throwingUnconfigure), false);
});

test('dispatchPanic marks canvas with data-rune-panicked and emits bubbling cancelable runepanic CustomEvent', () => {
    const attrs = new Map();
    const dispatched = [];
    const canvas = {
        setAttribute(k, v) { attrs.set(k, v); },
        dispatchEvent(ev) { dispatched.push(ev); return true; },
    };

    const prevented = dispatchPanic(canvas, 'index out of bounds', 'src/view.rs:42:9', 'view', 'second');
    assert.equal(prevented, false);
    assert.equal(attrs.get('data-rune-panicked'), 'true');
    assert.equal(dispatched.length, 1);
    assert.equal(dispatched[0].type, 'runepanic');
    assert.equal(dispatched[0].bubbles, true);
    assert.equal(dispatched[0].cancelable, true);
    assert.deepEqual(dispatched[0].detail, {
        message: 'index out of bounds',
        location: 'src/view.rs:42:9',
        phase: 'view',
        island: 'second',
    });

    const canceledCanvas = {
        setAttribute() {},
        dispatchEvent(ev) {
            ev.preventDefault();
            return false;
        },
    };
    assert.equal(dispatchPanic(canceledCanvas, 'boom', null, 'handler'), true);

    const throwingCanvas = {
        setAttribute(k, v) { attrs.set(k, v); },
        dispatchEvent() { throw new Error('listener failed'); },
    };
    assert.doesNotThrow(() => {
        assert.equal(dispatchPanic(throwingCanvas, 'boom', null, 'update'), false);
    });
});

test('dispatchPanic falls back to window and documentElement when no canvas exists yet', () => {
    const origWindow = globalThis.window;
    const origDocument = globalThis.document;
    const docAttrs = new Map();
    const dispatched = [];
    globalThis.document = {
        documentElement: {
            setAttribute(k, v) { docAttrs.set(k, v); },
        },
    };
    globalThis.window = {
        dispatchEvent(ev) {
            dispatched.push(ev);
            return true;
        },
    };
    try {
        const prevented = dispatchPanic(null, 'startup boom', null, 'update');
        assert.equal(prevented, false);
        assert.equal(docAttrs.get('data-rune-panicked'), 'true');
        assert.equal(dispatched.length, 1);
        assert.equal(dispatched[0].type, 'runepanic');
        assert.deepEqual(dispatched[0].detail, {
            message: 'startup boom',
            location: null,
            phase: 'update',
            island: null,
        });

        // Unattributed panic when canvases already exist: dispatches on window with island: null
        // without marking documentElement when markDocument is false.
        docAttrs.clear();
        dispatched.length = 0;
        const preventedUpdate = dispatchPanic(null, 'update boom', null, 'update', null, false);
        assert.equal(preventedUpdate, false);
        assert.equal(docAttrs.has('data-rune-panicked'), false);
        assert.equal(dispatched.length, 1);
        assert.deepEqual(dispatched[0].detail, {
            message: 'update boom',
            location: null,
            phase: 'update',
            island: null,
        });
    } finally {
        if (origWindow === undefined) delete globalThis.window;
        else globalThis.window = origWindow;
        if (origDocument === undefined) delete globalThis.document;
        else globalThis.document = origDocument;
    }
});

test('hasNavigatorGpu respects globalThis.__runeForceWebGL override even when navigator.gpu exists', () => {
    const origNavDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const origForce = globalThis.__runeForceWebGL;
    Object.defineProperty(globalThis, 'navigator', {
        value: { gpu: {} },
        configurable: true,
        writable: true,
    });
    try {
        delete globalThis.__runeForceWebGL;
        assert.equal(hasNavigatorGpu(), true);

        globalThis.__runeForceWebGL = true;
        assert.equal(hasNavigatorGpu(), false);

        globalThis.__runeForceWebGL = false;
        assert.equal(hasNavigatorGpu(), true);

        Object.defineProperty(globalThis, 'navigator', {
            value: { gpu: null },
            configurable: true,
            writable: true,
        });
        assert.equal(hasNavigatorGpu(), false);
    } finally {
        if (origForce === undefined) delete globalThis.__runeForceWebGL;
        else globalThis.__runeForceWebGL = origForce;
        if (origNavDesc) Object.defineProperty(globalThis, 'navigator', origNavDesc);
        else delete globalThis.navigator;
    }
});

test('watchGpu notifies globalThis.__runeWebGpuReady and tolerates throwing hooks', async () => {
    const origReady = globalThis.__runeWebGpuReady;
    try {
        let readyCalls = 0;
        globalThis.__runeWebGpuReady = () => { readyCalls += 1; };

        const listeners = [];
        let resolveLost;
        const device = {
            addEventListener(type, fn) { if (type === 'uncapturederror') listeners.push(fn); },
            lost: new Promise((resolve) => { resolveLost = resolve; }),
        };
        watchGpu(device, () => {}, () => {});
        assert.equal(readyCalls, 1);
        assert.equal(listeners.length, 1);

        // A throwing loader hook must not break error/loss listener installation.
        globalThis.__runeWebGpuReady = () => { throw new Error('hook failed'); };
        const lostCalls = [];
        let resolveLost2;
        const device2 = {
            addEventListener() {},
            lost: new Promise((resolve) => { resolveLost2 = resolve; }),
        };
        assert.doesNotThrow(() => {
            watchGpu(device2, () => {}, (reason, msg) => lostCalls.push([reason, msg]));
        });
        resolveLost({ reason: 'destroyed', message: '' });
        resolveLost2({ reason: 'unknown', message: 'reset' });
        await device2.lost;
        assert.deepEqual(lostCalls, [['unknown', 'reset']]);
    } finally {
        if (origReady === undefined) delete globalThis.__runeWebGpuReady;
        else globalThis.__runeWebGpuReady = origReady;
    }
});

test('disposeAllGpuWatches removes uncapturederror listeners and mutes pending device.lost promises', async () => {
    const listeners = new Set();
    let resolveLost;
    const device = {
        addEventListener(type, fn) { if (type === 'uncapturederror') listeners.add(fn); },
        removeEventListener(type, fn) { if (type === 'uncapturederror') listeners.delete(fn); },
        lost: new Promise((resolve) => { resolveLost = resolve; }),
    };
    const errors = [];
    const lost = [];
    watchGpu(
        device,
        (kind, msg) => errors.push([kind, msg]),
        (reason, msg) => lost.push([reason, msg]),
        true,
    );
    assert.equal(listeners.size, 1);
    disposeAllGpuWatches();
    assert.equal(listeners.size, 0);
    // Repeated disposeAllGpuWatches is idempotent.
    disposeAllGpuWatches();

    resolveLost({ reason: 'destroyed', message: 'shutdown' });
    await device.lost;
    assert.deepEqual(errors, []);
    assert.deepEqual(lost, []);
});

test('watchGpu returns a per-watch disposer that detaches only that watch without disturbing siblings', async () => {
    disposeAllGpuWatches();
    const listeners = new Set();
    let resolveLost;
    const device = {
        addEventListener(type, fn) { if (type === 'uncapturederror') listeners.add(fn); },
        removeEventListener(type, fn) { if (type === 'uncapturederror') listeners.delete(fn); },
        lost: new Promise((resolve) => { resolveLost = resolve; }),
    };
    const errorsA = [];
    const lostA = [];
    const errorsB = [];
    const lostB = [];
    const disposeA = watchGpu(
        device,
        (kind, msg) => errorsA.push([kind, msg]),
        (reason, msg) => lostA.push([reason, msg]),
        true,
    );
    const disposeB = watchGpu(
        device,
        (kind, msg) => errorsB.push([kind, msg]),
        (reason, msg) => lostB.push([reason, msg]),
        true,
    );
    assert.equal(typeof disposeA, 'function');
    assert.equal(typeof disposeB, 'function');
    assert.equal(listeners.size, 2);

    // Disposing watch A removes only its listener; sibling watch B remains active.
    disposeA();
    // Repeated per-watch disposal is idempotent.
    disposeA();
    assert.equal(listeners.size, 1);

    for (const fn of listeners) {
        fn({
            preventDefault() {},
            error: { constructor: { name: 'GPUValidationError' }, message: 'sibling still live' },
        });
    }
    assert.deepEqual(errorsA, []);
    assert.deepEqual(errorsB, [['GPUValidationError', 'sibling still live']]);

    // Pending device.lost notifies only the remaining live sibling watch B.
    resolveLost({ reason: 'unknown', message: 'reset' });
    await device.lost;
    assert.deepEqual(lostA, []);
    assert.deepEqual(lostB, [['unknown', 'reset']]);

    // Global disposeAllGpuWatches cleans up the remaining watch B and stays idempotent.
    disposeAllGpuWatches();
    assert.equal(listeners.size, 0);
    disposeAllGpuWatches();
    disposeB();
});

function makeProbeHarness({ preferred = 'bgra8unorm', fail = () => null, maxTextureDimension2D } = {}) {
    const canvases = [];
    const configures = [];
    const viewCalls = [];
    const submits = [];
    let unconfigures = 0;
    let pushedScopes = 0;
    let poppedScopes = 0;
    let currentScopeError = null;
    const device = {
        limits: maxTextureDimension2D !== undefined ? { maxTextureDimension2D } : undefined,
        pushErrorScope() { pushedScopes += 1; },
        popErrorScope() {
            poppedScopes += 1;
            const err = currentScopeError;
            currentScopeError = null;
            return Promise.resolve(err);
        },
        createCommandEncoder() {
            return {
                beginRenderPass(desc) {
                    return { desc, end() {} };
                },
                finish() { return { kind: 'cmdbuf' }; },
            };
        },
        queue: {
            submit(bufs) { submits.push(bufs); },
        },
    };
    const ownerDocument = {
        createElement(tag) {
            assert.equal(tag, 'canvas');
            const canvas = {
                width: 0,
                height: 0,
                getContext(type) {
                    assert.equal(type, 'webgpu');
                    return {
                        configure(cfg) {
                            configures.push({ width: canvas.width, height: canvas.height, cfg });
                            const res = fail(cfg, canvas);
                            if (res instanceof Error) throw res;
                            currentScopeError = res ?? null;
                        },
                        getCurrentTexture() {
                            return {
                                createView(desc) {
                                    viewCalls.push(desc ?? null);
                                    return { kind: 'view', desc };
                                },
                            };
                        },
                        unconfigure() { unconfigures += 1; },
                    };
                },
            };
            canvases.push(canvas);
            return canvas;
        },
    };
    const sourceCanvas = {
        ownerDocument,
        getContext() { throw new Error('sourceCanvas.getContext must not be called during probe'); },
    };
    return {
        preferred,
        device,
        sourceCanvas,
        canvases,
        configures,
        viewCalls,
        submits,
        stats: () => ({ unconfigures, pushedScopes, poppedScopes }),
    };
}

function withNavigatorPreferred(preferred, fn) {
    const origNavDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', {
        value: { gpu: { getPreferredCanvasFormat: () => preferred } },
        configurable: true,
        writable: true,
    });
    return Promise.resolve().then(fn).finally(() => {
        if (origNavDesc) Object.defineProperty(globalThis, 'navigator', origNavDesc);
        else delete globalThis.navigator;
    });
}

test('probeWebGpuCanvas fast-path passes candidate 1 at target dimensions, unconfigures, and zeroes probe canvas', async () => {
    const h = makeProbeHarness();
    const res = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, 1600, 1000, true, false));
    assert.deepEqual(res, {
        ok: true,
        format: 'bgra8unorm',
        formatOverride: null,
        allowCopyUsage: true,
        error: null,
    });
    assert.equal(h.canvases.length, 1);
    assert.equal(h.configures.length, 1);
    assert.equal(h.configures[0].width, 1600);
    assert.equal(h.configures[0].height, 1000);
    assert.equal(h.canvases[0].width, 0);
    assert.equal(h.canvases[0].height, 0);
    assert.equal(h.configures[0].cfg.format, 'bgra8unorm');
    assert.equal(h.configures[0].cfg.usage, 0x10 | 0x01 | 0x02);
    assert.equal(h.configures[0].cfg.alphaMode, 'opaque');
    assert.equal('viewFormats' in h.configures[0].cfg, false);
    assert.deepEqual(h.viewCalls, [null]);
    assert.equal(h.submits.length, 1);
    assert.deepEqual(h.stats(), { unconfigures: 1, pushedScopes: 3, poppedScopes: 3 });
});

test('probeWebGpuCanvas negotiates fallback format and RENDER_ATTACHMENT-only usage when earlier candidates fail', async () => {
    class GPUValidationError { constructor(message) { this.message = message; } }

    // 1. bgra8unorm + COPY fails -> negotiates rgba8unorm + COPY (candidate 2).
    const hAlt = makeProbeHarness({
        fail: (cfg) => (cfg.format === 'bgra8unorm' ? new GPUValidationError('GOB mismatch') : null),
    });
    const resAlt = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(hAlt.device, hAlt.sourceCanvas, 1600, 1000, true, false));
    assert.deepEqual(resAlt, {
        ok: true,
        format: 'rgba8unorm',
        formatOverride: 'rgba8unorm',
        allowCopyUsage: true,
        error: null,
    });
    assert.equal(hAlt.canvases.length, 2);
    assert.deepEqual(hAlt.stats(), { unconfigures: 2, pushedScopes: 6, poppedScopes: 6 });

    // 2. COPY usages fail on both formats -> negotiates preferred + RENDER_ATTACHMENT-only (candidate 3).
    const hNoCopy = makeProbeHarness({
        fail: (cfg) => ((cfg.usage & (0x01 | 0x02)) !== 0 ? new GPUValidationError('copy usage rejected') : null),
    });
    const resNoCopy = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(hNoCopy.device, hNoCopy.sourceCanvas, 1600, 1000, true, false));
    assert.deepEqual(resNoCopy, {
        ok: true,
        format: 'bgra8unorm',
        formatOverride: null,
        allowCopyUsage: false,
        error: null,
    });
    assert.equal(hNoCopy.canvases.length, 3);
    assert.equal(hNoCopy.configures[2].cfg.usage, 0x10);
    assert.deepEqual(hNoCopy.stats(), { unconfigures: 3, pushedScopes: 9, poppedScopes: 9 });

    // 3. Only candidate 4 (alt format + RENDER_ATTACHMENT-only) passes.
    const hBoth = makeProbeHarness({
        fail: (cfg) => (
            cfg.format === 'bgra8unorm' || (cfg.usage & (0x01 | 0x02)) !== 0
                ? new GPUValidationError('ImportMemory failed')
                : null
        ),
    });
    const resBoth = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(hBoth.device, hBoth.sourceCanvas, 1600, 1000, true, false));
    assert.deepEqual(resBoth, {
        ok: true,
        format: 'rgba8unorm',
        formatOverride: 'rgba8unorm',
        allowCopyUsage: false,
        error: null,
    });
    assert.equal(hBoth.canvases.length, 4);
    assert.deepEqual(hBoth.stats(), { unconfigures: 4, pushedScopes: 12, poppedScopes: 12 });
});

test('probeWebGpuCanvas rejects when all 4 candidates fail while keeping scopes balanced and host canvas untouched', async () => {
    class GPUValidationError { constructor(message) { this.message = message; } }
    const h = makeProbeHarness({
        fail: () => new GPUValidationError('ImportMemory failed'),
    });
    const res = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, 1200, 900, true, false));
    assert.deepEqual(res, {
        ok: false,
        format: null,
        formatOverride: null,
        allowCopyUsage: false,
        error: 'GPUValidationError: ImportMemory failed',
    });
    assert.equal(h.canvases.length, 4);
    for (let i = 0; i < 4; i += 1) {
        assert.equal(h.configures[i].width, 1200);
        assert.equal(h.configures[i].height, 900);
        assert.equal(h.canvases[i].width, 0);
        assert.equal(h.canvases[i].height, 0);
    }
    assert.deepEqual(h.stats(), { unconfigures: 4, pushedScopes: 12, poppedScopes: 12 });
});

test('probeWebGpuCanvas matches NVIDIA/Vulkan GOB alignment: healthy viewports pass, misaligned viewports fail closed, invalid dims use 128x128 and clamp', async () => {
    class GPUValidationError { constructor(message) { this.message = message; } }
    const alignUp = (n, a) => Math.ceil(n / a) * a;
    const gobFail = (_cfg, canvas) => {
        const pitch = alignUp(canvas.width * 4, 64);
        const allocated = pitch * alignUp(canvas.height, 32);
        const required = pitch * alignUp(canvas.height, 128);
        return allocated < required
            ? new GPUValidationError(`ImportMemory failed: allocated ${allocated} < required ${required} for ${canvas.width}x${canvas.height}`)
            : null;
    };

    for (const [w, hDim] of [[1600, 1000], [1200, 880], [1200, 896], [1200, 1000], [1024, 768]]) {
        const h = makeProbeHarness({ fail: gobFail, maxTextureDimension2D: 8192 });
        const res = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, w, hDim, true, false));
        assert.equal(res.ok, true, `expected ${w}x${hDim} to succeed under GOB mock`);
        assert.equal(h.configures.length, 1);
        assert.equal(h.configures[0].width, w);
        assert.equal(h.configures[0].height, hDim);
        assert.equal(h.canvases[0].width, 0);
        assert.equal(h.canvases[0].height, 0);
        assert.deepEqual(h.stats(), { unconfigures: 1, pushedScopes: 3, poppedScopes: 3 });
    }

    for (const [w, hDim] of [[96, 260], [1200, 900], [1200, 968], [1280, 960], [1000, 800]]) {
        const h = makeProbeHarness({ fail: gobFail, maxTextureDimension2D: 8192 });
        const res = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, w, hDim, true, false));
        assert.equal(res.ok, false, `expected ${w}x${hDim} to fail closed under GOB mock`);
        assert.equal(h.configures.length, 4);
        for (let i = 0; i < 4; i += 1) {
            assert.equal(h.configures[i].width, w);
            assert.equal(h.configures[i].height, hDim);
            assert.equal(h.canvases[i].width, 0);
            assert.equal(h.canvases[i].height, 0);
        }
        assert.deepEqual(h.stats(), { unconfigures: 4, pushedScopes: 12, poppedScopes: 12 });
    }

    // Invalid / non-positive / NaN / omitted dimensions fall back to 128x128 (GOB-aligned).
    for (const [w, hDim] of [[0, 0], [-10, Number.NaN], [Number.POSITIVE_INFINITY, undefined], [undefined, undefined]]) {
        const h = makeProbeHarness({ fail: gobFail, maxTextureDimension2D: 8192 });
        const res = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, w, hDim, true, false));
        assert.equal(res.ok, true, `expected invalid (${w}, ${hDim}) to fall back to 128x128 and pass`);
        assert.equal(h.configures[0].width, 128);
        assert.equal(h.configures[0].height, 128);
        assert.equal(h.canvases[0].width, 0);
        assert.equal(h.canvases[0].height, 0);
    }

    // Fractional dimensions floor and oversized dimensions clamp to device.limits.maxTextureDimension2D.
    const hClamp = makeProbeHarness({ maxTextureDimension2D: 4096 });
    const resClamp = await withNavigatorPreferred('bgra8unorm', () => probeWebGpuCanvas(hClamp.device, hClamp.sourceCanvas, 16384.9, 1024.7, true, false));
    assert.equal(resClamp.ok, true);
    assert.equal(hClamp.configures[0].width, 4096);
    assert.equal(hClamp.configures[0].height, 1024);
    assert.equal(hClamp.canvases[0].width, 0);
    assert.equal(hClamp.canvases[0].height, 0);
});

test('probeWebGpuCanvas configures srgb viewFormats when srgbBlend is false and premultiplied alpha when transparent', async () => {
    const h = makeProbeHarness();
    const res = await withNavigatorPreferred('rgba8unorm', () => probeWebGpuCanvas(h.device, h.sourceCanvas, 1024, 768, false, true));
    assert.deepEqual(res, {
        ok: true,
        format: 'rgba8unorm',
        formatOverride: null,
        allowCopyUsage: true,
        error: null,
    });
    assert.equal(h.configures.length, 1);
    assert.equal(h.configures[0].width, 1024);
    assert.equal(h.configures[0].height, 768);
    assert.deepEqual(h.configures[0].cfg.viewFormats, ['rgba8unorm-srgb']);
    assert.equal(h.configures[0].cfg.alphaMode, 'premultiplied');
    assert.deepEqual(h.viewCalls, [{ format: 'rgba8unorm-srgb' }]);
});

test('probeWebGpuCanvas fails closed when device APIs, detached canvas creation, or webgpu context are unavailable', async () => {
    const untouchedHost = {
        getContext() { throw new Error('sourceCanvas.getContext must not be called'); },
    };

    // 1. Missing device error-scope / submission APIs -> ok: false (fail closed).
    const noDevice = await probeWebGpuCanvas(null, untouchedHost, 1600, 1000, true, false);
    assert.equal(noDevice.ok, false);
    assert.equal(noDevice.allowCopyUsage, false);
    assert.ok(noDevice.error);

    const partialDevice = await probeWebGpuCanvas({ pushErrorScope() {} }, untouchedHost, 1600, 1000, true, false);
    assert.equal(partialDevice.ok, false);
    assert.ok(partialDevice.error);

    // 2. Missing document.createElement (cannot create detached <canvas>) -> ok: false.
    const origDoc = globalThis.document;
    delete globalThis.document;
    try {
        const h = makeProbeHarness();
        const noDoc = await probeWebGpuCanvas(h.device, untouchedHost, 1600, 1000, true, false);
        assert.equal(noDoc.ok, false);
        assert.equal(noDoc.allowCopyUsage, false);
        assert.ok(noDoc.error);
    } finally {
        if (origDoc !== undefined) globalThis.document = origDoc;
    }

    // 3. Detached canvas returns null from getContext('webgpu') -> ok: false.
    const hNullCtx = makeProbeHarness();
    const createdNull = [];
    const nullCtxHost = {
        ownerDocument: {
            createElement() {
                const c = { width: 0, height: 0, getContext: () => null };
                createdNull.push(c);
                return c;
            },
        },
        getContext() { throw new Error('sourceCanvas.getContext must not be called'); },
    };
    const noCtx = await probeWebGpuCanvas(hNullCtx.device, nullCtxHost, 1600, 1000, true, false);
    assert.equal(noCtx.ok, false);
    assert.equal(noCtx.allowCopyUsage, false);
    assert.ok(noCtx.error);
    for (const c of createdNull) {
        assert.equal(c.width, 0);
        assert.equal(c.height, 0);
    }
});

test('isChromiumBrowser detects Blink/Chromium via userAgentData.brands and UA while excluding Safari, iOS WebKit, and Firefox', () => {
    // 1. userAgentData.brands takes precedence when populated (ignoring GREASE brands).
    assert.equal(isChromiumBrowser({
        userAgentData: {
            brands: [
                { brand: 'Not/A)Brand', version: '8' },
                { brand: 'Chromium', version: '131' },
                { brand: 'Google Chrome', version: '131' },
            ],
        },
        userAgent: '',
    }), true);
    assert.equal(isChromiumBrowser({
        userAgentData: {
            brands: [
                { brand: 'Not;A=Brand', version: '24' },
                { brand: 'Microsoft Edge', version: '131' },
                { brand: 'Chromium', version: '131' },
            ],
        },
        userAgent: '',
    }), true);
    assert.equal(isChromiumBrowser({
        userAgentData: {
            brands: [{ brand: 'HeadlessChrome', version: '131' }],
        },
        userAgent: '',
    }), true);
    // Non-Chromium userAgentData.brands rejects even if UA contains Chrome/.
    assert.equal(isChromiumBrowser({
        userAgentData: {
            brands: [{ brand: 'Not/A)Brand', version: '8' }, { brand: 'Firefox', version: '133' }],
        },
        userAgent: 'Mozilla/5.0 Chrome/131.0.0.0 Safari/537.36',
    }), false);

    // 2. Empty userAgentData.brands falls back to userAgent.
    assert.equal(isChromiumBrowser({
        userAgentData: { brands: [] },
        userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
    }), true);

    // 3. UA fallback: Chrome, Edge, Chromium, Electron -> true.
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
    }), true);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0',
    }), true);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) MyApp/1.0 Chrome/130.0.0.0 Electron/33.0.0 Safari/537.36',
    }), true);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Electron/33.0.0',
    }), true);

    // 4. Safari (macOS/iOS), iOS WebKit wrappers (CriOS, EdgiOS, FxiOS), and Firefox -> false.
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 EdgiOS/131.0.2903.51 Mobile/15E148 Safari/605.1.15',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/132.0 Mobile/15E148 Safari/605.1.15',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0',
    }), false);
    assert.equal(isChromiumBrowser({
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Chrome/131.0.0.0 Firefox/133.0',
    }), false);

    // 5. Missing/empty navigator -> false.
    assert.equal(isChromiumBrowser(null), false);
    assert.equal(isChromiumBrowser({}), false);
});

test('post-configure pushScopes/popScopes captures unscoped getCurrentTexture GPU errors while steady-state acquires make zero scope calls and route to uncapturederror', async () => {
    disposeAllGpuWatches();
    const errorScopeStack = [];
    const listeners = new Set();
    let pushCalls = 0;
    let popCalls = 0;

    const device = {
        addEventListener(type, fn) {
            if (type === 'uncapturederror') listeners.add(fn);
        },
        removeEventListener(type, fn) {
            if (type === 'uncapturederror') listeners.delete(fn);
        },
        lost: new Promise(() => {}),
        pushErrorScope(filter) {
            pushCalls += 1;
            errorScopeStack.push({ filter, error: null });
        },
        popErrorScope() {
            popCalls += 1;
            assert.ok(errorScopeStack.length > 0, 'popErrorScope must match a pushed LIFO scope');
            const scope = errorScopeStack.pop();
            return Promise.resolve(scope.error);
        },
    };

    const emitGpuError = (kind, filter, message) => {
        const error = { constructor: { name: kind }, message };
        for (let i = errorScopeStack.length - 1; i >= 0; i -= 1) {
            if (errorScopeStack[i].filter === filter) {
                if (!errorScopeStack[i].error) errorScopeStack[i].error = error;
                return;
            }
        }
        for (const fn of listeners) {
            fn({ error, preventDefault() {} });
        }
    };

    // Unscoped WebGpuSurface::get_current_texture() invokes context.getCurrentTexture() directly
    // without pushing or popping inner browser error scopes.
    const context = {
        getCurrentTexture(message) {
            emitGpuError('GPUInternalError', 'internal', message);
            return { label: 'swapchain-texture' };
        },
    };

    const uncaptured = [];
    const dispose = watchGpu(
        device,
        (kind, msg) => uncaptured.push([kind, msg]),
        () => {},
        false,
    );

    // 1. Post-configure acquire: caller wraps acquire in pushScopes/popScopes, which captures the
    // swapchain GPU error because getCurrentTexture() pushes zero shadowing inner scopes.
    pushScopes(device);
    context.getCurrentTexture('SharedImage GOB-alignment failure');
    const captured = await popScopes(device);
    assert.equal(pushCalls, 3);
    assert.equal(popCalls, 3);
    assert.equal(errorScopeStack.length, 0);
    assert.equal(captured, 'GPUInternalError: SharedImage GOB-alignment failure');
    assert.deepEqual(uncaptured, []);

    // 2. Steady-state acquire: zero scopes pushed or popped, and runtime swapchain errors route
    // directly to the device's uncapturederror listener.
    pushCalls = 0;
    popCalls = 0;
    context.getCurrentTexture('steady-state swapchain error');
    assert.equal(pushCalls, 0);
    assert.equal(popCalls, 0);
    assert.equal(errorScopeStack.length, 0);
    assert.deepEqual(uncaptured, [['GPUInternalError', 'steady-state swapchain error']]);

    dispose();
    disposeAllGpuWatches();
});