// Runtime split-chunk loader for `scripts/web-build.sh --split`.
// Installs `window.__runeSplitLoad` so lazy chunks share `main`'s linear memory,
// indirect function table, stack pointer, and exported shims while keeping all
// `wasm-bindgen` JS snippet imports inside `app.js`.

export const SPLIT_LOAD_GLOBAL = '__runeSplitLoad';
export const MAIN_IMPORT_MODULE = '__rune_main';
export const SHARED_IMPORT_MODULE = '__rune_shared';
export const BUILD_ID_SECTION = 'rune_build_id';
export const DEFAULT_TIMEOUT_MS = 30_000;

const SPLIT_MANIFEST = null;

const utf8Decoder = new TextDecoder('utf-8', { fatal: false });

export class SplitLoadError extends Error {
    constructor(code, message, details = {}) {
        super(message);
        this.name = 'SplitLoadError';
        this.code = code;
        if (details.status !== undefined) this.status = details.status;
        if (details.expected !== undefined) this.expected = details.expected;
        if (details.found !== undefined) this.found = details.found;
        if (details.cause !== undefined) this.cause = details.cause;
    }
}

function resolveGlobal(options) {
    const target = options.global !== undefined
        ? options.global
        : (typeof globalThis.window !== 'undefined' ? globalThis.window : globalThis);
    return target && typeof target === 'object' ? target : null;
}

function validateRelativeFile(file) {
    if (
        typeof file !== 'string'
        || !file
        || file.includes('/')
        || file.includes('\\')
        || file === '.'
        || file === '..'
        || file.includes('..')
    ) {
        throw new SplitLoadError('COMPILE', `Unsafe chunk filename in split manifest: ${String(file)}`);
    }
    return file;
}

function resolveAssetUrl(file, { baseUrl, cacheBust } = {}) {
    validateRelativeFile(file);
    let url;
    if (baseUrl !== undefined && baseUrl !== null && baseUrl !== '') {
        const base = String(baseUrl).endsWith('/') ? String(baseUrl) : `${baseUrl}/`;
        url = `${base}${file}`;
    } else {
        url = new URL(`./${file}`, import.meta.url).href;
    }
    if (cacheBust !== undefined && cacheBust !== null && cacheBust !== '') {
        const sep = url.includes('?') ? '&' : '?';
        url = `${url}${sep}v=${encodeURIComponent(String(cacheBust))}`;
    }
    return url;
}

/**
 * Builds the `__rune_main` import namespace from `main`'s WebAssembly exports,
 * forwarding `memory`, `__indirect_function_table`, `__stack_pointer`, and all
 * exported cross-module functions, globals, and shims.
 */
export function buildMainImportObject(mainExports, extraMainImports = null) {
    if (!mainExports || typeof mainExports !== 'object') {
        throw new TypeError('buildMainImportObject requires main WebAssembly exports');
    }
    const ns = Object.create(null);
    if (extraMainImports && typeof extraMainImports === 'object') {
        for (const key of Object.keys(extraMainImports)) {
            ns[key] = extraMainImports[key];
        }
    }
    for (const key of Object.keys(mainExports)) {
        ns[key] = mainExports[key];
    }
    for (const coreKey of ['memory', '__indirect_function_table', '__stack_pointer']) {
        if (coreKey in mainExports) {
            ns[coreKey] = mainExports[coreKey];
        }
    }
    return ns;
}

/**
 * Reads the UTF-8 `rune_build_id` custom section from a compiled `WebAssembly.Module`,
 * or returns `null` when the section is absent.
 */
export function readBuildIdFromModule(wasmModule) {
    if (!wasmModule || typeof WebAssembly.Module.customSections !== 'function') {
        return null;
    }
    const sections = WebAssembly.Module.customSections(wasmModule, BUILD_ID_SECTION);
    if (!sections || sections.length === 0) return null;
    return utf8Decoder.decode(new Uint8Array(sections[0])).trim();
}

function findChunkEntry(manifest, chunkName) {
    if (chunkName === 'shared') {
        return manifest?.shared ?? null;
    }
    const chunks = Array.isArray(manifest?.chunks) ? manifest.chunks : [];
    for (const chunk of chunks) {
        if (chunk?.name === chunkName) return chunk;
    }
    for (const chunk of chunks) {
        if (Array.isArray(chunk?.split_points) && chunk.split_points.includes(chunkName)) {
            return chunk;
        }
    }
    return null;
}

async function fetchWithTimeout(fetchImpl, url, timeoutMs) {
    if (!(timeoutMs > 0) || typeof AbortController !== 'function') {
        return fetchImpl(url);
    }
    const controller = new AbortController();
    let timer = null;
    let timedOut = false;
    const timeoutPromise = new Promise((_, reject) => {
        timer = setTimeout(() => {
            timedOut = true;
            try {
                controller.abort();
            } catch {
                // Ignore abort errors on custom fetch mocks.
            }
            reject(new SplitLoadError('TIMEOUT', `Timed out loading split asset ${url} after ${timeoutMs}ms`));
        }, timeoutMs);
    });
    try {
        return await Promise.race([fetchImpl(url, { signal: controller.signal }), timeoutPromise]);
    } catch (error) {
        if (timedOut || error instanceof SplitLoadError) {
            throw error;
        }
        throw new SplitLoadError('FETCH', `Failed to fetch split asset ${url}: ${error?.message ?? error}`, {
            status: 0,
            cause: error,
        });
    } finally {
        if (timer !== null) clearTimeout(timer);
    }
}

async function compileWasmResponse(response, url) {
    if (!response || !response.ok) {
        const status = typeof response?.status === 'number' ? response.status : 0;
        throw new SplitLoadError('FETCH', `HTTP ${status} fetching split chunk ${url}`, { status });
    }
    const contentType = typeof response.headers?.get === 'function'
        ? (response.headers.get('content-type') ?? '')
        : '';
    if (
        typeof WebAssembly.compileStreaming === 'function'
        && contentType.toLowerCase().includes('application/wasm')
    ) {
        try {
            return await WebAssembly.compileStreaming(response);
        } catch {
            // Fall through to arrayBuffer() compilation if streaming fails or body is synthetic.
        }
    }
    let bytes;
    try {
        bytes = await response.arrayBuffer();
    } catch (error) {
        throw new SplitLoadError('FETCH', `Failed reading split chunk bytes from ${url}`, {
            status: response.status ?? 0,
            cause: error,
        });
    }
    try {
        return await WebAssembly.compile(bytes);
    } catch (error) {
        throw new SplitLoadError('COMPILE', `Failed compiling split chunk ${url}: ${error?.message ?? error}`, {
            cause: error,
        });
    }
}

/**
 * Creates a split-chunk loader and installs `window.__runeSplitLoad` on the target global.
 * Call `bindMain(mainExports)` once `init()` resolves so chunks can bind `main`'s memory,
 * table, stack pointer, and exported shims.
 */
export function createSplitLoader(options = {}) {
    const fetchImpl = options.fetch ?? globalThis.fetch?.bind(globalThis);
    const defaultTimeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const loaded = new Map();
    const inflight = new Map();

    let manifestValue = options.manifest ?? SPLIT_MANIFEST;
    let manifestPromise = null;
    let mainImportObj = null;
    let resolveMainReady;
    const mainReady = new Promise((resolve) => {
        resolveMainReady = resolve;
    });

    function bindMain(mainExports, extraMainImports = options.extraMainImports) {
        mainImportObj = buildMainImportObject(mainExports, extraMainImports);
        resolveMainReady(mainImportObj);
        return mainImportObj;
    }

    async function getManifest(timeoutMs = defaultTimeoutMs) {
        if (manifestValue) return manifestValue;
        if (!manifestPromise) {
            if (typeof fetchImpl !== 'function') {
                throw new SplitLoadError('FETCH', 'No fetch implementation available to load split-manifest.json');
            }
            const manifestFile = options.manifestFile ?? 'split-manifest.json';
            const url = options.manifestUrl ?? resolveAssetUrl(manifestFile, options);
            manifestPromise = (async () => {
                const res = await fetchWithTimeout(fetchImpl, url, timeoutMs);
                if (!res || !res.ok) {
                    const status = typeof res?.status === 'number' ? res.status : 0;
                    throw new SplitLoadError('FETCH', `HTTP ${status} fetching split manifest ${url}`, { status });
                }
                const parsed = await res.json();
                manifestValue = parsed;
                return parsed;
            })().catch((err) => {
                manifestPromise = null;
                throw err;
            });
        }
        return manifestPromise;
    }

    async function load(chunkName, loadOptions = {}) {
        const timeoutMs = loadOptions.timeoutMs ?? defaultTimeoutMs;
        const manifest = await getManifest(timeoutMs);
        const entry = findChunkEntry(manifest, chunkName);
        if (!entry) {
            throw new SplitLoadError('UNKNOWN_CHUNK', `Unknown split chunk: ${String(chunkName)}`);
        }
        const canonicalName = entry.name || chunkName;
        if (loaded.has(canonicalName)) {
            return loaded.get(canonicalName);
        }
        if (inflight.has(canonicalName)) {
            return inflight.get(canonicalName);
        }

        const task = (async () => {
            if (typeof fetchImpl !== 'function') {
                throw new SplitLoadError('FETCH', `No fetch implementation available to load chunk ${canonicalName}`);
            }
            const mainNs = mainImportObj ?? await mainReady;
            const url = resolveAssetUrl(entry.file, options);
            const response = await fetchWithTimeout(fetchImpl, url, timeoutMs);
            const wasmModule = await compileWasmResponse(response, url);

            const foundBuildId = readBuildIdFromModule(wasmModule);
            if (foundBuildId && manifest.build_id && foundBuildId !== manifest.build_id) {
                throw new SplitLoadError(
                    'STALE',
                    `Split chunk ${canonicalName} build_id mismatch: expected ${manifest.build_id}, found ${foundBuildId}`,
                    { expected: manifest.build_id, found: foundBuildId },
                );
            }

            const modImports = typeof WebAssembly.Module.imports === 'function'
                ? WebAssembly.Module.imports(wasmModule)
                : [];
            const needsShared = canonicalName !== 'shared' && (
                modImports.some((imp) => imp.module === SHARED_IMPORT_MODULE)
                || (Array.isArray(entry.imports) && entry.imports.includes('shared'))
            );

            const importObject = Object.create(null);
            if (options.extraImports && typeof options.extraImports === 'object') {
                for (const key of Object.keys(options.extraImports)) {
                    importObject[key] = options.extraImports[key];
                }
            }
            importObject[MAIN_IMPORT_MODULE] = mainNs;
            if (needsShared) {
                if (!manifest.shared) {
                    throw new SplitLoadError('COMPILE', `Split chunk ${canonicalName} requires shared chunk, but manifest.shared is null`);
                }
                importObject[SHARED_IMPORT_MODULE] = await load('shared', loadOptions);
            }

            let instance;
            try {
                instance = await WebAssembly.instantiate(wasmModule, importObject);
            } catch (error) {
                throw new SplitLoadError(
                    'COMPILE',
                    `Failed instantiating split chunk ${canonicalName}: ${error?.message ?? error}`,
                    { cause: error },
                );
            }
            loaded.set(canonicalName, instance.exports);
            return instance.exports;
        })();

        inflight.set(canonicalName, task);
        try {
            return await task;
        } finally {
            inflight.delete(canonicalName);
        }
    }

    function prefetch(chunkName, loadOptions = {}) {
        return load(chunkName, loadOptions).catch(() => null);
    }

    function reset() {
        loaded.clear();
        inflight.clear();
    }

    const target = resolveGlobal(options);
    const fn = (chunkName, loadOptions) => load(chunkName, loadOptions);
    if (target) {
        try {
            target[SPLIT_LOAD_GLOBAL] = fn;
        } catch {
            // Ignore non-writable global objects.
        }
    }

    function destroy() {
        reset();
        if (target) {
            try {
                if (target[SPLIT_LOAD_GLOBAL] === fn) {
                    delete target[SPLIT_LOAD_GLOBAL];
                }
            } catch {
                // Ignore non-writable global objects.
            }
        }
    }

    return { load, prefetch, bindMain, getManifest, reset, destroy };
}

/**
 * Convenience helper that creates the split loader, installs `window.__runeSplitLoad`,
 * and immediately binds `main`'s exports.
 */
export function installSplitLoader(mainExports, options = {}) {
    const loader = createSplitLoader(options);
    loader.bindMain(mainExports, options.extraMainImports);
    return loader;
}