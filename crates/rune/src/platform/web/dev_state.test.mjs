import assert from 'node:assert/strict';
import test from 'node:test';
import {
    clearDevState,
    devStatePathname,
    installDevStateSave,
    installDevTeardown,
    takeDevState,
    writeDevState,
} from './dev_state.js';

function withGlobals(overrides, fn) {
    const saved = new Map();
    for (const [key, desc] of Object.entries(overrides)) {
        saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
        Object.defineProperty(globalThis, key, {
            configurable: true,
            enumerable: true,
            ...('value' in desc ? { writable: true } : {}),
            ...desc,
        });
    }
    try {
        return fn();
    } finally {
        for (const [key, desc] of saved.entries()) {
            if (desc === undefined) delete globalThis[key];
            else Object.defineProperty(globalThis, key, desc);
        }
    }
}

function makeMemoryStorage() {
    const map = new Map();
    return {
        map,
        getItem(k) { return map.has(k) ? map.get(k) : null; },
        setItem(k, v) { map.set(String(k), String(v)); },
        removeItem(k) { map.delete(k); },
    };
}

test('writeDevState and takeDevState round-trip and clear on read', () => {
    const storage = makeMemoryStorage();
    withGlobals({ sessionStorage: { value: storage } }, () => {
        assert.equal(takeDevState('rune.dev_state.v1:abc'), undefined);
        assert.equal(writeDevState('rune.dev_state.v1:abc', 'aGVsbG8='), true);
        assert.equal(takeDevState('rune.dev_state.v1:abc'), 'aGVsbG8=');
        assert.equal(storage.map.has('rune.dev_state.v1:abc'), false, 'entry must be cleared on read');
        assert.equal(takeDevState('rune.dev_state.v1:abc'), undefined);
    });
});

test('writeDevState silently handles QuotaExceededError and clears stale entry', () => {
    const map = new Map([['k', 'stale']]);
    const throwingStorage = {
        getItem(k) { return map.get(k) ?? null; },
        setItem() { throw new DOMException('Quota exceeded', 'QuotaExceededError'); },
        removeItem(k) { map.delete(k); },
    };
    withGlobals({ sessionStorage: { value: throwingStorage } }, () => {
        assert.equal(writeDevState('k', 'new-value'), false);
        assert.equal(map.has('k'), false, 'stale entry must be cleared when write fails');
    });
});

test('storage helpers silently survive throwing sessionStorage getter', () => {
    const throwingDesc = {
        get() { throw new DOMException('Access denied', 'SecurityError'); },
    };
    withGlobals({ sessionStorage: throwingDesc }, () => {
        assert.equal(takeDevState('k'), undefined);
        assert.equal(writeDevState('k', 'v'), false);
        assert.doesNotThrow(() => clearDevState('k'));
    });
});

test('devStatePathname returns location.pathname or empty string', () => {
    withGlobals({ location: { value: { pathname: '/app/index.html' } } }, () => {
        assert.equal(devStatePathname(), '/app/index.html');
    });
    withGlobals({ location: { value: undefined } }, () => {
        assert.equal(devStatePathname(), '');
    });
});

test('installDevStateSave registers window.__runeDevSave and pagehide and cleans up on dispose', () => {
    const listeners = new Map();
    withGlobals(
        {
            addEventListener: {
                value(type, fn) {
                    if (!listeners.has(type)) listeners.set(type, new Set());
                    listeners.get(type).add(fn);
                },
            },
            removeEventListener: {
                value(type, fn) {
                    listeners.get(type)?.delete(fn);
                },
            },
        },
        () => {
            let calls = 0;
            const dispose1 = installDevStateSave(() => {
                calls += 1;
            });
            assert.equal(typeof globalThis.__runeDevSave, 'function');
            assert.equal(listeners.get('pagehide')?.size, 1);

            globalThis.__runeDevSave();
            assert.equal(calls, 1);

            for (const fn of listeners.get('pagehide')) fn();
            assert.equal(calls, 2);

            // A throwing callback must not prevent other callbacks from running.
            const dispose2 = installDevStateSave(() => {
                throw new Error('boom');
            });
            assert.doesNotThrow(() => globalThis.__runeDevSave());
            assert.equal(calls, 3);

            // Disposing one keeps hook alive until the last callback disposes.
            dispose2();
            assert.equal(typeof globalThis.__runeDevSave, 'function');
            assert.equal(listeners.get('pagehide')?.size, 1);

            dispose1();
            assert.equal(globalThis.__runeDevSave, undefined);
            assert.equal(listeners.get('pagehide')?.size, 0);
        },
    );
});

test('installDevTeardown resolves true on finish(true), false on reject/dispose, and scopes cleanup', async () => {
    const saved = Object.getOwnPropertyDescriptor(globalThis, '__runeDevTeardown');
    try {
        let exits = 0;
        const finish1 = installDevTeardown(() => {
            exits += 1;
            return true;
        });
        assert.equal(typeof globalThis.__runeDevTeardown, 'function');
        const pending = globalThis.__runeDevTeardown(500);
        assert.equal(exits, 1);
        // Concurrent second call resolves false instead of overwriting the pending resolver.
        assert.equal(await globalThis.__runeDevTeardown(500), false);
        finish1(true);
        assert.equal(await pending, true);
        assert.equal(globalThis.__runeDevTeardown, undefined);

        // Rejected or throwing requestExit resolves false immediately.
        const finish2 = installDevTeardown(() => false);
        assert.equal(await globalThis.__runeDevTeardown(500), false);
        finish2(false);

        const finish3 = installDevTeardown(() => { throw new Error('boom'); });
        assert.equal(await globalThis.__runeDevTeardown(500), false);
        finish3(false);

        // Disposing an older registration must not delete a newer registration's hook.
        const finishOld = installDevTeardown(() => true);
        const finishNew = installDevTeardown(() => true);
        const newHook = globalThis.__runeDevTeardown;
        finishOld(false);
        assert.equal(globalThis.__runeDevTeardown, newHook);
        const pendingNew = globalThis.__runeDevTeardown(500);
        finishNew(false);
        assert.equal(await pendingNew, false);
        assert.equal(globalThis.__runeDevTeardown, undefined);
    } finally {
        if (saved === undefined) delete globalThis.__runeDevTeardown;
        else Object.defineProperty(globalThis, '__runeDevTeardown', saved);
    }
});
