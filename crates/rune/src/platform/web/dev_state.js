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
