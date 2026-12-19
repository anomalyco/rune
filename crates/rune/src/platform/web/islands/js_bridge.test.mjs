import assert from 'node:assert/strict';
import test from 'node:test';
import {
    CANVAS_ATTR,
    HOST_ATTR,
    ISLAND_NAME_ATTR,
    createOwnedCanvas,
    dispatchIslandEvent,
    removeOwnedCanvas,
} from './js_bridge.js';

function makeElement(tag, doc, { connected = true, throwOnAppend = false } = {}) {
    const attrs = new Map();
    const styles = new Map();
    const listeners = new Map();
    const el = {
        tagName: tag.toUpperCase(),
        ownerDocument: doc,
        parentNode: null,
        children: [],
        get isConnected() {
            return connected && (this.parentNode === null || this.parentNode.isConnected);
        },
        setConnected(next) {
            connected = next;
        },
        style: {
            setProperty(name, value) {
                styles.set(name, String(value));
            },
            getPropertyValue(name) {
                return styles.get(name) ?? '';
            },
        },
        setAttribute(name, value) {
            attrs.set(name, String(value));
        },
        getAttribute(name) {
            return attrs.has(name) ? attrs.get(name) : null;
        },
        hasAttribute(name) {
            return attrs.has(name);
        },
        removeAttribute(name) {
            attrs.delete(name);
        },
        appendChild(child) {
            if (throwOnAppend) throw new Error('append blocked');
            child.parentNode = this;
            this.children.push(child);
            return child;
        },
        removeChild(child) {
            const idx = this.children.indexOf(child);
            if (idx !== -1) this.children.splice(idx, 1);
            child.parentNode = null;
            return child;
        },
        remove() {
            if (this.parentNode) this.parentNode.removeChild(this);
        },
        addEventListener(type, fn) {
            if (!listeners.has(type)) listeners.set(type, new Set());
            listeners.get(type).add(fn);
        },
        removeEventListener(type, fn) {
            listeners.get(type)?.delete(fn);
        },
        dispatchEvent(event) {
            let cur = this;
            while (cur) {
                const set = listeners.get(event.type);
                if (set && cur === this) {
                    for (const fn of Array.from(set)) fn(event);
                } else if (cur !== this) {
                    cur._deliverBubble(event);
                }
                if (!event.bubbles) break;
                cur = cur.parentNode;
            }
            return !event.defaultPrevented;
        },
        _deliverBubble(event) {
            const set = listeners.get(event.type);
            if (!set) return;
            for (const fn of Array.from(set)) fn(event);
        },
    };
    return el;
}

class FakeCustomEvent {
    constructor(type, init = {}) {
        this.type = type;
        this.detail = 'detail' in init ? init.detail : null;
        this.bubbles = !!init.bubbles;
        this.composed = !!init.composed;
        this.cancelable = !!init.cancelable;
        this.defaultPrevented = false;
    }
    preventDefault() {
        if (this.cancelable) this.defaultPrevented = true;
    }
}

function makeDoc() {
    const doc = {
        defaultView: { CustomEvent: FakeCustomEvent },
        createElement(tag) {
            return makeElement(tag, doc);
        },
    };
    return doc;
}

test('createOwnedCanvas styles a 100%x100% canvas and removeOwnedCanvas cleans up idempotently', () => {
    const doc = makeDoc();
    const container = makeElement('div', doc);

    const canvas = createOwnedCanvas(container, 'counter');
    assert.equal(canvas.tagName, 'CANVAS');
    assert.equal(canvas.parentNode, container);
    assert.equal(container.children.length, 1);
    assert.equal(container.getAttribute(HOST_ATTR), 'counter');
    assert.equal(canvas.getAttribute(CANVAS_ATTR), '');
    assert.equal(canvas.getAttribute(ISLAND_NAME_ATTR), 'counter');
    assert.equal(canvas.style.getPropertyValue('display'), 'block');
    assert.equal(canvas.style.getPropertyValue('width'), '100%');
    assert.equal(canvas.style.getPropertyValue('height'), '100%');

    // Duplicate mount on the same occupied container is rejected.
    assert.throws(() => createOwnedCanvas(container, 'counter'), /already hosts/);
    assert.equal(container.children.length, 1);

    // First unmount removes the canvas and marker; second call is a safe no-op.
    removeOwnedCanvas(container, canvas);
    assert.equal(container.children.length, 0);
    assert.equal(canvas.parentNode, null);
    assert.equal(container.hasAttribute(HOST_ATTR), false);
    assert.doesNotThrow(() => removeOwnedCanvas(container, canvas));
});

test('createOwnedCanvas rejects detached containers and rolls back on appendChild failure', () => {
    const doc = makeDoc();
    const detached = makeElement('div', doc, { connected: false });
    assert.throws(() => createOwnedCanvas(detached, 'panel'), /not connected/);
    assert.equal(detached.hasAttribute(HOST_ATTR), false);

    const blocked = makeElement('div', doc, { throwOnAppend: true });
    assert.throws(() => createOwnedCanvas(blocked, 'panel'), /append blocked/);
    assert.equal(blocked.hasAttribute(HOST_ATTR), false);
});

test('supports StrictMode remount, ignores stale cleanup, and isolates sibling and nested islands', () => {
    const doc = makeDoc();
    const hostA = makeElement('div', doc);
    const hostB = makeElement('div', doc);
    const nested = makeElement('div', doc);
    hostA.appendChild(nested);

    const first = createOwnedCanvas(hostA, 'a');
    const nestedCanvas = createOwnedCanvas(nested, 'nested');
    const siblingCanvas = createOwnedCanvas(hostB, 'b');

    // StrictMode unmount -> remount on hostA yields a fresh canvas while keeping nested/sibling intact.
    removeOwnedCanvas(hostA, first);
    const second = createOwnedCanvas(hostA, 'a');
    assert.notEqual(second, first);
    assert.equal(nested.getAttribute(HOST_ATTR), 'nested');
    assert.equal(nestedCanvas.parentNode, nested);
    assert.equal(hostB.getAttribute(HOST_ATTR), 'b');
    assert.equal(siblingCanvas.parentNode, hostB);

    // A stale removeOwnedCanvas for the first canvas must not strip hostA's active marker.
    removeOwnedCanvas(hostA, first);
    assert.equal(hostA.getAttribute(HOST_ATTR), 'a');
    assert.equal(second.parentNode, hostA);

    removeOwnedCanvas(hostA, second);
    removeOwnedCanvas(nested, nestedCanvas);
    removeOwnedCanvas(hostB, siblingCanvas);
    assert.equal(hostA.hasAttribute(HOST_ATTR), false);
    assert.equal(nested.hasAttribute(HOST_ATTR), false);
    assert.equal(hostB.hasAttribute(HOST_ATTR), false);
});

test('dispatchIslandEvent parses JSON, bubbles with composed/cancelable, and handles errors', () => {
    const doc = makeDoc();
    const parent = makeElement('section', doc);
    const host = makeElement('div', doc);
    parent.appendChild(host);

    const received = [];
    parent.addEventListener('rune-change', (ev) => {
        received.push({
            type: ev.type,
            detail: ev.detail,
            bubbles: ev.bubbles,
            composed: ev.composed,
            cancelable: ev.cancelable,
        });
    });

    assert.equal(dispatchIslandEvent(host, 'rune-change', '{"count":4,"ok":true}'), true);
    assert.equal(dispatchIslandEvent(host, 'rune-change', '   '), true);
    assert.deepEqual(received, [
        { type: 'rune-change', detail: { count: 4, ok: true }, bubbles: true, composed: true, cancelable: true },
        { type: 'rune-change', detail: null, bubbles: true, composed: true, cancelable: true },
    ]);

    // preventDefault causes dispatchIslandEvent to return false.
    const canceler = (ev) => ev.preventDefault();
    host.addEventListener('rune-change', canceler);
    assert.equal(dispatchIslandEvent(host, 'rune-change', '{"count":5}'), false);
    host.removeEventListener('rune-change', canceler);

    // Listener exceptions are logged and swallowed instead of trapping WASM.
    const origError = console.error;
    const errors = [];
    console.error = (err) => errors.push(err);
    const boom = () => {
        throw new Error('listener boom');
    };
    host.addEventListener('rune-change', boom);
    try {
        assert.equal(dispatchIslandEvent(host, 'rune-change', '{}'), false);
        assert.equal(errors.length, 1);
    } finally {
        host.removeEventListener('rune-change', boom);
        console.error = origError;
    }

    // Invalid event types and malformed JSON throw before dispatching.
    assert.throws(() => dispatchIslandEvent(host, '', '{}'), TypeError);
    assert.throws(() => dispatchIslandEvent(host, 'bad\0type', '{}'), TypeError);
    assert.throws(() => dispatchIslandEvent(host, 'rune-change', '{broken'), SyntaxError);
});
