import assert from 'node:assert/strict';
import test from 'node:test';

const LOADER_URL = new URL('./web-loader.mjs', import.meta.url);
import {
    FALLBACK_ATTEMPTED_KEY,
    FALLBACK_STORAGE_KEY,
    FORCE_WEBGL_GLOBAL,
    WEBGPU_READY_GLOBAL,
    attachInitFallbackReload,
    bootRune,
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
