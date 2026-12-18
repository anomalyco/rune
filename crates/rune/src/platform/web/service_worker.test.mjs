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

test('attaches after deferred registration via sw.ready without firing on first install', async () => {
    const readyDef = deferred();
    const sw = new FakeTarget();
    sw.controller = null;
    sw.ready = readyDef.promise;
    sw.getRegistration = () => Promise.resolve(undefined);

    await withGlobals({ serviceWorker: sw }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(sw.count('controllerchange'), 1);

        // First-ever registration resolves with an installing worker and no controller -> no notification.
        const reg = new FakeTarget();
        const v1 = new FakeWorker('installing');
        reg.installing = v1;
        readyDef.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(reg.count('updatefound'), 1);
        assert.equal(sw.count('controllerchange'), 0);
        v1.state = 'installed';
        v1.emit('statechange');
        assert.equal(updates, 0);

        // Subsequent update while controlled fires once.
        sw.controller = v1;
        reg.installing = null;
        const v2 = new FakeWorker('installing');
        reg.installing = v2;
        reg.emit('updatefound');
        v2.state = 'installed';
        reg.waiting = v2;
        v2.emit('statechange');
        assert.equal(updates, 1);

        dispose();
        assert.equal(reg.count('updatefound'), 0);
        assert.equal(sw.count('controllerchange'), 0);
    });
});

test('deferred attach via sw.ready notifies for existing waiting or controlled installing worker', async () => {
    const readyDef = deferred();
    const sw = new FakeTarget();
    sw.controller = {};
    sw.ready = readyDef.promise;
    sw.getRegistration = () => Promise.resolve(undefined);

    await withGlobals({ serviceWorker: sw }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        const reg = new FakeTarget();
        const waiting = new FakeWorker('installed');
        reg.waiting = waiting;
        readyDef.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 1);
        dispose();
        assert.equal(reg.count('updatefound'), 0);
    });
});

test('dispose before sw.ready resolves cleans up controllerchange and skips attach', async () => {
    const readyDef = deferred();
    const sw = new FakeTarget();
    sw.controller = {};
    sw.ready = readyDef.promise;
    sw.getRegistration = () => Promise.resolve(undefined);

    await withGlobals({ serviceWorker: sw }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 1);

        dispose();
        assert.equal(sw.count('controllerchange'), 0);

        const reg = new FakeTarget();
        reg.waiting = new FakeWorker('installed');
        readyDef.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        assert.equal(reg.count('updatefound'), 0);
    });
});

test('controllerchange fallback attaches once, deduplicates with sw.ready, and switches on a new registration', async () => {
    const readyDef = deferred();
    const reg1 = new FakeTarget();
    const reg2 = new FakeTarget();
    let currentReg = undefined;
    const sw = new FakeTarget();
    sw.controller = {};
    sw.ready = readyDef.promise;
    sw.getRegistration = () => Promise.resolve(currentReg);

    await withGlobals({ serviceWorker: sw }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 1);

        // controllerchange before registration exists leaves listener armed.
        sw.emit('controllerchange');
        await flushMicrotasks();
        assert.equal(sw.count('controllerchange'), 1);

        // controllerchange once reg1 exists attaches updatefound and detaches controllerchange.
        currentReg = reg1;
        sw.emit('controllerchange');
        await flushMicrotasks();
        assert.equal(reg1.count('updatefound'), 1);
        assert.equal(sw.count('controllerchange'), 0);

        // Resolving sw.ready to a replacement registration swaps listeners cleanly without leaks.
        readyDef.resolve(reg2);
        await flushMicrotasks();
        assert.equal(reg1.count('updatefound'), 0);
        assert.equal(reg2.count('updatefound'), 1);

        const w = new FakeWorker('installing');
        reg2.installing = w;
        reg2.emit('updatefound');
        w.state = 'installed';
        reg2.waiting = w;
        w.emit('statechange');
        assert.equal(updates, 1);

        dispose();
        assert.equal(reg2.count('updatefound'), 0);
    });
});

test('missing, throwing, or rejected sw.ready and hostile deferred registrations produce zero unhandled rejections', async () => {
    const rejections = [];
    const onUnhandled = (reason) => rejections.push(reason);
    process.on('unhandledRejection', onUnhandled);
    try {
        // Missing / non-thenable sw.ready.
        const swMissing = new FakeTarget();
        swMissing.ready = null;
        swMissing.getRegistration = () => Promise.resolve(undefined);
        await withGlobals({ serviceWorker: swMissing }, undefined, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            await flushMicrotasks();
            dispose();
            assert.equal(swMissing.count('controllerchange'), 0);
        });

        // Throwing sw.ready getter.
        const swThrow = new FakeTarget();
        Object.defineProperty(swThrow, 'ready', { get() { throw new Error('denied'); } });
        swThrow.getRegistration = () => Promise.resolve(undefined);
        await withGlobals({ serviceWorker: swThrow }, undefined, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            await flushMicrotasks();
            dispose();
        });

        // Rejected sw.ready.
        const swRej = new FakeTarget();
        swRej.ready = Promise.reject(new Error('ready rejected'));
        swRej.getRegistration = () => Promise.resolve(undefined);
        await withGlobals({ serviceWorker: swRej }, undefined, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            await flushMicrotasks();
            dispose();
        });

        // Hostile registration resolved via sw.ready.
        const swHostile = new FakeTarget();
        swHostile.ready = Promise.resolve({
            addEventListener() {},
            removeEventListener() {},
            get waiting() { throw new Error('hostile waiting'); },
        });
        swHostile.getRegistration = () => Promise.resolve(undefined);
        await withGlobals({ serviceWorker: swHostile }, undefined, async () => {
            const dispose = watchServiceWorkerUpdate(() => {});
            await flushMicrotasks();
            dispose();
        });

        await new Promise((r) => setImmediate(r));
        assert.equal(rejections.length, 0);
    } finally {
        process.off('unhandledRejection', onUnhandled);
    }
});

test('deferred attach ignores reg.waiting without controller and notifies when controlled (waiting or installing)', async () => {
    // Without a controller (first install), deferred reg.waiting must not fire.
    const dUncontrolled = deferred();
    const sw1 = new FakeTarget();
    sw1.controller = null;
    sw1.ready = dUncontrolled.promise;
    sw1.getRegistration = () => Promise.resolve(undefined);
    await withGlobals({ serviceWorker: sw1 }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        const reg = new FakeTarget();
        reg.waiting = new FakeWorker('installed');
        dUncontrolled.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        dispose();
    });

    // With a controller, deferred reg.installing notifies once it reaches installed.
    const dInstalling = deferred();
    const sw2 = new FakeTarget();
    sw2.controller = {};
    sw2.ready = dInstalling.promise;
    sw2.getRegistration = () => Promise.resolve(undefined);
    await withGlobals({ serviceWorker: sw2 }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        const reg = new FakeTarget();
        const w = new FakeWorker('installing');
        reg.installing = w;
        dInstalling.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 0);
        w.state = 'installed';
        reg.waiting = w;
        w.emit('statechange');
        assert.equal(updates, 1);
        dispose();
    });

    // controllerchange and sw.ready resolving to the same registration deduplicate updatefound.
    const dSame = deferred();
    const sameReg = new FakeTarget();
    const sw3 = new FakeTarget();
    sw3.controller = {};
    sw3.ready = dSame.promise;
    let calls = 0;
    sw3.getRegistration = () => Promise.resolve(++calls === 1 ? undefined : sameReg);
    await withGlobals({ serviceWorker: sw3 }, undefined, async () => {
        const dispose = watchServiceWorkerUpdate(() => {});
        await flushMicrotasks();
        sw3.emit('controllerchange');
        await flushMicrotasks();
        dSame.resolve(sameReg);
        await flushMicrotasks();
        assert.equal(sameReg.count('updatefound'), 1);
        dispose();
    });
});

test('throwing addEventListener/removeEventListener getters do not block sw.ready or dispose', async () => {
    const reg = new FakeTarget();
    const readyDef = deferred();
    const sw = {
        controller: {},
        ready: readyDef.promise,
        getRegistration: () => Promise.resolve(undefined),
        get addEventListener() { throw new Error('boom add'); },
        get removeEventListener() { throw new Error('boom remove'); },
    };
    await withGlobals({ serviceWorker: sw }, undefined, async () => {
        let updates = 0;
        const dispose = watchServiceWorkerUpdate(() => { updates += 1; });
        await flushMicrotasks();
        reg.waiting = new FakeWorker('installed');
        readyDef.resolve(reg);
        await flushMicrotasks();
        assert.equal(updates, 1);
        assert.equal(reg.count('updatefound'), 1);
        Object.defineProperty(reg, 'removeEventListener', {
            get() { throw new Error('boom reg remove'); },
            configurable: true,
        });
        assert.doesNotThrow(() => dispose());
    });
});