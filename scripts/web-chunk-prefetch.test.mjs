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
    installSplitLoader,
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
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('__rune_main'), ...encodeStr('add_ten'), 0x00, 0,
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
            ...encodeStr('__rune_main'), ...encodeStr('memory'), 0x02, 0x00, 1,
            ...encodeStr('__rune_main'), ...encodeStr('__indirect_function_table'), 0x01, 0x70, 0x00, 4,
            ...encodeStr('__rune_main'), ...encodeStr('__stack_pointer'), 0x03, 0x7f, 0x01,
            ...encodeStr('__rune_main'), ...encodeStr('add_ten'), 0x00, 0,
            ...encodeStr('__rune_shared'), ...encodeStr('shared_double'), 0x00, 0,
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

test('destroying a superseded loader with the same build ID preserves active loader globals and build ID (#10393)', () => {
    const target = {};
    const id = '0123456789abcdef';
    const opts = {
        global: target,
        manifest: { build_id: id },
        mainBuildId: id,
    };

    const first = installSplitLoader({}, opts);
    const second = installSplitLoader({}, opts);
    const activeLoad = target[SPLIT_LOAD_GLOBAL];
    const activePrefetch = target[SPLIT_PREFETCH_GLOBAL];
    const activeChunks = target[SPLIT_CHUNKS_GLOBAL];

    first.destroy();

    assert.equal(target[SPLIT_LOAD_GLOBAL], activeLoad);
    assert.equal(target[SPLIT_PREFETCH_GLOBAL], activePrefetch);
    assert.equal(target[SPLIT_CHUNKS_GLOBAL], activeChunks);
    assert.equal(target[BUILD_ID_GLOBAL], id);

    second.destroy();

    assert.equal(SPLIT_LOAD_GLOBAL in target, false);
    assert.equal(SPLIT_PREFETCH_GLOBAL in target, false);
    assert.equal(SPLIT_CHUNKS_GLOBAL in target, false);
    assert.equal(BUILD_ID_GLOBAL in target, false);
});

test('late bindMain() and getManifest() on a superseded loader do not overwrite the active loader build ID (#10393)', async () => {
    const idA = 'aaaaaaaaaaaaaaaa';
    const idB = 'bbbbbbbbbbbbbbbb';

    // 1. Active loader already published idB; superseded loader binds late with idA.
    const target = {};
    const older = createSplitLoader({
        global: target,
        manifest: { build_id: idA },
    });
    const active = installSplitLoader({}, {
        global: target,
        manifest: { build_id: idB },
        mainBuildId: idB,
    });
    try {
        assert.equal(target[BUILD_ID_GLOBAL], idB);
        older.bindMain({}, { mainBuildId: idA });
        assert.equal(target[BUILD_ID_GLOBAL], idB);
    } finally {
        older.destroy();
        active.destroy();
    }

    // 2. Active loader has not bound yet; superseded loader resolves manifest late with idA.
    const target2 = {};
    let resolveManifestStarted;
    const manifestStarted = new Promise((resolve) => {
        resolveManifestStarted = resolve;
    });
    let releaseManifest;
    const manifestGate = new Promise((resolve) => {
        releaseManifest = resolve;
    });
    const older2 = createSplitLoader({
        global: target2,
        manifestUrl: 'https://example.test/app/split-manifest.json',
        mainBuildId: idA,
        fetch: () => {
            resolveManifestStarted();
            return manifestGate;
        },
    });
    const manifestPromise = older2.getManifest();
    await manifestStarted;
    const active2 = createSplitLoader({
        global: target2,
        manifest: { build_id: idB },
    });
    try {
        releaseManifest({
            ok: true,
            status: 200,
            json: async () => ({ build_id: idA, chunks: [] }),
        });
        await manifestPromise;
        assert.equal(BUILD_ID_GLOBAL in target2, false);
    } finally {
        older2.destroy();
        active2.destroy();
    }
});

test('replacing an active loader clears its previously published build ID before the replacement binds (#10393)', () => {
    const idA = '1111111111111111';
    const idB = '2222222222222222';
    const externalId = 'eeeeeeeeeeeeeeee';

    // 1. Replacement before bind clears superseded loader's published build ID.
    const target = {};
    const first = installSplitLoader({}, {
        global: target,
        manifest: { build_id: idA },
        mainBuildId: idA,
    });
    assert.equal(target[BUILD_ID_GLOBAL], idA);

    const second = createSplitLoader({
        global: target,
        manifest: { build_id: idB },
    });
    try {
        assert.equal(BUILD_ID_GLOBAL in target, false);
        second.bindMain({}, { mainBuildId: idB });
        assert.equal(target[BUILD_ID_GLOBAL], idB);
    } finally {
        first.destroy();
        second.destroy();
    }

    // 2. Replacement preserves an externally written __runeBuildId that does not match the superseded loader's published ID.
    const target2 = {};
    const third = installSplitLoader({}, {
        global: target2,
        manifest: { build_id: idA },
        mainBuildId: idA,
    });
    target2[BUILD_ID_GLOBAL] = externalId;
    const fourth = createSplitLoader({
        global: target2,
        manifest: { build_id: idB },
    });
    try {
        assert.equal(target2[BUILD_ID_GLOBAL], externalId);
    } finally {
        third.destroy();
        fourth.destroy();
    }
    assert.equal(target2[BUILD_ID_GLOBAL], externalId);
});