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

const CHROMIUM_BRAND_RE = /\b(?:chromium|google chrome|headlesschrome|microsoft edge|electron|opera|brave|vivaldi)\b/i;
const NON_BLINK_UA_RE = /\b(?:firefox|fxios|crios|edgios|opios)\b/i;
const BLINK_UA_RE = /\b(?:chrome|chromium|headlesschrome|edg|edga|opr|electron)\//i;

// Whether `nav` identifies a Blink/Chromium browser (and therefore uses Chromium's multi-buffer
// `WebGPUSwapBufferProvider` pool). Checks `userAgentData.brands` first when populated, then falls
// back to Blink UA tokens while excluding Firefox and iOS WebKit browsers (`CriOS`, `EdgiOS`,
// `FxiOS`, `OPiOS`).
export function isChromiumBrowser(nav = globalThis.navigator) {
    if (!nav || typeof nav !== 'object') return false;
    const brands = nav.userAgentData?.brands;
    if (Array.isArray(brands) && brands.length > 0) {
        return brands.some((entry) => typeof entry?.brand === 'string' && CHROMIUM_BRAND_RE.test(entry.brand));
    }
    const ua = typeof nav.userAgent === 'string' ? nav.userAgent : '';
    if (!ua || NON_BLINK_UA_RE.test(ua)) return false;
    return BLINK_UA_RE.test(ua);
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
    const EventCtor = canvas?.ownerDocument?.defaultView?.CustomEvent ?? globalThis.CustomEvent;
    if (!canvas || typeof canvas.dispatchEvent !== 'function' || typeof EventCtor !== 'function') return false;
    const event = new EventCtor('runegpufallback', {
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
    const EventCtor = canvas?.ownerDocument?.defaultView?.CustomEvent ?? globalThis.CustomEvent;
    if (!target || typeof target.dispatchEvent !== 'function' || typeof EventCtor !== 'function') return false;
    const event = new EventCtor('runepanic', {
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
    return dispose;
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

const FALLBACK_PROBE_DIM = 128;

function resolveProbeDim(value, maxDim) {
    const raw = Number.isFinite(value) && value >= 1 ? Math.floor(value) : FALLBACK_PROBE_DIM;
    return maxDim ? Math.min(raw, maxDim) : raw;
}

// Probes WebGPU swapchain configuration and presentation on fresh detached <canvas> elements sized
// to the host canvas's target physical `(probeWidth, probeHeight)` before locking `sourceCanvas`
// to `"webgpu"`. Probing at the real target dimensions reproduces size-dependent Vulkan/Dawn
// SharedImage GOB-alignment failures without rejecting healthy viewports, and falls back to
// 128x128 (128B-pitch and 128-row GOB-aligned) only on invalid/non-positive dimensions.
//
// Tries up to 4 `(format, usage)` candidates inside error scopes:
//   1. `(preferred, RENDER_ATTACHMENT | COPY_SRC | COPY_DST)`
//   2. `(alt8BitFormat, RENDER_ATTACHMENT | COPY_SRC | COPY_DST)`
//   3. `(preferred, RENDER_ATTACHMENT)`
//   4. `(alt8BitFormat, RENDER_ATTACHMENT)`
//
// Releases each detached probe canvas immediately via `ctx.unconfigure()` and `0x0` sizing, and
// never touches `sourceCanvas.getContext()`, leaving the host canvas unlocked for WebGL2 or
// CpuCanvas fallback when every candidate fails.
export async function probeWebGpuCanvas(
    device,
    sourceCanvas,
    probeWidth = FALLBACK_PROBE_DIM,
    probeHeight = FALLBACK_PROBE_DIM,
    srgbBlend = true,
    transparent = false,
) {
    if (
        !device
        || typeof device.pushErrorScope !== 'function'
        || typeof device.popErrorScope !== 'function'
        || typeof device.createCommandEncoder !== 'function'
        || typeof device.queue?.submit !== 'function'
    ) {
        return {
            ok: false,
            format: null,
            formatOverride: null,
            allowCopyUsage: false,
            error: 'WebGPU device lacks error-scope or command-submission APIs for swapchain probe',
        };
    }
    const maxLimit = device.limits?.maxTextureDimension2D;
    const maxDim = Number.isFinite(maxLimit) && maxLimit >= 1 ? Math.floor(maxLimit) : null;
    const width = resolveProbeDim(probeWidth, maxDim);
    const height = resolveProbeDim(probeHeight, maxDim);
    const createCanvas = () => (
        sourceCanvas?.ownerDocument?.createElement?.('canvas')
        ?? globalThis.document?.createElement?.('canvas')
        ?? null
    );
    const preferred = globalThis.navigator?.gpu?.getPreferredCanvasFormat?.() ?? 'bgra8unorm';
    const altFormat = preferred === 'rgba8unorm' ? 'bgra8unorm' : 'rgba8unorm';
    const renderAttachment = globalThis.GPUTextureUsage?.RENDER_ATTACHMENT ?? 0x10;
    const copySrc = globalThis.GPUTextureUsage?.COPY_SRC ?? 0x01;
    const copyDst = globalThis.GPUTextureUsage?.COPY_DST ?? 0x02;
    const withCopy = renderAttachment | copySrc | copyDst;
    const candidates = [
        { format: preferred, allowCopyUsage: true, usage: withCopy },
        { format: altFormat, allowCopyUsage: true, usage: withCopy },
        { format: preferred, allowCopyUsage: false, usage: renderAttachment },
        { format: altFormat, allowCopyUsage: false, usage: renderAttachment },
    ];
    let lastError = null;
    for (const candidate of candidates) {
        const probeCanvas = createCanvas();
        if (!probeCanvas) {
            return {
                ok: false,
                format: null,
                formatOverride: null,
                allowCopyUsage: false,
                error: 'document cannot create detached <canvas> for WebGPU swapchain probe',
            };
        }
        probeCanvas.width = width;
        probeCanvas.height = height;
        const ctx = typeof probeCanvas.getContext === 'function' ? probeCanvas.getContext('webgpu') : null;
        if (!ctx || typeof ctx.configure !== 'function' || typeof ctx.getCurrentTexture !== 'function') {
            probeCanvas.width = 0;
            probeCanvas.height = 0;
            lastError = 'detached probe canvas has no webgpu context';
            continue;
        }
        const viewFormat = !srgbBlend
            ? (candidate.format.endsWith('-srgb') ? candidate.format : `${candidate.format}-srgb`)
            : null;
        const cfg = {
            device,
            format: candidate.format,
            usage: candidate.usage,
            alphaMode: transparent ? 'premultiplied' : 'opaque',
        };
        if (viewFormat) {
            cfg.viewFormats = [viewFormat];
        }
        let scopeOpen = false;
        let syncErr = null;
        try {
            pushScopes(device);
            scopeOpen = true;
            ctx.configure(cfg);
            const tex = ctx.getCurrentTexture();
            const view = viewFormat ? tex.createView({ format: viewFormat }) : tex.createView();
            const encoder = device.createCommandEncoder();
            const pass = encoder.beginRenderPass({
                colorAttachments: [{
                    view,
                    loadOp: 'clear',
                    clearValue: { r: 0, g: 0, b: 0, a: 0 },
                    storeOp: 'store',
                }],
            });
            pass.end();
            device.queue.submit([encoder.finish()]);
        } catch (err) {
            syncErr = err?.message ? `${err.name ?? 'Error'}: ${err.message}` : String(err);
        }
        let scopeErr = null;
        if (scopeOpen) {
            try {
                scopeErr = await popScopes(device);
            } catch (err) {
                scopeErr = err?.message ? `${err.name ?? 'Error'}: ${err.message}` : String(err);
            }
        }
        try {
            ctx.unconfigure?.();
        } catch {
            // Ignore unconfigure failures on rejected probe contexts.
        }
        probeCanvas.width = 0;
        probeCanvas.height = 0;
        if (!syncErr && !scopeErr) {
            return {
                ok: true,
                format: candidate.format,
                formatOverride: candidate.format === preferred ? null : candidate.format,
                allowCopyUsage: candidate.allowCopyUsage,
                error: null,
            };
        }
        lastError = scopeErr ?? syncErr;
    }
    return {
        ok: false,
        format: null,
        formatOverride: null,
        allowCopyUsage: false,
        error: lastError ?? 'WebGPU canvas swapchain probe failed',
    };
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
