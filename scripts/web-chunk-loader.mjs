// Runtime split-chunk loader for `scripts/web-build.sh --split`.
// Installs `window.__runeSplitLoad` so lazy chunks share `main`'s linear memory,
// indirect function table, stack pointer, and exported shims while keeping all
// `wasm-bindgen` JS snippet imports inside `app.js`.

export const SPLIT_LOAD_GLOBAL = '__runeSplitLoad';
export const SPLIT_LOAD_SYNC_GLOBAL = '__runeSplitLoadSync';
export const SPLIT_SYNC_LOADS_GLOBAL = '__runeSplitSyncLoads';
export const SPLIT_PREFETCH_GLOBAL = '__runeSplitPrefetch';
export const SPLIT_CHUNKS_GLOBAL = '__runeSplitChunks';
export const LOADER_SLOT_EXPORT = '__rune_split_loader_slot';
export const BUILD_ID_GLOBAL = '__runeBuildId';
export const MAIN_IMPORT_MODULE = 'm';
export const SHARED_IMPORT_MODULE = 'h';
export const BUILD_ID_SECTION = 'rune_build_id';
export const DEFAULT_TIMEOUT_MS = 30_000;

// Minimal 48-byte MVP Wasm module importing `e.l(i32, i32) -> ()` and exporting
// a defined forwarding wrapper `l(i32, i32) -> ()` so it can be stored in
// `Table(0)` as the synchronous early-call loader for `rune split --profile`
// stubs (receiving `(chunk_idx, table_slot)`).
const LOADER_BRIDGE_WASM = new Uint8Array([
    0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x06, 0x01, 0x60, 0x02, 0x7F, 0x7F, 0x00,
    0x02, 0x07, 0x01, 0x01, 0x65, 0x01, 0x6C, 0x00, 0x00,
    0x03, 0x02, 0x01, 0x00,
    0x07, 0x05, 0x01, 0x01, 0x6C, 0x00, 0x01,
    0x0A, 0x0A, 0x01, 0x08, 0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x00, 0x0B,
]);

const PROFILE_MAGIC = new Uint8Array([0x52, 0x50, 0x52, 0x4F, 0x46, 0x01, 0x00, 0x00]); // "RPROF\x01\x00\x00"

/**
 * Reads the recorded startup-execution bitset from a module instrumented by
 * `rune split --instrument` and returns an `RPROF` v1 binary profile suitable
 * for `rune split --profile <path>`.
 */
export function captureSplitProfile(wasmExports) {
    if (
        !wasmExports
        || typeof wasmExports.__rune_profile_len !== 'function'
        || typeof wasmExports.__rune_profile_word !== 'function'
        || typeof wasmExports.__rune_profile_hash_lo !== 'function'
        || typeof wasmExports.__rune_profile_hash_hi !== 'function'
    ) {
        throw new Error('Wasm exports are missing __rune_profile_* functions; build with `rune split --instrument`');
    }
    const numDefined = wasmExports.__rune_profile_len() >>> 0;
    const numWords = Math.ceil(numDefined / 32) >>> 0;
    const hashLo = wasmExports.__rune_profile_hash_lo() >>> 0;
    const hashHi = wasmExports.__rune_profile_hash_hi() >>> 0;
    const out = new Uint8Array(24 + numWords * 4);
    out.set(PROFILE_MAGIC, 0);
    const view = new DataView(out.buffer);
    view.setUint32(8, hashLo, true);
    view.setUint32(12, hashHi, true);
    view.setUint32(16, numDefined, true);
    view.setUint32(20, numWords, true);
    for (let i = 0; i < numWords; i++) {
        view.setUint32(24 + i * 4, wasmExports.__rune_profile_word(i) >>> 0, true);
    }
    return out;
}

function defaultSyncFetchBytes(url) {
    if (typeof globalThis.XMLHttpRequest !== 'function') {
        throw new SplitLoadError('FETCH', `No synchronous fetch implementation available for ${url}`);
    }
    const xhr = new globalThis.XMLHttpRequest();
    xhr.open('GET', url, false);
    // Main-thread synchronous XHR forbids responseType = 'arraybuffer';
    // x-user-defined preserves raw bytes in the low 8 bits of each code unit.
    if (typeof xhr.overrideMimeType === 'function') {
        xhr.overrideMimeType('text/plain; charset=x-user-defined');
    }
    try {
        xhr.send(null);
    } catch (error) {
        throw new SplitLoadError('FETCH', `Synchronous fetch failed for ${url}: ${error?.message ?? error}`, {
            cause: error,
        });
    }
    const status = typeof xhr.status === 'number' ? xhr.status : 0;
    if (status < 200 || status >= 300) {
        return { ok: false, status, bytes: null };
    }
    const text = xhr.responseText || '';
    const bytes = new Uint8Array(text.length);
    for (let i = 0; i < text.length; i++) {
        bytes[i] = text.charCodeAt(i) & 0xFF;
    }
    return { ok: true, status, bytes };
}

const SPLIT_MANIFEST = null;
const publishedBuildIds = new WeakMap();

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

function hasOwnBufferKey(obj) {
    return Object.prototype.hasOwnProperty.call(obj, 'mainBytes')
        || Object.prototype.hasOwnProperty.call(obj, 'mainModule');
}

function hasBufferKey(obj) {
    let cur = obj;
    while (cur !== null && cur !== Object.prototype && typeof cur === 'object') {
        if (hasOwnBufferKey(cur)) return true;
        cur = Object.getPrototypeOf(cur);
    }
    return false;
}

function copyDescriptorsWithoutMainBuffers(target, source) {
    for (const key of Reflect.ownKeys(source)) {
        if (key === 'mainBytes' || key === 'mainModule') continue;
        if (Object.prototype.hasOwnProperty.call(target, key)) continue;
        const desc = Object.getOwnPropertyDescriptor(source, key);
        if (desc) Object.defineProperty(target, key, desc);
    }
}

function cloneOptionsWithoutMainBuffers(options) {
    const chain = [];
    let cur = Object.getPrototypeOf(options);
    let inheritedBuffer = false;
    while (cur !== null && cur !== Object.prototype) {
        if (hasOwnBufferKey(cur)) inheritedBuffer = true;
        chain.push(cur);
        cur = Object.getPrototypeOf(cur);
    }
    if (!inheritedBuffer) {
        const receiver = Object.create(Object.getPrototypeOf(options));
        copyDescriptorsWithoutMainBuffers(receiver, options);
        return receiver;
    }
    const receiver = Object.create(cur === null ? null : Object.prototype);
    copyDescriptorsWithoutMainBuffers(receiver, options);
    for (const proto of chain) {
        copyDescriptorsWithoutMainBuffers(receiver, proto);
    }
    return receiver;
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

function resolveSlotMapUrl(rawUrl, { baseUrl, cacheBust } = {}) {
    if (rawUrl instanceof URL) {
        return rawUrl.href;
    }
    if (typeof rawUrl !== 'string') {
        return null;
    }
    const trimmed = rawUrl.trim();
    if (!trimmed) {
        return null;
    }
    if (trimmed.startsWith('/') || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed)) {
        return trimmed;
    }
    let url;
    if (baseUrl !== undefined && baseUrl !== null && baseUrl !== '') {
        const baseStr = String(baseUrl);
        const normalizedBase = baseStr.endsWith('/') ? baseStr : `${baseStr}/`;
        if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(normalizedBase)) {
            url = new URL(trimmed, normalizedBase).href;
        } else {
            const rel = trimmed.replace(/^\.\//, '');
            url = `${normalizedBase}${rel}`;
        }
    } else {
        url = new URL(trimmed, import.meta.url).href;
    }
    if (cacheBust !== undefined && cacheBust !== null && cacheBust !== '' && !/[?&]v=/.test(url)) {
        const sep = url.includes('?') ? '&' : '?';
        url = `${url}${sep}v=${encodeURIComponent(String(cacheBust))}`;
    }
    return url;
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

function readVarInt32(bytes, offset, end) {
    let value = 0;
    let shift = 0;
    let pos = offset;
    for (let i = 0; i < 5; i++) {
        if (pos >= end) return null;
        const byte = bytes[pos++];
        value |= (byte & 0x7f) << shift;
        shift += 7;
        if ((byte & 0x80) === 0) {
            if (shift < 32 && (byte & 0x40) !== 0) {
                value |= (~0 << shift);
            }
            return { value: value | 0, nextOffset: pos };
        }
    }
    return null;
}

/**
 * Resolves the function name assigned to `Table(0)[targetSlot]` from a chunk's raw WebAssembly
 * bytes (active element section + `name` custom section). Returns `null` on stripped builds or
 * when the slot/name cannot be found.
 */
export function readSlotFunctionNameFromBytes(raw, targetSlot) {
    if (typeof targetSlot !== 'number' || !Number.isInteger(targetSlot) || targetSlot < 0) {
        return null;
    }
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (
        bytes.length < 8
        || bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d
        || bytes[4] !== 0x01 || bytes[5] !== 0x00 || bytes[6] !== 0x00 || bytes[7] !== 0x00
    ) {
        return null;
    }
    let targetFuncIdx = null;
    let nameStart = -1;
    let nameEnd = -1;
    let pos = 8;
    while (pos < bytes.length) {
        const id = bytes[pos++];
        const sz = readVarUint32(bytes, pos, bytes.length);
        if (!sz) return null;
        const payloadStart = sz.nextOffset;
        const payloadEnd = payloadStart + sz.value;
        if (payloadEnd > bytes.length) return null;
        if (id === 9 && targetFuncIdx === null) {
            const count = readVarUint32(bytes, payloadStart, payloadEnd);
            if (count) {
                let p = count.nextOffset;
                for (let s = 0; s < count.value; s++) {
                    const flags = readVarUint32(bytes, p, payloadEnd);
                    if (!flags) break;
                    p = flags.nextOffset;
                    let tableIdx = 0;
                    let isActive = false;
                    let baseSlot = 0;
                    if (flags.value === 0 || flags.value === 2) {
                        isActive = true;
                        if (flags.value === 2) {
                            const t = readVarUint32(bytes, p, payloadEnd);
                            if (!t) break;
                            tableIdx = t.value;
                            p = t.nextOffset;
                        }
                        if (p >= payloadEnd || bytes[p++] !== 0x41) break;
                        const off = readVarInt32(bytes, p, payloadEnd);
                        if (!off || off.nextOffset >= payloadEnd || bytes[off.nextOffset] !== 0x0b) break;
                        baseSlot = off.value >>> 0;
                        p = off.nextOffset + 1;
                        if (flags.value === 2) {
                            if (p >= payloadEnd) break;
                            p += 1; // elemkind
                        }
                    } else if (flags.value === 1 || flags.value === 3) {
                        if (p >= payloadEnd) break;
                        p += 1; // elemkind
                    } else {
                        break;
                    }
                    const n = readVarUint32(bytes, p, payloadEnd);
                    if (!n) break;
                    p = n.nextOffset;
                    let ok = true;
                    for (let i = 0; i < n.value; i++) {
                        const fn = readVarUint32(bytes, p, payloadEnd);
                        if (!fn) { ok = false; break; }
                        p = fn.nextOffset;
                        if (isActive && tableIdx === 0 && baseSlot + i === targetSlot) {
                            targetFuncIdx = fn.value;
                        }
                    }
                    if (!ok || targetFuncIdx !== null) break;
                }
            }
        } else if (id === 0 && nameStart < 0) {
            const nameLen = readVarUint32(bytes, payloadStart, payloadEnd);
            if (nameLen) {
                const secNameEnd = nameLen.nextOffset + nameLen.value;
                if (secNameEnd <= payloadEnd) {
                    const secName = utf8Decoder.decode(bytes.subarray(nameLen.nextOffset, secNameEnd));
                    if (secName === 'name') {
                        nameStart = secNameEnd;
                        nameEnd = payloadEnd;
                    }
                }
            }
        }
        pos = payloadEnd;
    }
    if (targetFuncIdx === null || nameStart < 0) return null;
    let p = nameStart;
    while (p < nameEnd) {
        const subId = bytes[p++];
        const subLen = readVarUint32(bytes, p, nameEnd);
        if (!subLen) return null;
        const subStart = subLen.nextOffset;
        const subEnd = subStart + subLen.value;
        if (subEnd > nameEnd) return null;
        if (subId === 1) {
            const count = readVarUint32(bytes, subStart, subEnd);
            if (!count) return null;
            let q = count.nextOffset;
            for (let i = 0; i < count.value; i++) {
                const idx = readVarUint32(bytes, q, subEnd);
                if (!idx) return null;
                const sLen = readVarUint32(bytes, idx.nextOffset, subEnd);
                if (!sLen) return null;
                const sEnd = sLen.nextOffset + sLen.value;
                if (sEnd > subEnd) return null;
                if (idx.value === targetFuncIdx) {
                    const fnName = utf8Decoder.decode(bytes.subarray(sLen.nextOffset, sEnd));
                    return fnName || null;
                }
                q = sEnd;
            }
            return null;
        }
        p = subEnd;
    }
    return null;
}

/**
 * Extracts active data-segment byte ranges (`{ memory, start, end }`) from raw WebAssembly bytes
 * (Section 11). Returns `null` if the module is malformed or contains a non-constant-offset active
 * data segment (so dev hot-swap fails closed instead of risking live memory corruption).
 */
export function readActiveDataRangesFromBytes(raw) {
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (
        bytes.length < 8
        || bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d
        || bytes[4] !== 0x01 || bytes[5] !== 0x00 || bytes[6] !== 0x00 || bytes[7] !== 0x00
    ) {
        return null;
    }
    const ranges = [];
    let pos = 8;
    while (pos < bytes.length) {
        const id = bytes[pos++];
        const sz = readVarUint32(bytes, pos, bytes.length);
        if (!sz) return null;
        const payloadStart = sz.nextOffset;
        const payloadEnd = payloadStart + sz.value;
        if (payloadEnd > bytes.length) return null;
        if (id === 11) {
            const count = readVarUint32(bytes, payloadStart, payloadEnd);
            if (!count) return null;
            let p = count.nextOffset;
            for (let s = 0; s < count.value; s++) {
                const mode = readVarUint32(bytes, p, payloadEnd);
                if (!mode) return null;
                p = mode.nextOffset;
                if (mode.value === 0 || mode.value === 2) {
                    let memory = 0;
                    if (mode.value === 2) {
                        const mem = readVarUint32(bytes, p, payloadEnd);
                        if (!mem) return null;
                        memory = mem.value;
                        p = mem.nextOffset;
                    }
                    if (p >= payloadEnd || bytes[p++] !== 0x41) return null;
                    const off = readVarInt32(bytes, p, payloadEnd);
                    if (!off || off.nextOffset >= payloadEnd || bytes[off.nextOffset] !== 0x0b) return null;
                    p = off.nextOffset + 1;
                    const len = readVarUint32(bytes, p, payloadEnd);
                    if (!len || len.nextOffset + len.value > payloadEnd) return null;
                    p = len.nextOffset + len.value;
                    const start = off.value >>> 0;
                    if (len.value > 0) {
                        ranges.push({ memory, start, end: start + len.value });
                    }
                } else if (mode.value === 1) {
                    const len = readVarUint32(bytes, p, payloadEnd);
                    if (!len || len.nextOffset + len.value > payloadEnd) return null;
                    p = len.nextOffset + len.value;
                } else {
                    return null;
                }
            }
            if (p !== payloadEnd) return null;
        }
        pos = payloadEnd;
    }
    return ranges;
}

/**
 * Extracts active element-segment slot ranges (`{ table, start, end }`) from raw WebAssembly bytes
 * (Section 9). Returns `null` if malformed or if an active segment uses a non-constant offset or
 * unsupported encoding.
 */
export function readActiveElementRangesFromBytes(raw) {
    const bytes = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    if (
        bytes.length < 8
        || bytes[0] !== 0x00 || bytes[1] !== 0x61 || bytes[2] !== 0x73 || bytes[3] !== 0x6d
        || bytes[4] !== 0x01 || bytes[5] !== 0x00 || bytes[6] !== 0x00 || bytes[7] !== 0x00
    ) {
        return null;
    }
    const ranges = [];
    let pos = 8;
    while (pos < bytes.length) {
        const id = bytes[pos++];
        const sz = readVarUint32(bytes, pos, bytes.length);
        if (!sz) return null;
        const payloadStart = sz.nextOffset;
        const payloadEnd = payloadStart + sz.value;
        if (payloadEnd > bytes.length) return null;
        if (id === 9) {
            const count = readVarUint32(bytes, payloadStart, payloadEnd);
            if (!count) return null;
            let p = count.nextOffset;
            for (let s = 0; s < count.value; s++) {
                const flags = readVarUint32(bytes, p, payloadEnd);
                if (!flags) return null;
                p = flags.nextOffset;
                let isActive = false;
                let table = 0;
                let start = 0;
                if (flags.value === 0 || flags.value === 2) {
                    isActive = true;
                    if (flags.value === 2) {
                        const t = readVarUint32(bytes, p, payloadEnd);
                        if (!t) return null;
                        table = t.value;
                        p = t.nextOffset;
                    }
                    if (p >= payloadEnd || bytes[p++] !== 0x41) return null;
                    const off = readVarInt32(bytes, p, payloadEnd);
                    if (!off || off.nextOffset >= payloadEnd || bytes[off.nextOffset] !== 0x0b) return null;
                    start = off.value >>> 0;
                    p = off.nextOffset + 1;
                    if (flags.value === 2) {
                        if (p >= payloadEnd) return null;
                        p += 1;
                    }
                } else if (flags.value === 1 || flags.value === 3) {
                    if (p >= payloadEnd) return null;
                    p += 1;
                } else {
                    return null;
                }
                const n = readVarUint32(bytes, p, payloadEnd);
                if (!n) return null;
                p = n.nextOffset;
                for (let i = 0; i < n.value; i++) {
                    const fn = readVarUint32(bytes, p, payloadEnd);
                    if (!fn) return null;
                    p = fn.nextOffset;
                }
                if (isActive && n.value > 0) {
                    ranges.push({ table, start, end: start + n.value });
                }
            }
            if (p !== payloadEnd) return null;
        }
        pos = payloadEnd;
    }
    return ranges;
}

function dataRangesContained(prevRanges, nextRanges) {
    if (!Array.isArray(nextRanges)) return false;
    if (nextRanges.length === 0) return true;
    if (!Array.isArray(prevRanges) || prevRanges.length === 0) return false;
    return nextRanges.every((next) => prevRanges.some(
        (prev) => prev.memory === next.memory && next.start >= prev.start && next.end <= prev.end,
    ));
}

function sameStringArray(a, b) {
    const left = Array.isArray(a) ? a : [];
    const right = Array.isArray(b) ? b : [];
    if (left.length !== right.length) return false;
    for (let i = 0; i < left.length; i++) {
        if (left[i] !== right[i]) return false;
    }
    return true;
}


/**
 * Decides whether `nextManifest` can be applied to a running `main` instance by hot-swapping only
 * changed cold split chunks into the live `Table(0)` without tearing down `main`.
 *
 * Returns `{ ok: true, changed }` when `main.hash`, `shared.hash`, `chunk_tag`, chunk ordering,
 * and every chunk's declared `imports` and `split_points` are identical; otherwise returns
 * `{ ok: false, reason }` so the caller falls back to a full in-page module swap.
 */
export function planChunkHotSwap(prevManifest, nextManifest) {
    const isBuildId = (v) => typeof v === 'string' && /^[0-9a-f]{16}$/.test(v);
    const isHash = (v) => typeof v === 'string' && /^[0-9a-f]{64}$/.test(v);
    if (!prevManifest || !nextManifest || !isBuildId(prevManifest.build_id) || !isBuildId(nextManifest.build_id)) {
        return { ok: false, reason: 'invalid-manifest' };
    }
    if (!isHash(prevManifest.main?.hash) || !isHash(nextManifest.main?.hash)) {
        return { ok: false, reason: 'missing-main-hash' };
    }
    if (prevManifest.main.hash !== nextManifest.main.hash) {
        return { ok: false, reason: 'main-changed' };
    }
    if ((prevManifest.chunk_tag ?? null) !== (nextManifest.chunk_tag ?? null)) {
        return { ok: false, reason: 'chunk-tag-changed' };
    }
    const prevShared = prevManifest.shared ?? null;
    const nextShared = nextManifest.shared ?? null;
    if (Boolean(prevShared) !== Boolean(nextShared)) {
        return { ok: false, reason: 'shared-changed' };
    }
    if (prevShared && nextShared) {
        if (!isHash(prevShared.hash) || !isHash(nextShared.hash) || prevShared.hash !== nextShared.hash) {
            return { ok: false, reason: 'shared-changed' };
        }
    }
    const prevChunks = Array.isArray(prevManifest.chunks) ? prevManifest.chunks : null;
    const nextChunks = Array.isArray(nextManifest.chunks) ? nextManifest.chunks : null;
    if (!prevChunks || !nextChunks || prevChunks.length !== nextChunks.length) {
        return { ok: false, reason: 'chunk-list-changed' };
    }
    const changed = [];
    for (let i = 0; i < prevChunks.length; i++) {
        const prev = prevChunks[i];
        const next = nextChunks[i];
        if (!prev || !next || typeof prev.name !== 'string' || prev.name !== next.name) {
            return { ok: false, reason: 'chunk-list-changed' };
        }
        if (!sameStringArray(prev.imports, next.imports)) {
            return { ok: false, reason: 'imports-changed' };
        }
        if (!sameStringArray(prev.split_points, next.split_points)) {
            return { ok: false, reason: 'split-points-changed' };
        }
        if (!isHash(prev.hash) || !isHash(next.hash)) {
            return { ok: false, reason: 'missing-chunk-hash' };
        }
        if (prev.hash !== next.hash || prev.file !== next.file) {
            changed.push(next.name);
        }
    }
    return { ok: true, changed };
}

/**
 * Parses a placeholder-stub slot map into `Map<number, { chunk: string | null, symbol: string }>`.
 *
 * Accepts:
 * - TSV text written by `rune split --slots-out` (`<slot>\t<chunk>\t<symbol>`, `#` comments ignored)
 * - JSON object text (`{ "42": "sym" }` or `{ "42": { "chunk": "cold-0", "symbol": "sym" } }`)
 * - A `Map` or plain object mapping slot numbers to a symbol string or `{ chunk?, symbol | function }`
 */
export function parseSlotMap(input) {
    const out = new Map();
    if (input === null || input === undefined) {
        return out;
    }
    const addEntry = (rawSlot, rawVal, context) => {
        const slot = typeof rawSlot === 'number'
            ? rawSlot
            : (typeof rawSlot === 'string' && /^\d+$/.test(rawSlot) ? Number(rawSlot) : NaN);
        if (!Number.isSafeInteger(slot) || slot < 0 || slot > 0xFFFFFFFF) {
            throw new Error(`Invalid table slot ${JSON.stringify(rawSlot)}${context}`);
        }
        let chunk = null;
        let symbol = null;
        if (typeof rawVal === 'string') {
            symbol = rawVal;
        } else if (rawVal && typeof rawVal === 'object') {
            if (typeof rawVal.chunk === 'string' && rawVal.chunk) {
                chunk = rawVal.chunk;
            }
            if (typeof rawVal.symbol === 'string') {
                symbol = rawVal.symbol;
            } else if (typeof rawVal.function === 'string') {
                symbol = rawVal.function;
            }
        }
        if (!symbol) {
            throw new Error(`Missing symbol name for slot ${slot}${context}`);
        }
        out.set(slot, { chunk, symbol });
    };

    if (input instanceof Map) {
        for (const [k, v] of input.entries()) {
            addEntry(k, v, '');
        }
        return out;
    }
    if (typeof input === 'string') {
        const trimmedStart = input.trimStart();
        if (!trimmedStart) {
            return out;
        }
        if (trimmedStart.startsWith('{')) {
            const parsed = JSON.parse(trimmedStart);
            if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
                throw new Error('Invalid JSON slot map: expected an object');
            }
            for (const [k, v] of Object.entries(parsed)) {
                addEntry(k, v, '');
            }
            return out;
        }
        const lines = input.split('\n');
        for (let i = 0; i < lines.length; i++) {
            const line = lines[i].replace(/\r$/, '');
            if (!line || line.startsWith('#')) {
                continue;
            }
            const firstTab = line.indexOf('\t');
            const secondTab = firstTab >= 0 ? line.indexOf('\t', firstTab + 1) : -1;
            if (firstTab < 0 || secondTab < 0) {
                throw new Error(
                    `Invalid split slot map line ${i + 1}: expected "<slot>\\t<chunk>\\t<symbol>"`,
                );
            }
            const rawSlot = line.slice(0, firstTab);
            const chunk = line.slice(firstTab + 1, secondTab);
            const symbol = line.slice(secondTab + 1);
            if (!chunk || chunk.includes('/') || chunk.includes('\\') || chunk === '.' || chunk === '..' || chunk.includes('..') || /\s/.test(chunk)) {
                throw new Error(`Invalid chunk name ${JSON.stringify(chunk)} on split slot map line ${i + 1}`);
            }
            addEntry(rawSlot, { chunk, symbol }, ` on split slot map line ${i + 1}`);
        }
        return out;
    }
    if (typeof input === 'object' && !Array.isArray(input)) {
        for (const [k, v] of Object.entries(input)) {
            addEntry(k, v, '');
        }
        return out;
    }
    throw new TypeError('Slot map must be a TSV/JSON string, Map, or plain object');
}

function isSlotMapUrl(value) {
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

function lookupSlotFunction(slotMap, slot, chunk) {
    if (!slotMap || typeof slot !== 'number' || !Number.isInteger(slot) || slot < 0) {
        return null;
    }
    const entry = slotMap.get(slot);
    if (!entry || !entry.symbol) {
        return null;
    }
    if (entry.chunk && chunk && entry.chunk !== chunk) {
        return null;
    }
    return entry.symbol;
}

function extractSlotMapOption(options) {
    if (options === null || options === undefined) {
        return null;
    }
    if (typeof options === 'string' || options instanceof Map) {
        return parseSlotMap(options);
    }
    if (typeof options === 'object' && !Array.isArray(options) && options.slotMap !== undefined && options.slotMap !== null) {
        return parseSlotMap(options.slotMap);
    }
    return null;
}

/**
 * Formats synchronous early-call load records from `window.__runeSplitSyncLoads()` into a
 * human-readable summary suitable for CI failures and logs.
 *
 * Optionally accepts `{ slotMap }` (or a `slotMap` TSV/JSON string or `Map` directly)
 * to resolve `function: null` entries on stripped builds.
 */
export function formatSyncLoadReport(records, options = {}) {
    if (!Array.isArray(records) || records.length === 0) {
        return '0 synchronous split-chunk loads';
    }
    const slotMap = extractSlotMapOption(options);
    const lines = records.map((rec) => {
        const chunk = rec?.chunk ?? '<unknown>';
        const fnName = rec?.function || lookupSlotFunction(slotMap, rec?.slot, rec?.chunk);
        const who = fnName
            ? fnName
            : (typeof rec?.slot === 'number' ? `<table slot ${rec.slot}>` : '<direct>');
        const bytes = typeof rec?.bytes === 'number' ? rec.bytes : 0;
        const fetchMs = typeof rec?.fetchMs === 'number' ? rec.fetchMs.toFixed(1) : '0.0';
        const compileMs = typeof rec?.compileMs === 'number' ? rec.compileMs.toFixed(1) : '0.0';
        return `  - ${chunk}: ${who} (${bytes} B, fetch ${fetchMs} ms, compile ${compileMs} ms)`;
    });
    return `${records.length} synchronous split-chunk load(s):\n${lines.join('\n')}`;
}

/**
 * Throws an `Error` listing every recorded synchronous early-call chunk load when
 * `records.length > maxSyncLoads` (default `0`).
 */
export function assertNoSyncLoads(records, options = {}) {
    const maxSyncLoads = Number.isInteger(options.maxSyncLoads) && options.maxSyncLoads >= 0
        ? options.maxSyncLoads
        : 0;
    const label = options.label ?? 'startup';
    const list = Array.isArray(records) ? records : [];
    if (list.length > maxSyncLoads) {
        const reportOpts = options.slotMap !== undefined ? { slotMap: options.slotMap } : undefined;
        throw new Error(
            `${label} triggered ${formatSyncLoadReport(list, reportOpts)} (allowed: ${maxSyncLoads}). `
            + 'Re-record the startup profile or add a --keep rule for the listed function(s).',
        );
    }
}

/**
 * Builds the `m` (`main`) import namespace from `main`'s WebAssembly exports,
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

function buildManifestIndex(manifest) {
    const byName = new Map();
    const bySplitPoint = new Map();
    const chunks = Array.isArray(manifest?.chunks) ? manifest.chunks : [];
    for (const chunk of chunks) {
        if (typeof chunk?.name === 'string' && !byName.has(chunk.name)) {
            byName.set(chunk.name, chunk);
        }
        if (Array.isArray(chunk?.split_points)) {
            for (const sp of chunk.split_points) {
                if (typeof sp === 'string' && !bySplitPoint.has(sp)) {
                    bySplitPoint.set(sp, chunk);
                }
            }
        }
    }
    return { byName, bySplitPoint };
}

function findChunkEntry(manifest, chunkName, index = null) {
    if (chunkName === 'shared') {
        return manifest?.shared ?? null;
    }
    if (!manifest || typeof chunkName !== 'string') {
        return null;
    }
    const resolved = index ?? buildManifestIndex(manifest);
    return resolved.byName.get(chunkName) ?? resolved.bySplitPoint.get(chunkName) ?? null;
}

/**
 * Single end-to-end deadline spanning manifest fetch, main readiness, fetch headers,
 * response body read, integrity verification, compilation, and instantiation.
 */
function createDeadline(timeoutMs, label) {
    const controller = typeof AbortController === 'function' ? new AbortController() : null;
    let timer = null;
    let settled = false;
    let settledError = null;
    let rejectDeadline = null;
    const promise = new Promise((_, reject) => {
        rejectDeadline = reject;
    });
    promise.catch(() => {});

    const fail = (err) => {
        if (settled) return;
        settled = true;
        settledError = err;
        if (timer !== null) {
            clearTimeout(timer);
            timer = null;
        }
        try {
            controller?.abort(err);
        } catch {
            // Ignore abort errors on custom fetch mocks.
        }
        rejectDeadline(err);
    };

    if (timeoutMs > 0) {
        timer = setTimeout(() => {
            fail(new SplitLoadError('TIMEOUT', `Timed out ${label} after ${timeoutMs}ms`));
        }, timeoutMs);
    }

    return {
        signal: controller?.signal,
        isTimedOut: () => settled,
        error: () => settledError,
        race(workPromise) {
            if (settled) return Promise.reject(settledError);
            return Promise.race([workPromise, promise]);
        },
        cancel(err) {
            fail(err);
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

function hasWasmContentType(response) {
    const contentType = typeof response?.headers?.get === 'function'
        ? response.headers.get('content-type')
        : null;
    if (typeof contentType !== 'string') return false;
    return contentType.split(';', 1)[0].trim().toLowerCase() === 'application/wasm';
}

function canStreamCompile(response) {
    return typeof WebAssembly.compileStreaming === 'function'
        && Boolean(response && response.ok && !response.bodyUsed)
        && hasWasmContentType(response);
}

function isTypeError(error) {
    return error instanceof TypeError || error?.name === 'TypeError';
}

async function compileWasmResponse(
    response,
    url,
    deadline,
    { allowStreaming = true, wrapCompileError = false, onBeforeCompile = null } = {},
) {
    if (allowStreaming && canStreamCompile(response)) {
        try {
            const mod = await deadline.race(
                Promise.resolve().then(() => WebAssembly.compileStreaming(response)),
            );
            return { mod, bytes: null };
        } catch (error) {
            if (deadline.isTimedOut()) throw deadline.error();
            if (error instanceof SplitLoadError) throw error;
            if (!isTypeError(error)) {
                if (wrapCompileError) {
                    throw new SplitLoadError('COMPILE', `Failed compiling split chunk ${url}: ${error?.message ?? error}`, {
                        cause: error,
                    });
                }
                throw error;
            }
            if (response.bodyUsed) {
                throw new SplitLoadError('FETCH', `Failed streaming bytes from ${url}: ${error?.message ?? error}`, {
                    status: response.status ?? 0,
                    cause: error,
                });
            }
            // Fall through without cloning (avoids buffering the full Wasm body in memory)
            // when compileStreaming rejects without consuming the body (e.g. non-Response mocks).
        }
    }
    const bytes = await readResponseBytes(response, url, deadline);
    if (onBeforeCompile) onBeforeCompile();
    try {
        const mod = await deadline.race(WebAssembly.compile(bytes));
        return { mod, bytes };
    } catch (error) {
        if (deadline.isTimedOut()) throw deadline.error();
        if (error instanceof SplitLoadError) throw error;
        if (wrapCompileError) {
            throw new SplitLoadError('COMPILE', `Failed compiling split chunk ${url}: ${error?.message ?? error}`, {
                cause: error,
            });
        }
        throw error;
    }
}

const SHA256_K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

/**
 * Pure-JS FIPS 180-4 SHA-256 fallback used whenever WebCrypto (`crypto.subtle`)
 * is unavailable (for example in non-HTTPS localhost or HTTP dev contexts).
 */
export function sha256PureJs(raw) {
    const data = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    const bitLen = data.length * 8;
    const paddedLen = (data.length + 9 + 63) & ~63;
    const buf = new Uint8Array(paddedLen);
    buf.set(data);
    buf[data.length] = 0x80;
    const view = new DataView(buf.buffer);
    view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
    view.setUint32(paddedLen - 4, bitLen >>> 0, false);

    let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
    let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
    const w = new Uint32Array(64);
    for (let off = 0; off < paddedLen; off += 64) {
        for (let i = 0; i < 16; i++) w[i] = view.getUint32(off + i * 4, false);
        for (let i = 16; i < 64; i++) {
            const s0 = ((w[i - 15] >>> 7) | (w[i - 15] << 25)) ^ ((w[i - 15] >>> 18) | (w[i - 15] << 14)) ^ (w[i - 15] >>> 3);
            const s1 = ((w[i - 2] >>> 17) | (w[i - 2] << 15)) ^ ((w[i - 2] >>> 19) | (w[i - 2] << 13)) ^ (w[i - 2] >>> 10);
            w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
        }
        let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, h = h7;
        for (let i = 0; i < 64; i++) {
            const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
            const ch = (e & f) ^ (~e & g);
            const t1 = (h + S1 + ch + SHA256_K[i] + w[i]) >>> 0;
            const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
            const maj = (a & b) ^ (a & c) ^ (b & c);
            const t2 = (S0 + maj) >>> 0;
            h = g; g = f; f = e; e = (d + t1) >>> 0;
            d = c; c = b; b = a; a = (t1 + t2) >>> 0;
        }
        h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
        h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + h) >>> 0;
    }
    return [h0, h1, h2, h3, h4, h5, h6, h7].map((v) => v.toString(16).padStart(8, '0')).join('');
}

async function sha256Hex(bytes, deadline, cryptoObj = globalThis.crypto) {
    const subtle = cryptoObj?.subtle;
    if (subtle && typeof subtle.digest === 'function') {
        try {
            const digest = await deadline.race(subtle.digest('SHA-256', bytes));
            const view = new Uint8Array(digest);
            let hex = '';
            for (let i = 0; i < view.length; i++) {
                hex += view[i].toString(16).padStart(2, '0');
            }
            return hex;
        } catch (error) {
            if (deadline.isTimedOut()) throw deadline.error();
        }
    }
    return sha256PureJs(bytes);
}

/**
 * Creates a split-chunk loader and installs `window.__runeSplitLoad` on the target global.
 * Call `bindMain(mainExports, { mainModule })` once `init()` resolves so chunks can bind
 * `main`'s memory, table, stack pointer, exported shims, and embedded `rune_build_id`.
 */
export function createSplitLoader(options = {}) {
    const fetchImpl = options.fetch ?? globalThis.fetch?.bind(globalThis);
    const syncFetchImpl = typeof options.syncFetch === 'function' ? options.syncFetch : defaultSyncFetchBytes;
    const perfObj = options.performance !== undefined ? options.performance : globalThis.performance;
    const nowMs = () => (perfObj && typeof perfObj.now === 'function' ? perfObj.now() : Date.now());
    const cryptoObj = options.crypto !== undefined ? options.crypto : globalThis.crypto;
    const defaultTimeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const assetOptions = { baseUrl: options.baseUrl, cacheBust: options.cacheBust };
    const manifestFile = options.manifestFile ?? 'split-manifest.json';
    const manifestUrlOpt = options.manifestUrl;
    const mainWasmUrlOpt = options.mainWasmUrl;
    let slotMapValue = null;
    let slotMapUrl = resolveSlotMapUrl(options.slotMapUrl, assetOptions);
    if (options.slotMap !== undefined && options.slotMap !== null) {
        if (isSlotMapUrl(options.slotMap)) {
            if (!slotMapUrl) {
                slotMapUrl = resolveSlotMapUrl(options.slotMap, assetOptions);
            }
        } else {
            slotMapValue = parseSlotMap(options.slotMap);
        }
    }
    let slotMapPromise = null;
    let slotMapSyncAttempted = false;
    const defaultExtraMainImports = options.extraMainImports;
    const defaultExtraImports = options.extraImports;
    const initialMainBuildId = options.mainBuildId !== undefined ? (options.mainBuildId || null) : undefined;
    const initialMainModule = options.mainModule ?? null;
    const initialMainBytes = (initialMainBuildId === undefined && initialMainModule === null)
        ? (options.mainBytes ?? null)
        : null;
    const verifyChunkOpt = typeof options.verifyChunk === 'function' ? options.verifyChunk : null;
    const verifyChunkReceiver = verifyChunkOpt
        ? (hasBufferKey(options) ? cloneOptionsWithoutMainBuffers(options) : options)
        : null;
    const initialPrefetchChunks = Array.isArray(options.prefetchChunks) ? options.prefetchChunks : null;
    const target = resolveGlobal(options);
    const loaded = new Map();
    const inflight = new Map();
    const compiled = new Map();
    const compiling = new Map();
    const chunkDataRanges = new Map();
    const activeDeadlines = new Set();
    const syncLoadRecords = [];

    let epoch = 0;
    let manifestValue = options.manifest ?? SPLIT_MANIFEST;
    let manifestPromise = null;
    let manifestIndex = null;
    let manifestIndexedFor = null;
    let mainImportObj = null;
    let mainModuleRef = initialMainModule;
    let mainBytesRef = initialMainBytes;
    let mainBuildIdKnown = initialMainBuildId;
    let mainBuildIdVerified = false;
    let mainWasmFetchPromise = null;
    let publishedBuildId = null;
    let destroyed = false;
    let resolveMainReady;
    const mainReady = new Promise((resolve) => {
        resolveMainReady = resolve;
    });

    function publishBuildId(buildId) {
        if (destroyed || !target) return;
        try {
            if (target[SPLIT_LOAD_GLOBAL] !== fn) return;
            publishedBuildId = buildId;
            publishedBuildIds.set(fn, buildId);
            target[BUILD_ID_GLOBAL] = buildId;
        } catch {
            // Ignore non-writable global objects.
        }
    }

    function maybePublishVerifiedBuildId() {
        if (destroyed) return;
        if (
            typeof mainBuildIdKnown === 'string'
            && /^[0-9a-f]{16}$/.test(mainBuildIdKnown)
            && manifestValue?.build_id === mainBuildIdKnown
        ) {
            mainBuildIdVerified = true;
            publishBuildId(mainBuildIdKnown);
        }
    }

    function invalidateManifestIndex() {
        manifestIndex = null;
        manifestIndexedFor = null;
    }

    function lookupChunkEntry(manifest, chunkName) {
        if (chunkName === 'shared') {
            return manifest?.shared ?? null;
        }
        if (!manifest || typeof chunkName !== 'string') {
            return null;
        }
        if (manifestIndexedFor !== manifest || manifestIndex === null) {
            manifestIndex = buildManifestIndex(manifest);
            manifestIndexedFor = manifest;
        }
        return findChunkEntry(manifest, chunkName, manifestIndex);
    }

    function bindMain(mainExports, bindOptions = {}) {
        const extraMainImports = bindOptions?.extraMainImports ?? defaultExtraMainImports;
        mainImportObj = buildMainImportObject(mainExports, extraMainImports);
        if (bindOptions?.mainModule) {
            const sameModule = bindOptions.mainModule === mainModuleRef;
            mainModuleRef = bindOptions.mainModule;
            mainBytesRef = null;
            if (typeof WebAssembly.Module?.customSections === 'function') {
                mainBuildIdKnown = readBuildIdFromModule(mainModuleRef);
                mainBuildIdVerified = false;
            } else if (bindOptions?.mainBytes) {
                mainBuildIdKnown = readBuildIdFromBytes(bindOptions.mainBytes);
                mainBuildIdVerified = false;
            } else if ('mainBuildId' in bindOptions) {
                mainBuildIdKnown = bindOptions.mainBuildId || null;
                mainBuildIdVerified = false;
            } else if (!sameModule || mainBuildIdKnown === undefined) {
                mainBuildIdKnown = null;
                mainBuildIdVerified = false;
            }
        } else if (bindOptions?.mainBytes) {
            mainModuleRef = null;
            mainBytesRef = null;
            mainBuildIdKnown = readBuildIdFromBytes(bindOptions.mainBytes);
            mainBuildIdVerified = false;
        } else if (bindOptions && 'mainBuildId' in bindOptions) {
            mainModuleRef = null;
            mainBytesRef = null;
            mainBuildIdKnown = bindOptions.mainBuildId || null;
            mainBuildIdVerified = false;
        }
        if (
            mainExports
            && typeof mainExports[LOADER_SLOT_EXPORT] === 'function'
            && typeof WebAssembly?.Table === 'function'
            && mainExports.__indirect_function_table instanceof WebAssembly.Table
        ) {
            const slot = mainExports[LOADER_SLOT_EXPORT]() >>> 0;
            const table = mainExports.__indirect_function_table;
            const bridge = new WebAssembly.Instance(
                new WebAssembly.Module(LOADER_BRIDGE_WASM),
                {
                    e: {
                        l: (chunkIndex, tableSlot) => {
                            const idx = chunkIndex >>> 0;
                            const targetSlot = tableSlot >>> 0;
                            const before = targetSlot < table.length ? table.get(targetSlot) : undefined;
                            loadSync(idx, { slot: targetSlot });
                            const after = targetSlot < table.length ? table.get(targetSlot) : undefined;
                            if (after === before || after == null) {
                                const chunkName = Array.isArray(manifestValue?.chunks) && manifestValue.chunks[idx]?.name
                                    ? manifestValue.chunks[idx].name
                                    : String(idx);
                                throw new SplitLoadError(
                                    'COMPILE',
                                    `Split chunk ${chunkName} (index ${idx}) did not populate Table(0)[${targetSlot}]`,
                                );
                            }
                        },
                    },
                },
            );
            table.set(slot, bridge.exports.l);
        }
        maybePublishVerifiedBuildId();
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
        const deadline = trackDeadline(timeoutMs, `compiling main wasm ${wasmUrl}`);
        try {
            const response = await fetchWithDeadline(fetchImpl, wasmUrl, deadline);
            const { mod, bytes } = await compileWasmResponse(response, wasmUrl, deadline, {
                allowStreaming: typeof WebAssembly.Module?.customSections === 'function',
                wrapCompileError: false,
            });
            if (!destroyed) {
                mainModuleRef = mod;
                mainBuildIdKnown = readBuildIdFromModule(mod) ?? (bytes ? readBuildIdFromBytes(bytes) : null);
                mainBytesRef = null;
                mainBuildIdVerified = false;
                maybePublishVerifiedBuildId();
            }
            return mod;
        } finally {
            deadline.clear();
        }
    }

    function prefetchSlotMap() {
        if (destroyed || !slotMapUrl || slotMapValue !== null || slotMapPromise || typeof fetchImpl !== 'function') {
            return;
        }
        slotMapPromise = Promise.resolve()
            .then(() => fetchImpl(slotMapUrl))
            .then((res) => {
                if (!res || !res.ok) return null;
                if (typeof res.text === 'function') return res.text();
                if (typeof res.arrayBuffer === 'function') {
                    return res.arrayBuffer().then((buf) => utf8Decoder.decode(new Uint8Array(buf)));
                }
                return null;
            })
            .then((text) => {
                if (!destroyed && text && slotMapValue === null) {
                    slotMapValue = parseSlotMap(text);
                }
            })
            .catch(() => {});
    }

    function lookupRuntimeSlotFunction(slot, chunk) {
        if (slot === null) {
            return null;
        }
        if (slotMapValue === null && slotMapUrl && !slotMapSyncAttempted) {
            slotMapSyncAttempted = true;
            try {
                const res = syncFetchImpl(slotMapUrl);
                if (res && res.ok && res.bytes) {
                    const bytes = res.bytes instanceof Uint8Array ? res.bytes : new Uint8Array(res.bytes);
                    slotMapValue = parseSlotMap(utf8Decoder.decode(bytes));
                }
            } catch {
                // Optional slot map lookup is best-effort and must never fail chunk loading.
            }
        }
        return lookupSlotFunction(slotMapValue, slot, chunk);
    }

    async function getManifest(deadlineOrOptions) {
        prefetchSlotMap();
        if (manifestValue) {
            maybePublishVerifiedBuildId();
            return manifestValue;
        }
        const isExternal = !deadlineOrOptions || typeof deadlineOrOptions.race !== 'function';
        const timeoutMs = isExternal
            ? (deadlineOrOptions?.timeoutMs ?? defaultTimeoutMs)
            : defaultTimeoutMs;
        const deadline = isExternal
            ? trackDeadline(timeoutMs, 'fetching split manifest')
            : deadlineOrOptions;
        try {
            if (!manifestPromise) {
                if (typeof fetchImpl !== 'function') {
                    throw new SplitLoadError('FETCH', 'No fetch implementation available to load split-manifest.json');
                }
                const url = manifestUrlOpt ?? resolveAssetUrl(manifestFile, assetOptions);
                manifestPromise = (async () => {
                    const res = await fetchWithDeadline(fetchImpl, url, deadline);
                    if (!res || !res.ok) {
                        const status = typeof res?.status === 'number' ? res.status : 0;
                        throw new SplitLoadError('FETCH', `HTTP ${status} fetching split manifest ${url}`, { status });
                    }
                    const parsed = await deadline.race(Promise.resolve().then(() => res.json()));
                    manifestValue = parsed;
                    invalidateManifestIndex();
                    maybePublishVerifiedBuildId();
                    return parsed;
                })().catch((err) => {
                    manifestPromise = null;
                    throw err;
                });
                manifestPromise.catch(() => {});
            }
            const resolved = await deadline.race(manifestPromise);
            maybePublishVerifiedBuildId();
            return resolved;
        } finally {
            if (isExternal) {
                deadline.clear();
            }
        }
    }

    async function resolveMainBuildId(manifest, deadline) {
        if (mainBuildIdKnown !== undefined) {
            mainBytesRef = null;
            return mainBuildIdKnown;
        }
        if (mainModuleRef) {
            mainBuildIdKnown = readBuildIdFromModule(mainModuleRef);
            mainBytesRef = null;
            return mainBuildIdKnown;
        }
        if (mainBytesRef) {
            mainBuildIdKnown = readBuildIdFromBytes(mainBytesRef);
            mainBytesRef = null;
            return mainBuildIdKnown;
        }
        const mainFile = manifest?.main?.file;
        if (mainFile && typeof fetchImpl === 'function') {
            if (!mainWasmFetchPromise) {
                const url = mainWasmUrlOpt ?? resolveAssetUrl(mainFile, assetOptions);
                mainWasmFetchPromise = (async () => {
                    const res = await fetchWithDeadline(fetchImpl, url, deadline);
                    const bytes = await readResponseBytes(res, url, deadline);
                    mainBuildIdKnown = readBuildIdFromBytes(bytes);
                    mainBytesRef = null;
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
        const expected = typeof manifest?.build_id === 'string' && /^[0-9a-f]{16}$/.test(manifest.build_id)
            ? manifest.build_id
            : null;
        if (!expected) {
            throw new SplitLoadError('STALE', 'Split manifest is missing a valid build_id', {
                expected: null,
                found: null,
            });
        }
        if (mainBuildIdVerified && mainBuildIdKnown === expected) {
            publishBuildId(expected);
            return expected;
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
        publishBuildId(expected);
        return expected;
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
            const actual = await sha256Hex(bytes, deadline, cryptoObj);
            if (actual !== entry.sha256) {
                throw new SplitLoadError(
                    'STALE',
                    `Split chunk ${entry.name ?? entry.file} integrity mismatch: expected sha256 ${entry.sha256}, got ${actual}`,
                    { expected: entry.sha256, found: actual },
                );
            }
        }
        if (verifyChunkOpt) {
            await deadline.race(Promise.resolve().then(() => verifyChunkOpt.call(verifyChunkReceiver, entry, bytes)));
        }
    }

    function trackDeadline(timeoutMs, label) {
        const deadline = createDeadline(timeoutMs, label);
        activeDeadlines.add(deadline);
        const origClear = deadline.clear;
        deadline.clear = () => {
            activeDeadlines.delete(deadline);
            origClear();
        };
        return deadline;
    }

    function ensureActive(expectedEpoch, chunkName) {
        if (destroyed) {
            throw new SplitLoadError('FETCH', `Split loader was destroyed while loading chunk ${String(chunkName)}`);
        }
        if (epoch !== expectedEpoch) {
            throw new SplitLoadError('STALE', `Split loader was reset while loading chunk ${String(chunkName)}`);
        }
    }

    function compileChunk(manifest, entry, canonicalName, deadline, loadEpoch) {
        if (destroyed) {
            return Promise.reject(new SplitLoadError('FETCH', `Split loader was destroyed while loading chunk ${canonicalName}`));
        }
        if (epoch !== loadEpoch) {
            return Promise.reject(new SplitLoadError('STALE', `Split loader was reset while loading chunk ${canonicalName}`));
        }
        if (compiled.has(canonicalName)) {
            return Promise.resolve(compiled.get(canonicalName));
        }
        if (compiling.has(canonicalName)) {
            return deadline.race(compiling.get(canonicalName));
        }
        if (typeof fetchImpl !== 'function') {
            return Promise.reject(new SplitLoadError('FETCH', `No fetch implementation available to load chunk ${canonicalName}`));
        }
        const compileTask = (async () => {
            const url = resolveAssetUrl(entry.file, assetOptions);
            const response = await fetchWithDeadline(fetchImpl, url, deadline);
            if (response && (response.status === 404 || response.status === 410)) {
                throw new SplitLoadError(
                    'STALE',
                    `HTTP ${response.status} fetching content-addressed split chunk ${canonicalName} (${entry.file})`,
                    {
                        status: response.status,
                        expected: manifest.build_id ?? '',
                        found: `http-${response.status}`,
                    },
                );
            }
            const needsChunkBytes = (typeof entry.raw_bytes === 'number' && entry.raw_bytes > 0)
                || (typeof entry.sha256 === 'string' && entry.sha256.length > 0)
                || typeof verifyChunkOpt === 'function';
            let wasmModule;
            if (!needsChunkBytes && canStreamCompile(response)) {
                ensureActive(loadEpoch, canonicalName);
                ({ mod: wasmModule } = await compileWasmResponse(response, url, deadline, {
                    allowStreaming: true,
                    wrapCompileError: true,
                    onBeforeCompile: () => ensureActive(loadEpoch, canonicalName),
                }));
            } else {
                const bytes = await readResponseBytes(response, url, deadline);
                await verifyChunkBytes(entry, bytes, deadline);
                ensureActive(loadEpoch, canonicalName);
                try {
                    wasmModule = await deadline.race(WebAssembly.compile(bytes));
                } catch (error) {
                    if (deadline.isTimedOut()) throw deadline.error();
                    if (error instanceof SplitLoadError) throw error;
                    throw new SplitLoadError('COMPILE', `Failed compiling split chunk ${url}: ${error?.message ?? error}`, {
                        cause: error,
                    });
                }
                chunkDataRanges.set(canonicalName, readActiveDataRangesFromBytes(bytes));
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

            ensureActive(loadEpoch, canonicalName);
            compiled.set(canonicalName, wasmModule);
            return wasmModule;
        })();
        compileTask.catch(() => {});
        compiling.set(canonicalName, compileTask);
        return (async () => {
            try {
                return await deadline.race(compileTask);
            } finally {
                if (compiling.get(canonicalName) === compileTask) {
                    compiling.delete(canonicalName);
                }
            }
        })();
    }

    async function load(chunkName, loadOptions = {}) {
        const loadEpoch = epoch;
        const timeoutMs = loadOptions.timeoutMs ?? defaultTimeoutMs;
        const ownDeadline = !loadOptions._deadline;
        const deadline = loadOptions._deadline ?? trackDeadline(timeoutMs, `loading split chunk ${String(chunkName)}`);

        try {
            ensureActive(loadEpoch, chunkName);
            const manifest = manifestValue || await getManifest(deadline);
            ensureActive(loadEpoch, chunkName);
            const entry = lookupChunkEntry(manifest, chunkName);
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
                const mainKnown = mainImportObj !== null
                    || mainBuildIdKnown !== undefined
                    || mainModuleRef !== null
                    || mainBytesRef !== null;
                let verifiedMain = false;
                if (mainKnown) {
                    await verifyMainBuildId(manifest, deadline);
                    ensureActive(loadEpoch, canonicalName);
                    verifiedMain = true;
                }

                const declaredShared = canonicalName !== 'shared'
                    && Array.isArray(entry.imports)
                    && entry.imports.includes('shared');
                let sharedTask = null;
                if (declaredShared) {
                    if (!manifest.shared) {
                        throw new SplitLoadError('COMPILE', `Split chunk ${canonicalName} requires shared chunk, but manifest.shared is null`);
                    }
                    sharedTask = load('shared', { timeoutMs });
                    sharedTask.catch(() => {});
                }

                const wasmModule = await compileChunk(manifest, entry, canonicalName, deadline, loadEpoch);

                const needsShared = declaredShared || (
                    canonicalName !== 'shared'
                    && typeof WebAssembly.Module.imports === 'function'
                    && WebAssembly.Module.imports(wasmModule).some((imp) => imp.module === SHARED_IMPORT_MODULE)
                );
                if (needsShared && !manifest.shared) {
                    throw new SplitLoadError('COMPILE', `Split chunk ${canonicalName} requires shared chunk, but manifest.shared is null`);
                }
                if (needsShared && !sharedTask) {
                    sharedTask = load('shared', { ...loadOptions, _deadline: deadline });
                    sharedTask.catch(() => {});
                }

                const mainNs = mainImportObj ?? await deadline.race(mainReady);
                ensureActive(loadEpoch, canonicalName);
                if (!mainNs) {
                    throw new SplitLoadError('FETCH', `Split loader was destroyed while loading chunk ${canonicalName}`);
                }
                if (!verifiedMain || !mainBuildIdVerified || mainBuildIdKnown !== manifest.build_id) {
                    await verifyMainBuildId(manifest, deadline);
                    ensureActive(loadEpoch, canonicalName);
                }

                const importObject = Object.create(null);
                if (defaultExtraImports && typeof defaultExtraImports === 'object') {
                    for (const key of Object.keys(defaultExtraImports)) {
                        importObject[key] = defaultExtraImports[key];
                    }
                }
                importObject[MAIN_IMPORT_MODULE] = mainNs;
                if (needsShared) {
                    const sharedLoaded = await deadline.race(sharedTask);
                    ensureActive(loadEpoch, canonicalName);
                    importObject[SHARED_IMPORT_MODULE] = sharedLoaded.exports;
                }

                // A synchronous early-call (loadSync) may have instantiated this chunk while
                // our async fetch/compile was in flight; avoid re-running active data segments.
                if (loaded.has(canonicalName)) {
                    compiled.delete(canonicalName);
                    return loaded.get(canonicalName);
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
                ensureActive(loadEpoch, canonicalName);
                if (!mainBuildIdVerified || mainBuildIdKnown !== manifest.build_id) {
                    await verifyMainBuildId(manifest, deadline);
                    ensureActive(loadEpoch, canonicalName);
                }
                const result = { exports: instance.exports, buildId: manifest.build_id };
                loaded.set(canonicalName, result);
                compiled.delete(canonicalName);
                return result;
            })();

            task.catch(() => {});
            inflight.set(canonicalName, task);
            try {
                return await deadline.race(task);
            } finally {
                if (inflight.get(canonicalName) === task) {
                    inflight.delete(canonicalName);
                }
            }
        } finally {
            if (ownDeadline) {
                deadline.clear();
            }
        }
    }

    function loadSync(chunkNameOrIndex, loadOptions = {}) {
        if (destroyed) {
            throw new SplitLoadError('FETCH', `Split loader was destroyed while loading chunk ${String(chunkNameOrIndex)}`);
        }
        if (!mainImportObj) {
            throw new SplitLoadError('FETCH', `Cannot synchronously load split chunk ${String(chunkNameOrIndex)} before bindMain()`);
        }
        if (!manifestValue) {
            const url = manifestUrlOpt ?? resolveAssetUrl(manifestFile, assetOptions);
            const res = syncFetchImpl(url);
            if (!res || !res.ok || !res.bytes) {
                const status = typeof res?.status === 'number' ? res.status : 0;
                throw new SplitLoadError('FETCH', `HTTP ${status} fetching split manifest ${url}`, { status });
            }
            manifestValue = JSON.parse(utf8Decoder.decode(res.bytes));
            invalidateManifestIndex();
            maybePublishVerifiedBuildId();
        }
        const manifest = manifestValue;
        const expected = typeof manifest?.build_id === 'string' && /^[0-9a-f]{16}$/.test(manifest.build_id)
            ? manifest.build_id
            : null;
        if (!expected) {
            throw new SplitLoadError('STALE', 'Split manifest is missing a valid build_id', {
                expected: null,
                found: null,
            });
        }
        if (mainBuildIdKnown === undefined && mainModuleRef) {
            mainBuildIdKnown = readBuildIdFromModule(mainModuleRef);
            mainBytesRef = null;
        } else if (mainBuildIdKnown === undefined && mainBytesRef) {
            mainBuildIdKnown = readBuildIdFromBytes(mainBytesRef);
            mainBytesRef = null;
        }
        if (mainBuildIdKnown !== undefined && mainBuildIdKnown !== expected) {
            throw new SplitLoadError(
                'STALE',
                mainBuildIdKnown
                    ? `Main wasm rune_build_id mismatch: expected ${expected}, found ${mainBuildIdKnown}`
                    : `Main wasm is missing required rune_build_id custom section (expected ${expected})`,
                { expected, found: mainBuildIdKnown ?? null },
            );
        }
        if (mainBuildIdKnown === expected) {
            mainBuildIdVerified = true;
            publishBuildId(expected);
        }

        const entry = typeof chunkNameOrIndex === 'number'
            ? (Array.isArray(manifest.chunks) ? manifest.chunks[chunkNameOrIndex] ?? null : null)
            : lookupChunkEntry(manifest, chunkNameOrIndex);
        if (!entry) {
            throw new SplitLoadError('UNKNOWN_CHUNK', `Unknown split chunk: ${String(chunkNameOrIndex)}`);
        }
        const canonicalName = entry.name || String(chunkNameOrIndex);
        if (loaded.has(canonicalName)) {
            return loaded.get(canonicalName);
        }
        const loadStart = nowMs();
        const rawSlot = loadOptions?.slot;
        const triggerSlot = typeof rawSlot === 'number' && Number.isInteger(rawSlot) && rawSlot >= 0
            ? rawSlot
            : null;
        let fetchedBytes = 0;
        let fetchMs = 0;
        let compileMs = 0;
        let rawChunkBytes = null;

        const declaredShared = canonicalName !== 'shared'
            && Array.isArray(entry.imports)
            && entry.imports.includes('shared');
        let sharedLoaded = null;
        if (declaredShared) {
            if (!manifest.shared) {
                throw new SplitLoadError('COMPILE', `Split chunk ${canonicalName} requires shared chunk, but manifest.shared is null`);
            }
            sharedLoaded = loadSync('shared');
        }

        let wasmModule = compiled.get(canonicalName) ?? null;
        if (!wasmModule) {
            const url = resolveAssetUrl(entry.file, assetOptions);
            const fetchStart = nowMs();
            const res = syncFetchImpl(url);
            fetchMs = Math.max(0, nowMs() - fetchStart);
            const status = typeof res?.status === 'number' ? res.status : 0;
            if (status === 404 || status === 410) {
                throw new SplitLoadError(
                    'STALE',
                    `HTTP ${status} fetching content-addressed split chunk ${canonicalName} (${entry.file})`,
                    { status, expected, found: `http-${status}` },
                );
            }
            if (!res || !res.ok || !res.bytes) {
                throw new SplitLoadError('FETCH', `HTTP ${status} fetching split chunk ${url}`, { status });
            }
            const bytes = res.bytes instanceof Uint8Array ? res.bytes : new Uint8Array(res.bytes);
            rawChunkBytes = bytes;
            fetchedBytes = bytes.byteLength;
            if (typeof entry.raw_bytes === 'number' && entry.raw_bytes > 0 && bytes.byteLength !== entry.raw_bytes) {
                throw new SplitLoadError(
                    'STALE',
                    `Split chunk ${canonicalName} size mismatch: expected ${entry.raw_bytes} bytes, got ${bytes.byteLength}`,
                    { expected: entry.raw_bytes, found: bytes.byteLength },
                );
            }
            if (typeof entry.sha256 === 'string' && entry.sha256) {
                const actual = sha256PureJs(bytes);
                if (actual !== entry.sha256) {
                    throw new SplitLoadError(
                        'STALE',
                        `Split chunk ${canonicalName} integrity mismatch: expected sha256 ${entry.sha256}, got ${actual}`,
                        { expected: entry.sha256, found: actual },
                    );
                }
            }
            const compileStart = nowMs();
            try {
                wasmModule = new WebAssembly.Module(bytes);
            } catch (error) {
                throw new SplitLoadError('COMPILE', `Failed synchronously compiling split chunk ${url}: ${error?.message ?? error}`, {
                    cause: error,
                });
            }
            compileMs = Math.max(0, nowMs() - compileStart);
            const chunkBuildId = readBuildIdFromModule(wasmModule);
            if (chunkBuildId && chunkBuildId !== expected) {
                throw new SplitLoadError(
                    'STALE',
                    `Split chunk ${canonicalName} build_id mismatch: expected ${expected}, found ${chunkBuildId}`,
                    { expected, found: chunkBuildId },
                );
            }
        }

        const needsShared = declaredShared || (
            canonicalName !== 'shared'
            && typeof WebAssembly.Module.imports === 'function'
            && WebAssembly.Module.imports(wasmModule).some((imp) => imp.module === SHARED_IMPORT_MODULE)
        );
        if (needsShared && !sharedLoaded) {
            if (!manifest.shared) {
                throw new SplitLoadError('COMPILE', `Split chunk ${canonicalName} requires shared chunk, but manifest.shared is null`);
            }
            sharedLoaded = loadSync('shared');
        }

        const importObject = Object.create(null);
        if (defaultExtraImports && typeof defaultExtraImports === 'object') {
            for (const key of Object.keys(defaultExtraImports)) {
                importObject[key] = defaultExtraImports[key];
            }
        }
        importObject[MAIN_IMPORT_MODULE] = mainImportObj;
        if (needsShared) {
            importObject[SHARED_IMPORT_MODULE] = sharedLoaded.exports;
        }

        const liveTable = mainImportObj.__indirect_function_table;
        const checkSlot = triggerSlot !== null
            && typeof WebAssembly?.Table === 'function'
            && liveTable instanceof WebAssembly.Table;
        const slotBefore = checkSlot && triggerSlot < liveTable.length
            ? liveTable.get(triggerSlot)
            : undefined;

        let instance;
        try {
            instance = new WebAssembly.Instance(wasmModule, importObject);
        } catch (error) {
            throw new SplitLoadError(
                'COMPILE',
                `Failed synchronously instantiating split chunk ${canonicalName}: ${error?.message ?? error}`,
                { cause: error },
            );
        }
        const result = { exports: instance.exports, buildId: expected };
        loaded.set(canonicalName, result);
        if (rawChunkBytes) {
            chunkDataRanges.set(canonicalName, readActiveDataRangesFromBytes(rawChunkBytes));
        }
        compiled.delete(canonicalName);
        if (checkSlot) {
            const slotAfter = triggerSlot < liveTable.length ? liveTable.get(triggerSlot) : undefined;
            if (slotAfter === slotBefore || slotAfter == null) {
                const chunkDesc = typeof chunkNameOrIndex === 'number'
                    ? `${canonicalName} (index ${chunkNameOrIndex})`
                    : canonicalName;
                throw new SplitLoadError(
                    'COMPILE',
                    `Split chunk ${chunkDesc} did not populate Table(0)[${triggerSlot}]`,
                );
            }
        }
        const loadEnd = nowMs();
        let triggerFunction = (rawChunkBytes && triggerSlot !== null)
            ? readSlotFunctionNameFromBytes(rawChunkBytes, triggerSlot)
            : null;
        if (!triggerFunction && triggerSlot !== null) {
            triggerFunction = lookupRuntimeSlotFunction(triggerSlot, canonicalName);
        }
        const record = Object.freeze({
            chunk: canonicalName,
            bytes: fetchedBytes,
            fetchMs,
            compileMs,
            slot: triggerSlot,
            function: triggerFunction,
        });
        syncLoadRecords.push(record);
        if (perfObj && typeof perfObj.measure === 'function') {
            const label = triggerFunction
                ? `rune:split:sync-load:${canonicalName}:${triggerFunction}`
                : `rune:split:sync-load:${canonicalName}`;
            try {
                perfObj.measure(label, {
                    start: loadStart,
                    end: loadEnd,
                    detail: { ...record },
                });
            } catch {
                // Ignore environments without PerformanceMeasureOptions support.
            }
        }
        return result;
    }

    function syncLoads() {
        return syncLoadRecords.map((record) => ({ ...record }));
    }

    function chunks() {
        const list = Array.isArray(manifestValue?.chunks) ? manifestValue.chunks : [];
        const names = [];
        const seen = new Set();
        for (const entry of list) {
            const name = typeof entry?.name === 'string' ? entry.name : '';
            if (name && !seen.has(name)) {
                seen.add(name);
                names.push(name);
            }
        }
        return names;
    }

    function resolveChunkName(chunkName) {
        if (typeof chunkName !== 'string' || !chunkName || !manifestValue) {
            return null;
        }
        const entry = lookupChunkEntry(manifestValue, chunkName);
        if (!entry) {
            return null;
        }
        return entry.name || chunkName;
    }

    function prefetch(chunkName, loadOptions = {}) {
        if (typeof chunkName !== 'string' || !chunkName) {
            return Promise.resolve(null);
        }
        if (manifestValue) {
            const canonicalName = resolveChunkName(chunkName);
            if (!canonicalName) {
                return Promise.resolve(null);
            }
            if (loaded.has(canonicalName)) {
                return Promise.resolve(loaded.get(canonicalName));
            }
            if (inflight.has(canonicalName)) {
                return inflight.get(canonicalName).catch(() => null);
            }
            return load(canonicalName, loadOptions).catch(() => null);
        }
        return load(chunkName, loadOptions).catch(() => null);
    }

    /**
     * Attempts a dev-only in-place hot swap of changed cold split chunks against the live `main`
     * instance and its `Table(0)`. Fetches, compiles, and checks imports, `Table(0)` bounds, and
     * active data-segment ranges for every changed already-loaded chunk before instantiating any.
     *
     * Returns `{ swapped: true, chunks, updated, buildId }` on success, or
     * `{ swapped: false, reason }` when the caller must fall back to a full in-page module swap.
     */
    async function hotSwap(nextManifestOrUrl, swapOptions = {}) {
        if (destroyed || !mainImportObj || !manifestValue) {
            return { swapped: false, reason: 'not-ready' };
        }
        if (inflight.size > 0 || compiling.size > 0) {
            return { swapped: false, reason: 'inflight' };
        }
        const swapEpoch = epoch;
        const timeoutMs = swapOptions.timeoutMs ?? defaultTimeoutMs;
        const deadline = trackDeadline(timeoutMs, 'hot-swapping split chunks');
        try {
            let nextManifest = nextManifestOrUrl;
            if (typeof nextManifestOrUrl === 'string') {
                if (typeof fetchImpl !== 'function') {
                    return { swapped: false, reason: 'no-fetch' };
                }
                const res = await fetchWithDeadline(fetchImpl, nextManifestOrUrl, deadline);
                if (!res || !res.ok) {
                    return { swapped: false, reason: 'manifest-fetch-failed' };
                }
                nextManifest = await deadline.race(Promise.resolve().then(() => res.json()));
            }
            if (destroyed || epoch !== swapEpoch || inflight.size > 0 || compiling.size > 0) {
                return { swapped: false, reason: 'inflight' };
            }
            const plan = planChunkHotSwap(manifestValue, nextManifest);
            if (!plan.ok) {
                return { swapped: false, reason: plan.reason };
            }
            const nextIndex = buildManifestIndex(nextManifest);
            const swapAssetOptions = {
                baseUrl: assetOptions.baseUrl,
                cacheBust: swapOptions.cacheBust !== undefined ? swapOptions.cacheBust : assetOptions.cacheBust,
            };
            const liveTable = mainImportObj.__indirect_function_table;
            const tableLen = liveTable && typeof liveTable.length === 'number' ? liveTable.length : 0;
            const prepared = [];
            for (const name of plan.changed) {
                if (!loaded.has(name)) continue;
                if (typeof fetchImpl !== 'function') {
                    return { swapped: false, reason: 'no-fetch' };
                }
                const entry = findChunkEntry(nextManifest, name, nextIndex);
                if (!entry) {
                    return { swapped: false, reason: 'chunk-list-changed' };
                }
                const url = resolveAssetUrl(entry.file, swapAssetOptions);
                const response = await fetchWithDeadline(fetchImpl, url, deadline);
                const bytes = await readResponseBytes(response, url, deadline);
                await verifyChunkBytes(entry, bytes, deadline);
                const dataRanges = readActiveDataRangesFromBytes(bytes);
                if (!dataRangesContained(chunkDataRanges.get(name) ?? null, dataRanges)) {
                    return { swapped: false, reason: 'memory-layout-changed' };
                }
                const elemRanges = readActiveElementRangesFromBytes(bytes);
                if (!elemRanges || elemRanges.some((r) => r.table !== 0 || r.end > tableLen)) {
                    return { swapped: false, reason: 'table-layout-changed' };
                }
                const wasmModule = await deadline.race(WebAssembly.compile(bytes));
                const chunkBuildId = readBuildIdFromModule(wasmModule);
                if (chunkBuildId && chunkBuildId !== nextManifest.build_id) {
                    return { swapped: false, reason: 'build-id-mismatch' };
                }
                const importObject = Object.create(null);
                if (defaultExtraImports && typeof defaultExtraImports === 'object') {
                    for (const key of Object.keys(defaultExtraImports)) {
                        importObject[key] = defaultExtraImports[key];
                    }
                }
                importObject[MAIN_IMPORT_MODULE] = mainImportObj;
                const declaredShared = Array.isArray(entry.imports) && entry.imports.includes('shared');
                const modImports = typeof WebAssembly.Module?.imports === 'function'
                    ? WebAssembly.Module.imports(wasmModule)
                    : null;
                if (!modImports) {
                    return { swapped: false, reason: 'imports-unknown' };
                }
                const needsShared = declaredShared || modImports.some((imp) => imp.module === SHARED_IMPORT_MODULE);
                if (needsShared) {
                    const sharedLoaded = loaded.get('shared');
                    if (!sharedLoaded) {
                        return { swapped: false, reason: 'imports-changed' };
                    }
                    importObject[SHARED_IMPORT_MODULE] = sharedLoaded.exports;
                }
                for (const imp of modImports) {
                    const ns = importObject[imp.module];
                    if (!ns || !(imp.name in ns)) {
                        return { swapped: false, reason: 'imports-changed' };
                    }
                }
                prepared.push({ name, wasmModule, importObject, dataRanges });
            }
            if (destroyed || epoch !== swapEpoch || inflight.size > 0 || compiling.size > 0) {
                return { swapped: false, reason: 'inflight' };
            }
            const instantiated = [];
            for (const item of prepared) {
                let instance;
                try {
                    instance = await deadline.race(WebAssembly.instantiate(item.wasmModule, item.importObject));
                } catch (error) {
                    return { swapped: false, reason: 'instantiate-failed', error };
                }
                instantiated.push({ ...item, instance });
            }
            if (destroyed || epoch !== swapEpoch) {
                return { swapped: false, reason: 'reset' };
            }
            manifestValue = nextManifest;
            invalidateManifestIndex();
            if (swapOptions.cacheBust !== undefined) {
                assetOptions.cacheBust = swapOptions.cacheBust;
            }
            mainBuildIdKnown = nextManifest.build_id;
            mainBuildIdVerified = true;
            publishBuildId(nextManifest.build_id);
            for (const [k, v] of loaded.entries()) {
                loaded.set(k, { exports: v.exports, buildId: nextManifest.build_id });
            }
            for (const item of instantiated) {
                loaded.set(item.name, { exports: item.instance.exports, buildId: nextManifest.build_id });
                chunkDataRanges.set(item.name, item.dataRanges);
                compiled.delete(item.name);
            }
            for (const name of plan.changed) {
                if (!loaded.has(name)) {
                    compiled.delete(name);
                    chunkDataRanges.delete(name);
                }
            }
            return {
                swapped: true,
                chunks: instantiated.map((item) => item.name),
                updated: plan.changed,
                buildId: nextManifest.build_id,
            };
        } catch (error) {
            return { swapped: false, reason: 'error', error };
        } finally {
            deadline.clear();
        }
    }

    function reset() {
        epoch += 1;
        loaded.clear();
        inflight.clear();
        compiled.clear();
        compiling.clear();
        chunkDataRanges.clear();
        syncLoadRecords.length = 0;
        invalidateManifestIndex();
        mainBuildIdVerified = false;
    }

    const fn = (chunkName, loadOptions) => load(chunkName, loadOptions);
    const loadSyncFn = (chunkNameOrIndex, loadOptions) => loadSync(chunkNameOrIndex, loadOptions);
    const syncLoadsFn = () => syncLoads();
    const prefetchFn = (chunkName, loadOptions) => prefetch(chunkName, loadOptions);
    const chunksFn = () => chunks();
    if (target) {
        try {
            const prev = target[SPLIT_LOAD_GLOBAL];
            target[SPLIT_LOAD_GLOBAL] = fn;
            if (target[SPLIT_LOAD_GLOBAL] === fn && prev !== fn && typeof prev === 'function') {
                const prevId = publishedBuildIds.get(prev);
                if (prevId !== undefined && target[BUILD_ID_GLOBAL] === prevId) {
                    delete target[BUILD_ID_GLOBAL];
                }
                publishedBuildIds.delete(prev);
            }
            target[SPLIT_LOAD_SYNC_GLOBAL] = loadSyncFn;
            target[SPLIT_SYNC_LOADS_GLOBAL] = syncLoadsFn;
            target[SPLIT_PREFETCH_GLOBAL] = prefetchFn;
            target[SPLIT_CHUNKS_GLOBAL] = chunksFn;
        } catch {
            // Ignore non-writable global objects.
        }
    }

    function destroy() {
        destroyed = true;
        reset();
        const destroyError = new SplitLoadError('FETCH', 'Split loader was destroyed');
        for (const deadline of [...activeDeadlines]) {
            deadline.cancel(destroyError);
            deadline.clear();
        }
        if (mainImportObj === null) {
            resolveMainReady(null);
        }
        if (target) {
            try {
                const isActive = target[SPLIT_LOAD_GLOBAL] === fn;
                if (isActive) {
                    delete target[SPLIT_LOAD_GLOBAL];
                }
                if (target[SPLIT_LOAD_SYNC_GLOBAL] === loadSyncFn) {
                    delete target[SPLIT_LOAD_SYNC_GLOBAL];
                }
                if (target[SPLIT_SYNC_LOADS_GLOBAL] === syncLoadsFn) {
                    delete target[SPLIT_SYNC_LOADS_GLOBAL];
                }
                if (target[SPLIT_PREFETCH_GLOBAL] === prefetchFn) {
                    delete target[SPLIT_PREFETCH_GLOBAL];
                }
                if (target[SPLIT_CHUNKS_GLOBAL] === chunksFn) {
                    delete target[SPLIT_CHUNKS_GLOBAL];
                }
                if (isActive && publishedBuildId !== null && target[BUILD_ID_GLOBAL] === publishedBuildId) {
                    delete target[BUILD_ID_GLOBAL];
                }
            } catch {
                // Ignore non-writable global objects.
            }
        }
        mainBytesRef = null;
        mainModuleRef = null;
        mainWasmFetchPromise = null;
        publishedBuildIds.delete(fn);
        publishedBuildId = null;
    }

    if (initialPrefetchChunks) {
        for (const name of new Set(initialPrefetchChunks)) {
            prefetch(name);
        }
    }

    return {
        load,
        loadSync,
        syncLoads,
        prefetch,
        chunks,
        resolveChunkName,
        bindMain,
        compileMain,
        getManifest,
        hotSwap,
        reset,
        destroy,
    };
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