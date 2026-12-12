import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
    ERR_OVER_MEMORY,
    ERR_REJECTED,
    ERR_TRAPPED,
    ID_CONTINUE_ONLY,
    ID_START_ONLY,
    OP_HIGHLIGHT,
    OP_HIGHLIGHT_LINES,
    WIRE_KIND_REPLY_ERR,
    WIRE_KIND_REPLY_OK,
    WIRE_KIND_REQUEST,
    WORKER_MAX_MEMORY_BYTES,
    WORKER_RECYCLE_MEMORY_BYTES,
    buildHighlightsWorkerScript,
    isIdContinueBytes,
    isIdStartBytes,
    postHighlightsWorkerRequest,
    registerHighlightsPageLifecycle,
    spawnHighlightsWorker,
    supportsHighlightsWorker,
    terminateHighlightsWorker,
} from './web.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ENV_RS_PATH = path.join(HERE, 'env.rs');
const HIGHLIGHTS_WASM_PATH = path.join(HERE, '..', 'vendor', 'highlights.wasm');

function parseRustHexArray(src, constName) {
    const re = new RegExp(`const\\s+${constName}:\\s*&\\[u32\\]\\s*=\\s*&\\[([\\s\\S]*?)\\];`);
    const m = src.match(re);
    assert.ok(m, `could not locate ${constName} in env.rs`);
    return [...m[1].matchAll(/0x([0-9a-fA-F]+)/g)].map((hit) => Number.parseInt(hit[1], 16));
}

function makeRw01Request(id, payload) {
    const out = new Uint8Array(16 + payload.byteLength);
    const dv = new DataView(out.buffer);
    out[0] = 0x52; out[1] = 0x57; out[2] = 0x30; out[3] = 0x31;
    out[4] = 1; out[5] = WIRE_KIND_REQUEST;
    dv.setUint16(6, 0, true);
    dv.setUint32(8, id >>> 0, true);
    dv.setUint32(12, payload.byteLength >>> 0, true);
    out.set(payload, 16);
    return out;
}

function makeHighlightPayload(op, langId, src) {
    const bytes = new TextEncoder().encode(src);
    const out = new Uint8Array(8 + bytes.byteLength);
    const dv = new DataView(out.buffer);
    out[0] = op;
    out[1] = langId;
    dv.setUint16(2, 0, true);
    dv.setUint32(4, bytes.byteLength >>> 0, true);
    out.set(bytes, 8);
    return out;
}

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

test('is_id_start and is_id_continue match env.rs including all 23 supplemental codepoints', () => {
    const envRs = fs.readFileSync(ENV_RS_PATH, 'utf8');
    const rustStartOnly = parseRustHexArray(envRs, 'ID_START_ONLY');
    const rustContinueOnly = parseRustHexArray(envRs, 'ID_CONTINUE_ONLY');

    assert.equal(rustStartOnly.length, 23, 'env.rs ID_START_ONLY has 23 codepoints');
    assert.equal(rustContinueOnly.length, 19, 'env.rs ID_CONTINUE_ONLY has 19 codepoints');
    assert.deepEqual([...ID_START_ONLY], rustStartOnly, 'web.js ID_START_ONLY matches env.rs exactly');
    assert.deepEqual([...ID_CONTINUE_ONLY], rustContinueOnly, 'web.js ID_CONTINUE_ONLY matches env.rs exactly');

    const enc = new TextEncoder();
    const checkStart = (str) => {
        const b = enc.encode(str);
        return isIdStartBytes(b, 0, b.byteLength);
    };
    const checkCont = (str) => {
        const b = enc.encode(str);
        return isIdContinueBytes(b, 0, b.byteLength);
    };

    // Every single one of the 23 supplemental ID_START_ONLY codepoints must return 1.
    for (const cp of rustStartOnly) {
        const ch = String.fromCodePoint(cp);
        assert.equal(
            checkStart(ch),
            1,
            `U+${cp.toString(16).toUpperCase()} must satisfy is_id_start`,
        );
    }
    // Every single one of the 19 supplemental ID_CONTINUE_ONLY codepoints must return 1.
    for (const cp of rustContinueOnly) {
        const ch = String.fromCodePoint(cp);
        assert.equal(
            checkCont(ch),
            1,
            `U+${cp.toString(16).toUpperCase()} must satisfy is_id_continue`,
        );
    }

    // ZWNJ (U+200C) and ZWJ (U+200D) continue identifiers but do not start them.
    assert.equal(checkStart('\u200C'), 0);
    assert.equal(checkStart('\u200D'), 0);
    assert.equal(checkCont('\u200C'), 1);
    assert.equal(checkCont('\u200D'), 1);

    // ASCII, Unicode letters, digits, punctuation, emoji.
    for (const ok of ['a', 'Z', 'λ', 'Ж', '漢']) {
        assert.equal(checkStart(ok), 1, `start ${ok}`);
        assert.equal(checkCont(ok), 1, `cont ${ok}`);
    }
    assert.equal(checkStart('0'), 0);
    assert.equal(checkCont('0'), 1);
    assert.equal(checkStart('_'), 0);
    assert.equal(checkCont('_'), 1);
    for (const no of [' ', '-', '+', '(', ';', '\n', '🎉']) {
        assert.equal(checkStart(no), 0, `non-start ${JSON.stringify(no)}`);
        assert.equal(checkCont(no), 0, `non-cont ${JSON.stringify(no)}`);
    }

    // Invalid UTF-8, empty length, and out-of-bounds slices return 0 without throwing.
    const badUtf8 = new Uint8Array([0xff, 0xfe, 0x80]);
    assert.equal(isIdStartBytes(badUtf8, 0, 2), 0);
    assert.equal(isIdContinueBytes(badUtf8, 0, 2), 0);
    const sample = enc.encode('alpha');
    assert.equal(isIdStartBytes(sample, 0, 0), 0);
    assert.equal(isIdContinueBytes(sample, 0, 0), 0);
    assert.equal(isIdStartBytes(sample, 3, 10), 0);
    assert.equal(isIdContinueBytes(sample, 100, 1), 0);
    // Offset slice inside larger buffer reads only the first char at `ptr..ptr+len`.
    assert.equal(isIdStartBytes(enc.encode('0a'), 1, 1), 1);
    assert.equal(isIdStartBytes(enc.encode('0a'), 0, 1), 0);
});

test('RW01 Blob Web Worker executes real vendor/highlights.wasm, recycles > 2 MiB, enforces 8 MiB cap, and handles pagehide/pageshow/CSP', async () => {
    const wasmBytes = fs.readFileSync(HIGHLIGHTS_WASM_PATH);
    const compiledModule = await WebAssembly.compile(wasmBytes);

    // Direct reference instance for bit-exact output comparison.
    let refMem = null;
    const refInst = new WebAssembly.Instance(compiledModule, {
        env: {
            is_id_start(ptr, len) {
                return refMem ? isIdStartBytes(new Uint8Array(refMem.buffer), ptr, len) : 0;
            },
            is_id_continue(ptr, len) {
                return refMem ? isIdContinueBytes(new Uint8Array(refMem.buffer), ptr, len) : 0;
            },
        },
    });
    refMem = refInst.exports.memory;

    function runDirectOneShot(langId, src) {
        const ex = refInst.exports;
        const bytes = new TextEncoder().encode(src);
        const need = (1 + Math.ceil((bytes.byteLength + 96) / 65536)) * 65536;
        if (ex.memory.buffer.byteLength < need) {
            ex.memory.grow(Math.ceil((need - ex.memory.buffer.byteLength) / 65536));
        }
        const u8 = new Uint8Array(ex.memory.buffer);
        u8.set(bytes, 65536);
        u8[65536 + bytes.byteLength] = 0;
        u8[0] = langId;
        u8[1] = 3;
        new DataView(ex.memory.buffer).setUint32(2, bytes.byteLength, true);
        ex.highlight();
        const dv = new DataView(ex.memory.buffer);
        const outPtr = dv.getUint32(6, true);
        const outLen = dv.getUint32(10, true);
        return new Uint8Array(ex.memory.buffer, outPtr, outLen).slice();
    }

    const blobs = new Map();
    const revoked = [];
    const listeners = new Map();
    let terminated = false;
    let instantiateCount = 0;
    const origInstantiate = WebAssembly.instantiate;

    await withGlobals({
        Blob: class MockBlob {
            constructor(parts) {
                this.text = parts.join('');
            }
        },
        URL: {
            createObjectURL(blob) {
                const id = `blob:highlights-${blobs.size + 1}`;
                blobs.set(id, blob.text);
                return id;
            },
            revokeObjectURL(url) {
                revoked.push(url);
                blobs.delete(url);
            },
        },
        addEventListener(type, fn) {
            listeners.set(type, fn);
        },
        Worker: class MockWorker {
            constructor(url) {
                this.terminated = false;
                const src = blobs.get(url);
                assert.ok(src && src.includes('ID_START_ONLY') && src.includes('OP_HIGHLIGHT'));
                const selfObj = {
                    postMessage: (data) => {
                        if (this.terminated) return;
                        queueMicrotask(() => {
                            if (!this.terminated && this.onmessage) this.onmessage({ data });
                        });
                    },
                };
                new Function('self', src)(selfObj);
                this._self = selfObj;
            }
            postMessage(data) {
                if (this.terminated) return;
                queueMicrotask(() => {
                    if (!this.terminated && this._self.onmessage) this._self.onmessage({ data });
                });
            }
            terminate() {
                this.terminated = true;
                terminated = true;
            }
        },
    }, async () => {
        WebAssembly.instantiate = async (...args) => {
            instantiateCount += 1;
            return origInstantiate.apply(WebAssembly, args);
        };
        try {
            assert.equal(supportsHighlightsWorker(), true);
            assert.equal(WORKER_RECYCLE_MEMORY_BYTES, 2 * 1024 * 1024);
            assert.equal(WORKER_MAX_MEMORY_BYTES, 8 * 1024 * 1024);
            assert.ok(buildHighlightsWorkerScript().includes('0xff9f'));

            // Verify synchronous pagehide and BFCache pageshow lifecycle routing.
            let pageHideHits = 0;
            const pageShowEvents = [];
            registerHighlightsPageLifecycle(
                () => { pageHideHits += 1; },
                (persisted) => { pageShowEvents.push(persisted); },
            );
            listeners.get('pagehide')?.();
            listeners.get('pageshow')?.({ persisted: false });
            listeners.get('pageshow')?.({ persisted: true });
            assert.equal(pageHideHits, 1);
            assert.deepEqual(pageShowEvents, [false, true]);

            const replies = new Map();
            let readyResolve;
            const readyP = new Promise((r) => { readyResolve = r; });

            const handle = spawnHighlightsWorker(
                compiledModule,
                () => readyResolve(true),
                () => readyResolve(false),
                (frame, fatal) => {
                    const dv = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
                    const id = dv.getUint32(8, true);
                    const kind = frame[5];
                    const len = dv.getUint32(12, true);
                    const body = frame.subarray(16, 16 + len);
                    const waiter = replies.get(id);
                    if (waiter) {
                        replies.delete(id);
                        waiter({ kind, body, fatal });
                    }
                },
                () => {},
            );
            const send = (id, payload) => new Promise((resolve) => {
                replies.set(id, resolve);
                assert.equal(postHighlightsWorkerRequest(handle, makeRw01Request(id, payload)), true);
            });

            assert.equal(await readyP, true, 'Worker must instantiate real highlights.wasm');
            assert.equal(revoked.length, 1, 'Blob URL must be revoked immediately once Worker is ready');
            assert.equal(instantiateCount, 1, 'Initial startup instantiates once');

            // 1. OP_HIGHLIGHT matches direct WebAssembly execution bit-for-bit, including
            //    Unicode identifiers using supplemental codepoints (U+037A, U+200C, U+309B).
            const rustSrc = 'pub fn greet() -> usize { let \u037aalpha\u200c = 42; \u037aalpha\u200c }\n';
            const res1 = await send(1, makeHighlightPayload(OP_HIGHLIGHT, 58, rustSrc));
            assert.equal(res1.kind, WIRE_KIND_REPLY_OK);
            assert.equal(res1.fatal, false);
            assert.deepEqual(res1.body, runDirectOneShot(58, rustSrc));
            assert.equal(instantiateCount, 1, 'Small job reuses the single Worker instance');

            // 2. OP_HIGHLIGHT_LINES runs liveStage/liveInitDoc/liveRun and returns per-line tokens.
            const multiRust = '/* block\ncomment */\nfn ok() { let v = 1; }\n';
            const resLines = await send(2, makeHighlightPayload(OP_HIGHLIGHT_LINES, 58, multiRust));
            assert.equal(resLines.kind, WIRE_KIND_REPLY_OK);
            const ldv = new DataView(resLines.body.buffer, resLines.body.byteOffset, resLines.body.byteLength);
            assert.equal(ldv.getUint32(0, true), 4, '3 lines + trailing empty line');

            // 3. Oversized dense job pushing linear memory > 2 MiB succeeds AND triggers automatic
            //    re-instantiation from the compiled WebAssembly.Module on settlement.
            const denseLine = 'a+b+c+d+e+f+g+h+i+j+k+l+m+n+o+p+\n';
            const denseBig = denseLine.repeat(12_000); // > 2 MiB output arena, < 8 MiB hard cap
            const resBig = await send(3, makeHighlightPayload(OP_HIGHLIGHT, 58, denseBig));
            assert.equal(resBig.kind, WIRE_KIND_REPLY_OK);
            assert.ok(resBig.body.byteLength > 0);
            // Allow post-send microtask re-instantiation to settle.
            await new Promise((r) => setTimeout(r, 10));
            assert.equal(
                instantiateCount,
                2,
                'Worker must re-instantiate from compiled module when linear memory exceeds 2 MiB',
            );

            // 4. Subsequent normal job still matches bit-exact on the recycled fresh instance.
            const resAfter = await send(4, makeHighlightPayload(OP_HIGHLIGHT, 58, rustSrc));
            assert.equal(resAfter.kind, WIRE_KIND_REPLY_OK);
            assert.deepEqual(resAfter.body, runDirectOneShot(58, rustSrc));
            assert.equal(instantiateCount, 2);

            // 5. Input exceeding the 8 MiB hard linear-memory cap returns ERR_OVER_MEMORY (non-fatal).
            const hugeSrc = 'x'.repeat(WORKER_MAX_MEMORY_BYTES);
            const resOom = await send(5, makeHighlightPayload(OP_HIGHLIGHT, 58, hugeSrc));
            assert.equal(resOom.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resOom.fatal, false);
            assert.equal(resOom.body[0], ERR_OVER_MEMORY);

            // 6. Malformed payloads (plain lang 0, unknown opcode) return ERR_REJECTED non-fatally.
            const resPlain = await send(6, makeHighlightPayload(OP_HIGHLIGHT, 0, 'x'));
            assert.equal(resPlain.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resPlain.fatal, false);
            assert.equal(resPlain.body[0], ERR_REJECTED);

            const badOp = new Uint8Array([99, 58, 0, 0, 0, 0, 0, 0]);
            const resBadOp = await send(7, badOp);
            assert.equal(resBadOp.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resBadOp.body[0], ERR_REJECTED);

            // 7. Terminate stops subsequent posts cleanly.
            terminateHighlightsWorker(handle);
            assert.equal(terminated, true);
            assert.equal(
                postHighlightsWorkerRequest(handle, makeRw01Request(8, makeHighlightPayload(OP_HIGHLIGHT, 58, 'x'))),
                false,
            );
        } finally {
            WebAssembly.instantiate = origInstantiate;
            registerHighlightsPageLifecycle(null, null);
        }
    });

    // 8. CSP-blocked Worker constructor revokes Blob URL and invokes onInitErr without throwing.
    const cspRevoked = [];
    await withGlobals({
        Blob: class MockBlob { constructor(parts) { this.text = parts.join(''); } },
        URL: {
            createObjectURL: () => 'blob:csp-test',
            revokeObjectURL: (u) => cspRevoked.push(u),
        },
        Worker: class BlockedWorker {
            constructor() {
                throw new DOMException('Refused to create a worker from blob:', 'SecurityError');
            }
        },
    }, async () => {
        let initErrCalled = false;
        const h = spawnHighlightsWorker(
            compiledModule,
            () => {},
            () => { initErrCalled = true; },
            () => {},
            () => {},
        );
        assert.equal(h, null);
        assert.equal(initErrCalled, true);
        assert.deepEqual(cspRevoked, ['blob:csp-test']);
    });

    // 9. Missing Worker global falls back cleanly.
    await withGlobals({ Worker: undefined }, async () => {
        assert.equal(supportsHighlightsWorker(), false);
        let initErrCalled = false;
        const h = spawnHighlightsWorker(compiledModule, () => {}, () => { initErrCalled = true; }, () => {}, () => {});
        assert.equal(h, null);
        assert.equal(initErrCalled, true);
    });

    // 10. Verify ERR_TRAPPED constant matches protocol spec.
    assert.equal(ERR_TRAPPED, 2);
});