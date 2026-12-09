import assert from 'node:assert/strict';
import test from 'node:test';

import {
    DEFAULT_FETCH_TIMEOUT_MS,
    DEFAULT_MAX_FETCH_BYTES,
    fetchBytes,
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
