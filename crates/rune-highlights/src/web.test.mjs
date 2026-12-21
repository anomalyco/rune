import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
    ALIAS_TABLE_LEN,
    ALIAS_TABLE_OFFSET,
    DISABLED_LANG_IDS,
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
    FUEL_BASE,
    FUEL_PER_BYTE,
    disableEmbeddedAliases,
    highlightsFuelBudget,
    instrumentHighlightsFuel,
    isIdContinueBytes,
    isIdStartBytes,
    postHighlightsWorkerRequest,
    registerHighlightsPageLifecycle,
    spawnHighlightsWorker,
    supportsHighlightsWorker,
    terminateHighlightsWorker,
} from './web.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const LANGS_RS_PATH = path.join(HERE, 'langs.rs');
const HIGHLIGHTS_WASM_PATH = path.join(HERE, '..', 'vendor', 'highlights.wasm');

function parseLangId(langsRs, alias) {
    const poolMatch = langsRs.match(/const ALIAS_POOL:\s*&str\s*=\s*concat!\(([\s\S]*?)\);/);
    assert.ok(poolMatch, 'could not locate ALIAS_POOL in langs.rs');
    const pool = Array.from(poolMatch[1].matchAll(/"((?:[^"\\]|\\.)*)"/g), (m) => m[1]).join('');
    const parseNums = (name) => {
        const m = langsRs.match(new RegExp(`(?:const|static)\\s+${name}:[^=]*=\\s*\\[([\\s\\S]*?)\\];`));
        assert.ok(m, `could not locate ${name} in langs.rs`);
        return m[1].match(/\d+/g).map((n) => Number.parseInt(n, 10));
    };
    const offs = parseNums('ALIAS_OFFS');
    const ids = parseNums('ALIAS_IDS');
    assert.equal(offs.length, ids.length + 1, 'ALIAS_OFFS length must equal ALIAS_IDS.length + 1');
    for (let i = 0; i < ids.length; i++) {
        if (pool.slice(offs[i], offs[i + 1]) === alias) {
            return ids[i];
        }
    }
    assert.fail(`could not locate lang alias "${alias}" in langs.rs`);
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

test('is_id_start and is_id_continue match Unicode ID_Start / ID_Continue (incl. 23/19 UAX #31 supplemental codepoints) and BOM preservation', () => {
    // UAX #31 `ID_Start \ XID_Start` (23) and `ID_Continue \ XID_Continue` (19); native `env.rs`
    // resolves full Unicode `ID_Start` / `ID_Continue` directly via `rune-unicode`.
    const expectedStartOnly = [
        0x037a, 0x0e33, 0x0eb3, 0x309b, 0x309c,
        0xfc5e, 0xfc5f, 0xfc60, 0xfc61, 0xfc62, 0xfc63,
        0xfdfa, 0xfdfb,
        0xfe70, 0xfe72, 0xfe74, 0xfe76, 0xfe78, 0xfe7a, 0xfe7c, 0xfe7e,
        0xff9e, 0xff9f,
    ];
    const expectedContinueOnly = [
        0x037a, 0x309b, 0x309c,
        0xfc5e, 0xfc5f, 0xfc60, 0xfc61, 0xfc62, 0xfc63,
        0xfdfa, 0xfdfb,
        0xfe70, 0xfe72, 0xfe74, 0xfe76, 0xfe78, 0xfe7a, 0xfe7c, 0xfe7e,
    ];
    assert.deepEqual([...ID_START_ONLY], expectedStartOnly, 'web.js ID_START_ONLY has the 23 supplemental codepoints');
    assert.deepEqual([...ID_CONTINUE_ONLY], expectedContinueOnly, 'web.js ID_CONTINUE_ONLY has the 19 supplemental codepoints');

    const enc = new TextEncoder();
    const checkStart = (str) => {
        const b = enc.encode(str);
        return isIdStartBytes(b, 0, b.byteLength);
    };
    const checkCont = (str) => {
        const b = enc.encode(str);
        return isIdContinueBytes(b, 0, b.byteLength);
    };

    const reIdStart = /^\p{ID_Start}$/u;
    const reIdContinue = /^[\u200C\u200D\p{ID_Continue}]$/u;

    // Every single one of the 23 supplemental ID_START_ONLY codepoints must match both the shim and Unicode `ID_Start`/`ID_Continue`.
    for (const cp of expectedStartOnly) {
        const ch = String.fromCodePoint(cp);
        assert.equal(reIdStart.test(ch), true, `U+${cp.toString(16).toUpperCase()} must be \\p{ID_Start}`);
        assert.equal(checkStart(ch), 1, `U+${cp.toString(16).toUpperCase()} must satisfy is_id_start`);
        assert.equal(checkCont(ch), 1, `U+${cp.toString(16).toUpperCase()} must satisfy is_id_continue`);
    }
    // Every single one of the 19 supplemental ID_CONTINUE_ONLY codepoints must match both the shim and Unicode `ID_Continue`.
    for (const cp of expectedContinueOnly) {
        const ch = String.fromCodePoint(cp);
        assert.equal(reIdContinue.test(ch), true, `U+${cp.toString(16).toUpperCase()} must be \\p{ID_Continue}`);
        assert.equal(checkCont(ch), 1, `U+${cp.toString(16).toUpperCase()} must satisfy is_id_continue`);
    }
    // Full behavioral parity against ECMAScript Unicode `ID_Start` / `ID_Continue` across representative BMP & astral ranges.
    for (const [lo, hi] of [[0x0000, 0x0400], [0x0e00, 0x0f00], [0x2000, 0x2070], [0x3040, 0x30ff], [0xfe50, 0xffff], [0x1d400, 0x1d460]]) {
        for (let cp = lo; cp <= hi; cp++) {
            const ch = String.fromCodePoint(cp);
            assert.equal(checkStart(ch), reIdStart.test(ch) ? 1 : 0, `start parity U+${cp.toString(16)}`);
            assert.equal(checkCont(ch), reIdContinue.test(ch) ? 1 : 0, `continue parity U+${cp.toString(16)}`);
        }
    }

    // ZWNJ (U+200C) and ZWJ (U+200D) continue identifiers but do not start them.
    assert.equal(checkStart('\u200C'), 0);
    assert.equal(checkStart('\u200D'), 0);
    assert.equal(checkCont('\u200C'), 1);
    assert.equal(checkCont('\u200D'), 1);

    // UTF-8 BOM (U+FEFF) followed by an ASCII identifier char must NOT be stripped by TextDecoder
    // (ignoreBOM: true): the first scalar is U+FEFF (not ID_Start / ID_Continue), returning 0.
    const bomPlusA = new Uint8Array([0xef, 0xbb, 0xbf, 0x61]);
    assert.equal(isIdStartBytes(bomPlusA, 0, bomPlusA.byteLength), 0, 'BOM must not be stripped');
    assert.equal(isIdContinueBytes(bomPlusA, 0, bomPlusA.byteLength), 0, 'BOM must not be stripped');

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
    assert.equal(isIdStartBytes(enc.encode('0a'), 1, 1), 1);
    assert.equal(isIdStartBytes(enc.encode('0a'), 0, 1), 0);
});

test('RW01 Blob Web Worker executes real vendor/highlights.wasm with Rust lang 145, Twig/BSL, serialized > 2 MiB recycle, isolated live lines, 8 MiB threshold, and pagehide/pageshow/CSP', async () => {
    const langsRs = fs.readFileSync(LANGS_RS_PATH, 'utf8');
    const RUST_LANG_ID = parseLangId(langsRs, 'rust');
    const PYTHON_LANG_ID = parseLangId(langsRs, 'python');
    const TWIG_LANG_ID = parseLangId(langsRs, 'twig');
    const BSL_LANG_ID = parseLangId(langsRs, 'bsl');
    assert.equal(RUST_LANG_ID, 145, 'Rust language id in langs.rs must be 145');

    const wasmBytes = fs.readFileSync(HIGHLIGHTS_WASM_PATH);
    const compiledModule = await WebAssembly.compile(wasmBytes);
    const fueledModule = await WebAssembly.compile(instrumentHighlightsFuel(wasmBytes));

    // Direct reference instances for bit-exact output comparison.
    function makeRefInstance() {
        let refMem = null;
        const inst = new WebAssembly.Instance(compiledModule, {
            env: {
                is_id_start(ptr, len) {
                    return refMem ? isIdStartBytes(new Uint8Array(refMem.buffer), ptr, len) : 0;
                },
                is_id_continue(ptr, len) {
                    return refMem ? isIdContinueBytes(new Uint8Array(refMem.buffer), ptr, len) : 0;
                },
                fence_language() { return 0; },
                fence_lex() { return 0; },
                lex_line() { return 0; },
            },
        });
        refMem = inst.exports.memory;
        return inst.exports;
    }

    function runDirectOneShot(langId, src) {
        const ex = makeRefInstance();
        const inputPtr = Number(ex.inputPtr.value) >>> 0;
        const bytes = new TextEncoder().encode(src);
        const need = Math.ceil((inputPtr + bytes.byteLength + 96) / 65536) * 65536;
        if (ex.memory.buffer.byteLength < need) {
            ex.memory.grow(Math.ceil((need - ex.memory.buffer.byteLength) / 65536));
        }
        const u8 = new Uint8Array(ex.memory.buffer);
        u8.set(bytes, inputPtr);
        u8[inputPtr + bytes.byteLength] = 0;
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
                assert.ok(src && src.includes('ID_START_ONLY') && src.includes('ignoreBOM: true'));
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
                fueledModule,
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
            assert.equal(instantiateCount, 1, 'Initial startup instantiates dedicated one-shot instance once');

            // 1. OP_HIGHLIGHT with real Rust lang id (62) matches direct WebAssembly bit-for-bit,
            //    including Unicode identifiers using supplemental codepoints (U+037A, U+200C).
            const rustSrc = 'pub fn greet() -> usize { let \u037aalpha\u200c = 42; \u037aalpha\u200c }\n';
            const wantRust = runDirectOneShot(RUST_LANG_ID, rustSrc);
            assert.ok(wantRust.byteLength >= 32, 'Rust snippet must produce multiple tokens');
            const res1 = await send(1, makeHighlightPayload(OP_HIGHLIGHT, RUST_LANG_ID, rustSrc));
            assert.equal(res1.kind, WIRE_KIND_REPLY_OK);
            assert.equal(res1.fatal, false);
            assert.deepEqual(res1.body, wantRust);
            assert.equal(instantiateCount, 1, 'Small one-shot job reuses dedicated one-shot instance');

            // 2. OP_HIGHLIGHT_LINES uses a fresh isolated instance (no global-83 collision with
            //    one-shot offset 65536), then subsequent OP_HIGHLIGHT stays bit-exact.
            const multiRust = '/* block\ncomment */\nfn ok() { let v = 1; }\n';
            const resLines = await send(2, makeHighlightPayload(OP_HIGHLIGHT_LINES, RUST_LANG_ID, multiRust));
            assert.equal(resLines.kind, WIRE_KIND_REPLY_OK);
            const ldv = new DataView(resLines.body.buffer, resLines.body.byteOffset, resLines.body.byteLength);
            assert.equal(ldv.getUint32(0, true), 4, '3 lines + trailing empty line');
            assert.equal(instantiateCount, 2, 'OP_HIGHLIGHT_LINES allocates its own isolated instance');

            const pySrc = 'def add(a, b):\n    return a + b\n';
            const resPy = await send(3, makeHighlightPayload(OP_HIGHLIGHT, PYTHON_LANG_ID, pySrc));
            assert.equal(resPy.kind, WIRE_KIND_REPLY_OK);
            assert.deepEqual(resPy.body, runDirectOneShot(PYTHON_LANG_ID, pySrc));
            const twigSrc = '{% for item in items %}{{ item.name }}{% endfor %}\n';
            const resTwig = await send(31, makeHighlightPayload(OP_HIGHLIGHT, TWIG_LANG_ID, twigSrc));
            assert.equal(resTwig.kind, WIRE_KIND_REPLY_OK);
            assert.deepEqual(resTwig.body, runDirectOneShot(TWIG_LANG_ID, twigSrc));
            const bslSrc = 'Процедура Тест()\n    Сообщить("Привет");\nКонецПроцедуры\n';
            const resBsl = await send(32, makeHighlightPayload(OP_HIGHLIGHT, BSL_LANG_ID, bslSrc));
            assert.equal(resBsl.kind, WIRE_KIND_REPLY_OK);
            assert.deepEqual(resBsl.body, runDirectOneShot(BSL_LANG_ID, bslSrc));
            assert.equal(instantiateCount, 2, 'One-shot instance remained clean after isolated live job');

            // 3. Back-to-back concurrent posts across a > 2 MiB async re-instantiation must
            //    serialize cleanly through msgChain without ever seeing oneShotEx === null!
            const denseLine = 'a+b+c+d+e+f+g+h+i+j+k+l+m+n+o+p+\n';
            const denseBig = denseLine.repeat(12_000); // > 2 MiB output arena, < 8 MiB threshold
            const pBig = send(4, makeHighlightPayload(OP_HIGHLIGHT, RUST_LANG_ID, denseBig));
            const pFollowup = send(5, makeHighlightPayload(OP_HIGHLIGHT, RUST_LANG_ID, rustSrc));
            const [resBig, resFollowup] = await Promise.all([pBig, pFollowup]);
            assert.equal(resBig.kind, WIRE_KIND_REPLY_OK);
            assert.ok(resBig.body.byteLength > 0);
            assert.equal(resFollowup.kind, WIRE_KIND_REPLY_OK, 'Concurrent queued job must not trap during re-instantiation');
            assert.equal(resFollowup.fatal, false);
            assert.deepEqual(resFollowup.body, wantRust);
            assert.equal(
                instantiateCount,
                3,
                'Worker must re-instantiate one-shot instance once after linear memory exceeded 2 MiB',
            );

            // 4. Input exceeding the 8 MiB memory threshold returns ERR_OVER_MEMORY (non-fatal).
            const hugeSrc = 'x'.repeat(WORKER_MAX_MEMORY_BYTES);
            const resOom = await send(6, makeHighlightPayload(OP_HIGHLIGHT, RUST_LANG_ID, hugeSrc));
            assert.equal(resOom.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resOom.fatal, false);
            assert.equal(resOom.body[0], ERR_OVER_MEMORY);

            // 5. Malformed payloads (plain lang 0, unknown opcode) return ERR_REJECTED non-fatally.
            const resPlain = await send(7, makeHighlightPayload(OP_HIGHLIGHT, 0, 'x'));
            assert.equal(resPlain.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resPlain.fatal, false);
            assert.equal(resPlain.body[0], ERR_REJECTED);

            const badOp = new Uint8Array([99, RUST_LANG_ID, 0, 0, 0, 0, 0, 0]);
            const resBadOp = await send(8, badOp);
            assert.equal(resBadOp.kind, WIRE_KIND_REPLY_ERR);
            assert.equal(resBadOp.body[0], ERR_REJECTED);

            // 6. Terminate stops subsequent posts cleanly.
            terminateHighlightsWorker(handle);
            assert.equal(terminated, true);
            assert.equal(
                postHighlightsWorkerRequest(handle, makeRw01Request(9, makeHighlightPayload(OP_HIGHLIGHT, RUST_LANG_ID, 'x'))),
                false,
            );
        } finally {
            WebAssembly.instantiate = origInstantiate;
            registerHighlightsPageLifecycle(null, null);
        }
    });

    // 7. CSP-blocked Worker constructor revokes Blob URL and invokes onInitErr without throwing.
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
            fueledModule,
            () => {},
            () => { initErrCalled = true; },
            () => {},
            () => {},
        );
        assert.equal(h, null);
        assert.equal(initErrCalled, true);
        assert.deepEqual(cspRevoked, ['blob:csp-test']);
    });

    // 8. Missing Worker global falls back cleanly.
    await withGlobals({ Worker: undefined }, async () => {
        assert.equal(supportsHighlightsWorker(), false);
        let initErrCalled = false;
        const h = spawnHighlightsWorker(fueledModule, () => {}, () => { initErrCalled = true; }, () => {}, () => {});
        assert.equal(h, null);
        assert.equal(initErrCalled, true);
    });

    assert.equal(ERR_TRAPPED, 2);
});

test('disableEmbeddedAliases patches only disabled lexer entries and prevents worker stalls', async () => {
    const rtRs = fs.readFileSync(path.join(HERE, 'rt.rs'), 'utf8');
    const rsUsize = (name) => {
        const m = rtRs.match(new RegExp(`const ${name}: usize = ([0-9_]+);`));
        assert.ok(m, `${name} in rt.rs`);
        return Number(m[1].replaceAll('_', ''));
    };
    assert.equal(ALIAS_TABLE_OFFSET, rsUsize('ALIAS_TABLE_OFFSET'), 'ALIAS_TABLE_OFFSET must match src/rt.rs');
    assert.equal(ALIAS_TABLE_LEN, rsUsize('ALIAS_TABLE_LEN'), 'ALIAS_TABLE_LEN must match src/rt.rs');

    const wasmBytes = fs.readFileSync(HIGHLIGHTS_WASM_PATH);
    const mod = await WebAssembly.compile(wasmBytes);
    const fueledMod = await WebAssembly.compile(instrumentHighlightsFuel(wasmBytes));
    assert.equal(disableEmbeddedAliases(new Uint8Array(0)), false);
    assert.equal(disableEmbeddedAliases(new Uint8Array(128)), false);

    const inst = await WebAssembly.instantiate(mod, {
        env: { is_id_start: () => 0, is_id_continue: () => 0, fence_language: () => 0, fence_lex: () => 0, lex_line: () => 0 },
    });
    const mem = new Uint8Array(inst.exports.memory.buffer);
    // Tampered tables must return false without mutating a single byte.
    for (const tamper of [
        (b) => { b[7307] = 'x'.charCodeAt(0); },              // "rst" -> "rsx"
        (b) => { b[7016] = 9; },                              // extra disabled ID
        (b) => { b[ALIAS_TABLE_OFFSET + 38] ^= 0xff; },       // corrupt header end offset
        (b) => { b[ALIAS_TABLE_OFFSET + 4] = 57; },           // unaligned bucket
    ]) {
        const copy = new Uint8Array(mem);
        tamper(copy);
        const snap = new Uint8Array(copy);
        assert.equal(disableEmbeddedAliases(copy), false);
        assert.deepEqual(copy, snap, 'failed patch must leave memory untouched');
    }
    assert.equal(disableEmbeddedAliases(mem), true);
    assert.equal(disableEmbeddedAliases(mem), false);
    for (const addr of [7304, 7755, 7890, 8140, 8788, 9620]) {
        assert.equal(mem[addr], 0, `expected alias slot ${addr} zeroed`);
    }

    // Verify all 186 remaining active lexers complete on real VT/FF inputs, plus nested fences.
    const ex = inst.exports;
    const input = Number(ex.inputPtr.value);
    const runHl = (lang, src) => {
        const b = Buffer.from(src, 'utf8');
        const u8 = new Uint8Array(ex.memory.buffer);
        u8.set(b, input);
        u8[input + b.length] = 0;
        u8[0] = lang;
        u8[1] = 3;
        new DataView(ex.memory.buffer).setUint32(2, b.length, true);
        ex.highlight();
        return new DataView(ex.memory.buffer).getUint32(10, true);
    };
    const bt = '```';
    const langsRs = fs.readFileSync(LANGS_RS_PATH, 'utf8');
    const md = parseLangId(langsRs, 'markdown');
    const mdx = parseLangId(langsRs, 'mdx');
    const org = parseLangId(langsRs, 'org');
    for (const [id, src] of [
        [md, `${bt}rst\n\x0c\n${bt}\n`],
        [md, `${bt}rst\n\x0b\n${bt}\n`],
        [md, `${bt}asciidoc\n\x0c\n${bt}\n`],
        [md, `${bt}adoc\n\x0b\n${bt}\n`],
        [md, `${bt}restructuredtext\n\x0c\n${bt}\n`],
        [mdx, `${bt}rst\n\x0c\n${bt}\n`],
        [md, `${bt}imba\n<[----\n${bt}\n`],
        [md, `${bt}imba\n<[----`],
        [md, `${bt}marko\n<a ==\x0c\n${bt}\n`],
        [md, `${bt}marko\n<a ==\x0c`],
        [mdx, `${bt}imba\n<[----\n${bt}\n`],
        [mdx, `${bt}marko\n<a ==\x0c\n${bt}\n`],
        [org, `#+BEGIN_SRC imba\n<[----\n#+END_SRC\n`],
        [org, `#+BEGIN_SRC marko\n<a ==\x0c\n#+END_SRC\n`],
        [org, `#+BEGIN_SRC rst\n\x0c\n#+END_SRC\n`],
        [org, `#+BEGIN_SRC asciidoc\n\x0b\n#+END_SRC\n`],
    ]) {
        assert.ok(runHl(id, src) >= 0);
    }
    assert.ok(runHl(md, `${bt}rust\nfn x(){}\n${bt}\n`) > 0);
    for (let id = 1; id <= 190; id++) {
        if (DISABLED_LANG_IDS.includes(id)) continue;
        for (const s of ['\x0c', '\x0b', '\x0ca\n', '\x0ba\n', '<[----', '<a ==\x0c', '<[', '<a ==']) runHl(id, s);
    }

    // Verify worker script rejects disabled IDs and patches instances for nested fences.
    const script = buildHighlightsWorkerScript();
    const replies = new Map();
    let readyResolve;
    const ready = new Promise((r) => { readyResolve = r; });
    const workerSelf = {
        onmessage: null,
        postMessage(msg) {
            if (msg && msg.kind === 'ready') readyResolve();
            else if (msg && msg.kind === 'res') {
                const f = new Uint8Array(msg.frame);
                const dv = new DataView(f.buffer, f.byteOffset, f.byteLength);
                replies.get(dv.getUint32(8, true))?.({ kind: f[5], fatal: msg.fatal, code: f[16] });
            }
        },
    };
    new Function('self', script)(workerSelf);
    workerSelf.onmessage({ data: { kind: 'init', module: fueledMod } });
    await ready;
    const call = (reqId, op, lang, src) => new Promise((resolve) => {
        replies.set(reqId, resolve);
        const bytes = Buffer.from(src, 'utf8');
        const body = new Uint8Array(8 + bytes.length);
        body[0] = op; body[1] = lang;
        new DataView(body.buffer).setUint32(4, bytes.length, true);
        body.set(bytes, 8);
        workerSelf.onmessage({ data: { kind: 'req', frame: makeRw01Request(reqId, body).buffer } });
    });
    for (const bad of DISABLED_LANG_IDS) {
        const r1 = await call(100 + bad, OP_HIGHLIGHT, bad, '\x0c');
        assert.deepEqual(r1, { kind: WIRE_KIND_REPLY_ERR, fatal: false, code: ERR_REJECTED });
        const r2 = await call(300 + bad, OP_HIGHLIGHT_LINES, bad, '\x0b');
        assert.deepEqual(r2, { kind: WIRE_KIND_REPLY_ERR, fatal: false, code: ERR_REJECTED });
    }
    const rMd = await call(501, OP_HIGHLIGHT, md, `${bt}rst\n\x0c\n${bt}\n`);
    assert.equal(rMd.kind, WIRE_KIND_REPLY_OK);
    const rImba = await call(504, OP_HIGHLIGHT, md, `${bt}imba\n<[----\n${bt}\n`);
    assert.equal(rImba.kind, WIRE_KIND_REPLY_OK);
    const rMarko = await call(505, OP_HIGHLIGHT_LINES, mdx, `${bt}marko\n<a ==\x0c\n${bt}\n`);
    assert.equal(rMarko.kind, WIRE_KIND_REPLY_OK);
    const rOrg = await call(502, OP_HIGHLIGHT_LINES, org, `#+BEGIN_SRC asciidoc\n\x0b\n#+END_SRC\n`);
    assert.equal(rOrg.kind, WIRE_KIND_REPLY_OK);
    const rRust = await call(503, OP_HIGHLIGHT, md, `${bt}rust\nfn x(){}\n${bt}\n`);
    assert.equal(rRust.kind, WIRE_KIND_REPLY_OK);

    // Worker must fail closed (init_err, never ready) when alias-table validation fails.
    const origInst = WebAssembly.instantiate;
    try {
        WebAssembly.instantiate = async (m, imp) => {
            const res = await origInst.call(WebAssembly, m, imp);
            const e = res && res.exports ? res.exports : res.instance.exports;
            new Uint8Array(e.memory.buffer)[7307] = 'x'.charCodeAt(0);
            return res;
        };
        let initKind = null;
        const done = new Promise((r) => {
            const ws = {
                onmessage: null,
                postMessage(msg) { initKind = msg.kind; r(); },
            };
            new Function('self', script)(ws);
            ws.onmessage({ data: { kind: 'init', module: fueledMod } });
        });
        await done;
        assert.equal(initKind, 'init_err');
    } finally {
        WebAssembly.instantiate = origInst;
    }
});

test('instrumentHighlightsFuel bounds lexers that never return without changing any output', async () => {
    const rtRs = fs.readFileSync(path.join(HERE, 'rt.rs'), 'utf8');
    const rsConst = (name) => {
        const m = rtRs.match(new RegExp(`const ${name}: i64 = ([^;]+);`));
        assert.ok(m, `${name} in rt.rs`);
        return Number(new Function(`return (${m[1]});`)());
    };
    assert.equal(FUEL_BASE, rsConst('FUEL_BASE'), 'FUEL_BASE must match src/rt.rs');
    assert.equal(FUEL_PER_BYTE, rsConst('FUEL_PER_BYTE'), 'FUEL_PER_BYTE must match src/rt.rs');
    assert.equal(highlightsFuelBudget(1 << 30), 0x7fffffff);

    const wasmBytes = fs.readFileSync(HIGHLIGHTS_WASM_PATH);
    const fueled = instrumentHighlightsFuel(wasmBytes);
    assert.ok(fueled && WebAssembly.validate(fueled));
    assert.deepEqual(instrumentHighlightsFuel(wasmBytes), fueled, 'instrumentation is deterministic');
    assert.equal(instrumentHighlightsFuel(fueled), null, 'refuses to instrument twice');
    assert.equal(instrumentHighlightsFuel(new Uint8Array(16)), null);
    assert.equal(instrumentHighlightsFuel(wasmBytes.subarray(0, wasmBytes.length - 7)), null);
    const exportsOf = (m) => WebAssembly.Module.exports(m).map((e) => `${e.name}:${e.kind}`).sort();
    const rawMod = await WebAssembly.compile(wasmBytes);
    const fueledMod = await WebAssembly.compile(fueled);
    assert.deepEqual(exportsOf(fueledMod), [...exportsOf(rawMod), 'fuel:global'].sort());

    const env = { is_id_start: () => 0, is_id_continue: () => 0, fence_language: () => 0, fence_lex: () => 0, lex_line: () => 0 };
    const make = async (m) => (await WebAssembly.instantiate(m, { env })).exports;
    const run = (ex, lang, src) => {
        const b = Buffer.from(src, 'utf8');
        const input = Number(ex.inputPtr.value);
        const u8 = new Uint8Array(ex.memory.buffer);
        u8.set(b, input);
        u8[input + b.length] = 0;
        u8[0] = lang;
        u8[1] = 3;
        new DataView(ex.memory.buffer).setUint32(2, b.length, true);
        if (ex.fuel) ex.fuel.value = highlightsFuelBudget(ex.memory.buffer.byteLength);
        ex.highlight();
        const dv = new DataView(ex.memory.buffer);
        return Buffer.from(new Uint8Array(ex.memory.buffer, dv.getUint32(6, true), dv.getUint32(10, true))).toString('hex');
    };
    const raw = await make(rawMod);
    const fuel = await make(fueledMod);
    const sample = fs.readFileSync(path.join(HERE, 'lib.rs'), 'utf8').slice(0, 16_000)
        + fs.readFileSync(path.join(HERE, 'web.js'), 'utf8').slice(0, 16_000);
    for (let id = 1; id <= 190; id++) {
        if (DISABLED_LANG_IDS.includes(id)) continue;
        assert.equal(run(fuel, id, sample), run(raw, id, sample), `lang ${id} output must not change`);
    }

    // The Worker refuses a module without the fuel counter.
    const script = buildHighlightsWorkerScript();
    const initKind = await new Promise((resolve) => {
        const ws = { onmessage: null, postMessage(msg) { resolve(msg.kind); } };
        new Function('self', script)(ws);
        ws.onmessage({ data: { kind: 'init', module: rawMod } });
    });
    assert.equal(initKind, 'init_err');

    // The real hangs, on instances where imba (80) and marko (105) are not disabled.
    for (const [id, src] of [[80, '<[----'], [105, '<a ==\x0c']]) {
        const ex = await make(fueledMod);
        const t = performance.now();
        assert.throws(() => run(ex, id, src), WebAssembly.RuntimeError);
        assert.ok(ex.fuel.value < 0, `lang ${id} must stop by running out of fuel`);
        assert.ok(performance.now() - t < 2000, `lang ${id} must stop within the budget`);
    }
});
