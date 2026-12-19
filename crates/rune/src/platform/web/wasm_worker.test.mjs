import assert from 'node:assert/strict';
import test from 'node:test';
import {
    RW_ABI_EXPORT,
    RW_ABI_VERSION,
    WIRE_HEADER_BYTES,
    WIRE_KIND_REPLY_ERR,
    WIRE_KIND_REPLY_OK,
    WIRE_KIND_REQUEST,
    abortFetchHandle,
    buildWorkerScript,
    cancelTimer,
    decodeWireFrame,
    encodeWireFrame,
    fetchWasmModule,
    isValidExportName,
    isValidWasmBytes,
    postWorkerRequest,
    scheduleTimer,
    spawnWorker,
    terminateWorkerHandle,
} from './wasm_worker.js';

async function withGlobals(overrides, fn) {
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
    try {
        return await fn();
    } finally {
        for (const [key, desc] of saved.entries()) {
            if (desc === undefined) delete globalThis[key];
            else Object.defineProperty(globalThis, key, desc);
        }
    }
}

// Hand-assembled valid zero-import WebAssembly module:
// - exports memory (1 page), alloc_input(len) -> 16, run(len) -> len (XORs each byte with 0x20),
//   out_ptr() -> 16.
// - If input[0] === 0xff, executes `unreachable` to simulate a guest trap.
// - If input[0] === 0xfe, returns 999999 to simulate an output-cap violation.
function buildEchoXorWasm() {
    // Minimal WAT equivalent compiled to standard wasm binary sections:
    // (module
    //   (memory (export "memory") 1)
    //   (func (export "alloc_input") (param i32) (result i32) (i32.const 16))
    //   (func (export "out_ptr") (result i32) (i32.const 16))
    //   (func (export "run") (param $len i32) (result i32)
    //     (local $i i32)
    //     (if (i32.gt_u (local.get $len) (i32.const 0))
    //       (then
    //         (if (i32.eq (i32.load8_u (i32.const 16)) (i32.const 0xff))
    //           (then (unreachable)))
    //         (if (i32.eq (i32.load8_u (i32.const 16)) (i32.const 0xfe))
    //           (then (return (i32.const 4096))))))
    //     (block $done
    //       (loop $lp
    //         (br_if $done (i32.ge_u (local.get $i) (local.get $len)))
    //         (i32.store8
    //           (i32.add (i32.const 16) (local.get $i))
    //           (i32.xor (i32.load8_u (i32.add (i32.const 16) (local.get $i))) (i32.const 0x20)))
    //         (local.set $i (i32.add (local.get $i) (i32.const 1)))
    //         (br $lp)))
    //     (local.get $len)))
    const leb = (n) => {
        const out = [];
        let v = n >>> 0;
        do {
            let b = v & 0x7f;
            v >>>= 7;
            if (v !== 0) b |= 0x80;
            out.push(b);
        } while (v !== 0);
        return out;
    };
    const str = (s) => [s.length, ...[...s].map((c) => c.charCodeAt(0))];
    const sec = (id, body) => [id, ...leb(body.length), ...body];

    const typeSec = sec(1, [
        2, // 2 types
        0x60, 1, 0x7f, 1, 0x7f, // type 0: (i32) -> i32
        0x60, 0, 1, 0x7f,       // type 1: () -> i32
    ]);
    const funcSec = sec(3, [3, 0, 1, 0]); // alloc_input:0, out_ptr:1, run:0
    const memSec = sec(5, [1, 0x00, 1]);  // 1 memory, min 1 page
    const expSec = sec(7, [
        4,
        ...str('memory'), 0x02, 0,
        ...str('alloc_input'), 0x00, 0,
        ...str('out_ptr'), 0x00, 1,
        ...str('run'), 0x00, 2,
    ]);

    const bodyAlloc = [0, 0x41, 16, 0x0b];
    const bodyOutPtr = [0, 0x41, 16, 0x0b];
    const bodyRun = [
        1, 1, 0x7f, // 1 local: i32 ($i)
        // if len > 0
        0x20, 0, 0x41, 0, 0x4b, 0x04, 0x40,
            // if mem[16] == 0xff -> unreachable
            0x41, 16, 0x2d, 0, 0, 0x41, ...leb(0xff), 0x46, 0x04, 0x40,
                0x00,
            0x0b,
            // if mem[16] == 0xfe -> return 4096
            0x41, 16, 0x2d, 0, 0, 0x41, ...leb(0xfe), 0x46, 0x04, 0x40,
                0x41, ...leb(4096), 0x0f,
            0x0b,
        0x0b,
        // block $done { loop $lp { ... } }
        0x02, 0x40,
            0x03, 0x40,
                0x20, 1, 0x20, 0, 0x4f, 0x0d, 1, // br_if $done ($i >= $len)
                0x41, 16, 0x20, 1, 0x6a,         // addr = 16 + $i
                0x41, 16, 0x20, 1, 0x6a, 0x2d, 0, 0, // load8_u(16 + $i)
                0x41, 0x20, 0x73,                // xor 0x20
                0x3a, 0, 0,                      // store8
                0x20, 1, 0x41, 1, 0x6a, 0x21, 1, // $i = $i + 1
                0x0c, 0,                         // br $lp
            0x0b,
        0x0b,
        0x20, 0, // return $len
        0x0b,
    ];
    const fnEntry = (b) => [...leb(b.length), ...b];
    const codeSec = sec(10, [3, ...fnEntry(bodyAlloc), ...fnEntry(bodyOutPtr), ...fnEntry(bodyRun)]);

    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        ...typeSec, ...funcSec, ...memSec, ...expSec, ...codeSec,
    ]);
}

test('wire frame encode/decode round-trip and validation in JS', () => {
    const req = encodeWireFrame(WIRE_KIND_REQUEST, 11, new Uint8Array([1, 2, 3, 4]));
    assert.equal(req.byteLength, WIRE_HEADER_BYTES + 4);
    const dec = decodeWireFrame(req, 16);
    assert.equal(dec.ok, true);
    assert.equal(dec.kind, WIRE_KIND_REQUEST);
    assert.equal(dec.requestId, 11);
    assert.deepEqual([...dec.payload], [1, 2, 3, 4]);

    // Rejects zero request id, bad magic, oversized payload, length mismatch.
    assert.throws(() => encodeWireFrame(WIRE_KIND_REQUEST, 0, new Uint8Array([1])), RangeError);
    assert.equal(decodeWireFrame(new Uint8Array(8), 16).error, 'too_short');
    const badMagic = req.slice();
    badMagic[0] = 0;
    assert.equal(decodeWireFrame(badMagic, 16).error, 'bad_magic');
    assert.equal(decodeWireFrame(req, 3).error, 'payload_too_large');
    assert.equal(decodeWireFrame(req.subarray(0, req.byteLength - 1), 16).error, 'length_mismatch');
});

test('buildWorkerScript validates export names against injection and invalid identifiers', () => {
    assert.equal(isValidExportName('alloc_input'), true);
    assert.equal(isValidExportName('$run_1'), true);
    assert.equal(isValidExportName('1bad'), false);
    assert.equal(isValidExportName('run; globalThis.pwn = 1'), false);

    assert.throws(() => buildWorkerScript({
        alloc: 'alloc_input',
        call: 'run(); evil()',
        outPtr: 'out_ptr',
        memory: 'memory',
        maxInputBytes: 64,
        maxOutputBytes: 64,
    }));
});

test('generated worker script executes real WebAssembly module over RW01 binary frames', async () => {
    const wasm = buildEchoXorWasm();
    assert.equal(isValidWasmBytes(wasm, 4096), true);

    const script = buildWorkerScript({
        alloc: 'alloc_input',
        call: 'run',
        outPtr: 'out_ptr',
        memory: 'memory',
        maxInputBytes: 64,
        maxOutputBytes: 64,
    });

    const posted = [];
    const fakeSelf = {
        onmessage: null,
        postMessage(msg, transfer) {
            posted.push({ msg, transfer });
        },
    };
    const initWorker = new Function('self', script);
    initWorker(fakeSelf);
    assert.equal(typeof fakeSelf.onmessage, 'function');

    // 1. Instantiate wasm inside worker.
    await fakeSelf.onmessage({ data: { kind: 'init', wasm: wasm.slice().buffer } });
    assert.deepEqual(posted.shift().msg, { kind: 'ready' });

    // 2. Valid request executes guest, XORs ASCII case, returns transferable RW01 ReplyOk.
    const req1 = encodeWireFrame(WIRE_KIND_REQUEST, 1, new TextEncoder().encode('AbC'));
    await fakeSelf.onmessage({ data: { kind: 'req', frame: req1.buffer } });
    const res1 = posted.shift();
    assert.equal(res1.msg.kind, 'res');
    assert.ok(res1.msg.frame instanceof ArrayBuffer);
    assert.equal(res1.transfer[0], res1.msg.frame);
    const dec1 = decodeWireFrame(new Uint8Array(res1.msg.frame), 64);
    assert.equal(dec1.ok, true);
    assert.equal(dec1.kind, WIRE_KIND_REPLY_OK);
    assert.equal(dec1.requestId, 1);
    assert.equal(new TextDecoder().decode(dec1.payload), 'aBc');

    // 3. Output exceeding maxOutputBytes (4096 > 64) returns non-fatal ReplyErr.
    const reqBigOut = encodeWireFrame(WIRE_KIND_REQUEST, 2, new Uint8Array([0xfe]));
    await fakeSelf.onmessage({ data: { kind: 'req', frame: reqBigOut.buffer } });
    const resBigOut = posted.shift();
    assert.equal(Boolean(resBigOut.msg.fatal), false);
    const decBigOut = decodeWireFrame(new Uint8Array(resBigOut.msg.frame), 64);
    assert.equal(decBigOut.ok, true);
    assert.equal(decBigOut.kind, WIRE_KIND_REPLY_ERR);
    assert.equal(decBigOut.requestId, 2);

    // 4. Guest trap returns fatal ReplyErr and invalidates instance so subsequent calls also signal fatal.
    const reqTrap = encodeWireFrame(WIRE_KIND_REQUEST, 3, new Uint8Array([0xff]));
    await fakeSelf.onmessage({ data: { kind: 'req', frame: reqTrap.buffer } });
    const resTrap = posted.shift();
    assert.equal(resTrap.msg.fatal, true);
    const decTrap = decodeWireFrame(new Uint8Array(resTrap.msg.frame), 64);
    assert.equal(decTrap.kind, WIRE_KIND_REPLY_ERR);
    assert.equal(decTrap.requestId, 3);

    const reqAfterTrap = encodeWireFrame(WIRE_KIND_REQUEST, 4, new TextEncoder().encode('ok'));
    await fakeSelf.onmessage({ data: { kind: 'req', frame: reqAfterTrap.buffer } });
    const resAfterTrap = posted.shift();
    assert.equal(resAfterTrap.msg.fatal, true);
    const decAfterTrap = decodeWireFrame(new Uint8Array(resAfterTrap.msg.frame), 64);
    assert.equal(decAfterTrap.kind, WIRE_KIND_REPLY_ERR);
    assert.equal(decAfterTrap.requestId, 4);

    // 5. Missing required export emits invalid_module (missing_exports).
    const emptyWasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
    await fakeSelf.onmessage({ data: { kind: 'init', wasm: emptyWasm.buffer } });
    assert.deepEqual(posted.shift().msg, { kind: 'invalid_module', reason: 'missing_exports' });
});

test('spawnWorker creates and revokes Blob URL cleanly on terminate and failure', async () => {
    const wasm = buildEchoXorWasm();
    const createdUrls = [];
    const revokedUrls = [];
    const workers = [];

    class FakeWorker {
        constructor(url) {
            this.url = url;
            this.messages = [];
            this.terminated = false;
            this.onmessage = null;
            this.onerror = null;
            workers.push(this);
        }
        postMessage(msg, transfer) {
            this.messages.push({ msg, transfer });
        }
        terminate() {
            this.terminated = true;
        }
    }

    const fakeUrl = {
        createObjectURL(blob) {
            const url = `blob:rune-test/${createdUrls.length + 1}`;
            createdUrls.push({ url, blob });
            return url;
        },
        revokeObjectURL(url) {
            revokedUrls.push(url);
        },
    };

    await withGlobals({ Worker: FakeWorker, URL: fakeUrl }, async () => {
        let readyCount = 0;
        let errCount = 0;
        const replies = [];
        const handle = spawnWorker(
            wasm,
            'alloc_input',
            'run',
            'out_ptr',
            'memory',
            64,
            64,
            () => { readyCount += 1; },
            () => {},
            (bytes, fatal) => { replies.push({ bytes, fatal }); },
            () => { errCount += 1; },
        );
        assert.ok(handle);
        assert.equal(createdUrls.length, 1);
        assert.equal(workers.length, 1);
        assert.equal(workers[0].messages[0].msg.kind, 'init');
        assert.equal(workers[0].messages[0].transfer[0], workers[0].messages[0].msg.wasm);

        workers[0].onmessage({ data: { kind: 'ready' } });
        assert.equal(readyCount, 1);

        const reqFrame = encodeWireFrame(WIRE_KIND_REQUEST, 5, new Uint8Array([9, 8]));
        assert.equal(postWorkerRequest(handle, reqFrame), true);
        assert.equal(workers[0].messages[1].msg.kind, 'req');
        assert.equal(workers[0].messages[1].transfer[0], workers[0].messages[1].msg.frame);

        const repFrame = encodeWireFrame(WIRE_KIND_REPLY_OK, 5, new Uint8Array([7]));
        workers[0].onmessage({ data: { kind: 'res', frame: repFrame.buffer } });
        assert.equal(replies.length, 1);
        assert.equal(replies[0].fatal, false);
        assert.equal(decodeWireFrame(replies[0].bytes, 64).requestId, 5);

        const fatalFrame = encodeWireFrame(WIRE_KIND_REPLY_ERR, 6, new Uint8Array(0));
        workers[0].onmessage({ data: { kind: 'res', frame: fatalFrame.buffer, fatal: true } });
        assert.equal(replies.length, 2);
        assert.equal(replies[1].fatal, true);
        assert.equal(decodeWireFrame(replies[1].bytes, 64).requestId, 6);

        // Terminate is idempotent, detaches listeners, terminates Worker, and revokes Blob URL once.
        terminateWorkerHandle(handle);
        terminateWorkerHandle(handle);
        assert.equal(workers[0].terminated, true);
        assert.equal(workers[0].onmessage, null);
        assert.equal(workers[0].onerror, null);
        assert.deepEqual(revokedUrls, ['blob:rune-test/1']);
        assert.equal(postWorkerRequest(handle, reqFrame), false);
        assert.equal(errCount, 0);

        // If postMessage throws during init, Blob URL is revoked immediately and worker terminated.
        class ThrowingWorker extends FakeWorker {
            postMessage() { throw new Error('transfer failed'); }
        }
        await withGlobals({ Worker: ThrowingWorker }, () => {
            const failed = spawnWorker(wasm, 'alloc_input', 'run', 'out_ptr', 'memory', 64, 64);
            assert.equal(failed, null);
            assert.equal(workers[1].terminated, true);
            assert.deepEqual(revokedUrls, ['blob:rune-test/1', 'blob:rune-test/2']);
        });
    });
});

test('fetchWasmModule enforces HTML rejection, byte caps, \\0asm magic, and abort cleanup', async () => {
    const validWasm = buildEchoXorWasm();

    // 1. Valid streaming wasm fetch succeeds.
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm', 'content-length': String(validWasm.byteLength) }),
            body: new ReadableStream({
                start(ctrl) {
                    ctrl.enqueue(validWasm.subarray(0, 12));
                    ctrl.enqueue(validWasm.subarray(12));
                    ctrl.close();
                },
            }),
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('mod.wasm', 4096, 5000, (b) => { got = b; });
        await h.promise;
        assert.ok(got instanceof Uint8Array);
        assert.deepEqual([...got], [...validWasm]);
    });

    // 2. HTML SPA fallback is rejected even with HTTP 200.
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'text/html; charset=utf-8' }),
            body: null,
            async arrayBuffer() { return validWasm.slice().buffer; },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('mod.wasm', 4096, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(got, null);
    });

    // 3a. Oversized Content-Length rejects before reading body or buffering ArrayBuffer.
    let bodyCancelledOnHeader = false;
    let bodyReadCalled = false;
    let arrayBufferCalled = false;
    let abortedOnHeader = false;
    await withGlobals({
        fetch: async (_url, init) => {
            init.signal.addEventListener('abort', () => { abortedOnHeader = true; });
            return {
                ok: true,
                headers: new Headers({ 'content-type': 'application/wasm', 'content-length': '99999999' }),
                body: {
                    cancel() { bodyCancelledOnHeader = true; return Promise.resolve(); },
                    getReader() { bodyReadCalled = true; throw new Error('must not read body'); },
                },
                async arrayBuffer() { arrayBufferCalled = true; throw new Error('must not buffer'); },
            };
        },
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('huge.wasm', 1024, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(got, null);
        assert.equal(bodyReadCalled, false);
        assert.equal(arrayBufferCalled, false);
        assert.equal(bodyCancelledOnHeader, true);
        assert.equal(abortedOnHeader, true);
    });

    // 3b. Streaming chunk overflow cancels reader BEFORE invoking onDone(null).
    let readerCancelled = false;
    let cancelledBeforeDone = false;
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            body: {
                getReader() {
                    let sent = 0;
                    return {
                        async read() {
                            sent += 1;
                            if (sent <= 3) return { done: false, value: new Uint8Array(10) };
                            return { done: true, value: undefined };
                        },
                        async cancel() { readerCancelled = true; },
                        releaseLock() {},
                    };
                },
            },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('mod.wasm', 16, 5000, (b) => {
            got = b;
            cancelledBeforeDone = readerCancelled;
        });
        await h.promise;
        assert.equal(got, null);
        assert.equal(readerCancelled, true);
        assert.equal(cancelledBeforeDone, true);
    });

    // 3c. Non-streaming blob() fallback checks blob.size BEFORE allocating ArrayBuffer.
    let smallBlobArrayBufferCalled = false;
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            body: null,
            async blob() {
                return {
                    size: validWasm.byteLength,
                    async arrayBuffer() {
                        smallBlobArrayBufferCalled = true;
                        return validWasm.slice().buffer;
                    },
                };
            },
            async arrayBuffer() { throw new Error('must prefer blob() over response.arrayBuffer()'); },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('blob-ok.wasm', 4096, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(smallBlobArrayBufferCalled, true);
        assert.ok(got instanceof Uint8Array);
        assert.deepEqual([...got], [...validWasm]);
        assert.equal(h.error, null);
    });

    let bigBlobArrayBufferCalled = false;
    let bigRespArrayBufferCalled = false;
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm' }),
            body: null,
            async blob() {
                return {
                    size: 32,
                    async arrayBuffer() {
                        bigBlobArrayBufferCalled = true;
                        throw new Error('must not allocate ArrayBuffer for oversized blob');
                    },
                };
            },
            async arrayBuffer() {
                bigRespArrayBufferCalled = true;
                throw new Error('must not buffer response directly');
            },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('blob-huge.wasm', 16, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(got, null);
        assert.equal(bigBlobArrayBufferCalled, false);
        assert.equal(bigRespArrayBufferCalled, false);
        assert.match(h.error?.message ?? '', /exceeds max_wasm_bytes/);
    });

    // 3d. Non-streaming response without body.getReader, blob(), or Content-Length fails closed.
    let unboundedArrayBufferCalled = false;
    let unboundedAborted = false;
    await withGlobals({
        fetch: async (_url, init) => {
            init.signal.addEventListener('abort', () => { unboundedAborted = true; });
            return {
                ok: true,
                headers: new Headers({ 'content-type': 'application/wasm' }),
                body: null,
                async arrayBuffer() {
                    unboundedArrayBufferCalled = true;
                    throw new Error('must not buffer unbounded response');
                },
            };
        },
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('unbounded.wasm', 16, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(got, null);
        assert.equal(unboundedArrayBufferCalled, false);
        assert.equal(unboundedAborted, true);
        assert.match(h.error?.message ?? '', /unbounded non-streaming/);
    });

    // 3e. Non-streaming response with valid Content-Length <= cap still rejects oversized buffer.
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm', 'content-length': '16' }),
            body: null,
            async arrayBuffer() {
                const oversized = new Uint8Array(32);
                oversized.set([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00]);
                return oversized.buffer;
            },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('lying-length.wasm', 16, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(got, null);
        assert.match(h.error?.message ?? '', /exceeds max_wasm_bytes/);
    });

    // 4. Non-wasm bytes rejected.
    let badMagicRead = false;
    await withGlobals({
        fetch: async () => ({
            ok: true,
            headers: new Headers({ 'content-type': 'application/octet-stream', 'content-length': '8' }),
            body: null,
            async arrayBuffer() {
                badMagicRead = true;
                return new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]).buffer;
            },
        }),
    }, async () => {
        let got = undefined;
        const h = fetchWasmModule('mod.wasm', 4096, 5000, (b) => { got = b; });
        await h.promise;
        assert.equal(badMagicRead, true);
        assert.equal(got, null);
    });

    // 5. Explicit abort prevents onDone callback and signals AbortController.
    let signalAborted = false;
    await withGlobals({
        fetch: (_url, init) => new Promise((_resolve, reject) => {
            init.signal.addEventListener('abort', () => {
                signalAborted = true;
                reject(new Error('aborted'));
            });
        }),
    }, async () => {
        let called = false;
        const h = fetchWasmModule('slow.wasm', 4096, 5000, () => { called = true; });
        abortFetchHandle(h);
        await h.promise;
        assert.equal(signalAborted, true);
        assert.equal(called, false);
    });

    // 6. scheduleTimer and cancelTimer clean up timers without firing cancelled callbacks.
    let fired = false;
    const tid = scheduleTimer(50, () => { fired = true; });
    assert.ok(tid >= 0);
    cancelTimer(tid);
    await new Promise((r) => setTimeout(r, 70));
    assert.equal(fired, false);
});

test('fetchWasmModule forwards bounded short and bad-magic payloads only when pinned', async () => {
    const validWasm = buildEchoXorWasm();
    const streamResp = (bytes) => ({
        ok: true,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        body: new ReadableStream({
            start(ctrl) {
                if (bytes.byteLength > 0) ctrl.enqueue(bytes);
                ctrl.close();
            },
        }),
    });
    const blobResp = (bytes) => ({
        ok: true,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        body: null,
        async blob() {
            return {
                size: bytes.byteLength,
                async arrayBuffer() { return bytes.slice().buffer; },
            };
        },
    });
    const arrayBufferResp = (bytes) => ({
        ok: true,
        headers: new Headers({
            'content-type': 'application/wasm',
            'content-length': String(bytes.byteLength),
        }),
        body: null,
        async arrayBuffer() { return bytes.slice().buffer; },
    });
    const runFetch = async (makeResp, maxBytes, pinned) => {
        let got = undefined;
        let error = null;
        await withGlobals({ fetch: async (url, init) => makeResp(url, init) }, async () => {
            const h = pinned === undefined
                ? fetchWasmModule('mod.wasm', maxBytes, 5000, (b) => { got = b; })
                : fetchWasmModule('mod.wasm', maxBytes, 5000, (b) => { got = b; }, pinned);
            await h.promise;
            error = h.error;
        });
        return { got, error };
    };

    const shortPayloads = [new Uint8Array(0), new Uint8Array([0x00, 0x61, 0x73, 0x6d])];
    const badMagicPayloads = [
        new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
        new TextEncoder().encode('<!doctype html>'),
    ];
    for (const payload of [...shortPayloads, ...badMagicPayloads]) {
        for (const make of [streamResp, blobResp, arrayBufferResp]) {
            const unpinned = await runFetch(() => make(payload), 64, false);
            assert.equal(unpinned.got, null);
            const defaulted = await runFetch(() => make(payload), 64, undefined);
            assert.equal(defaulted.got, null);
            const pinned = await runFetch(() => make(payload), 64, true);
            assert.ok(pinned.got instanceof Uint8Array);
            assert.deepEqual([...pinned.got], [...payload]);
            assert.equal(pinned.error, null);
        }
    }

    // Valid wasm succeeds, while HTML-MIME and non-OK responses still return null when pinned.
    const ok = await runFetch(() => streamResp(validWasm), 4096, true);
    assert.ok(ok.got instanceof Uint8Array);
    assert.deepEqual([...ok.got], [...validWasm]);
    const htmlMime = await runFetch(() => ({
        ok: true,
        headers: new Headers({ 'content-type': 'text/html; charset=utf-8' }),
        body: null,
        async arrayBuffer() { return validWasm.slice().buffer; },
    }), 4096, true);
    assert.equal(htmlMime.got, null);
    const notFound = await runFetch(() => ({
        ok: false,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        body: null,
    }), 4096, true);
    assert.equal(notFound.got, null);

    // Oversized (> maxBytes) responses still abort without buffering when pinned.
    let headerRead = false;
    let headerAborted = false;
    const overHeader = await runFetch((_url, init) => {
        init.signal.addEventListener('abort', () => { headerAborted = true; });
        return {
            ok: true,
            headers: new Headers({ 'content-type': 'application/wasm', 'content-length': '99999999' }),
            body: {
                cancel() { return Promise.resolve(); },
                getReader() { headerRead = true; throw new Error('must not read body'); },
            },
        };
    }, 16, true);
    assert.equal(overHeader.got, null);
    assert.equal(headerRead, false);
    assert.equal(headerAborted, true);
    assert.match(overHeader.error?.message ?? '', /exceeds max_wasm_bytes/);

    let streamCancelled = false;
    const overStream = await runFetch(() => ({
        ok: true,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        body: {
            getReader() {
                let sent = 0;
                return {
                    async read() {
                        sent += 1;
                        return sent <= 3
                            ? { done: false, value: new Uint8Array(10) }
                            : { done: true, value: undefined };
                    },
                    async cancel() { streamCancelled = true; },
                    releaseLock() {},
                };
            },
        },
    }), 16, true);
    assert.equal(overStream.got, null);
    assert.equal(streamCancelled, true);
    assert.match(overStream.error?.message ?? '', /exceeds max_wasm_bytes/);

    let blobRead = false;
    const overBlob = await runFetch(() => ({
        ok: true,
        headers: new Headers({ 'content-type': 'application/wasm' }),
        body: null,
        async blob() {
            return {
                size: 32,
                async arrayBuffer() {
                    blobRead = true;
                    throw new Error('must not buffer oversized blob');
                },
            };
        },
    }), 16, true);
    assert.equal(overBlob.got, null);
    assert.equal(blobRead, false);
    assert.match(overBlob.error?.message ?? '', /exceeds max_wasm_bytes/);

    const lyingShort = await runFetch(() => ({
        ok: true,
        headers: new Headers({ 'content-type': 'application/wasm', 'content-length': '4' }),
        body: null,
        async arrayBuffer() { return new Uint8Array(32).buffer; },
    }), 16, true);
    assert.equal(lyingShort.got, null);
    assert.match(lyingShort.error?.message ?? '', /exceeds max_wasm_bytes/);
});

function buildContractWasm({
    importFn = false,
    omit = null,
    memoryAsFunc = false,
    abi = null,
} = {}) {
    const leb = (n) => {
        const out = [];
        let v = n >>> 0;
        do {
            let b = v & 0x7f;
            v >>>= 7;
            if (v !== 0) b |= 0x80;
            out.push(b);
        } while (v !== 0);
        return out;
    };
    const sleb = (n) => {
        const out = [];
        let v = n | 0;
        let more = true;
        while (more) {
            let b = v & 0x7f;
            v >>= 7;
            if ((v === 0 && (b & 0x40) === 0) || (v === -1 && (b & 0x40) !== 0)) {
                more = false;
            } else {
                b |= 0x80;
            }
            out.push(b);
        }
        return out;
    };
    const str = (s) => [s.length, ...[...s].map((c) => c.charCodeAt(0))];
    const sec = (id, body) => [id, ...leb(body.length), ...body];
    const fnEntry = (b) => [...leb(b.length), ...b];

    const types = [
        [0x60, 1, 0x7f, 1, 0x7f], // 0: (i32) -> i32
        [0x60, 0, 1, 0x7f],       // 1: () -> i32
        [0x60, 0, 0],             // 2: () -> ()
        [0x60, 0, 1, 0x7e],       // 3: () -> i64
        [0x60, 0, 1, 0x7d],       // 4: () -> f32
        [0x60, 0, 1, 0x7c],       // 5: () -> f64
    ];
    const typeSec = sec(1, [types.length, ...types.flat()]);
    const importSec = importFn
        ? sec(2, [1, ...str('env'), ...str('log'), 0x00, 2])
        : [];
    const fnBase = importFn ? 1 : 0;

    // Defined functions: alloc_input (0), out_ptr (1), run (0), optional extra.
    const funcTypes = [0, 1, 0];
    const bodies = [
        [0, 0x41, 16, 0x0b],
        [0, 0x41, 16, 0x0b],
        [0, 0x41, 0, 0x0b],
    ];
    const exports = [];
    if (omit !== 'alloc_input') exports.push([...str('alloc_input'), 0x00, fnBase]);
    if (omit !== 'out_ptr') exports.push([...str('out_ptr'), 0x00, fnBase + 1]);
    if (omit !== 'run') exports.push([...str('run'), 0x00, fnBase + 2]);

    const memSec = memoryAsFunc ? [] : sec(5, [1, 0x00, 1]);
    if (omit !== 'memory') {
        if (memoryAsFunc) {
            exports.push([...str('memory'), 0x00, fnBase + 1]);
        } else {
            exports.push([...str('memory'), 0x02, 0]);
        }
    }

    let globalSec = [];
    if (abi && abi.kind === 'i32') {
        const idx = fnBase + funcTypes.length;
        funcTypes.push(1);
        bodies.push([0, 0x41, ...sleb(abi.value), 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'i64') {
        const idx = fnBase + funcTypes.length;
        funcTypes.push(3);
        bodies.push([0, 0x42, ...sleb(abi.value), 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'f32') {
        const idx = fnBase + funcTypes.length;
        const buf = new ArrayBuffer(4);
        new DataView(buf).setFloat32(0, abi.value, true);
        funcTypes.push(4);
        bodies.push([0, 0x43, ...new Uint8Array(buf), 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'f64') {
        const idx = fnBase + funcTypes.length;
        const buf = new ArrayBuffer(8);
        new DataView(buf).setFloat64(0, abi.value, true);
        funcTypes.push(5);
        bodies.push([0, 0x44, ...new Uint8Array(buf), 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'void') {
        const idx = fnBase + funcTypes.length;
        funcTypes.push(2);
        bodies.push([0, 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'arity1') {
        const idx = fnBase + funcTypes.length;
        funcTypes.push(0);
        bodies.push([0, 0x41, 1, 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'trap') {
        const idx = fnBase + funcTypes.length;
        funcTypes.push(1);
        bodies.push([0, 0x00, 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x00, idx]);
    } else if (abi && abi.kind === 'global') {
        globalSec = sec(6, [1, 0x7f, 0x00, 0x41, 1, 0x0b]);
        exports.push([...str(RW_ABI_EXPORT), 0x03, 0]);
    }

    const funcSec = sec(3, [funcTypes.length, ...funcTypes]);
    const expSec = sec(7, [exports.length, ...exports.flat()]);
    const codeSec = sec(10, [bodies.length, ...bodies.map(fnEntry).flat()]);
    return new Uint8Array([
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
        ...typeSec, ...importSec, ...funcSec, ...memSec, ...globalSec, ...expSec, ...codeSec,
    ]);
}

test('worker script enforces zero-import, required-export, and optional rw_abi() pre-init checks', async () => {
    assert.equal(RW_ABI_EXPORT, 'rw_abi');
    assert.equal(RW_ABI_VERSION, 1);

    const script = buildWorkerScript({
        alloc: 'alloc_input',
        call: 'run',
        outPtr: 'out_ptr',
        memory: 'memory',
        maxInputBytes: 64,
        maxOutputBytes: 64,
    });
    const posted = [];
    const fakeSelf = {
        onmessage: null,
        postMessage(msg, transfer) { posted.push({ msg, transfer }); },
    };
    new Function('self', script)(fakeSelf);

    const runInit = async (wasm) => {
        let instantiateCalls = 0;
        const origInstantiate = WebAssembly.instantiate;
        WebAssembly.instantiate = (...args) => {
            instantiateCalls += 1;
            return origInstantiate.apply(WebAssembly, args);
        };
        try {
            await fakeSelf.onmessage({ data: { kind: 'init', wasm: wasm.slice().buffer } });
        } finally {
            WebAssembly.instantiate = origInstantiate;
        }
        return { msg: posted.shift().msg, instantiateCalls };
    };

    // Valid modules: without rw_abi and with rw_abi() == RW_ABI_VERSION.
    assert.deepEqual(await runInit(buildContractWasm()), { msg: { kind: 'ready' }, instantiateCalls: 1 });
    assert.deepEqual(
        await runInit(buildContractWasm({ abi: { kind: 'i32', value: RW_ABI_VERSION } })),
        { msg: { kind: 'ready' }, instantiateCalls: 1 },
    );

    // Pre-instantiate rejections never call WebAssembly.instantiate.
    assert.deepEqual(
        await runInit(buildContractWasm({ importFn: true })),
        { msg: { kind: 'invalid_module', reason: 'imports' }, instantiateCalls: 0 },
    );
    for (const missing of ['alloc_input', 'run', 'out_ptr', 'memory']) {
        assert.deepEqual(
            await runInit(buildContractWasm({ omit: missing })),
            { msg: { kind: 'invalid_module', reason: 'missing_exports' }, instantiateCalls: 0 },
        );
    }
    assert.deepEqual(
        await runInit(buildContractWasm({ memoryAsFunc: true })),
        { msg: { kind: 'invalid_module', reason: 'missing_exports' }, instantiateCalls: 0 },
    );
    assert.deepEqual(
        await runInit(buildContractWasm({ abi: { kind: 'global' } })),
        { msg: { kind: 'invalid_module', reason: 'abi_invalid' }, instantiateCalls: 0 },
    );
    assert.deepEqual(
        await runInit(new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x01, 0xff])),
        { msg: { kind: 'invalid_module', reason: 'compile' }, instantiateCalls: 0 },
    );

    for (const badAbi of [
        { kind: 'f32', value: 1.0 },
        { kind: 'f64', value: 1.0 },
        { kind: 'i64', value: 1 },
        { kind: 'arity1' },
        { kind: 'void' },
    ]) {
        assert.deepEqual(
            await runInit(buildContractWasm({ abi: badAbi })),
            { msg: { kind: 'invalid_module', reason: 'abi_invalid' }, instantiateCalls: 0 },
        );
    }

    // Typed-array views with non-zero byteOffset and trailing bytes respect slice bounds.
    const validAbiWasm = buildContractWasm({ abi: { kind: 'i32', value: RW_ABI_VERSION } });
    const padded = new Uint8Array(validAbiWasm.byteLength + 8);
    padded.set(validAbiWasm, 4);
    await fakeSelf.onmessage({ data: { kind: 'init', wasm: padded.subarray(4, 4 + validAbiWasm.byteLength) } });
    assert.deepEqual(posted.shift().msg, { kind: 'ready' });

    // Post-instantiate rw_abi() version mismatches and traps (signature () -> i32 already verified).
    for (const value of [0, 2, -1]) {
        assert.deepEqual(
            await runInit(buildContractWasm({ abi: { kind: 'i32', value } })),
            { msg: { kind: 'invalid_module', reason: 'abi_mismatch' }, instantiateCalls: 1 },
        );
    }
    assert.deepEqual(
        await runInit(buildContractWasm({ abi: { kind: 'trap' } })),
        { msg: { kind: 'invalid_module', reason: 'abi_invalid' }, instantiateCalls: 1 },
    );

    // After a rejected init, inst remains null so requests return fatal ReplyErr.
    const req = encodeWireFrame(WIRE_KIND_REQUEST, 9, new Uint8Array([1]));
    await fakeSelf.onmessage({ data: { kind: 'req', frame: req.buffer } });
    const afterReject = posted.shift();
    assert.equal(afterReject.msg.fatal, true);
    assert.equal(decodeWireFrame(new Uint8Array(afterReject.msg.frame), 64).kind, WIRE_KIND_REPLY_ERR);

    // spawnWorker forwards invalid_module to onInvalidModule (and falls back to onInitErr when omitted).
    const workers = [];
    class StubWorker {
        constructor() { this.onmessage = null; this.onerror = null; workers.push(this); }
        postMessage() {}
        terminate() {}
    }
    const stubUrl = { createObjectURL: () => 'blob:contract-test', revokeObjectURL: () => {} };
    await withGlobals({ Worker: StubWorker, URL: stubUrl }, () => {
        const wasm = buildContractWasm();
        const reasons = [];
        let initErrs = 0;
        const h1 = spawnWorker(
            wasm, 'alloc_input', 'run', 'out_ptr', 'memory', 64, 64,
            () => {}, () => { initErrs += 1; }, () => {}, () => {},
            (reason) => { reasons.push(reason); },
        );
        workers[0].onmessage({ data: { kind: 'invalid_module', reason: 'abi_mismatch' } });
        assert.deepEqual(reasons, ['abi_mismatch']);
        assert.equal(initErrs, 0);
        terminateWorkerHandle(h1);

        const h2 = spawnWorker(
            wasm, 'alloc_input', 'run', 'out_ptr', 'memory', 64, 64,
            () => {}, () => { initErrs += 1; }, () => {}, () => {},
        );
        workers[1].onmessage({ data: { kind: 'invalid_module', reason: 'imports' } });
        assert.equal(initErrs, 1);
        terminateWorkerHandle(h2);
    });
});

test('worker script validates ref heaptype s33 encoding in rw_abi signature scan', async () => {
    const script = buildWorkerScript({
        alloc: 'alloc_input',
        call: 'run',
        outPtr: 'out_ptr',
        memory: 'memory',
        maxInputBytes: 64,
        maxOutputBytes: 64,
    });
    const posted = [];
    const fakeSelf = {
        onmessage: null,
        postMessage(msg, transfer) { posted.push({ msg, transfer }); },
    };
    new Function('self', script)(fakeSelf);

    class FakeCompileError extends Error {}
    class FakeMemory {}
    const stubExports = [
        { name: 'alloc_input', kind: 'function' },
        { name: 'run', kind: 'function' },
        { name: 'out_ptr', kind: 'function' },
        { name: 'memory', kind: 'memory' },
        { name: RW_ABI_EXPORT, kind: 'function' },
    ];
    let instantiateCalls = 0;
    const stubWasm = {
        CompileError: FakeCompileError,
        Memory: FakeMemory,
        Module: { imports: () => [], exports: () => stubExports },
        compile: async () => ({}),
        instantiate: async () => {
            instantiateCalls += 1;
            return {
                exports: {
                    alloc_input: () => 16,
                    run: () => 0,
                    out_ptr: () => 16,
                    memory: new FakeMemory(),
                    [RW_ABI_EXPORT]: () => RW_ABI_VERSION,
                },
            };
        },
    };
    const wasmWithRefValtype = (vt, complete = true) => {
        const typeBody = [0x02, 0x60, 0x00, 0x01, 0x7f, 0x60, 0x01, ...vt, ...(complete ? [0x00] : [])];
        const expName = [...RW_ABI_EXPORT].map((c) => c.charCodeAt(0));
        const expBody = [0x01, expName.length, ...expName, 0x00, 0x00];
        return new Uint8Array([
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
            0x01, typeBody.length, ...typeBody,
            0x03, 0x02, 0x01, 0x00,
            0x07, expBody.length, ...expBody,
        ]);
    };

    await withGlobals({ WebAssembly: stubWasm }, async () => {
        for (const vt of [
            [0x63, 0x70],
            [0x64, 0x6e],
            [0x63, 0x69],
            [0x64, 0x74],
            [0x63, 0x00],
            [0x63, 0x80, 0x00],
            [0x63, 0x3f],
            [0x63, 0xff, 0x00],
            [0x63, 0x80, 0x80, 0x80, 0x80, 0x00],
            [0x63, 0xff, 0xff, 0xff, 0xff, 0x0f],
        ]) {
            instantiateCalls = 0;
            await fakeSelf.onmessage({ data: { kind: 'init', wasm: wasmWithRefValtype(vt).buffer } });
            assert.deepEqual(
                { msg: posted.shift().msg, instantiateCalls },
                { msg: { kind: 'ready' }, instantiateCalls: 1 },
                `expected ready for ${vt.map((b) => b.toString(16).padStart(2, '0')).join(' ')}`,
            );
        }
        for (const [vt, complete] of [
            [[0x63, 0x7f], true],
            [[0x64, 0x7f], true],
            [[0x63, 0x40], true],
            [[0x63, 0x68], true],
            [[0x63, 0x75], true],
            [[0x63, 0xf0, 0x7f], true],
            [[0x64, 0xff, 0x7f], true],
            [[0x63, 0x80, 0x80, 0x80, 0x80, 0x10], true],
            [[0x63, 0x80, 0x80, 0x80, 0x80, 0x70], true],
            [[0x63, 0xff, 0xff, 0xff, 0xff, 0x7f], true],
            [[0x63, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], true],
            [[0x63], false],
            [[0x63, 0x80], false],
        ]) {
            instantiateCalls = 0;
            await fakeSelf.onmessage({ data: { kind: 'init', wasm: wasmWithRefValtype(vt, complete).buffer } });
            assert.deepEqual(
                { msg: posted.shift().msg, instantiateCalls },
                { msg: { kind: 'invalid_module', reason: 'abi_invalid' }, instantiateCalls: 0 },
                `expected abi_invalid for ${vt.map((b) => b.toString(16).padStart(2, '0')).join(' ')}`,
            );
        }
    });
});