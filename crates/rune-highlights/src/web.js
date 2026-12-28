// Off-thread browser Web Worker host for vendored `highlights.wasm` using the `RW01` transferable
// `ArrayBuffer` framing protocol (matching `crates/rune-spell/src/web.js` and
// `crates/rune/src/platform/web/wasm_worker.js`).
//
// Zero changes to `vendor/highlights.wasm`: supplies `env.is_id_start` and `env.is_id_continue`
// inside the Worker's JS import shim via `TextDecoder('utf-8', { fatal: true, ignoreBOM: true })`,
// Unicode regexes `/^\p{ID_Start}/u` and `/^[\u200C\u200D\p{ID_Continue}]/u`, and the exact
// 23 / 19 supplemental codepoints from `crates/rune-highlights/src/env.rs`.
//
// Allocator isolation: `OP_HIGHLIGHT` reuses one dedicated one-shot `WebAssembly.Instance` (never
// touched by `liveStage`/`liveInitDoc`, which track allocator init in global 83) and re-instantiates
// from the compiled `WebAssembly.Module` when linear memory exceeds `2 MiB` after settlement (or
// `8 MiB` post-execution threshold). `OP_HIGHLIGHT_LINES` instantiates a fresh isolated instance
// per job and drops it immediately after encoding the reply. Incoming Worker messages are strictly
// serialized through a single promise chain so async re-instantiation never overlaps a live job.

export const WIRE_MAGIC_0 = 0x52; // 'R'
export const WIRE_MAGIC_1 = 0x57; // 'W'
export const WIRE_MAGIC_2 = 0x30; // '0'
export const WIRE_MAGIC_3 = 0x31; // '1'
export const WIRE_VERSION = 1;
export const WIRE_HEADER_BYTES = 16;
export const WIRE_KIND_REQUEST = 1;
export const WIRE_KIND_REPLY_OK = 2;
export const WIRE_KIND_REPLY_ERR = 3;

export const OP_HIGHLIGHT = 1;
export const OP_HIGHLIGHT_LINES = 2;

export const ERR_REJECTED = 1;
export const ERR_TRAPPED = 2;
export const ERR_OVER_MEMORY = 3;

export const WORKER_RECYCLE_MEMORY_BYTES = 2 * 1024 * 1024;
export const WORKER_MAX_MEMORY_BYTES = 8 * 1024 * 1024;
export const MAX_WORKER_REPLY_BYTES = 4 * 1024 * 1024;

export const DISABLED_LANG_IDS = Object.freeze([9, 80, 105, 143]);
// Must match `ALIAS_TABLE_OFFSET` and `ALIAS_TABLE_LEN` in `src/rt.rs` (checked by `web.test.mjs` and Rust tests).
export const NAME_COUNT = 191;
export const ALIAS_TABLE_OFFSET = 6976;
export const ALIAS_TABLE_LEN = 2698;
const DISABLED_LANG_ID_SET = new Set(DISABLED_LANG_IDS);

const EXPECTED_DISABLED_ALIASES = Object.freeze([
    Object.freeze([9, 'adoc']),
    Object.freeze([9, 'asciidoc']),
    Object.freeze([80, 'imba']),
    Object.freeze([105, 'marko']),
    Object.freeze([143, 'rst']),
    Object.freeze([143, 'restructuredtext']),
]);

// Two-phase validate-then-write: checks `@pierre/highlights` 0.7.0's embedded fence-alias table
// (20 u16 LE bucket offsets for lengths 0..19, stride = len + 1) and zeros the expected disabled
// lang-ID bytes (-> 0, PLAIN) only when all exact `(id, tag)` entries match with no duplicates
// or extras. Returns `false` without mutating `bytes` on any mismatch.
export function disableEmbeddedAliases(bytes) {
    const base = ALIAS_TABLE_OFFSET;
    const hdr = 40;
    if (!bytes || bytes.byteLength < base + ALIAS_TABLE_LEN) return false;
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (dv.getUint16(base, true) !== hdr || dv.getUint16(base + hdr - 2, true) !== ALIAS_TABLE_LEN) {
        return false;
    }
    const targets = [];
    const seen = EXPECTED_DISABLED_ALIASES.map(() => false);
    for (let len = 0; len < 19; len++) {
        const start = dv.getUint16(base + len * 2, true);
        const end = dv.getUint16(base + (len + 1) * 2, true);
        const stride = len + 1;
        if (end < start || end > ALIAS_TABLE_LEN || (end - start) % stride !== 0) return false;
        for (let off = start; off < end; off += stride) {
            const id = bytes[base + off];
            if (!DISABLED_LANG_ID_SET.has(id)) continue;
            let slot = -1;
            for (let j = 0; j < EXPECTED_DISABLED_ALIASES.length; j++) {
                const [expId, expTag] = EXPECTED_DISABLED_ALIASES[j];
                if (expId !== id || expTag.length !== len) continue;
                let eq = true;
                for (let k = 0; k < len; k++) {
                    if (bytes[base + off + 1 + k] !== expTag.charCodeAt(k)) { eq = false; break; }
                }
                if (eq) { slot = j; break; }
            }
            if (slot < 0 || seen[slot]) return false;
            seen[slot] = true;
            targets.push(base + off);
        }
    }
    if (targets.length !== EXPECTED_DISABLED_ALIASES.length) return false;
    for (const addr of targets) bytes[addr] = 0;
    return true;
}

// Fuel: `instrumentHighlightsFuel` rewrites `highlights.wasm` before it is compiled so a lexer that
// never returns traps instead of freezing the page or the Worker. It appends one mutable `i32`
// global exported as `fuel` and, at every function entry and at the top of every `loop`, inserts
//   global.get $fuel; i32.const 1; i32.sub; global.set $fuel;
//   global.get $fuel; i32.const 0; i32.lt_s; if; unreachable; end
// Branches in wasm are structured (relative block depths, never byte offsets), so inserting this
// stack-neutral, self-contained sequence leaves every other instruction's meaning unchanged.
// Hosts refill the global before every call (`highlightsFuelBudget`), and a trap with a negative
// `fuel` value means the call ran out of fuel. This mirrors the native translation's `m.tick()` /
// `refuel()` (`codegen/translate.rs`, `src/rt.rs`) with the same budget constants.
export const FUEL_BASE = 1 << 22;
export const FUEL_PER_BYTE = 32;
export const FUEL_EXPORT = 'fuel';

// Budget of one call whose linear memory is `memBytes` bytes, clamped to the `i32` global.
export function highlightsFuelBudget(memBytes) {
    return Math.min(FUEL_BASE + FUEL_PER_BYTE * memBytes, 0x7fffffff);
}

// Returns the instrumented module bytes, or `null` when `bytes` uses anything this rewriter does
// not understand (fail closed: the caller then treats the module as unavailable).
export function instrumentHighlightsFuel(bytes) {
    try {
        return instrumentFuelUnchecked(bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
    } catch (_) {
        return null;
    }
}

function fuelFail(what) {
    throw new Error(`instrumentHighlightsFuel: ${what}`);
}

function instrumentFuelUnchecked(src) {
    if (src.length < 8 || src[0] !== 0 || src[1] !== 0x61 || src[2] !== 0x73 || src[3] !== 0x6d
        || src[4] !== 1 || src[5] !== 0 || src[6] !== 0 || src[7] !== 0) fuelFail('header');
    let p = 0;
    const u32 = () => {
        let result = 0;
        let shift = 0;
        for (;;) {
            if (p >= src.length) fuelFail('eof');
            const b = src[p++];
            if (shift < 28) result |= (b & 0x7f) << shift;
            else if (shift === 28) result += (b & 0x0f) * 2 ** 28;
            else fuelFail('leb');
            if ((b & 0x80) === 0) return result >>> 0 === result ? result : result >>> 0;
            shift += 7;
        }
    };
    const skipLeb = () => {
        for (let i = 0; i < 10; i++) {
            if (p >= src.length) fuelFail('eof');
            if ((src[p++] & 0x80) === 0) return;
        }
        fuelFail('leb');
    };
    const sections = [];
    p = 8;
    while (p < src.length) {
        const id = src[p++];
        const size = u32();
        const start = p;
        if (start + size > src.length) fuelFail('section size');
        sections.push({ id, start, end: start + size });
        p = start + size;
    }
    const find = (id) => {
        const found = sections.filter((s) => s.id === id);
        if (found.length > 1) fuelFail(`duplicate section ${id}`);
        return found[0] || null;
    };
    const importSec = find(2);
    const funcSec = find(3);
    const globalSec = find(6);
    const exportSec = find(7);
    const codeSec = find(10);
    if (!funcSec || !globalSec || !exportSec || !codeSec) fuelFail('missing section');

    let importedGlobals = 0;
    if (importSec) {
        p = importSec.start;
        const n = u32();
        for (let i = 0; i < n; i++) {
            const ml = u32(); p += ml;
            const nl = u32(); p += nl;
            const kind = src[p++];
            if (kind === 0) skipLeb();
            else if (kind === 1) { p++; const f = src[p++]; skipLeb(); if (f & 1) skipLeb(); }
            else if (kind === 2) { const f = src[p++]; skipLeb(); if (f & 1) skipLeb(); }
            else if (kind === 3) { p += 2; importedGlobals++; }
            else fuelFail('import kind');
        }
    }
    p = globalSec.start;
    const definedGlobals = u32();
    const globalBodyStart = p;
    const fuelIndex = importedGlobals + definedGlobals;

    p = exportSec.start;
    const exportCount = u32();
    const exportBodyStart = p;
    for (let i = 0; i < exportCount; i++) {
        const nl = u32();
        const name = String.fromCharCode(...src.subarray(p, p + nl));
        p += nl + 1;
        skipLeb();
        if (name === FUEL_EXPORT) fuelFail('already instrumented');
    }

    const out = [];
    const pushLeb = (arr, v) => {
        do {
            let b = v & 0x7f;
            v = Math.floor(v / 128);
            if (v !== 0) b |= 0x80;
            arr.push(b);
        } while (v !== 0);
    };
    const tick = [];
    tick.push(0x23); pushLeb(tick, fuelIndex);
    tick.push(0x41, 0x01, 0x6b, 0x24); pushLeb(tick, fuelIndex);
    tick.push(0x23); pushLeb(tick, fuelIndex);
    tick.push(0x41, 0x00, 0x48, 0x04, 0x40, 0x00, 0x0b);

    const skipBlockType = () => {
        const b = src[p];
        if (b === 0x40 || b === 0x7f || b === 0x7e || b === 0x7d || b === 0x7c || b === 0x7b
            || b === 0x70 || b === 0x6f) { p++; return; }
        skipLeb();
    };
    const skipMemarg = () => {
        const align = u32();
        if (align & 0x40) skipLeb();
        skipLeb();
    };
    // Copies one function body's expression from `p` to `end`, inserting `tick` after every
    // `loop` header. Throws on any opcode it does not know.
    const copyExpr = (body, end) => {
        let from = p;
        while (p < end) {
            const op = src[p++];
            switch (true) {
                case op === 0x03:
                    skipBlockType();
                    for (let i = from; i < p; i++) body.push(src[i]);
                    for (const b of tick) body.push(b);
                    from = p;
                    continue;
                case op === 0x02 || op === 0x04: skipBlockType(); break;
                case op === 0x00 || op === 0x01 || op === 0x05 || op === 0x0b || op === 0x0f
                    || op === 0x1a || op === 0x1b || op === 0xd1: break;
                case op === 0x0c || op === 0x0d || op === 0x10 || op === 0xd2
                    || (op >= 0x20 && op <= 0x26): skipLeb(); break;
                case op === 0x0e: { const n = u32(); for (let i = 0; i <= n; i++) skipLeb(); break; }
                case op === 0x11: skipLeb(); skipLeb(); break;
                case op === 0x1c: { const n = u32(); p += n; break; }
                case op >= 0x28 && op <= 0x3e: skipMemarg(); break;
                case op === 0x3f || op === 0x40: skipLeb(); break;
                case op === 0x41 || op === 0x42: skipLeb(); break;
                case op === 0x43: p += 4; break;
                case op === 0x44: p += 8; break;
                case op >= 0x45 && op <= 0xc4: break;
                case op === 0xd0: p++; break;
                case op === 0xfc: {
                    const sub = u32();
                    if (sub <= 7) break;
                    if (sub === 8 || sub === 10 || sub === 12 || sub === 14) { skipLeb(); skipLeb(); break; }
                    if (sub === 9 || sub === 11 || sub === 13 || (sub >= 15 && sub <= 17)) { skipLeb(); break; }
                    fuelFail(`0xfc ${sub}`);
                    break;
                }
                case op === 0xfd: {
                    const sub = u32();
                    if (sub <= 11) skipMemarg();
                    else if (sub === 12 || sub === 13) p += 16;
                    else if (sub >= 21 && sub <= 34) p += 1;
                    else if (sub >= 84 && sub <= 91) { skipMemarg(); p += 1; }
                    else if (sub === 92 || sub === 93) skipMemarg();
                    else if (sub > 0x113) fuelFail(`0xfd ${sub}`);
                    break;
                }
                default: fuelFail(`opcode 0x${op.toString(16)}`);
            }
        }
        if (p !== end) fuelFail('body overrun');
        for (let i = from; i < end; i++) body.push(src[i]);
    };

    p = funcSec.start;
    const funcCount = u32();
    p = codeSec.start;
    const bodyCount = u32();
    if (bodyCount !== funcCount) fuelFail('function count');
    const code = [];
    pushLeb(code, bodyCount);
    for (let f = 0; f < bodyCount; f++) {
        const size = u32();
        const end = p + size;
        if (end > codeSec.end) fuelFail('body size');
        const bodyStart = p;
        const groups = u32();
        for (let g = 0; g < groups; g++) { skipLeb(); p++; }
        const body = [];
        for (let i = bodyStart; i < p; i++) body.push(src[i]);
        for (const b of tick) body.push(b);
        copyExpr(body, end);
        pushLeb(code, body.length);
        for (const b of body) code.push(b);
    }
    if (p !== codeSec.end) fuelFail('code section trailing bytes');

    const globals = [];
    pushLeb(globals, definedGlobals + 1);
    for (let i = globalBodyStart; i < globalSec.end; i++) globals.push(src[i]);
    globals.push(0x7f, 0x01, 0x41, 0x00, 0x0b);

    const exportsOut = [];
    pushLeb(exportsOut, exportCount + 1);
    for (let i = exportBodyStart; i < exportSec.end; i++) exportsOut.push(src[i]);
    pushLeb(exportsOut, FUEL_EXPORT.length);
    for (let i = 0; i < FUEL_EXPORT.length; i++) exportsOut.push(FUEL_EXPORT.charCodeAt(i));
    exportsOut.push(0x03);
    pushLeb(exportsOut, fuelIndex);

    for (let i = 0; i < 8; i++) out.push(src[i]);
    const emit = (id, payload) => {
        out.push(id);
        pushLeb(out, payload.length);
        for (let i = 0; i < payload.length; i++) out.push(payload[i]);
    };
    for (const s of sections) {
        if (s === globalSec) emit(6, globals);
        else if (s === exportSec) emit(7, exportsOut);
        else if (s === codeSec) emit(10, code);
        else emit(s.id, src.subarray(s.start, s.end));
    }
    return new Uint8Array(out);
}
// Exact 23 `ID_Start` supplemental codepoints from `crates/rune-highlights/src/env.rs`.
export const ID_START_ONLY = Object.freeze([
    0x037a, 0x0e33, 0x0eb3, 0x309b, 0x309c,
    0xfc5e, 0xfc5f, 0xfc60, 0xfc61, 0xfc62, 0xfc63,
    0xfdfa, 0xfdfb,
    0xfe70, 0xfe72, 0xfe74, 0xfe76, 0xfe78, 0xfe7a, 0xfe7c, 0xfe7e,
    0xff9e, 0xff9f,
]);

// Exact 19 `ID_Continue` supplemental codepoints from `crates/rune-highlights/src/env.rs`.
export const ID_CONTINUE_ONLY = Object.freeze([
    0x037a, 0x309b, 0x309c,
    0xfc5e, 0xfc5f, 0xfc60, 0xfc61, 0xfc62, 0xfc63,
    0xfdfa, 0xfdfb,
    0xfe70, 0xfe72, 0xfe74, 0xfe76, 0xfe78, 0xfe7a, 0xfe7c, 0xfe7e,
]);

const ID_START_ONLY_SET = new Set(ID_START_ONLY);
const ID_CONTINUE_ONLY_SET = new Set(ID_CONTINUE_ONLY);
const RE_ID_START = /^\p{ID_Start}/u;
const RE_ID_CONTINUE = /^[\u200C\u200D\p{ID_Continue}]/u;
const UTF8_FATAL_DECODER = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

function decodeGuestChar(bytes, ptr, len) {
    const uptr = ptr >>> 0;
    const ulen = len >>> 0;
    if (ulen === 0 || uptr + ulen > bytes.byteLength) return '';
    try {
        return UTF8_FATAL_DECODER.decode(bytes.subarray(uptr, uptr + ulen));
    } catch {
        return '';
    }
}

export function isIdStartBytes(bytes, ptr, len) {
    const s = decodeGuestChar(bytes, ptr, len);
    if (!s) return 0;
    const cp = s.codePointAt(0);
    return (RE_ID_START.test(s) || ID_START_ONLY_SET.has(cp)) ? 1 : 0;
}

export function isIdContinueBytes(bytes, ptr, len) {
    const s = decodeGuestChar(bytes, ptr, len);
    if (!s) return 0;
    const cp = s.codePointAt(0);
    return (RE_ID_CONTINUE.test(s) || ID_CONTINUE_ONLY_SET.has(cp)) ? 1 : 0;
}

let pageHideCallback = null;
let pageShowCallback = null;
let pageLifecycleInstalled = false;

// Registers synchronous browser `pagehide` and BFCache `pageshow` callbacks so Rust's
// `HighlightsWorkerMachine` owns deterministic teardown, Blob URL revocation, and lazy respawn.
export function registerHighlightsPageLifecycle(onPageHide, onPageShow) {
    pageHideCallback = typeof onPageHide === 'function' ? onPageHide : null;
    pageShowCallback = typeof onPageShow === 'function' ? onPageShow : null;
    if (pageLifecycleInstalled || typeof globalThis.addEventListener !== 'function') return;
    pageLifecycleInstalled = true;
    globalThis.addEventListener('pagehide', () => {
        if (typeof pageHideCallback === 'function') {
            try { pageHideCallback(); } catch {}
        }
    });
    globalThis.addEventListener('pageshow', (ev) => {
        if (typeof pageShowCallback === 'function') {
            try { pageShowCallback(Boolean(ev && ev.persisted)); } catch {}
        }
    });
}

export function supportsHighlightsWorker() {
    return (
        typeof globalThis.Worker === 'function' &&
        typeof globalThis.Blob === 'function' &&
        typeof globalThis.URL?.createObjectURL === 'function'
    );
}

export function buildHighlightsWorkerScript() {
    const startList = ID_START_ONLY.map((cp) => '0x' + cp.toString(16)).join(',');
    const contList = ID_CONTINUE_ONLY.map((cp) => '0x' + cp.toString(16)).join(',');
    return `
const PAGE = 65536;
const SLACK = 96;
const RECORDS = 3;
const FLAG_WIDE32 = 4;
const STAT_PENDING = 9;
const OP_HIGHLIGHT = ${OP_HIGHLIGHT};
const OP_HIGHLIGHT_LINES = ${OP_HIGHLIGHT_LINES};
const ERR_REJECTED = ${ERR_REJECTED};
const ERR_TRAPPED = ${ERR_TRAPPED};
const ERR_OVER_MEMORY = ${ERR_OVER_MEMORY};
const RECYCLE_MEMORY_BYTES = ${WORKER_RECYCLE_MEMORY_BYTES};
const MAX_MEMORY_BYTES = ${WORKER_MAX_MEMORY_BYTES};
const MAX_REPLY_BYTES = ${MAX_WORKER_REPLY_BYTES};
const NAME_COUNT = ${NAME_COUNT};
const DISABLED_LANG_IDS = new Set([${DISABLED_LANG_IDS.join(',')}]);
const FUEL_BASE = ${FUEL_BASE};
const FUEL_PER_BYTE = ${FUEL_PER_BYTE};
const ID_START_ONLY = new Set([${startList}]);
const ID_CONTINUE_ONLY = new Set([${contList}]);
const RE_ID_START = /^\\p{ID_Start}/u;
const RE_ID_CONTINUE = /^[\\u200C\\u200D\\p{ID_Continue}]/u;
const DEC = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

let compiledModule = null;
// Dedicated one-shot instance for OP_HIGHLIGHT only (never touched by liveStage/liveInitDoc,
// whose allocator init lives in global 83). OP_HIGHLIGHT_LINES uses a fresh isolated instance.
let oneShotEx = null;
let poisoned = false;
let msgChain = Promise.resolve();

function decodeChar(memRef, ptr, len) {
  if (!memRef) return '';
  const uptr = ptr >>> 0;
  const ulen = len >>> 0;
  const buf = memRef.buffer;
  if (ulen === 0 || uptr + ulen > buf.byteLength) return '';
  try {
    return DEC.decode(new Uint8Array(buf, uptr, ulen));
  } catch (_) {
    return '';
  }
}

function validateExports(e) {
  return Boolean(
    e &&
    e.memory instanceof WebAssembly.Memory &&
    typeof e.liveStage === 'function' &&
    typeof e.liveInitDoc === 'function' &&
    typeof e.liveApplyEdits === 'function' &&
    typeof e.liveRun === 'function' &&
    typeof e.liveLineCount === 'function' &&
    typeof e.liveLineLen === 'function' &&
    typeof e.liveLineByteLen === 'function' &&
    typeof e.liveLineTextPtr === 'function' &&
    typeof e.liveLineFlags === 'function' &&
    typeof e.liveLineTokPtr === 'function' &&
    typeof e.liveLineTokCount === 'function' &&
    typeof e.liveChangesPtr === 'function' &&
    typeof e.liveStats === 'function' &&
    typeof e.highlight === 'function' &&
    typeof e.highlightStream === 'function' &&
    e.inputPtr != null &&
    Number.isInteger(Number(e.inputPtr.value))
  );
}

const EXPECTED_DISABLED_ALIASES = ${JSON.stringify(EXPECTED_DISABLED_ALIASES)};
function disableEmbeddedAliases(mem) {
  const base = ${ALIAS_TABLE_OFFSET};
  const hdr = 40;
  const total = ${ALIAS_TABLE_LEN};
  if (!mem || mem.byteLength < base + total) return false;
  const dv = new DataView(mem.buffer, mem.byteOffset, mem.byteLength);
  if (dv.getUint16(base, true) !== hdr || dv.getUint16(base + hdr - 2, true) !== total) return false;
  const targets = [];
  const seen = EXPECTED_DISABLED_ALIASES.map(() => false);
  for (let len = 0; len < 19; len++) {
    const start = dv.getUint16(base + len * 2, true);
    const end = dv.getUint16(base + (len + 1) * 2, true);
    const stride = len + 1;
    if (end < start || end > total || (end - start) % stride !== 0) return false;
    for (let off = start; off < end; off += stride) {
      const id = mem[base + off];
      if (!DISABLED_LANG_IDS.has(id)) continue;
      let slot = -1;
      for (let j = 0; j < EXPECTED_DISABLED_ALIASES.length; j++) {
        const exp = EXPECTED_DISABLED_ALIASES[j];
        if (exp[0] !== id || exp[1].length !== len) continue;
        let eq = true;
        for (let k = 0; k < len; k++) {
          if (mem[base + off + 1 + k] !== exp[1].charCodeAt(k)) { eq = false; break; }
        }
        if (eq) { slot = j; break; }
      }
      if (slot < 0 || seen[slot]) return false;
      seen[slot] = true;
      targets.push(base + off);
    }
  }
  if (targets.length !== EXPECTED_DISABLED_ALIASES.length) return false;
  for (let i = 0; i < targets.length; i++) mem[targets[i]] = 0;
  return true;
}

async function instantiateIsolated() {
  if (!compiledModule) return null;
  let memRef = null;
  const imports = {
    env: {
      is_id_start(ptr, len) {
        const s = decodeChar(memRef, ptr, len);
        if (!s) return 0;
        const cp = s.codePointAt(0);
        return (RE_ID_START.test(s) || ID_START_ONLY.has(cp)) ? 1 : 0;
      },
      is_id_continue(ptr, len) {
        const s = decodeChar(memRef, ptr, len);
        if (!s) return 0;
        const cp = s.codePointAt(0);
        return (RE_ID_CONTINUE.test(s) || ID_CONTINUE_ONLY.has(cp)) ? 1 : 0;
      },
      fence_language() { return 0; },
      fence_lex() { return 0; },
      lex_line() { return 0; },
    },
  };
  const instantiated = await WebAssembly.instantiate(compiledModule, imports);
  const instance = instantiated && instantiated.exports ? instantiated : instantiated.instance;
  const e = instance && instance.exports;
  if (!validateExports(e)) return null;
  if (!(e.fuel instanceof WebAssembly.Global)) return null;
  if (!disableEmbeddedAliases(new Uint8Array(e.memory.buffer))) return null;
  memRef = e.memory;
  return withFuel(e);
}

// The module was instrumented by instrumentHighlightsFuel on the main thread: refill its fuel
// before every call so a lexer that never returns traps (ERR_TRAPPED) instead of hanging.
function withFuel(e) {
  const fuel = e.fuel;
  const memory = e.memory;
  const out = { memory, inputPtr: e.inputPtr, fuel };
  for (const name of Object.keys(e)) {
    const f = e[name];
    if (typeof f !== 'function') continue;
    out[name] = function () {
      fuel.value = Math.min(FUEL_BASE + FUEL_PER_BYTE * memory.buffer.byteLength, 0x7fffffff);
      return f.apply(undefined, arguments);
    };
  }
  return out;
}

async function maybeRecycleOneShot(force) {
  if (!compiledModule) return;
  if (force || !oneShotEx || oneShotEx.memory.buffer.byteLength > RECYCLE_MEMORY_BYTES) {
    oneShotEx = null;
    try {
      const fresh = await instantiateIsolated();
      if (!fresh) {
        poisoned = true;
        return;
      }
      oneShotEx = fresh;
      poisoned = false;
    } catch (_) {
      oneShotEx = null;
      poisoned = true;
    }
  }
}

function makeReply(kind, id, payload) {
  const len = payload ? payload.byteLength : 0;
  const out = new Uint8Array(16 + len);
  const dv = new DataView(out.buffer);
  out[0] = 0x52; out[1] = 0x57; out[2] = 0x30; out[3] = 0x31;
  out[4] = 1; out[5] = kind;
  dv.setUint16(6, 0, true);
  dv.setUint32(8, id >>> 0, true);
  dv.setUint32(12, len >>> 0, true);
  if (len > 0) out.set(payload, 16);
  return out;
}

function sendOk(id, payload) {
  const frame = makeReply(2, id, payload);
  self.postMessage({ kind: 'res', frame: frame.buffer, fatal: false }, [frame.buffer]);
}

function sendErr(id, code, fatal) {
  const frame = makeReply(3, id, new Uint8Array([code]));
  self.postMessage({ kind: 'res', frame: frame.buffer, fatal: Boolean(fatal) }, [frame.buffer]);
}

function ensureCapacityCapped(ex, need) {
  if (need > MAX_MEMORY_BYTES) return false;
  const cur = ex.memory.buffer.byteLength;
  if (cur >= need) return true;
  const delta = Math.ceil((need - cur) / PAGE);
  let prev = -1;
  try {
    prev = ex.memory.grow(delta);
  } catch (_) {
    prev = -1;
  }
  return prev >= 0 && ex.memory.buffer.byteLength <= MAX_MEMORY_BYTES;
}

async function handleHighlight(id, body) {
  if (body.byteLength < 8) return sendErr(id, ERR_REJECTED, false);
  const langId = body[1];
  const dv = new DataView(body.buffer, body.byteOffset, body.byteLength);
  if (langId === 0 || langId >= NAME_COUNT || DISABLED_LANG_IDS.has(langId) || dv.getUint16(2, true) !== 0) {
    return sendErr(id, ERR_REJECTED, false);
  }
  const srcLen = dv.getUint32(4, true);
  if (body.byteLength - 8 !== srcLen) return sendErr(id, ERR_REJECTED, false);
  if (srcLen === 0) return sendOk(id, null);

  if (!oneShotEx) {
    await maybeRecycleOneShot(true);
    if (!oneShotEx || poisoned) return sendErr(id, ERR_TRAPPED, true);
  }
  const ex = oneShotEx;
  const inputPtr = Number(ex.inputPtr.value) >>> 0;
  const need = Math.ceil((inputPtr + srcLen + SLACK) / PAGE) * PAGE;
  if (!ensureCapacityCapped(ex, need)) {
    await maybeRecycleOneShot(true);
    return sendErr(id, ERR_OVER_MEMORY, false);
  }
  const u8 = new Uint8Array(ex.memory.buffer);
  u8.set(body.subarray(8, 8 + srcLen), inputPtr);
  u8[inputPtr + srcLen] = 0;
  u8[0] = langId;
  u8[1] = RECORDS;
  new DataView(ex.memory.buffer).setUint32(2, srcLen >>> 0, true);

  ex.highlight();

  const memBytes = ex.memory.buffer.byteLength;
  if (memBytes > MAX_MEMORY_BYTES) {
    await maybeRecycleOneShot(true);
    return sendErr(id, ERR_OVER_MEMORY, false);
  }
  const outDv = new DataView(ex.memory.buffer);
  const outPtr = outDv.getUint32(6, true);
  const outLen = outDv.getUint32(10, true);
  if (outLen > MAX_REPLY_BYTES || (outLen & 7) !== 0 || outPtr + outLen > memBytes) {
    await maybeRecycleOneShot(true);
    return sendErr(id, ERR_REJECTED, false);
  }
  const payload = outLen > 0
    ? new Uint8Array(ex.memory.buffer, outPtr, outLen)
    : null;
  sendOk(id, payload);
  await maybeRecycleOneShot(false);
}

async function handleHighlightLines(id, body) {
  if (body.byteLength < 8) return sendErr(id, ERR_REJECTED, false);
  const langId = body[1];
  const dv = new DataView(body.buffer, body.byteOffset, body.byteLength);
  if (langId === 0 || langId >= NAME_COUNT || DISABLED_LANG_IDS.has(langId) || dv.getUint16(2, true) !== 0) {
    return sendErr(id, ERR_REJECTED, false);
  }
  const srcLen = dv.getUint32(4, true);
  if (body.byteLength - 8 !== srcLen || srcLen > MAX_MEMORY_BYTES / 2) {
    return sendErr(id, srcLen > MAX_MEMORY_BYTES / 2 ? ERR_OVER_MEMORY : ERR_REJECTED, false);
  }

  // Fresh isolated instance per live line-table job so global 83 allocator state never collides
  // across documents or with OP_HIGHLIGHT's one-shot instance.
  const ex = await instantiateIsolated();
  if (!ex) return sendErr(id, ERR_TRAPPED, true);

  const ptr = ex.liveStage(srcLen | 0) >>> 0;
  if (ex.memory.buffer.byteLength > MAX_MEMORY_BYTES || ptr + srcLen > ex.memory.buffer.byteLength) {
    return sendErr(id, ERR_OVER_MEMORY, false);
  }
  if (srcLen > 0) {
    new Uint8Array(ex.memory.buffer).set(body.subarray(8, 8 + srcLen), ptr);
  }
  ex.liveInitDoc(ptr | 0, srcLen | 0, langId | 0);
  while ((ex.liveStats(STAT_PENDING) | 0) !== 0) {
    ex.liveRun(256, 0, 0);
    if (ex.memory.buffer.byteLength > MAX_MEMORY_BYTES) {
      return sendErr(id, ERR_OVER_MEMORY, false);
    }
  }

  const lineCount = ex.liveLineCount() >>> 0;
  const memBytes = ex.memory.buffer.byteLength;
  let total = 4;
  const meta = new Array(lineCount);
  for (let i = 0; i < lineCount; i++) {
    const flags = ex.liveLineFlags(i | 0) & 0xff;
    const tokCount = ex.liveLineTokCount(i | 0) >>> 0;
    const tokPtr = tokCount > 0 ? (ex.liveLineTokPtr(i | 0) >>> 0) : 0;
    const wide = (flags & FLAG_WIDE32) !== 0;
    const byteLen = tokCount * (wide ? 8 : 4);
    if (tokPtr + byteLen > memBytes) {
      return sendErr(id, ERR_REJECTED, false);
    }
    total += 5 + byteLen;
    if (total > MAX_REPLY_BYTES) {
      return sendErr(id, ERR_OVER_MEMORY, false);
    }
    meta[i] = { flags, tokCount, tokPtr, byteLen };
  }
  const out = new Uint8Array(total);
  const odv = new DataView(out.buffer);
  odv.setUint32(0, lineCount >>> 0, true);
  let off = 4;
  const guest = new Uint8Array(ex.memory.buffer);
  for (let i = 0; i < lineCount; i++) {
    const m = meta[i];
    out[off++] = m.flags;
    odv.setUint32(off, m.tokCount >>> 0, true);
    off += 4;
    if (m.byteLen > 0) {
      out.set(guest.subarray(m.tokPtr, m.tokPtr + m.byteLen), off);
      off += m.byteLen;
    }
  }
  sendOk(id, out);
}

async function processMessage(ev) {
  const msg = ev && ev.data;
  if (!msg || typeof msg !== 'object') return;
  if (msg.kind === 'init') {
    compiledModule = msg.module || null;
    oneShotEx = null;
    poisoned = false;
    try {
      const fresh = await instantiateIsolated();
      if (!fresh) {
        self.postMessage({ kind: 'init_err' });
        return;
      }
      oneShotEx = fresh;
      self.postMessage({ kind: 'ready' });
    } catch (_) {
      oneShotEx = null;
      self.postMessage({ kind: 'init_err' });
    }
    return;
  }
  if (msg.kind === 'req') {
    if (!(msg.frame instanceof ArrayBuffer) || msg.frame.byteLength < 16) return;
    const raw = new Uint8Array(msg.frame);
    if (
      raw[0] !== 0x52 || raw[1] !== 0x57 || raw[2] !== 0x30 || raw[3] !== 0x31 ||
      raw[4] !== 1 || raw[5] !== 1
    ) {
      return;
    }
    const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    if (dv.getUint16(6, true) !== 0) return;
    const id = dv.getUint32(8, true);
    const inLen = dv.getUint32(12, true);
    if (id === 0 || inLen !== raw.byteLength - 16 || inLen === 0) {
      if (id !== 0) sendErr(id, ERR_REJECTED, false);
      return;
    }
    if (!compiledModule || poisoned) {
      sendErr(id, ERR_TRAPPED, true);
      return;
    }
    const body = raw.subarray(16);
    const op = body[0];
    try {
      if (op === OP_HIGHLIGHT) await handleHighlight(id, body);
      else if (op === OP_HIGHLIGHT_LINES) await handleHighlightLines(id, body);
      else sendErr(id, ERR_REJECTED, false);
    } catch (_) {
      oneShotEx = null;
      poisoned = true;
      sendErr(id, ERR_TRAPPED, true);
    }
  }
}

self.onmessage = (ev) => {
  msgChain = msgChain.then(() => processMessage(ev)).catch(() => {});
};
`;
}

function revokeWorkerUrl(handle) {
    if (!handle || handle.revoked || !handle.url) return;
    handle.revoked = true;
    try {
        if (typeof globalThis.URL?.revokeObjectURL === 'function') {
            globalThis.URL.revokeObjectURL(handle.url);
        }
    } catch {}
    handle.url = null;
}

export function spawnHighlightsWorker(module, onReady, onInitErr, onReply, onError) {
    if (!supportsHighlightsWorker() || !module) {
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }
    let url = null;
    try {
        const blob = new Blob([buildHighlightsWorkerScript()], { type: 'application/javascript' });
        url = URL.createObjectURL(blob);
    } catch {
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }

    let worker = null;
    try {
        worker = new Worker(url);
    } catch {
        try { URL.revokeObjectURL(url); } catch {}
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }

    const handle = { worker, url, revoked: false, terminated: false };

    worker.onmessage = (ev) => {
        if (handle.terminated) return;
        const msg = ev && ev.data;
        if (!msg || typeof msg !== 'object') return;
        if (msg.kind === 'ready') {
            revokeWorkerUrl(handle);
            if (typeof onReady === 'function') onReady();
            return;
        }
        if (msg.kind === 'init_err') {
            terminateHighlightsWorker(handle);
            if (typeof onInitErr === 'function') onInitErr();
            return;
        }
        if (msg.kind === 'res' && msg.frame instanceof ArrayBuffer) {
            if (typeof onReply === 'function') onReply(new Uint8Array(msg.frame), Boolean(msg.fatal));
        }
    };

    worker.onerror = () => {
        if (handle.terminated) return;
        terminateHighlightsWorker(handle);
        if (typeof onError === 'function') onError();
    };

    worker.onmessageerror = () => {
        if (handle.terminated) return;
        terminateHighlightsWorker(handle);
        if (typeof onError === 'function') onError();
    };

    try {
        worker.postMessage({ kind: 'init', module });
    } catch {
        terminateHighlightsWorker(handle);
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }

    return handle;
}

export function postHighlightsWorkerRequest(handle, frame) {
    if (!handle || handle.terminated || !handle.worker) return false;
    try {
        const view = frame instanceof Uint8Array
            ? frame
            : ArrayBuffer.isView(frame)
                ? new Uint8Array(frame.buffer, frame.byteOffset, frame.byteLength)
                : new Uint8Array(frame);
        const copy = new Uint8Array(view.byteLength);
        copy.set(view);
        handle.worker.postMessage({ kind: 'req', frame: copy.buffer }, [copy.buffer]);
        return true;
    } catch {
        return false;
    }
}

export function terminateHighlightsWorker(handle) {
    if (!handle || handle.terminated) return;
    handle.terminated = true;
    if (handle.worker) {
        try { handle.worker.onmessage = null; } catch {}
        try { handle.worker.onerror = null; } catch {}
        try { handle.worker.onmessageerror = null; } catch {}
        try { handle.worker.terminate(); } catch {}
        handle.worker = null;
    }
    revokeWorkerUrl(handle);
}

export function scheduleHighlightsTimer(ms, callback) {
    return setTimeout(callback, Math.max(0, ms | 0)) | 0;
}

export function cancelHighlightsTimer(id) {
    clearTimeout(id);
}