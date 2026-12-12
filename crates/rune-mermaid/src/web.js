// Dedicated off-thread Web Worker host for zero-import `mermaid.wasm` using the `RW01`
// transferable `ArrayBuffer` framing protocol (matching `crates/rune-spell/src/web.js` and
// `crates/rune/src/platform/web/wasm_worker.js`).

export const MERMAID_MAX_INPUT_BYTES = 256 * 1024;
export const MERMAID_MAX_OUTPUT_BYTES = 2 * 1024 * 1024;
export const MERMAID_REQUEST_DEADLINE_MS = 500;

export const RW01_HEADER_BYTES = 16;
export const RW01_KIND_REQUEST = 1;
export const RW01_KIND_REPLY_OK = 2;
export const RW01_KIND_REPLY_ERR = 3;
export const WORKER_ERR_REJECTED = 1;
export const WORKER_ERR_TRAPPED = 2;

let pageHideCallback = null;
let pageShowCallback = null;
let pageLifecycleInstalled = false;

// Registers Rust lifecycle callbacks invoked synchronously on browser `pagehide` and `pageshow`
// so Rust's `MermaidWorkerMachine` terminates the Worker, revokes any Blob URL, and cleanly
// respawns lazily after BFCache restore.
export function registerMermaidPageLifecycle(onPageHide, onPageShow) {
    pageHideCallback = typeof onPageHide === 'function' ? onPageHide : null;
    pageShowCallback = typeof onPageShow === 'function' ? onPageShow : null;
    if (pageLifecycleInstalled || typeof globalThis.addEventListener !== 'function') return;
    pageLifecycleInstalled = true;
    globalThis.addEventListener('pagehide', () => {
        if (typeof pageHideCallback === 'function') {
            try { pageHideCallback(); } catch {}
        }
    });
    globalThis.addEventListener('pageshow', () => {
        if (typeof pageShowCallback === 'function') {
            try { pageShowCallback(); } catch {}
        }
    });
}

export function supportsMermaidWorker() {
    return (
        typeof globalThis.Worker === 'function' &&
        typeof globalThis.Blob === 'function' &&
        typeof globalThis.URL?.createObjectURL === 'function'
    );
}

export function buildMermaidWorkerScript() {
    return `
const MAX_IN = ${MERMAID_MAX_INPUT_BYTES};
const MAX_OUT = ${MERMAID_MAX_OUTPUT_BYTES};
const ERR_REJECTED = ${WORKER_ERR_REJECTED};
const ERR_TRAPPED = ${WORKER_ERR_TRAPPED};

let ex = null;
let poisoned = false;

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
  self.postMessage({ kind: 'res', frame: frame.buffer, fatal: !!fatal }, [frame.buffer]);
}

function allocWrite(bytes) {
  if (!bytes || bytes.byteLength === 0) return { ptr: 0, len: 0 };
  const len = bytes.byteLength >>> 0;
  const ptr = ex.alloc(len) >>> 0;
  if (ptr === 0) return null;
  const mem = new Uint8Array(ex.memory.buffer);
  if (ptr + len > mem.byteLength) throw new Error('alloc oob');
  mem.set(bytes, ptr);
  return { ptr, len };
}

function freeBuf(buf) {
  if (!buf || buf.ptr === 0 || buf.len === 0) return;
  try {
    ex.dealloc(buf.ptr >>> 0, buf.len >>> 0);
  } catch (_) {
    poisoned = true;
    throw new Error('dealloc trap');
  }
}

self.onmessage = async (ev) => {
  const msg = ev && ev.data;
  if (!msg || typeof msg !== 'object') return;
  if (msg.kind === 'init') {
    try {
      const instantiated = await WebAssembly.instantiate(msg.module, {});
      const instance = instantiated && instantiated.exports ? instantiated : instantiated.instance;
      const e = instance && instance.exports;
      if (
        !e ||
        !(e.memory instanceof WebAssembly.Memory) ||
        typeof e.alloc !== 'function' ||
        typeof e.dealloc !== 'function' ||
        typeof e.out_ptr !== 'function' ||
        typeof e.handle_request !== 'function'
      ) {
        self.postMessage({ kind: 'init_err' });
        return;
      }
      ex = e;
      poisoned = false;
      self.postMessage({ kind: 'ready' });
    } catch (_) {
      ex = null;
      self.postMessage({ kind: 'init_err' });
    }
    return;
  }
  if (msg.kind === 'req') {
    if (!(msg.frame instanceof ArrayBuffer) || msg.frame.byteLength < 16) return;
    const raw = new Uint8Array(msg.frame);
    if (
      raw[0] !== 0x52 ||
      raw[1] !== 0x57 ||
      raw[2] !== 0x30 ||
      raw[3] !== 0x31 ||
      raw[4] !== 1 ||
      raw[5] !== 1
    ) {
      return;
    }
    const dv = new DataView(raw.buffer, raw.byteOffset, raw.byteLength);
    if (dv.getUint16(6, true) !== 0) return;
    const id = dv.getUint32(8, true);
    const inLen = dv.getUint32(12, true);
    if (id === 0 || inLen !== raw.byteLength - 16 || inLen === 0 || inLen > MAX_IN) {
      if (id !== 0) sendErr(id, ERR_REJECTED, false);
      return;
    }
    if (!ex || poisoned) {
      sendErr(id, ERR_TRAPPED, true);
      return;
    }
    const body = raw.subarray(16);
    let inBuf = null;
    try {
      inBuf = allocWrite(body);
      if (!inBuf) {
        sendErr(id, ERR_REJECTED, false);
        return;
      }
      const outLen = ex.handle_request(inBuf.ptr, inBuf.len) >>> 0;
      if (outLen === 0 || outLen > MAX_OUT) {
        sendErr(id, ERR_REJECTED, false);
        return;
      }
      const op = ex.out_ptr() >>> 0;
      const mem = new Uint8Array(ex.memory.buffer);
      if (op === 0 || op + outLen > mem.byteLength) {
        sendErr(id, ERR_REJECTED, false);
        return;
      }
      const copy = mem.subarray(op, op + outLen).slice();
      sendOk(id, copy);
    } catch (_) {
      ex = null;
      poisoned = true;
      sendErr(id, ERR_TRAPPED, true);
    } finally {
      if (inBuf && ex && !poisoned) {
        try {
          freeBuf(inBuf);
        } catch (_) {
          ex = null;
          poisoned = true;
        }
      }
    }
  }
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

export function spawnMermaidWorker(module, onReady, onInitErr, onReply, onError) {
    if (!supportsMermaidWorker() || !module) {
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }
    let url = null;
    try {
        const blob = new Blob([buildMermaidWorkerScript()], { type: 'application/javascript' });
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

    const maxTransportBytes = RW01_HEADER_BYTES + MERMAID_MAX_OUTPUT_BYTES;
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
            terminateMermaidWorker(handle);
            if (typeof onInitErr === 'function') onInitErr();
            return;
        }
        if (msg.kind === 'res' && msg.frame instanceof ArrayBuffer) {
            if (msg.frame.byteLength > maxTransportBytes) {
                terminateMermaidWorker(handle);
                if (typeof onError === 'function') onError();
                return;
            }
            if (typeof onReply === 'function') onReply(new Uint8Array(msg.frame), !!msg.fatal);
        }
    };

    worker.onerror = () => {
        if (handle.terminated) return;
        terminateMermaidWorker(handle);
        if (typeof onError === 'function') onError();
    };

    worker.onmessageerror = () => {
        if (handle.terminated) return;
        terminateMermaidWorker(handle);
        if (typeof onError === 'function') onError();
    };

    try {
        worker.postMessage({ kind: 'init', module });
    } catch {
        terminateMermaidWorker(handle);
        try { if (typeof onInitErr === 'function') onInitErr(); } catch {}
        return null;
    }

    return handle;
}

export function postMermaidWorkerRequest(handle, frame) {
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

export function terminateMermaidWorker(handle) {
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

const activeTimers = new Map();
let nextTimerToken = 1;

export function scheduleMermaidTimer(ms, callback) {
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

export function cancelMermaidTimer(token) {
    if (typeof token !== 'number' || token < 0) return;
    const raw = activeTimers.get(token);
    if (raw === undefined) return;
    activeTimers.delete(token);
    if (typeof globalThis.clearTimeout === 'function') {
        try { globalThis.clearTimeout(raw); } catch {}
    }
}

export function nowMermaidMs() {
    return Date.now();
}