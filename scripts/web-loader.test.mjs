import assert from 'node:assert/strict';
import test from 'node:test';

const LOADER_URL = new URL('./web-loader.mjs', import.meta.url);
import {
    DEFAULT_WASM_FEATURES,
    FALLBACK_ATTEMPTED_KEY,
    FALLBACK_STORAGE_KEY,
    FORCE_WEBGL_GLOBAL,
    LAST_VARIANT_STORAGE_KEY,
    MVP_WASM_BYTES,
    WASM_FEATURE_PROBES,
    WEBGPU_READY_GLOBAL,
    WasmUnsupportedError,
    attachInitFallbackReload,
    bootRune,
    checkWasmSupport,
    predictGpuVariant,
    safeLocalStorage,
    selectGpuVariant,
    variantPaths,
} from './web-loader.mjs';

function makeMemoryStorage(initial = {}) {
    const map = new Map(Object.entries(initial));
    return {
        getItem: (key) => (map.has(key) ? map.get(key) : null),
        setItem: (key, value) => { map.set(key, String(value)); },
        removeItem: (key) => { map.delete(key); },
        snapshot: () => Object.fromEntries(map),
    };
}

function makeEventTarget() {
    const listeners = new Map();
    return {
        addEventListener(type, fn) {
            const list = listeners.get(type) ?? [];
            list.push(fn);
            listeners.set(type, list);
        },
        removeEventListener(type, fn) {
            const list = listeners.get(type);
            if (!list) return;
            const idx = list.indexOf(fn);
            if (idx >= 0) list.splice(idx, 1);
        },
        dispatch(type, detail) {
            let prevented = false;
            const event = {
                type,
                detail,
                preventDefault() { prevented = true; },
            };
            for (const fn of [...(listeners.get(type) ?? [])]) {
                fn(event);
            }
            return { prevented };
        },
        count(type) {
            return (listeners.get(type) ?? []).length;
        },
    };
}

test('selectGpuVariant picks slim webgpu when navigator.gpu.requestAdapter resolves an adapter', async () => {
    let adapterRequests = 0;
    const result = await selectGpuVariant({
        navigator: {
            gpu: {
                async requestAdapter() {
                    adapterRequests += 1;
                    return { info: { vendor: 'test' } };
                },
            },
        },
        search: '',
        storage: makeMemoryStorage(),
    });
    assert.equal(result.variant, 'webgpu');
    assert.equal(result.reason, 'webgpu-adapter');
    assert.equal(adapterRequests, 1);
});

test('selectGpuVariant picks webgl when navigator.gpu is absent', async () => {
    for (const nav of [undefined, null, {}, { gpu: null }, { gpu: {} }]) {
        const result = await selectGpuVariant({
            navigator: nav,
            search: '',
            storage: makeMemoryStorage(),
        });
        assert.equal(result.variant, 'webgl');
        assert.equal(result.reason, 'no-navigator-gpu');
    }
});

test('selectGpuVariant picks webgl when requestAdapter returns null or undefined', async () => {
    for (const value of [null, undefined]) {
        const result = await selectGpuVariant({
            navigator: { gpu: { async requestAdapter() { return value; } } },
            search: '',
            storage: makeMemoryStorage(),
        });
        assert.equal(result.variant, 'webgl');
        assert.equal(result.reason, 'no-adapter');
    }
});

test('selectGpuVariant picks webgl when requestAdapter throws synchronously or rejects', async () => {
    const syncThrow = await selectGpuVariant({
        navigator: {
            gpu: {
                requestAdapter() {
                    throw new Error('WebGPU blocked by policy');
                },
            },
        },
        search: '',
        storage: makeMemoryStorage(),
    });
    assert.equal(syncThrow.variant, 'webgl');
    assert.equal(syncThrow.reason, 'adapter-error');
    assert.match(String(syncThrow.error), /blocked by policy/);

    const asyncReject = await selectGpuVariant({
        navigator: {
            gpu: {
                async requestAdapter() {
                    throw new Error('adapter request denied');
                },
            },
        },
        search: '',
        storage: makeMemoryStorage(),
    });
    assert.equal(asyncReject.variant, 'webgl');
    assert.equal(asyncReject.reason, 'adapter-error');
    assert.match(String(asyncReject.error), /request denied/);
});

test('selectGpuVariant honors ?renderer=webgl, ?renderer=webgl2, and ?renderer=webgpu overrides without probing', async () => {
    let probed = false;
    const nav = {
        gpu: {
            async requestAdapter() {
                probed = true;
                return { adapter: true };
            },
        },
    };

    for (const search of ['?renderer=webgl', '?renderer=webgl2', '?foo=1&renderer=WebGL']) {
        const result = await selectGpuVariant({ navigator: nav, search, storage: makeMemoryStorage() });
        assert.equal(result.variant, 'webgl');
        assert.equal(result.reason, 'query-override');
    }
    assert.equal(probed, false, '?renderer=webgl must skip navigator.gpu.requestAdapter()');

    const forcedGpu = await selectGpuVariant({
        navigator: {},
        search: '?renderer=webgpu',
        storage: makeMemoryStorage(),
    });
    assert.equal(forcedGpu.variant, 'webgpu');
    assert.equal(forcedGpu.reason, 'query-override');

    // Unknown renderer values fall back to normal feature probing.
    const unknown = await selectGpuVariant({
        navigator: nav,
        search: '?renderer=unknown',
        storage: makeMemoryStorage(),
    });
    assert.equal(unknown.variant, 'webgpu');
    assert.equal(unknown.reason, 'webgpu-adapter');
    assert.equal(probed, true);
});

test('bootRune fetches only the slim WebGPU bundle in the happy path and only WebGL2 when unavailable', async () => {
    const imported = [];
    const initArgs = [];
    const mockImport = async (specifier) => {
        imported.push(specifier);
        return { default: async (arg) => { initArgs.push(arg); } };
    };

    const webgpuBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        importModule: mockImport,
    });
    assert.equal(webgpuBoot.variant, 'webgpu');
    assert.deepEqual(imported, ['./app.js']);
    assert.deepEqual(initArgs, [undefined]);

    imported.length = 0;
    initArgs.length = 0;

    const webglBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return null; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        importModule: mockImport,
    });
    assert.equal(webglBoot.variant, 'webgl');
    assert.deepEqual(imported, ['./app-webgl.js']);
    assert.deepEqual(initArgs, [undefined]);

    imported.length = 0;
    initArgs.length = 0;

    const watchBoot = await bootRune({
        navigator: {},
        search: '?renderer=webgl',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        cacheBust: 12345,
        importModule: mockImport,
    });
    assert.equal(watchBoot.variant, 'webgl');
    assert.deepEqual(imported, ['./app-webgl.js?v=12345']);
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./app-webgl_bg.wasm?v=12345', LOADER_URL).href }]);
});

test('bootRune falls back gracefully to WebGL2 when auto-selected WebGPU load or init fails', async () => {
    const imported = [];
    const target = makeEventTarget();
    const res = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: target,
        importModule: async (specifier) => {
            imported.push(specifier);
            if (specifier === './app.js') {
                return { default: async () => { throw new Error('webgpu wasm init failed'); } };
            }
            return { default: async () => {} };
        },
    });
    assert.equal(res.variant, 'webgl');
    assert.equal(res.reason, 'webgpu-init-error');
    assert.deepEqual(imported, ['./app.js', './app-webgl.js']);
    assert.equal(target.count('runegpufallback'), 0, 'WebGPU fallback listener must be detached before booting WebGL2');

    // Explicit ?renderer=webgpu does not silently swallow init errors by falling back to WebGL2.
    await assert.rejects(
        () => bootRune({
            navigator: {},
            search: '?renderer=webgpu',
            storage: makeMemoryStorage(),
            eventTarget: makeEventTarget(),
            importModule: async () => ({ default: async () => { throw new Error('forced webgpu failed'); } }),
        }),
        /forced webgpu failed/,
    );
});

test('runegpufallback at init triggers a one-shot sessionStorage reload into WebGL2 without looping', async () => {
    const storage = makeMemoryStorage();
    const target = makeEventTarget();
    let reloads = 0;
    const loc = { reload() { reloads += 1; } };

    const detach = attachInitFallbackReload({ eventTarget: target, location: loc, storage });

    // Non-init stages must not trigger a reload.
    const lost = target.dispatch('runegpufallback', { stage: 'device_lost', reason: 'lost' });
    assert.equal(lost.prevented, false);
    assert.equal(reloads, 0);

    // First init fallback sets the one-shot marker, suppresses the default overlay, and reloads.
    const init = target.dispatch('runegpufallback', { stage: 'init', reason: 'software adapter' });
    assert.equal(init.prevented, true);
    assert.equal(reloads, 1);
    assert.equal(storage.getItem(FALLBACK_STORAGE_KEY), '1');
    assert.equal(storage.getItem(FALLBACK_ATTEMPTED_KEY), '1');

    // Second init fallback in the same session must not loop.
    const second = target.dispatch('runegpufallback', { stage: 'init', reason: 'again' });
    assert.equal(second.prevented, false);
    assert.equal(reloads, 1);
    detach();

    // Next page load consumes the one-shot flag and picks WebGL2 directly without probing WebGPU.
    let probed = false;
    const next = await selectGpuVariant({
        navigator: { gpu: { async requestAdapter() { probed = true; return {}; } } },
        search: '',
        storage,
    });
    assert.equal(next.variant, 'webgl');
    assert.equal(next.reason, 'fallback-reload');
    assert.equal(probed, false);
    assert.equal(storage.getItem(FALLBACK_STORAGE_KEY), null);
});

test('variantPaths formats baseUrl, cacheBust, and versions cleanly with cacheBust precedence', () => {
    assert.deepEqual(variantPaths('webgpu'), {
        variant: 'webgpu',
        js: './app.js',
        wasm: './app_bg.wasm',
    });
    assert.deepEqual(variantPaths('webgl', { baseUrl: '/static/', cacheBust: '42' }), {
        variant: 'webgl',
        js: '/static/app-webgl.js?v=42',
        wasm: '/static/app-webgl_bg.wasm?v=42',
    });

    const versions = {
        webgpu: { js: '0123456789abcdef', wasm: 'fedcba9876543210' },
        webgl: { js: '1111222233334444', wasm: '5555666677778888' },
    };
    assert.deepEqual(variantPaths('webgpu', { versions }), {
        variant: 'webgpu',
        js: './app.js?v=0123456789abcdef',
        wasm: './app_bg.wasm?v=fedcba9876543210',
    });
    assert.deepEqual(variantPaths('webgl', { baseUrl: '/assets/', versions }), {
        variant: 'webgl',
        js: '/assets/app-webgl.js?v=1111222233334444',
        wasm: '/assets/app-webgl_bg.wasm?v=5555666677778888',
    });

    // Independent js / wasm entries apply only to the present artifact.
    assert.deepEqual(variantPaths('webgpu', { versions: { webgpu: { js: 'onlyjs' } } }), {
        variant: 'webgpu',
        js: './app.js?v=onlyjs',
        wasm: './app_bg.wasm',
    });
    assert.deepEqual(variantPaths('webgpu', { versions: { webgpu: { wasm: 'onlywasm' } } }), {
        variant: 'webgpu',
        js: './app.js',
        wasm: './app_bg.wasm?v=onlywasm',
    });

    // Explicit non-empty cacheBust overrides versions; empty cacheBust falls back to versions.
    assert.deepEqual(variantPaths('webgpu', { cacheBust: '999', versions }), {
        variant: 'webgpu',
        js: './app.js?v=999',
        wasm: './app_bg.wasm?v=999',
    });
    assert.deepEqual(variantPaths('webgpu', { cacheBust: '', versions }), {
        variant: 'webgpu',
        js: './app.js?v=0123456789abcdef',
        wasm: './app_bg.wasm?v=fedcba9876543210',
    });

    // Explicit versions: null disables versioning cleanly.
    assert.deepEqual(variantPaths('webgpu', { versions: null }), {
        variant: 'webgpu',
        js: './app.js',
        wasm: './app_bg.wasm',
    });
});

test('bootRune applies per-artifact versions, honors cacheBust precedence, and supports versions: null', async () => {
    const versions = {
        webgpu: { js: 'aaaa1111bbbb2222', wasm: 'cccc3333dddd4444' },
        webgl: { js: 'eeee5555ffff6666', wasm: '7777888899990000' },
    };
    const imported = [];
    const initArgs = [];
    const mockImport = async (specifier) => {
        imported.push(specifier);
        return { default: async (arg) => { initArgs.push(arg); } };
    };

    // 1. WebGPU boot uses webgpu versions and passes import.meta.url-resolved module_or_path to init().
    await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions,
        importModule: mockImport,
    });
    assert.deepEqual(imported, ['./app.js?v=aaaa1111bbbb2222']);
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./app_bg.wasm?v=cccc3333dddd4444', LOADER_URL).href }]);

    // 2. Failover from WebGPU to WebGL2 uses webgl's independent versions.
    imported.length = 0;
    initArgs.length = 0;
    const failover = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions,
        importModule: async (specifier) => {
            imported.push(specifier);
            if (specifier.startsWith('./app.js')) {
                return { default: async () => { throw new Error('webgpu init failed'); } };
            }
            return { default: async (arg) => { initArgs.push(arg); } };
        },
    });
    assert.equal(failover.variant, 'webgl');
    assert.deepEqual(imported, ['./app.js?v=aaaa1111bbbb2222', './app-webgl.js?v=eeee5555ffff6666']);
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./app-webgl_bg.wasm?v=7777888899990000', LOADER_URL).href }]);

    // 3. Explicit cacheBust overrides versions.
    imported.length = 0;
    initArgs.length = 0;
    await bootRune({
        navigator: {},
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        cacheBust: 'dev-123',
        versions,
        importModule: mockImport,
    });
    assert.deepEqual(imported, ['./app-webgl.js?v=dev-123']);
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./app-webgl_bg.wasm?v=dev-123', LOADER_URL).href }]);

    // 4. versions: null calls init() with no arguments.
    imported.length = 0;
    initArgs.length = 0;
    await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions: null,
        importModule: mockImport,
    });
    assert.deepEqual(imported, ['./app.js']);
    assert.deepEqual(initArgs, [undefined]);

    // 5. Only js versioned (no wasm ?v=): calls init() with no arguments.
    imported.length = 0;
    initArgs.length = 0;
    await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions: { webgpu: { js: 'onlyjs1234567890' } },
        importModule: mockImport,
    });
    assert.deepEqual(imported, ['./app.js?v=onlyjs1234567890']);
    assert.deepEqual(initArgs, [undefined]);
});

test('bootRune resolves relative WASM URLs against import.meta.url while preserving root-relative and absolute URLs', async () => {
    const versions = {
        webgpu: { js: '1111aaaa2222bbbb', wasm: '3333cccc4444dddd' },
    };
    const initArgs = [];
    const mockImport = async () => ({
        default: async (arg) => { initArgs.push(arg); },
    });
    const baseOpts = {
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions,
        importModule: mockImport,
    };

    // Default relative baseUrl ('.') resolves relative to loader module URL.
    await bootRune(baseOpts);
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./app_bg.wasm?v=3333cccc4444dddd', LOADER_URL).href }]);

    // Custom relative baseUrl ('./build') resolves relative to loader module URL.
    initArgs.length = 0;
    await bootRune({ ...baseOpts, baseUrl: './build' });
    assert.deepEqual(initArgs, [{ module_or_path: new URL('./build/app_bg.wasm?v=3333cccc4444dddd', LOADER_URL).href }]);

    // Root-relative baseUrl ('/build') is preserved untouched.
    initArgs.length = 0;
    await bootRune({ ...baseOpts, baseUrl: '/build' });
    assert.deepEqual(initArgs, [{ module_or_path: '/build/app_bg.wasm?v=3333cccc4444dddd' }]);

    // Absolute http(s) baseUrl is preserved untouched.
    initArgs.length = 0;
    await bootRune({ ...baseOpts, baseUrl: 'https://cdn.example.com/rune/' });
    assert.deepEqual(initArgs, [{ module_or_path: 'https://cdn.example.com/rune/app_bg.wasm?v=3333cccc4444dddd' }]);
});

test('bootRune sets __runeForceWebGL before loading WebGL2 and clears it before loading WebGPU', async () => {
    const seen = [];
    const globalObj = {};
    const mockImport = async (specifier) => {
        seen.push({ specifier, forcedAtImport: globalObj[FORCE_WEBGL_GLOBAL] });
        return {
            default: async () => {
                seen.push({ specifier, forcedAtInit: globalObj[FORCE_WEBGL_GLOBAL] });
            },
        };
    };

    // ?renderer=webgl sets __runeForceWebGL=true before importing/initializing app-webgl.js.
    const forcedGl = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '?renderer=webgl',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: globalObj,
        importModule: mockImport,
    });
    assert.equal(forcedGl.variant, 'webgl');
    assert.equal(globalObj[FORCE_WEBGL_GLOBAL], true);
    assert.deepEqual(seen, [
        { specifier: './app-webgl.js', forcedAtImport: true },
        { specifier: './app-webgl.js', forcedAtInit: true },
    ]);

    // Booting WebGPU clears any prior __runeForceWebGL hint before loading app.js.
    seen.length = 0;
    const gpuBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: globalObj,
        importModule: mockImport,
    });
    assert.equal(gpuBoot.variant, 'webgpu');
    assert.equal(FORCE_WEBGL_GLOBAL in globalObj, false);
    assert.deepEqual(seen, [
        { specifier: './app.js', forcedAtImport: undefined },
        { specifier: './app.js', forcedAtInit: undefined },
    ]);

    // Auto-selected WebGPU failing over to WebGL2 sets __runeForceWebGL=true before app-webgl.js runs.
    seen.length = 0;
    const fallbackBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: globalObj,
        importModule: async (specifier) => {
            seen.push({ specifier, forcedAtImport: globalObj[FORCE_WEBGL_GLOBAL] });
            if (specifier === './app.js') {
                return { default: async () => { throw new Error('webgpu init failed'); } };
            }
            return {
                default: async () => {
                    seen.push({ specifier, forcedAtInit: globalObj[FORCE_WEBGL_GLOBAL] });
                },
            };
        },
    });
    assert.equal(fallbackBoot.variant, 'webgl');
    assert.equal(fallbackBoot.reason, 'webgpu-init-error');
    assert.equal(globalObj[FORCE_WEBGL_GLOBAL], true);
    assert.deepEqual(seen, [
        { specifier: './app.js', forcedAtImport: undefined },
        { specifier: './app-webgl.js', forcedAtImport: true },
        { specifier: './app-webgl.js', forcedAtInit: true },
    ]);
});

test('fallback sessionStorage markers clear only on ?renderer=webgpu or confirmed WebGPU device ready', async () => {
    const webgpuNav = { gpu: { async requestAdapter() { return {}; } } };

    // 1. Explicit ?renderer=webgpu clears both fallback markers immediately.
    const overrideStorage = makeMemoryStorage({
        [FALLBACK_STORAGE_KEY]: '1',
        [FALLBACK_ATTEMPTED_KEY]: '1',
    });
    const overrideGlobal = { [WEBGPU_READY_GLOBAL]: () => {} };
    const forcedBoot = await bootRune({
        navigator: webgpuNav,
        search: '?renderer=webgpu',
        storage: overrideStorage,
        eventTarget: makeEventTarget(),
        global: overrideGlobal,
        importModule: async () => ({ default: async () => {} }),
    });
    assert.equal(forcedBoot.variant, 'webgpu');
    assert.equal(forcedBoot.reason, 'query-override');
    assert.equal(overrideStorage.getItem(FALLBACK_STORAGE_KEY), null);
    assert.equal(overrideStorage.getItem(FALLBACK_ATTEMPTED_KEY), null);
    assert.equal(WEBGPU_READY_GLOBAL in overrideGlobal, false);

    // 2. Bare Wasm module init resolving must NOT clear FALLBACK_ATTEMPTED_KEY before WebGPU device
    // creation succeeds, so an async device-creation failure cannot re-arm a reload loop.
    const pendingStorage = makeMemoryStorage({
        [FALLBACK_ATTEMPTED_KEY]: '1',
    });
    const pendingTarget = makeEventTarget();
    const pendingGlobal = {};
    let pendingReloads = 0;
    const pendingBoot = await bootRune({
        navigator: webgpuNav,
        search: '',
        storage: pendingStorage,
        eventTarget: pendingTarget,
        location: { reload() { pendingReloads += 1; } },
        global: pendingGlobal,
        importModule: async () => ({ default: async () => {} }),
    });
    assert.equal(pendingBoot.variant, 'webgpu');
    assert.equal(pendingStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1', 'bare Wasm init must preserve FALLBACK_ATTEMPTED_KEY');
    assert.equal(typeof pendingGlobal[WEBGPU_READY_GLOBAL], 'function');

    // Async WebGPU device failure after init() resolves sees FALLBACK_ATTEMPTED_KEY='1' and does NOT loop.
    const failedAsync = pendingTarget.dispatch('runegpufallback', { stage: 'init', reason: 'async requestDevice failed' });
    assert.equal(failedAsync.prevented, false);
    assert.equal(pendingReloads, 0);
    assert.equal(pendingStorage.getItem(FALLBACK_STORAGE_KEY), null);
    assert.equal(pendingStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');

    // 3. Once Rune confirms a live WebGPU device via __runeWebGpuReady, fallback markers clear so
    // future recovery in the same tab works again.
    const recoveredStorage = makeMemoryStorage({
        [FALLBACK_ATTEMPTED_KEY]: '1',
    });
    const recoveredTarget = makeEventTarget();
    const recoveredGlobal = {};
    let recoveredReloads = 0;
    let readyConfirmed = 0;
    const bootRes = await bootRune({
        navigator: webgpuNav,
        search: '',
        storage: recoveredStorage,
        eventTarget: recoveredTarget,
        location: { reload() { recoveredReloads += 1; } },
        global: recoveredGlobal,
        onWebGpuReady: () => { readyConfirmed += 1; },
        importModule: async () => ({ default: async () => {} }),
    });
    assert.equal(bootRes.variant, 'webgpu');
    assert.equal(recoveredStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1', 'marker stays set until WebGPU ready hook fires');
    assert.equal(readyConfirmed, 0);

    recoveredGlobal[WEBGPU_READY_GLOBAL]();
    assert.equal(readyConfirmed, 1);
    assert.equal(recoveredStorage.getItem(FALLBACK_STORAGE_KEY), null);
    assert.equal(recoveredStorage.getItem(FALLBACK_ATTEMPTED_KEY), null);
    assert.equal(WEBGPU_READY_GLOBAL in recoveredGlobal, false);

    // After confirmed WebGPU device ready cleared the marker, a later init fallback can reload once.
    const lateFallback = recoveredTarget.dispatch('runegpufallback', { stage: 'init', reason: 'later failure' });
    assert.equal(lateFallback.prevented, true);
    assert.equal(recoveredReloads, 1);
    assert.equal(recoveredStorage.getItem(FALLBACK_STORAGE_KEY), '1');
    assert.equal(recoveredStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');

    // 4. A runegpufallback before __runeWebGpuReady preserves markers and detaches the ready hook.
    const syncStorage = makeMemoryStorage();
    const syncTarget = makeEventTarget();
    const syncGlobal = {};
    let syncReloads = 0;
    let capturedReady = null;
    await bootRune({
        navigator: webgpuNav,
        search: '',
        storage: syncStorage,
        eventTarget: syncTarget,
        location: { reload() { syncReloads += 1; } },
        global: syncGlobal,
        importModule: async () => ({
            default: async () => {
                capturedReady = syncGlobal[WEBGPU_READY_GLOBAL];
                syncTarget.dispatch('runegpufallback', { stage: 'init', reason: 'sync software adapter' });
            },
        }),
    });
    assert.equal(syncReloads, 1);
    assert.equal(syncStorage.getItem(FALLBACK_STORAGE_KEY), '1');
    assert.equal(syncStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');
    assert.equal(WEBGPU_READY_GLOBAL in syncGlobal, false);
    // Even a stray call to a previously captured hook after fallback must not wipe the markers.
    capturedReady?.();
    assert.equal(syncStorage.getItem(FALLBACK_STORAGE_KEY), '1');
    assert.equal(syncStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');

    // 5. Failing over from auto-selected WebGPU to WebGL2 detaches __runeWebGpuReady and preserves markers.
    const failoverStorage = makeMemoryStorage({ [FALLBACK_ATTEMPTED_KEY]: '1' });
    const failoverGlobal = {};
    const failoverRes = await bootRune({
        navigator: webgpuNav,
        search: '',
        storage: failoverStorage,
        eventTarget: makeEventTarget(),
        global: failoverGlobal,
        importModule: async (specifier) => {
            if (specifier === './app.js') {
                return { default: async () => { throw new Error('webgpu wasm init failed'); } };
            }
            return { default: async () => {} };
        },
    });
    assert.equal(failoverRes.variant, 'webgl');
    assert.equal(failoverRes.reason, 'webgpu-init-error');
    assert.equal(WEBGPU_READY_GLOBAL in failoverGlobal, false);
    assert.equal(failoverStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');
});

test('variantPaths emits manifest and chunkLoader on split builds including cacheBust watch mode (#8005)', () => {
    const splitVersions = {
        chunkLoader: 'cl00112233445566',
        webgpu: { js: 'aa11', wasm: 'bb22', manifest: 'cc33' },
        webgl: { js: 'dd44', wasm: 'ee55', manifest: 'ff66' },
    };

    assert.deepEqual(variantPaths('webgpu', { versions: splitVersions }), {
        variant: 'webgpu',
        js: './app.js?v=aa11',
        wasm: './app_bg.wasm?v=bb22',
        manifest: './split-manifest.json?v=cc33',
        chunkLoader: './chunk-loader.js?v=cl00112233445566',
    });
    assert.deepEqual(variantPaths('webgl', { baseUrl: '/app/', versions: splitVersions }), {
        variant: 'webgl',
        js: '/app/app-webgl.js?v=dd44',
        wasm: '/app/app-webgl_bg.wasm?v=ee55',
        manifest: '/app/split-manifest-webgl.json?v=ff66',
        chunkLoader: '/app/chunk-loader.js?v=cl00112233445566',
    });

    // cacheBust (--watch) MUST still preserve split detection when versions[key].manifest is set.
    assert.deepEqual(variantPaths('webgpu', { cacheBust: 'watch1', versions: splitVersions }), {
        variant: 'webgpu',
        js: './app.js?v=watch1',
        wasm: './app_bg.wasm?v=watch1',
        manifest: './split-manifest.json?v=watch1',
        chunkLoader: './chunk-loader.js?v=watch1',
    });
    assert.deepEqual(variantPaths('webgl', { split: true, versions: null }), {
        variant: 'webgl',
        js: './app-webgl.js',
        wasm: './app-webgl_bg.wasm',
        manifest: './split-manifest-webgl.json',
        chunkLoader: './chunk-loader.js',
    });
});

test('bootRune composes with chunk-loader.js for split WebGPU and WebGL2, exposes frame-0 globals, and cleans up on error (#8005)', async () => {
    const chunkLoaderMod = await import('./web-chunk-loader.mjs');
    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do {
            let b = v & 0x7f;
            v >>>= 7;
            if (v) b |= 0x80;
            out.push(b);
        } while (v);
        return out;
    };
    const encodeStr = (s) => {
        const bytes = [...new TextEncoder().encode(s)];
        return [...encodeU32(bytes.length), ...bytes];
    };
    const encodeSec = (id, payload) => [id, ...encodeU32(payload.length), ...payload];
    const encodeCustom = (name, text) =>
        encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);
    const makeMain = (buildId) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(7, [1, ...encodeStr('memory'), 0x02, 0]),
        ...encodeCustom('rune_build_id', buildId),
    ]);
    const makeChunk = (retVal) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [1, ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('answer'), 0x00, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, retVal, 0x0b]),
    ]);

    const gpuBuildId = '1111222233334444';
    const glBuildId = '5555666677778888';
    const gpuMain = makeMain(gpuBuildId);
    const glMain = makeMain(glBuildId);
    const gpuChunk = makeChunk(41);
    const glChunk = makeChunk(42);

    const gpuManifest = {
        build_id: gpuBuildId,
        main: { file: 'app_bg.wasm', raw_bytes: gpuMain.length },
        shared: null,
        chunks: [{ name: 'settings', file: 'settings.aaaaaaaaaaaa.wasm', raw_bytes: gpuChunk.length, imports: ['main'], split_points: [] }],
    };
    const glManifest = {
        build_id: glBuildId,
        chunk_tag: 'webgl',
        main: { file: 'app-webgl_bg.wasm', raw_bytes: glMain.length },
        shared: null,
        chunks: [{ name: 'settings', file: 'settings.webgl.bbbbbbbbbbbb.wasm', raw_bytes: glChunk.length, imports: ['main'], split_points: [] }],
    };
    const splitVersions = {
        chunkLoader: 'cl1234',
        webgpu: { js: 'gjs', wasm: 'gwasm', manifest: 'gman' },
        webgl: { js: 'ljs', wasm: 'lwasm', manifest: 'lman' },
    };

    const makeFetch = () => async (url) => {
        const clean = String(url).split('?')[0];
        if (clean.endsWith('/split-manifest.json')) return { ok: true, status: 200, json: async () => gpuManifest };
        if (clean.endsWith('/split-manifest-webgl.json')) return { ok: true, status: 200, json: async () => glManifest };
        if (clean.endsWith('/app_bg.wasm')) return { ok: true, status: 200, arrayBuffer: async () => gpuMain.buffer.slice(0) };
        if (clean.endsWith('/app-webgl_bg.wasm')) return { ok: true, status: 200, arrayBuffer: async () => glMain.buffer.slice(0) };
        if (clean.endsWith('/settings.aaaaaaaaaaaa.wasm')) return { ok: true, status: 200, arrayBuffer: async () => gpuChunk.buffer.slice(0) };
        if (clean.endsWith('/settings.webgl.bbbbbbbbbbbb.wasm')) return { ok: true, status: 200, arrayBuffer: async () => glChunk.buffer.slice(0) };
        return { ok: false, status: 404 };
    };

    // 1. WebGPU split boot: frame-0 __runeSplitChunks & __runeBuildId are live INSIDE init(), then chunk loads!
    const gpuGlobal = {};
    let frame0Chunks = null;
    let frame0BuildId = null;
    const gpuBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: gpuGlobal,
        versions: splitVersions,
        fetch: makeFetch(),
        importModule: async (specifier) => {
            if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
            return {
                default: async ({ module_or_path }) => {
                    frame0Chunks = gpuGlobal.__runeSplitChunks();
                    frame0BuildId = gpuGlobal.__runeBuildId;
                    const inst = await WebAssembly.instantiate(module_or_path);
                    return inst.exports;
                },
            };
        },
    });
    assert.equal(gpuBoot.variant, 'webgpu');
    assert.deepEqual(frame0Chunks, ['settings']);
    assert.equal(frame0BuildId, gpuBuildId);
    const gpuLoaded = await gpuBoot.splitLoader.load('settings');
    assert.equal(gpuLoaded.exports.answer(), 41);
    gpuBoot.splitLoader.destroy();

    // 2. WebGL2 split boot (?renderer=webgl): loads WebGL2 manifest and tagged chunk.
    const glGlobal = {};
    const glBoot = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '?renderer=webgl',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: glGlobal,
        versions: splitVersions,
        fetch: makeFetch(),
        importModule: async (specifier) => {
            if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
            return {
                default: async ({ module_or_path }) => (await WebAssembly.instantiate(module_or_path)).exports,
            };
        },
    });
    assert.equal(glBoot.variant, 'webgl');
    assert.equal(glGlobal.__runeBuildId, glBuildId);
    const glLoaded = await glBoot.splitLoader.load('settings');
    assert.equal(glLoaded.exports.answer(), 42);
    glBoot.splitLoader.destroy();

    // 3. Split WebGPU init failure triggers one-shot reload (never in-page WebGL2) and destroys loader globals.
    const failGlobal = {};
    const failStorage = makeMemoryStorage();
    const failImported = [];
    let reloads = 0;
    const failRes = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: failStorage,
        eventTarget: makeEventTarget(),
        location: { reload() { reloads += 1; } },
        global: failGlobal,
        versions: splitVersions,
        fetch: makeFetch(),
        importModule: async (specifier) => {
            failImported.push(specifier);
            if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
            return { default: async () => { throw new Error('split webgpu init boom'); } };
        },
    });
    assert.equal(failRes.variant, 'webgl');
    assert.equal(failRes.reloaded, true);
    assert.equal(reloads, 1);
    assert.equal(failStorage.getItem(FALLBACK_STORAGE_KEY), '1');
    assert.equal(failStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');
    assert.equal('__runeSplitLoad' in failGlobal, false, 'failed split boot must destroy loader globals');
    assert.equal(failImported.some((s) => s.includes('app-webgl.js')), false, 'split fallback must never load app-webgl.js in-page');

    // Second failure when FALLBACK_ATTEMPTED_KEY is already '1' throws instead of reload-looping.
    await assert.rejects(
        () => bootRune({
            navigator: { gpu: { async requestAdapter() { return {}; } } },
            search: '',
            baseUrl: 'https://example.test/app',
            storage: makeMemoryStorage({ [FALLBACK_ATTEMPTED_KEY]: '1' }),
            eventTarget: makeEventTarget(),
            location: { reload() { reloads += 1; } },
            global: {},
            versions: splitVersions,
            fetch: makeFetch(),
            importModule: async (specifier) => {
                if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
                return { default: async () => { throw new Error('still broken'); } };
            },
        }),
        /still broken/,
    );
    assert.equal(reloads, 1);

    // 4. Split fallback listener stays active after onWebGpuReady and triggers one-shot reload on
    //    shader, handover_timeout, and post-chunk device_lost.
    for (const stage of ['init', 'shader', 'handover_timeout', 'device_lost']) {
        const stStorage = makeMemoryStorage({ [FALLBACK_ATTEMPTED_KEY]: '1' });
        const stTarget = makeEventTarget();
        const stGlobal = {};
        let stReloads = 0;
        const stBoot = await bootRune({
            navigator: { gpu: { async requestAdapter() { return {}; } } },
            search: '',
            baseUrl: 'https://example.test/app',
            storage: stStorage,
            eventTarget: stTarget,
            location: { reload() { stReloads += 1; } },
            global: stGlobal,
            versions: splitVersions,
            fetch: makeFetch(),
            importModule: async (specifier) => {
                if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
                return {
                    default: async ({ module_or_path }) => (await WebAssembly.instantiate(module_or_path)).exports,
                };
            },
        });
        // Confirm WebGPU ready (clears markers) and load a chunk BEFORE triggering fallback stage!
        stGlobal[WEBGPU_READY_GLOBAL]();
        assert.equal(stStorage.getItem(FALLBACK_ATTEMPTED_KEY), null);
        await stBoot.splitLoader.load('settings');
        const evt = stTarget.dispatch('runegpufallback', { stage, reason: `forced ${stage}` });
        assert.equal(evt.prevented, true, `split mode must handle runegpufallback stage=${stage}`);
        assert.equal(stReloads, 1);
        assert.equal(stStorage.getItem(FALLBACK_STORAGE_KEY), '1');
        assert.equal(stStorage.getItem(FALLBACK_ATTEMPTED_KEY), '1');
        assert.equal('__runeSplitLoad' in stGlobal, false);
    }
});

test('delayed getManifest() resolution after destroy() never republishes stale __runeBuildId', async () => {
    const chunkLoaderMod = await import('./web-chunk-loader.mjs');
    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do {
            let b = v & 0x7f;
            v >>>= 7;
            if (v) b |= 0x80;
            out.push(b);
        } while (v);
        return out;
    };
    const encodeStr = (s) => {
        const bytes = [...new TextEncoder().encode(s)];
        return [...encodeU32(bytes.length), ...bytes];
    };
    const encodeSec = (id, payload) => [id, ...encodeU32(payload.length), ...payload];
    const encodeCustom = (name, text) =>
        encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);
    const buildId = 'abcdef0123456789';
    const mainBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(7, [1, ...encodeStr('memory'), 0x02, 0]),
        ...encodeCustom('rune_build_id', buildId),
    ]);
    const manifest = {
        build_id: buildId,
        main: { file: 'app_bg.wasm', raw_bytes: mainBytes.length },
        shared: null,
        chunks: [{ name: 'settings', file: 'settings.aaaaaaaaaaaa.wasm', raw_bytes: 8, imports: ['main'], split_points: [] }],
    };

    let releaseManifest;
    const delayedManifest = new Promise((resolve) => {
        releaseManifest = () => resolve({ ok: true, status: 200, json: async () => manifest });
    });

    const raceGlobal = {};
    let reloads = 0;
    const res = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        location: { reload() { reloads += 1; } },
        global: raceGlobal,
        versions: {
            chunkLoader: 'cl1234',
            webgpu: { js: 'gjs', wasm: 'gwasm', manifest: 'gman' },
            webgl: { js: 'ljs', wasm: 'lwasm', manifest: 'lman' },
        },
        fetch: async (url) => {
            const clean = String(url).split('?')[0];
            if (clean.endsWith('/app_bg.wasm')) {
                return { ok: true, status: 200, arrayBuffer: async () => mainBytes.buffer.slice(0) };
            }
            if (clean.endsWith('/split-manifest.json')) {
                return await delayedManifest;
            }
            return { ok: false, status: 404 };
        },
        importModule: async (specifier) => {
            if (specifier.includes('chunk-loader.js')) return chunkLoaderMod;
            // Let compileMain resolve first, then fail the parallel app.js import while getManifest is still pending!
            await new Promise((r) => setTimeout(r, 15));
            throw new Error('app.js import failed before manifest settled');
        },
    });
    assert.equal(res.reloaded, true);
    assert.equal(reloads, 1);
    assert.equal('__runeSplitLoad' in raceGlobal, false);
    assert.equal('__runeBuildId' in raceGlobal, false);

    // Now settle the delayed getManifest() promise after destroy() has already run.
    releaseManifest();
    await new Promise((r) => setTimeout(r, 15));
    assert.equal('__runeBuildId' in raceGlobal, false, 'delayed getManifest after destroy must never republish __runeBuildId');
    assert.equal('__runeSplitLoad' in raceGlobal, false);
});

test('checkWasmSupport validates real MVP and feature probes on the host runtime (#8629)', async () => {
    assert.equal(MVP_WASM_BYTES.byteLength, 8);
    assert.deepEqual([...DEFAULT_WASM_FEATURES], [
        'mutable-globals',
        'sign-ext',
        'nontrapping-float-to-int',
        'multivalue',
        'bulk-memory',
        'reference-types',
    ]);
    assert.equal(Object.isFrozen(DEFAULT_WASM_FEATURES), true);
    assert.equal(Object.isFrozen(WASM_FEATURE_PROBES), true);
    assert.deepEqual(Object.keys(WASM_FEATURE_PROBES).sort(), [
        'bulk-memory',
        'exception-handling',
        'extended-const',
        'multivalue',
        'mutable-globals',
        'nontrapping-float-to-int',
        'reference-types',
        'relaxed-simd',
        'sign-ext',
        'simd128',
        'tail-call',
        'threads',
        'wide-arithmetic',
    ]);
    assert.equal(WebAssembly.validate(MVP_WASM_BYTES), true);

    const nodeMajor = Number(process.versions.node.split('.')[0]);
    for (const [feature, probe] of Object.entries(WASM_FEATURE_PROBES)) {
        assert.ok(probe instanceof Uint8Array, `${feature} probe must be a Uint8Array`);
        assert.deepEqual([...probe.slice(0, 8)], [...MVP_WASM_BYTES], `${feature} probe must start with wasm header`);
        if (feature === 'exception-handling' && nodeMajor < 25) {
            // Standardized try_table exception handling shipped in V8 13.7 (Node 25+).
            assert.equal(typeof WebAssembly.validate(probe), 'boolean');
            continue;
        }
        if (feature === 'wide-arithmetic') {
            // Wide arithmetic (i64.mul_wide_u) is enabled in JSC/Bun; older Node/V8 builds return false.
            assert.equal(typeof WebAssembly.validate(probe), 'boolean');
            continue;
        }
        assert.equal(WebAssembly.validate(probe), true, `host WebAssembly.validate failed for ${feature}`);
    }

    const res = await checkWasmSupport();
    assert.equal(res.supported, true);
    assert.equal(res.reason, 'ok');
    assert.deepEqual([...res.unsupported], []);
    assert.equal(Object.isFrozen(res.unsupported), true);
});

test('checkWasmSupport detects missing WebAssembly (undefined and null) without reading options.global (#8629)', async () => {
    const undefRes = await checkWasmSupport({ webAssembly: undefined });
    assert.equal(undefRes.supported, false);
    assert.equal(undefRes.reason, 'no-webassembly');
    assert.deepEqual([...undefRes.unsupported], ['webassembly']);

    const nullRes = await checkWasmSupport({ webAssembly: null });
    assert.equal(nullRes.supported, false);
    assert.equal(nullRes.reason, 'no-webassembly');
    assert.deepEqual([...nullRes.unsupported], ['webassembly']);

    // Existing callers pass `global: {}` for renderer hints; omitting `webAssembly` still reads globalThis.WebAssembly.
    const emptyGlobalRes = await checkWasmSupport({ global: {} });
    assert.equal(emptyGlobalRes.supported, true);
    assert.equal(emptyGlobalRes.reason, 'ok');
});

test('checkWasmSupport detects partial WebAssembly objects missing required APIs (#8629)', async () => {
    const partial = await checkWasmSupport({ webAssembly: { validate: () => true } });
    assert.equal(partial.supported, false);
    assert.equal(partial.reason, 'incomplete-webassembly');
    assert.deepEqual([...partial.unsupported], ['WebAssembly.compile', 'WebAssembly.instantiate']);

    const noValidate = await checkWasmSupport({
        webAssembly: { compile: async () => ({}), instantiate: async () => ({}) },
    });
    assert.equal(noValidate.supported, false);
    assert.equal(noValidate.reason, 'incomplete-webassembly');
    assert.deepEqual([...noValidate.unsupported], ['WebAssembly.validate']);
});

test('checkWasmSupport classifies CSP compilation blocks and invalid MVP validation (#8629)', async () => {
    const cspError = new WebAssembly.CompileError(
        "WebAssembly.instantiate(): Refused to compile or instantiate WebAssembly module because 'wasm-unsafe-eval' is not an allowed source of script in the following Content Security Policy directive",
    );
    const cspRes = await checkWasmSupport({
        webAssembly: {
            validate: () => true,
            compile: async () => ({}),
            instantiate: async () => { throw cspError; },
        },
    });
    assert.equal(cspRes.supported, false);
    assert.equal(cspRes.reason, 'csp-blocked');
    assert.deepEqual([...cspRes.unsupported], ['wasm-unsafe-eval']);
    assert.equal(cspRes.error, cspError);

    const invalidRes = await checkWasmSupport({
        webAssembly: {
            validate: () => false,
            compile: async () => ({}),
            instantiate: async () => ({}),
        },
    });
    assert.equal(invalidRes.supported, false);
    assert.equal(invalidRes.reason, 'invalid-mvp');
    assert.deepEqual([...invalidRes.unsupported], ['webassembly']);
    assert.equal('error' in invalidRes, false);

    const validateBoom = new Error('validate exploded');
    const throwRes = await checkWasmSupport({
        webAssembly: {
            validate: () => { throw validateBoom; },
            compile: async () => ({}),
            instantiate: async () => ({}),
        },
    });
    assert.equal(throwRes.supported, false);
    assert.equal(throwRes.reason, 'invalid-mvp');
    assert.deepEqual([...throwRes.unsupported], ['webassembly']);
    assert.equal(throwRes.error, validateBoom);
});

test('checkWasmSupport classifies non-CSP instantiate errors as compile-blocked (#8629)', async () => {
    const boom = new Error('out of executable memory');
    const res = await checkWasmSupport({
        webAssembly: {
            validate: () => true,
            compile: async () => ({}),
            instantiate: async () => { throw boom; },
        },
    });
    assert.equal(res.supported, false);
    assert.equal(res.reason, 'compile-blocked');
    assert.deepEqual([...res.unsupported], ['webassembly']);
    assert.equal(res.error, boom);
});

test('checkWasmSupport reports selective, throwing, unknown, and inherited feature probe failures (#8629)', async () => {
    const res = await checkWasmSupport({
        wasmFeatures: ['mutable-globals', 'simd128', 'tail-call', 'unknown-feature', 'toString'],
        webAssembly: {
            validate(bytes) {
                if (bytes === WASM_FEATURE_PROBES.simd128) return false;
                if (bytes === WASM_FEATURE_PROBES['tail-call']) throw new Error('boom');
                return true;
            },
            compile: async () => ({}),
            instantiate: async () => ({}),
        },
    });
    assert.equal(res.supported, false);
    assert.equal(res.reason, 'missing-features');
    assert.deepEqual([...res.unsupported], ['simd128', 'tail-call', 'unknown-feature', 'toString']);
    assert.equal(Object.isFrozen(res.unsupported), true);
});

test('bootRune aborts before any import, fetch, GPU probe, reload, listener, or storage touch when unsupported (#8629)', async () => {
    const counts = { imports: 0, fetches: 0, gpu: 0, reloads: 0, storage: 0, listeners: 0 };
    const globalObj = {};
    const cspError = new Error('Blocked by Content Security Policy');
    const baseOpts = () => ({
        webAssembly: {
            validate: () => true,
            compile: async () => ({}),
            instantiate: async () => { throw cspError; },
        },
        navigator: {
            get gpu() {
                counts.gpu += 1;
                return { async requestAdapter() { counts.gpu += 1; return {}; } };
            },
        },
        search: '?renderer=webgpu',
        storage: {
            getItem() { counts.storage += 1; return null; },
            setItem() { counts.storage += 1; },
            removeItem() { counts.storage += 1; },
        },
        eventTarget: {
            addEventListener() { counts.listeners += 1; },
            removeEventListener() { counts.listeners += 1; },
        },
        location: { reload() { counts.reloads += 1; } },
        global: globalObj,
        fetch: async () => { counts.fetches += 1; throw new Error('unexpected fetch'); },
        importModule: async () => { counts.imports += 1; throw new Error('unexpected import'); },
    });

    await assert.rejects(
        () => bootRune(baseOpts()),
        (err) => {
            assert.ok(err instanceof WasmUnsupportedError);
            assert.ok(err instanceof Error);
            assert.equal(err.name, 'WasmUnsupportedError');
            assert.equal(err.code, 'WASM_UNSUPPORTED');
            assert.equal(err.reason, 'csp-blocked');
            assert.deepEqual([...err.unsupported], ['wasm-unsafe-eval']);
            assert.equal(err.cause, cspError);
            return true;
        },
    );

    const callbackCalls = [];
    const handled = await bootRune({
        ...baseOpts(),
        async onUnsupported(unsupported, result) {
            await Promise.resolve();
            callbackCalls.push({ unsupported: [...unsupported], result });
        },
    });
    assert.equal(callbackCalls.length, 1);
    assert.deepEqual(callbackCalls[0].unsupported, ['wasm-unsafe-eval']);
    assert.equal(callbackCalls[0].result, handled);
    assert.equal(handled.supported, false);
    assert.equal(handled.variant, null);
    assert.equal(handled.reason, 'csp-blocked');
    assert.deepEqual([...handled.unsupported], ['wasm-unsafe-eval']);
    assert.ok(handled.error instanceof WasmUnsupportedError);
    assert.equal(handled.paths, null);

    let notifiedBeforeThrow = false;
    await assert.rejects(
        () => bootRune({
            ...baseOpts(),
            throwOnUnsupported: true,
            async onUnsupported() {
                await Promise.resolve();
                notifiedBeforeThrow = true;
            },
        }),
        WasmUnsupportedError,
    );
    assert.equal(notifiedBeforeThrow, true);
    assert.deepEqual(counts, { imports: 0, fetches: 0, gpu: 0, reloads: 0, storage: 0, listeners: 0 });
    assert.deepEqual(globalObj, {});
});

test('checkWasmSupport handles optional wide-arithmetic probe (#8629)', async () => {
    const probe = WASM_FEATURE_PROBES['wide-arithmetic'];
    assert.ok(probe instanceof Uint8Array);
    assert.equal(DEFAULT_WASM_FEATURES.includes('wide-arithmetic'), false);
    assert.deepEqual([...probe], [
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x0c, 0x01, 0x0a, 0x00, 0x42, 0x00, 0x42, 0x00, 0xfc, 0x16, 0x1a, 0x1a, 0x0b,
    ]);

    const hostSupported = WebAssembly.validate(probe);
    assert.equal(typeof hostSupported, 'boolean');
    if (process.versions.bun) {
        assert.equal(hostSupported, true);
    }
    const hostRes = await checkWasmSupport({ wasmFeatures: ['wide-arithmetic'] });
    assert.equal(hostRes.supported, hostSupported);
    assert.equal(hostRes.reason, hostSupported ? 'ok' : 'missing-features');
    assert.deepEqual([...hostRes.unsupported], hostSupported ? [] : ['wide-arithmetic']);

    const supportedRes = await checkWasmSupport({
        wasmFeatures: ['wide-arithmetic'],
        webAssembly: {
            validate: (bytes) => bytes === MVP_WASM_BYTES || bytes === probe,
            compile: async () => ({}),
            instantiate: async () => ({}),
        },
    });
    assert.equal(supportedRes.supported, true);
    assert.equal(supportedRes.reason, 'ok');
    assert.deepEqual([...supportedRes.unsupported], []);

    const missingRes = await checkWasmSupport({
        wasmFeatures: ['mutable-globals', 'wide-arithmetic'],
        webAssembly: {
            validate: (bytes) => bytes !== probe,
            compile: async () => ({}),
            instantiate: async () => ({}),
        },
    });
    assert.equal(missingRes.supported, false);
    assert.equal(missingRes.reason, 'missing-features');
    assert.deepEqual([...missingRes.unsupported], ['wide-arithmetic']);
});

test('predictGpuVariant follows 5-step precedence without consuming the fallback marker', () => {
    assert.equal(LAST_VARIANT_STORAGE_KEY, 'rune:last-gpu-variant');
    const gpuNav = { gpu: { async requestAdapter() { return {}; } } };
    const throwingStorage = {
        getItem() { throw new Error('blocked'); },
        setItem() { throw new Error('blocked'); },
        removeItem() { throw new Error('blocked'); },
    };

    // 1. Explicit query override wins over sessionStorage, localStorage, and missing navigator.gpu.
    assert.equal(predictGpuVariant({
        navigator: {},
        search: '?renderer=webgpu',
        storage: makeMemoryStorage({ [FALLBACK_STORAGE_KEY]: '1' }),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgl' }),
    }), 'webgpu');
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '?renderer=webgl2',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' }),
    }), 'webgl');
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '?foo=1&renderer=%20WebGL%20',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' }),
    }), 'webgl');

    // 2. sessionStorage fallback marker selects webgl without removing the marker.
    const fbStorage = makeMemoryStorage({ [FALLBACK_STORAGE_KEY]: '1' });
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '',
        storage: fbStorage,
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' }),
    }), 'webgl');
    assert.equal(fbStorage.getItem(FALLBACK_STORAGE_KEY), '1');

    // 3. Missing navigator.gpu or requestAdapter predicts webgl even if localStorage remembers webgpu.
    for (const nav of [undefined, null, {}, { gpu: null }, { gpu: {} }]) {
        assert.equal(predictGpuVariant({
            navigator: nav,
            search: '',
            storage: makeMemoryStorage(),
            localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' }),
        }), 'webgl');
    }

    // 4. Remembered localStorage variant applies when navigator.gpu.requestAdapter exists.
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgl' }),
    }), 'webgl');
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' }),
    }), 'webgpu');

    // 5. Default is webgpu when navigator.gpu.requestAdapter exists and storage is empty, unknown, or throwing.
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'unknown' }),
    }), 'webgpu');
    assert.equal(predictGpuVariant({
        navigator: gpuNav,
        search: '',
        storage: throwingStorage,
        localStorage: throwingStorage,
    }), 'webgpu');
});

test('safeLocalStorage skips globalThis.localStorage getter when window and document are absent', async () => {
    const origLocalDesc = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    const origWindowDesc = Object.getOwnPropertyDescriptor(globalThis, 'window');
    let getterCalls = 0;
    Object.defineProperty(globalThis, 'localStorage', {
        configurable: true,
        get() {
            getterCalls += 1;
            throw new Error('SecurityError: localStorage disabled');
        },
    });
    try {
        assert.equal(safeLocalStorage(), null);
        assert.equal(getterCalls, 0);

        const custom = makeMemoryStorage();
        assert.strictEqual(safeLocalStorage({ localStorage: custom }), custom);
        assert.equal(safeLocalStorage({ localStorage: null }), null);
        assert.equal(getterCalls, 0);

        const sel = await selectGpuVariant({ navigator: {}, search: '', storage: makeMemoryStorage() });
        assert.equal(sel.variant, 'webgl');
        assert.equal(getterCalls, 0);

        // When window exists, safeLocalStorage catches a throwing getter and returns null.
        Object.defineProperty(globalThis, 'window', { configurable: true, value: {} });
        assert.equal(safeLocalStorage(), null);
        assert.equal(getterCalls, 1);
    } finally {
        if (origWindowDesc) {
            Object.defineProperty(globalThis, 'window', origWindowDesc);
        } else {
            delete globalThis.window;
        }
        if (origLocalDesc) {
            Object.defineProperty(globalThis, 'localStorage', origLocalDesc);
        } else {
            delete globalThis.localStorage;
        }
    }
});

test('LAST_VARIANT_STORAGE_KEY persists across selection, fallback, error recovery, and ready hook; skips overrides and unsupported Wasm', async () => {
    const ls = makeMemoryStorage();
    await selectGpuVariant({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        localStorage: ls,
    });
    assert.equal(ls.getItem(LAST_VARIANT_STORAGE_KEY), 'webgpu');

    // Query overrides must not overwrite remembered variant.
    await selectGpuVariant({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '?renderer=webgl',
        storage: makeMemoryStorage(),
        localStorage: ls,
    });
    assert.equal(ls.getItem(LAST_VARIANT_STORAGE_KEY), 'webgpu');

    // No-adapter persists webgl.
    await selectGpuVariant({
        navigator: { gpu: { async requestAdapter() { return null; } } },
        search: '',
        storage: makeMemoryStorage(),
        localStorage: ls,
    });
    assert.equal(ls.getItem(LAST_VARIANT_STORAGE_KEY), 'webgl');

    // attachInitFallbackReload persists webgl and ignores throwing localStorage.
    const fbLs = makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' });
    const target = makeEventTarget();
    let reloads = 0;
    const detach = attachInitFallbackReload({
        eventTarget: target,
        location: { reload() { reloads += 1; } },
        storage: makeMemoryStorage(),
        localStorage: fbLs,
    });
    target.dispatch('runegpufallback', { stage: 'init', reason: 'device failed' });
    detach();
    assert.equal(reloads, 1);
    assert.equal(fbLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgl');

    const throwTarget = makeEventTarget();
    let throwReloads = 0;
    const detachThrow = attachInitFallbackReload({
        eventTarget: throwTarget,
        location: { reload() { throwReloads += 1; } },
        storage: makeMemoryStorage(),
        localStorage: { setItem() { throw new Error('quota'); } },
    });
    throwTarget.dispatch('runegpufallback', { stage: 'init', reason: 'device failed' });
    detachThrow();
    assert.equal(throwReloads, 1);

    // bootRune non-split error fallback persists webgl.
    const errLs = makeMemoryStorage();
    const errRes = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        localStorage: errLs,
        eventTarget: makeEventTarget(),
        importModule: async (spec) => (spec === './app.js'
            ? { default: async () => { throw new Error('init boom'); } }
            : { default: async () => {} }),
    });
    assert.equal(errRes.variant, 'webgl');
    assert.equal(errLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgl');

    // onWebGpuReady hook persists webgpu.
    const readyLs = makeMemoryStorage();
    const readyGlobal = {};
    await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        storage: makeMemoryStorage(),
        localStorage: readyLs,
        eventTarget: makeEventTarget(),
        global: readyGlobal,
        importModule: async () => ({ default: async () => {} }),
    });
    readyLs.setItem(LAST_VARIANT_STORAGE_KEY, 'webgl');
    readyGlobal[WEBGPU_READY_GLOBAL]();
    assert.equal(readyLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgpu');

    // Unsupported WebAssembly must never touch localStorage (#8629).
    let lsTouches = 0;
    const handled = await bootRune({
        webAssembly: null,
        localStorage: {
            getItem() { lsTouches += 1; return null; },
            setItem() { lsTouches += 1; },
            removeItem() { lsTouches += 1; },
        },
        onUnsupported: () => {},
    });
    assert.equal(handled.supported, false);
    assert.equal(lsTouches, 0);
});

test('bootRune speculatively fetches split wasm/manifest and imports chunk-loader.js in parallel with requestAdapter, reusing one-shot responses and aborting on misprediction', async () => {
    const defer = () => {
        let resolve;
        let reject;
        const promise = new Promise((res, rej) => {
            resolve = res;
            reject = rej;
        });
        return { promise, resolve, reject };
    };
    const splitVersions = {
        chunkLoader: 'cl1',
        webgpu: { js: 'gj', wasm: 'gw', manifest: 'gm' },
        webgl: { js: 'lj', wasm: 'lw', manifest: 'lm' },
    };

    // 1. Match: speculative wasm & manifest and chunk-loader.js start before requestAdapter settles,
    //    match URL/Request inputs once, and fall back to fresh fetch on retry.
    const matchCalled = defer();
    const matchGate = defer();
    const matchImported = [];
    const matchFetched = [];
    const matchCounts = new Map();
    const matchLs = makeMemoryStorage();
    const mockSplitMod = {
        createSplitLoader(opts) {
            return {
                async compileMain(wasmUrl) {
                    const first = await opts.fetch(new Request(wasmUrl));
                    assert.equal(first.ok, true);
                    // Second call for the same URL must bypass the consumed one-shot entry.
                    const retry = await opts.fetch(wasmUrl);
                    assert.equal(retry.ok, true);
                    return { fakeModule: wasmUrl };
                },
                async getManifest() {
                    const res = await opts.fetch(new URL(opts.manifestUrl));
                    return res.json();
                },
                bindMain() {},
                destroy() {},
            };
        },
    };

    const matchPromise = bootRune({
        navigator: {
            gpu: {
                requestAdapter() {
                    matchCalled.resolve();
                    return matchGate.promise;
                },
            },
        },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: matchLs,
        eventTarget: makeEventTarget(),
        versions: splitVersions,
        fetch: async (input, init) => {
            const url = typeof input === 'string' ? input : input.url ?? input.href;
            matchFetched.push({ url, signal: init?.signal });
            matchCounts.set(url, (matchCounts.get(url) ?? 0) + 1);
            return { ok: true, status: 200, json: async () => ({ build_id: '0123456789abcdef', chunks: [] }) };
        },
        importModule: async (spec) => {
            matchImported.push(spec);
            if (spec.includes('chunk-loader.js')) return mockSplitMod;
            return { default: async () => ({}) };
        },
    });

    await matchCalled.promise;
    assert.deepEqual(matchImported, ['https://example.test/app/chunk-loader.js?v=cl1']);
    assert.deepEqual(matchFetched.map((f) => f.url), [
        'https://example.test/app/app_bg.wasm?v=gw',
        'https://example.test/app/split-manifest.json?v=gm',
    ]);

    matchGate.resolve({});
    const matchRes = await matchPromise;
    assert.equal(matchRes.variant, 'webgpu');
    assert.equal(matchCounts.get('https://example.test/app/split-manifest.json?v=gm'), 1);
    assert.equal(matchCounts.get('https://example.test/app/app_bg.wasm?v=gw'), 2);
    assert.deepEqual(matchImported, [
        'https://example.test/app/chunk-loader.js?v=cl1',
        'https://example.test/app/app.js?v=gj',
    ]);
    assert.equal(matchLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgpu');

    // 2. Misprediction: aborts speculative webgpu fetches, reuses shared chunk-loader.js, persists webgl.
    const misCalled = defer();
    const misGate = defer();
    const misImported = [];
    const misFetched = [];
    const misLs = makeMemoryStorage();
    const misSplitMod = {
        createSplitLoader(opts) {
            return {
                async compileMain(wasmUrl) {
                    await opts.fetch(wasmUrl);
                    return {};
                },
                async getManifest() {
                    await opts.fetch(opts.manifestUrl);
                    return {};
                },
                bindMain() {},
                destroy() {},
            };
        },
    };

    const misPromise = bootRune({
        navigator: {
            gpu: {
                requestAdapter() {
                    misCalled.resolve();
                    return misGate.promise;
                },
            },
        },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: misLs,
        eventTarget: makeEventTarget(),
        versions: splitVersions,
        fetch: async (url, init) => {
            misFetched.push({ url: String(url), signal: init?.signal });
            return { ok: true, status: 200, json: async () => ({}) };
        },
        importModule: async (spec) => {
            misImported.push(spec);
            if (spec.includes('chunk-loader.js')) return misSplitMod;
            return { default: async () => ({}) };
        },
    });

    await misCalled.promise;
    assert.equal(misFetched.length, 2);
    assert.equal(misFetched[0].signal.aborted, false);
    assert.equal(misFetched[1].signal.aborted, false);

    misGate.resolve(null);
    const misRes = await misPromise;
    assert.equal(misRes.variant, 'webgl');
    assert.equal(misFetched[0].signal.aborted, true);
    assert.equal(misFetched[1].signal.aborted, true);
    assert.deepEqual(misImported, [
        'https://example.test/app/chunk-loader.js?v=cl1',
        'https://example.test/app/app-webgl.js?v=lj',
    ]);
    assert.deepEqual(misFetched.slice(2).map((f) => f.url), [
        'https://example.test/app/app-webgl_bg.wasm?v=lw',
        'https://example.test/app/split-manifest-webgl.json?v=lm',
    ]);
    assert.equal(misLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgl');

    // 3. Repeat visit with remembered webgl predicts webgl directly without fetching webgpu wasm.
    const repeatFetched = [];
    const repeatRes = await bootRune({
        navigator: { gpu: { async requestAdapter() { return null; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: misLs,
        eventTarget: makeEventTarget(),
        versions: splitVersions,
        fetch: async (url) => {
            repeatFetched.push(String(url));
            return { ok: true, status: 200, json: async () => ({}) };
        },
        importModule: async (spec) => (spec.includes('chunk-loader.js') ? misSplitMod : { default: async () => ({}) }),
    });
    assert.equal(repeatRes.variant, 'webgl');
    assert.deepEqual(repeatFetched, [
        'https://example.test/app/app-webgl_bg.wasm?v=lw',
        'https://example.test/app/split-manifest-webgl.json?v=lm',
    ]);

    // 4. Split init error reload persists webgl in localStorage, and missing AbortController does not throw.
    const reloadLs = makeMemoryStorage({ [LAST_VARIANT_STORAGE_KEY]: 'webgpu' });
    let splitReloads = 0;
    const origAbort = globalThis.AbortController;
    globalThis.AbortController = undefined;
    try {
        const reloadRes = await bootRune({
            navigator: { gpu: { async requestAdapter() { return {}; } } },
            search: '',
            baseUrl: 'https://example.test/app',
            storage: makeMemoryStorage(),
            localStorage: reloadLs,
            eventTarget: makeEventTarget(),
            location: { reload() { splitReloads += 1; } },
            versions: splitVersions,
            fetch: async () => ({ ok: true, status: 200, json: async () => ({}) }),
            importModule: async (spec) => (spec.includes('chunk-loader.js')
                ? misSplitMod
                : { default: async () => { throw new Error('split init fail'); } }),
        });
        assert.equal(reloadRes.reloaded, true);
        assert.equal(splitReloads, 1);
        assert.equal(reloadLs.getItem(LAST_VARIANT_STORAGE_KEY), 'webgl');
    } finally {
        globalThis.AbortController = origAbort;
    }
});

test('bootRune speculatively fetches non-split wasm without speculatively importing js', async () => {
    const defer = () => {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    };

    // Match: wasm starts before requestAdapter resolves, js imports only after, init receives prefetched response.
    const called = defer();
    const gate = defer();
    const fetched = [];
    const imported = [];
    const initArgs = [];
    const sentinel = { ok: true, status: 200, tag: 'prefetched-wasm' };

    const bootPromise = bootRune({
        navigator: { gpu: { requestAdapter() { called.resolve(); return gate.promise; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        fetch: async (url, init) => {
            fetched.push({ url: String(url), signal: init?.signal });
            return sentinel;
        },
        importModule: async (spec) => {
            imported.push(spec);
            return { default: async (arg) => { initArgs.push(arg); } };
        },
    });

    await called.promise;
    assert.deepEqual(fetched.map((f) => f.url), ['https://example.test/app/app_bg.wasm']);
    assert.deepEqual(imported, []);

    gate.resolve({});
    const res = await bootPromise;
    assert.equal(res.variant, 'webgpu');
    assert.equal(fetched.length, 1);
    assert.deepEqual(imported, ['https://example.test/app/app.js']);
    assert.equal(initArgs.length, 1);
    assert.strictEqual(await initArgs[0].module_or_path, sentinel);

    // Misprediction: aborts speculative webgpu wasm fetch and never imports app.js.
    const misCalled = defer();
    const misGate = defer();
    const misFetched = [];
    const misImported = [];
    const misPromise = bootRune({
        navigator: { gpu: { requestAdapter() { misCalled.resolve(); return misGate.promise; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        fetch: async (url, init) => {
            misFetched.push({ url: String(url), signal: init?.signal });
            return sentinel;
        },
        importModule: async (spec) => {
            misImported.push(spec);
            return { default: async () => {} };
        },
    });

    await misCalled.promise;
    assert.equal(misFetched[0].signal.aborted, false);
    assert.deepEqual(misImported, []);

    misGate.resolve(null);
    const misRes = await misPromise;
    assert.equal(misRes.variant, 'webgl');
    assert.equal(misFetched[0].signal.aborted, true);
    assert.deepEqual(misImported, ['https://example.test/app/app-webgl.js']);
});

test('bootRune uses splitLoaderOptions.fetch for speculative and subsequent split fetches without touching globalThis.fetch', async () => {
    const defer = () => {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    };
    const chunkLoaderMod = await import('./web-chunk-loader.mjs');
    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
        return out;
    };
    const encodeStr = (s) => { const b = [...new TextEncoder().encode(s)]; return [...encodeU32(b.length), ...b]; };
    const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
    const encodeCustom = (name, text) => encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);
    const buildId = '1122334455667788';
    const mainBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(7, [1, ...encodeStr('memory'), 0x02, 0]),
        ...encodeCustom('rune_build_id', buildId),
    ]);
    const routeBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [1, ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('val'), 0x00, 0]),
        ...encodeSec(10, [1, 5, 0, 0x41, 0xcd, 0x00, 0x0b]),
    ]);
    const manifest = {
        build_id: buildId,
        main: { file: 'app_bg.wasm', raw_bytes: mainBytes.length },
        shared: null,
        chunks: [{ name: 'route', file: 'route.aaaaaaaaaaaa.wasm', raw_bytes: routeBytes.length, imports: ['main'], split_points: [] }],
    };
    const splitVersions = {
        chunkLoader: 'cl9',
        webgpu: { js: 'gj', wasm: 'gw', manifest: 'gm' },
        webgl: { js: 'lj', wasm: 'lw', manifest: 'lm' },
    };

    const origFetchDesc = Object.getOwnPropertyDescriptor(globalThis, 'fetch');
    const origWindowDesc = Object.getOwnPropertyDescriptor(globalThis, 'window');
    Object.defineProperty(globalThis, 'window', { configurable: true, value: {} });
    Object.defineProperty(globalThis, 'fetch', {
        configurable: true,
        value: () => { throw new Error('globalThis.fetch must not be called when splitLoaderOptions.fetch is supplied'); },
    });
    try {
        const adapterCalled = defer();
        const adapterGate = defer();
        const customCalls = [];
        const customFetch = async (url) => {
            const s = String(url);
            customCalls.push(s);
            const clean = s.split('?')[0];
            if (clean.endsWith('/split-manifest.json')) return { ok: true, status: 200, json: async () => manifest };
            if (clean.endsWith('/app_bg.wasm')) return { ok: true, status: 200, arrayBuffer: async () => mainBytes.buffer.slice(0) };
            if (clean.endsWith('/route.aaaaaaaaaaaa.wasm')) return { ok: true, status: 200, arrayBuffer: async () => routeBytes.buffer.slice(0) };
            return { ok: false, status: 404 };
        };

        const bootPromise = bootRune({
            navigator: { gpu: { requestAdapter() { adapterCalled.resolve(); return adapterGate.promise; } } },
            search: '',
            baseUrl: 'https://example.test/app',
            storage: makeMemoryStorage(),
            localStorage: makeMemoryStorage(),
            eventTarget: makeEventTarget(),
            global: {},
            versions: splitVersions,
            splitLoaderOptions: { fetch: customFetch },
            importModule: async (spec) => (spec.includes('chunk-loader.js')
                ? chunkLoaderMod
                : { default: async ({ module_or_path }) => (await WebAssembly.instantiate(module_or_path)).exports }),
        });

        await adapterCalled.promise;
        assert.deepEqual(customCalls, [
            'https://example.test/app/app_bg.wasm?v=gw',
            'https://example.test/app/split-manifest.json?v=gm',
        ]);

        adapterGate.resolve({});
        const res = await bootPromise;
        assert.equal(res.variant, 'webgpu');
        const route = await res.splitLoader.load('route');
        assert.equal(route.exports.val(), 77);
        assert.deepEqual(customCalls, [
            'https://example.test/app/app_bg.wasm?v=gw',
            'https://example.test/app/split-manifest.json?v=gm',
            'https://example.test/app/route.aaaaaaaaaaaa.wasm',
        ]);
        res.splitLoader.destroy();
    } finally {
        if (origFetchDesc) Object.defineProperty(globalThis, 'fetch', origFetchDesc);
        else delete globalThis.fetch;
        if (origWindowDesc) Object.defineProperty(globalThis, 'window', origWindowDesc);
        else delete globalThis.window;
    }
});

test('bootRune forwards top-level prefetchChunks to createSplitLoader unless splitLoaderOptions.prefetchChunks is set', async () => {
    const chunkLoaderMod = await import('./web-chunk-loader.mjs');
    const defer = () => {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    };
    const encodeU32 = (n) => {
        const out = [];
        let v = n >>> 0;
        do { let b = v & 0x7f; v >>>= 7; if (v) b |= 0x80; out.push(b); } while (v);
        return out;
    };
    const encodeStr = (s) => { const b = [...new TextEncoder().encode(s)]; return [...encodeU32(b.length), ...b]; };
    const encodeSec = (id, p) => [id, ...encodeU32(p.length), ...p];
    const encodeCustom = (name, text) => encodeSec(0, [...encodeStr(name), ...new TextEncoder().encode(text)]);
    const buildId = 'aabbccddeeff0011';
    const mainBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(7, [1, ...encodeStr('memory'), 0x02, 0]),
        ...encodeCustom('rune_build_id', buildId),
    ]);
    const routeBytes = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [1, ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('val'), 0x00, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, 9, 0x0b]),
    ]);
    const manifest = {
        build_id: buildId,
        main: { file: 'app_bg.wasm', raw_bytes: mainBytes.length },
        shared: null,
        chunks: [
            { name: 'route', file: 'route.111111111111.wasm', raw_bytes: routeBytes.length, imports: ['main'], split_points: [] },
            { name: 'other', file: 'other.222222222222.wasm', raw_bytes: routeBytes.length, imports: ['main'], split_points: [] },
        ],
    };
    const splitVersions = {
        chunkLoader: 'cl10',
        webgpu: { js: 'gj', wasm: 'gw', manifest: 'gm' },
        webgl: { js: 'lj', wasm: 'lw', manifest: 'lm' },
    };

    const routeFetched = defer();
    const calls = [];
    const res = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        global: {},
        versions: splitVersions,
        prefetchChunks: ['route'],
        fetch: async (url) => {
            const clean = String(url).split('?')[0];
            calls.push(clean);
            if (clean.endsWith('/split-manifest.json')) return { ok: true, status: 200, json: async () => manifest };
            if (clean.endsWith('/app_bg.wasm')) return { ok: true, status: 200, arrayBuffer: async () => mainBytes.buffer.slice(0) };
            if (clean.endsWith('/route.111111111111.wasm')) {
                routeFetched.resolve();
                return { ok: true, status: 200, arrayBuffer: async () => routeBytes.buffer.slice(0) };
            }
            return { ok: false, status: 404 };
        },
        importModule: async (spec) => (spec.includes('chunk-loader.js')
            ? chunkLoaderMod
            : { default: async ({ module_or_path }) => (await WebAssembly.instantiate(module_or_path)).exports }),
    });
    await routeFetched.promise;
    const loaded = await res.splitLoader.load('route');
    assert.equal(loaded.exports.val(), 9);
    assert.equal(calls.filter((u) => u.endsWith('/route.111111111111.wasm')).length, 1);
    res.splitLoader.destroy();

    // Explicit splitLoaderOptions.prefetchChunks takes precedence over top-level prefetchChunks.
    let seenOpts = null;
    const overrideRes = await bootRune({
        navigator: { gpu: { async requestAdapter() { return {}; } } },
        search: '',
        baseUrl: 'https://example.test/app',
        storage: makeMemoryStorage(),
        localStorage: makeMemoryStorage(),
        eventTarget: makeEventTarget(),
        versions: splitVersions,
        prefetchChunks: ['route'],
        slotMap: { 2: 'top_fn' },
        slotMapUrl: 'https://example.test/app/top-slots.tsv',
        splitLoaderOptions: { prefetchChunks: ['other'], slotMapUrl: 'https://example.test/app/override-slots.tsv' },
        fetch: async () => ({ ok: true, status: 200, json: async () => ({}) }),
        importModule: async (spec) => (spec.includes('chunk-loader.js')
            ? {
                createSplitLoader(opts) {
                    seenOpts = opts;
                    return { compileMain: async () => ({}), getManifest: async () => ({}), bindMain() {}, destroy() {} };
                },
            }
            : { default: async () => ({}) }),
    });
    assert.deepEqual(seenOpts.prefetchChunks, ['other']);
    assert.deepEqual(seenOpts.slotMap, { 2: 'top_fn' });
    assert.equal(seenOpts.slotMapUrl, 'https://example.test/app/override-slots.tsv');
    assert.equal(overrideRes.variant, 'webgpu');
});

test('bootRune resolves per-variant slotMap and slotMapUrl for WebGL fallback builds (#14101)', async () => {
    const splitVersions = {
        chunkLoader: 'cl10',
        webgpu: { js: 'gj', wasm: 'gw', manifest: 'gm' },
        webgl: { js: 'lj', wasm: 'lw', manifest: 'lm' },
    };
    const captureWebglOpts = async (extra) => {
        let seen = null;
        const res = await bootRune({
            navigator: {},
            search: '',
            baseUrl: 'https://example.test/app',
            storage: makeMemoryStorage(),
            localStorage: makeMemoryStorage(),
            eventTarget: makeEventTarget(),
            versions: splitVersions,
            fetch: async () => ({ ok: true, status: 200, json: async () => ({}) }),
            importModule: async (spec) => (spec.includes('chunk-loader.js')
                ? {
                    createSplitLoader(opts) {
                        seen = opts;
                        return { compileMain: async () => ({}), getManifest: async () => ({}), bindMain() {}, destroy() {} };
                    },
                }
                : { default: async () => ({}) }),
            ...extra,
        });
        assert.equal(res.variant, 'webgl');
        return seen;
    };

    // Single URL derives the `-webgl` filename matching `web-build.sh --dual-gpu --slots-out`, preserving query/hash.
    const derived = await captureWebglOpts({
        slotMapUrl: 'https://example.test/app/slots.tsv?v=abc#frag',
    });
    assert.equal(derived.slotMapUrl, 'https://example.test/app/slots-webgl.tsv?v=abc#frag');
    assert.equal('slotMap' in derived, false);

    // Explicit `{ webgpu, webgl }` objects select only the matching variant's map/URL.
    const explicit = await captureWebglOpts({
        slotMapUrl: { webgpu: 'slots.tsv', webgl: 'custom-gl-slots.tsv' },
        slotMap: { webgpu: { 2: 'gpu_fn' }, webgl: { 7: 'gl_fn' } },
    });
    assert.equal(explicit.slotMapUrl, 'custom-gl-slots.tsv');
    assert.deepEqual(explicit.slotMap, { 7: 'gl_fn' });

    // An untagged inline slot map (WebGPU table slots) is not reused on the WebGL binary.
    const untaggedInline = await captureWebglOpts({
        slotMap: { 2: 'gpu_only_fn' },
    });
    assert.equal('slotMap' in untaggedInline, false);
});