import assert from 'node:assert/strict';
import test from 'node:test';
import {
    applyServiceWorkerUpdate,
    resetServiceWorkerState,
    watchServiceWorkerUpdate,
} from './service_worker.js';

class FakeTarget {
    constructor() {
        this.listeners = new Map();
    }
    addEventListener(type, fn) {
        if (!this.listeners.has(type)) this.listeners.set(type, new Set());
        this.listeners.get(type).add(fn);
    }
    removeEventListener(type, fn) {
        this.listeners.get(type)?.delete(fn);
    }
    emit(type) {
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn();
    }
    count(type) {
        return this.listeners.get(type)?.size ?? 0;
    }
}

class FakeWorker extends FakeTarget {
    constructor(state = 'installing') {
        super();
        this.state = state;
        this.messages = [];
    }
    postMessage(msg) {
        this.messages.push(msg);
    }
}

function deferred() {
    let resolve, reject;
    const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
    });
    return { promise, resolve, reject };
}

async function flushMicrotasks() {
    for (let i = 0; i < 6; i++) await Promise.resolve();
}

function withGlobals(nav, loc, fn) {
    const prevNav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const prevLoc = Object.getOwnPropertyDescriptor(globalThis, 'location');
    if (nav === undefined) delete globalThis.navigator;
    else Object.defineProperty(globalThis, 'navigator', { value: nav, configurable: true, writable: true });
    if (loc === undefined) delete globalThis.location;
    else Object.defineProperty(globalThis, 'location', { value: loc, configurable: true, writable: true });
    return Promise.resolve()
        .then(fn)
        .finally(() => {
            resetServiceWorkerState();
            if (prevNav) Object.defineProperty(globalThis, 'navigator', prevNav);
            else delete globalThis.navigator;
            if (prevLoc) Object.defineProperty(globalThis, 'location', prevLoc);
            else delete globalThis.location;
        });
}

test('watch and apply are safe no-ops without navigator.serviceWorker', async () => {
    await withGlobals({}, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        assert.equal(applyServiceWorkerUpdate(''), false);
        await flushMicrotasks();
        assert.equal(updates, 0);
        dispose();
    });
});

test('fires immediately for existing waiting worker, ignores first install, fires on updatefound with controller, and cleans up on dispose', async () => {
    const reg = new FakeTarget();
    const w1 = new FakeWorker('installed');
    reg.waiting = w1;
    const sw = new FakeTarget();
    sw.controller = null;
    sw.getRegistration = () => Promise.resolve(reg);

    await withGlobals({ serviceWorker: sw }, { reload() {} }, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        assert.equal(updates, 1);
        assert.equal(reg.count('updatefound'), 1);

        // First-ever install (no controller) must not fire when installing -> installed.
        const wFirst = new FakeWorker('installing');
        reg.installing = wFirst;
        reg.waiting = null;
        reg.emit('updatefound');
        wFirst.state = 'installed';
        wFirst.emit('statechange');
        assert.equal(updates, 1);
        assert.equal(wFirst.count('statechange'), 0);

        // With an active controller, a new installing -> installed worker fires once.
        sw.controller = {};
        const w2 = new FakeWorker('installing');
        reg.installing = w2;
        reg.emit('updatefound');
        assert.equal(w2.count('statechange'), 1);
        w2.state = 'installed';
        reg.waiting = w2;
        w2.emit('statechange');
        assert.equal(updates, 2);
        assert.equal(w2.count('statechange'), 0);

        // Dispose detaches updatefound and installing listeners idempotently.
        const w3 = new FakeWorker('installing');
        reg.installing = w3;
        reg.emit('updatefound');
        assert.equal(w3.count('statechange'), 1);
        dispose();
        dispose();
        assert.equal(reg.count('updatefound'), 0);
        assert.equal(w3.count('statechange'), 0);
        w3.state = 'installed';
        w3.emit('statechange');
        assert.equal(updates, 2);
    });
});

test('dispose before getRegistration resolves and rejected getRegistration produce no notifications or unhandled rejections', async () => {
    const d1 = deferred();
    const sw1 = new FakeTarget();
    sw1.getRegistration = () => d1.promise;
    await withGlobals({ serviceWorker: sw1 }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        dispose();
        const reg = new FakeTarget();
        reg.waiting = new FakeWorker('installed');
        d1.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(reg.count('updatefound'), 0);
    });

    const sw2 = new FakeTarget();
    sw2.getRegistration = () => Promise.reject(new Error('SecurityError'));
    await withGlobals({ serviceWorker: sw2 }, undefined, async () => {
        let updates = 0;
        watchServiceWorkerUpdate(() => { updates += 1; });
        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(sw2.count('controllerchange'), 0);
        // Apply state resets after rejection so a later call can retry.
        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
        assert.equal(sw2.count('controllerchange'), 0);
    });
});

test('applyServiceWorkerUpdate posts SKIP_WAITING (or custom message), guards re-entrancy, and reloads once on controllerchange', async () => {
    const reg = new FakeTarget();
    const waiting = new FakeWorker('installed');
    reg.waiting = waiting;
    const sw = new FakeTarget();
    sw.getRegistration = () => Promise.resolve(reg);
    let reloads = 0;

    await withGlobals({ serviceWorker: sw }, { reload() { reloads += 1; } }, async () => {
        assert.equal(applyServiceWorkerUpdate(''), true);
        // Re-entrant call while in flight is rejected.
        assert.equal(applyServiceWorkerUpdate(''), false);
        await flushMicrotasks();
        assert.deepEqual(waiting.messages, [{ type: 'SKIP_WAITING' }]);
        assert.equal(sw.count('controllerchange'), 1);

        sw.emit('controllerchange');
        sw.emit('controllerchange');
        assert.equal(reloads, 1);
        assert.equal(sw.count('controllerchange'), 0);

        // Custom JSON object message and raw string message.
        assert.equal(applyServiceWorkerUpdate('{"action":"activate"}'), true);
        await flushMicrotasks();
        assert.deepEqual(waiting.messages[1], { action: 'activate' });
        sw.emit('controllerchange');
        assert.equal(reloads, 2);

        assert.equal(applyServiceWorkerUpdate('ACTIVATE_NOW'), true);
        await flushMicrotasks();
        assert.equal(waiting.messages[2], 'ACTIVATE_NOW');
        sw.emit('controllerchange');
        assert.equal(reloads, 3);

        // Missing waiting worker cleans up controllerchange and resets guard.
        reg.waiting = null;
        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 0);
        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
    });
});
test('disposing one watcher does not cancel a pending update while a sibling watcher remains active', async () => {
    const reg = new FakeTarget();
    const waiting = new FakeWorker('installed');
    reg.waiting = waiting;
    const sw = new FakeTarget();
    sw.getRegistration = () => Promise.resolve(reg);
    let reloads = 0;

    await withGlobals({ serviceWorker: sw }, { reload() { reloads += 1; } }, async () => {
        const dispose1 = watchServiceWorkerUpdate(() => {});
        const dispose2 = watchServiceWorkerUpdate(() => {});
        await flushMicrotasks();

        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 1);

        // Disposing watcher 1 leaves the pending apply armed for watcher 2.
        dispose1();
        assert.equal(sw.count('controllerchange'), 1);
        sw.emit('controllerchange');
        assert.equal(reloads, 1);
        assert.equal(sw.count('controllerchange'), 0);

        // Disposing the final watcher cancels any still-pending apply so no listener leaks.
        assert.equal(applyServiceWorkerUpdate(''), true);
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 1);
        dispose2();
        assert.equal(sw.count('controllerchange'), 0);
        sw.emit('controllerchange');
        assert.equal(reloads, 1);
    });
});

test('controllerchange while getRegistration is pending does not reload and arms only after reg.waiting is confirmed', async () => {
    const d1 = deferred();
    const sw1 = new FakeTarget();
    sw1.getRegistration = () => d1.promise;
    let reloads = 0;

    await withGlobals({ serviceWorker: sw1 }, { reload() { reloads += 1; } }, async () => {
        assert.equal(applyServiceWorkerUpdate(''), true);
        assert.equal(sw1.count('controllerchange'), 0);
        sw1.emit('controllerchange');
        assert.equal(reloads, 0);

        // Resolving without a waiting worker leaves no listener and resets the guard.
        d1.resolve(new FakeTarget());
        await flushMicrotasks();
        assert.equal(sw1.count('controllerchange'), 0);
        assert.equal(reloads, 0);

        // Resolving with a waiting worker arms the listener only right before postMessage.
        const d2 = deferred();
        sw1.getRegistration = () => d2.promise;
        assert.equal(applyServiceWorkerUpdate(''), true);
        assert.equal(sw1.count('controllerchange'), 0);
        sw1.emit('controllerchange');
        assert.equal(reloads, 0);

        const reg = new FakeTarget();
        const waiting = new FakeWorker('installed');
        const origPost = waiting.postMessage.bind(waiting);
        let listenerCountAtPost = -1;
        waiting.postMessage = (msg) => {
            listenerCountAtPost = sw1.count('controllerchange');
            origPost(msg);
        };
        reg.waiting = waiting;
        d2.resolve(reg);
        await flushMicrotasks();
        assert.equal(listenerCountAtPost, 1);
        assert.equal(reloads, 0);
        sw1.emit('controllerchange');
        assert.equal(reloads, 1);
        assert.equal(sw1.count('controllerchange'), 0);
    });
});

test('exceptions thrown during getRegistration fulfillment produce zero unhandled rejections and clear apply guard', async () => {
    const rejections = [];
    const onUnhandled = (reason) => rejections.push(reason);
    process.on('unhandledRejection', onUnhandled);
    try {
        const hostileReg = {
            addEventListener() {},
            removeEventListener() {},
            get waiting() {
                throw new Error('hostile waiting getter');
            },
        };
        const sw = new FakeTarget();
        sw.getRegistration = () => Promise.resolve(hostileReg);

        await withGlobals({ serviceWorker: sw }, { reload() {} }, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            assert.equal(applyServiceWorkerUpdate(''), true);
            await flushMicrotasks();
            await new Promise((r) => setImmediate(r));
            assert.equal(rejections.length, 0);
            assert.equal(sw.count('controllerchange'), 0);
            // Apply guard must have cleared so a follow-up attempt succeeds.
            assert.equal(applyServiceWorkerUpdate(''), true);
            await flushMicrotasks();
            await new Promise((r) => setImmediate(r));
            assert.equal(rejections.length, 0);
            dispose();
        });
    } finally {
        process.off('unhandledRejection', onUnhandled);
    }
});

test('falls back to navigator.serviceWorker.ready when getRegistration resolves to undefined', async () => {
    const ready1 = deferred();
    const sw1 = new FakeTarget();
    sw1.controller = null;
    sw1.getRegistration = () => Promise.resolve(undefined);
    sw1.ready = ready1.promise;

    await withGlobals({ serviceWorker: sw1 }, { reload() {} }, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        assert.equal(updates, 0);

        // SW registers and activates after mount (e.g. after first paint).
        const reg = new FakeTarget();
        sw1.controller = {};
        ready1.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(reg.count('updatefound'), 1);

        // Subsequent deployment while the tab stays open notifies once.
        const w2 = new FakeWorker('installing');
        reg.installing = w2;
        reg.emit('updatefound');
        assert.equal(w2.count('statechange'), 1);
        w2.state = 'installed';
        reg.waiting = w2;
        w2.emit('statechange');
        assert.equal(updates, 1);
        assert.equal(w2.count('statechange'), 0);

        // Dispose removes listeners attached via sw.ready.
        dispose();
        assert.equal(reg.count('updatefound'), 0);
        const w3 = new FakeWorker('installing');
        reg.installing = w3;
        reg.emit('updatefound');
        assert.equal(w3.count('statechange'), 0);
        assert.equal(updates, 1);
    });

    // When sw.ready resolves to a registration with a waiting worker, notify immediately.
    const ready2 = deferred();
    const sw2 = new FakeTarget();
    sw2.getRegistration = () => Promise.resolve(undefined);
    sw2.ready = ready2.promise;

    await withGlobals({ serviceWorker: sw2 }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        const reg = new FakeTarget();
        reg.waiting = new FakeWorker('installed');
        ready2.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 1);
        assert.equal(reg.count('updatefound'), 1);
        dispose();
        assert.equal(reg.count('updatefound'), 0);
    });
});

test('sw.ready respects dispose, ignores rejected/throwing ready, and is skipped when getRegistration finds a registration', async () => {
    const rejections = [];
    const onUnhandled = (reason) => rejections.push(reason);
    process.on('unhandledRejection', onUnhandled);
    try {
        // Dispose while sw.ready is pending prevents attaching or notifying on resolution.
        const ready1 = deferred();
        const sw1 = new FakeTarget();
        sw1.getRegistration = () => Promise.resolve(undefined);
        sw1.ready = ready1.promise;
        await withGlobals({ serviceWorker: sw1 }, undefined, async () => {
            let updates = 0;
            const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
            await flushMicrotasks();
            dispose();
            const reg = new FakeTarget();
            reg.waiting = new FakeWorker('installed');
            ready1.resolve(reg);
            await flushMicrotasks();
            assert.equal(updates, 0);
            assert.equal(reg.count('updatefound'), 0);
        });

        // Rejected sw.ready produces no notifications or unhandled rejections.
        const sw2 = new FakeTarget();
        sw2.getRegistration = () => Promise.resolve(undefined);
        sw2.ready = Promise.reject(new Error('ready failed'));
        await withGlobals({ serviceWorker: sw2 }, undefined, async () => {
            let updates = 0;
            const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
            await flushMicrotasks();
            await new Promise((r) => setImmediate(r));
            assert.equal(updates, 0);
            dispose();
        });

        // Throwing sw.ready getter and hostile registration from sw.ready produce zero unhandled rejections.
        const sw3 = new FakeTarget();
        sw3.getRegistration = () => Promise.resolve(undefined);
        Object.defineProperty(sw3, 'ready', {
            get() {
                throw new Error('ready getter blocked');
            },
        });
        await withGlobals({ serviceWorker: sw3 }, undefined, async () => {
            let updates = 0;
            const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
            await flushMicrotasks();
            await new Promise((r) => setImmediate(r));
            assert.equal(updates, 0);
            dispose();
        });

        const sw4 = new FakeTarget();
        sw4.getRegistration = () => Promise.resolve(undefined);
        sw4.ready = Promise.resolve({
            addEventListener() {},
            removeEventListener() {},
            get waiting() {
                throw new Error('hostile ready waiting getter');
            },
        });
        await withGlobals({ serviceWorker: sw4 }, undefined, async () => {
            let updates = 0;
            const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
            await flushMicrotasks();
            await new Promise((r) => setImmediate(r));
            assert.equal(updates, 0);
            dispose();
        });

        // When getRegistration already returns a registration, sw.ready is not read.
        let readyReads = 0;
        const existingReg = new FakeTarget();
        const sw5 = new FakeTarget();
        sw5.getRegistration = () => Promise.resolve(existingReg);
        Object.defineProperty(sw5, 'ready', {
            get() {
                readyReads += 1;
                return Promise.resolve(existingReg);
            },
        });
        await withGlobals({ serviceWorker: sw5 }, undefined, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            await flushMicrotasks();
            assert.equal(readyReads, 0);
            assert.equal(existingReg.count('updatefound'), 1);
            dispose();
        });

        assert.equal(rejections.length, 0);
    } finally {
        process.off('unhandledRejection', onUnhandled);
    }
});