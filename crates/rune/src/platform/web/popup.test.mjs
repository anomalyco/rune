import assert from 'node:assert/strict';
import test from 'node:test';

function makeEventTarget() {
    const listeners = new Map();
    return {
        listeners,
        addEventListener(type, fn) {
            let list = listeners.get(type);
            if (!list) { list = []; listeners.set(type, list); }
            list.push(fn);
        },
        removeEventListener(type, fn) {
            const list = listeners.get(type);
            if (!list) return;
            const i = list.indexOf(fn);
            if (i >= 0) list.splice(i, 1);
        },
        dispatch(type, event = {}) {
            const list = [...(listeners.get(type) ?? [])];
            for (const fn of list) fn({ type, ...event });
        },
        listenerCount() {
            let n = 0;
            for (const list of listeners.values()) n += list.length;
            return n;
        },
    };
}

function makeFakeRealm({ title = '', width = 800, height = 600, dpr = 1, hidden = false, focused = true } = {}) {
    const doc = Object.assign(makeEventTarget(), {
        nodeType: 9,
        title,
        hidden,
        visibilityState: hidden ? 'hidden' : 'visible',
        activeElement: null,
        defaultView: null,
        hasFocus() { return doc._focused; },
        _focused: focused,
        querySelectorAll() { return []; },
        createTextNode(text) { return { nodeType: 3, textContent: String(text), ownerDocument: doc }; },
        createElement(tag) {
            const attrs = new Map();
            const el = Object.assign(makeEventTarget(), {
                tagName: String(tag).toUpperCase(),
                ownerDocument: doc,
                style: { cssText: '', setProperty() {}, removeProperty() {} },
                children: [],
                parentElement: null,
                parentNode: null,
                isConnected: true,
                offsetWidth: width,
                offsetHeight: height,
                offsetLeft: 0,
                offsetTop: 0,
                tabIndex: 0,
                inert: false,
                setAttribute(k, v) { attrs.set(k, String(v)); if (k === 'id') el.id = String(v); },
                getAttribute(k) { return attrs.get(k) ?? null; },
                hasAttribute(k) { return attrs.has(k); },
                removeAttribute(k) { attrs.delete(k); },
                getRootNode() { return doc; },
                getBoundingClientRect() { return { left: 0, top: 0, right: width, bottom: height, width, height }; },
                append(...nodes) {
                    for (const n of nodes) {
                        n.parentElement = el;
                        n.parentNode = el;
                        el.children.push(n);
                    }
                },
                insertBefore(n, before) {
                    n.parentElement = el;
                    n.parentNode = el;
                    const i = before ? el.children.indexOf(before) : -1;
                    if (i >= 0) el.children.splice(i, 0, n);
                    else el.children.push(n);
                    return n;
                },
                after(n) { el.parentElement?.append(n); },
                remove() {
                    if (!el.parentElement) return;
                    const i = el.parentElement.children.indexOf(el);
                    if (i >= 0) el.parentElement.children.splice(i, 1);
                    el.parentElement = null;
                    el.parentNode = null;
                },
                contains(other) {
                    let cur = other;
                    while (cur) { if (cur === el) return true; cur = cur.parentElement; }
                    return false;
                },
                focus() { doc.activeElement = el; },
                blur() { if (doc.activeElement === el) doc.activeElement = doc.body; },
                dispatchEvent(ev) { el.dispatch(ev.type, ev); return !ev.defaultPrevented; },
            });
            return el;
        },
    });
    doc.documentElement = doc.createElement('html');
    doc.head = doc.createElement('head');
    doc.body = doc.createElement('body');
    doc.activeElement = doc.body;

    const rafQueue = [];
    const win = Object.assign(makeEventTarget(), {
        document: doc,
        closed: false,
        innerWidth: width,
        innerHeight: height,
        outerWidth: width,
        outerHeight: height + 28,
        screenX: 100,
        screenY: 50,
        devicePixelRatio: dpr,
        focusCalls: 0,
        closeCalls: 0,
        movedTo: null,
        resizedTo: null,
        rafQueue,
        focus() { win.focusCalls++; },
        close() { win.closeCalls++; win.closed = true; },
        moveTo(x, y) { win.movedTo = [x, y]; win.screenX = x; win.screenY = y; },
        resizeTo(w, h) { win.resizedTo = [w, h]; win.outerWidth = w; win.outerHeight = h; },
        requestAnimationFrame(cb) { rafQueue.push(cb); return rafQueue.length; },
        cancelAnimationFrame(id) { if (rafQueue[id - 1]) rafQueue[id - 1] = null; },
        getComputedStyle() {
            return { position: 'static', paddingTop: '0', paddingRight: '0', paddingBottom: '0', paddingLeft: '0', fontSize: '16px', direction: 'ltr', color: 'rgb(0,0,0)' };
        },
        matchMedia() {
            return { matches: false, addEventListener() {}, removeEventListener() {} };
        },
        ResizeObserver: class { observe() {} unobserve() {} disconnect() {} },
        CustomEvent: class { constructor(type, init = {}) { this.type = type; Object.assign(this, init); } },
    });
    doc.defaultView = win;
    return { win, doc };
}

function withGlobals(opener, fn) {
    const next = {
        window: opener.win,
        document: opener.doc,
        matchMedia: opener.win.matchMedia,
        getComputedStyle: opener.win.getComputedStyle,
        ResizeObserver: opener.win.ResizeObserver,
        requestAnimationFrame: opener.win.requestAnimationFrame,
        cancelAnimationFrame: opener.win.cancelAnimationFrame,
        CustomEvent: opener.win.CustomEvent,
        innerWidth: opener.win.innerWidth,
        innerHeight: opener.win.innerHeight,
    };
    const prev = new Map();
    for (const [k, value] of Object.entries(next)) {
        prev.set(k, Object.getOwnPropertyDescriptor(globalThis, k));
        Object.defineProperty(globalThis, k, { value, configurable: true, writable: true });
    }
    return Promise.resolve().then(fn).finally(() => {
        for (const [k, desc] of prev.entries()) {
            if (desc) Object.defineProperty(globalThis, k, desc);
            else delete globalThis[k];
        }
    });
}

test('openPopupWindow handles blocked popups, initializes popup document, and reports close once', async () => {
    const platform = await import('./platform.js');
    const opener = makeFakeRealm({ title: 'Opener' });
    opener.doc.documentElement.setAttribute('lang', 'en');
    const popup = makeFakeRealm({ width: 480, height: 320 });

    await withGlobals(opener, () => {
        // Blocked popup returns an error handle without throwing.
        opener.win.open = () => null;
        const blocked = platform.openPopupWindow('Inspector', 'popup=yes,width=480,height=320', false, () => {});
        assert.match(platform.popupError(blocked), /blocked/i);
        assert.equal(platform.popupCanvas(blocked), null);

        // Allowed popup creates a canvas in popup.document, copies lang, and sets title.
        let openArgs = null;
        opener.win.open = (...args) => { openArgs = args; return popup.win; };
        let closes = 0;
        const h = platform.openPopupWindow('Inspector', 'popup=yes,width=480,height=320', false, () => { closes++; });
        assert.equal(platform.popupError(h), null);
        assert.deepEqual(openArgs, ['', '_blank', 'popup=yes,width=480,height=320']);
        assert.equal(popup.doc.title, 'Inspector');
        assert.equal(popup.doc.documentElement.getAttribute('lang'), 'en');
        const canvas = platform.popupCanvas(h);
        assert.equal(canvas.ownerDocument, popup.doc);
        assert.equal(popup.win.focusCalls, 1);
        assert.equal(platform.isPopupClosed(h), false);

        // Move / resize / bounds operate on the popup window.
        platform.movePopup(h, 200, 150);
        platform.resizePopup(h, 500, 400);
        assert.deepEqual(popup.win.movedTo, [200, 150]);
        assert.deepEqual(popup.win.resizedTo, [500, 428]);
        assert.deepEqual(platform.popupBounds(h), [200, 150, 480, 320, 500, 428]);

        // Persisted pagehide (bfcache) does not close; non-persisted pagehide + unload fires once.
        popup.win.dispatch('pagehide', { persisted: true });
        assert.equal(closes, 0);
        popup.win.dispatch('pagehide', { persisted: false });
        popup.win.dispatch('unload', {});
        assert.equal(closes, 1);
        assert.equal(platform.isPopupClosed(h), true);
        platform.closePopup(h);
    });
});

test('viewport() and bridge.mount() attach listeners, DOM, a11y mirror, and rAF to popup ownerDocument/defaultView', async () => {
    const platform = await import('./platform.js');
    const bridge = await import('./bridge.js');
    const opener = makeFakeRealm({ title: 'Opener', width: 1200, height: 900, hidden: true, focused: false });
    const popup = makeFakeRealm({ title: 'Inspector', width: 420, height: 300, dpr: 2, hidden: false, focused: true });
    const canvas = popup.doc.createElement('canvas');
    popup.doc.body.append(canvas);

    await withGlobals(opener, async () => {
        const vpEvents = [];
        const disposeVp = platform.viewport(canvas, (json) => { vpEvents.push(JSON.parse(json)); return true; }, false);
        const bridgeEvents = [];
        const h = bridge.mount(canvas, (json) => { bridgeEvents.push(JSON.parse(json)); return true; }, false, false, false);

        // Opener document/window receive zero listeners and zero mounted DOM nodes.
        assert.equal(opener.win.listenerCount(), 0);
        assert.equal(opener.doc.listenerCount(), 0);
        assert.equal(opener.doc.body.children.length, 0);
        assert.equal(opener.doc.head.children.length, 0);

        // Popup document/window received the listeners, IME fields, and a11y mirror.
        assert.ok(popup.win.listenerCount() > 0);
        assert.ok(popup.doc.listenerCount() > 0);
        assert.ok(popup.doc.body.children.some((el) => el.hasAttribute?.('data-rune-a11y')));
        assert.ok(popup.doc.body.children.some((el) => el.tagName === 'TEXTAREA'));

        // Live-region announcements and `presented` schedule rAF on the popup, not the hidden opener.
        bridge.announceA11y(h, 'Popped out', false);
        bridge.presented(h);
        assert.equal(opener.win.rafQueue.length, 0);
        assert.ok(popup.win.rafQueue.length >= 2);

        // Microtask init snapshot reports the popup's visibility/focus/size, not the hidden opener's.
        await new Promise((r) => queueMicrotask(r));
        const init = vpEvents.find((e) => e.kind === 'init');
        assert.ok(init);
        assert.equal(init.visible, true);
        assert.equal(init.focused, true);
        assert.equal(init.h, 300);

        bridge.destroy(h);
        disposeVp();
        assert.equal(popup.win.listenerCount(), 0);
        assert.equal(popup.doc.listenerCount(), 0);
    });
});
