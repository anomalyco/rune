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

function readVarUint32(bytes, offset, end) {
    let value = 0;
    let shift = 0;
    let pos = offset;
    for (let i = 0; i < 5; i++) {
        if (pos >= end) return null;
        const byte = bytes[pos++];
        if (i === 4 && (byte & 0xf0) !== 0) return null;
        value |= (byte & 0x7f) << shift;
        if ((byte & 0x80) === 0) return { value: value >>> 0, nextOffset: pos };
        shift += 7;
    }
    return null;
}

/**
 * Extracts the UTF-8 `rune_build_id` custom section directly from raw WebAssembly bytes,
 * or returns `null` if absent or malformed.
 */
export function readBuildIdFromBytes(raw) {
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (
        bytes.length < 8
        || bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d
        || bytes[4] !== 0x01 || bytes[5] !== 0x00 || bytes[6] !== 0x00 || bytes[7] !== 0x00
    ) {
        return null;
    }
    let pos = 8;
    while (pos < bytes.length) {
        const id = bytes[pos++];
        const sz = readVarUint32(bytes, pos, bytes.length);
        if (!sz) return null;
        const payloadStart = sz.nextOffset;
        const payloadEnd = payloadStart + sz.value;
        if (payloadEnd > bytes.length) return null;
        if (id === 0) {
            const nameLen = readVarUint32(bytes, payloadStart, payloadEnd);
            if (!nameLen) return null;
            const nameEnd = nameLen.nextOffset + nameLen.value;
            if (nameEnd > payloadEnd) return null;
            const secName = utf8Decoder.decode(bytes.subarray(nameLen.nextOffset, nameEnd));
            if (secName === BUILD_ID_SECTION) {
                const text = utf8Decoder.decode(bytes.subarray(nameEnd, payloadEnd)).trim();
                return text || null;
            }
        }
        pos = payloadEnd;
    }
    return null;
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
    const text = utf8Decoder.decode(new Uint8Array(sections[0])).trim();
    return text || null;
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

/**
 * Single end-to-end deadline spanning manifest fetch, main readiness, fetch headers,
 * response body read, integrity verification, compilation, and instantiation.
 */
function createDeadline(timeoutMs, label) {
    const controller = typeof AbortController === 'function' ? new AbortController() : null;
    let timer = null;
    let timedOut = false;
    let timeoutError = null;
    const promise = timeoutMs > 0
        ? new Promise((_, reject) => {
            timer = setTimeout(() => {
                timedOut = true;
                timeoutError = new SplitLoadError('TIMEOUT', `Timed out ${label} after ${timeoutMs}ms`);
                try {
                    controller?.abort(timeoutError);
                } catch {
                    // Ignore abort errors on custom fetch mocks.
                }
                reject(timeoutError);
            }, timeoutMs);
        })
        : null;
    promise?.catch(() => {});

    return {
        signal: controller?.signal,
        isTimedOut: () => timedOut,
        error: () => timeoutError,
        race(workPromise) {
            if (!promise) return workPromise;
            if (timedOut) return Promise.reject(timeoutError);
            return Promise.race([workPromise, promise]);
        },
        clear() {
            if (timer !== null) {
                clearTimeout(timer);
                timer = null;
            }
        },
    };
}

async function fetchWithDeadline(fetchImpl, url, deadline) {
    if (deadline.isTimedOut()) {
        throw deadline.error();
    }
    try {
        const init = deadline.signal ? { signal: deadline.signal } : undefined;
        return await deadline.race(Promise.resolve().then(() => fetchImpl(url, init)));
    } catch (error) {
        if (deadline.isTimedOut()) {
            throw deadline.error();
        }
        if (error instanceof SplitLoadError) {
            throw error;
        }
        throw new SplitLoadError('FETCH', `Failed to fetch split asset ${url}: ${error?.message ?? error}`, {
            status: 0,
            cause: error,
        });
    }
}

async function readResponseBytes(response, url, deadline) {
    if (!response || !response.ok) {
        const status = typeof response?.status === 'number' ? response.status : 0;
        throw new SplitLoadError('FETCH', `HTTP ${status} fetching split asset ${url}`, { status });
    }
    let buf;
    try {
        buf = await deadline.race(Promise.resolve().then(() => response.arrayBuffer()));
    } catch (error) {
        if (deadline.isTimedOut()) {
            throw deadline.error();
        }
        if (error instanceof SplitLoadError) {
            throw error;
        }
        throw new SplitLoadError('FETCH', `Failed reading bytes from ${url}: ${error?.message ?? error}`, {
            status: response.status ?? 0,
            cause: error,
        });
    }
    return buf instanceof Uint8Array ? buf : new Uint8Array(buf);
}

async function sha256Hex(bytes, deadline) {
    const subtle = globalThis.crypto?.subtle;
    if (!subtle || typeof subtle.digest !== 'function') {
        return null;
    }
    const digest = await deadline.race(subtle.digest('SHA-256', bytes));
    const view = new Uint8Array(digest);
    let hex = '';
    for (let i = 0; i < view.length; i++) {
        hex += view[i].toString(16).padStart(2, '0');
    }
    return hex;
}

/**
 * Creates a split-chunk loader and installs `window.__runeSplitLoad` on the target global.
 * Call `bindMain(mainExports, { mainModule })` once `init()` resolves so chunks can bind
 * `main`'s memory, table, stack pointer, exported shims, and embedded `rune_build_id`.
 */
export function createSplitLoader(options = {}) {
    const fetchImpl = options.fetch ?? globalThis.fetch?.bind(globalThis);
    const defaultTimeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const loaded = new Map();
    const inflight = new Map();

    let manifestValue = options.manifest ?? SPLIT_MANIFEST;
    let manifestPromise = null;
    let mainImportObj = null;
    let mainModuleRef = options.mainModule ?? null;
    let mainBytesRef = options.mainBytes ?? null;
    let mainBuildIdKnown = options.mainBuildId !== undefined ? (options.mainBuildId || null) : undefined;
    let mainBuildIdVerified = false;
    let mainWasmFetchPromise = null;
    let resolveMainReady;
    const mainReady = new Promise((resolve) => {
        resolveMainReady = resolve;
    });

    function bindMain(mainExports, bindOptions = {}) {
        const extraMainImports = bindOptions?.extraMainImports ?? options.extraMainImports;
        mainImportObj = buildMainImportObject(mainExports, extraMainImports);
        if (bindOptions?.mainModule) {
            mainModuleRef = bindOptions.mainModule;
            mainBuildIdKnown = readBuildIdFromModule(mainModuleRef);
            mainBuildIdVerified = false;
        } else if (bindOptions?.mainBytes) {
            mainBytesRef = bindOptions.mainBytes;
            mainBuildIdKnown = readBuildIdFromBytes(mainBytesRef);
            mainBuildIdVerified = false;
        } else if (bindOptions && 'mainBuildId' in bindOptions) {
            mainBuildIdKnown = bindOptions.mainBuildId || null;
            mainBuildIdVerified = false;
        }
        resolveMainReady(mainImportObj);
        return mainImportObj;
    }

    /**
     * Fetches and compiles `main`'s `.wasm` once into a `WebAssembly.Module` so `index.html`
     * can pass it to `init({ module_or_path: mainModule })` and `bindMain(exports, { mainModule })`
     * without fetching or compiling `app_bg.wasm` twice.
     */
    async function compileMain(wasmUrl, compileOptions = {}) {
        if (typeof fetchImpl !== 'function') {
            throw new SplitLoadError('FETCH', 'No fetch implementation available to compile main wasm');
        }
        const timeoutMs = compileOptions.timeoutMs ?? defaultTimeoutMs;
        const deadline = createDeadline(timeoutMs, `compiling main wasm ${wasmUrl}`);
        try {
            const response = await fetchWithDeadline(fetchImpl, wasmUrl, deadline);
            const bytes = await readResponseBytes(response, wasmUrl, deadline);
            const mod = await deadline.race(WebAssembly.compile(bytes));
            mainModuleRef = mod;
            mainBytesRef = bytes;
            mainBuildIdKnown = readBuildIdFromModule(mod) ?? readBuildIdFromBytes(bytes);
            mainBuildIdVerified = false;
            return mod;
        } finally {
            deadline.clear();
        }
    }

    async function getManifest(deadline) {
        if (manifestValue) return manifestValue;
        if (!manifestPromise) {
            if (typeof fetchImpl !== 'function') {
                throw new SplitLoadError('FETCH', 'No fetch implementation available to load split-manifest.json');
            }
            const manifestFile = options.manifestFile ?? 'split-manifest.json';
            const url = options.manifestUrl ?? resolveAssetUrl(manifestFile, options);
            manifestPromise = (async () => {
                const res = await fetchWithDeadline(fetchImpl, url, deadline);
                if (!res || !res.ok) {
                    const status = typeof res?.status === 'number' ? res.status : 0;
                    throw new SplitLoadError('FETCH', `HTTP ${status} fetching split manifest ${url}`, { status });
                }
                const parsed = await deadline.race(Promise.resolve().then(() => res.json()));
                manifestValue = parsed;
                return parsed;
            })().catch((err) => {
                manifestPromise = null;
                throw err;
            });
        }
        return deadline.race(manifestPromise);
    }

    async function resolveMainBuildId(manifest, deadline) {
        if (mainBuildIdKnown !== undefined) {
            return mainBuildIdKnown;
        }
        if (mainModuleRef) {
            mainBuildIdKnown = readBuildIdFromModule(mainModuleRef);
            return mainBuildIdKnown;
        }
        if (mainBytesRef) {
            mainBuildIdKnown = readBuildIdFromBytes(mainBytesRef);
            return mainBuildIdKnown;
        }
        const mainFile = manifest?.main?.file;
        if (mainFile && typeof fetchImpl === 'function') {
            if (!mainWasmFetchPromise) {
                const url = options.mainWasmUrl ?? resolveAssetUrl(mainFile, options);
                mainWasmFetchPromise = (async () => {
                    const res = await fetchWithDeadline(fetchImpl, url, deadline);
                    const bytes = await readResponseBytes(res, url, deadline);
                    mainBytesRef = bytes;
                    mainBuildIdKnown = readBuildIdFromBytes(bytes);
                    return mainBuildIdKnown;
                })().catch((err) => {
                    mainWasmFetchPromise = null;
                    throw err;
                });
            }
            return deadline.race(mainWasmFetchPromise);
        }
        return null;
    }

    async function verifyMainBuildId(manifest, deadline) {
        const expected = typeof manifest?.build_id === 'string' && manifest.build_id
            ? manifest.build_id
            : null;
        if (!expected) {
            throw new SplitLoadError('STALE', 'Split manifest is missing a valid build_id', {
                expected: null,
                found: null,
            });
        }
        if (mainBuildIdVerified && mainBuildIdKnown === expected) {
            return;
        }
        const found = await resolveMainBuildId(manifest, deadline);
        if (!found || found !== expected) {
            throw new SplitLoadError(
                'STALE',
                found
                    ? `Main wasm rune_build_id mismatch: expected ${expected}, found ${found}`
                    : `Main wasm is missing required rune_build_id custom section (expected ${expected})`,
                { expected, found: found ?? null },
            );
        }
        mainBuildIdVerified = true;
    }

    async function verifyChunkBytes(entry, bytes, deadline) {
        if (typeof entry.raw_bytes === 'number' && entry.raw_bytes > 0 && bytes.byteLength !== entry.raw_bytes) {
            throw new SplitLoadError(
                'STALE',
                `Split chunk ${entry.name ?? entry.file} size mismatch: expected ${entry.raw_bytes} bytes, got ${bytes.byteLength}`,
                { expected: entry.raw_bytes, found: bytes.byteLength },
            );
        }
        if (typeof entry.sha256 === 'string' && entry.sha256) {
            const actual = await sha256Hex(bytes, deadline);
            if (actual && actual !== entry.sha256) {
                throw new SplitLoadError(
                    'STALE',
                    `Split chunk ${entry.name ?? entry.file} integrity mismatch: expected sha256 ${entry.sha256}, got ${actual}`,
                    { expected: entry.sha256, found: actual },
                );
            }
        }
        if (typeof options.verifyChunk === 'function') {
            await deadline.race(Promise.resolve().then(() => options.verifyChunk(entry, bytes)));
        }
    }

    async function load(chunkName, loadOptions = {}) {
        const timeoutMs = loadOptions.timeoutMs ?? defaultTimeoutMs;
        const ownDeadline = !loadOptions._deadline;
        const deadline = loadOptions._deadline ?? createDeadline(timeoutMs, `loading split chunk ${String(chunkName)}`);

        try {
            const manifest = await getManifest(deadline);
            const entry = findChunkEntry(manifest, chunkName);
            if (!entry) {
                throw new SplitLoadError('UNKNOWN_CHUNK', `Unknown split chunk: ${String(chunkName)}`);
            }
            const canonicalName = entry.name || chunkName;
            if (loaded.has(canonicalName)) {
                return loaded.get(canonicalName);
            }
            if (inflight.has(canonicalName)) {
                return await deadline.race(inflight.get(canonicalName));
            }

            const task = (async () => {
                if (typeof fetchImpl !== 'function') {
                    throw new SplitLoadError('FETCH', `No fetch implementation available to load chunk ${canonicalName}`);
                }
                const mainNs = mainImportObj ?? await deadline.race(mainReady);
                await verifyMainBuildId(manifest, deadline);

                const url = resolveAssetUrl(entry.file, options);
                const response = await fetchWithDeadline(fetchImpl, url, deadline);
                const bytes = await readResponseBytes(response, url, deadline);
                await verifyChunkBytes(entry, bytes, deadline);

                let wasmModule;
                try {
                    wasmModule = await deadline.race(WebAssembly.compile(bytes));
                } catch (error) {
                    if (deadline.isTimedOut()) throw deadline.error();
                    if (error instanceof SplitLoadError) throw error;
                    throw new SplitLoadError('COMPILE', `Failed compiling split chunk ${url}: ${error?.message ?? error}`, {
                        cause: error,
                    });
                }

                // Untouched chunks stay byte-identical across unrelated edits (no global build_id
                // stamped inside them), so absence is valid; if a chunk explicitly embeds a
                // conflicting rune_build_id section, fail closed with STALE.
                const chunkBuildId = readBuildIdFromModule(wasmModule);
                if (chunkBuildId && manifest.build_id && chunkBuildId !== manifest.build_id) {
                    throw new SplitLoadError(
                        'STALE',
                        `Split chunk ${canonicalName} build_id mismatch: expected ${manifest.build_id}, found ${chunkBuildId}`,
                        { expected: manifest.build_id, found: chunkBuildId },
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
                    importObject[SHARED_IMPORT_MODULE] = await load('shared', { ...loadOptions, _deadline: deadline });
                }

                let instance;
                try {
                    instance = await deadline.race(WebAssembly.instantiate(wasmModule, importObject));
                } catch (error) {
                    if (deadline.isTimedOut()) throw deadline.error();
                    if (error instanceof SplitLoadError) throw error;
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
                return await deadline.race(task);
            } finally {
                inflight.delete(canonicalName);
            }
        } finally {
            if (ownDeadline) {
                deadline.clear();
            }
        }
    }

    function prefetch(chunkName, loadOptions = {}) {
        return load(chunkName, loadOptions).catch(() => null);
    }

    function reset() {
        loaded.clear();
        inflight.clear();
        mainBuildIdVerified = false;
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

    return { load, prefetch, bindMain, compileMain, getManifest, reset, destroy };
}

/**
 * Convenience helper that creates the split loader, installs `window.__runeSplitLoad`,
 * and immediately binds `main`'s exports.
 */
export function installSplitLoader(mainExports, options = {}) {
    const loader = createSplitLoader(options);
    loader.bindMain(mainExports, options);
    return loader;
}