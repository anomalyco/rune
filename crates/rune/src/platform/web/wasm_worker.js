// Reusable browser Web Worker host for separately built `.wasm` modules.
//
// - Fetches a `.wasm` binary with `AbortController`, timeout, HTML-MIME rejection,
//   `Content-Length` pre-check, streaming chunk byte-cap enforcement, and `\0asm` validation.
// - Instantiates the `.wasm` module inside a dedicated `Worker` created from an inline `Blob`
//   URL, always revoking the `Blob` URL cleanly on error or `terminate()`.
// - Communicates via validated 16-byte little-endian `RW01` binary frames transferred as
//   `ArrayBuffer`s both ways (no `SharedArrayBuffer`, no COOP/COEP required).

export const WIRE_MAGIC_0 = 0x52; // 'R'
export const WIRE_MAGIC_1 = 0x57; // 'W'
export const WIRE_MAGIC_2 = 0x30; // '0'
export const WIRE_MAGIC_3 = 0x31; // '1'
export const WIRE_VERSION = 1;
export const WIRE_HEADER_BYTES = 16;
export const WIRE_KIND_REQUEST = 1;
export const WIRE_KIND_REPLY_OK = 2;
export const WIRE_KIND_REPLY_ERR = 3;
export const RW_ABI_EXPORT = 'rw_abi';
export const RW_ABI_VERSION = 1;

const MIN_WASM_BYTES = 8;
const EXPORT_NAME_RE = /^[A-Za-z_$][A-Za-z0-9_$]{0,127}$/;

export function isValidExportName(name) {
    return typeof name === 'string' && EXPORT_NAME_RE.test(name);
}

export function isValidWasmBytes(bytes, maxBytes) {
    if (!(bytes instanceof Uint8Array)) return false;
    const len = bytes.byteLength;
    if (len < MIN_WASM_BYTES || (typeof maxBytes === 'number' && len > maxBytes)) return false;
    return bytes[0] === 0x00 && bytes[1] === 0x61 && bytes[2] === 0x73 && bytes[3] === 0x6d;
}

function copyNonSharedBytes(bytes) {
    const view = bytes instanceof Uint8Array
        ? bytes
        : ArrayBuffer.isView(bytes)
            ? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
            : new Uint8Array(bytes);
    const copy = new Uint8Array(view.byteLength);
    copy.set(view);
    return copy;
}

export function encodeWireFrame(kind, requestId, payload) {
    const id = requestId >>> 0;
    if (id === 0) throw new RangeError('requestId must be non-zero');
    const body = payload ? copyNonSharedBytes(payload) : new Uint8Array(0);
    const out = new Uint8Array(WIRE_HEADER_BYTES + body.byteLength);
    const dv = new DataView(out.buffer);
    out[0] = WIRE_MAGIC_0;
    out[1] = WIRE_MAGIC_1;
    out[2] = WIRE_MAGIC_2;
    out[3] = WIRE_MAGIC_3;
    out[4] = WIRE_VERSION;
    out[5] = kind & 0xff;
    dv.setUint16(6, 0, true);
    dv.setUint32(8, id, true);
    dv.setUint32(12, body.byteLength >>> 0, true);
    if (body.byteLength > 0) out.set(body, WIRE_HEADER_BYTES);
    return out;
}

export function decodeWireFrame(bytes, maxPayloadBytes) {
    if (!(bytes instanceof Uint8Array) || bytes.byteLength < WIRE_HEADER_BYTES) {
        return { ok: false, error: 'too_short' };
    }
    if (
        bytes[0] !== WIRE_MAGIC_0 ||
        bytes[1] !== WIRE_MAGIC_1 ||
        bytes[2] !== WIRE_MAGIC_2 ||
        bytes[3] !== WIRE_MAGIC_3
    ) {
        return { ok: false, error: 'bad_magic' };
    }
    if (bytes[4] !== WIRE_VERSION) {
        return { ok: false, error: 'unsupported_version' };
    }
    const kind = bytes[5];
    if (kind !== WIRE_KIND_REQUEST && kind !== WIRE_KIND_REPLY_OK && kind !== WIRE_KIND_REPLY_ERR) {
        return { ok: false, error: 'invalid_kind' };
    }
    const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (dv.getUint16(6, true) !== 0) {
        return { ok: false, error: 'non_zero_reserved' };
    }
    const requestId = dv.getUint32(8, true);
    if (requestId === 0) {
        return { ok: false, error: 'zero_request_id' };
    }
    const declared = dv.getUint32(12, true);
    if (typeof maxPayloadBytes === 'number' && declared > maxPayloadBytes) {
        return { ok: false, error: 'payload_too_large', requestId, declared };
    }
    const actual = bytes.byteLength - WIRE_HEADER_BYTES;
    if (actual !== declared) {
        return { ok: false, error: 'length_mismatch', requestId, declared, actual };
    }
    return {
        ok: true,
        kind,
        requestId,
        payload: bytes.subarray(WIRE_HEADER_BYTES),
    };
}

export function buildWorkerScript({ alloc, call, outPtr, memory, maxInputBytes, maxOutputBytes }) {
    if (
        !isValidExportName(alloc) ||
        !isValidExportName(call) ||
        !isValidExportName(outPtr) ||
        !isValidExportName(memory)
    ) {
        throw new Error('invalid wasm export identifier');
    }
    const maxIn = Math.max(1, maxInputBytes >>> 0);
    const maxOut = Math.max(1, maxOutputBytes >>> 0);
    return `
const ALLOC = ${JSON.stringify(alloc)};
const CALL = ${JSON.stringify(call)};
const OUT_PTR = ${JSON.stringify(outPtr)};
const MEMORY = ${JSON.stringify(memory)};
const ABI_EXPORT = ${JSON.stringify(RW_ABI_EXPORT)};
const ABI_VERSION = ${RW_ABI_VERSION};
const MAX_IN = ${maxIn};
const MAX_OUT = ${maxOut};
let inst = null;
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
function readUleb(bytes, pos, end) {
  let val = 0;
  let shift = 0;
  while (true) {
    if (pos >= end) return null;
    const b = bytes[pos++];
    if (shift === 28 && (b & 0xf0) !== 0) return null;
    val = (val | ((b & 0x7f) << shift)) >>> 0;
    if ((b & 0x80) === 0) return [val, pos];
    shift += 7;
  }
}
function skipValtype(bytes, pos, end) {
  if (pos >= end) return -1;
  const t = bytes[pos];
  if ((t >= 0x69 && t <= 0x74) || (t >= 0x7b && t <= 0x7f)) return pos + 1;
  if (t === 0x63 || t === 0x64) {
    if (pos + 1 < end && bytes[pos + 1] >= 0x69 && bytes[pos + 1] <= 0x74) return pos + 2;
    // Concrete heaptype is non-negative s33: 1..=5 bytes, 5th byte < 0x10 (readUleb), final bit 6 clear.
    const next = readUleb(bytes, pos + 1, end);
    return next && (bytes[next[1] - 1] & 0x40) === 0 ? next[1] : -1;
  }
  return -1;
}
function hasValidAbiSignature(src) {
  const bytes = src instanceof ArrayBuffer
    ? new Uint8Array(src)
    : ArrayBuffer.isView(src)
      ? new Uint8Array(src.buffer, src.byteOffset, src.byteLength)
      : null;
  if (!bytes || bytes.byteLength < 8) return false;
  let pos = 8;
  let typeSec = null;
  let funcSec = null;
  let expSec = null;
  let seenImport = false;
  while (pos < bytes.byteLength) {
    const id = bytes[pos++];
    const lenStep = readUleb(bytes, pos, bytes.byteLength);
    if (!lenStep) return false;
    const start = lenStep[1];
    const end = start + lenStep[0];
    if (end > bytes.byteLength) return false;
    if (id === 1) {
      if (typeSec) return false;
      typeSec = [start, end];
    } else if (id === 2) {
      if (seenImport) return false;
      seenImport = true;
      const cnt = readUleb(bytes, start, end);
      if (!cnt || cnt[0] !== 0 || cnt[1] !== end) return false;
    } else if (id === 3) {
      if (funcSec) return false;
      funcSec = [start, end];
    } else if (id === 7) {
      if (expSec) return false;
      expSec = [start, end];
    }
    pos = end;
  }
  if (!typeSec || !funcSec || !expSec) return false;
  let step = readUleb(bytes, expSec[0], expSec[1]);
  if (!step) return false;
  const expCount = step[0];
  let ep = step[1];
  let funcIdx = -1;
  for (let i = 0; i < expCount; i++) {
    step = readUleb(bytes, ep, expSec[1]);
    if (!step) return false;
    const nLen = step[0];
    const nStart = step[1];
    const nEnd = nStart + nLen;
    if (nEnd >= expSec[1]) return false;
    const kind = bytes[nEnd];
    step = readUleb(bytes, nEnd + 1, expSec[1]);
    if (!step) return false;
    ep = step[1];
    if (nLen === ABI_EXPORT.length) {
      let eq = true;
      for (let k = 0; k < nLen; k++) {
        if (bytes[nStart + k] !== ABI_EXPORT.charCodeAt(k)) { eq = false; break; }
      }
      if (eq) {
        if (kind !== 0x00 || funcIdx !== -1) return false;
        funcIdx = step[0];
      }
    }
  }
  if (ep !== expSec[1] || funcIdx === -1) return false;
  step = readUleb(bytes, funcSec[0], funcSec[1]);
  if (!step) return false;
  const funcCount = step[0];
  let fp = step[1];
  let typeIdx = -1;
  for (let i = 0; i < funcCount; i++) {
    step = readUleb(bytes, fp, funcSec[1]);
    if (!step) return false;
    if (i === funcIdx) typeIdx = step[0];
    fp = step[1];
  }
  if (fp !== funcSec[1] || typeIdx === -1) return false;
  step = readUleb(bytes, typeSec[0], typeSec[1]);
  if (!step) return false;
  const typeCount = step[0];
  let tp = step[1];
  let ok = false;
  for (let i = 0; i < typeCount; i++) {
    if (tp >= typeSec[1] || bytes[tp++] !== 0x60) return false;
    step = readUleb(bytes, tp, typeSec[1]);
    if (!step) return false;
    const pCount = step[0];
    tp = step[1];
    for (let p = 0; p < pCount; p++) {
      tp = skipValtype(bytes, tp, typeSec[1]);
      if (tp < 0) return false;
    }
    step = readUleb(bytes, tp, typeSec[1]);
    if (!step) return false;
    const rCount = step[0];
    tp = step[1];
    const rStart = tp;
    for (let r = 0; r < rCount; r++) {
      tp = skipValtype(bytes, tp, typeSec[1]);
      if (tp < 0) return false;
    }
    if (i === typeIdx) {
      ok = pCount === 0 && rCount === 1 && tp - rStart === 1 && bytes[rStart] === 0x7f;
    }
  }
  return tp === typeSec[1] && ok;
}
function sendReply(kind, id, payload, fatal) {
  const frame = makeReply(kind, id, payload);
  self.postMessage(
    fatal ? { kind: 'res', frame: frame.buffer, fatal: true } : { kind: 'res', frame: frame.buffer },
    [frame.buffer],
  );
}
self.onmessage = async (ev) => {
  const msg = ev && ev.data;
  if (!msg || typeof msg !== 'object') return;
  if (msg.kind === 'init') {
    inst = null;
    try {
      let mod;
      try {
        mod = await WebAssembly.compile(msg.wasm);
      } catch (err) {
        if (err instanceof WebAssembly.CompileError) {
          self.postMessage({ kind: 'invalid_module', reason: 'compile' });
          return;
        }
        throw err;
      }
      if (WebAssembly.Module.imports(mod).length > 0) {
        self.postMessage({ kind: 'invalid_module', reason: 'imports' });
        return;
      }
      let hasAlloc = false;
      let hasCall = false;
      let hasOutPtr = false;
      let hasMemory = false;
      let hasAbi = false;
      let badAbi = false;
      for (const entry of WebAssembly.Module.exports(mod)) {
        if (entry.name === ALLOC && entry.kind === 'function') hasAlloc = true;
        if (entry.name === CALL && entry.kind === 'function') hasCall = true;
        if (entry.name === OUT_PTR && entry.kind === 'function') hasOutPtr = true;
        if (entry.name === MEMORY && entry.kind === 'memory') hasMemory = true;
        if (entry.name === ABI_EXPORT) {
          if (entry.kind === 'function') hasAbi = true;
          else badAbi = true;
        }
      }
      if (!hasAlloc || !hasCall || !hasOutPtr || !hasMemory) {
        self.postMessage({ kind: 'invalid_module', reason: 'missing_exports' });
        return;
      }
      if (badAbi || (hasAbi && !hasValidAbiSignature(msg.wasm))) {
        self.postMessage({ kind: 'invalid_module', reason: 'abi_invalid' });
        return;
      }
      const instance = await WebAssembly.instantiate(mod, {});
      const ex = instance && instance.exports;
      if (
        !ex ||
        typeof ex[ALLOC] !== 'function' ||
        typeof ex[CALL] !== 'function' ||
        typeof ex[OUT_PTR] !== 'function' ||
        !(ex[MEMORY] instanceof WebAssembly.Memory)
      ) {
        self.postMessage({ kind: 'invalid_module', reason: 'missing_exports' });
        return;
      }
      if (hasAbi) {
        const abiFn = ex[ABI_EXPORT];
        if (typeof abiFn !== 'function' || abiFn.length !== 0) {
          self.postMessage({ kind: 'invalid_module', reason: 'abi_invalid' });
          return;
        }
        let abiVersion;
        try {
          abiVersion = abiFn();
        } catch (_) {
          self.postMessage({ kind: 'invalid_module', reason: 'abi_invalid' });
          return;
        }
        if (abiVersion !== ABI_VERSION) {
          self.postMessage({ kind: 'invalid_module', reason: 'abi_mismatch' });
          return;
        }
      }
      inst = instance;
      self.postMessage({ kind: 'ready' });
    } catch (_) {
      inst = null;
      self.postMessage({ kind: 'init_err' });
    }
    return;
  }
  if (msg.kind === 'req') {
    if (!(msg.frame instanceof ArrayBuffer) || msg.frame.byteLength < 16) return;
    const raw = new Uint8Array(msg.frame);
    if (raw[0] !== 0x52 || raw[1] !== 0x57 || raw[2] !== 0x30 || raw[3] !== 0x31 || raw[4] !== 1 || raw[5] !== 1) return;
    const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    if (dv.getUint16(6, true) !== 0) return;
    const id = dv.getUint32(8, true);
    const inLen = dv.getUint32(12, true);
    if (id === 0 || inLen !== raw.byteLength - 16 || inLen > MAX_IN) {
      if (id !== 0) sendReply(3, id, null);
      return;
    }
    if (!inst) {
      sendReply(3, id, null, true);
      return;
    }
    try {
      const ex = inst.exports;
      const mem = ex[MEMORY];
      if (inLen > 0) {
        const ptr = ex[ALLOC](inLen) >>> 0;
        if (!ptr || ptr + inLen > mem.buffer.byteLength) {
          sendReply(3, id, null);
          return;
        }
        new Uint8Array(mem.buffer, ptr, inLen).set(raw.subarray(16));
      }
      const outLen = ex[CALL](inLen) >>> 0;
      if (outLen > MAX_OUT) {
        sendReply(3, id, null);
        return;
      }
      if (outLen === 0) {
        sendReply(2, id, null);
        return;
      }
      const op = ex[OUT_PTR]() >>> 0;
      if (!op || op + outLen > mem.buffer.byteLength) {
        sendReply(3, id, null);
        return;
      }
      const copy = new Uint8Array(mem.buffer, op, outLen).slice();
      sendReply(2, id, copy);
    } catch (_) {
      inst = null;
      sendReply(3, id, null, true);
    }
  }
};
`;
}

function isHtmlContentType(headers) {
    if (!headers || typeof headers.get !== 'function') return false;
    const raw = headers.get('content-type');
    if (typeof raw !== 'string') return false;
    const mime = raw.split(';')[0].trim().toLowerCase();
    return mime === 'text/html' || mime === 'application/xhtml+xml';
}

function parseContentLength(headers) {
    if (!headers || typeof headers.get !== 'function') return null;
    const raw = headers.get('content-length');
    if (typeof raw !== 'string') return null;
    let maxVal = null;
    for (const part of raw.split(',')) {
        const trimmed = part.trim();
        if (!/^\d+$/.test(trimmed)) continue;
        const n = Number(trimmed);
        if (!Number.isNaN(n) && (maxVal === null || n > maxVal)) maxVal = n;
    }
    return maxVal;
}

function cancelBodyQuietly(body) {
    if (body && typeof body.cancel === 'function') {
        try { Promise.resolve(body.cancel()).catch(() => {}); } catch {}
    }
}

export function fetchWasmModule(url, maxBytes, timeoutMs, onDone, pinned = false) {
    const cap = Math.max(MIN_WASM_BYTES, maxBytes >>> 0);
    const timeout = Math.max(1, timeoutMs >>> 0);
    // When pinned, forward any bounded (<= cap) payload to Rust so `verify_wasm_bytes`
    // classifies short or bad-magic responses as `Integrity` instead of `FetchFailed`.
    const allowUnvalidated = Boolean(pinned);
    const controller = typeof globalThis.AbortController === 'function' ? new AbortController() : null;
    let aborted = false;
    let settled = false;
    let activeReader = null;
    let timer = null;
    let lastError = null;

    const finish = (bytes, error = null) => {
        if (settled) return;
        settled = true;
        if (error !== null) lastError = error;
        if (timer !== null) {
            try { clearTimeout(timer); } catch {}
            timer = null;
        }
        if (!aborted && typeof onDone === 'function') {
            try { onDone(bytes); } catch {}
        }
    };

    const cancelActiveReader = () => {
        if (!activeReader) return;
        const reader = activeReader;
        activeReader = null;
        try { Promise.resolve(reader.cancel()).catch(() => {}); } catch {}
        try { reader.releaseLock(); } catch {}
    };

    const abort = () => {
        if (aborted) return;
        aborted = true;
        if (timer !== null) {
            try { clearTimeout(timer); } catch {}
            timer = null;
        }
        cancelActiveReader();
        if (controller) {
            try { controller.abort(); } catch {}
        }
        settled = true;
    };

    const run = async () => {
        if (typeof globalThis.fetch !== 'function') {
            finish(null);
            return;
        }
        timer = setTimeout(() => {
            cancelActiveReader();
            if (controller) {
                try { controller.abort(); } catch {}
            }
            finish(null);
        }, timeout);

        try {
            const init = controller ? { signal: controller.signal } : undefined;
            const resp = await globalThis.fetch(url, init);
            if (aborted || settled) {
                cancelBodyQuietly(resp?.body);
                return;
            }
            if (!resp || !resp.ok || isHtmlContentType(resp.headers)) {
                cancelBodyQuietly(resp?.body);
                finish(null);
                return;
            }
            const declared = parseContentLength(resp.headers);
            if (declared !== null && declared > cap) {
                cancelBodyQuietly(resp.body);
                if (controller) { try { controller.abort(); } catch {} }
                finish(null, new Error('wasm response Content-Length exceeds max_wasm_bytes'));
                return;
            }
            let bytes = null;
            if (resp.body && typeof resp.body.getReader === 'function') {
                const reader = resp.body.getReader();
                activeReader = reader;
                const chunks = [];
                let total = 0;
                let completed = false;
                let overflow = false;
                try {
                    while (!aborted && !settled) {
                        const step = await reader.read();
                        if (aborted || settled) break;
                        if (step.done) {
                            completed = true;
                            break;
                        }
                        if (!step.value) continue;
                        const chunk = step.value instanceof Uint8Array
                            ? step.value
                            : ArrayBuffer.isView(step.value)
                                ? new Uint8Array(step.value.buffer, step.value.byteOffset, step.value.byteLength)
                                : new Uint8Array(step.value);
                        if (chunk.byteLength === 0) continue;
                        if (total + chunk.byteLength > cap) {
                            overflow = true;
                            if (controller) { try { controller.abort(); } catch {} }
                            break;
                        }
                        chunks.push(chunk);
                        total += chunk.byteLength;
                    }
                } finally {
                    if (activeReader === reader) activeReader = null;
                    if (!completed) {
                        try { await reader.cancel(); } catch {}
                    }
                    try { reader.releaseLock(); } catch {}
                }
                if (aborted || settled) return;
                if (overflow) {
                    finish(null, new Error('wasm response stream exceeds max_wasm_bytes'));
                    return;
                }
                bytes = new Uint8Array(total);
                let offset = 0;
                for (const c of chunks) {
                    bytes.set(c, offset);
                    offset += c.byteLength;
                }
            } else if (typeof resp.blob === 'function') {
                const blob = await resp.blob();
                if (aborted || settled) return;
                if (
                    !blob ||
                    typeof blob.size !== 'number' ||
                    !Number.isFinite(blob.size) ||
                    blob.size < 0 ||
                    blob.size > cap
                ) {
                    if (controller) { try { controller.abort(); } catch {} }
                    throw new Error('wasm response blob exceeds max_wasm_bytes');
                }
                if (!allowUnvalidated && blob.size < MIN_WASM_BYTES) {
                    finish(null);
                    return;
                }
                if (typeof blob.arrayBuffer !== 'function') {
                    throw new Error('wasm response blob cannot be read as ArrayBuffer');
                }
                const ab = await blob.arrayBuffer();
                if (aborted || settled) return;
                if (ab.byteLength > cap) {
                    throw new Error('wasm response buffer exceeds max_wasm_bytes');
                }
                bytes = new Uint8Array(ab);
            } else if (declared !== null && typeof resp.arrayBuffer === 'function') {
                if (!allowUnvalidated && declared < MIN_WASM_BYTES) {
                    finish(null);
                    return;
                }
                const ab = await resp.arrayBuffer();
                if (aborted || settled) return;
                if (ab.byteLength > cap) {
                    throw new Error('wasm response buffer exceeds max_wasm_bytes');
                }
                bytes = new Uint8Array(ab);
            } else {
                cancelBodyQuietly(resp.body);
                if (controller) { try { controller.abort(); } catch {} }
                throw new Error('unbounded non-streaming wasm response: missing body stream, blob(), and Content-Length');
            }
            finish(allowUnvalidated || isValidWasmBytes(bytes, cap) ? bytes : null);
        } catch (err) {
            finish(null, err instanceof Error ? err : new Error(String(err)));
        }
    };

    const promise = run();
    return {
        abort,
        promise,
        get error() { return lastError; },
    };
}

export function abortFetchHandle(handle) {
    if (handle && typeof handle.abort === 'function') {
        try { handle.abort(); } catch {}
    }
}

export function spawnWorker(
    wasmBytes,
    allocName,
    callName,
    outPtrName,
    memoryName,
    maxInputBytes,
    maxOutputBytes,
    onReady,
    onInitErr,
    onReply,
    onError,
    onInvalidModule,
) {
    let blobUrl = null;
    let worker = null;
    try {
        const wasmCopy = copyNonSharedBytes(wasmBytes);
        if (!isValidWasmBytes(wasmCopy, wasmCopy.byteLength)) {
            return null;
        }
        const script = buildWorkerScript({
            alloc: allocName,
            call: callName,
            outPtr: outPtrName,
            memory: memoryName,
            maxInputBytes,
            maxOutputBytes,
        });
        const BlobCtor = globalThis.Blob;
        const UrlApi = globalThis.URL;
        const WorkerCtor = globalThis.Worker;
        if (
            typeof BlobCtor !== 'function' ||
            !UrlApi ||
            typeof UrlApi.createObjectURL !== 'function' ||
            typeof WorkerCtor !== 'function'
        ) {
            return null;
        }
        const blob = new BlobCtor([script], { type: 'application/javascript' });
        blobUrl = UrlApi.createObjectURL(blob);
        worker = new WorkerCtor(blobUrl);

        // Hard transport ceiling so a rogue worker cannot OOM the host while still allowing
        // small cap breaches (`maxOutputBytes + 1`) to reach Rust wire validation cleanly.
        const maxTransportBytes = Math.max(WIRE_HEADER_BYTES + (maxOutputBytes >>> 0) + 64, 4 * 1024 * 1024);

        const handle = {
            worker,
            blobUrl,
            terminated: false,
            terminate() {
                if (this.terminated) return;
                this.terminated = true;
                try { this.worker.onmessage = null; } catch {}
                try { this.worker.onerror = null; } catch {}
                try { this.worker.terminate(); } catch {}
                if (this.blobUrl !== null) {
                    const urlToRevoke = this.blobUrl;
                    this.blobUrl = null;
                    try { globalThis.URL?.revokeObjectURL?.(urlToRevoke); } catch {}
                }
            },
        };

        worker.onmessage = (ev) => {
            if (handle.terminated) return;
            const data = ev && ev.data;
            if (!data || typeof data !== 'object') return;
            if (data.kind === 'ready') {
                if (typeof onReady === 'function') onReady();
            } else if (data.kind === 'init_err') {
                if (typeof onInitErr === 'function') onInitErr();
            } else if (data.kind === 'invalid_module') {
                if (typeof onInvalidModule === 'function') {
                    onInvalidModule(typeof data.reason === 'string' ? data.reason : '');
                } else if (typeof onInitErr === 'function') {
                    onInitErr();
                }
            } else if (data.kind === 'res' && data.frame instanceof ArrayBuffer) {
                if (data.frame.byteLength > maxTransportBytes) {
                    if (typeof onError === 'function') onError();
                    return;
                }
                if (typeof onReply === 'function') onReply(new Uint8Array(data.frame), Boolean(data.fatal));
            }
        };

        worker.onerror = () => {
            if (handle.terminated) return;
            if (typeof onError === 'function') onError();
        };

        worker.postMessage({ kind: 'init', wasm: wasmCopy.buffer }, [wasmCopy.buffer]);
        return handle;
    } catch {
        if (worker) {
            try { worker.onmessage = null; } catch {}
            try { worker.onerror = null; } catch {}
            try { worker.terminate(); } catch {}
        }
        if (blobUrl !== null) {
            try { globalThis.URL?.revokeObjectURL?.(blobUrl); } catch {}
        }
        return null;
    }
}

export function postWorkerRequest(handle, frameBytes) {
    if (!handle || handle.terminated || !handle.worker) return false;
    try {
        const copy = copyNonSharedBytes(frameBytes);
        handle.worker.postMessage({ kind: 'req', frame: copy.buffer }, [copy.buffer]);
        return true;
    } catch {
        return false;
    }
}

export function terminateWorkerHandle(handle) {
    if (handle && typeof handle.terminate === 'function') {
        handle.terminate();
    }
}

const activeTimers = new Map();
let nextTimerToken = 1;

export function scheduleTimer(ms, callback) {
    try {
        if (typeof globalThis.setTimeout !== 'function') return -1;
        const delay = Math.max(0, Math.min(2147483647, Math.ceil(Number(ms) || 0)));
        const token = nextTimerToken;
        nextTimerToken = nextTimerToken >= 0x7ffffffe ? 1 : nextTimerToken + 1;
        const raw = globalThis.setTimeout(() => {
            activeTimers.delete(token);
            if (typeof callback === 'function') callback();
        }, delay);
        activeTimers.set(token, raw);
        return token;
    } catch {
        return -1;
    }
}

export function cancelTimer(token) {
    if (typeof token !== 'number' || token < 0) return;
    const raw = activeTimers.get(token);
    if (raw === undefined) return;
    activeTimers.delete(token);
    if (typeof globalThis.clearTimeout === 'function') {
        try { globalThis.clearTimeout(raw); } catch {}
    }
}

export function nowMs() {
    return Date.now();
}