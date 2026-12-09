// Matches `MAX_DICT_FILE_BYTES` on Linux (`crates/rune-spell/src/linux.rs`).
export const DEFAULT_MAX_FETCH_BYTES = 32 * 1024 * 1024;
export const DEFAULT_FETCH_TIMEOUT_MS = 30_000;

function sizeLimitError(cap) {
    const err = new Error(`response exceeds maximum size of ${cap} bytes`);
    err.runeLimit = true;
    return err;
}

function timeoutError(timeoutMs) {
    const err = new Error(`fetch timed out after ${timeoutMs}ms`);
    err.name = 'TimeoutError';
    return err;
}

function abortError(reason) {
    if (reason instanceof Error) return reason;
    const err = new Error(typeof reason === 'string' && reason ? reason : 'fetch aborted');
    err.name = 'AbortError';
    return err;
}

function parseContentLength(headers) {
    const raw = headers?.get?.('content-length');
    if (raw == null) return null;
    let max = null;
    for (const part of String(raw).split(',')) {
        const trimmed = part.trim();
        if (!/^\d+$/.test(trimmed)) return null;
        const n = Number(trimmed);
        if (max === null || n > max) max = n;
    }
    return max;
}

async function cancelBody(body) {
    if (body && typeof body.cancel === 'function') {
        try { await body.cancel(); } catch {}
    }
}

export async function fetchBytes(
    url,
    maxBytes = DEFAULT_MAX_FETCH_BYTES,
    timeoutMs = DEFAULT_FETCH_TIMEOUT_MS,
    signal = undefined,
) {
    const cap = maxBytes == null ? DEFAULT_MAX_FETCH_BYTES : maxBytes;
    if (typeof cap !== 'number' || !Number.isFinite(cap) || cap < 0) {
        throw new RangeError(`invalid maxBytes: ${cap}`);
    }
    const timeout = timeoutMs == null ? DEFAULT_FETCH_TIMEOUT_MS : timeoutMs;
    if (typeof timeout !== 'number' || !Number.isFinite(timeout) || timeout <= 0) {
        throw new RangeError(`invalid timeoutMs: ${timeout}`);
    }
    const externalSignal = signal && typeof signal === 'object' ? signal : null;
    if (externalSignal?.aborted) {
        throw abortError(externalSignal.reason);
    }

    const base = globalThis.document?.baseURI;
    const target = base ? new URL(url, base) : new URL(url);
    const controller = typeof AbortController === 'function' ? new AbortController() : null;
    let timedOut = false;
    let aborted = false;
    let activeReader = null;
    let abortReject;
    const abortPromise = new Promise((_, reject) => {
        abortReject = reject;
    });
    abortPromise.catch(() => {});

    const triggerAbort = (reason) => {
        if (aborted) return;
        aborted = true;
        const reader = activeReader;
        activeReader = null;
        if (reader) {
            try { reader.cancel(reason).catch(() => {}); } catch {}
        }
        if (controller && !controller.signal.aborted) {
            controller.abort(reason);
        }
        abortReject(reason);
    };

    const raceAbort = (promise) => {
        if (aborted) {
            promise.catch(() => {});
            return abortPromise;
        }
        promise.catch(() => {});
        return Promise.race([promise, abortPromise]);
    };

    const onExternalAbort = externalSignal
        ? () => triggerAbort(abortError(externalSignal.reason))
        : null;
    if (externalSignal && onExternalAbort) {
        externalSignal.addEventListener('abort', onExternalAbort, { once: true });
    }
    const timer = setTimeout(() => {
        timedOut = true;
        triggerAbort(timeoutError(timeout));
    }, timeout);

    try {
        const init = controller ? { signal: controller.signal } : undefined;
        const fetchPromise = fetch(target, init);
        fetchPromise.then((res) => {
            if (aborted) cancelBody(res?.body);
        }, () => {});
        const response = await raceAbort(fetchPromise);
        if (!response.ok) {
            await cancelBody(response.body);
            throw new Error(`HTTP ${response.status}`);
        }
        const declared = parseContentLength(response.headers);
        if (declared !== null && declared > cap) {
            const err = sizeLimitError(cap);
            await cancelBody(response.body);
            if (controller && !controller.signal.aborted) controller.abort(err);
            throw err;
        }
        if (response.body && typeof response.body.getReader === 'function') {
            const reader = response.body.getReader();
            activeReader = reader;
            const chunks = [];
            let total = 0;
            let completed = false;
            try {
                while (true) {
                    const { done, value } = await raceAbort(reader.read());
                    if (done) {
                        completed = true;
                        break;
                    }
                    if (!value) continue;
                    const chunk = value instanceof Uint8Array
                        ? value
                        : ArrayBuffer.isView(value)
                            ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
                            : new Uint8Array(value);
                    if (chunk.byteLength === 0) continue;
                    if (total + chunk.byteLength > cap) {
                        const err = sizeLimitError(cap);
                        if (controller && !controller.signal.aborted) controller.abort(err);
                        throw err;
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
            if (chunks.length === 0) return new Uint8Array(0);
            if (chunks.length === 1) {
                const only = chunks[0];
                return only.byteOffset === 0 && only.byteLength === only.buffer.byteLength
                    ? only
                    : only.slice();
            }
            const out = new Uint8Array(total);
            let offset = 0;
            for (const chunk of chunks) {
                out.set(chunk, offset);
                offset += chunk.byteLength;
            }
            return out;
        }
        const buf = await raceAbort(response.arrayBuffer());
        if (buf.byteLength > cap) {
            const err = sizeLimitError(cap);
            if (controller && !controller.signal.aborted) controller.abort(err);
            throw err;
        }
        return new Uint8Array(buf);
    } catch (err) {
        if (timedOut) throw timeoutError(timeout);
        throw err;
    } finally {
        clearTimeout(timer);
        if (externalSignal && onExternalAbort) {
            externalSignal.removeEventListener('abort', onExternalAbort);
        }
    }
}
