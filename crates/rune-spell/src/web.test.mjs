import assert from 'node:assert/strict';
import test from 'node:test';

import {
    DEFAULT_FETCH_TIMEOUT_MS,
    DEFAULT_MAX_FETCH_BYTES,
    buildSpellWorkerScript,
    fetchBytes,
    postSpellWorkerRequest,
    registerSpellPageHide,
    spawnSpellWorker,
    supportsSpellWorker,
    terminateSpellWorker,
} from './web.js';

function withGlobals(overrides, fn) {
    const saved = new Map();
    for (const [key, value] of Object.entries(overrides)) {
        saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
        if (value === undefined) {
            delete globalThis[key];
        } else {
            Object.defineProperty(globalThis, key, {
                value,
                configurable: true,
                writable: true,
            });
        }
    }
    return Promise.resolve()
        .then(fn)
        .finally(() => {
            for (const [key, desc] of saved.entries()) {
                if (desc === undefined) delete globalThis[key];
                else Object.defineProperty(globalThis, key, desc);
            }
        });
}

function makeStreamResponse({
    ok = true,
    status = 200,
    headers = {},
    chunks = [],
    stallAfter = -1,
} = {}) {
    const headerMap = new Map(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), String(v)]));
    let getReaderCalls = 0;
    let bodyCancelCalls = 0;
    let readerCancelCalls = 0;
    let pulledChunks = 0;
    let lockReleased = false;

    const body = {
        async cancel() {
            bodyCancelCalls += 1;
        },
        getReader() {
            getReaderCalls += 1;
            let index = 0;
            let cancelled = false;
            return {
                async read() {
                    if (cancelled) return { done: true, value: undefined };
                    if (stallAfter >= 0 && index === stallAfter) {
                        return new Promise(() => {});
                    }
                    if (index >= chunks.length) return { done: true, value: undefined };
                    const value = chunks[index++];
                    pulledChunks += 1;
                    return { done: false, value };
                },
                async cancel() {
                    cancelled = true;
                    readerCancelCalls += 1;
                },
                releaseLock() {
                    lockReleased = true;
                },
            };
        },
    };

    return {
        response: {
            ok,
            status,
            headers: { get: (name) => headerMap.get(name.toLowerCase()) ?? null },
            body,
            async arrayBuffer() {
                throw new Error('arrayBuffer must not be called when streaming body is present');
            },
        },
        stats: () => ({ getReaderCalls, bodyCancelCalls, readerCancelCalls, pulledChunks, lockReleased }),
    };
}

test('rune-spell fetchBytes defaults match 32 MiB cap and 30s timeout and streams normal dictionaries', async () => {
    assert.equal(DEFAULT_MAX_FETCH_BYTES, 32 * 1024 * 1024);
    assert.equal(DEFAULT_FETCH_TIMEOUT_MS, 30_000);

    let seenHref = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/app/' },
        fetch: async (target) => {
            seenHref = target.href;
            return makeStreamResponse({
                headers: { 'content-length': '5' },
                chunks: [new Uint8Array([104, 101]), new Uint8Array([108, 108, 111])],
            }).response;
        },
    }, async () => {
        const bytes = await fetchBytes('spell/en-US.dic', 5, 5000);
        assert.equal(seenHref, 'https://example.test/app/spell/en-US.dic');
        assert.deepEqual([...bytes], [104, 101, 108, 108, 111]);
    });
});

test('rune-spell fetchBytes rejects Content-Length over maxBytes before reading body', async () => {
    let seenSignal = null;
    const mock = makeStreamResponse({
        headers: { 'content-length': '65' },
        chunks: [new Uint8Array(65)],
    });

    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async (_target, init) => {
            seenSignal = init?.signal;
            return mock.response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('spell/en-US.dic', 64, 5000),
            (err) => err.runeLimit === true && /64 bytes/.test(err.message),
        );
        assert.equal(mock.stats().getReaderCalls, 0);
        assert.equal(mock.stats().bodyCancelCalls, 1);
        assert.equal(seenSignal.aborted, true);
    });
});

test('rune-spell fetchBytes aborts chunked stream without Content-Length when cumulative bytes exceed maxBytes', async () => {
    let seenSignal = null;
    const mock = makeStreamResponse({
        chunks: [new Uint8Array(4), new Uint8Array(4), new Uint8Array(4), new Uint8Array(4)],
    });

    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: async (_target, init) => {
            seenSignal = init?.signal;
            return mock.response;
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('spell/en-US.aff', 10, 5000),
            (err) => err.runeLimit === true && /10 bytes/.test(err.message),
        );
        const s = mock.stats();
        assert.equal(s.pulledChunks, 3);
        assert.equal(s.readerCancelCalls, 1);
        assert.equal(s.lockReleased, true);
        assert.equal(seenSignal.aborted, true);
    });
});

test('rune-spell fetchBytes aborts on timeout and external AbortSignal', async () => {
    let timeoutSignal = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: (_target, init) => {
            timeoutSignal = init?.signal;
            return new Promise(() => {});
        },
    }, async () => {
        await assert.rejects(
            () => fetchBytes('spell/hang.dic', 1024, 25),
            (err) => err.name === 'TimeoutError' && /timed out/.test(err.message),
        );
        assert.equal(timeoutSignal.aborted, true);
    });

    const ext = new AbortController();
    let abortSignal = null;
    await withGlobals({
        document: { baseURI: 'https://example.test/' },
        fetch: (_target, init) => {
            abortSignal = init?.signal;
            return new Promise(() => {});
        },
    }, async () => {
        const promise = fetchBytes('spell/cancel.dic', 1024, 5000, ext.signal);
        ext.abort();
        await assert.rejects(() => promise, (err) => err.name === 'AbortError');
        assert.equal(abortSignal.aborted, true);
    });
});

test('rune-spell worker script executes RW01 LOAD_DICT, CHECK_WORDS with inline suggestions, SUGGEST, ADD_WORD, FREE_DICT, trap, and teardown', async () => {
    const blobs = new Map();
    const revoked = [];
    const memory = new WebAssembly.Memory({ initial: 2 });
    let heap = 64;
    let outPtrVal = 0;
    const dicts = new Map();
    let nextDictId = 0;
    let shouldTrap = false;
    let terminated = false;

    const mockExports = {
        memory,
        alloc(len) { const p = heap; heap += ((len + 7) & ~7); return p; },
        dealloc() {},
        out_ptr() { return outPtrVal; },
        load_dict(_ap, _al, dp, dl) {
            if (shouldTrap) throw new Error('wasm trap');
            const dic = new TextDecoder().decode(new Uint8Array(memory.buffer, dp, dl));
            const words = new Set(dic.split(/\r?\n/).slice(1).filter(Boolean));
            const id = nextDictId++;
            dicts.set(id, words);
            return id;
        },
        free_dict(id) { dicts.delete(id); },
        check_word(id, wp, wl) {
            if (shouldTrap) throw new Error('wasm trap');
            const w = new TextDecoder().decode(new Uint8Array(memory.buffer, wp, wl));
            const d = dicts.get(id);
            return d ? (d.has(w) ? 1 : 0) : -1;
        },
        suggest(id, wp, wl, max) {
            const w = new TextDecoder().decode(new Uint8Array(memory.buffer, wp, wl));
            if (!dicts.has(id) || max === 0) return 0;
            const suggestion = w === 'teh' ? 'the' : 'hello';
            const b = new TextEncoder().encode(suggestion);
            const total = 8 + b.byteLength;
            outPtrVal = mockExports.alloc(total);
            const dv = new DataView(memory.buffer, outPtrVal, total);
            dv.setUint32(0, 1, true);
            dv.setUint32(4, b.byteLength, true);
            new Uint8Array(memory.buffer, outPtrVal + 8, b.byteLength).set(b);
            return total;
        },
        add_word(id, wp, wl) {
            const w = new TextDecoder().decode(new Uint8Array(memory.buffer, wp, wl));
            const d = dicts.get(id);
            if (!d) return 0;
            d.add(w);
            return 1;
        },
    };

    const origInstantiate = WebAssembly.instantiate;
    const listeners = new Map();
    await withGlobals({
        Blob: class MockBlob { constructor(parts) { this.text = parts.join(''); } },
        URL: {
            createObjectURL(blob) {
                const id = `blob:spell-${blobs.size + 1}`;
                blobs.set(id, blob.text);
                return id;
            },
            revokeObjectURL(url) { revoked.push(url); blobs.delete(url); },
        },
        addEventListener(type, fn) { listeners.set(type, fn); },
        Worker: class MockWorker {
            constructor(url) {
                this.terminated = false;
                const src = blobs.get(url);
                assert.ok(src && src.includes('OP_CHECK_WORDS'));
                const selfObj = {
                    postMessage: (data) => {
                        if (this.terminated) return;
                        queueMicrotask(() => { if (!this.terminated && this.onmessage) this.onmessage({ data }); });
                    },
                };
                new Function('self', src)(selfObj);
                this._self = selfObj;
            }
            postMessage(data) {
                if (this.terminated) return;
                queueMicrotask(() => { if (!this.terminated && this._self.onmessage) this._self.onmessage({ data }); });
            }
            terminate() { this.terminated = true; terminated = true; }
        },
    }, async () => {
        WebAssembly.instantiate = async () => ({ instance: { exports: mockExports } });
        try {
            assert.equal(supportsSpellWorker(), true);
            assert.ok(buildSpellWorkerScript().includes('MAX_INLINE_SUGGESTS'));

            let pageHideHits = 0;
            registerSpellPageHide(() => { pageHideHits += 1; });
            listeners.get('pagehide')?.();
            assert.equal(pageHideHits, 1, 'pagehide routes synchronously to Rust lifecycle callback');

            const makeRw01 = (id, payload) => {
                const out = new Uint8Array(16 + payload.byteLength);
                const dv = new DataView(out.buffer);
                out[0] = 0x52; out[1] = 0x57; out[2] = 0x30; out[3] = 0x31; out[4] = 1; out[5] = 1;
                dv.setUint16(6, 0, true); dv.setUint32(8, id, true); dv.setUint32(12, payload.byteLength, true);
                out.set(payload, 16);
                return out;
            };

            const enc = new TextEncoder();
            const replies = new Map();
            let readyResolve;
            const readyP = new Promise((r) => { readyResolve = r; });

            const handle = spawnSpellWorker(
                { mock: true },
                () => readyResolve(true),
                () => readyResolve(false),
                (frame, fatal) => {
                    const dv = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
                    const id = dv.getUint32(8, true);
                    const kind = frame[5];
                    const len = dv.getUint32(12, true);
                    const body = frame.subarray(16, 16 + len);
                    const waiter = replies.get(id);
                    if (waiter) { replies.delete(id); waiter({ kind, body, fatal }); }
                },
                () => {},
            );
            const send = (id, payload) => new Promise((resolve) => {
                replies.set(id, resolve);
                assert.equal(postSpellWorkerRequest(handle, makeRw01(id, payload)), true);
            });

            assert.equal(await readyP, true);
            assert.equal(revoked.length, 1, 'Blob URL revoked once Worker reports ready');

            // OP_LOAD_DICT with learned word "rune"
            const aff = enc.encode('SET UTF-8\n');
            const dic = enc.encode('2\nhello\nworld\n');
            const lw = enc.encode('rune');
            const loadBuf = new Uint8Array(13 + aff.length + dic.length + 4 + lw.length);
            const ldv = new DataView(loadBuf.buffer);
            loadBuf[0] = 1;
            ldv.setUint32(1, aff.length, true); ldv.setUint32(5, dic.length, true); ldv.setUint32(9, 1, true);
            loadBuf.set(aff, 13); loadBuf.set(dic, 13 + aff.length);
            ldv.setUint32(13 + aff.length + dic.length, lw.length, true);
            loadBuf.set(lw, 13 + aff.length + dic.length + 4);
            const loadRes = await send(1, loadBuf);
            assert.equal(loadRes.kind, 2);
            const dictId = new DataView(loadRes.body.buffer, loadRes.body.byteOffset, 4).getInt32(0, true);
            assert.equal(dictId, 0);

            // OP_CHECK_WORDS returns statuses AND inline suggestions for "teh" in one round-trip.
            const words = ['hello', 'teh', 'rune'].map((w) => enc.encode(w));
            const cwBuf = new Uint8Array(1 + 4 + 4 + 4 + 4 + words.reduce((a, b) => a + 4 + b.length, 0));
            const cdv = new DataView(cwBuf.buffer);
            let o = 0; cwBuf[o++] = 3;
            cdv.setUint32(o, 1, true); o += 4;
            cdv.setInt32(o, dictId, true); o += 4;
            cdv.setUint32(o, 5, true); o += 4;
            cdv.setUint32(o, words.length, true); o += 4;
            for (const w of words) { cdv.setUint32(o, w.length, true); o += 4; cwBuf.set(w, o); o += w.length; }
            const cwRes = await send(2, cwBuf);
            assert.equal(cwRes.kind, 2);
            assert.deepEqual(Array.from(cwRes.body.subarray(4, 7)), [1, 0, 1]);
            const cwdv = new DataView(cwRes.body.buffer, cwRes.body.byteOffset, cwRes.body.byteLength);
            assert.equal(cwdv.getUint32(7, true), 1, '1 inline suggestion entry for misspelled "teh"');
            assert.equal(cwdv.getUint32(11, true), 1, 'inline suggestion belongs to word index 1');
            const wireLen = cwdv.getUint32(15, true);
            const wireBytes = cwRes.body.subarray(19, 19 + wireLen);
            const wdv = new DataView(wireBytes.buffer, wireBytes.byteOffset, wireBytes.byteLength);
            assert.equal(wdv.getUint32(0, true), 1);
            assert.equal(new TextDecoder().decode(wireBytes.subarray(8, 8 + wdv.getUint32(4, true))), 'the');

            // OP_ADD_WORD + recheck accepts "teh".
            const sw = enc.encode('teh');
            const addBuf = new Uint8Array(1 + 4 + 4 + 4 + sw.length);
            const adv = new DataView(addBuf.buffer);
            addBuf[0] = 5; adv.setUint32(1, 1, true); adv.setInt32(5, dictId, true); adv.setUint32(9, sw.length, true);
            addBuf.set(sw, 13);
            assert.equal((await send(3, addBuf)).kind, 2);
            const cwRes2 = await send(4, cwBuf);
            assert.deepEqual(Array.from(cwRes2.body.subarray(4, 7)), [1, 1, 1]);

            // OP_FREE_DICT removes dictionary slot.
            const freeBuf = new Uint8Array(5);
            freeBuf[0] = 2; new DataView(freeBuf.buffer).setInt32(1, dictId, true);
            assert.equal((await send(5, freeBuf)).kind, 2);
            assert.equal(dicts.size, 0);

            // Guest trap emits fatal ERR_TRAPPED reply; terminateSpellWorker stops subsequent posts.
            shouldTrap = true;
            const trapRes = await send(6, loadBuf);
            assert.equal(trapRes.kind, 3);
            assert.equal(trapRes.fatal, true);
            assert.equal(trapRes.body[0], 2);

            terminateSpellWorker(handle);
            assert.equal(terminated, true);
            assert.equal(postSpellWorkerRequest(handle, makeRw01(7, cwBuf)), false);
        } finally {
            WebAssembly.instantiate = origInstantiate;
            registerSpellPageHide(null);
        }
    });

    // Unavailable Worker falls back cleanly via onInitErr without throwing.
    await withGlobals({ Worker: undefined }, async () => {
        assert.equal(supportsSpellWorker(), false);
        let initErrCalled = false;
        const h = spawnSpellWorker({ mock: true }, () => {}, () => { initErrCalled = true; }, () => {}, () => {});
        assert.equal(h, null);
        assert.equal(initErrCalled, true);
    });
});