// Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`.
// Probes `navigator.gpu` before fetching any wasm so WebGPU browsers load only the slim
// `app.js` / `app_bg.wasm` build, while browsers without a working WebGPU adapter load
// `app-webgl.js` / `app-webgl_bg.wasm` directly.

export const FALLBACK_STORAGE_KEY = 'rune:gpu-fallback-webgl';
export const FALLBACK_ATTEMPTED_KEY = 'rune:gpu-fallback-webgl-attempted';
export const FORCE_WEBGL_GLOBAL = '__runeForceWebGL';
export const WEBGPU_READY_GLOBAL = '__runeWebGpuReady';

const BUILD_VERSIONS = null;

function safeSessionStorage(storage) {
    if (storage !== undefined) return storage;
    try {
        return typeof globalThis.sessionStorage === 'object' ? globalThis.sessionStorage : null;
    } catch {
        return null;
    }
}

function resolveGlobal(options) {
    const target = options.global !== undefined ? options.global : globalThis;
    return target && typeof target === 'object' ? target : null;
}

function clearFallbackMarkers(storage) {
    if (!storage) return;
    try {
        storage.removeItem(FALLBACK_STORAGE_KEY);
        storage.removeItem(FALLBACK_ATTEMPTED_KEY);
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts).
    }
}

function applyRendererHint(variant, options) {
    const target = resolveGlobal(options);
    if (!target) return;
    try {
        if (variant === 'webgl') {
            target[FORCE_WEBGL_GLOBAL] = true;
        } else if (FORCE_WEBGL_GLOBAL in target) {
            delete target[FORCE_WEBGL_GLOBAL];
        }
    } catch {
        // Ignore non-writable or frozen global objects.
    }
}

function installWebGpuReadyHook(options, onReady) {
    const target = resolveGlobal(options);
    if (!target) return () => {};
    try {
        target[WEBGPU_READY_GLOBAL] = onReady;
    } catch {
        return () => {};
    }
    return () => {
        try {
            if (target[WEBGPU_READY_GLOBAL] === onReady) {
                delete target[WEBGPU_READY_GLOBAL];
            }
        } catch {
            // Ignore non-writable or frozen global objects.
        }
    };
}

function clearWebGpuReadyGlobal(options) {
    const target = resolveGlobal(options);
    if (!target) return;
    try {
        if (WEBGPU_READY_GLOBAL in target) {
            delete target[WEBGPU_READY_GLOBAL];
        }
    } catch {
        // Ignore non-writable or frozen global objects.
    }
}

function parseRendererOverride(search) {
    if (typeof search !== 'string' || !search) return null;
    const raw = new URLSearchParams(search).get('renderer');
    if (typeof raw !== 'string') return null;
    const value = raw.trim().toLowerCase();
    if (value === 'webgl' || value === 'webgl2') return 'webgl';
    if (value === 'webgpu') return 'webgpu';
    return null;
}

/**
 * Picks `'webgpu'` or `'webgl'` without fetching either wasm binary.
 *
 * Precedence:
 * 1. Explicit `?renderer=webgl` / `?renderer=webgl2` / `?renderer=webgpu` query override.
 * 2. One-shot `sessionStorage` fallback marker written after a `runegpufallback` (`init`) reload.
 * 3. Runtime WebGPU probe (`navigator.gpu && await navigator.gpu.requestAdapter()`).
 */
export async function selectGpuVariant(options = {}) {
    const nav = options.navigator !== undefined ? options.navigator : globalThis.navigator;
    const search = options.search !== undefined ? options.search : (globalThis.location?.search ?? '');
    const storage = safeSessionStorage(options.storage);

    const override = parseRendererOverride(search);
    if (override) {
        if (override === 'webgpu') {
            clearFallbackMarkers(storage);
        }
        return { variant: override, reason: 'query-override' };
    }

    try {
        if (storage && storage.getItem(FALLBACK_STORAGE_KEY) === '1') {
            storage.removeItem(FALLBACK_STORAGE_KEY);
            return { variant: 'webgl', reason: 'fallback-reload' };
        }
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts).
    }

    const gpu = nav?.gpu;
    if (!gpu || typeof gpu.requestAdapter !== 'function') {
        return { variant: 'webgl', reason: 'no-navigator-gpu' };
    }

    try {
        const adapter = await gpu.requestAdapter();
        if (adapter) {
            return { variant: 'webgpu', reason: 'webgpu-adapter' };
        }
        return { variant: 'webgl', reason: 'no-adapter' };
    } catch (error) {
        return { variant: 'webgl', reason: 'adapter-error', error };
    }
}

/**
 * Returns the JS module and wasm binary paths for a chosen variant.
 */
export function variantPaths(variant, { baseUrl = '.', cacheBust, versions = BUILD_VERSIONS } = {}) {
    const base = baseUrl.endsWith('/') ? baseUrl.slice(0, -1) : baseUrl;
    const key = variant === 'webgl' ? 'webgl' : 'webgpu';
    const stem = key === 'webgl' ? 'app-webgl' : 'app';
    const hasCacheBust = cacheBust !== undefined && cacheBust !== null && cacheBust !== '';
    const entry = !hasCacheBust && versions && typeof versions === 'object' ? versions[key] : null;
    const jsVersion = hasCacheBust ? cacheBust : entry?.js;
    const wasmVersion = hasCacheBust ? cacheBust : entry?.wasm;
    const jsSuffix = jsVersion !== undefined && jsVersion !== null && jsVersion !== ''
        ? `?v=${encodeURIComponent(String(jsVersion))}`
        : '';
    const wasmSuffix = wasmVersion !== undefined && wasmVersion !== null && wasmVersion !== ''
        ? `?v=${encodeURIComponent(String(wasmVersion))}`
        : '';
    return {
        variant: key,
        js: `${base}/${stem}.js${jsSuffix}`,
        wasm: `${base}/${stem}_bg.wasm${wasmSuffix}`,
    };
}

/**
 * Listens for a bubbling `runegpufallback` event at the `init` stage and performs a one-shot
 * reload into the WebGL2 variant so a page whose WebGPU adapter was rejected at startup
 * (for example a software adapter or device-creation failure) can recover onto hardware WebGL2
 * without risking a reload loop.
 */
export function attachInitFallbackReload(options = {}) {
    const target = options.eventTarget !== undefined
        ? options.eventTarget
        : (typeof globalThis.window !== 'undefined' ? globalThis.window : null);
    const loc = options.location !== undefined ? options.location : globalThis.location;
    const storage = safeSessionStorage(options.storage);
    if (!target || typeof target.addEventListener !== 'function') {
        return () => {};
    }

    const onFallback = (event) => {
        if (event?.detail?.stage !== 'init') return;
        if (!storage || typeof loc?.reload !== 'function') return;
        try {
            if (storage.getItem(FALLBACK_ATTEMPTED_KEY) === '1') return;
            storage.setItem(FALLBACK_STORAGE_KEY, '1');
            storage.setItem(FALLBACK_ATTEMPTED_KEY, '1');
        } catch {
            return;
        }
        options.onFallback?.(event);
        event.preventDefault?.();
        loc.reload();
    };

    target.addEventListener('runegpufallback', onFallback);
    return () => target.removeEventListener?.('runegpufallback', onFallback);
}

function resolveWasmUrl(wasmPath) {
    if (wasmPath.startsWith('/') || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(wasmPath)) {
        return wasmPath;
    }
    return new URL(wasmPath, import.meta.url).href;
}

async function loadVariant(variant, options) {
    applyRendererHint(variant, options);
    const paths = variantPaths(variant, options);
    const importModule = options.importModule ?? ((specifier) => import(specifier));
    const mod = await importModule(paths.js);
    const init = mod?.default;
    if (typeof init !== 'function') {
        throw new Error(`Rune variant ${paths.js} did not export a default init function`);
    }
    await (paths.wasm.includes('?v=') ? init({ module_or_path: resolveWasmUrl(paths.wasm) }) : init());
    return paths;
}

/**
 * Selects and boots either the slim WebGPU build (`app.js`) or the WebGL2 fallback build
 * (`app-webgl.js`). In the WebGPU happy path, the WebGL2 bundle is never fetched. If loading
 * or initializing the auto-selected WebGPU build throws, gracefully falls back to WebGL2.
 */
export async function bootRune(options = {}) {
    const selection = await selectGpuVariant(options);
    const storage = safeSessionStorage(options.storage);
    const allowFallback = selection.variant === 'webgpu'
        && selection.reason !== 'query-override'
        && options.fallbackOnError !== false;

    let detachFallback = null;
    let detachReadyHook = null;
    let fallbackTriggered = false;
    if (allowFallback) {
        detachFallback = attachInitFallbackReload({
            ...options,
            onFallback: (event) => {
                fallbackTriggered = true;
                detachReadyHook?.();
                options.onFallback?.(event);
            },
        });
    }

    // Clear fallback markers only once Rune confirms a live WebGPU device is ready (via
    // health.js's watchGpu hook), never on bare Wasm module init, so an async WebGPU device
    // failure after init() resolves cannot re-arm a reload loop.
    if (selection.variant === 'webgpu' && selection.reason !== 'query-override') {
        const onReady = () => {
            if (fallbackTriggered) return;
            clearFallbackMarkers(storage);
            detachReadyHook?.();
            options.onWebGpuReady?.();
        };
        detachReadyHook = installWebGpuReadyHook(options, onReady);
    } else {
        clearWebGpuReadyGlobal(options);
    }

    try {
        const paths = await loadVariant(selection.variant, options);
        return { ...selection, paths };
    } catch (primaryError) {
        detachFallback?.();
        detachReadyHook?.();
        if (!allowFallback) {
            throw primaryError;
        }
        const paths = await loadVariant('webgl', options);
        return { variant: 'webgl', reason: 'webgpu-init-error', error: primaryError, paths };
    }
}
