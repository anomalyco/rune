import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';
import v8 from 'node:v8';
import vm from 'node:vm';

import {
    BUILD_ID_GLOBAL,
    MAIN_IMPORT_MODULE,
    SHARED_IMPORT_MODULE,
    SPLIT_CHUNKS_GLOBAL,
    SPLIT_LOAD_GLOBAL,
    SPLIT_PREFETCH_GLOBAL,
    SPLIT_SYNC_LOADS_GLOBAL,
    SplitLoadError,
    assertNoSyncLoads,
    createSplitLoader,
    formatSyncLoadReport,
    parseSlotMap,
    readSlotFunctionNameFromBytes,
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
// `m.impl_calls`. Compiling/instantiating the chunk during prefetch must NOT invoke it.
function makeInspectorChunkWasm() {
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        // Type section: (i32) -> i32
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        // Import section: memory, table, __stack_pointer, impl_calls
        ...encodeSec(2, [
            4,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('m'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('m'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('m'), ...encodeStr('impl_calls'), 0x03, 0x7f, 0x01,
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
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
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
    assert.equal(MAIN_IMPORT_MODULE, 'm');
    assert.equal(SHARED_IMPORT_MODULE, 'h');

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

test('load() fetches and compiles requested chunk and declared shared in parallel before bindMain, instantiating only after bindMain', async () => {
    const defer = () => {
        let resolve;
        let reject;
        const promise = new Promise((res, rej) => {
            resolve = res;
            reject = rej;
        });
        return { promise, resolve, reject };
    };
    const wasmResponse = (bytes) => ({
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        async arrayBuffer() {
            return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        },
    });
    const makeAdderMain = (buildId = MAIN_BUILD_ID) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(4, [1, 0x70, 0x00, 4]),
        ...encodeSec(5, [1, 0x00, 1]),
        ...encodeSec(6, [1, 0x7f, 0x01, 0x41, ...encodeU32(1024), 0x0b]),
        ...encodeSec(7, [
            4,
            ...encodeStr('memory'), 0x02, 0,
            ...encodeStr('__indirect_function_table'), 0x01, 0,
            ...encodeStr('__stack_pointer'), 0x03, 0,
            ...encodeStr('add_ten'), 0x00, 0,
        ]),
        ...encodeSec(10, [1, 7, 0, 0x20, 0, 0x41, 10, 0x6a, 0x0b]),
        ...(buildId ? encodeCustom('rune_build_id', buildId) : []),
    ]);
    const sharedWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(2, [
            2,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('m'), ...encodeStr('add_ten'), 0x00, 0,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('shared_double'), 0x00, 1]),
        ...encodeSec(10, [1, 9, 0, 0x20, 0, 0x10, 0, 0x41, 2, 0x6c, 0x0b]),
    ]);
    const settingsWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 1, 0x7f, 1, 0x7f]),
        ...encodeSec(2, [
            5,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('m'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('m'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('m'), ...encodeStr('add_ten'), 0x00, 0,
            ...encodeStr('h'), ...encodeStr('shared_double'), 0x00, 0,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('run'), 0x00, 2]),
        ...encodeSec(10, [1, 9, 0, 0x20, 0, 0x10, 1, 0x41, 1, 0x6a, 0x0b]),
    ]);
    const mainWasm = makeAdderMain(MAIN_BUILD_ID);
    const sharedHash = sha256Hex(sharedWasm);
    const settingsHash = sha256Hex(settingsWasm);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: mainWasm.length, brotli_bytes: null },
        shared: {
            name: 'shared',
            file: 'shared.111111111111.wasm',
            hash: '1'.repeat(64),
            sha256: sharedHash,
            raw_bytes: sharedWasm.length,
            brotli_bytes: null,
            imports: ['main'],
            split_points: [],
        },
        chunks: [
            {
                name: 'settings',
                file: 'settings.222222222222.wasm',
                hash: '2'.repeat(64),
                sha256: settingsHash,
                raw_bytes: settingsWasm.length,
                brotli_bytes: null,
                imports: ['main', 'shared'],
                split_points: ['open_settings'],
            },
        ],
    };

    const settingsStarted = defer();
    const sharedStarted = defer();
    const settingsGate = defer();
    const sharedGate = defer();
    const settingsCompiled = defer();
    const sharedCompiled = defer();
    const counts = { settings: 0, shared: 0 };

    const origCompile = WebAssembly.compile;
    let compileCount = 0;
    WebAssembly.compile = async function (bytes) {
        compileCount += 1;
        const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
        const digest = sha256Hex(view);
        const mod = await origCompile.call(this, bytes);
        if (digest === settingsHash) settingsCompiled.resolve(mod);
        if (digest === sharedHash) sharedCompiled.resolve(mod);
        return mod;
    };

    const loader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: (url) => {
            if (url.endsWith('settings.222222222222.wasm')) {
                counts.settings += 1;
                settingsStarted.resolve();
                return settingsGate.promise;
            }
            if (url.endsWith('shared.111111111111.wasm')) {
                counts.shared += 1;
                sharedStarted.resolve();
                return sharedGate.promise;
            }
            return Promise.resolve({ ok: false, status: 404 });
        },
    });

    try {
        let settled = false;
        const loadPromise = loader.load('settings').then((res) => {
            settled = true;
            return res;
        });

        await Promise.all([settingsStarted.promise, sharedStarted.promise]);
        assert.deepEqual(counts, { settings: 1, shared: 1 });

        // Resolve settings before shared to verify settings compiles without blocking on shared.
        settingsGate.resolve(wasmResponse(settingsWasm));
        await settingsCompiled.promise;
        assert.equal(settled, false);

        sharedGate.resolve(wasmResponse(sharedWasm));
        await sharedCompiled.promise;
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(settled, false, 'load() must not instantiate before bindMain()');

        const mainModule = await origCompile.call(WebAssembly, mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        loader.bindMain(mainInst.exports, { mainModule });

        const loaded = await loadPromise;
        assert.equal(loaded.buildId, MAIN_BUILD_ID);
        assert.equal(loaded.exports.run(5), 31);
        assert.deepEqual(counts, { settings: 1, shared: 1 });
        assert.equal(compileCount, 2);
    } finally {
        WebAssembly.compile = origCompile;
        loader.destroy();
    }
});

test('createSplitLoader supports options.prefetchChunks before bindMain, fails closed early on known stale/missing shared, and resets compiling/compiled caches cleanly', async () => {
    const defer = () => {
        let resolve;
        let reject;
        const promise = new Promise((res, rej) => {
            resolve = res;
            reject = rej;
        });
        return { promise, resolve, reject };
    };
    const wasmResponse = (bytes) => ({
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        async arrayBuffer() {
            return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        },
    });
    const chartsWasm = makeChartsChunkWasm();
    const chartsHash = sha256Hex(chartsWasm);
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: mainWasm.length, brotli_bytes: null },
        shared: null,
        chunks: [
            {
                name: 'charts',
                file: 'charts.bbbbbbbbbbbb.wasm',
                hash: 'b'.repeat(64),
                sha256: chartsHash,
                raw_bytes: chartsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: ['render_chart'],
            },
            {
                name: 'needs_shared',
                file: 'needs_shared.cccccccccccc.wasm',
                hash: 'c'.repeat(64),
                raw_bytes: chartsWasm.length,
                brotli_bytes: null,
                imports: ['main', 'shared'],
                split_points: [],
            },
        ],
    };

    // 1. options.prefetchChunks triggers manifest + chunk fetch once before bindMain and deduplicates duplicates/unknowns.
    const manifestGate = defer();
    const chartsStarted = defer();
    const counts = { manifest: 0, charts: 0 };
    const preLoader = createSplitLoader({
        global: {},
        manifestUrl: 'https://example.test/app/split-manifest.json',
        baseUrl: 'https://example.test/app',
        prefetchChunks: ['charts', 'charts', '', null, 'unknown_chunk'],
        fetch: async (url) => {
            if (url.endsWith('split-manifest.json')) {
                counts.manifest += 1;
                return manifestGate.promise;
            }
            if (url.endsWith('charts.bbbbbbbbbbbb.wasm')) {
                counts.charts += 1;
                chartsStarted.resolve();
                return wasmResponse(chartsWasm);
            }
            return { ok: false, status: 404 };
        },
    });
    try {
        manifestGate.resolve({ ok: true, status: 200, json: async () => manifest });
        await chartsStarted.promise;
        assert.deepEqual(counts, { manifest: 1, charts: 1 });

        const mainModule = await WebAssembly.compile(mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        preLoader.bindMain(mainInst.exports, { mainModule });

        const loaded = await preLoader.load('render_chart');
        assert.equal(loaded.exports.__rune_split_impl_charts_render(5), 12);
        assert.deepEqual(counts, { manifest: 1, charts: 1 });
    } finally {
        preLoader.destroy();
    }

    // 2. destroy() before bindMain with pending prefetchChunks clears pending deadlines cleanly.
    const abortedLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        prefetchChunks: ['charts'],
        fetch: async () => wasmResponse(chartsWasm),
    });
    abortedLoader.destroy();

    // 3. Fail closed early with STALE when main build_id is already known (before bindMain), with zero chunk fetches.
    let staleFetches = 0;
    const staleLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        mainBuildId: 'fedcba9876543210',
        fetch: async () => {
            staleFetches += 1;
            return wasmResponse(chartsWasm);
        },
    });
    try {
        await assert.rejects(
            () => staleLoader.load('charts'),
            (err) => err instanceof SplitLoadError
                && err.code === 'STALE'
                && err.expected === MAIN_BUILD_ID
                && err.found === 'fedcba9876543210',
        );
        assert.equal(staleFetches, 0);
    } finally {
        staleLoader.destroy();
    }

    // 4. Fail closed early with COMPILE when entry.imports includes 'shared' and manifest.shared is null (zero fetches).
    let missingSharedFetches = 0;
    const missingSharedLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async () => {
            missingSharedFetches += 1;
            return wasmResponse(chartsWasm);
        },
    });
    try {
        await assert.rejects(
            () => missingSharedLoader.load('needs_shared'),
            (err) => err instanceof SplitLoadError && err.code === 'COMPILE',
        );
        assert.equal(missingSharedFetches, 0);
    } finally {
        missingSharedLoader.destroy();
    }

    // 5. Concurrent reset() during an in-flight compile does not let the old failing/stale fetch clobber the new attempt.
    const firstStarted = defer();
    const secondStarted = defer();
    const firstGate = defer();
    const secondGate = defer();
    let attempt = 0;
    const raceLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: () => {
            attempt += 1;
            if (attempt === 1) {
                firstStarted.resolve();
                return firstGate.promise;
            }
            secondStarted.resolve();
            return secondGate.promise;
        },
    });
    try {
        const firstLoad = raceLoader.load('charts');
        firstLoad.catch(() => {});
        await firstStarted.promise;

        raceLoader.reset();

        const secondLoad = raceLoader.load('charts');
        await secondStarted.promise;
        assert.equal(attempt, 2);

        // Fail the superseded first fetch; it must not poison or delete the active second compile.
        firstGate.resolve({ ok: false, status: 503 });
        await assert.rejects(() => firstLoad, (err) => err instanceof SplitLoadError && err.code === 'FETCH' && err.status === 503);

        // A concurrent caller after first failed still joins the second compile (no third fetch).
        const thirdLoad = raceLoader.load('charts');
        secondGate.resolve(wasmResponse(chartsWasm));

        const mainModule = await WebAssembly.compile(mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        raceLoader.bindMain(mainInst.exports, { mainModule });

        const [res2, res3] = await Promise.all([secondLoad, thirdLoad]);
        assert.strictEqual(res2, res3);
        assert.equal(res2.exports.__rune_split_impl_charts_render(3), 10);
        assert.equal(attempt, 2);

        // reset() clears compiled and loaded caches so a subsequent load fetches fresh bytes.
        raceLoader.reset();
        const res4 = await raceLoader.load('charts');
        assert.equal(res4.exports.__rune_split_impl_charts_render(4), 11);
        assert.equal(attempt, 3);
    } finally {
        raceLoader.destroy();
    }
});

test('reset() while load() is suspended in getManifest or before WebAssembly.compile rejects as STALE without polluting the new compiled cache', async () => {
    const defer = () => {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    };
    const wasmResponse = (bytes) => ({
        ok: true,
        status: 200,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        async arrayBuffer() {
            return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
        },
    });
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

    // 1. reset() while suspended in getManifest(): stale load rejects STALE with 0 chunk fetches;
    //    subsequent load fetches fresh bytes (proving compiled cache was not populated).
    const manifestStarted = defer();
    const manifestGate = defer();
    let chartFetches = 0;
    const loader = createSplitLoader({
        global: {},
        manifestUrl: 'https://example.test/app/split-manifest.json',
        baseUrl: 'https://example.test/app',
        fetch: (url) => {
            if (url.endsWith('split-manifest.json')) {
                manifestStarted.resolve();
                return manifestGate.promise;
            }
            if (url.endsWith('charts.bbbbbbbbbbbb.wasm')) {
                chartFetches += 1;
                return Promise.resolve(wasmResponse(chartsWasm));
            }
            return Promise.resolve({ ok: false, status: 404 });
        },
    });
    try {
        const staleLoad = loader.load('charts');
        staleLoad.catch(() => {});
        await manifestStarted.promise;

        loader.reset();
        manifestGate.resolve({ ok: true, status: 200, json: async () => manifest });

        await assert.rejects(
            () => staleLoad,
            (err) => err instanceof SplitLoadError && err.code === 'STALE',
        );
        assert.equal(chartFetches, 0, 'stale load after reset in getManifest must not fetch or compile chunk');

        const mainModule = await WebAssembly.compile(mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        loader.bindMain(mainInst.exports, { mainModule });

        const fresh = await loader.load('charts');
        assert.equal(fresh.exports.__rune_split_impl_charts_render(2), 9);
        assert.equal(chartFetches, 1);
    } finally {
        loader.destroy();
    }

    // 2. reset() while suspended in verifyChunk (after fetch, before WebAssembly.compile):
    //    does not call WebAssembly.compile or populate compiled cache.
    const verifyStarted = defer();
    const verifyGate = defer();
    let verifyCalls = 0;
    let chunkFetches2 = 0;
    const origCompile = WebAssembly.compile;
    let compileCalls = 0;
    WebAssembly.compile = async function (bytes) {
        compileCalls += 1;
        return origCompile.call(this, bytes);
    };
    const loader2 = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        verifyChunk: async () => {
            verifyCalls += 1;
            if (verifyCalls === 1) {
                verifyStarted.resolve();
                await verifyGate.promise;
            }
        },
        fetch: async () => {
            chunkFetches2 += 1;
            return wasmResponse(chartsWasm);
        },
    });
    try {
        const staleLoad = loader2.load('charts');
        staleLoad.catch(() => {});
        await verifyStarted.promise;

        loader2.reset();
        verifyGate.resolve();

        await assert.rejects(
            () => staleLoad,
            (err) => err instanceof SplitLoadError && err.code === 'STALE',
        );
        assert.equal(compileCalls, 0, 'reset before compile must skip WebAssembly.compile');

        const mainModule = await origCompile.call(WebAssembly, mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        loader2.bindMain(mainInst.exports, { mainModule });

        const fresh = await loader2.load('charts');
        assert.equal(fresh.exports.__rune_split_impl_charts_render(3), 10);
        assert.equal(chunkFetches2, 2);
        assert.equal(compileCalls, 1);
    } finally {
        WebAssembly.compile = origCompile;
        loader2.destroy();
    }
});

test('destroy() aborts in-flight fetches and rejects stalled header/body loads promptly', async () => {
    const defer = () => {
        let resolve;
        const promise = new Promise((res) => { resolve = res; });
        return { promise, resolve };
    };
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: 8, brotli_bytes: null },
        shared: null,
        chunks: [
            {
                name: 'charts',
                file: 'charts.bbbbbbbbbbbb.wasm',
                hash: 'b'.repeat(64),
                raw_bytes: chartsWasm.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };

    // 1. Permanently stalled fetch (ignoring AbortSignal) with timeoutMs: 0.
    const started = defer();
    let capturedSignal = null;
    const loader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        timeoutMs: 0,
        fetch: (_url, init) => {
            capturedSignal = init?.signal;
            started.resolve();
            return new Promise(() => {});
        },
    });
    const loadPromise = loader.load('charts');
    await started.promise;
    assert.ok(capturedSignal);
    assert.equal(capturedSignal.aborted, false);

    loader.destroy();
    assert.equal(capturedSignal.aborted, true);
    await assert.rejects(
        () => loadPromise,
        (err) => err instanceof SplitLoadError && err.code === 'FETCH',
    );

    // 2. Permanently stalled response.arrayBuffer() with default timeout.
    const bodyStarted = defer();
    let bodySignal = null;
    const bodyLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (_url, init) => {
            bodySignal = init?.signal;
            return {
                ok: true,
                status: 200,
                headers: new Headers({ 'content-type': 'application/wasm' }),
                arrayBuffer() {
                    bodyStarted.resolve();
                    return new Promise(() => {});
                },
            };
        },
    });
    const bodyPromise = bodyLoader.load('charts');
    await bodyStarted.promise;
    assert.equal(bodySignal.aborted, false);

    bodyLoader.destroy();
    assert.equal(bodySignal.aborted, true);
    await assert.rejects(
        () => bodyPromise,
        (err) => err instanceof SplitLoadError && err.code === 'FETCH',
    );
});

let cachedGc = null;
async function collectGarbage() {
    if (!cachedGc) {
        v8.setFlagsFromString('--expose_gc');
        cachedGc = vm.runInNewContext('gc');
    }
    // ECMA-262 KeepDuringJob retains WeakRef targets until the current job ends.
    for (let i = 0; i < 4; i++) {
        await new Promise((resolve) => setTimeout(resolve, 0));
        cachedGc();
    }
}

test('compileMain and load stream application/wasm responses without cloning, and fall back cleanly', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const chartsHash = sha256Hex(chartsWasm);
    const makeStreamResponse = (bytes, contentType) => {
        const headers = contentType ? { 'content-type': contentType } : {};
        const res = new Response(bytes, { status: 200, headers });
        res.clone = () => {
            throw new Error('response.clone() must not be called on streaming Wasm compilation');
        };
        return res;
    };

    const origStream = WebAssembly.compileStreaming;
    const origCompile = WebAssembly.compile;
    let streamCalls = 0;
    let compileCalls = 0;
    WebAssembly.compileStreaming = async function (res) {
        streamCalls += 1;
        return origStream.call(this, res);
    };
    WebAssembly.compile = async function (bytes) {
        compileCalls += 1;
        return origCompile.call(this, bytes);
    };

    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [
            { name: 'streamable', file: 'streamable.wasm', imports: ['main'], split_points: [] },
            { name: 'param_mime', file: 'param_mime.wasm', imports: ['main'], split_points: [] },
            { name: 'octet_mime', file: 'octet_mime.wasm', imports: ['main'], split_points: [] },
            { name: 'plain_mock', file: 'plain_mock.wasm', imports: ['main'], split_points: [] },
            { name: 'with_sha', file: 'with_sha.wasm', sha256: chartsHash, imports: ['main'], split_points: [] },
            { name: 'with_size', file: 'with_size.wasm', raw_bytes: chartsWasm.length, imports: ['main'], split_points: [] },
            { name: 'corrupt', file: 'corrupt.wasm', imports: ['main'], split_points: [] },
        ],
    };

    const target = {};
    const loader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (url) => {
            if (url.endsWith('/app_bg.wasm')) return makeStreamResponse(mainWasm, 'application/wasm');
            if (url.endsWith('/streamable.wasm')) return makeStreamResponse(chartsWasm, 'application/wasm');
            if (url.endsWith('/param_mime.wasm')) return makeStreamResponse(chartsWasm, 'APPLICATION/WASM; charset=utf-8');
            if (url.endsWith('/octet_mime.wasm')) return makeStreamResponse(chartsWasm, 'application/octet-stream');
            if (url.endsWith('/plain_mock.wasm')) {
                return {
                    ok: true,
                    status: 200,
                    headers: new Headers({ 'content-type': 'application/wasm' }),
                    async arrayBuffer() {
                        return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
                    },
                };
            }
            if (url.endsWith('/with_sha.wasm') || url.endsWith('/with_size.wasm')) {
                return makeStreamResponse(chartsWasm, 'application/wasm');
            }
            if (url.endsWith('/corrupt.wasm')) return makeStreamResponse(new Uint8Array([1, 2, 3, 4]), 'application/wasm');
            return { ok: false, status: 404 };
        },
    });

    try {
        // 1. compileMain streams application/wasm without cloning and extracts rune_build_id.
        const mainModule = await loader.compileMain('https://example.test/app/app_bg.wasm');
        assert.equal(streamCalls, 1);
        assert.equal(compileCalls, 0);
        assert.equal(target[BUILD_ID_GLOBAL], MAIN_BUILD_ID);
        const mainInst = await WebAssembly.instantiate(mainModule);
        loader.bindMain(mainInst.exports, { mainModule });

        // 2. Unverified chunks with application/wasm (including case/params) stream without buffered compile.
        const s1 = await loader.load('streamable');
        assert.equal(s1.exports.__rune_split_impl_charts_render(1), 8);
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 2, compileCalls: 0 });

        const s2 = await loader.load('param_mime');
        assert.equal(s2.exports.__rune_split_impl_charts_render(2), 9);
        assert.equal(streamCalls, 3, 'param/uppercase MIME essence must be routed to compileStreaming');
        const afterParamCompileCalls = compileCalls;
        assert.ok(afterParamCompileCalls === 0 || afterParamCompileCalls === 1);

        // 3. Non-wasm MIME skips compileStreaming and compiles via arrayBuffer().
        await loader.load('octet_mime');
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 3, compileCalls: afterParamCompileCalls + 1 });

        // 4. Plain non-Response mock with application/wasm falls back when compileStreaming rejects with TypeError (bodyUsed falsy).
        await loader.load('plain_mock');
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 4, compileCalls: afterParamCompileCalls + 2 });

        // 5. Chunks requiring sha256 or raw_bytes verification skip compileStreaming.
        await loader.load('with_sha');
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 4, compileCalls: afterParamCompileCalls + 3 });
        await loader.load('with_size');
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 4, compileCalls: afterParamCompileCalls + 4 });

        // 6. Corrupt Wasm in compileStreaming fails as COMPILE without retrying buffered compile.
        await assert.rejects(
            () => loader.load('corrupt'),
            (err) => err instanceof SplitLoadError && err.code === 'COMPILE',
        );
        assert.deepEqual({ streamCalls, compileCalls }, { streamCalls: 5, compileCalls: afterParamCompileCalls + 4 });

        // 7. Mid-stream TypeError with bodyUsed === true fails as FETCH without retrying arrayBuffer().
        let bodyUsedArrayBufCalls = 0;
        WebAssembly.compileStreaming = async (res) => {
            streamCalls += 1;
            res.bodyUsed = true;
            throw new TypeError('terminated');
        };
        const dropLoader = createSplitLoader({
            global: {},
            manifest: {
                build_id: MAIN_BUILD_ID,
                main: { file: 'app_bg.wasm' },
                shared: null,
                chunks: [{ name: 'drop', file: 'drop.wasm', imports: ['main'], split_points: [] }],
            },
            baseUrl: 'https://example.test/app',
            fetch: async () => ({
                ok: true,
                status: 200,
                bodyUsed: false,
                headers: new Headers({ 'content-type': 'application/wasm' }),
                arrayBuffer() {
                    bodyUsedArrayBufCalls += 1;
                    return Promise.resolve(chartsWasm.buffer.slice(0));
                },
            }),
        });
        dropLoader.bindMain(mainInst.exports, { mainModule });
        await assert.rejects(
            () => dropLoader.load('drop'),
            (err) => err instanceof SplitLoadError && err.code === 'FETCH',
        );
        assert.equal(bodyUsedArrayBufCalls, 0);
        dropLoader.destroy();
        WebAssembly.compileStreaming = async function (res) {
            streamCalls += 1;
            return origStream.call(this, res);
        };

        // 8. verifyChunk hook disables streaming even when sha256/raw_bytes are absent.
        let verifyHookCalls = 0;
        const hookLoader = createSplitLoader({
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            verifyChunk: (_entry, bytes) => {
                verifyHookCalls += 1;
                assert.equal(bytes.byteLength, chartsWasm.length);
            },
            fetch: async () => makeStreamResponse(chartsWasm, 'application/wasm'),
        });
        hookLoader.bindMain(mainInst.exports, { mainModule });
        const beforeHook = { streamCalls, compileCalls };
        await hookLoader.load('streamable');
        assert.equal(verifyHookCalls, 1);
        assert.equal(streamCalls, beforeHook.streamCalls);
        assert.equal(compileCalls, beforeHook.compileCalls + 1);
        hookLoader.destroy();

        // 9. compileMain falls back to buffered compile when WebAssembly.Module.customSections is unavailable.
        const origCustomSections = WebAssembly.Module.customSections;
        Object.defineProperty(WebAssembly.Module, 'customSections', {
            value: undefined,
            configurable: true,
            writable: true,
        });
        const fallbackTarget = {};
        const fallbackLoader = createSplitLoader({
            global: fallbackTarget,
            manifest,
            baseUrl: 'https://example.test/app',
            fetch: async () => makeStreamResponse(mainWasm, 'application/wasm'),
        });
        try {
            const beforeFallback = { streamCalls, compileCalls };
            await fallbackLoader.compileMain('https://example.test/app/app_bg.wasm');
            assert.equal(streamCalls, beforeFallback.streamCalls);
            assert.equal(compileCalls, beforeFallback.compileCalls + 1);
            assert.equal(fallbackTarget[BUILD_ID_GLOBAL], MAIN_BUILD_ID);
        } finally {
            Object.defineProperty(WebAssembly.Module, 'customSections', {
                value: origCustomSections,
                configurable: true,
                writable: true,
            });
            fallbackLoader.destroy();
        }
    } finally {
        WebAssembly.compileStreaming = origStream;
        WebAssembly.compile = origCompile;
        loader.destroy();
    }
});

test('mainBytesRef is released once build_id is extracted and destroy() clears mainModuleRef', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };

    let mainFetches = 0;
    let weakMainBuf = null;
    const loader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (url) => {
            if (url.endsWith('/app_bg.wasm')) {
                mainFetches += 1;
                return {
                    ok: true,
                    status: 200,
                    async arrayBuffer() {
                        const buf = mainWasm.buffer.slice(mainWasm.byteOffset, mainWasm.byteOffset + mainWasm.byteLength);
                        weakMainBuf = new WeakRef(buf);
                        return buf;
                    },
                };
            }
            return {
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
                },
            };
        },
    });

    const compileAndBindInFrame = async () => {
        const mod = await loader.compileMain('https://example.test/app/app_bg.wasm');
        // Bind a minimal exports object so V8 does not pin mod through a live WasmInstanceObject.
        loader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        return new WeakRef(mod);
    };
    const origInstantiate = WebAssembly.instantiate;
    try {
        const weakMainMod = await compileAndBindInFrame();

        await collectGarbage();
        assert.equal(weakMainBuf.deref() === undefined, true, 'compileMain must release mainBytesRef once build_id is extracted');

        // reset() + load() still validates the cached build_id without re-fetching app_bg.wasm.
        loader.reset();
        WebAssembly.instantiate = async () => ({ exports: { ok: () => 1 } });
        const loaded = await loader.load('charts');
        assert.equal(loaded.exports.ok(), 1);
        assert.equal(mainFetches, 1);

        // destroy() releases mainModuleRef even while the loader handle stays alive.
        loader.destroy();
        await collectGarbage();
        assert.equal(weakMainMod.deref() === undefined, true, 'destroy() must release mainModuleRef');
    } finally {
        WebAssembly.instantiate = origInstantiate;
        loader.destroy();
    }

    // bindMain({ mainBytes }) and options.mainBytes both release the buffer once build_id is read.
    const bindLoader = createSplitLoader({ global: {}, manifest, fetch: async () => ({ ok: false, status: 404 }) });
    const weakBindBuf = (() => {
        const buf = mainWasm.buffer.slice(mainWasm.byteOffset, mainWasm.byteOffset + mainWasm.byteLength);
        bindLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) }, { mainBytes: new Uint8Array(buf) });
        return new WeakRef(buf);
    })();
    await collectGarbage();
    assert.equal(weakBindBuf.deref() === undefined, true, 'bindMain({ mainBytes }) must release buffer immediately');
    bindLoader.destroy();

    const makeOptLoader = () => {
        const buf = mainWasm.buffer.slice(mainWasm.byteOffset, mainWasm.byteOffset + mainWasm.byteLength);
        const optLoader = createSplitLoader({
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            mainBytes: new Uint8Array(buf),
            fetch: async () => ({
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
                },
            }),
        });
        return { optLoader, weakOptBuf: new WeakRef(buf) };
    };
    const { optLoader, weakOptBuf } = makeOptLoader();
    try {
        optLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await optLoader.load('charts');
        await collectGarbage();
        assert.equal(weakOptBuf.deref() === undefined, true, 'options.mainBytes must be released after resolveMainBuildId');
    } finally {
        optLoader.destroy();
    }
});

test('compiled cache entry is retained across failed instantiate and evicted once loaded.set succeeds', async () => {
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', raw_bytes: chartsWasm.length, imports: ['main'], split_points: [] }],
    };

    const origCompile = WebAssembly.compile;
    const origInstantiate = WebAssembly.instantiate;
    const origCustomSections = WebAssembly.Module.customSections;
    const origImports = WebAssembly.Module.imports;
    let fetches = 0;
    let compiles = 0;
    let instantiates = 0;
    let weakChunkMod = null;

    WebAssembly.compile = async (bytes) => {
        compiles += 1;
        // Return a plain sentinel module object so instantiate() can decouple V8's instance->module edge.
        const sentinel = { tag: 'chunk-mod', len: bytes.byteLength };
        weakChunkMod = new WeakRef(sentinel);
        return sentinel;
    };
    WebAssembly.Module.customSections = () => [];
    WebAssembly.Module.imports = () => [];
    WebAssembly.instantiate = async (mod) => {
        instantiates += 1;
        assert.equal(mod.tag, 'chunk-mod');
        if (instantiates === 1) {
            throw new Error('transient link failure');
        }
        return { exports: { answer: () => 99 } };
    };

    const loader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        mainBuildId: MAIN_BUILD_ID,
        fetch: async () => {
            fetches += 1;
            return {
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
                },
            };
        },
    });
    loader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });

    try {
        await assert.rejects(
            () => loader.load('charts'),
            (err) => err instanceof SplitLoadError && err.code === 'COMPILE',
        );
        await collectGarbage();
        assert.notEqual(weakChunkMod.deref(), undefined, 'failed instantiate must retain compiled module for retry');

        const first = await loader.load('charts');
        assert.equal(first.exports.answer(), 99);
        assert.equal(fetches, 1, 'retry must reuse compiled module without refetching');
        assert.equal(compiles, 1, 'retry must reuse compiled module without recompiling');

        await collectGarbage();
        assert.equal(weakChunkMod.deref(), undefined, 'compiled module must be evicted once loaded.set succeeds');

        const second = await loader.load('charts');
        assert.strictEqual(second, first);
        assert.equal(fetches, 1);
    } finally {
        WebAssembly.compile = origCompile;
        WebAssembly.instantiate = origInstantiate;
        WebAssembly.Module.customSections = origCustomSections;
        WebAssembly.Module.imports = origImports;
        loader.destroy();
    }
});

test('load gates Module.imports behind !declaredShared and runs verifyMainBuildId once unless invalidated mid-flight', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const staleMainWasm = makeMainWasm('fedcba9876543210');
    const sharedWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [1, ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('val'), 0x00, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, 7, 0x0b]),
    ]);
    const usesSharedWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [
            2,
            ...encodeStr('m'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('h'), ...encodeStr('val'), 0x00, 0,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(7, [1, ...encodeStr('run'), 0x00, 1]),
        ...encodeSec(10, [1, 7, 0, 0x10, 0, 0x41, 1, 0x6a, 0x0b]),
    ]);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: { name: 'shared', file: 'shared.wasm', imports: ['main'], split_points: [] },
        chunks: [
            { name: 'declared', file: 'declared.wasm', imports: ['main', 'shared'], split_points: [] },
            { name: 'undeclared', file: 'undeclared.wasm', imports: ['main'], split_points: [] },
        ],
    };

    const origImports = WebAssembly.Module.imports;
    let importsInspectCalls = 0;
    WebAssembly.Module.imports = function (mod) {
        importsInspectCalls += 1;
        return origImports.call(this, mod);
    };

    let buildIdValue;
    let buildIdWrites = 0;
    const target = {};
    Object.defineProperty(target, BUILD_ID_GLOBAL, {
        configurable: true,
        enumerable: true,
        get() { return buildIdValue; },
        set(v) { buildIdWrites += 1; buildIdValue = v; },
    });

    const loader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (url) => {
            const bytes = url.endsWith('/shared.wasm') ? sharedWasm : usesSharedWasm;
            return {
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
                },
            };
        },
    });

    try {
        const mainModule = await WebAssembly.compile(mainWasm);
        const mainInst = await WebAssembly.instantiate(mainModule);
        loader.bindMain(mainInst.exports, { mainModule });
        await loader.load('shared');
        assert.equal(importsInspectCalls, 0, 'shared chunk itself must not call Module.imports');

        buildIdWrites = 0;
        const declRes = await loader.load('declared');
        assert.equal(declRes.exports.run(), 8);
        assert.equal(importsInspectCalls, 0, 'declaredShared chunk must skip Module.imports');
        assert.equal(buildIdWrites, 1, 'verifyMainBuildId must run once per load when main stays verified');

        const undeclRes = await loader.load('undeclared');
        assert.equal(undeclRes.exports.run(), 8);
        assert.equal(importsInspectCalls, 1, 'undeclared chunk must still inspect Module.imports');

        // If bindMain swaps in a stale mainModule mid-flight after initial verification, fail closed with STALE.
        let releaseFetch;
        const swapLoader = createSplitLoader({
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            mainBuildId: MAIN_BUILD_ID,
            fetch: () => new Promise((resolve) => {
                releaseFetch = () => resolve({
                    ok: true,
                    status: 200,
                    async arrayBuffer() {
                        return sharedWasm.buffer.slice(sharedWasm.byteOffset, sharedWasm.byteOffset + sharedWasm.byteLength);
                    },
                });
            }),
        });
        const pending = swapLoader.load('shared');
        while (!releaseFetch) await new Promise((r) => setTimeout(r, 0));
        const staleMod = await WebAssembly.compile(staleMainWasm);
        swapLoader.bindMain(mainInst.exports, { mainModule: staleMod });
        releaseFetch();
        await assert.rejects(
            () => pending,
            (err) => err instanceof SplitLoadError && err.code === 'STALE' && err.found === 'fedcba9876543210',
        );
        swapLoader.destroy();
    } finally {
        WebAssembly.Module.imports = origImports;
        loader.destroy();
    }
});

test('findChunkEntry Map index preserves name precedence over split_points, first-match order, shared, and reset invalidation', () => {
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: { name: 'shared', file: 'real_shared.wasm', split_points: [] },
        chunks: [
            { name: 'first', file: 'first.wasm', split_points: ['collide', 'dup_sp'] },
            { name: 'collide', file: 'collide.wasm', split_points: ['dup_sp'] },
            { name: 'shared', file: 'shadow_shared.wasm', split_points: [] },
        ],
    };
    const loader = createSplitLoader({ global: {}, manifest, fetch: async () => ({ ok: false, status: 404 }) });
    try {
        // Exact chunk name wins over an earlier chunk's split_point with the same string.
        assert.equal(loader.resolveChunkName('collide'), 'collide');
        // Duplicate split_points preserve first-match order.
        assert.equal(loader.resolveChunkName('dup_sp'), 'first');
        // 'shared' always resolves to manifest.shared, not a chunk named 'shared'.
        assert.equal(loader.resolveChunkName('shared'), 'shared');
        assert.equal(loader.resolveChunkName('missing'), null);

        // When manifest.shared is null, a chunk named 'shared' must NOT shadow it.
        const noShared = { build_id: MAIN_BUILD_ID, main: { file: 'app_bg.wasm' }, shared: null, chunks: manifest.chunks };
        const noSharedLoader = createSplitLoader({ global: {}, manifest: noShared, fetch: async () => ({ ok: false, status: 404 }) });
        assert.equal(noSharedLoader.resolveChunkName('shared'), null);
        noSharedLoader.destroy();

        // Mutating manifest.chunks and calling reset() invalidates the cached Map index.
        manifest.chunks.push({ name: 'added', file: 'added.wasm', split_points: ['open_added'] });
        loader.reset();
        assert.equal(loader.resolveChunkName('added'), 'added');
        assert.equal(loader.resolveChunkName('open_added'), 'added');
    } finally {
        loader.destroy();
    }
});

test('supplying both mainModule and mainBytes releases mainBytes before destroy()', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };

    const makeLoader = async () => {
        const buf = new ArrayBuffer(mainWasm.byteLength + 1024 * 1024);
        new Uint8Array(buf).set(mainWasm);
        const mainModule = await WebAssembly.compile(mainWasm);
        const loader = createSplitLoader({
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            mainModule,
            mainBytes: new Uint8Array(buf),
            fetch: async () => ({
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
                },
            }),
        });
        return { loader, weakBytes: new WeakRef(buf) };
    };

    const { loader, weakBytes } = await makeLoader();
    try {
        loader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        const loaded = await loader.load('charts');
        assert.equal(loaded.exports.__rune_split_impl_charts_render(4), 11);

        // Must be collected while loader is still alive (before destroy()).
        await collectGarbage();
        assert.equal(weakBytes.deref() === undefined, true, 'mainBytes must be released when mainModule is also provided');
    } finally {
        loader.destroy();
    }
});

test('options.verifyChunk preserves receiver access without retaining mainBytes, and keeps identity without buffers', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };
    const chartFetch = async () => ({
        ok: true,
        status: 200,
        async arrayBuffer() {
            return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
        },
    });

    // 1. With mainBytes present: `this.manifest` works (and prototype getter works), while mainBytes is GC'd.
    let sawManifestMatch = false;
    let sawProtoGetter = false;
    let sawMainBytes = true;
    const makeBuffered = () => {
        const buf = new ArrayBuffer(mainWasm.byteLength + 1024 * 1024);
        new Uint8Array(buf).set(mainWasm);
        const proto = { get label() { return 'proto-ok'; } };
        const opts = Object.assign(Object.create(proto), {
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            mainBytes: new Uint8Array(buf),
            fetch: chartFetch,
            verifyChunk() {
                sawManifestMatch = this.manifest === manifest;
                sawProtoGetter = this.label === 'proto-ok';
                sawMainBytes = 'mainBytes' in this;
                return sawManifestMatch;
            },
        });
        return { loader: createSplitLoader(opts), weakBytes: new WeakRef(buf) };
    };
    const { loader, weakBytes } = makeBuffered();
    try {
        loader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await loader.load('charts');
        assert.equal(sawManifestMatch, true, 'verifyChunk must observe this.manifest === manifest');
        assert.equal(sawProtoGetter, true, 'verifyChunk receiver must preserve prototype');
        assert.equal(sawMainBytes, false, 'verifyChunk receiver must not retain mainBytes');

        await collectGarbage();
        assert.equal(weakBytes.deref() === undefined, true, 'mainBytes must still be GC-eligible when verifyChunk is set');
    } finally {
        loader.destroy();
    }

    // 2. Without mainBytes/mainModule: exact options object identity is preserved as `this`.
    let receivedExactOpts = false;
    const plainOpts = {
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        mainBuildId: MAIN_BUILD_ID,
        fetch: chartFetch,
        verifyChunk() {
            receivedExactOpts = this === plainOpts;
        },
    };
    const plainLoader = createSplitLoader(plainOpts);
    try {
        plainLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await plainLoader.load('charts');
        assert.equal(receivedExactOpts, true, 'verifyChunk must keep exact `this === options` without startup buffers');
    } finally {
        plainLoader.destroy();
    }
});

test('bindMain preserves compiled build_id without customSections on same module, and late stale swap during instantiate rejects', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const staleMainWasm = makeMainWasm('fedcba9876543210');
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };

    // 1. Missing customSections: bindMain(exports, { mainModule }) keeps build_id for same module, drops for different module.
    const origCustomSections = WebAssembly.Module.customSections;
    Object.defineProperty(WebAssembly.Module, 'customSections', {
        value: undefined,
        configurable: true,
        writable: true,
    });
    const target = {};
    const csLoader = createSplitLoader({
        global: target,
        manifest,
        baseUrl: 'https://example.test/app',
        fetch: async (url) => {
            const bytes = url.endsWith('/app_bg.wasm') ? mainWasm : chartsWasm;
            return {
                ok: true,
                status: 200,
                async arrayBuffer() {
                    return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
                },
            };
        },
    });
    try {
        const mod = await csLoader.compileMain('https://example.test/app/app_bg.wasm');
        assert.equal(target[BUILD_ID_GLOBAL], MAIN_BUILD_ID);
        csLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) }, { mainModule: mod });
        const loaded = await csLoader.load('charts');
        assert.equal(loaded.buildId, MAIN_BUILD_ID);

        // Swapping in a different module without customSections fails closed as STALE.
        const otherMod = await WebAssembly.compile(mainWasm);
        csLoader.reset();
        csLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) }, { mainModule: otherMod });
        await assert.rejects(
            () => csLoader.load('charts'),
            (err) => err instanceof SplitLoadError && err.code === 'STALE',
        );
    } finally {
        Object.defineProperty(WebAssembly.Module, 'customSections', {
            value: origCustomSections,
            configurable: true,
            writable: true,
        });
        csLoader.destroy();
    }

    // 2. Late stale bindMain swap while WebAssembly.instantiate is suspended rejects STALE before caching.
    const origInstantiate = WebAssembly.instantiate;
    let releaseInstantiate;
    WebAssembly.instantiate = (mod, imports) => new Promise((resolve) => {
        releaseInstantiate = () => resolve(origInstantiate.call(WebAssembly, mod, imports));
    });
    const swapLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        mainBuildId: MAIN_BUILD_ID,
        fetch: async () => ({
            ok: true,
            status: 200,
            async arrayBuffer() {
                return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
            },
        }),
    });
    try {
        const staleMod = await WebAssembly.compile(staleMainWasm);
        swapLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        const pending = swapLoader.load('charts');
        while (!releaseInstantiate) await new Promise((r) => setTimeout(r, 0));
        swapLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) }, { mainModule: staleMod });
        releaseInstantiate();
        await assert.rejects(
            () => pending,
            (err) => err instanceof SplitLoadError && err.code === 'STALE' && err.found === 'fedcba9876543210',
        );
    } finally {
        WebAssembly.instantiate = origInstantiate;
        swapLoader.destroy();
    }
});

test('bindMain with mainBuildId or mainBytes clears mainModuleRef so rebinding old module without customSections rejects STALE', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };
    const chartFetch = async () => ({
        ok: true,
        status: 200,
        async arrayBuffer() {
            return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
        },
    });
    const m1 = await WebAssembly.compile(mainWasm);
    const e1 = { memory: new WebAssembly.Memory({ initial: 1 }) };
    const e2 = { memory: new WebAssembly.Memory({ initial: 1 }) };

    const origCustomSections = WebAssembly.Module.customSections;
    Object.defineProperty(WebAssembly.Module, 'customSections', {
        value: undefined,
        configurable: true,
        writable: true,
    });
    const loader = createSplitLoader({ global: {}, manifest, baseUrl: 'https://example.test/app', fetch: chartFetch });
    try {
        // 1. mainModule -> mainBuildId -> rebind same mainModule must NOT inherit newer mainBuildId.
        loader.bindMain(e1, { mainModule: m1 });
        loader.bindMain(e2, { mainBuildId: manifest.build_id });
        loader.bindMain(e1, { mainModule: m1 });
        await assert.rejects(
            () => loader.load('charts'),
            (err) => err instanceof SplitLoadError && err.code === 'STALE',
        );

        // 2. mainModule -> mainBytes -> rebind same mainModule must NOT inherit newer mainBytes build_id.
        loader.reset();
        loader.bindMain(e1, { mainModule: m1 });
        loader.bindMain(e2, { mainBytes: mainWasm });
        loader.bindMain(e1, { mainModule: m1 });
        await assert.rejects(
            () => loader.load('charts'),
            (err) => err instanceof SplitLoadError && err.code === 'STALE',
        );

        // 3. Explicit mainBuildId or mainBytes alongside same mainModule still updates mainBuildIdKnown.
        loader.reset();
        loader.bindMain(e1, { mainModule: m1, mainBuildId: manifest.build_id });
        const ok1 = await loader.load('charts');
        assert.equal(ok1.buildId, MAIN_BUILD_ID);

        loader.reset();
        loader.bindMain(e1, { mainModule: m1, mainBytes: mainWasm });
        const ok2 = await loader.load('charts');
        assert.equal(ok2.buildId, MAIN_BUILD_ID);
    } finally {
        Object.defineProperty(WebAssembly.Module, 'customSections', {
            value: origCustomSections,
            configurable: true,
            writable: true,
        });
        loader.destroy();
    }
});

test('inherited mainBytes on options prototype is stripped for verifyChunk and mainBytes getter is read lazily', async () => {
    const mainWasm = makeMainWasm(MAIN_BUILD_ID);
    const chartsWasm = makeChartsChunkWasm();
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm' },
        shared: null,
        chunks: [{ name: 'charts', file: 'charts.wasm', imports: ['main'], split_points: [] }],
    };
    const chartFetch = async () => ({
        ok: true,
        status: 200,
        async arrayBuffer() {
            return chartsWasm.buffer.slice(chartsWasm.byteOffset, chartsWasm.byteOffset + chartsWasm.byteLength);
        },
    });

    // 1. Inherited mainBytes on prototype is omitted when cloning receiver, keeping tag and allowing GC.
    let sawTagOk = false;
    let sawBufferKey = true;
    const makeInherited = () => {
        const buf = new Uint8Array(mainWasm.byteLength + 1024 * 1024);
        buf.set(mainWasm);
        const proto = { mainBytes: buf, tag: 'ok' };
        const opts = Object.assign(Object.create(proto), {
            global: {},
            manifest,
            baseUrl: 'https://example.test/app',
            fetch: chartFetch,
            verifyChunk() {
                sawTagOk = this.tag === 'ok';
                sawBufferKey = 'mainBytes' in this || 'mainModule' in this;
                return sawTagOk;
            },
        });
        return { loader: createSplitLoader(opts), weakProto: new WeakRef(proto), weakBuf: new WeakRef(buf) };
    };
    const { loader, weakProto, weakBuf } = makeInherited();
    try {
        loader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await loader.load('charts');
        assert.equal(sawTagOk, true);
        assert.equal(sawBufferKey, false);

        await collectGarbage();
        assert.equal(weakBuf.deref() === undefined, true, 'inherited prototype mainBytes must be GC-eligible');
        assert.equal(weakProto.deref() === undefined, true, 'prototype holding mainBytes must be GC-eligible');
    } finally {
        loader.destroy();
    }

    // 2. Throwing mainBytes getter is NOT invoked when mainBuildId (or mainModule) is already supplied.
    let throwingVerifyCalled = false;
    const skipGetterLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        mainBuildId: MAIN_BUILD_ID,
        get mainBytes() {
            throw new Error('mainBytes getter must not be invoked when mainBuildId is supplied');
        },
        fetch: chartFetch,
        verifyChunk() {
            throwingVerifyCalled = true;
            assert.equal('mainBytes' in this, false);
        },
    });
    try {
        skipGetterLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await skipGetterLoader.load('charts');
        assert.equal(throwingVerifyCalled, true);
    } finally {
        skipGetterLoader.destroy();
    }

    // 3. mainBytes getter is invoked at most once when actually needed (even with verifyChunk set).
    let getterCalls = 0;
    const onceLoader = createSplitLoader({
        global: {},
        manifest,
        baseUrl: 'https://example.test/app',
        get mainBytes() {
            getterCalls += 1;
            return mainWasm;
        },
        fetch: chartFetch,
        verifyChunk() {},
    });
    try {
        assert.equal(getterCalls, 1, 'mainBytes getter must be invoked exactly once when needed');
        onceLoader.bindMain({ memory: new WebAssembly.Memory({ initial: 1 }) });
        await onceLoader.load('charts');
        assert.equal(getterCalls, 1);
    } finally {
        onceLoader.destroy();
    }
});

test('loadSync records synchronous early-call loads, resolves slot function names, emits performance.measure, and cleans up (#12818)', () => {
    // Chunk with 1 defined fn (idx 0) placed at Table(0)[2] and named `web_split::cold_fn`.
    const nameSub = [1, 0, ...encodeStr('web_split::cold_fn')];
    const coldWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [
            1,
            ...encodeStr(MAIN_IMPORT_MODULE), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 3,
        ]),
        ...encodeSec(3, [1, 0]),
        // Active element segment: Table(0) offset i32.const 2 -> [func 0]
        ...encodeSec(9, [1, 0x00, 0x41, 2, 0x0b, 1, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, 42, 0x0b]),
        ...encodeSec(0, [...encodeStr('name'), 0x01, ...encodeU32(nameSub.length), ...nameSub]),
    ]);
    assert.equal(readSlotFunctionNameFromBytes(coldWasm, 2), 'web_split::cold_fn');
    assert.equal(readSlotFunctionNameFromBytes(coldWasm, 1), null);

    const coldHash = sha256Hex(coldWasm);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: 8, brotli_bytes: null },
        shared: null,
        chunks: [{
            name: 'cold-0',
            file: 'cold-0.aaaaaaaaaaaa.wasm',
            hash: 'a'.repeat(64),
            sha256: coldHash,
            raw_bytes: coldWasm.length,
            brotli_bytes: null,
            imports: ['main'],
            split_points: [],
        }],
    };

    const fakeGlobal = {};
    const measures = [];
    let clock = 100;
    const fakePerf = {
        now: () => { clock += 5; return clock; },
        measure: (name, opts) => { measures.push({ name, opts }); },
    };
    const table = new WebAssembly.Table({ initial: 4, element: 'anyfunc' });
    const loader = createSplitLoader({
        global: fakeGlobal,
        manifest,
        mainBuildId: MAIN_BUILD_ID,
        baseUrl: 'https://example.test/app',
        performance: fakePerf,
        syncFetch: (url) => (url.endsWith('cold-0.aaaaaaaaaaaa.wasm')
            ? { ok: true, status: 200, bytes: coldWasm }
            : { ok: false, status: 404, bytes: null }),
    });
    try {
        assert.equal(SPLIT_SYNC_LOADS_GLOBAL, '__runeSplitSyncLoads');
        assert.equal(typeof fakeGlobal.__runeSplitSyncLoads, 'function');
        assert.deepEqual(fakeGlobal.__runeSplitSyncLoads(), []);

        loader.bindMain({
            __indirect_function_table: table,
            __rune_split_loader_slot: () => 3,
        });
        // Invoke the 48-byte Wasm bridge stored at Table(0)[3] with (chunk_idx=0, table_slot=2).
        table.get(3)(0, 2);
        assert.equal(table.get(2)(), 42);

        const records = fakeGlobal.__runeSplitSyncLoads();
        assert.equal(records.length, 1);
        assert.equal(records[0].chunk, 'cold-0');
        assert.equal(records[0].bytes, coldWasm.length);
        assert.equal(records[0].slot, 2);
        assert.equal(records[0].function, 'web_split::cold_fn');
        assert.ok(records[0].fetchMs >= 0 && records[0].compileMs >= 0);

        // Subsequent loadSync for the same chunk is cached and does not record again.
        loader.loadSync(0, { slot: 2 });
        assert.equal(loader.syncLoads().length, 1);

        assert.equal(measures.length, 1);
        assert.equal(measures[0].name, 'rune:split:sync-load:cold-0:web_split::cold_fn');
        assert.equal(measures[0].opts.detail.chunk, 'cold-0');

        assert.match(formatSyncLoadReport(records), /cold-0: web_split::cold_fn/);
        assert.throws(() => assertNoSyncLoads(records), /web_split::cold_fn/);
        assert.doesNotThrow(() => assertNoSyncLoads(records, { maxSyncLoads: 1 }));
    } finally {
        loader.destroy();
    }
    assert.equal('__runeSplitSyncLoads' in fakeGlobal, false);
});

test('loadSync and stub loader bridge throw SplitLoadError instead of recursing when a chunk does not fill the stub slot (#14095)', () => {
    // Chunk A populates Table(0)[1]; Chunk B populates Table(0)[2].
    const makeChunk = (slot, retVal) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [
            1,
            ...encodeStr(MAIN_IMPORT_MODULE), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(9, [1, 0x00, 0x41, slot, 0x0b, 1, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, retVal, 0x0b]),
    ]);
    const chunkA = makeChunk(1, 11);
    const chunkB = makeChunk(2, 22);

    // Main module with a real placeholder stub at Table(0)[2] calling loader at Table(0)[3]
    // with (chunk_idx=1, target_slot=2) then re-dispatching to Table(0)[2].
    const makeMain = (stubChunkIdx) => new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        // Types: 0 = () -> i32, 1 = (i32, i32) -> ()
        ...encodeSec(1, [2, 0x60, 0, 1, 0x7f, 0x60, 2, 0x7f, 0x7f, 0]),
        // Funcs: 0 = stub (ty 0), 1 = loader_slot getter (ty 0), 2 = call_cold (ty 0)
        ...encodeSec(3, [3, 0, 0, 0]),
        // Table(0): initial 4 funcref
        ...encodeSec(4, [1, 0x70, 0x00, 4]),
        // Exports: __indirect_function_table, __rune_split_loader_slot, call_cold
        ...encodeSec(7, [
            3,
            ...encodeStr('__indirect_function_table'), 0x01, 0,
            ...encodeStr('__rune_split_loader_slot'), 0x00, 1,
            ...encodeStr('call_cold'), 0x00, 2,
        ]),
        // Element: Table(0)[2] = func 0 (placeholder stub)
        ...encodeSec(9, [1, 0x00, 0x41, 2, 0x0b, 1, 0]),
        // Code:
        // func 0 (stub): call_indirect(ty 1, slot 3)(stubChunkIdx, 2); call_indirect(ty 0, slot 2)()
        // func 1 (getter): i32.const 3
        // func 2 (call_cold): call_indirect(ty 0, slot 2)()
        ...encodeSec(10, [
            3,
            16, 0, 0x41, stubChunkIdx, 0x41, 2, 0x41, 3, 0x11, 1, 0, 0x41, 2, 0x11, 0, 0, 0x0b,
            4, 0, 0x41, 3, 0x0b,
            7, 0, 0x41, 2, 0x11, 0, 0, 0x0b,
        ]),
    ]);

    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: 8, brotli_bytes: null },
        shared: null,
        chunks: [
            {
                name: 'lists',
                file: 'lists.aaaaaaaaaaaa.wasm',
                hash: 'a'.repeat(64),
                sha256: sha256Hex(chunkA),
                raw_bytes: chunkA.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
            {
                name: 'cold-0',
                file: 'cold-0.bbbbbbbbbbbb.wasm',
                hash: 'b'.repeat(64),
                sha256: sha256Hex(chunkB),
                raw_bytes: chunkB.length,
                brotli_bytes: null,
                imports: ['main'],
                split_points: [],
            },
        ],
    };
    const syncFetch = (url) => {
        if (url.endsWith('lists.aaaaaaaaaaaa.wasm')) return { ok: true, status: 200, bytes: chunkA };
        if (url.endsWith('cold-0.bbbbbbbbbbbb.wasm')) return { ok: true, status: 200, bytes: chunkB };
        return { ok: false, status: 404, bytes: null };
    };

    // 1. Matching index (chunk_idx = 1 -> cold-0 -> fills Table(0)[2]): succeeds and returns 22.
    {
        const mainInst = new WebAssembly.Instance(new WebAssembly.Module(makeMain(1)));
        const loader = createSplitLoader({
            global: {},
            manifest,
            mainBuildId: MAIN_BUILD_ID,
            baseUrl: 'https://example.test/app',
            syncFetch,
        });
        try {
            loader.bindMain(mainInst.exports);
            assert.equal(mainInst.exports.call_cold(), 22);
        } finally {
            loader.destroy();
        }
    }

    // 2. Mismatched index (chunk_idx = 0 -> lists -> fills Table(0)[1], not [2]):
    //    must fail immediately with SplitLoadError('COMPILE') on both fresh and cached loads,
    //    never recursing into RangeError: Maximum call stack size exceeded.
    {
        const mainInst = new WebAssembly.Instance(new WebAssembly.Module(makeMain(0)));
        const loader = createSplitLoader({
            global: {},
            manifest,
            mainBuildId: MAIN_BUILD_ID,
            baseUrl: 'https://example.test/app',
            syncFetch,
        });
        try {
            loader.bindMain(mainInst.exports);
            assert.throws(
                () => mainInst.exports.call_cold(),
                (err) => err instanceof SplitLoadError && err.code === 'COMPILE' && /Table\(0\)\[2\]/.test(err.message),
            );
            // Calling again when `lists` is already cached must still throw SplitLoadError, not overflow.
            assert.throws(
                () => mainInst.exports.call_cold(),
                (err) => err instanceof SplitLoadError && err.code === 'COMPILE' && /Table\(0\)\[2\]/.test(err.message),
            );
        } finally {
            loader.destroy();
        }
    }
});

test('parseSlotMap, formatSyncLoadReport, and createSplitLoader resolve stripped sync loads from a slot map or URL (#14101)', async () => {
    const tsv = '# rune-split-slots-v1\n2\tcold-0\tweb_split::stripped_fn\n5\tcold-1\tweb_split::other_fn\n';
    const parsed = parseSlotMap(tsv);
    assert.deepEqual(parsed.get(2), { chunk: 'cold-0', symbol: 'web_split::stripped_fn' });
    assert.deepEqual(parsed.get(5), { chunk: 'cold-1', symbol: 'web_split::other_fn' });
    assert.deepEqual(parseSlotMap('{"2":"web_split::from_json"}').get(2), { chunk: null, symbol: 'web_split::from_json' });
    assert.throws(() => parseSlotMap('2\tmissing_symbol\n'), /Invalid split slot map line 1/);
    assert.throws(() => parseSlotMap('2\t../evil\tfoo\n'), /Invalid chunk name/);

    const strippedRecords = [
        { chunk: 'cold-0', bytes: 64, fetchMs: 1.0, compileMs: 2.0, slot: 2, function: null },
    ];
    assert.match(formatSyncLoadReport(strippedRecords), /cold-0: <table slot 2>/);
    assert.match(formatSyncLoadReport(strippedRecords, { verbose: true }), /cold-0: <table slot 2>/);
    assert.match(formatSyncLoadReport(strippedRecords, { slotMap: tsv }), /cold-0: web_split::stripped_fn/);
    assert.match(formatSyncLoadReport(strippedRecords, parsed), /cold-0: web_split::stripped_fn/);
    assert.match(formatSyncLoadReport(strippedRecords, { slotMap: { 2: 'web_split::plain_obj' } }), /cold-0: web_split::plain_obj/);
    // Mismatched chunk in a stale slot map must not misattribute the symbol.
    assert.match(
        formatSyncLoadReport(
            [{ chunk: 'cold-9', bytes: 64, fetchMs: 1.0, compileMs: 2.0, slot: 2, function: null }],
            { slotMap: tsv },
        ),
        /cold-9: <table slot 2>/,
    );
    assert.throws(() => assertNoSyncLoads(strippedRecords, { slotMap: tsv }), /web_split::stripped_fn/);

    // Stripped chunk (NO `name` custom section) placed at Table(0)[2].
    const strippedColdWasm = new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 1, 0, 0, 0,
        ...encodeSec(1, [1, 0x60, 0, 1, 0x7f]),
        ...encodeSec(2, [
            1,
            ...encodeStr(MAIN_IMPORT_MODULE), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 3,
        ]),
        ...encodeSec(3, [1, 0]),
        ...encodeSec(9, [1, 0x00, 0x41, 2, 0x0b, 1, 0]),
        ...encodeSec(10, [1, 4, 0, 0x41, 55, 0x0b]),
    ]);
    assert.equal(readSlotFunctionNameFromBytes(strippedColdWasm, 2), null);
    const coldHash = sha256Hex(strippedColdWasm);
    const manifest = {
        build_id: MAIN_BUILD_ID,
        main: { file: 'app_bg.wasm', hash: '0'.repeat(64), raw_bytes: 8, brotli_bytes: null },
        shared: null,
        chunks: [{
            name: 'cold-0',
            file: 'cold-0.bbbbbbbbbbbb.wasm',
            hash: 'b'.repeat(64),
            sha256: coldHash,
            raw_bytes: strippedColdWasm.length,
            brotli_bytes: null,
            imports: ['main'],
            split_points: [],
        }],
    };
    const runSyncCase = async (extraOpts) => {
        const fakeGlobal = {};
        const measures = [];
        const syncFetched = [];
        const table = new WebAssembly.Table({ initial: 4, element: 'anyfunc' });
        const loader = createSplitLoader({
            global: fakeGlobal,
            manifest,
            mainBuildId: MAIN_BUILD_ID,
            baseUrl: 'https://example.test/app',
            performance: { now: () => 10, measure: (name, opts) => measures.push({ name, opts }) },
            syncFetch: (url) => {
                syncFetched.push(url);
                const cleanUrl = url.split('?')[0];
                if (cleanUrl.endsWith('cold-0.bbbbbbbbbbbb.wasm')) {
                    return { ok: true, status: 200, bytes: strippedColdWasm };
                }
                if (cleanUrl.endsWith('slots.tsv')) {
                    return { ok: true, status: 200, bytes: new TextEncoder().encode(tsv) };
                }
                return { ok: false, status: 404, bytes: null };
            },
            ...extraOpts,
        });
        try {
            if (extraOpts.callGetManifest) {
                await loader.getManifest();
                await new Promise((r) => setTimeout(r, 0));
            }
            loader.bindMain({ __indirect_function_table: table, __rune_split_loader_slot: () => 3 });
            table.get(3)(0, 2);
            assert.equal(table.get(2)(), 55);
            return { records: fakeGlobal.__runeSplitSyncLoads(), measures, syncFetched };
        } finally {
            loader.destroy();
        }
    };

    // 1. Default (no slotMap): stripped chunk stays null and does not fetch any slot map.
    const defaultCase = await runSyncCase({});
    assert.equal(defaultCase.records[0].function, null);
    assert.equal(defaultCase.measures[0].name, 'rune:split:sync-load:cold-0');
    assert.equal(defaultCase.syncFetched.length, 1);

    // 2. Inline object slotMap resolves record + performance.measure with zero extra fetches.
    const objCase = await runSyncCase({ slotMap: { 2: 'web_split::stripped_fn' } });
    assert.equal(objCase.records[0].function, 'web_split::stripped_fn');
    assert.equal(objCase.measures[0].name, 'rune:split:sync-load:cold-0:web_split::stripped_fn');
    assert.equal(objCase.syncFetched.length, 1);

    // 3. Relative slotMap URL resolves against baseUrl (and cacheBust) and falls back to syncFetch when not preloaded.
    const syncUrlCase = await runSyncCase({ slotMap: 'slots.tsv', cacheBust: 'abc' });
    assert.equal(syncUrlCase.records[0].function, 'web_split::stripped_fn');
    assert.equal(syncUrlCase.measures[0].name, 'rune:split:sync-load:cold-0:web_split::stripped_fn');
    assert.deepEqual(syncUrlCase.syncFetched, [
        'https://example.test/app/cold-0.bbbbbbbbbbbb.wasm?v=abc',
        'https://example.test/app/slots.tsv?v=abc',
    ]);

    // 4. Async preload of relative slotMapUrl via getManifest resolves against baseUrl and avoids synchronous slot-map fetch.
    const asyncFetched = [];
    const asyncUrlCase = await runSyncCase({
        slotMapUrl: './sidecars/slots.tsv',
        callGetManifest: true,
        fetch: async (url) => {
            asyncFetched.push(url);
            return { ok: true, status: 200, text: async () => tsv };
        },
    });
    assert.deepEqual(asyncFetched, ['https://example.test/app/sidecars/slots.tsv']);
    assert.equal(asyncUrlCase.records[0].function, 'web_split::stripped_fn');
    assert.equal(asyncUrlCase.measures[0].name, 'rune:split:sync-load:cold-0:web_split::stripped_fn');
    assert.equal(asyncUrlCase.syncFetched.length, 1);

    // 5. Missing/404 slotMapUrl degrades cleanly to null without breaking the sync load.
    const missingUrlCase = await runSyncCase({ slotMapUrl: 'https://example.test/app/missing.tsv' });
    assert.equal(missingUrlCase.records[0].function, null);
    assert.equal(missingUrlCase.measures[0].name, 'rune:split:sync-load:cold-0');
});
