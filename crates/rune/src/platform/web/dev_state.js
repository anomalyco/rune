// Dev-only reload state bridge for web builds (`App::dev_state`).
// Stores bounded base64 payloads in `sessionStorage` and exposes `window.__runeDevSave`
// (called by `scripts/web-build.sh --watch`'s `reload.js` right before `location.reload()`)
// plus a `pagehide` listener so manual reloads also carry state across.

const saveCallbacks = new Set();
let activeHook = null;
let pageHideListener = null;

function runSaveCallbacks() {
    for (const cb of [...saveCallbacks]) {
        try {
            cb();
        } catch {}
    }
}

export function devStatePathname() {
    try {
        return typeof globalThis.location?.pathname === 'string'
            ? globalThis.location.pathname
            : '';
    } catch {
        return '';
    }
}

// Reads and immediately clears `key` from `sessionStorage` so a broken snapshot cannot cause a
// crash loop across reloads. Silently returns `undefined` if storage is unavailable or throws.
export function takeDevState(key) {
    try {
        const storage = globalThis.sessionStorage;
        if (!storage) return undefined;
        const value = storage.getItem(key);
        if (value !== null) storage.removeItem(key);
        return value === null ? undefined : value;
    } catch {
        return undefined;
    }
}

// Writes `value` to `sessionStorage` under `key`, silently ignoring quota/security errors.
// On write failure, clears any stale entry under `key` so reload does not restore old state.
export function writeDevState(key, value) {
    try {
        const storage = globalThis.sessionStorage;
        if (!storage) return false;
        storage.setItem(key, value);
        return true;
    } catch {
        clearDevState(key);
        return false;
    }
}

export function clearDevState(key) {
    try {
        globalThis.sessionStorage?.removeItem(key);
    } catch {}
}

// Registers `callback` for `window.__runeDevSave` and `pagehide`, returning a dispose function
// that unregisters it and removes the global hook and listener once no callbacks remain.
export function installDevStateSave(callback) {
    saveCallbacks.add(callback);
    if (!activeHook) {
        activeHook = () => {
            runSaveCallbacks();
        };
        try {
            globalThis.__runeDevSave = activeHook;
        } catch {}
    }
    if (!pageHideListener && typeof globalThis.addEventListener === 'function') {
        pageHideListener = () => {
            runSaveCallbacks();
        };
        try {
            globalThis.addEventListener('pagehide', pageHideListener);
        } catch {
            pageHideListener = null;
        }
    }
    let disposed = false;
    return () => {
        if (disposed) return;
        disposed = true;
        saveCallbacks.delete(callback);
        if (saveCallbacks.size === 0) {
            if (activeHook) {
                try {
                    if (globalThis.__runeDevSave === activeHook) {
                        delete globalThis.__runeDevSave;
                    }
                } catch {}
                activeHook = null;
            }
            if (pageHideListener && typeof globalThis.removeEventListener === 'function') {
                try {
                    globalThis.removeEventListener('pagehide', pageHideListener);
                } catch {}
                pageHideListener = null;
            }
        }
    };
}

// Registers `requestExit` as `window.__runeDevTeardown(timeoutMs = 2000) -> Promise<boolean>`
// so `scripts/web-build.sh --dev --watch` can cleanly shut down and swap the running Wasm module
// in place without calling `location.reload()`. Returns a scoped `finish(ok)` function: passing
// `true` detaches the hook and resolves any in-flight teardown with `true`; passing `false`
// detaches and resolves with `false` (for drop or panic cleanup).
export function installDevTeardown(requestExit) {
    let active = true;
    let pending = null;
    let timer = null;
    const settle = (ok) => {
        if (timer !== null) {
            clearTimeout(timer);
            timer = null;
        }
        const resolve = pending;
        pending = null;
        if (resolve) resolve(Boolean(ok));
    };
    const hook = (timeoutMs = 2000) => {
        if (!active || pending) return Promise.resolve(false);
        return new Promise((resolve) => {
            pending = resolve;
            const ms = Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : 2000;
            timer = setTimeout(() => settle(false), ms);
            let accepted = false;
            try {
                accepted = requestExit() === true;
            } catch {
                accepted = false;
            }
            if (!accepted) settle(false);
        });
    };
    try {
        globalThis.__runeDevTeardown = hook;
    } catch {}
    return (ok = false) => {
        if (active) {
            active = false;
            try {
                if (globalThis.__runeDevTeardown === hook) {
                    delete globalThis.__runeDevTeardown;
                }
            } catch {}
        }
        settle(ok);
    };
}

// Registers `requestRebuild(buildId)` as `window.__runeDevRebuild(buildId) -> boolean` so
// `scripts/web-build.sh --split --dev --watch` can notify the live Wasm instance after swapping a
// cold split chunk into `Table(0)` in place (updating the expected `build_id`, clearing cached
// memos, and scheduling a full view rebuild). Returns a scoped dispose function.
export function installDevRebuild(requestRebuild) {
    let active = true;
    const hook = (buildId) => {
        if (!active) return false;
        try {
            const id = typeof buildId === 'string' && buildId.length > 0 ? buildId : undefined;
            return requestRebuild(id) === true;
        } catch {
            return false;
        }
    };
    try {
        globalThis.__runeDevRebuild = hook;
    } catch {}
    return () => {
        if (!active) return;
        active = false;
        try {
            if (globalThis.__runeDevRebuild === hook) {
                delete globalThis.__runeDevRebuild;
            }
        } catch {}
    };
}

function disposeParkedGpu(entry, keepDevice = null, keepCanvas = null) {
    if (!entry || typeof entry !== 'object') return;
    if (entry.device && entry.device !== keepDevice && typeof entry.device.destroy === 'function') {
        try {
            entry.device.destroy();
        } catch {}
    }
    if (entry.canvas && entry.canvas !== keepCanvas && typeof entry.canvas.remove === 'function') {
        try {
            entry.canvas.remove();
        } catch {}
    }
}

// Parks a live WebGPU adapter, device, and optional Rune-owned `<canvas>` on
// `globalThis.__runeDevGpu` across an in-page `--dev --watch` Wasm module swap so the replacement
// module skips `requestAdapter`, `requestDevice`, swapchain probing, and `CpuCanvas` boot.
// Returns `true` when stored.
export function stashDevGpu(adapter, device, canvas, formatOverride, allowCopyUsage) {
    if (!adapter || typeof adapter !== 'object' || !device || typeof device !== 'object') {
        return false;
    }
    const entry = {
        adapter,
        device,
        canvas: canvas && typeof canvas === 'object' ? canvas : null,
        formatOverride: typeof formatOverride === 'string' && formatOverride ? formatOverride : null,
        allowCopyUsage: allowCopyUsage !== false,
        lost: false,
    };
    try {
        const lostPromise = device.lost;
        if (lostPromise && typeof lostPromise.then === 'function') {
            Promise.resolve(lostPromise).then(
                () => { entry.lost = true; },
                () => { entry.lost = true; },
            );
        }
    } catch {
        entry.lost = true;
    }
    if (entry.lost) return false;
    try {
        const prev = globalThis.__runeDevGpu;
        if (prev && prev !== entry) {
            disposeParkedGpu(prev, device, entry.canvas);
        }
        globalThis.__runeDevGpu = entry;
        return globalThis.__runeDevGpu === entry;
    } catch {
        return false;
    }
}

// Reads and immediately clears the parked WebGPU handoff entry (one-shot, so a broken handle can
// never loop across swaps). Discards and cleans up the entry if the device was lost while parked.
export function takeDevGpu() {
    let entry;
    try {
        entry = globalThis.__runeDevGpu;
        if (entry !== undefined) {
            delete globalThis.__runeDevGpu;
        }
    } catch {
        return undefined;
    }
    if (!entry || typeof entry !== 'object') return undefined;
    if (entry.lost || !entry.adapter || !entry.device) {
        disposeParkedGpu(entry);
        return undefined;
    }
    return entry;
}

// Destroys any unclaimed parked WebGPU device and removes its parked owned `<canvas>`.
export function clearDevGpu() {
    let entry;
    try {
        entry = globalThis.__runeDevGpu;
        if (entry !== undefined) {
            delete globalThis.__runeDevGpu;
        }
    } catch {
        return;
    }
    disposeParkedGpu(entry);
}
