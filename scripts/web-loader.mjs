// Runtime GPU variant loader for `scripts/web-build.sh --dual-gpu`.
// After checking WebAssembly support, predicts the variant and starts speculative fetches
// in parallel with `navigator.gpu.requestAdapter()` (remembering the resolved variant in
// `localStorage`), aborting and discarding speculative responses on misprediction.

export const FALLBACK_STORAGE_KEY = 'rune:gpu-fallback-webgl';
export const FALLBACK_ATTEMPTED_KEY = 'rune:gpu-fallback-webgl-attempted';
export const LAST_VARIANT_STORAGE_KEY = 'rune:last-gpu-variant';
export const FORCE_WEBGL_GLOBAL = '__runeForceWebGL';
export const WEBGPU_READY_GLOBAL = '__runeWebGpuReady';
export const SPLIT_FALLBACK_STAGES = Object.freeze(['init', 'shader', 'handover_timeout', 'device_lost']);

const BUILD_VERSIONS = null;
const BUILD_WASM_FEATURES = null;

export const DEFAULT_WASM_FEATURES = Object.freeze([
    'mutable-globals',
    'sign-ext',
    'nontrapping-float-to-int',
    'multivalue',
    'bulk-memory',
    'reference-types',
]);

export const MVP_WASM_BYTES = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);

function wasmModule(...body) {
    return new Uint8Array([...MVP_WASM_BYTES, ...body]);
}

export const WASM_FEATURE_PROBES = Object.freeze({
    // (global (export "a") (mut i32) (i32.const 0))
    'mutable-globals': wasmModule(
        0x06, 0x06, 0x01, 0x7f, 0x01, 0x41, 0x00, 0x0b,
        0x07, 0x05, 0x01, 0x01, 0x61, 0x03, 0x00,
    ),
    // (func (result i32) i32.const 0 i32.extend8_s)
    'sign-ext': wasmModule(
        0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x07, 0x01, 0x05, 0x00, 0x41, 0x00, 0xc0, 0x0b,
    ),
    // (func (param f32) (result i32) local.get 0 i32.trunc_sat_f32_s)
    'nontrapping-float-to-int': wasmModule(
        0x01, 0x06, 0x01, 0x60, 0x01, 0x7d, 0x01, 0x7f,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x08, 0x01, 0x06, 0x00, 0x20, 0x00, 0xfc, 0x00, 0x0b,
    ),
    // (func (result i32 i32) i32.const 0 i32.const 0)
    'multivalue': wasmModule(
        0x01, 0x06, 0x01, 0x60, 0x00, 0x02, 0x7f, 0x7f,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x08, 0x01, 0x06, 0x00, 0x41, 0x00, 0x41, 0x00, 0x0b,
    ),
    // (memory 1) (func i32.const 0 i32.const 0 i32.const 0 memory.fill)
    'bulk-memory': wasmModule(
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x05, 0x03, 0x01, 0x00, 0x01,
        0x0a, 0x0d, 0x01, 0x0b, 0x00, 0x41, 0x00, 0x41, 0x00, 0x41, 0x00, 0xfc, 0x0b, 0x00, 0x0b,
    ),
    // (func (result externref) ref.null extern)
    'reference-types': wasmModule(
        0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x6f,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x06, 0x01, 0x04, 0x00, 0xd0, 0x6f, 0x0b,
    ),
    // (global i32 (i32.add (i32.const 1) (i32.const 2)))
    'extended-const': wasmModule(
        0x06, 0x09, 0x01, 0x7f, 0x00, 0x41, 0x01, 0x41, 0x02, 0x6a, 0x0b,
    ),
    // (func (result v128) i32.const 0 i8x16.splat)
    'simd128': wasmModule(
        0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7b,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x08, 0x01, 0x06, 0x00, 0x41, 0x00, 0xfd, 0x0f, 0x0b,
    ),
    // (func (param v128) (result v128) local.get 0 i32x4.relaxed_trunc_f32x4_s)
    'relaxed-simd': wasmModule(
        0x01, 0x06, 0x01, 0x60, 0x01, 0x7b, 0x01, 0x7b,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0xfd, 0x81, 0x02, 0x0b,
    ),
    // (func return_call 0)
    'tail-call': wasmModule(
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x06, 0x01, 0x04, 0x00, 0x12, 0x00, 0x0b,
    ),
    // (tag) (func try_table (catch_all 0) end)
    'exception-handling': wasmModule(
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x0d, 0x03, 0x01, 0x00, 0x00,
        0x0a, 0x0a, 0x01, 0x08, 0x00, 0x1f, 0x40, 0x01, 0x02, 0x00, 0x0b, 0x0b,
    ),
    // (memory 1 1 shared)
    'threads': wasmModule(
        0x05, 0x04, 0x01, 0x03, 0x01, 0x01,
    ),
    // (func i64.const 0 i64.const 0 i64.mul_wide_u drop drop)
    'wide-arithmetic': wasmModule(
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x02, 0x01, 0x00,
        0x0a, 0x0c, 0x01, 0x0a, 0x00, 0x42, 0x00, 0x42, 0x00, 0xfc, 0x16, 0x1a, 0x1a, 0x0b,
    ),
});

const REQUIRED_WASM_APIS = Object.freeze(['validate', 'compile', 'instantiate']);
const CSP_WASM_ERROR_RE = /content security policy|wasm-unsafe-eval|wasm-eval|unsafe-eval|\bcsp\b/i;

function formatWasmUnsupportedMessage(reason, unsupported) {
    switch (reason) {
        case 'no-webassembly':
            return 'WebAssembly is not supported in this browser.';
        case 'incomplete-webassembly':
            return `WebAssembly is incomplete in this browser (missing: ${unsupported.join(', ')}).`;
        case 'invalid-mvp':
            return 'WebAssembly failed minimal module validation in this browser.';
        case 'csp-blocked':
            return "WebAssembly compilation is blocked by Content Security Policy (allow 'wasm-unsafe-eval' in script-src).";
        case 'compile-blocked':
            return 'WebAssembly compilation is blocked in this browser.';
        case 'missing-features':
            return `Browser is missing required WebAssembly features: ${unsupported.join(', ')}.`;
        default:
            return `WebAssembly is not supported (${reason}).`;
    }
}

export class WasmUnsupportedError extends Error {
    constructor(reason, unsupported = [], options = {}) {
        const list = Object.freeze([...unsupported]);
        const message = options.message ?? formatWasmUnsupportedMessage(reason, list);
        super(message, options.cause !== undefined ? { cause: options.cause } : undefined);
        this.name = 'WasmUnsupportedError';
        this.code = 'WASM_UNSUPPORTED';
        this.reason = reason;
        this.unsupported = list;
        if (options.cause !== undefined && this.cause === undefined) {
            this.cause = options.cause;
        }
    }
}

function resolveWebAssembly(options) {
    if (Object.prototype.hasOwnProperty.call(options, 'webAssembly')) {
        return options.webAssembly;
    }
    try {
        return globalThis.WebAssembly;
    } catch {
        return undefined;
    }
}

/**
 * Checks that WebAssembly is present, exposes `validate`/`compile`/`instantiate`, permits
 * compiling and instantiating a minimal 8-byte module (detecting CSP `wasm-unsafe-eval` blocks),
 * and validates every required WebAssembly feature probe before fetching any app binary.
 */
export async function checkWasmSupport(options = {}) {
    const wasm = resolveWebAssembly(options);
    const features = options.wasmFeatures ?? BUILD_WASM_FEATURES ?? DEFAULT_WASM_FEATURES;

    if (!wasm || typeof wasm !== 'object') {
        return { supported: false, reason: 'no-webassembly', unsupported: Object.freeze(['webassembly']) };
    }

    const missingApis = [];
    for (const api of REQUIRED_WASM_APIS) {
        if (typeof wasm[api] !== 'function') {
            missingApis.push(`WebAssembly.${api}`);
        }
    }
    if (missingApis.length > 0) {
        return { supported: false, reason: 'incomplete-webassembly', unsupported: Object.freeze(missingApis) };
    }

    try {
        if (wasm.validate(MVP_WASM_BYTES) !== true) {
            return { supported: false, reason: 'invalid-mvp', unsupported: Object.freeze(['webassembly']) };
        }
    } catch (cause) {
        return { supported: false, reason: 'invalid-mvp', unsupported: Object.freeze(['webassembly']), error: cause };
    }

    try {
        await wasm.instantiate(MVP_WASM_BYTES);
    } catch (cause) {
        const isCsp = CSP_WASM_ERROR_RE.test(String(cause?.message ?? cause));
        return isCsp
            ? { supported: false, reason: 'csp-blocked', unsupported: Object.freeze(['wasm-unsafe-eval']), error: cause }
            : { supported: false, reason: 'compile-blocked', unsupported: Object.freeze(['webassembly']), error: cause };
    }

    const unsupported = [];
    for (const feature of features) {
        const probe = Object.prototype.hasOwnProperty.call(WASM_FEATURE_PROBES, feature)
            ? WASM_FEATURE_PROBES[feature]
            : null;
        if (!probe) {
            unsupported.push(feature);
            continue;
        }
        try {
            if (wasm.validate(probe) !== true) {
                unsupported.push(feature);
            }
        } catch {
            unsupported.push(feature);
        }
    }
    if (unsupported.length > 0) {
        return { supported: false, reason: 'missing-features', unsupported: Object.freeze(unsupported) };
    }

    return { supported: true, reason: 'ok', unsupported: Object.freeze([]) };
}

function safeSessionStorage(storage) {
    if (storage !== undefined) return storage;
    try {
        return typeof globalThis.sessionStorage === 'object' ? globalThis.sessionStorage : null;
    } catch {
        return null;
    }
}

/**
 * Returns `options.localStorage` when explicitly supplied, or `globalThis.localStorage` in browser
 * contexts. Returns `null` when both `window` and `document` are absent so Node 22/24's throwing
 * `globalThis.localStorage` getter is never touched outside a browser, and swallows storage errors.
 */
export function safeLocalStorage(options) {
    if (options && typeof options === 'object' && options.localStorage !== undefined) {
        return options.localStorage;
    }
    if (typeof globalThis.window === 'undefined' && typeof globalThis.document === 'undefined') {
        return null;
    }
    try {
        return typeof globalThis.localStorage === 'object' ? globalThis.localStorage : null;
    } catch {
        return null;
    }
}

function rememberGpuVariant(variant, options) {
    if (variant !== 'webgpu' && variant !== 'webgl') return;
    const ls = safeLocalStorage(options);
    if (!ls) return;
    try {
        ls.setItem(LAST_VARIANT_STORAGE_KEY, variant);
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts or quota).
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
 * Synchronously predicts `'webgpu'` or `'webgl'` for speculative preloading without awaiting
 * `navigator.gpu.requestAdapter()` or consuming the one-shot fallback marker.
 *
 * Precedence:
 * 1. Explicit `?renderer=webgl` / `?renderer=webgl2` / `?renderer=webgpu` query override.
 * 2. One-shot `sessionStorage` fallback marker (`FALLBACK_STORAGE_KEY === '1'`) -> `'webgl'`.
 * 3. Absent `navigator.gpu` or `requestAdapter` -> `'webgl'`.
 * 4. Remembered `localStorage` variant (`LAST_VARIANT_STORAGE_KEY` `'webgl'` or `'webgpu'`).
 * 5. Default when `navigator.gpu.requestAdapter` is available -> `'webgpu'`.
 */
export function predictGpuVariant(options = {}) {
    const nav = options.navigator !== undefined ? options.navigator : globalThis.navigator;
    const search = options.search !== undefined ? options.search : (globalThis.location?.search ?? '');
    const override = parseRendererOverride(search);
    if (override) return override;

    const storage = safeSessionStorage(options.storage);
    try {
        if (storage && storage.getItem(FALLBACK_STORAGE_KEY) === '1') {
            return 'webgl';
        }
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts).
    }

    const gpu = nav?.gpu;
    if (!gpu || typeof gpu.requestAdapter !== 'function') {
        return 'webgl';
    }

    const ls = safeLocalStorage(options);
    try {
        const remembered = ls?.getItem(LAST_VARIANT_STORAGE_KEY);
        if (remembered === 'webgl' || remembered === 'webgpu') {
            return remembered;
        }
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts).
    }

    return 'webgpu';
}

/**
 * Picks `'webgpu'` or `'webgl'` without fetching either wasm binary, and persists non-override
 * outcomes to `localStorage` under `LAST_VARIANT_STORAGE_KEY` for future preload predictions.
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
            rememberGpuVariant('webgl', options);
            return { variant: 'webgl', reason: 'fallback-reload' };
        }
    } catch {
        // Ignore storage errors (e.g. restricted private browsing contexts).
    }

    const gpu = nav?.gpu;
    if (!gpu || typeof gpu.requestAdapter !== 'function') {
        rememberGpuVariant('webgl', options);
        return { variant: 'webgl', reason: 'no-navigator-gpu' };
    }

    try {
        const adapter = await gpu.requestAdapter();
        if (adapter) {
            rememberGpuVariant('webgpu', options);
            return { variant: 'webgpu', reason: 'webgpu-adapter' };
        }
        rememberGpuVariant('webgl', options);
        return { variant: 'webgl', reason: 'no-adapter' };
    } catch (error) {
        rememberGpuVariant('webgl', options);
        return { variant: 'webgl', reason: 'adapter-error', error };
    }
}

function versionSuffix(version) {
    return version !== undefined && version !== null && version !== ''
        ? `?v=${encodeURIComponent(String(version))}`
        : '';
}

/**
 * Returns the JS module and wasm binary paths (plus split manifest and chunk loader paths for
 * split builds) for a chosen variant.
 */
export function variantPaths(variant, { baseUrl = '.', cacheBust, versions = BUILD_VERSIONS, split = false } = {}) {
    const base = baseUrl.endsWith('/') ? baseUrl.slice(0, -1) : baseUrl;
    const key = variant === 'webgl' ? 'webgl' : 'webgpu';
    const stem = key === 'webgl' ? 'app-webgl' : 'app';
    const hasCacheBust = cacheBust !== undefined && cacheBust !== null && cacheBust !== '';
    const versionEntry = versions && typeof versions === 'object' ? versions[key] : null;
    const entry = !hasCacheBust ? versionEntry : null;
    const isSplit = Boolean(split || versionEntry?.manifest);
    const immutable = !hasCacheBust && Boolean(versions && typeof versions === 'object' && versions.immutable === true);
    const jsVersion = hasCacheBust ? cacheBust : entry?.js;
    const wasmVersion = hasCacheBust ? cacheBust : entry?.wasm;
    const assetUrl = (name, ext, ver) => (immutable && ver ? `${base}/${name}.${ver}.${ext}` : `${base}/${name}.${ext}${versionSuffix(ver)}`);
    const out = {
        variant: key,
        js: assetUrl(stem, 'js', jsVersion),
        wasm: assetUrl(`${stem}_bg`, 'wasm', wasmVersion),
    };
    if (isSplit) {
        const manifestStem = key === 'webgl' ? 'split-manifest-webgl' : 'split-manifest';
        const manifestVersion = hasCacheBust ? cacheBust : entry?.manifest;
        const chunkLoaderVersion = hasCacheBust
            ? cacheBust
            : (entry?.chunkLoader ?? (!hasCacheBust && versions && typeof versions === 'object' ? versions.chunkLoader : null));
        out.manifest = assetUrl(manifestStem, 'json', manifestVersion);
        out.chunkLoader = assetUrl('chunk-loader', 'js', chunkLoaderVersion);
    }
    return out;
}

/**
 * Listens for a bubbling `runegpufallback` event at configured stage(s) (default `['init']`, or
 * `SPLIT_FALLBACK_STAGES` for split builds) and performs a one-shot reload into the WebGL2
 * variant so a page whose WebGPU adapter/device fails can recover onto hardware WebGL2 without
 * risking a reload loop.
 */
export function attachInitFallbackReload(options = {}) {
    const target = options.eventTarget !== undefined
        ? options.eventTarget
        : (typeof globalThis.window !== 'undefined' ? globalThis.window : null);
    const loc = options.location !== undefined ? options.location : globalThis.location;
    const storage = safeSessionStorage(options.storage);
    const stages = Array.isArray(options.stages) && options.stages.length > 0 ? options.stages : ['init'];
    if (!target || typeof target.addEventListener !== 'function') {
        return () => {};
    }

    const onFallback = (event) => {
        if (!stages.includes(event?.detail?.stage)) return;
        if (!storage || typeof loc?.reload !== 'function') return;
        try {
            if (storage.getItem(FALLBACK_ATTEMPTED_KEY) === '1') return;
            storage.setItem(FALLBACK_STORAGE_KEY, '1');
            storage.setItem(FALLBACK_ATTEMPTED_KEY, '1');
        } catch {
            return;
        }
        rememberGpuVariant('webgl', options);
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

function isSlotMapUrlValue(value) {
    if (value instanceof URL) {
        return true;
    }
    if (typeof value !== 'string') {
        return false;
    }
    const trimmed = value.trim();
    if (!trimmed) {
        return false;
    }
    return !(
        trimmed.includes('\n')
        || trimmed.includes('\r')
        || trimmed.includes('\t')
        || trimmed.startsWith('#')
        || trimmed.startsWith('{')
    );
}

function isPerVariantSlotOption(value) {
    return Boolean(
        value
        && typeof value === 'object'
        && !(value instanceof Map)
        && !(value instanceof URL)
        && !Array.isArray(value)
        && ('webgpu' in value || 'webgl' in value),
    );
}

function suffixWebglSlotMapUrl(rawUrl) {
    const urlStr = rawUrl instanceof URL ? rawUrl.href : String(rawUrl);
    const hashIdx = urlStr.indexOf('#');
    const hash = hashIdx >= 0 ? urlStr.slice(hashIdx) : '';
    const beforeHash = hashIdx >= 0 ? urlStr.slice(0, hashIdx) : urlStr;
    const queryIdx = beforeHash.indexOf('?');
    const query = queryIdx >= 0 ? beforeHash.slice(queryIdx) : '';
    const pathname = queryIdx >= 0 ? beforeHash.slice(0, queryIdx) : beforeHash;
    const slashIdx = pathname.lastIndexOf('/');
    const dir = slashIdx >= 0 ? pathname.slice(0, slashIdx + 1) : '';
    const base = slashIdx >= 0 ? pathname.slice(slashIdx + 1) : pathname;
    if (!base || /-webgl(?:\.[^.]+)?$/.test(base)) {
        return urlStr;
    }
    const dotIdx = base.lastIndexOf('.');
    const renamed = dotIdx > 0
        ? `${base.slice(0, dotIdx)}-webgl${base.slice(dotIdx)}`
        : `${base}-webgl`;
    return `${dir}${renamed}${query}${hash}`;
}

function resolveVariantSlotMapUrl(value, variant) {
    if (value === undefined || value === null) {
        return undefined;
    }
    if (isPerVariantSlotOption(value)) {
        return value[variant];
    }
    return variant === 'webgl' ? suffixWebglSlotMapUrl(value) : value;
}

function resolveVariantSlotMap(value, variant) {
    if (value === undefined || value === null) {
        return undefined;
    }
    if (isPerVariantSlotOption(value)) {
        return value[variant];
    }
    if (isSlotMapUrlValue(value)) {
        return variant === 'webgl' ? suffixWebglSlotMapUrl(value) : value;
    }
    // An untagged inline slot map only matches one binary's Table(0) slots; avoid misattributing
    // WebGPU slots on the WebGL fallback binary unless keyed by `{ webgpu, webgl }`.
    return variant === 'webgpu' ? value : undefined;
}

function requestUrlKey(input) {
    if (typeof input === 'string') return input;
    if (input instanceof URL) return input.href;
    if (input && typeof input === 'object' && typeof input.url === 'string') return input.url;
    return String(input);
}

async function loadVariant(variant, options, internal = {}) {
    applyRendererHint(variant, options);
    const paths = variantPaths(variant, options);
    const importModule = options.importModule ?? ((specifier) => import(specifier));

    if (paths.manifest && paths.chunkLoader) {
        const chunkLoaderMod = await (
            internal.chunkLoaderPromise && internal.chunkLoaderPath === paths.chunkLoader
                ? internal.chunkLoaderPromise
                : importModule(paths.chunkLoader)
        );
        const createSplitLoader = chunkLoaderMod?.createSplitLoader;
        if (typeof createSplitLoader !== 'function') {
            throw new Error(`Rune split loader ${paths.chunkLoader} did not export createSplitLoader`);
        }
        const resolvedSplitFetch = internal.splitFetch !== undefined
            ? internal.splitFetch
            : (options.splitLoaderOptions?.fetch !== undefined ? options.splitLoaderOptions.fetch : options.fetch);
        const splitOpts = {
            ...(options.splitLoaderOptions ?? {}),
            ...(resolvedSplitFetch !== undefined ? { fetch: resolvedSplitFetch } : {}),
            ...(options.crypto !== undefined ? { crypto: options.crypto } : {}),
            ...(options.global !== undefined ? { global: options.global } : {}),
            ...(options.baseUrl !== undefined ? { baseUrl: options.baseUrl } : {}),
            ...(options.cacheBust !== undefined ? { cacheBust: options.cacheBust } : {}),
            ...(options.timeoutMs !== undefined ? { timeoutMs: options.timeoutMs } : {}),
            ...(options.extraMainImports !== undefined ? { extraMainImports: options.extraMainImports } : {}),
            ...(options.extraImports !== undefined ? { extraImports: options.extraImports } : {}),
            ...(options.verifyChunk !== undefined ? { verifyChunk: options.verifyChunk } : {}),
            manifestUrl: resolveWasmUrl(paths.manifest),
        };
        if (Array.isArray(options.prefetchChunks) && splitOpts.prefetchChunks === undefined) {
            splitOpts.prefetchChunks = options.prefetchChunks;
        }
        const rawSlotMap = splitOpts.slotMap !== undefined ? splitOpts.slotMap : options.slotMap;
        const rawSlotMapUrl = splitOpts.slotMapUrl !== undefined ? splitOpts.slotMapUrl : options.slotMapUrl;
        const variantSlotMap = resolveVariantSlotMap(rawSlotMap, paths.variant);
        const variantSlotMapUrl = resolveVariantSlotMapUrl(rawSlotMapUrl, paths.variant);
        if (variantSlotMap !== undefined) {
            splitOpts.slotMap = variantSlotMap;
        } else {
            delete splitOpts.slotMap;
        }
        if (variantSlotMapUrl !== undefined) {
            splitOpts.slotMapUrl = variantSlotMapUrl;
        } else {
            delete splitOpts.slotMapUrl;
        }
        const splitLoader = createSplitLoader(splitOpts);
        try {
            const [mod, mainModule] = await Promise.all([
                importModule(paths.js),
                splitLoader.compileMain(resolveWasmUrl(paths.wasm)),
                splitLoader.getManifest(),
            ]);
            const init = mod?.default;
            if (typeof init !== 'function') {
                throw new Error(`Rune variant ${paths.js} did not export a default init function`);
            }
            const mainExports = await init({ module_or_path: mainModule });
            splitLoader.bindMain(mainExports, { mainModule });
            return { paths, splitLoader };
        } catch (error) {
            try {
                splitLoader.destroy?.();
            } catch {
                // Preserve the primary boot error.
            }
            throw error;
        }
    }

    const mod = await importModule(paths.js);
    const init = mod?.default;
    if (typeof init !== 'function') {
        throw new Error(`Rune variant ${paths.js} did not export a default init function`);
    }
    const wasmUrl = resolveWasmUrl(paths.wasm);
    const prefetchedWasm = internal.takeSpeculative?.(wasmUrl);
    if (prefetchedWasm) {
        await init({ module_or_path: prefetchedWasm });
    } else {
        await (paths.wasm.includes('?v=') ? init({ module_or_path: wasmUrl }) : init());
    }
    return { paths, splitLoader: null };
}

/**
 * Verifies WebAssembly support and required features via `checkWasmSupport`, then selects and
 * boots either the primary build (`app.js`) or the compatibility build (`app-webgl.js`),
 * composing with `chunk-loader.js` on split builds. When WebAssembly is unsupported, no GPU probe,
 * storage read, listener, reload, or module/wasm fetch runs: `onUnsupported(unsupported, result)`
 * is awaited if provided (returning `result` unless `throwOnUnsupported === true`), otherwise a
 * `WasmUnsupportedError` is thrown. Once WebAssembly support passes, the predicted variant's wasm
 * (plus manifest and shared `chunk-loader.js` import on split builds) starts in parallel with
 * `selectGpuVariant(options)` and is aborted and discarded if the probe chooses the other variant.
 * On non-split builds, WebGPU init errors fall back to `app-webgl.js` in-page; on split builds,
 * fallback always goes through a one-shot `sessionStorage` reload so page globals and wasm tables
 * never mix across variants.
 */
export async function bootRune(options = {}) {
    const wasmSupport = await checkWasmSupport(options);
    if (!wasmSupport.supported) {
        const error = new WasmUnsupportedError(wasmSupport.reason, wasmSupport.unsupported, {
            cause: wasmSupport.error,
        });
        const result = {
            supported: false,
            variant: null,
            reason: wasmSupport.reason,
            unsupported: wasmSupport.unsupported,
            error,
            paths: null,
        };
        if (typeof options.onUnsupported === 'function') {
            await options.onUnsupported(wasmSupport.unsupported, result);
            if (options.throwOnUnsupported === true) {
                throw error;
            }
            return result;
        }
        throw error;
    }

    const importModule = options.importModule ?? ((specifier) => import(specifier));
    const predicted = predictGpuVariant(options);
    const predictedPaths = variantPaths(predicted, options);
    const isPredictedSplit = Boolean(predictedPaths.manifest && predictedPaths.chunkLoader);
    const getBrowserFetch = () => (
        typeof globalThis.window !== 'undefined' && typeof globalThis.fetch === 'function'
            ? globalThis.fetch.bind(globalThis)
            : null
    );
    const rawSplitFetch = options.splitLoaderOptions?.fetch !== undefined
        ? options.splitLoaderOptions.fetch
        : (options.fetch !== undefined ? options.fetch : getBrowserFetch());
    const baseSplitFetch = typeof rawSplitFetch === 'function' ? rawSplitFetch : null;
    let fetchImpl = baseSplitFetch;
    if (!isPredictedSplit) {
        const rawDirectFetch = options.fetch !== undefined ? options.fetch : getBrowserFetch();
        fetchImpl = typeof rawDirectFetch === 'function' ? rawDirectFetch : null;
    }

    let chunkLoaderPromise = null;
    if (predictedPaths.manifest && predictedPaths.chunkLoader) {
        try {
            chunkLoaderPromise = Promise.resolve(importModule(predictedPaths.chunkLoader));
        } catch (error) {
            chunkLoaderPromise = Promise.reject(error);
        }
        chunkLoaderPromise.catch(() => {});
    }

    const speculative = new Map();
    const startSpeculative = (url) => {
        const controller = typeof AbortController === 'function' ? new AbortController() : null;
        const init = controller ? { signal: controller.signal } : undefined;
        let promise;
        try {
            promise = Promise.resolve(fetchImpl(url, init));
        } catch (error) {
            promise = Promise.reject(error);
        }
        promise.catch(() => {});
        speculative.set(url, { promise, controller });
    };
    const abortSpeculative = () => {
        for (const entry of speculative.values()) {
            try {
                entry.controller?.abort();
            } catch {
                // Ignore abort errors on custom fetch mocks.
            }
            entry.promise.then((res) => res?.body?.cancel?.().catch(() => {}), () => {});
        }
        speculative.clear();
    };
    const takeSpeculative = (input, init) => {
        const key = requestUrlKey(input);
        const entry = speculative.get(key);
        if (!entry) return null;
        speculative.delete(key);
        if (init?.signal && entry.controller) {
            if (init.signal.aborted) {
                try {
                    entry.controller.abort(init.signal.reason);
                } catch {
                    // Ignore abort errors on custom fetch mocks.
                }
            } else {
                init.signal.addEventListener(
                    'abort',
                    () => {
                        try {
                            entry.controller.abort(init.signal.reason);
                        } catch {
                            // Ignore abort errors on custom fetch mocks.
                        }
                    },
                    { once: true },
                );
            }
        }
        return entry.promise;
    };

    if (fetchImpl) {
        startSpeculative(resolveWasmUrl(predictedPaths.wasm));
        if (predictedPaths.manifest) {
            startSpeculative(resolveWasmUrl(predictedPaths.manifest));
        }
    }

    let selection;
    try {
        selection = await selectGpuVariant(options);
    } catch (error) {
        abortSpeculative();
        throw error;
    }

    const storage = safeSessionStorage(options.storage);
    const isSplit = Boolean(variantPaths(selection.variant, options).manifest);
    const allowFallback = selection.variant === 'webgpu'
        && selection.reason !== 'query-override'
        && options.fallbackOnError !== false;

    const matchedPrediction = selection.variant === predicted;
    if (!matchedPrediction) {
        abortSpeculative();
    }
    const hasSpeculative = matchedPrediction && speculative.size > 0;
    const wrappedSplitFetch = hasSpeculative && isSplit && baseSplitFetch
        ? (input, init) => takeSpeculative(input, init) ?? baseSplitFetch(input, init)
        : undefined;
    const loadInternal = {
        chunkLoaderPromise,
        chunkLoaderPath: predictedPaths.chunkLoader ?? null,
        takeSpeculative: hasSpeculative && !isSplit ? takeSpeculative : null,
        splitFetch: wrappedSplitFetch,
    };

    let detachFallback = null;
    let detachReadyHook = null;
    let fallbackTriggered = false;
    let activeSplitLoader = null;
    if (allowFallback) {
        detachFallback = attachInitFallbackReload({
            ...options,
            stages: isSplit ? SPLIT_FALLBACK_STAGES : ['init'],
            onFallback: (event) => {
                fallbackTriggered = true;
                detachReadyHook?.();
                activeSplitLoader?.destroy?.();
                options.onFallback?.(event);
            },
        });
    }

    // Clear fallback markers only once Rune confirms a live WebGPU device is ready (via
    // health.js's watchGpu hook), never on bare Wasm module init, so an async WebGPU device
    // failure after init() resolves cannot re-arm a reload loop. Keep `detachFallback` active
    // after ready so split post-chunk `device_lost` events can still trigger a one-shot reload.
    if (selection.variant === 'webgpu' && selection.reason !== 'query-override') {
        const onReady = () => {
            if (fallbackTriggered) return;
            clearFallbackMarkers(storage);
            rememberGpuVariant('webgpu', options);
            detachReadyHook?.();
            options.onWebGpuReady?.();
        };
        detachReadyHook = installWebGpuReadyHook(options, onReady);
    } else {
        clearWebGpuReadyGlobal(options);
    }

    try {
        const loaded = await loadVariant(selection.variant, options, loadInternal);
        abortSpeculative();
        activeSplitLoader = loaded.splitLoader;
        return loaded.splitLoader
            ? { ...selection, paths: loaded.paths, splitLoader: loaded.splitLoader }
            : { ...selection, paths: loaded.paths };
    } catch (primaryError) {
        abortSpeculative();
        detachFallback?.();
        detachReadyHook?.();
        if (!allowFallback) {
            throw primaryError;
        }
        if (isSplit) {
            if (fallbackTriggered) {
                return {
                    variant: 'webgl',
                    reason: 'webgpu-init-reload',
                    error: primaryError,
                    reloaded: true,
                    paths: variantPaths('webgl', options),
                };
            }
            const loc = options.location !== undefined ? options.location : globalThis.location;
            if (storage && typeof loc?.reload === 'function') {
                let canReload = false;
                try {
                    if (storage.getItem(FALLBACK_ATTEMPTED_KEY) !== '1') {
                        storage.setItem(FALLBACK_STORAGE_KEY, '1');
                        storage.setItem(FALLBACK_ATTEMPTED_KEY, '1');
                        canReload = true;
                    }
                } catch {
                    canReload = false;
                }
                if (canReload) {
                    rememberGpuVariant('webgl', options);
                    options.onFallback?.({
                        type: 'runegpufallback',
                        detail: { stage: 'init', reason: String(primaryError?.message ?? primaryError) },
                    });
                    loc.reload();
                    return {
                        variant: 'webgl',
                        reason: 'webgpu-init-reload',
                        error: primaryError,
                        reloaded: true,
                        paths: variantPaths('webgl', options),
                    };
                }
            }
            throw primaryError;
        }
        const loaded = await loadVariant('webgl', options);
        rememberGpuVariant('webgl', options);
        return { variant: 'webgl', reason: 'webgpu-init-error', error: primaryError, paths: loaded.paths };
    }
}
