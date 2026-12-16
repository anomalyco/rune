import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';

import {
    BUILD_ID_GLOBAL,
    SPLIT_CHUNKS_GLOBAL,
    SPLIT_LOAD_GLOBAL,
    SPLIT_PREFETCH_GLOBAL,
    SplitLoadError,
    createSplitLoader,
} from './web-chunk-loader.mjs';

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

const sha256Hex = (bytes) => createHash('sha256').update(bytes).digest('hex');

const MAIN_BUILD_ID = '0123456789abcdef';

// Minimal main module exporting memory, __indirect_function_table, __stack_pointer,
// and an imported/exported call counter hook via a mutable i32 global `impl_calls`.
function makeMainWasm(buildId = MAIN_BUILD_ID) {
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        // Type section: () -> i32
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        // Function section: 1 fn (get_impl_calls)
        ...encodeSec(3, [1, 0]),
        // Table section: funcref min 4
        ...encodeSec(4, [1, 0x70, 0x00, 4]),
        // Memory section: min 1 page
        ...encodeSec(5, [1, 0x00, 1]),
        // Global section: __stack_pointer (mut i32 = 1024), impl_calls (mut i32 = 0)
        ...encodeSec(6, [
            2,
            0x7f, 0x01, 0x41, ...encodeU32(1024), 0x0b,
            0x7f, 0x01, 0x41, 0x00, 0x0b,
        ]),
        // Export section
        ...encodeSec(7, [
            5,
            ...encodeStr('memory'), 0x02, 0,
            ...encodeStr('__indirect_function_table'), 0x01, 0,
            ...encodeStr('__stack_pointer'), 0x03, 0,
            ...encodeStr('impl_calls'), 0x03, 1,
            ...encodeStr('get_impl_calls'), 0x00, 0,
        ]),
        // Code section: get_impl_calls() { global.get 1 }
        ...encodeSec(10, [1, 4, 0, 0x23, 1, 0x0b]),
        ...(buildId ? encodeCustom('rune_build_id', buildId) : []),
    ]);
}

// Minimal split chunk exporting `__rune_split_impl_inspector_open(x) -> x * 2` while incrementing
// `__rune_main.impl_calls`. Compiling/instantiating the chunk during prefetch must NOT invoke it.
function makeInspectorChunkWasm() {
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        // Type section: (i32) -> i32
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        // Import section: memory, table, __stack_pointer, impl_calls
        ...encodeSec(2, [
            4,
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('__rune_main'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('__rune_main'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('__rune_main'), ...encodeStr('impl_calls'), 0x03, 0x7f, 0x01,
        ]),
        // Function section: 1 fn
        ...encodeSec(3, [1, 0]),
        // Export section
        ...encodeSec(7, [
            1,
            ...encodeStr('__rune_split_impl_inspector_open'), 0x00, 0,
        ]),
        // Code section: global.set 1 (global.get 1 + 1); return local.get 0 * 2
        ...encodeSec(10, (() => {
            const body = [
                0,
                0x23, 1, 0x41, 1, 0x6a, 0x24, 1,
                0x20, 0, 0x41, 2, 0x6c,
                0x0b,
            ];
            return [1, ...encodeU32(body.length), ...body];
        })()),
    ]);
}

function makeChartsChunkWasm() {
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(2, [
            1,
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('__rune_split_impl_charts_render'), 0x00, 0]),
        ...encodeSec(10, [1, 7, 0, 0x20, 0, 0x41, 7, 0x6a, 0x0b]),
    ]);
}

test('web-chunk-loader exports prefetch/chunks globals, compiles real wasm without running split impls, dedupes fetches, and serves first open from cache', async () => {
    assert.equal(SPLIT_LOAD_GLOBAL, '__runeSplitLoad');
    assert.equal(SPLIT_PREFETCH_GLOBAL, '__runeSplitPrefetch');
    assert.equal(SPLIT_CHUNKS_GLOBAL, '__runeSplitChunks');
    assert.equal(BUILD_ID_GLOBAL, '__runeBuildId');

    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const inspectorWasm = makeInspectorChunkWasm();
    const chartsWasm = makeChartsChunkWasm();

    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: {
            file: 'app_bg.wasm',
            hash: '0'.repeat(64),
            raw_bytes: mainWasm.length,
            brotli_bytes: null,
        },
        shared: null,
        chunks: [
            {
                name: 'inspector',
                file: 'inspector.aaaaaaaaaaaa.wasm',
                hash: 'a'.repeat(64),
                sha256: sha256Hex(inspectorWasm),
                raw_bytes: inspectorWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: ['open_inspector'],
            },
            {
                name: 'charts',
                file: 'charts.bbbbbbbbbbbb.wasm',
                hash: 'b'.repeat(64),
                sha256: sha256Hex(chartsWasm),
                raw_bytes: chartsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: ['render_chart'],
            },
        ],
    };

    const fetchCalls = [];
    const mockFetch = async (url) => {
        fetchCalls.push(url);
        const bytes = url.endsWith('app_bg.wasm')
            ? mainWasm
            : url.endsWith('inspector.aaaaaaaaaaaa.wasm')
                ? inspectorWasm
                : chartsWasm;
        return {
            ok: true,
            status: 200,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            async arrayBuffer() {
                return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
            },
        };
    };

    const target = {};
    const loader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: mockFetch,
    });

    assert.equal(typeof target[SPLIT_LOAD_GLOBAL], 'function');
    assert.equal(typeof target[SPLIT_PREFETCH_GLOBAL], 'function');
    assert.equal(typeof target[SPLIT_CHUNKS_GLOBAL], 'function');

    // Manifest chunk listing and canonical name resolution.
    assert.deepEqual(loader.chunks(), ['inspector', 'charts']);
    assert.deepEqual(target[SPLIT_CHUNKS_GLOBAL](), ['inspector', 'charts']);
    assert.equal(loader.resolveChunkName('inspector'), 'inspector');
    assert.equal(loader.resolveChunkName('open_inspector'), 'inspector');
    assert.equal(loader.resolveChunkName('render_chart'), 'charts');
    assert.equal(loader.resolveChunkName('unknown'), null);
    assert.equal(loader.resolveChunkName(''), null);

    // Manifest-guarded prefetch rejects unknown/empty chunk names with ZERO fetches.
    assert.equal(await target[SPLIT_PREFETCH_GLOBAL]('does_not_exist'), null);
    assert.equal(await target[SPLIT_PREFETCH_GLOBAL](''), null);
    assert.equal(fetchCalls.length, 0);

    // Bind main module.
    const mainModule = await WebAssembly.compile(mainWasm);
    const mainInstance = await WebAssembly.instantiate(mainModule);
    loader.bindMain(mainInstance.exports, { mainModule });
    assert.equal(target[BUILD_ID_GLOBAL], MAIN_BUILD_ID);

    // Concurrent prefetch + alias prefetch + foreground load deduplicate onto ONE fetch.
    const [p1, p2, foreground] = await Promise.all([
        target[SPLIT_PREFETCH_GLOBAL]('inspector'),
        target[SPLIT_PREFETCH_GLOBAL]('open_inspector'),
        target[SPLIT_LOAD_GLOBAL]('inspector'),
    ]);
    assert.equal(fetchCalls.length, 1);
    assert.strictEqual(p1, foreground);
    assert.strictEqual(p2, foreground);
    assert.equal(foreground.buildId, MAIN_BUILD_ID);

    // Prefetch compiled and instantiated the chunk WITHOUT executing `__rune_split_impl_*`.
    assert.equal(mainInstance.exports.get_impl_calls(), 0);

    // Subsequent prefetch and first explicit open are served strictly from cache.
    const cachedPrefetch = await target[SPLIT_PREFETCH_GLOBAL]('inspector');
    const cachedOpen = await target[SPLIT_LOAD_GLOBAL]('open_inspector');
    assert.strictEqual(cachedPrefetch, foreground);
    assert.strictEqual(cachedOpen, foreground);
    assert.equal(fetchCalls.length, 1);

    // Calling the split entrypoint executes the compiled chunk body once.
    assert.equal(cachedOpen.exports.__rune_split_impl_inspector_open(21), 42);
    assert.equal(mainInstance.exports.get_impl_calls(), 1);

    // Destroy cleans up all installed globals.
    loader.destroy();
    assert.equal(SPLIT_LOAD_GLOBAL in target, false);
    assert.equal(SPLIT_PREFETCH_GLOBAL in target, false);
    assert.equal(SPLIT_CHUNKS_GLOBAL in target, false);
    assert.equal(BUILD_ID_GLOBAL in target, false);
});

test('prefetch swallows transient network errors without poisoning cache so later load succeeds', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: mainWasm.length, brotli_bytes: null },
        shared: null,
        chunks: [
            {
                name: 'charts',
                file: 'charts.bbbbbbbbbbbb.wasm',
                hash: 'b'.repeat(64),
                sha256: sha256Hex(chartsWasm),
                raw_bytes: chartsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };

    let attempts = 0;
    const mockFetch = async () => {
        attempts += 1;
        if (attempts === 1) {
            return { ok: false, status: 503, headers: new Headers() };
        }
        return {
            ok: true,
            status: 200,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            async arrayBuffer() {
                return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
            },
        };
    };

    const target = {};
    const loader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: mockFetch,
    });
    const mainModule = await WebAssembly.compile(mainWasm);
    const mainInstance = await WebAssembly.instantiate(mainModule);
    loader.bindMain(mainInstance.exports, { mainModule });

    // First background prefetch fails with 503 and resolves to null (no unhandled rejection).
    assert.equal(await loader.prefetch('charts'), null);
    assert.equal(attempts, 1);

    // Foreground load retries cleanly and caches the compiled chunk.
    const loaded = await loader.load('charts');
    assert.equal(attempts, 2);
    assert.equal(loaded.exports.__rune_split_impl_charts_render(5), 12);

    // Unknown chunk still rejects on explicit load(), while prefetch() resolves to null.
    await assert.rejects(
        () => loader.load('missing'),
        (err) => err instanceof SplitLoadError && err.code === 'UNKNOWN_CHUNK',
    );
    assert.equal(await loader.prefetch('missing'), null);
    assert.equal(attempts, 2);

    loader.destroy();
});

test('load() classifies HTTP 404/410 on content-addressed chunks as STALE while keeping 503, compileMain, and getManifest as FETCH (#8009)', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: {
            file: 'app_bg.wasm',
            hash: '0'.repeat(64),
            raw_bytes: mainWasm.length,
            brotli_bytes: null,
        },
        shared: null,
        chunks: [
            {
                name: 'missing404',
                file: 'missing404.111111111111.wasm',
                hash: '1'.repeat(64),
                raw_bytes: 16,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
            {
                name: 'gone410',
                file: 'gone410.222222222222.wasm',
                hash: '2'.repeat(64),
                raw_bytes: 16,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
            {
                name: 'busy503',
                file: 'busy503.333333333333.wasm',
                hash: '3'.repeat(64),
                raw_bytes: 16,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };

    const target = {};
    const loader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (url) => {
            if (url.endsWith('missing404.111111111111.wasm')) return { ok: false, status: 404 };
            if (url.endsWith('gone410.222222222222.wasm')) return { ok: false, status: 410 };
            if (url.endsWith('busy503.333333333333.wasm')) return { ok: false, status: 503 };
            return { ok: false, status: 404 };
        },
    });
    const mainModule = await WebAssembly.compile(mainWasm);
    const mainInstance = await WebAssembly.instantiate(mainModule);
    loader.bindMain(mainInstance.exports, { mainModule });

    await assert.rejects(
        () => loader.load('missing404'),
        (err) => err instanceof SplitLoadError
            && err.code === 'STALE'
            && err.status === 404
            && err.expected === MAIN_BUILD_ID
            && err.found === 'http-404',
    );
    await assert.rejects(
        () => loader.load('gone410'),
        (err) => err instanceof SplitLoadError
            && err.code === 'STALE'
            && err.status === 410
            && err.expected === MAIN_BUILD_ID
            && err.found === 'http-410',
    );
    await assert.rejects(
        () => loader.load('busy503'),
        (err) => err instanceof SplitLoadError
            && err.code === 'FETCH'
            && err.status === 503,
    );
    loader.destroy();

    // compileMain and getManifest MUST keep HTTP 404 as FETCH (not STALE).
    const remoteLoader = createSplitLoader({
        global: {},
        manifestUrl: 'https://example.test/app/split-manifest.json',
        fetch: async () => ({ ok: false, status: 404 }),
    });
    await assert.rejects(
        () => remoteLoader.compileMain('https://example.test/app/app_bg.wasm'),
        (err) => err instanceof SplitLoadError && err.code === 'FETCH' && err.status === 404,
    );
    await assert.rejects(
        () => remoteLoader.getManifest(),
        (err) => err instanceof SplitLoadError && err.code === 'FETCH' && err.status === 404,
    );
    remoteLoader.destroy();
});

test('compileMain + external getManifest publish __runeBuildId and __runeSplitChunks before bindMain (frame 0)', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: {
            file: 'app_bg.wasm',
            hash: '0'.repeat(64),
            raw_bytes: mainWasm.length,
            brotli_bytes: null,
        },
        shared: null,
        chunks: [
            {
                name: 'charts',
                file: 'charts.aaaaaaaaaaaa.wasm',
                hash: 'a'.repeat(64),
                raw_bytes: 16,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };
    const target = {};
    const loader = createSplitLoader({
        global: target,
        manifestUrl: 'https://example.test/app/split-manifest.json',
        fetch: async (url) => {
            if (url.endsWith('split-manifest.json')) {
                return { ok: true, status: 200, json: async () => manifest };
            }
            if (url.endsWith('app_bg.wasm')) {
                return { ok: true, status: 200, arrayBuffer: async () => mainWasm.buffer.slice(mainWasm.byteOffset, mainWasm.byteOffset + mainWasm.byteLength) };
            }
            return { ok: false, status: 404 };
        },
    });
    assert.deepEqual(target[SPLIT_CHUNKS_GLOBAL](), []);
    assert.equal(BUILD_ID_GLOBAL in target, false);

    await Promise.all([
        loader.compileMain('https://example.test/app/app_bg.wasm'),
        loader.getManifest(),
    ]);
    assert.deepEqual(target[SPLIT_CHUNKS_GLOBAL](), ['charts']);
    assert.equal(target[BUILD_ID_GLOBAL], MAIN_BUILD_ID);
    loader.destroy();
});