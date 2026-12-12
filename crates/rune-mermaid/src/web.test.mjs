import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';

import {
    MERMAID_MAX_INPUT_BYTES,
    MERMAID_MAX_OUTPUT_BYTES,
    MERMAID_REQUEST_DEADLINE_MS,
    RW01_HEADER_BYTES,
    RW01_KIND_REPLY_ERR,
    RW01_KIND_REPLY_OK,
    RW01_KIND_REQUEST,
    WORKER_ERR_REJECTED,
    WORKER_ERR_TRAPPED,
    buildMermaidWorkerScript,
    cancelMermaidTimer,
    nowMermaidMs,
    postMermaidWorkerRequest,
    registerMermaidPageLifecycle,
    scheduleMermaidTimer,
    spawnMermaidWorker,
    supportsMermaidWorker,
    terminateMermaidWorker,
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

function makeRw01Request(reqId, payload) {
    const body = payload instanceof Uint8Array ? payload : new Uint8Array(payload);
    const out = new Uint8Array(RW01_HEADER_BYTES + body.byteLength);
    const dv = new DataView(out.buffer);
    out[0] = 0x52; out[1] = 0x57; out[2] = 0x30; out[3] = 0x31;
    out[4] = 1; out[5] = RW01_KIND_REQUEST;
    dv.setUint16(6, 0, true);
    dv.setUint32(8, reqId >>> 0, true);
    dv.setUint32(12, body.byteLength >>> 0, true);
    out.set(body, RW01_HEADER_BYTES);
    return out;
}

function parseRw01Reply(frame) {
    const bytes = frame instanceof Uint8Array ? frame : new Uint8Array(frame);
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const len = dv.getUint32(12, true);
    return {
        magic: String.fromCharCode(bytes[0], bytes[1], bytes[2], bytes[3]),
        version: bytes[4],
        kind: bytes[5],
        reserved: dv.getUint16(6, true),
        requestId: dv.getUint32(8, true),
        payload: bytes.subarray(RW01_HEADER_BYTES, RW01_HEADER_BYTES + len),
    };
}

function createWorkerHarness(instantiateImpl) {
    const posted = [];
    const sandbox = {
        Uint8Array,
        ArrayBuffer,
        DataView,
        Error,
        WebAssembly: {
            Memory: WebAssembly.Memory,
            instantiate: instantiateImpl,
        },
        self: {
            onmessage: null,
            postMessage(msg, transfer) {
                posted.push({ msg, transfer });
            },
        },
    };
    vm.runInNewContext(buildMermaidWorkerScript(), sandbox);
    return {
        posted,
        async dispatch(data) {
            await sandbox.self.onmessage({ data });
        },
    };
}

test('mermaid worker constants enforce 256 KiB input, 2 MiB output, and 500 ms deadline', () => {
    assert.equal(MERMAID_MAX_INPUT_BYTES, 256 * 1024);
    assert.equal(MERMAID_MAX_OUTPUT_BYTES, 2 * 1024 * 1024);
    assert.equal(MERMAID_REQUEST_DEADLINE_MS, 500);
    assert.ok(typeof nowMermaidMs() === 'number' && nowMermaidMs() > 0);
});

test('worker script instantiates zero-import wasm, balances alloc/dealloc, and handles NEED_MEASURES -> SUPPLY_AND_RENDER', async () => {
    const memory = new WebAssembly.Memory({ initial: 64 });
    let nextPtr = 4096;
    const liveAllocs = new Map();
    let lastOutPtr = 0;
    let seenImports = null;
    let calls = 0;

    const harness = createWorkerHarness(async (_mod, imports) => {
        seenImports = imports;
        return {
            instance: {
                exports: {
                    memory,
                    alloc(len) {
                        const p = nextPtr;
                        nextPtr += Math.max(8, (len + 7) & ~7);
                        liveAllocs.set(p, len);
                        return p;
                    },
                    dealloc(ptr, len) {
                        assert.equal(liveAllocs.get(ptr), len);
                        liveAllocs.delete(ptr);
                    },
                    out_ptr() {
                        return lastOutPtr;
                    },
                    handle_request(ptr, len) {
                        calls += 1;
                        const view = new Uint8Array(memory.buffer);
                        const op = view[ptr];
                        assert.ok(len >= 1);
                        lastOutPtr = 64;
                        if (op === 1) {
                            // REPLY_NEED_MEASURES (tag=2)
                            const reply = new Uint8Array([2, 1, 0, 0, 0]);
                            view.set(reply, lastOutPtr);
                            return reply.byteLength;
                        }
                        if (op === 2) {
                            // REPLY_SCENE (tag=1)
                            const reply = new Uint8Array([1, 0x4d, 0x44, 0x30, 0x31]);
                            view.set(reply, lastOutPtr);
                            return reply.byteLength;
                        }
                        return 0;
                    },
                },
            },
        };
    });

    await harness.dispatch({ kind: 'init', module: {} });
    assert.deepEqual(Object.keys(seenImports), []);
    assert.equal(harness.posted[0].msg.kind, 'ready');

    // Round 1: OP_RENDER_SCENE -> REPLY_NEED_MEASURES
    const req1 = makeRw01Request(7, new Uint8Array([1, 0xaa, 0xbb]));
    await harness.dispatch({ kind: 'req', frame: req1.buffer });
    assert.equal(liveAllocs.size, 0);
    const r1 = parseRw01Reply(harness.posted[1].msg.frame);
    assert.equal(r1.magic, 'RW01');
    assert.equal(r1.kind, RW01_KIND_REPLY_OK);
    assert.equal(r1.requestId, 7);
    assert.deepEqual([...r1.payload], [2, 1, 0, 0, 0]);
    assert.equal(harness.posted[1].transfer.length, 1);

    // Round 2: OP_SUPPLY_AND_RENDER -> REPLY_SCENE
    const req2 = makeRw01Request(8, new Uint8Array([2, 0xcc]));
    await harness.dispatch({ kind: 'req', frame: req2.buffer });
    assert.equal(liveAllocs.size, 0);
    assert.equal(calls, 2);
    const r2 = parseRw01Reply(harness.posted[2].msg.frame);
    assert.equal(r2.kind, RW01_KIND_REPLY_OK);
    assert.equal(r2.requestId, 8);
    assert.deepEqual([...r2.payload], [1, 0x4d, 0x44, 0x30, 0x31]);
});

test('worker script enforces 256 KiB input cap, 2 MiB output cap, and poisons cleanly on Wasm trap', async () => {
    const memory = new WebAssembly.Memory({ initial: 64 });
    let mode = 'normal';

    const harness = createWorkerHarness(async () => ({
        instance: {
            exports: {
                memory,
                alloc() { return 4096; },
                dealloc() {},
                out_ptr() { return 64; },
                handle_request() {
                    if (mode === 'oversize_out') return MERMAID_MAX_OUTPUT_BYTES + 1;
                    if (mode === 'trap') throw new Error('unreachable');
                    new Uint8Array(memory.buffer).set([5], 64);
                    return 1;
                },
            },
        },
    }));

    await harness.dispatch({ kind: 'init', module: {} });
    assert.equal(harness.posted[0].msg.kind, 'ready');

    // Input > 256 KiB -> non-fatal ERR_REJECTED.
    const bigIn = makeRw01Request(10, new Uint8Array(MERMAID_MAX_INPUT_BYTES + 1));
    await harness.dispatch({ kind: 'req', frame: bigIn.buffer });
    const rBigIn = parseRw01Reply(harness.posted[1].msg.frame);
    assert.equal(rBigIn.kind, RW01_KIND_REPLY_ERR);
    assert.equal(rBigIn.requestId, 10);
    assert.deepEqual([...rBigIn.payload], [WORKER_ERR_REJECTED]);
    assert.equal(harness.posted[1].msg.fatal, false);

    // Output > 2 MiB -> non-fatal ERR_REJECTED.
    mode = 'oversize_out';
    const reqOut = makeRw01Request(11, new Uint8Array([1]));
    await harness.dispatch({ kind: 'req', frame: reqOut.buffer });
    const rBigOut = parseRw01Reply(harness.posted[2].msg.frame);
    assert.equal(rBigOut.kind, RW01_KIND_REPLY_ERR);
    assert.deepEqual([...rBigOut.payload], [WORKER_ERR_REJECTED]);
    assert.equal(harness.posted[2].msg.fatal, false);

    // Wasm trap -> fatal ERR_TRAPPED and subsequent request also fails fatally while poisoned.
    mode = 'trap';
    const reqTrap = makeRw01Request(12, new Uint8Array([1]));
    await harness.dispatch({ kind: 'req', frame: reqTrap.buffer });
    const rTrap = parseRw01Reply(harness.posted[3].msg.frame);
    assert.equal(rTrap.kind, RW01_KIND_REPLY_ERR);
    assert.deepEqual([...rTrap.payload], [WORKER_ERR_TRAPPED]);
    assert.equal(harness.posted[3].msg.fatal, true);

    mode = 'normal';
    const reqAfter = makeRw01Request(13, new Uint8Array([1]));
    await harness.dispatch({ kind: 'req', frame: reqAfter.buffer });
    const rAfter = parseRw01Reply(harness.posted[4].msg.frame);
    assert.equal(rAfter.kind, RW01_KIND_REPLY_ERR);
    assert.deepEqual([...rAfter.payload], [WORKER_ERR_TRAPPED]);
    assert.equal(harness.posted[4].msg.fatal, true);
});

test('spawnMermaidWorker revokes Blob URL, handles CSP Worker rejection, and pagehide/pageshow wire cleanly', async () => {
    const createdUrls = [];
    const revokedUrls = [];
    const workers = [];
    const listeners = new Map();

    class FakeWorker {
        constructor(url) {
            this.url = url;
            this.terminated = false;
            this.messages = [];
            this.onmessage = null;
            this.onerror = null;
            this.onmessageerror = null;
            workers.push(this);
        }
        postMessage(msg, transfer) {
            this.messages.push({ msg, transfer });
        }
        terminate() {
            this.terminated = true;
        }
    }

    await withGlobals({
        Worker: FakeWorker,
        Blob: class FakeBlob {
            constructor(parts, opts) {
                this.parts = parts;
                this.type = opts?.type;
            }
        },
        URL: {
            createObjectURL() {
                const u = `blob:mermaid-${createdUrls.length + 1}`;
                createdUrls.push(u);
                return u;
            },
            revokeObjectURL(u) {
                revokedUrls.push(u);
            },
        },
        addEventListener(type, fn) {
            listeners.set(type, fn);
        },
    }, async () => {
        assert.equal(supportsMermaidWorker(), true);

        let readyCount = 0;
        let replyCount = 0;
        let errorCount = 0;
        const handle = spawnMermaidWorker(
            { fakeModule: true },
            () => { readyCount += 1; },
            () => { assert.fail('unexpected init_err'); },
            () => { replyCount += 1; },
            () => { errorCount += 1; },
        );
        assert.ok(handle);
        assert.equal(createdUrls.length, 1);
        assert.equal(workers.length, 1);

        // Ready revokes Blob URL once and forwards transfers.
        workers[0].onmessage({ data: { kind: 'ready' } });
        assert.equal(readyCount, 1);
        assert.deepEqual(revokedUrls, ['blob:mermaid-1']);

        assert.equal(postMermaidWorkerRequest(handle, makeRw01Request(1, [1])), true);
        assert.equal(workers[0].messages.length, 2);
        assert.equal(workers[0].messages[1].transfer.length, 1);

        // Normal reply forwards to onReply.
        const okFrame = makeRw01Request(1, [5]);
        okFrame[5] = RW01_KIND_REPLY_OK;
        workers[0].onmessage({ data: { kind: 'res', frame: okFrame.buffer, fatal: false } });
        assert.equal(replyCount, 1);

        // Oversized transport reply (> 16 + 2 MiB) terminates Worker and fires onError.
        const tooBig = new ArrayBuffer(RW01_HEADER_BYTES + MERMAID_MAX_OUTPUT_BYTES + 1);
        workers[0].onmessage({ data: { kind: 'res', frame: tooBig, fatal: false } });
        assert.equal(errorCount, 1);
        assert.equal(workers[0].terminated, true);

        // Synchronous pagehide/pageshow callbacks fire deterministically.
        let hides = 0;
        let shows = 0;
        registerMermaidPageLifecycle(() => { hides += 1; }, () => { shows += 1; });
        listeners.get('pagehide')();
        listeners.get('pageshow')();
        assert.equal(hides, 1);
        assert.equal(shows, 1);
    });

    // CSP blocking `new Worker()` revokes Blob URL cleanly and triggers onInitErr.
    const cspRevoked = [];
    let initErrs = 0;
    await withGlobals({
        Worker: class BlockedWorker {
            constructor() { throw new Error('CSP blocked Worker'); }
        },
        Blob: class FakeBlob {},
        URL: {
            createObjectURL() { return 'blob:csp-1'; },
            revokeObjectURL(u) { cspRevoked.push(u); },
        },
    }, async () => {
        const h = spawnMermaidWorker(
            { fakeModule: true },
            () => { assert.fail('must not succeed under CSP'); },
            () => { initErrs += 1; },
            () => {},
            () => {},
        );
        assert.equal(h, null);
        assert.equal(initErrs, 1);
        assert.deepEqual(cspRevoked, ['blob:csp-1']);
    });

    // Timer schedule/cancel smoke check.
    let fired = false;
    const t = scheduleMermaidTimer(50, () => { fired = true; });
    assert.ok(t >= 1);
    cancelMermaidTimer(t);
    await new Promise((r) => setTimeout(r, 70));
    assert.equal(fired, false);

    // terminateMermaidWorker is idempotent and revokes URL if terminated before ready.
    const preReadyRevoked = [];
    let termCount = 0;
    const h2 = {
        worker: { terminate() { termCount += 1; } },
        url: 'blob:pre-ready',
        revoked: false,
        terminated: false,
    };
    await withGlobals({
        URL: { revokeObjectURL(u) { preReadyRevoked.push(u); } },
    }, async () => {
        terminateMermaidWorker(h2);
        terminateMermaidWorker(h2);
        assert.equal(termCount, 1);
        assert.deepEqual(preReadyRevoked, ['blob:pre-ready']);
    });
});