import assert from 'node:assert/strict';
import test from 'node:test';
import { canvasHiddenOrDetached, dispatchGpuFallback, dispatchPanic, disposeAllGpuWatches, hasNavigatorGpu, isSoftwareDevice, restoreGpu, unconfigureWebGpuCanvas, watchGpu } from './health.js';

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
