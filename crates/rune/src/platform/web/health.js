// A WebGPU device's errors and loss, read from the JS device itself. wgpu's own handlers turn a
// GPUInternalError into a panic (an `unreachable` trap that ends the app), so Rune never asks
// wgpu for them on the web.

// Whether `navigator.gpu` is exposed and allowed on this page (false on insecure origins, when
// WebGPU is disabled by flag even when `canvas.getContext('webgpu')` still returns a context, or
// when the dual-GPU loader forced WebGL2 via `globalThis.__runeForceWebGL`).
export function hasNavigatorGpu() {
    if (globalThis.__runeForceWebGL) return false;
    return typeof globalThis.navigator?.gpu === 'object' && globalThis.navigator.gpu !== null;
}

const SOFTWARE_ADAPTER_RE = /swiftshader|llvmpipe|lavapipe|mesa offscreen|microsoft basic render driver|software rasterizer/i;

// The adapter a device runs on, as far as the browser says: vendor, architecture, device and
// description (each may be empty), whether it is a fallback adapter, and its texture limit.
export function gpuSummary(device) {
    const info = device.adapterInfo ?? {};
    const parts = [info.vendor, info.architecture, info.device, info.description].filter(Boolean);
    if (info.isFallbackAdapter) parts.push('fallback adapter');
    parts.push(`max texture ${device.limits.maxTextureDimension2D}`);
    return parts.join(', ');
}

// Whether `device.adapterInfo` reports a software/fallback WebGPU adapter (catching both
// `isFallbackAdapter` and software rasterizer strings in vendor/architecture/device/description).
export function isSoftwareDevice(device) {
    const info = device?.adapterInfo;
    if (!info) return false;
    if (info.isFallbackAdapter) return true;
    const fields = [info.vendor, info.architecture, info.device, info.description];
    return fields.some((value) => typeof value === 'string' && SOFTWARE_ADAPTER_RE.test(value));
}

// Dispatches a bubbling, cancelable `runegpufallback` CustomEvent on `canvas` when Rune
// permanently falls back off the GPU or exhausts GPU recovery, mirroring `runepresent` in
// `bridge.js` and browser error events (`uncapturederror`, `webglcontextlost`). Returns `true`
// when a listener called `event.preventDefault()` to suppress Rune's default error overlay.
export function dispatchGpuFallback(canvas, stage, reason) {
    if (!canvas || typeof canvas.dispatchEvent !== 'function' || typeof CustomEvent !== 'function') return false;
    const event = new CustomEvent('runegpufallback', {
        bubbles: true,
        cancelable: true,
        detail: { stage, reason },
    });
    return canvas.dispatchEvent(event) === false || !!event.defaultPrevented;
}

// Marks `canvas` (or `document.documentElement` when `markDocument` is true and no canvas exists)
// with `data-rune-panicked="true"` and dispatches a bubbling, cancelable `runepanic` CustomEvent
// with `detail: { message, location, phase, island }` on `canvas` (or `window` for unattributed
// panics such as `AppHandle::update`), mirroring `runegpufallback` and `runepresent`. Catches
// listener exceptions so the Rust panic hook can still finish teardown and chain any previous hook.
export function dispatchPanic(canvas, message, location, phase, island = null, markDocument = !canvas) {
    if (canvas && typeof canvas.setAttribute === 'function') {
        canvas.setAttribute('data-rune-panicked', 'true');
    } else if (!canvas && markDocument && typeof globalThis.document?.documentElement?.setAttribute === 'function') {
        globalThis.document.documentElement.setAttribute('data-rune-panicked', 'true');
    }
    const target = canvas ?? (typeof globalThis.window !== 'undefined' ? globalThis.window : null);
    if (!target || typeof target.dispatchEvent !== 'function' || typeof CustomEvent !== 'function') return false;
    const event = new CustomEvent('runepanic', {
        bubbles: true,
        cancelable: true,
        detail: {
            message: typeof message === 'string' ? message : '',
            location: typeof location === 'string' ? location : null,
            phase: typeof phase === 'string' ? phase : 'update',
            island: typeof island === 'string' && island.length > 0 ? island : null,
        },
    });
    try {
        return target.dispatchEvent(event) === false || !!event.defaultPrevented;
    } catch (err) {
        globalThis.console?.error?.(err);
        return false;
    }
}

// Whether `canvas` is detached from the document or has no CSS layout box (removed or hidden with
// `display: none` / `hidden`, either on the canvas itself or an ancestor container).
export function canvasHiddenOrDetached(canvas) {
    if (!canvas) return false;
    if (canvas.isConnected === false) return true;
    if (typeof canvas.getClientRects === 'function') {
        const rects = canvas.getClientRects();
        if (rects && rects.length === 0) return true;
    }
    return false;
}

// Unconfigures a WebGPU canvas's `GPUCanvasContext` so Chromium releases its
// `WebGPUSwapBufferProvider` swap-buffer pool while hidden, occluded, zero-sized, or closed.
// Callers must only pass a canvas already locked to `"webgpu"`.
export function unconfigureWebGpuCanvas(canvas) {
    if (!canvas || typeof canvas.getContext !== 'function') return false;
    try {
        const ctx = canvas.getContext('webgpu');
        if (ctx && typeof ctx.unconfigure === 'function') {
            ctx.unconfigure();
            return true;
        }
    } catch {
        // Ignore DOM/context errors if the canvas or WebGPU context is already torn down.
    }
    return false;
}

// Calls `onError(kind, message)` for each uncaptured error and keeps it out of the browser's own
// log (`onError` logs what's worth logging), and `onLost(reason, message)` once if the device is
// lost for any reason but being destroyed. Also notifies any dual-GPU loader hook
// (`globalThis.__runeWebGpuReady`) that a live WebGPU device has been acquired and attached.
const activeGpuWatchDisposers = new Set();

// Disconnects every active WebGPU `uncapturederror` listener and mutes pending `device.lost`
// continuations during fatal panic teardown or `rune::web::shutdown()`.
export function disposeAllGpuWatches() {
    for (const dispose of Array.from(activeGpuWatchDisposers)) {
        try { dispose(); } catch {}
    }
    activeGpuWatchDisposers.clear();
}

export function watchGpu(device, onError, onLost, terminal) {
    let disposed = false;
    const onUncapturedError = (event) => {
        if (disposed) return;
        event.preventDefault();
        onError(event.error?.constructor?.name ?? 'GPUError', event.error?.message ?? '');
    };
    device.addEventListener('uncapturederror', onUncapturedError);
    device.lost.then((info) => {
        if (disposed) return;
        if (terminal || info.reason !== 'destroyed') onLost(info.reason ?? 'unknown', info.message ?? '');
    });
    const dispose = () => {
        if (disposed) return;
        disposed = true;
        activeGpuWatchDisposers.delete(dispose);
        device.removeEventListener?.('uncapturederror', onUncapturedError);
    };
    activeGpuWatchDisposers.add(dispose);
    try {
        if (typeof globalThis.__runeWebGpuReady === 'function') {
            globalThis.__runeWebGpuReady();
        }
    } catch {
        // Ignore loader hook errors so GPU health watching always installs.
    }
}

// Clears any single-slot JS `device.onuncapturederror` handler installed by an embedded renderer
// while leaving Rune's `addEventListener('uncapturederror', ...)` and `device.lost.then(...)`
// listeners intact without registering duplicates.
export function restoreGpu(device) {
    if (device && 'onuncapturederror' in device) {
        device.onuncapturederror = null;
    }
}

export function pushScopes(device) {
    device.pushErrorScope('validation');
    device.pushErrorScope('out-of-memory');
    device.pushErrorScope('internal');
}

// Pops `pushScopes`'s scopes now, and resolves to the first error they caught as `kind:
// message`, or null.
export function popScopes(device) {
    const caught = [device.popErrorScope(), device.popErrorScope(), device.popErrorScope()];
    return Promise.all(caught).then((errors) => {
        const error = errors.find(Boolean);
        return error ? `${error.constructor?.name ?? 'GPUError'}: ${error.message}` : null;
    });
}

// Watches `canvas` for WebGL2 context loss and restore. Calls `event.preventDefault()` on loss
// so the browser can restore the context, and caches the existing context handle once so
// `webglWatchLost` checks `isContextLost()` without calling `getContext` on every frame.
export function watchWebglContext(canvas, preventDefault, onLost, onRestored) {
    let gl = canvas.getContext('webgl2');
    let lost = !gl || gl.isContextLost();
    const handleLost = (event) => {
        if (preventDefault) event.preventDefault();
        lost = true;
        const detail = event.statusMessage ? `: ${event.statusMessage}` : '';
        onLost(`WebGL2 context lost${detail}`);
    };
    const handleRestored = () => {
        lost = false;
        gl = canvas.getContext('webgl2');
        onRestored();
    };
    canvas.addEventListener('webglcontextlost', handleLost);
    canvas.addEventListener('webglcontextrestored', handleRestored);
    return {
        isLost() { return lost || !gl || gl.isContextLost(); },
        dispose() {
            canvas.removeEventListener('webglcontextlost', handleLost);
            canvas.removeEventListener('webglcontextrestored', handleRestored);
        },
    };
}

export function webglWatchLost(handle) {
    return !!handle?.isLost?.();
}

export function disposeWebglWatch(handle) {
    handle?.dispose?.();
}
