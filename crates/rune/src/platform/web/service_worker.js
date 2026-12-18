// Service Worker update lifecycle watcher and `skipWaiting` + reload applier.
// Every Promise carries a terminal rejection handler so restricted/unsupported environments and
// throwing fulfillment handlers never emit unhandledrejection events, and every listener is
// removed on dispose or error.

let activeApply = null;
let activeWatchers = 0;

function getServiceWorkerContainer() {
    try {
        const nav = typeof navigator !== 'undefined' ? navigator : null;
        const sw = nav && nav.serviceWorker;
        if (!sw || typeof sw.getRegistration !== 'function') return null;
        return sw;
    } catch {
        return null;
    }
}

function parseMessage(message) {
    if (typeof message !== 'string' || message.length === 0) {
        return { type: 'SKIP_WAITING' };
    }
    try {
        return JSON.parse(message);
    } catch {
        return message;
    }
}

function cancelActiveApply() {
    if (!activeApply) return;
    const current = activeApply;
    activeApply = null;
    if (current.armed && typeof current.sw.removeEventListener === 'function') {
        try {
            current.sw.removeEventListener('controllerchange', current.onControllerChange);
        } catch {
            // Ignore teardown errors on synthetic or torn-down containers.
        }
    }
}

/**
 * Watches the page's Service Worker for a waiting update, checking `getRegistration()` first and
 * falling back to `navigator.serviceWorker.ready` when the Service Worker is registered after
 * mount. Fires `onUpdate()` immediately if `reg.waiting` is already present, and whenever a newly
 * found worker reaches `'installed'` while `navigator.serviceWorker.controller` is set (so
 * first-ever installs do not fire). Returns an idempotent dispose function.
 */
export function watchServiceWorkerUpdate(onUpdate) {
    const sw = getServiceWorkerContainer();
    if (!sw || typeof onUpdate !== 'function') {
        return () => {};
    }
    let disposed = false;
    let reg = null;
    let installing = null;
    let onStateChange = null;
    let lastNotified = null;

    const detachInstalling = () => {
        if (installing && onStateChange && typeof installing.removeEventListener === 'function') {
            try {
                installing.removeEventListener('statechange', onStateChange);
            } catch {
                // Ignore listener cleanup errors.
            }
        }
        installing = null;
        onStateChange = null;
    };

    const notify = (worker) => {
        if (disposed || !worker || worker === lastNotified) return;
        lastNotified = worker;
        try {
            onUpdate();
        } catch {
            // Rust panic hooks report callback panics; keep JS event dispatch clean.
        }
    };

    const attachInstalling = (worker) => {
        detachInstalling();
        if (disposed || !worker) return;
        if (worker.state === 'installed') {
            if (sw.controller) notify((reg && reg.waiting) || worker);
            return;
        }
        if (typeof worker.addEventListener !== 'function') return;
        installing = worker;
        onStateChange = () => {
            if (disposed) return;
            if (worker.state === 'installed') {
                detachInstalling();
                if (sw.controller) notify((reg && reg.waiting) || worker);
            } else if (worker.state === 'redundant') {
                detachInstalling();
            }
        };
        try {
            worker.addEventListener('statechange', onStateChange);
        } catch {
            installing = null;
            onStateChange = null;
        }
    };

    const onUpdateFound = () => {
        if (disposed || !reg) return;
        attachInstalling(reg.installing);
    };

    const attachRegistration = (found) => {
        if (disposed || !found) return;
        reg = found;
        if (typeof reg.addEventListener === 'function') {
            try {
                reg.addEventListener('updatefound', onUpdateFound);
            } catch {
                // Ignore listener errors.
            }
        }
        if (reg.waiting) {
            notify(reg.waiting);
        } else if (reg.installing && sw.controller) {
            attachInstalling(reg.installing);
        }
    };

    try {
        Promise.resolve(sw.getRegistration())
            .then(
                (found) => {
                    if (disposed) return;
                    if (found) {
                        attachRegistration(found);
                        return;
                    }
                    const ready = sw.ready;
                    if (ready && typeof ready.then === 'function') {
                        return Promise.resolve(ready).then(attachRegistration, () => {});
                    }
                },
                () => {},
            )
            .catch(() => {});
    } catch {
        return () => {};
    }

    activeWatchers += 1;
    return () => {
        if (disposed) return;
        disposed = true;
        activeWatchers = Math.max(0, activeWatchers - 1);
        detachInstalling();
        if (reg && typeof reg.removeEventListener === 'function') {
            try {
                reg.removeEventListener('updatefound', onUpdateFound);
            } catch {
                // Ignore listener cleanup errors.
            }
        }
        reg = null;
        lastNotified = null;
        // Only cancel a pending apply when the final watcher tears down, so disposing one island
        // never cancels an in-flight update initiated for sibling islands.
        if (activeWatchers === 0) {
            cancelActiveApply();
        }
    };
}

/**
 * Posts `message` (default `{ type: "SKIP_WAITING" }`, or JSON-parsed string / raw string) to the
 * currently waiting Service Worker and reloads the page once when `controllerchange` fires.
 * Guarded against re-entrancy while an apply is already in flight.
 */
export function applyServiceWorkerUpdate(message) {
    if (activeApply) return false;
    const sw = getServiceWorkerContainer();
    if (!sw) return false;

    const payload = parseMessage(message);
    let reloaded = false;
    const onControllerChange = () => {
        if (reloaded) return;
        reloaded = true;
        cancelActiveApply();
        try {
            if (typeof location !== 'undefined' && location && typeof location.reload === 'function') {
                location.reload();
            }
        } catch {
            // Ignore reload failures in restricted contexts.
        }
    };

    const token = { sw, onControllerChange, armed: false };
    activeApply = token;
    const abort = () => {
        if (activeApply === token) cancelActiveApply();
    };

    try {
        Promise.resolve(sw.getRegistration())
            .then(
                (reg) => {
                    if (activeApply !== token) return;
                    const waiting = reg && reg.waiting;
                    if (!waiting || typeof waiting.postMessage !== 'function') {
                        abort();
                        return;
                    }
                    // Arm `controllerchange` only once a waiting worker is confirmed, right before
                    // posting the activation message, so an unrelated `controllerchange` during
                    // `getRegistration()` cannot reload the page.
                    try {
                        if (typeof sw.addEventListener === 'function') {
                            sw.addEventListener('controllerchange', onControllerChange);
                            token.armed = true;
                        }
                    } catch {
                        abort();
                        return;
                    }
                    try {
                        waiting.postMessage(payload);
                    } catch {
                        abort();
                        return;
                    }
                    if (!token.armed) {
                        abort();
                    }
                },
                abort,
            )
            .catch(() => {
                abort();
            });
    } catch {
        abort();
        return false;
    }
    return true;
}

/** Test-only helper to clear any in-flight `applyServiceWorkerUpdate` and watcher state. */
export function resetServiceWorkerState() {
    activeWatchers = 0;
    cancelActiveApply();
}