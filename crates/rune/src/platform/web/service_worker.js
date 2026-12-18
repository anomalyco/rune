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
    if (current.armed) {
        try {
            if (typeof current.sw.removeEventListener === 'function') {
                current.sw.removeEventListener('controllerchange', current.onControllerChange);
            }
        } catch {
            // Ignore teardown errors on synthetic or torn-down containers.
        }
    }
}

/**
 * Watches the page's Service Worker registration for a waiting update.
 * If no registration exists yet when called (for example when `register()` is deferred until after
 * first paint on a fresh session), waits on `navigator.serviceWorker.ready` (and
 * `controllerchange`) and attaches once a registration becomes available.
 * Fires `onUpdate()` immediately if `reg.waiting` is already present on an existing registration
 * (or on a deferred registration while `navigator.serviceWorker.controller` is set), and whenever
 * a newly found worker reaches `'installed'` while `navigator.serviceWorker.controller` is set (so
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
    let listeningControllerChange = false;

    const detachInstalling = () => {
        if (installing && onStateChange) {
            try {
                if (typeof installing.removeEventListener === 'function') {
                    installing.removeEventListener('statechange', onStateChange);
                }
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
        installing = worker;
        onStateChange = () => {
            if (disposed) return;
            if (worker.state === 'installed') {
                detachInstalling();
                if (hasController()) notify((reg && reg.waiting) || worker);
            } else if (worker.state === 'redundant') {
                detachInstalling();
            }
        };
        try {
            if (typeof worker.addEventListener === 'function') {
                worker.addEventListener('statechange', onStateChange);
            } else {
                installing = null;
                onStateChange = null;
            }
        } catch {
            installing = null;
            onStateChange = null;
        }
    };

    const onUpdateFound = () => {
        if (disposed || !reg) return;
        attachInstalling(reg.installing);
    };

    const hasController = () => {
        try {
            return Boolean(sw.controller);
        } catch {
            return false;
        }
    };

    const detachRegistration = () => {
        detachInstalling();
        if (reg) {
            try {
                if (typeof reg.removeEventListener === 'function') {
                    reg.removeEventListener('updatefound', onUpdateFound);
                }
            } catch {
                // Ignore listener cleanup errors.
            }
        }
        reg = null;
    };

    const detachControllerChange = () => {
        if (!listeningControllerChange) return;
        listeningControllerChange = false;
        try {
            if (typeof sw.removeEventListener === 'function') {
                sw.removeEventListener('controllerchange', onControllerChange);
            }
        } catch {
            // Ignore listener cleanup errors.
        }
    };

    const attach = (found, deferred = false) => {
        if (disposed || !found) return;
        const controlled = hasController();
        if (reg === found) {
            if (reg.waiting) {
                if (!deferred || controlled) notify(reg.waiting);
            } else if (reg.installing && controlled && installing !== reg.installing) {
                attachInstalling(reg.installing);
            }
            return;
        }
        detachRegistration();
        detachControllerChange();
        reg = found;
        try {
            if (typeof reg.addEventListener === 'function') {
                reg.addEventListener('updatefound', onUpdateFound);
            }
        } catch {
            // Ignore listener errors.
        }
        if (reg.waiting) {
            if (!deferred || controlled) notify(reg.waiting);
        } else if (reg.installing && controlled) {
            attachInstalling(reg.installing);
        }
    };

    const onControllerChange = () => {
        if (disposed || reg) return;
        try {
            Promise.resolve(sw.getRegistration())
                .then((found) => attach(found, true), () => {})
                .catch(() => {});
        } catch {
            // Ignore synchronous lookup errors on restricted or synthetic containers.
        }
    };

    const waitForRegistration = () => {
        if (disposed || reg) return;
        if (!listeningControllerChange) {
            try {
                if (typeof sw.addEventListener === 'function') {
                    sw.addEventListener('controllerchange', onControllerChange);
                    listeningControllerChange = true;
                }
            } catch {
                // Ignore listener errors.
            }
        }
        try {
            const ready = sw.ready;
            if (ready && typeof ready.then === 'function') {
                Promise.resolve(ready)
                    .then((found) => attach(found, true), () => {})
                    .catch(() => {});
            }
        } catch {
            // Ignore restricted or throwing `ready` getters.
        }
    };

    try {
        Promise.resolve(sw.getRegistration())
            .then(
                (found) => {
                    if (disposed) return;
                    if (found) {
                        attach(found);
                    } else {
                        waitForRegistration();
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
        detachControllerChange();
        detachRegistration();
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