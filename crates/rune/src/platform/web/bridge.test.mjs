import assert from 'node:assert/strict';
import test from 'node:test';

class FakeNode {
    constructor(tagName) {
        this.tagName = tagName.toUpperCase();
        this.style = { cssText: '', setProperty() {} };
        this._attrs = new Map();
        this.listeners = new Map();
        this._captureListeners = new Map();
        this.children = [];
        this.parentElement = null;
        this.tabIndex = 0;
        this._inert = false;
        this.inputMode = '';
        this.type = '';
        this.wrap = '';
        this.autocomplete = '';
        this.spellcheck = true;
        this._value = '';
        this.selectionStart = 0;
        this.selectionEnd = 0;
        this.selectionDirection = 'forward';
        this.onFocus = null;
    }

    get inert() { return this._inert; }
    set inert(next) {
        this._inert = Boolean(next);
        if (this._inert && globalThis.document?.activeElement === this) {
            globalThis.document.activeElement = globalThis.document.body;
            this.dispatchEvent({ type: 'blur' });
        }
    }

    get value() { return this._value; }
    set value(next) {
        // HTML <textarea> normalizes CRLF and lone CR to LF in its API value.
        this._value = this.tagName === 'TEXTAREA' ? String(next).replace(/\r\n?/g, '\n') : String(next);
        this.selectionStart = this._value.length;
        this.selectionEnd = this._value.length;
        this.selectionDirection = 'forward';
    }

    get id() { return this._attrs.get('id') ?? ''; }
    set id(next) { this._attrs.set('id', String(next)); }
    get attributes() { return [...this._attrs].map(([name, value]) => ({ name, value })); }
    setAttribute(name, value) { this._attrs.set(name, String(value)); }
    removeAttribute(name) {
        this._attrs.delete(name);
        if (name === 'href') delete this.href;
        if (name === 'target') delete this.target;
        if (name === 'rel') delete this.rel;
    }
    getAttribute(name) { return this._attrs.get(name) ?? null; }
    hasAttribute(name) { return this._attrs.has(name); }

    get firstElementChild() { return this.children[0] ?? null; }
    replaceChild(newChild, oldChild) {
        const i = this.children.indexOf(oldChild);
        if (i < 0) throw new Error('The node to be replaced is not a child of this node.');
        if (newChild === oldChild) return oldChild;
        if (newChild.parentElement) newChild.remove();
        const idx = this.children.indexOf(oldChild);
        this.children[idx] = newChild;
        newChild.parentElement = this;
        oldChild.parentElement = null;
        if (globalThis.document?.activeElement && oldChild.contains(globalThis.document.activeElement)) {
            globalThis.document.activeElement = globalThis.document.body;
        }
        return oldChild;
    }
    get previousElementSibling() {
        if (!this.parentElement) return null;
        const i = this.parentElement.children.indexOf(this);
        return i > 0 ? this.parentElement.children[i - 1] : null;
    }
    get nextElementSibling() {
        if (!this.parentElement) return null;
        const i = this.parentElement.children.indexOf(this);
        return i >= 0 ? (this.parentElement.children[i + 1] ?? null) : null;
    }

    insertBefore(node, ref) {
        if (node.parentElement) node.remove();
        node.parentElement = this;
        const i = ref ? this.children.indexOf(ref) : -1;
        if (i >= 0) this.children.splice(i, 0, node);
        else this.children.push(node);
        return node;
    }

    replaceChildren(...nodes) {
        for (const child of this.children) child.parentElement = null;
        this.children = [];
        this.append(...nodes);
    }

    addEventListener(name, handler, options) {
        const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
        let list = this.listeners.get(name);
        if (!list) { list = []; this.listeners.set(name, list); }
        list.push(handler);
        if (capture) {
            let set = this._captureListeners.get(name);
            if (!set) { set = new Set(); this._captureListeners.set(name, set); }
            set.add(handler);
        }
    }

    removeEventListener(name, handler, options) {
        const capture = typeof options === 'boolean' ? options : Boolean(options?.capture);
        const list = this.listeners.get(name);
        if (!list) return;
        const i = list.indexOf(handler);
        if (i >= 0) list.splice(i, 1);
        if (capture) this._captureListeners.get(name)?.delete(handler);
    }

    dispatchEvent(event) {
        event.target ??= this;
        let immediateStopped = false;
        const origStop = event.stopImmediatePropagation;
        event.stopImmediatePropagation = () => {
            immediateStopped = true;
            origStop?.call(event);
        };
        const all = [...(this.listeners.get(event.type) ?? [])];
        const caps = this._captureListeners.get(event.type);
        if (caps && caps.size > 0) {
            for (const handler of all) {
                if (caps.has(handler)) {
                    handler(event);
                    if (immediateStopped) return;
                }
            }
            for (const handler of all) {
                if (!caps.has(handler)) {
                    handler(event);
                    if (immediateStopped) return;
                }
            }
        } else {
            for (const handler of all) {
                handler(event);
                if (immediateStopped) return;
            }
        }
    }

    append(...nodes) {
        for (const node of nodes) {
            node.parentElement = this;
            this.children.push(node);
        }
    }

    after(node) {
        if (this.parentElement) this.parentElement.append(node);
    }

    replaceWith(node) {
        if (this.parentElement) this.parentElement.append(node);
    }

    remove() {
        if (!this.parentElement) return;
        if (globalThis.document?.activeElement && this.contains(globalThis.document.activeElement)) {
            globalThis.document.activeElement = globalThis.document.body;
        }
        const i = this.parentElement.children.indexOf(this);
        if (i >= 0) this.parentElement.children.splice(i, 1);
        this.parentElement = null;
    }

    querySelectorAll(selector) {
        const parts = selector.split(',').map(s => s.trim());
        const out = [];
        const unescapeCssId = raw => {
            if (/^[0-9]|^-[0-9]|^-$/.test(raw)) throw new SyntaxError(`Invalid CSS id selector: #${raw}`);
            return raw.replace(/\\([0-9a-fA-F]{1,6}) ?|\\(.)/g, (_, hex, ch) => hex ? String.fromCodePoint(parseInt(hex, 16)) : ch);
        };
        const walk = node => {
            for (const child of node.children) {
                if (parts.some(sel => {
                    if (sel === 'a[target="_blank"]') return child.tagName === 'A' && child.target === '_blank';
                    if (sel === 'a[href]') return child.tagName === 'A' && typeof child.href === 'string' && child.href.length > 0;
                    if (sel === '[data-rune-static]') return child.hasAttribute('data-rune-static');
                    if (sel === '[id]') return child.hasAttribute('id');
                    if (sel.startsWith('#')) return child.id === unescapeCssId(sel.slice(1));
                    return child.tagName === sel.toUpperCase();
                })) out.push(child);
                walk(child);
            }
        };
        walk(this);
        return out;
    }

    querySelector(selector) {
        return this.querySelectorAll(selector)[0] ?? null;
    }

    getBoundingClientRect() {
        return { left: 0, top: 0, right: 160, bottom: 80, width: 160, height: 80 };
    }

    getClientRects() {
        return [];
    }

    contains(node) {
        let cur = node;
        while (cur) {
            if (cur === this) return true;
            cur = cur.parentElement;
        }
        return false;
    }

    setSelectionRange(start, end, direction = 'forward') {
        const len = this._value.length;
        this.selectionStart = Math.max(0, Math.min(start, len));
        this.selectionEnd = Math.max(this.selectionStart, Math.min(end, len));
        this.selectionDirection = direction;
        if (this.selectionStart !== this.selectionEnd) {
            this.dispatchEvent({ type: 'select' });
        }
    }

    focus() {
        if (this._inert) return;
        const prev = globalThis.document.activeElement;
        if (prev === this) return;
        globalThis.document.activeElement = this;
        if (prev) prev.dispatchEvent({ type: 'blur' });
        if (this.onFocus) this.onFocus();
    }

    blur() {
        if (globalThis.document?.activeElement !== this) return;
        globalThis.document.activeElement = globalThis.document.body;
        this.dispatchEvent({ type: 'blur' });
    }
}

let coarsePointer = false;

function installDom({ platform = 'Linux x86_64' } = {}) {
    const body = new FakeNode('body');
    const head = new FakeNode('head');
    const doc = new FakeNode('#document');
    doc.body = body;
    doc.head = head;
    doc.documentElement = new FakeNode('html');
    doc.activeElement = body;
    doc.hidden = false;
    doc.title = '';
    doc.createElement = tag => new FakeNode(tag);
    doc.createTextNode = text => Object.assign(new FakeNode('#text'), { textContent: String(text) });

    const win = new FakeNode('window');
    Object.defineProperty(globalThis, 'Node', { value: FakeNode, configurable: true });
    Object.defineProperty(globalThis, 'document', { value: doc, configurable: true });
    Object.defineProperty(globalThis, 'window', { value: win, configurable: true });
    Object.defineProperty(globalThis, 'navigator', {
        value: { platform, standalone: false },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'matchMedia', {
        value: query => ({ matches: query === '(pointer: coarse)' ? coarsePointer : false }),
        configurable: true,
    });
    Object.defineProperty(globalThis, 'getComputedStyle', {
        value: () => ({ position: 'relative', direction: 'ltr' }),
        configurable: true,
    });
    Object.defineProperty(globalThis, 'innerWidth', { value: 800, writable: true, configurable: true });
    Object.defineProperty(globalThis, 'innerHeight', { value: 844, writable: true, configurable: true });
    return { doc, win, body };
}

installDom();
const bridge = await import('./bridge.js');

function setup({ embedded = false, fitHeight = false, page = false, coarse = false, platform = 'Linux x86_64' } = {}) {
    coarsePointer = coarse;
    const { doc, win, body } = installDom({ platform });
    globalThis.innerWidth = 800;
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), embedded, fitHeight, page);
    return { doc, win, body, canvas, events, h };
}

function insertAtCaret(textarea, text) {
    const before = textarea.value.slice(0, textarea.selectionStart);
    const after = textarea.value.slice(textarea.selectionEnd);
    const nextCaret = before.length + text.length;
    textarea.value = before + text + after;
    textarea.setSelectionRange(nextCaret, nextCaret, 'forward');
    textarea.dispatchEvent({ type: 'input', isComposing: false });
}

test('sync reclaims DOM focus and selection from canvas after a one-frame blur', async () => {
    const { doc, canvas, events, h } = setup();
    await Promise.resolve();
    assert.equal(doc.activeElement, canvas);

    // Focus field at end of "hello" via click.
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);

    // Frame blurs all fields (e.g. pressing an El::window_drag() element).
    bridge.sync(h, '', '', 0, 0, 0, false);
    assert.equal(doc.activeElement, canvas);
    assert.equal(h.textarea.value, '');

    // Next frame restores Rune focus to the field without activate() (sync_input(false)).
    // Simulate a browser collapsing the textarea selection when it takes focus.
    h.textarea.onFocus = () => {
        h.textarea.selectionStart = 0;
        h.textarea.selectionEnd = 0;
        h.textarea.selectionDirection = 'none';
    };
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    h.textarea.onFocus = null;

    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'forward');

    // Text inserted via IME / browser text services lands at the end, not index 0.
    insertAtCaret(h.textarea, '!');
    assert.equal(events.length, 1);
    assert.deepEqual(events[0], {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: 'hello',
        start: 5,
        end: 5,
        text: '!',
        anchor: 6,
        focus: 6,
    });
    bridge.destroy(h);
});

test('activate restores saved selection when sync is skipped after Chrome collapsed it to 0', () => {
    const { doc, canvas, events, h } = setup();
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);

    // DOM focus moved back to canvas and Chrome collapsed the unfocused textarea's selection to 0.
    canvas.focus();
    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    h.textarea.selectionDirection = 'none';

    // User clicks back at the exact same caret: mirror did not change, so sync() is skipped
    // and only activate() runs.
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'forward');

    insertAtCaret(h.textarea, ' world');
    assert.equal(events.length, 1);
    assert.equal(events[0].start, 5);
    assert.equal(events[0].end, 5);
    assert.equal(events[0].text, ' world');
    bridge.destroy(h);
});

test('activate restores backward non-collapsed selection without echoing a selection event', () => {
    const { doc, canvas, events, h } = setup();
    bridge.sync(h, 'field', 'hello', 0, 5, 1, false);
    bridge.activate(h);
    assert.equal(events.length, 0);

    canvas.focus();
    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    h.textarea.selectionDirection = 'forward';

    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 1);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'backward');
    assert.equal(events.length, 0, 'reselect must not echo a spurious selection event');
    bridge.destroy(h);
});

test('sync sets inputMode text before reclaiming focus from canvas on coarse pointers', async () => {
    const { doc, canvas, h } = setup({ coarse: true });
    await Promise.resolve();
    assert.equal(doc.activeElement, canvas);
    assert.equal(h.textarea.inputMode, 'none');

    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inputMode, 'text');
    assert.equal(h.textarea.selectionStart, 5);

    bridge.activate(h);
    assert.equal(h.textarea.inputMode, 'text');
    bridge.destroy(h);
});

test('sync does not steal focus from outside elements, and activate still restores selection', () => {
    const { doc, body, h } = setup({ embedded: true });
    const outside = doc.createElement('button');
    body.append(outside);
    outside.focus();

    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(doc.activeElement, outside);

    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);
    bridge.destroy(h);
});

test('activate leaves selection alone during IME composition', () => {
    const { doc, canvas, h } = setup();
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);

    h.textarea.dispatchEvent({ type: 'compositionstart' });
    h.textarea.value = 'helloni';
    h.textarea.setSelectionRange(5, 7, 'forward');

    canvas.focus();
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 7);
    bridge.destroy(h);
});

test('sync reclaims focus from canvas for secure fields without touching textarea selection', async () => {
    const { doc, canvas, h } = setup();
    await Promise.resolve();
    assert.equal(doc.activeElement, canvas);

    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    assert.equal(doc.activeElement, h.password);
    assert.equal(h.textarea.value, '');
    bridge.destroy(h);
});

test('standalone launch focuses the synced field whether sync runs before or after mount microtask', async () => {
    const first = setup();
    bridge.sync(first.h, 'field', 'hello', 0, 5, 5, false);
    await Promise.resolve();
    assert.equal(first.doc.activeElement, first.h.textarea);
    assert.equal(first.h.textarea.selectionStart, 5);
    assert.equal(first.h.textarea.selectionEnd, 5);
    bridge.destroy(first.h);

    const second = setup();
    await Promise.resolve();
    assert.equal(second.doc.activeElement, second.canvas);
    bridge.sync(second.h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(second.doc.activeElement, second.h.textarea);
    assert.equal(second.h.textarea.selectionStart, 5);
    assert.equal(second.h.textarea.selectionEnd, 5);
    bridge.destroy(second.h);
});

test('mount keeps both hidden editing proxies inert until a field is focused', async () => {
    for (const opts of [{}, { embedded: true }, { page: true }]) {
        const { h } = setup(opts);
        assert.equal(h.textarea.inert, true);
        assert.equal(h.password.inert, true);
        await Promise.resolve();
        assert.equal(h.textarea.inert, true);
        assert.equal(h.password.inert, true);
        bridge.destroy(h);
    }
});

test('sync exposes only the active editing proxy and returns both to inert on blur', async () => {
    const { doc, canvas, h } = setup();
    await Promise.resolve();
    assert.equal(doc.activeElement, canvas);
    assert.equal(h.textarea.inert, true);
    assert.equal(h.password.inert, true);

    // Focusing a plain text field clears inert on textarea only before focusing it.
    bridge.sync(h, 'plain', 'hello', 0, 5, 5, false);
    assert.equal(h.textarea.inert, false);
    assert.equal(h.password.inert, true);
    assert.equal(doc.activeElement, h.textarea);

    // Switching directly from plain text to password focuses password before making textarea inert.
    const textareaBlurTargets = [];
    h.textarea.addEventListener('blur', () => textareaBlurTargets.push(doc.activeElement));
    const passwordBlurTargets = [];
    h.password.addEventListener('blur', () => passwordBlurTargets.push(doc.activeElement));

    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    assert.deepEqual(textareaBlurTargets, [h.password], 'focus must move to password before textarea becomes inert');
    assert.equal(doc.activeElement, h.password);
    assert.equal(h.textarea.inert, true);
    assert.equal(h.password.inert, false);

    // Switching directly from password back to plain text focuses textarea before making password inert.
    bridge.sync(h, 'plain', 'hello', 0, 5, 5, false);
    assert.deepEqual(passwordBlurTargets, [h.textarea], 'focus must move to textarea before password becomes inert');
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inert, false);
    assert.equal(h.password.inert, true);

    // Blurring returns focus to the canvas before making both proxies inert.
    bridge.sync(h, '', '', 0, 0, 0, false);
    assert.deepEqual(textareaBlurTargets, [h.password, canvas], 'focus must return to canvas before textarea becomes inert');
    assert.equal(doc.activeElement, canvas);
    assert.equal(h.textarea.inert, true);
    assert.equal(h.password.inert, true);

    // Blurring from a password field also returns focus to the canvas before making both inert.
    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    assert.equal(doc.activeElement, h.password);
    assert.equal(h.textarea.inert, true);
    assert.equal(h.password.inert, false);
    bridge.sync(h, '', '', 0, 0, 0, false);
    assert.deepEqual(passwordBlurTargets, [h.textarea, canvas], 'focus must return to canvas before password becomes inert');
    assert.equal(doc.activeElement, canvas);
    assert.equal(h.textarea.inert, true);
    assert.equal(h.password.inert, true);

    bridge.destroy(h);
});

function dispatchKeydown(target, props) {
    let prevented = false;
    target.dispatchEvent({
        type: 'keydown',
        code: '',
        shiftKey: false,
        ctrlKey: false,
        altKey: false,
        metaKey: false,
        repeat: false,
        isComposing: false,
        keyCode: 0,
        preventDefault() { prevented = true; },
        ...props,
    });
    return prevented;
}

function dispatchBeforeInput(target, props) {
    let prevented = false;
    target.dispatchEvent({
        type: 'beforeinput',
        isComposing: false,
        preventDefault() { prevented = true; },
        ...props,
    });
    return prevented;
}

test('keydown forwards Backspace at offset 0 with empty selection on textarea', () => {
    const { events, h } = setup();

    // Empty field: caret at 0..0.
    bridge.sync(h, 'field', '', 0, 0, 0, false);
    bridge.activate(h);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 8 }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'Backspace',
        code: 'Backspace',
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
        repeat: false,
    }]);

    // Non-empty field with caret at offset 0: modifiers and repeat pass through.
    events.length = 0;
    bridge.sync(h, 'field', 'hello', 0, 0, 0, false);
    assert.equal(dispatchKeydown(h.textarea, {
        key: 'Backspace',
        code: 'Backspace',
        altKey: true,
        repeat: true,
        keyCode: 8,
    }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'Backspace',
        code: 'Backspace',
        shift: false,
        ctrl: false,
        alt: true,
        meta: false,
        repeat: true,
    }]);

    bridge.destroy(h);
});

test('keydown leaves Backspace to browser editing past offset 0, with a selection, or while composing', () => {
    const { events, h } = setup();

    // Caret after text: browser deletes via input event.
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 8 }), false);
    assert.equal(events.length, 0);

    // Non-empty forward selection starting at 0.
    bridge.sync(h, 'field', 'hello', 0, 0, 3, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 8 }), false);
    assert.equal(events.length, 0);

    // Non-empty backward selection ending at 0.
    bridge.sync(h, 'field', 'hello', 0, 3, 0, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 8 }), false);
    assert.equal(events.length, 0);

    // IME composition at offset 0 must not be intercepted.
    bridge.sync(h, 'field', '', 0, 0, 0, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', isComposing: true, keyCode: 8 }), false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 229 }), false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    assert.equal(dispatchKeydown(h.textarea, { key: 'Backspace', code: 'Backspace', keyCode: 8 }), false);
    assert.equal(events.length, 0);

    bridge.destroy(h);
});

test('beforeinput forwards backward delete at offset 0 when soft keyboard bypasses keydown', () => {
    const { events, h } = setup();

    bridge.sync(h, 'field', 'hello', 0, 0, 0, false);
    bridge.activate(h);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), true);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteWordBackward' }), true);
    assert.deepEqual(events, [
        { kind: 'key', key: 'Backspace', code: 'Backspace', shift: false, ctrl: false, alt: false, meta: false, repeat: false },
        { kind: 'key', key: 'Backspace', code: 'Backspace', shift: false, ctrl: false, alt: true, meta: false, repeat: false },
    ]);

    // Must not intercept forward delete, non-zero caret, selection, or composition.
    events.length = 0;
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward', isComposing: true }), false);
    bridge.sync(h, 'field', 'hello', 0, 1, 1, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), false);
    bridge.sync(h, 'field', 'hello', 0, 0, 2, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), false);
    bridge.sync(h, 'field', '', 0, 0, 0, false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), false);
    assert.equal(events.length, 0);

    bridge.destroy(h);
});

test('keydown forwards Delete at end of value with empty selection on textarea', () => {
    const { events, h } = setup();

    // Empty field: caret is at both start (0) and end (0).
    bridge.sync(h, 'field', '', 0, 0, 0, false);
    bridge.activate(h);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'Delete',
        code: 'Delete',
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
        repeat: false,
    }]);

    // Non-empty field with caret at the end: modifiers and repeat pass through.
    events.length = 0;
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(dispatchKeydown(h.textarea, {
        key: 'Delete',
        code: 'Delete',
        altKey: true,
        repeat: true,
        keyCode: 46,
    }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'Delete',
        code: 'Delete',
        shift: false,
        ctrl: false,
        alt: true,
        meta: false,
        repeat: true,
    }]);

    // CRLF text: raw length is 7 while the LF-normalized textarea mirror has length 5.
    events.length = 0;
    const crlf = 'a\r\nb\r\nc';
    bridge.sync(h, 'field', crlf, 0, crlf.length, crlf.length, false);
    assert.equal(h.textarea.value.length, 5);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'Delete',
        code: 'Delete',
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
        repeat: false,
    }]);

    bridge.destroy(h);
});

test('keydown leaves Delete to browser editing before end, with a selection, or while composing', () => {
    const { events, h } = setup();

    // Caret at start or middle: browser deletes via input event.
    bridge.sync(h, 'field', 'hello', 0, 0, 0, false);
    bridge.activate(h);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    bridge.sync(h, 'field', 'hello', 0, 2, 2, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    assert.equal(events.length, 0);

    // Caret before last character in CRLF text (raw 6 -> DOM 4 < 5).
    const crlf = 'a\r\nb\r\nc';
    bridge.sync(h, 'field', crlf, 0, 6, 6, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    assert.equal(events.length, 0);

    // Non-empty forward selection ending at the end.
    bridge.sync(h, 'field', 'hello', 0, 2, 5, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    assert.equal(events.length, 0);

    // Non-empty backward selection starting at the end.
    bridge.sync(h, 'field', 'hello', 0, 5, 2, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    assert.equal(events.length, 0);

    // IME composition at the end must not be intercepted.
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', isComposing: true, keyCode: 46 }), false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 229 }), false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    assert.equal(dispatchKeydown(h.textarea, { key: 'Delete', code: 'Delete', keyCode: 46 }), false);
    assert.equal(events.length, 0);

    bridge.destroy(h);
});

test('beforeinput forwards forward delete at end of value when soft keyboard bypasses keydown', () => {
    const { events, h } = setup();

    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), true);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteWordForward' }), true);
    assert.deepEqual(events, [
        { kind: 'key', key: 'Delete', code: 'Delete', shift: false, ctrl: false, alt: false, meta: false, repeat: false },
        { kind: 'key', key: 'Delete', code: 'Delete', shift: false, ctrl: false, alt: true, meta: false, repeat: false },
    ]);

    // Empty field and CRLF field at end also forward deleteContentForward.
    events.length = 0;
    bridge.sync(h, 'field', '', 0, 0, 0, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), true);
    const crlf = 'a\r\nb';
    bridge.sync(h, 'field', crlf, 0, crlf.length, crlf.length, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), true);
    assert.deepEqual(events, [
        { kind: 'key', key: 'Delete', code: 'Delete', shift: false, ctrl: false, alt: false, meta: false, repeat: false },
        { kind: 'key', key: 'Delete', code: 'Delete', shift: false, ctrl: false, alt: false, meta: false, repeat: false },
    ]);

    // Must not intercept backward delete at end, non-end caret, selection, or composition.
    events.length = 0;
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward', isComposing: true }), false);
    bridge.sync(h, 'field', 'hello', 0, 4, 4, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), false);
    bridge.sync(h, 'field', 'hello', 0, 3, 5, false);
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), false);
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentForward' }), false);
    assert.equal(events.length, 0);

    bridge.destroy(h);
});

test('password input uses current-password autocomplete and classifies keystrokes vs autofill', () => {
    const { events, h } = setup();
    assert.equal(h.password.autocomplete, 'current-password');

    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    bridge.activate(h);

    // Single-grapheme keystrokes (ASCII, accented, combining mark, ZWJ emoji) go as 'secure'.
    for (const ch of ['a', 'é', 'e\u0301', '👨‍👩‍👧‍👦']) {
        events.length = 0;
        h.password.value = ch;
        h.password.dispatchEvent({ type: 'input', inputType: 'insertText', data: ch });
        assert.equal(h.password.value, '', 'password input must be emptied after every event');
        assert.deepEqual(events, [{ kind: 'secure', key: 'secret', text: ch }]);
    }

    // Empty typing sends nothing.
    events.length = 0;
    h.password.value = '';
    h.password.dispatchEvent({ type: 'input', inputType: 'insertText', data: '' });
    assert.equal(events.length, 0);

    // Missing inputType (plain Event) is a fill, including an empty clear.
    events.length = 0;
    h.password.value = 'filled-pw-123';
    h.password.dispatchEvent({ type: 'input' });
    assert.equal(h.password.value, '');
    assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: 'filled-pw-123' }]);

    events.length = 0;
    h.password.value = '';
    h.password.dispatchEvent({ type: 'input' });
    assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: '' }]);

    // insertReplacementText is always a fill.
    events.length = 0;
    h.password.value = 'replacement-pw';
    h.password.dispatchEvent({ type: 'input', inputType: 'insertReplacementText', data: 'replacement-pw' });
    assert.equal(h.password.value, '');
    assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: 'replacement-pw' }]);

    // Multi-grapheme insertText (via data or via value when data is null) is a fill.
    events.length = 0;
    h.password.value = 'multi-char';
    h.password.dispatchEvent({ type: 'input', inputType: 'insertText', data: 'multi-char' });
    assert.equal(h.password.value, '');
    assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: 'multi-char' }]);

    events.length = 0;
    h.password.value = 'from-value';
    h.password.dispatchEvent({ type: 'input', inputType: 'insertText', data: null });
    assert.equal(h.password.value, '');
    assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: 'from-value' }]);

    // An element matching :autofill or :-webkit-autofill is a fill even for 1 char.
    for (const sel of [':autofill', ':-webkit-autofill']) {
        events.length = 0;
        h.password.matches = s => s === sel;
        h.password.value = 'x';
        h.password.dispatchEvent({ type: 'input', inputType: 'insertText', data: 'x' });
        assert.equal(h.password.value, '');
        assert.deepEqual(events, [{ kind: 'secure_replace', key: 'secret', text: 'x' }]);
    }
    delete h.password.matches;

    // Nothing is sent while no Rune field has focus, and the DOM input is still emptied.
    events.length = 0;
    bridge.sync(h, '', '', 0, 0, 0, false);
    h.password.value = 'leaked';
    h.password.dispatchEvent({ type: 'input' });
    assert.equal(h.password.value, '');
    assert.equal(events.length, 0);

    bridge.destroy(h);
});

test('typing at the end of CRLF text emits a pure insertion without rewriting existing CRLFs', () => {
    const { events, h } = setup();
    const before = 'a\r\nb\r\nc';
    bridge.sync(h, 'field', before, 0, before.length, before.length, false);
    bridge.activate(h);
    assert.equal(h.textarea.value, 'a\nb\nc');
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);

    insertAtCaret(h.textarea, 'x');
    assert.equal(events.length, 1);
    assert.deepEqual(events[0], {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: before,
        start: 7,
        end: 7,
        text: 'x',
        anchor: 8,
        focus: 8,
    });
    const after = before.slice(0, events[0].start) + events[0].text + before.slice(events[0].end);
    assert.equal(after, 'a\r\nb\r\ncx');
    bridge.destroy(h);
});

test('CRLF edits translate middle insertions, CRLF deletions, replacements, and trailing selections', () => {
    const { events, h } = setup();
    const before = 'a\r\nb\r\nc';

    // Insert after 'b' (raw offset 4 -> DOM offset 3).
    bridge.sync(h, 'field', before, 0, 4, 4, false);
    bridge.activate(h);
    assert.equal(h.textarea.selectionStart, 3);
    assert.equal(h.textarea.selectionEnd, 3);
    insertAtCaret(h.textarea, 'x');
    assert.deepEqual(events.pop(), {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: before,
        start: 4,
        end: 4,
        text: 'x',
        anchor: 5,
        focus: 5,
    });

    // Delete the first CRLF via Backspace after it (raw offset 3 -> DOM offset 2).
    bridge.sync(h, 'field', before, 0, 3, 3, false);
    h.textarea.value = 'ab\nc';
    h.textarea.setSelectionRange(1, 1, 'forward');
    h.textarea.dispatchEvent({ type: 'input', isComposing: false });
    const del = events.pop();
    assert.deepEqual(del, {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: before,
        start: 1,
        end: 3,
        text: '',
        anchor: 1,
        focus: 1,
    });
    assert.equal(before.slice(0, del.start) + del.text + before.slice(del.end), 'ab\r\nc');

    // Replace across the first CRLF ('a\r\nb', raw 0..4 -> DOM 0..3) while leaving the second intact.
    bridge.sync(h, 'field', before, 0, 0, 4, false);
    assert.equal(h.textarea.selectionStart, 0);
    assert.equal(h.textarea.selectionEnd, 3);
    insertAtCaret(h.textarea, 'Z');
    const rep = events.pop();
    assert.deepEqual(rep, {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: before,
        start: 0,
        end: 4,
        text: 'Z',
        anchor: 1,
        focus: 1,
    });
    assert.equal(before.slice(0, rep.start) + rep.text + before.slice(rep.end), 'Z\r\nc');

    // Replacement before a trailing selection keeps anchor/focus aligned in post-edit raw coordinates.
    bridge.sync(h, 'field', before, 0, 4, 7, false);
    h.textarea.value = 'AA\nb\nc';
    h.textarea.setSelectionRange(4, 6, 'backward');
    h.textarea.dispatchEvent({ type: 'input', isComposing: false });
    assert.deepEqual(events.pop(), {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: before,
        start: 0,
        end: 1,
        text: 'AA',
        anchor: 8,
        focus: 5,
    });

    bridge.destroy(h);
});

test('CRLF selection sync, reselect, and DOM select events translate offsets cleanly', () => {
    const { canvas, events, h } = setup();
    const before = 'a\r\nb\r\nc';

    bridge.sync(h, 'field', before, 0, 7, 3, false);
    bridge.activate(h);
    assert.equal(h.textarea.selectionStart, 2);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'backward');
    assert.equal(events.length, 0);

    // Chrome blur collapses textarea selection; activate() restores the DOM-translated range.
    canvas.focus();
    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    h.textarea.selectionDirection = 'forward';
    bridge.activate(h);
    assert.equal(h.textarea.selectionStart, 2);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'backward');
    assert.equal(events.length, 0);

    // User selects all in the hidden textarea: selection event maps back to raw UTF-16 offsets.
    h.textarea.setSelectionRange(0, 5, 'forward');
    assert.deepEqual(events.pop(), {
        kind: 'selection',
        key: 'field',
        base: 0,
        expected: before,
        anchor: 0,
        focus: 7,
    });

    h.textarea.setSelectionRange(1, 4, 'backward');
    assert.deepEqual(events.pop(), {
        kind: 'selection',
        key: 'field',
        base: 0,
        expected: before,
        anchor: 6,
        focus: 1,
    });

    bridge.destroy(h);
});

test('lone CR, consecutive CRLFs, surrogate pairs, and IME preedit preserve untouched breaks', async () => {
    const { events, h } = setup();

    // Lone CR normalizes 1-to-1 in <textarea> without rewriting it on edit.
    const loneCr = 'a\rb';
    bridge.sync(h, 'field', loneCr, 0, 3, 3, false);
    bridge.activate(h);
    assert.equal(h.textarea.value, 'a\nb');
    insertAtCaret(h.textarea, 'x');
    assert.deepEqual(events.pop(), {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: loneCr,
        start: 3,
        end: 3,
        text: 'x',
        anchor: 4,
        focus: 4,
    });

    // Consecutive CRLFs and mixed lone CR + CRLF map offsets accurately.
    const mixed = '\r\r\n\r\n';
    bridge.sync(h, 'field', mixed, 0, 3, 5, false);
    assert.equal(h.textarea.value, '\n\n\n');
    assert.equal(h.textarea.selectionStart, 2);
    assert.equal(h.textarea.selectionEnd, 3);
    insertAtCaret(h.textarea, 'k');
    assert.deepEqual(events.pop(), {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: mixed,
        start: 3,
        end: 5,
        text: 'k',
        anchor: 4,
        focus: 4,
    });

    // Mixed lone CR + CRLF and surrogate pairs keep UTF-16 boundaries aligned.
    const emojiCrlf = '🦀\r\n🦀';
    bridge.sync(h, 'field', emojiCrlf, 0, 6, 6, false);
    assert.equal(h.textarea.selectionStart, 5);
    h.textarea.value = '🦀\n🦁';
    h.textarea.setSelectionRange(5, 5, 'forward');
    h.textarea.dispatchEvent({ type: 'input', isComposing: false });
    const emojiEdit = events.pop();
    assert.deepEqual(emojiEdit, {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: emojiCrlf,
        start: 4,
        end: 6,
        text: '🦁',
        anchor: 6,
        focus: 6,
    });
    assert.equal(emojiCrlf.slice(0, emojiEdit.start) + emojiEdit.text + emojiCrlf.slice(emojiEdit.end), '🦀\r\n🦁');

    // IME composition at the end of CRLF text emits translated preedit and commit ranges.
    const crlf = 'a\r\nb\r\nc';
    bridge.sync(h, 'field', crlf, 0, crlf.length, crlf.length, false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    h.textarea.value = 'a\nb\ncに';
    h.textarea.setSelectionRange(6, 6, 'forward');
    h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'に' });
    await Promise.resolve();
    assert.deepEqual(events.pop(), {
        kind: 'preedit',
        key: 'field',
        base: 0,
        expected: crlf,
        start: 7,
        end: 7,
        text: 'に',
        anchor: 8,
        focus: 8,
    });
    h.textarea.dispatchEvent({ type: 'compositionend' });
    assert.deepEqual(events.shift(), {
        kind: 'edit',
        key: 'field',
        base: 0,
        expected: crlf,
        start: 7,
        end: 7,
        text: 'に',
        anchor: 8,
        focus: 8,
    });
    assert.deepEqual(events.shift(), { kind: 'sync' });

    bridge.destroy(h);
});

test('syncA11y writes aria-pressed, aria-checked, and aria-selected cleanly across updates', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'wrap', r: [0, 0, 80, 24], t: 'Wrap', pr: 'false' },
        { k: 'button', p: 'mixed', r: [0, 28, 80, 24], t: 'Bold', pr: 'mixed' },
        { k: 'button', p: 'check', r: [0, 56, 80, 24], t: 'All', o: 'checkbox', c: 'mixed' },
        { k: 'button', p: 'sw', r: [0, 84, 80, 24], t: 'Switch', o: 'switch', c: 'true' },
        { k: 'button', p: 'tab', r: [0, 112, 80, 24], t: 'Files', o: 'tab', se: true },
    ]));

    const wrap = h.a11yNodes.get('button:wrap');
    assert.equal(wrap.getAttribute('role'), null);
    assert.equal(wrap.getAttribute('aria-pressed'), 'false');
    assert.equal(wrap.getAttribute('aria-checked'), null);
    assert.equal(wrap.getAttribute('aria-selected'), null);

    const mixed = h.a11yNodes.get('button:mixed');
    assert.equal(mixed.getAttribute('aria-pressed'), 'mixed');
    assert.equal(mixed.getAttribute('aria-checked'), null);

    const check = h.a11yNodes.get('button:check');
    assert.equal(check.getAttribute('role'), 'checkbox');
    assert.equal(check.getAttribute('aria-checked'), 'mixed');
    assert.equal(check.getAttribute('aria-pressed'), null);

    const sw = h.a11yNodes.get('button:sw');
    assert.equal(sw.getAttribute('role'), 'switch');
    assert.equal(sw.getAttribute('aria-checked'), 'true');
    assert.equal(sw.getAttribute('aria-pressed'), null);

    const tab = h.a11yNodes.get('button:tab');
    assert.equal(tab.getAttribute('role'), 'tab');
    assert.equal(tab.getAttribute('aria-selected'), 'true');
    assert.equal(tab.getAttribute('aria-checked'), null);
    assert.equal(tab.getAttribute('aria-pressed'), null);

    // Flip toggle button to pressed=true, then clear pressed, and switch checkbox to toggle button.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'wrap', r: [0, 0, 80, 24], t: 'Wrap', pr: 'true' },
        { k: 'button', p: 'mixed', r: [0, 28, 80, 24], t: 'Bold' },
        { k: 'button', p: 'check', r: [0, 56, 80, 24], t: 'All', pr: 'false' },
    ]));
    assert.equal(wrap.getAttribute('aria-pressed'), 'true');
    assert.equal(mixed.getAttribute('aria-pressed'), null);
    assert.equal(check.getAttribute('role'), null);
    assert.equal(check.getAttribute('aria-checked'), null);
    assert.equal(check.getAttribute('aria-pressed'), 'false');

    bridge.destroy(h);
});

test('syncA11y sets aria-description on inline link anchors while preserving text and href', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        {
            k: 'text',
            p: 'root/p',
            r: [0, 0, 240, 20],
            u: [
                { t: 'Open ' },
                { t: 'Local app', h: 'http://localhost:8123/', p: 'root/p', i: 0, d: 'This address opens on your device.' },
                { t: ' or ' },
                { t: 'notes', h: '/notes', p: 'root/p', i: 1, d: 'Local notes' },
                { t: ' or ' },
                { t: 'plain', h: 'https://example.com/', p: 'root/p', i: 2 },
            ],
        },
    ]));

    const p = h.a11yNodes.get('p:root/p');
    const anchors = p.children.filter(c => c.tagName === 'A');
    assert.equal(anchors.length, 3);

    assert.equal(anchors[0].textContent, 'Local app');
    assert.equal(anchors[0].href, 'http://localhost:8123/');
    assert.equal(anchors[0].target, '_blank');
    assert.equal(anchors[0].getAttribute('aria-description'), 'This address opens on your device.');
    assert.equal(anchors[0].getAttribute('title'), null);

    assert.equal(anchors[1].textContent, 'notes');
    assert.equal(anchors[1].href, '/notes');
    assert.equal(anchors[1].target, undefined);
    assert.equal(anchors[1].getAttribute('aria-description'), 'Local notes');

    assert.equal(anchors[2].textContent, 'plain');
    assert.equal(anchors[2].href, 'https://example.com/');
    assert.equal(anchors[2].getAttribute('aria-description'), null);

    // Updating or clearing a run description rebuilds the anchor attributes cleanly.
    bridge.syncA11y(h, JSON.stringify([
        {
            k: 'text',
            p: 'root/p',
            r: [0, 0, 240, 20],
            u: [
                { t: 'Local app', h: 'http://localhost:8123/', p: 'root/p', i: 0 },
            ],
        },
    ]));
    const updated = p.children.filter(c => c.tagName === 'A');
    assert.equal(updated.length, 1);
    assert.equal(updated[0].textContent, 'Local app');
    assert.equal(updated[0].href, 'http://localhost:8123/');
    assert.equal(updated[0].getAttribute('aria-description'), null);

    bridge.destroy(h);
});

test('focusA11y writes aria-pressed on focused toggle buttons and keeps aria-checked/aria-selected separate', () => {
    const { h } = setup();

    bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Wrap', pr: 'true' }));
    let proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('role'), 'button');
    assert.equal(proxy.getAttribute('aria-pressed'), 'true');
    assert.equal(proxy.getAttribute('aria-checked'), null);
    assert.equal(proxy.getAttribute('aria-selected'), null);

    bridge.focusA11y(h, JSON.stringify({ o: 'checkbox', t: 'All', c: 'mixed' }));
    proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('role'), 'checkbox');
    assert.equal(proxy.getAttribute('aria-checked'), 'mixed');
    assert.equal(proxy.getAttribute('aria-pressed'), null);

    bridge.focusA11y(h, JSON.stringify({ o: 'tab', t: 'Files', s: true }));
    proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('role'), 'tab');
    assert.equal(proxy.getAttribute('aria-selected'), 'true');
    assert.equal(proxy.getAttribute('aria-checked'), null);
    assert.equal(proxy.getAttribute('aria-pressed'), null);

    bridge.destroy(h);
});

test('focusA11y exposes combobox values via textContent, range values via aria-valuetext, and clears stale values', () => {
    const { h } = setup();

    bridge.focusA11y(h, JSON.stringify({ o: 'combobox', t: 'Message content preset', x: false, v: 'Balanced' }));
    const first = h.focusProxies[h.focusTurn];
    assert.equal(first.getAttribute('role'), 'combobox');
    assert.equal(first.getAttribute('aria-label'), 'Message content preset');
    assert.equal(first.getAttribute('aria-expanded'), 'false');
    assert.equal(first.getAttribute('aria-valuetext'), null);
    assert.equal(first.textContent, 'Balanced');

    bridge.focusA11y(h, JSON.stringify({ o: 'slider', t: 'Volume', v: '50%' }));
    const second = h.focusProxies[h.focusTurn];
    assert.equal(second.getAttribute('role'), 'slider');
    assert.equal(second.getAttribute('aria-label'), 'Volume');
    assert.equal(second.getAttribute('aria-valuetext'), '50%');
    assert.equal(second.textContent, '');

    // Reusing the first proxy slot for a control without a value clears the old textContent.
    bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save' }));
    assert.equal(h.focusProxies[h.focusTurn], first);
    assert.equal(first.getAttribute('role'), 'button');
    assert.equal(first.getAttribute('aria-label'), 'Save');
    assert.equal(first.getAttribute('aria-valuetext'), null);
    assert.equal(first.textContent, '');

    // Reusing the second proxy slot clears aria-valuetext too.
    bridge.focusA11y(h, JSON.stringify({ o: 'combobox', t: 'Message content preset', x: false }));
    assert.equal(h.focusProxies[h.focusTurn], second);
    assert.equal(second.getAttribute('role'), 'combobox');
    assert.equal(second.getAttribute('aria-label'), 'Message content preset');
    assert.equal(second.getAttribute('aria-valuetext'), null);
    assert.equal(second.textContent, '');

    bridge.destroy(h);
});

test('syncA11y mirrors combobox name in aria-label and selected value in textContent across updates', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'preset', r: [0, 0, 140, 28], t: 'Message content preset', o: 'combobox', x: false, v: 'Balanced' },
    ]));
    const el = h.a11yNodes.get('button:preset');
    assert.equal(el.getAttribute('role'), 'combobox');
    assert.equal(el.getAttribute('aria-label'), 'Message content preset');
    assert.equal(el.getAttribute('aria-expanded'), 'false');
    assert.equal(el.textContent, 'Balanced');

    // Updating the selected value updates textContent while preserving the label.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'preset', r: [0, 0, 140, 28], t: 'Message content preset', o: 'combobox', x: false, v: 'Everything' },
    ]));
    assert.equal(el.getAttribute('aria-label'), 'Message content preset');
    assert.equal(el.textContent, 'Everything');

    // Clearing the value empties textContent without turning the label into the value.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'preset', r: [0, 0, 140, 28], t: 'Message content preset', o: 'combobox', x: false },
    ]));
    assert.equal(el.getAttribute('aria-label'), 'Message content preset');
    assert.equal(el.textContent, '');

    // Changing back to a plain button clears aria-label and restores label textContent.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: 'preset', r: [0, 0, 140, 28], t: 'Apply' },
    ]));
    assert.equal(el.getAttribute('role'), null);
    assert.equal(el.getAttribute('aria-label'), null);
    assert.equal(el.textContent, 'Apply');

    bridge.destroy(h);
});

test('secureKind falls back to typing when Intl.Segmenter is unavailable', () => {
    const fakeInput = { value: '👨‍👩‍👧‍👦', matches: () => false };
    assert.equal(bridge.secureKind({ inputType: 'insertText', data: '👨‍👩‍👧‍👦' }, fakeInput, null), 'secure');
    assert.equal(bridge.secureKind({ inputType: 'insertText', data: 'ab' }, fakeInput, null), 'secure');
    assert.equal(bridge.secureKind({ inputType: 'insertReplacementText', data: 'ab' }, fakeInput, null), 'secure_replace');
    assert.equal(bridge.secureKind({}, fakeInput, null), 'secure_replace');
    assert.equal(
        bridge.secureKind({ inputType: 'insertText', data: 'x' }, { value: 'x', matches: s => s === ':autofill' }, null),
        'secure_replace',
    );
});

test('syncA11y preserves status/alert roles and aria-live, keeps node identity, and skips unchanged writes', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        { k: 'text', p: '#0/save-status', r: [0, 0, 120, 20], t: 'Changes saved', o: 'status', lv: 'polite' },
        { k: 'text', p: '#0/err', r: [0, 24, 120, 20], t: 'Failed', o: 'alert', lv: 'assertive' },
        { k: 'text', p: '#0/muted', r: [0, 48, 120, 20], t: 'Muted', o: 'alert', lv: 'off' },
        { k: 'text', p: '#0/live-only', r: [0, 72, 120, 20], t: 'Hint', lv: 'assertive' },
        { k: 'group', g: 'div', p: '#0/toast', r: [0, 96, 200, 40], t: 'Notice', o: 'status', lv: 'polite' },
        { k: 'text', p: '#0/toast/body', r: [0, 100, 180, 20], t: '3 files written', a: 4 },
    ]));

    const statusEl = h.a11yNodes.get('p:#0/save-status');
    assert.equal(statusEl.getAttribute('role'), 'status');
    assert.equal(statusEl.getAttribute('aria-live'), 'polite');
    assert.equal(statusEl.textContent, 'Changes saved');

    const alertEl = h.a11yNodes.get('p:#0/err');
    assert.equal(alertEl.getAttribute('role'), 'alert');
    assert.equal(alertEl.getAttribute('aria-live'), 'assertive');
    assert.equal(alertEl.textContent, 'Failed');

    const mutedEl = h.a11yNodes.get('p:#0/muted');
    assert.equal(mutedEl.getAttribute('role'), 'alert');
    assert.equal(mutedEl.getAttribute('aria-live'), 'off');

    const liveOnlyEl = h.a11yNodes.get('p:#0/live-only');
    assert.equal(liveOnlyEl.getAttribute('role'), null);
    assert.equal(liveOnlyEl.getAttribute('aria-live'), 'assertive');

    const toastEl = h.a11yNodes.get('div:#0/toast');
    assert.equal(toastEl.getAttribute('role'), 'status');
    assert.equal(toastEl.getAttribute('aria-live'), 'polite');
    assert.equal(toastEl.getAttribute('aria-label'), 'Notice');
    assert.equal(toastEl.children.length, 1);
    assert.equal(toastEl.children[0].textContent, '3 files written');

    // Spy on textContent writes and replaceChildren calls to prove unchanged repaints do not rewrite.
    let textWrites = 0;
    let replaceCalls = 0;
    let currentText = statusEl.textContent;
    Object.defineProperty(statusEl, 'textContent', {
        get() { return currentText; },
        set(v) { textWrites += 1; currentText = v; },
        configurable: true,
    });
    const origReplace = statusEl.replaceChildren.bind(statusEl);
    statusEl.replaceChildren = (...args) => { replaceCalls += 1; return origReplace(...args); };

    // Repaint with unchanged status text (only another node changed): no rewrite.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'text', p: '#0/save-status', r: [0, 0, 120, 20], t: 'Changes saved', o: 'status', lv: 'polite' },
        { k: 'text', p: '#0/err', r: [0, 24, 120, 20], t: 'Retry failed', o: 'alert', lv: 'assertive' },
    ]));
    assert.equal(h.a11yNodes.get('p:#0/save-status'), statusEl);
    assert.equal(textWrites, 0, 'unchanged status text must not be rewritten on repaint');
    assert.equal(replaceCalls, 0, 'unchanged status node must not call replaceChildren on repaint');
    assert.equal(h.a11yNodes.get('p:#0/err'), alertEl);
    assert.equal(alertEl.textContent, 'Retry failed');

    // Update status text: same DOM node, single textContent write.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'text', p: '#0/save-status', r: [0, 0, 120, 20], t: 'All changes saved', o: 'status', lv: 'polite' },
    ]));
    assert.equal(h.a11yNodes.get('p:#0/save-status'), statusEl, 'status updates must keep the same DOM node');
    assert.equal(statusEl.textContent, 'All changes saved');
    assert.equal(textWrites, 1);
    assert.equal(replaceCalls, 0, 'plain text status update writes textContent directly without extra replaceChildren');

    // Dropping role and live removes the attributes cleanly.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'text', p: '#0/save-status', r: [0, 0, 120, 20], t: 'All changes saved' },
    ]));
    assert.equal(h.a11yNodes.get('p:#0/save-status'), statusEl);
    assert.equal(statusEl.getAttribute('role'), null);
    assert.equal(statusEl.getAttribute('aria-live'), null);

    bridge.destroy(h);
});

test('syncA11y mirrors radiogroup container with child radios and determinate/indeterminate progressbar', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        { k: 'group', g: 'div', p: '#0/theme', r: [0, 0, 200, 60], o: 'radiogroup', t: 'Theme' },
        { k: 'button', p: '#0/theme/r0', r: [0, 0, 100, 24], o: 'radio', t: 'Light', c: 'true', a: 0 },
        { k: 'button', p: '#0/theme/r1', r: [0, 28, 100, 24], o: 'radio', t: 'Dark', c: 'false', a: 0 },
        { k: 'progressbar', p: '#0/usage', r: [0, 68, 240, 24], o: 'progressbar', t: '5 hours plan usage', rg: [0, 1, 0.42], vt: '42%' },
        { k: 'progressbar', p: '#0/loading', r: [0, 100, 240, 24], o: 'progressbar', t: 'Syncing' },
    ]));

    const group = h.a11yNodes.get('div:#0/theme');
    assert.equal(group.getAttribute('role'), 'radiogroup');
    assert.equal(group.getAttribute('aria-label'), 'Theme');
    assert.equal(group.children.length, 2);
    assert.equal(group.children[0].getAttribute('role'), 'radio');
    assert.equal(group.children[0].getAttribute('aria-checked'), 'true');
    assert.equal(group.children[1].getAttribute('role'), 'radio');
    assert.equal(group.children[1].getAttribute('aria-checked'), 'false');

    const usage = h.a11yNodes.get('div:#0/usage');
    assert.equal(usage.getAttribute('role'), 'progressbar');
    assert.equal(usage.getAttribute('aria-label'), '5 hours plan usage');
    assert.equal(usage.getAttribute('aria-valuemin'), '0');
    assert.equal(usage.getAttribute('aria-valuemax'), '1');
    assert.equal(usage.getAttribute('aria-valuenow'), '0.42');
    assert.equal(usage.getAttribute('aria-valuetext'), '42%');
    assert.equal(usage.textContent, undefined);

    const loading = h.a11yNodes.get('div:#0/loading');
    assert.equal(loading.getAttribute('role'), 'progressbar');
    assert.equal(loading.getAttribute('aria-label'), 'Syncing');
    assert.equal(loading.getAttribute('aria-valuemin'), null);
    assert.equal(loading.getAttribute('aria-valuemax'), null);
    assert.equal(loading.getAttribute('aria-valuenow'), null);
    assert.equal(loading.getAttribute('aria-valuetext'), null);

    // Update progressbar value in-place, then switch it to indeterminate.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'progressbar', p: '#0/usage', r: [0, 68, 240, 24], o: 'progressbar', t: '5 hours plan usage', rg: [0, 1, 0.75], vt: '75%' },
    ]));
    assert.equal(h.a11yNodes.get('div:#0/usage'), usage);
    assert.equal(usage.getAttribute('aria-valuenow'), '0.75');
    assert.equal(usage.getAttribute('aria-valuetext'), '75%');

    bridge.syncA11y(h, JSON.stringify([
        { k: 'progressbar', p: '#0/usage', r: [0, 68, 240, 24], o: 'progressbar', t: '5 hours plan usage' },
    ]));
    assert.equal(h.a11yNodes.get('div:#0/usage'), usage);
    assert.equal(usage.getAttribute('aria-valuemin'), null);
    assert.equal(usage.getAttribute('aria-valuemax'), null);
    assert.equal(usage.getAttribute('aria-valuenow'), null);
    assert.equal(usage.getAttribute('aria-valuetext'), null);

    bridge.destroy(h);
});

test('keydown forwards non-browser function keys on focused textarea and password fields', () => {
    const { events, h } = setup();

    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);

    // Every F1–F24 except browser-reserved F5 and F12 is prevented and forwarded.
    for (let n = 1; n <= 24; n++) {
        if (n === 5 || n === 12) continue;
        const name = `F${n}`;
        events.length = 0;
        assert.equal(dispatchKeydown(h.textarea, { key: name, code: name }), true, `${name} should be prevented`);
        assert.deepEqual(events, [{
            kind: 'key',
            key: name,
            code: name,
            shift: false,
            ctrl: false,
            alt: false,
            meta: false,
            repeat: false,
        }]);
    }

    // Shift/Alt modifiers and repeat pass through for non-chord function keys.
    events.length = 0;
    assert.equal(dispatchKeydown(h.textarea, { key: 'F10', code: 'F10', shiftKey: true }), true);
    assert.equal(dispatchKeydown(h.textarea, { key: 'F8', code: 'F8', altKey: true, repeat: true }), true);
    assert.deepEqual(events, [
        { kind: 'key', key: 'F10', code: 'F10', shift: true, ctrl: false, alt: false, meta: false, repeat: false },
        { kind: 'key', key: 'F8', code: 'F8', shift: false, ctrl: false, alt: true, meta: false, repeat: true },
    ]);

    // Focused password fields forward non-browser function keys too.
    events.length = 0;
    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    bridge.activate(h);
    assert.equal(dispatchKeydown(h.password, { key: 'F8', code: 'F8' }), true);
    assert.deepEqual(events, [{
        kind: 'key',
        key: 'F8',
        code: 'F8',
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
        repeat: false,
    }]);

    bridge.destroy(h);
});

test('keydown leaves browser-reserved function keys, non-function keys, and composing function keys untouched', () => {
    const { events, h } = setup();

    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);

    // Browser-reserved F5 and F12 stay un-prevented and unforwarded on both fields.
    for (const key of ['F5', 'F12']) {
        assert.equal(dispatchKeydown(h.textarea, { key, code: key }), false);
        assert.equal(dispatchKeydown(h.textarea, { key, code: key, shiftKey: true }), false);
    }
    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    bridge.activate(h);
    for (const key of ['F5', 'F12']) {
        assert.equal(dispatchKeydown(h.password, { key, code: key }), false);
    }

    // Out-of-range F-names and regular keys must not be intercepted.
    bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    for (const key of ['F', 'f8', 'F0', 'F01', 'F25', 'Fn', 'a']) {
        assert.equal(dispatchKeydown(h.textarea, { key, code: key }), false);
    }

    // IME composition owns function keys (e.g. Japanese kana conversion F6–F10).
    assert.equal(dispatchKeydown(h.textarea, { key: 'F8', code: 'F8', isComposing: true }), false);
    assert.equal(dispatchKeydown(h.textarea, { key: 'F8', code: 'F8', keyCode: 229 }), false);
    h.textarea.dispatchEvent({ type: 'compositionstart' });
    assert.equal(dispatchKeydown(h.textarea, { key: 'F8', code: 'F8' }), false);

    assert.equal(events.length, 0);
    bridge.destroy(h);
});

test('page mode mouse release focusing a field via sync + activate focuses textarea and restores selection', () => {
    const { doc, body, events, h } = setup({ page: true });
    assert.equal(doc.activeElement, body);

    // PrimaryDown on a button in page mode calls activate() with no focused field; it leaves
    // document.activeElement on the page (not the canvas).
    bridge.activate(h);
    assert.equal(doc.activeElement, body);

    // Without activate() (sync_input(false)), sync() updates value/selection but leaves textarea
    // unfocused because activeElement is not canvas.
    bridge.sync(h, 'editor', 'Recalled text', 0, 13, 13, false);
    assert.equal(doc.activeElement, body);
    assert.equal(h.textarea.inert, false);
    assert.equal(h.textarea.value, 'Recalled text');

    // Simulate Chrome collapsing an unfocused textarea's selection to 0 when focus moves to it.
    h.textarea.onFocus = () => {
        h.textarea.selectionStart = 0;
        h.textarea.selectionEnd = 0;
        h.textarea.selectionDirection = 'none';
    };
    bridge.activate(h);
    h.textarea.onFocus = null;

    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inputMode, 'text');
    assert.equal(h.textarea.selectionStart, 13);
    assert.equal(h.textarea.selectionEnd, 13);
    assert.equal(h.textarea.selectionDirection, 'forward');

    insertAtCaret(h.textarea, '!');
    assert.equal(events.length, 1);
    assert.deepEqual(events[0], {
        kind: 'edit',
        key: 'editor',
        base: 0,
        expected: 'Recalled text',
        start: 13,
        end: 13,
        text: '!',
        anchor: 14,
        focus: 14,
    });

    // Blur back to body and focus a secure field on release.
    bridge.sync(h, '', '', 0, 0, 0, false);
    body.focus();
    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    assert.equal(doc.activeElement, body);
    bridge.activate(h);
    assert.equal(doc.activeElement, h.password);
    assert.equal(h.password.inert, false);
    assert.equal(h.password.inputMode, 'text');
    bridge.destroy(h);
});

test('coarse pointer release focusing a field via sync + activate has inputMode text at focus time', async () => {
    const { doc, canvas, h } = setup({ coarse: true });
    await Promise.resolve();
    assert.equal(doc.activeElement, canvas);

    // Blur resets inputMode to none on coarse pointers.
    bridge.sync(h, '', '', 0, 0, 0, false);
    assert.equal(h.textarea.inputMode, 'none');

    // sync() sets inputMode text before focusing so iOS Safari opens the virtual keyboard at focus time.
    bridge.sync(h, 'editor', 'Recalled text', 0, 13, 13, false);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inputMode, 'text');

    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inputMode, 'text');
    assert.equal(h.textarea.selectionStart, 13);
    assert.equal(h.textarea.selectionEnd, 13);
    bridge.destroy(h);
});

function snapshotDom(node) {
    const attrs = [...node._attrs.entries()].sort((a, b) => a[0].localeCompare(b[0]));
    return {
        tag: node.tagName,
        attrs,
        cssText: node.style.cssText,
        transform: node.style.transform ?? '',
        text: node.children.length === 0 ? (node.textContent ?? '') : '',
        children: node.children.map(snapshotDom),
    };
}

function parseCssPx(css, prop) {
    const m = new RegExp('(?:^|;)' + prop + ':(-?\\d+(?:\\.\\d+)?)px').exec(css);
    return m ? Number(m[1]) : 0;
}

function parseTranslate3d(tr) {
    if (!tr) return [0, 0];
    const m = /translate3d\((-?\d+(?:\.\d+)?)px,\s*(-?\d+(?:\.\d+)?)px/.exec(tr);
    return m ? [Number(m[1]), Number(m[2])] : [0, 0];
}

function collectScreenBounds(node, origin = [0, 0], out = []) {
    const [tx, ty] = parseTranslate3d(node.style.transform);
    const x = Math.round((origin[0] + parseCssPx(node.style.cssText, 'left') + tx) * 10) / 10;
    const y = Math.round((origin[1] + parseCssPx(node.style.cssText, 'top') + ty) * 10) / 10;
    const w = parseCssPx(node.style.cssText, 'width');
    const h = parseCssPx(node.style.cssText, 'height');
    if (node.getAttribute('data-rune-scroll-content') === null) {
        out.push({ tag: node.tagName, text: node.children.length === 0 ? (node.textContent ?? '') : '', rect: [x, y, w, h] });
    }
    for (const child of node.children) {
        if (child.tagName === '#TEXT' || child.tagName === 'STYLE') continue;
        collectScreenBounds(child, [x, y], out);
    }
    return out;
}

function makePatcher() {
    let sent = new Map();
    let orders = new Map();
    const TAGS = { heading: null, button: 'button', link: 'a', image: 'div', progressbar: 'div', text: 'p', scroll_x: 'div' };
    const keyOf = item => {
        const tag = item.k === 'group' ? (item.g || 'div') : item.k === 'heading' ? `h${item.l || 2}` : (TAGS[item.k] ?? 'p');
        return `${tag}:${item.p}`;
    };
    const r1 = v => { const r = Math.round(v * 10) / 10; return r === 0 ? 0 : r; };
    return items => {
        const keys = items.map(keyOf);
        const nextSent = new Map();
        const nextOrders = new Map();
        for (let i = 0; i < items.length; i++) {
            const item = items[i];
            const key = keys[i];
            const parentKey = item.a === undefined ? '' : keys[item.a];
            const origin = item.a === undefined ? [0, 0] : items[item.a].r;
            const rel = { ...item, r: [r1(item.r[0] - origin[0]), r1(item.r[1] - origin[1]), item.r[2], item.r[3]] };
            delete rel.a;
            nextSent.set(key, JSON.stringify(rel));
            if (!nextOrders.has(parentKey)) nextOrders.set(parentKey, []);
            nextOrders.get(parentKey).push(key);
        }
        const d = [...sent.keys()].filter(k => !nextSent.has(k));
        const u = [];
        for (const [k, raw] of nextSent) {
            if (sent.get(k) !== raw) u.push(JSON.parse(raw));
        }
        const o = {};
        for (const [pk, list] of nextOrders) {
            const prev = orders.get(pk);
            if (!prev || prev.length !== list.length || prev.some((v, idx) => v !== list[idx])) o[pk] = list;
        }
        sent = nextSent;
        orders = nextOrders;
        if (!d.length && !u.length && !Object.keys(o).length) return null;
        const patch = { p: 1 };
        if (d.length) patch.d = d;
        if (u.length) patch.u = u;
        if (Object.keys(o).length) patch.o = o;
        return patch;
    };
}

test('syncA11y incremental patches match full rebuild across virtual shifts, reparenting, tag changes, and sticky headers without mutating staying siblings', () => {
    const { h } = setup();
    const diff = makePatcher();

    const compareWithFull = items => {
        const patch = diff(items);
        if (patch) bridge.syncA11y(h, JSON.stringify(patch));
        const fresh = setup();
        bridge.syncA11y(fresh.h, JSON.stringify(items));
        assert.deepEqual(snapshotDom(h.a11y), snapshotDom(fresh.h.a11y));
        assert.deepEqual(collectScreenBounds(h.a11y), collectScreenBounds(fresh.h.a11y));
        bridge.destroy(fresh.h);
        return patch;
    };

    // Step 1: initial virtual scroll pane with sticky header + 4 rows.
    compareWithFull([
        { k: 'group', g: 'div', p: '#0/pane', r: [0, 20, 300, 200], sc: [0, 0] },
        { k: 'heading', l: 2, p: '#0/pane/sticky', r: [0, 20, 300, 28], t: 'Section', a: 0 },
        { k: 'text', p: '#0/pane/r0', r: [0, 48, 300, 32], t: 'Row 0', a: 0 },
        { k: 'text', p: '#0/pane/r1', r: [0, 80, 300, 32], t: 'Row 1', a: 0 },
        { k: 'text', p: '#0/pane/r2', r: [0, 112, 300, 32], t: 'Row 2', a: 0 },
        { k: 'text', p: '#0/pane/r3', r: [0, 144, 300, 32], t: 'Row 3', a: 0 },
    ]);

    // Spy on staying sibling r1 and r2 to prove zero mutations during scroll + virtual window shift.
    const r1 = h.a11yNodes.get('p:#0/pane/r1');
    const r2 = h.a11yNodes.get('p:#0/pane/r2');
    let r1Writes = 0;
    let r2Writes = 0;
    let r1Css = r1.style.cssText;
    let r2Css = r2.style.cssText;
    Object.defineProperty(r1.style, 'cssText', { get() { return r1Css; }, set(v) { r1Writes++; r1Css = v; }, configurable: true });
    Object.defineProperty(r2.style, 'cssText', { get() { return r2Css; }, set(v) { r2Writes++; r2Css = v; }, configurable: true });

    // Step 2: scroll down 64px, cull r0, mount r4, counter-shift sticky header by +64px.
    const scrollPatch = compareWithFull([
        { k: 'group', g: 'div', p: '#0/pane', r: [0, 20, 300, 200], sc: [0, 64] },
        { k: 'heading', l: 2, p: '#0/pane/sticky', r: [0, 84, 300, 28], t: 'Section', a: 0 },
        { k: 'text', p: '#0/pane/r1', r: [0, 80, 300, 32], t: 'Row 1', a: 0 },
        { k: 'text', p: '#0/pane/r2', r: [0, 112, 300, 32], t: 'Row 2', a: 0 },
        { k: 'text', p: '#0/pane/r3', r: [0, 144, 300, 32], t: 'Row 3', a: 0 },
        { k: 'text', p: '#0/pane/r4', r: [0, 176, 300, 32], t: 'Row 4', a: 0 },
    ]);
    assert.deepEqual(scrollPatch.d, ['p:#0/pane/r0']);
    assert.equal(r1Writes, 0, 'staying row r1 must not rewrite cssText on scroll');
    assert.equal(r2Writes, 0, 'staying row r2 must not rewrite cssText on scroll');
    assert.equal(h.a11yNodes.get('div:#0/pane')._scrollContent.style.transform, 'translate3d(0px,-64px,0)');

    // Check transformed screen bounds: sticky stays at y=20, r1 is at 80-64=16.
    const bounds = collectScreenBounds(h.a11y);
    assert.deepEqual(bounds.find(b => b.text === 'Section').rect, [0, 20, 300, 28]);
    assert.deepEqual(bounds.find(b => b.text === 'Row 1').rect, [0, 16, 300, 32]);

    // Step 3: reparent r2 out of pane into a new group, change sticky heading h2 -> h3,
    // and change r3 from text to button at the same path.
    compareWithFull([
        { k: 'group', g: 'section', p: '#0/box', r: [10, 0, 280, 100], t: 'Pinned' },
        { k: 'text', p: '#0/pane/r2', r: [14, 24, 260, 32], t: 'Row 2', a: 0 },
        { k: 'group', g: 'div', p: '#0/pane', r: [0, 20, 300, 200], sc: [0, 64] },
        { k: 'heading', l: 3, p: '#0/pane/sticky', r: [0, 84, 300, 28], t: 'Section', a: 2 },
        { k: 'text', p: '#0/pane/r1', r: [0, 80, 300, 32], t: 'Row 1', a: 2 },
        { k: 'button', p: '#0/pane/r3', r: [0, 144, 300, 32], t: 'Row 3 Action', a: 2 },
        { k: 'text', p: '#0/pane/r4', r: [0, 176, 300, 32], t: 'Row 4', a: 2 },
    ]);
    assert.equal(r1Writes, 0, 'staying row r1 still unmutated when sibling reparents/morphs');

    // Step 4: delete #0/box while reparenting r2 back to root, and toggle pane scroll wrapper off.
    compareWithFull([
        { k: 'text', p: '#0/pane/r2', r: [0, 0, 260, 32], t: 'Row 2' },
        { k: 'group', g: 'div', p: '#0/pane', r: [0, 20, 300, 200] },
        { k: 'text', p: '#0/pane/r1', r: [0, 80, 300, 32], t: 'Row 1', a: 1 },
        { k: 'button', p: '#0/pane/r3', r: [0, 144, 300, 32], t: 'Row 3 Action', a: 1 },
    ]);
    assert.equal(h.a11yNodes.get('div:#0/pane')._scrollContent, null);

    // Step 5: toggle pane scroll wrapper back on and reorder children.
    compareWithFull([
        { k: 'group', g: 'div', p: '#0/pane', r: [0, 20, 300, 200], sc: [12, 30] },
        { k: 'button', p: '#0/pane/r3', r: [0, 144, 300, 32], t: 'Row 3 Action', a: 0 },
        { k: 'text', p: '#0/pane/r1', r: [0, 80, 300, 32], t: 'Row 1', a: 0 },
    ]);

    // Step 6: 60 deterministic randomized transitions exercising virtual shifts, sticky headers,
    // reparenting (including out of deleted parents), tag morphing, and scroll wrapper toggles.
    let rng = 0x12345678;
    const next = () => { rng = (Math.imul(rng, 1664525) + 1013904223) >>> 0; return rng; };
    for (let step = 0; step < 60; step++) {
        const items = [];
        const hasBox = (next() % 2) === 0;
        let boxIdx;
        if (hasBox) {
            boxIdx = items.length;
            items.push({ k: 'group', g: (next() % 2) ? 'section' : 'div', p: '#0/box', r: [10, 10, 280, 60], t: 'Box' });
        }
        const paneIdx = items.length;
        const paneScroll = (next() % 4) !== 0;
        const sy = (next() % 30) * 16;
        const pane = { k: 'group', g: 'div', p: '#0/pane', r: [0, 80, 320, 240] };
        if (paneScroll) pane.sc = [(next() % 3) * 8, sy];
        items.push(pane);
        if ((next() % 3) !== 0) {
            items.push({ k: 'heading', l: 1 + (next() % 3), p: '#0/pane/sticky', r: [0, 80 + (paneScroll ? sy : 0), 300, 24], t: `H${step % 3}`, a: paneIdx });
        }
        const start = next() % 6;
        const len = next() % 6;
        const rows = Array.from({ length: len }, (_, k) => start + k);
        if (rows.length >= 2 && (next() % 2)) {
            const a = next() % rows.length;
            const b = next() % rows.length;
            [rows[a], rows[b]] = [rows[b], rows[a]];
        }
        for (const r of rows) {
            items.push({ k: 'text', p: `#0/pane/r${r}`, r: [8, 120 + r * 32, 300, 28], t: `R${r}-${(next() % 3) === 0 ? step : 0}`, a: paneIdx });
        }
        const morphParent = (next() % 3 === 0 && boxIdx !== undefined) ? boxIdx : (next() % 2 === 0 ? paneIdx : undefined);
        const mode = next() % 4;
        const morph = mode === 0
            ? { k: 'button', p: '#0/morph', r: [12, 90, 100, 24], o: 'combobox', t: 'Preset', x: (next() % 2) === 0, v: `V${next() % 3}` }
            : mode === 1
                ? { k: 'text', p: '#0/morph', r: [12, 90, 100, 24], o: 'status', lv: 'polite', t: `S${step % 2}` }
                : mode === 2
                    ? { k: 'progressbar', p: '#0/morph', r: [12, 90, 100, 24], o: 'progressbar', t: 'Load', rg: [0, 1, 0.5], vt: '50%' }
                    : { k: 'image', p: '#0/morph', r: [12, 90, 100, 24], t: 'Icon' };
        if (morphParent !== undefined) morph.a = morphParent;
        items.push(morph);
        compareWithFull(items);
    }

    bridge.destroy(h);
});

test('consumer demand triggers flush the mirror and timer helpers pass attempt and cancel cleanly', () => {
    const { win, canvas, events, h } = setup();

    // focusin inside h.a11y flushes immediately.
    h.a11y.dispatchEvent({ type: 'focusin' });
    assert.deepEqual(events.pop(), { kind: 'a11y_flush' });

    // beforeprint flushes immediately.
    win.dispatchEvent({ type: 'beforeprint' });
    assert.deepEqual(events.pop(), { kind: 'a11y_flush' });

    // Ctrl+F / Cmd+F flushes immediately.
    win.dispatchEvent({ type: 'keydown', key: 'f', ctrlKey: true, metaKey: false, altKey: false, target: canvas });
    assert.deepEqual(events.pop(), { kind: 'a11y_flush' });
    win.dispatchEvent({ type: 'keydown', key: 'F', ctrlKey: false, metaKey: true, altKey: false, target: canvas });
    assert.deepEqual(events.pop(), { kind: 'a11y_flush' });

    // Right-click armMenu flushes synchronously before secondary_browser.
    events.length = 0;
    win.dispatchEvent({ type: 'pointerup', button: 2, pointerType: 'mouse', target: canvas, clientX: 10, clientY: 10, shiftKey: false });
    assert.deepEqual(events.filter(e => e.kind !== 'mods'), [{ kind: 'a11y_flush' }, { kind: 'secondary_browser' }]);
    win.dispatchEvent({ type: 'pointerdown', button: 0, pointerType: 'mouse', target: canvas });

    // scheduleA11y / scheduleA11yIdle / cancelA11y carry attempt and cancel cleanly.
    const timers = [];
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const origRic = globalThis.requestIdleCallback;
    const origCic = globalThis.cancelIdleCallback;
    let nextId = 1;
    const active = new Map();
    globalThis.setTimeout = (fn, ms) => { const id = nextId++; active.set(id, { fn, ms }); timers.push({ kind: 'timeout', id, ms }); return id; };
    globalThis.clearTimeout = id => { active.delete(id); };
    globalThis.requestIdleCallback = (fn, opts) => { const id = nextId++; active.set(id, { fn, opts }); timers.push({ kind: 'idle', id, opts }); return id; };
    globalThis.cancelIdleCallback = id => { active.delete(id); };
    try {
        events.length = 0;
        bridge.scheduleA11y(h, 4, 150);
        assert.equal(timers.at(-1).kind, 'timeout');
        assert.equal(timers.at(-1).ms, 150);
        const settleId = timers.at(-1).id;
        active.get(settleId).fn();
        assert.deepEqual(events.pop(), { kind: 'a11y_settle', attempt: 4 });

        bridge.scheduleA11yIdle(h, 5, 100);
        assert.equal(timers.at(-1).kind, 'idle');
        assert.deepEqual(timers.at(-1).opts, { timeout: 100 });
        const idleId = timers.at(-1).id;
        bridge.cancelA11y(h);
        assert.equal(active.has(idleId), false, 'cancelA11y cancels pending requestIdleCallback');

        timers.length = 0;
        bridge.scheduleA11yIdle(h, 6, 100);
        const backstop6 = timers.find(t => t.kind === 'timeout');
        const idleId2 = timers.at(-1).id;
        active.get(idleId2).fn();
        assert.deepEqual(events.pop(), { kind: 'a11y_idle', attempt: 6 });
        assert.equal(active.has(backstop6.id), false, 'firing requestIdleCallback clears its setTimeout backstop');

        // Stalled requestIdleCallback (e.g. idle WebGL2 frame with no next rAF): the backstop
        // timer waits >= timeoutMs (250-300 ms) so it never defeats requestIdleCallback at 60 Hz,
        // fires a11y_idle once on stall, and cancels the stalled idle callback.
        timers.length = 0;
        bridge.scheduleA11yIdle(h, 7, 250);
        const backstop = timers.find(t => t.kind === 'timeout');
        const stalledIdle = timers.find(t => t.kind === 'idle');
        assert.ok(backstop && stalledIdle, 'scheduleA11yIdle arms both requestIdleCallback and setTimeout backstop');
        assert.ok(backstop.ms >= 250 && backstop.ms <= 300, `backstop waits 250-300 ms, got ${backstop.ms}ms`);
        active.get(backstop.id).fn();
        assert.deepEqual(events.pop(), { kind: 'a11y_idle', attempt: 7 });
        assert.equal(active.has(stalledIdle.id), false, 'backstop cancels stalled requestIdleCallback');

        // cancelA11y cancels both requestIdleCallback and its setTimeout backstop.
        timers.length = 0;
        bridge.scheduleA11yIdle(h, 8, 100);
        const b8 = timers.find(t => t.kind === 'timeout');
        const i8 = timers.find(t => t.kind === 'idle');
        assert.ok(b8.ms >= 250, `backstop never clamps below 250 ms, got ${b8.ms}ms`);
        bridge.cancelA11y(h);
        assert.equal(active.has(b8.id), false, 'cancelA11y clears backstop timer');
        assert.equal(active.has(i8.id), false, 'cancelA11y clears requestIdleCallback');

        // Without requestIdleCallback, fallback timer waits >= timeoutMs (>= 250 ms) instead of 0 ms.
        globalThis.requestIdleCallback = undefined;
        timers.length = 0;
        bridge.scheduleA11yIdle(h, 9, 250);
        assert.equal(timers.length, 1);
        assert.equal(timers[0].kind, 'timeout');
        assert.ok(timers[0].ms >= 250, `fallback timer waits >= 250 ms, got ${timers[0].ms}ms`);
        active.get(timers[0].id).fn();
        assert.deepEqual(events.pop(), { kind: 'a11y_idle', attempt: 9 });
    } finally {
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        globalThis.requestIdleCallback = origRic;
        globalThis.cancelIdleCallback = origCic;
    }

    bridge.destroy(h);
});

test('showMenu blocks activate while open and restores focus and selection to active field on close', () => {
    const { doc, win, body, events, h } = setup({ coarse: true });
    const spec = JSON.stringify({
        items: [
            { id: 'copy', title: 'Copy' },
            { id: 'paste', title: 'Paste' },
        ],
    });

    bridge.sync(h, 'editor', 'hello', 0, 5, 5, false);
    bridge.activate(h);
    assert.equal(doc.activeElement, h.textarea);

    bridge.showMenu(h, spec, 20, 40, 160, false);
    const menu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.ok(menu, 'popup menu should be mounted');
    assert.equal(doc.activeElement, menu);

    // Chrome collapses an unfocused textarea's selection to 0.
    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    h.textarea.selectionDirection = 'none';

    // A stray activate() while the menu is open (such as lifting a finger after a long press)
    // must keep DOM focus in the menu.
    bridge.activate(h);
    assert.equal(doc.activeElement, menu);

    // Viewport resize dismisses the menu and must return DOM focus + selection to h.textarea.
    win.dispatchEvent({ type: 'resize' });
    assert.equal(body.children.find(el => el.getAttribute('data-rune-menu') !== null), undefined);
    assert.deepEqual(events, [{ kind: 'menu', id: null }]);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.inputMode, 'text');
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);
    assert.equal(h.textarea.selectionDirection, 'forward');

    // Picking a menu item also returns DOM focus + selection to h.textarea.
    events.length = 0;
    bridge.showMenu(h, spec, 20, 40, 160, false);
    const menu2 = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.equal(doc.activeElement, menu2);
    h.textarea.selectionStart = 0;
    h.textarea.selectionEnd = 0;
    menu2.children[0].dispatchEvent({ type: 'click', preventDefault() {} });
    assert.deepEqual(events, [{ kind: 'menu', id: 'copy' }]);
    assert.equal(doc.activeElement, h.textarea);
    assert.equal(h.textarea.selectionStart, 5);
    assert.equal(h.textarea.selectionEnd, 5);

    // Secure field: dismissing the menu returns DOM focus to h.password.
    events.length = 0;
    bridge.sync(h, 'secret', '', 0, 0, 0, true);
    bridge.activate(h);
    assert.equal(doc.activeElement, h.password);
    bridge.showMenu(h, spec, 20, 40, 160, false);
    assert.notEqual(doc.activeElement, h.password);
    doc.dispatchEvent({ type: 'keydown', key: 'Escape', preventDefault() {}, stopPropagation() {} });
    assert.deepEqual(events, [{ kind: 'menu', id: null }]);
    assert.equal(doc.activeElement, h.password);
    assert.equal(h.password.inputMode, 'text');

    bridge.destroy(h);
});

test('showMenu dismissal falls back to canvas only when no field is focused and respects page mode', () => {
    const spec = JSON.stringify({ items: [{ id: 'a', title: 'Action' }] });
    const escape = () => ({ type: 'keydown', key: 'Escape', preventDefault() {}, stopPropagation() {} });

    // Standalone/app mode without a focused field: dismissal focuses the canvas.
    {
        const { doc, canvas, events, h } = setup();
        bridge.showMenu(h, spec, 10, 10, 160, false);
        assert.notEqual(doc.activeElement, canvas);
        doc.dispatchEvent(escape());
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.equal(doc.activeElement, canvas);
        bridge.destroy(h);
    }

    // Page mode without a focused field: dismissal must not focus the canvas.
    {
        const { doc, body, canvas, events, h } = setup({ page: true });
        bridge.showMenu(h, spec, 10, 10, 160, false);
        doc.dispatchEvent(escape());
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.notEqual(doc.activeElement, canvas);
        assert.equal(doc.activeElement, body);
        bridge.destroy(h);
    }

    // Page mode with a focused field: dismissal restores DOM focus and selection to h.textarea.
    {
        const { doc, events, h } = setup({ page: true });
        bridge.sync(h, 'editor', 'hello', 0, 2, 5, false);
        bridge.activate(h);
        bridge.showMenu(h, spec, 10, 10, 160, false);
        h.textarea.selectionStart = 0;
        h.textarea.selectionEnd = 0;
        doc.dispatchEvent(escape());
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 5);
        bridge.destroy(h);
    }
});

test('showMenu keeps its defaults without a style and draws with what a style sets', () => {
    const items = [{ id: 'a', title: 'Action' }, { separator: true }, { id: 'b', title: 'Off', enabled: false }];
    const { body, h } = setup();
    const mounted = () => body.children.find(el => el.getAttribute('data-rune-menu') !== null);

    bridge.showMenu(h, JSON.stringify({ items }), 10, 10, 160, true);
    let menu = mounted();
    assert.match(menu.style.cssText, /padding:4px;/);
    assert.match(menu.style.cssText, /background:#2b2b2b;/);
    assert.match(menu.style.cssText, /border-radius:8px;/);
    assert.match(menu.style.cssText, /font:13px\/18px system-ui,sans-serif;/);
    assert.match(menu.children[0].style.cssText, /border-radius:4px;/);
    bridge.hideMenu(h);

    const style = { bg: '#102030ff', fg: '#fafafaff', muted: '#808080ff', line: '#334455ff', fontFamily: 'Inter, sans-serif',
        fontSize: 15, lineHeight: 22, padding: 6, radius: 0, itemRadius: 2 };
    bridge.showMenu(h, JSON.stringify({ items, style }), 10, 10, 160, false);
    menu = mounted();
    assert.match(menu.style.cssText, /padding:6px;/);
    assert.match(menu.style.cssText, /background:#102030ff;color:#fafafaff;border:1px solid #334455ff;border-radius:0px;/);
    assert.match(menu.style.cssText, /font:13px\/18px system-ui,sans-serif;user-select:none;/);
    assert.equal(menu.style.fontSize, '15px');
    assert.equal(menu.style.lineHeight, '22px');
    assert.equal(menu.style.fontFamily, 'Inter, sans-serif');
    assert.match(menu.children[0].style.cssText, /border-radius:2px;.*color:#fafafaff;/);
    assert.match(menu.children[1].style.cssText, /background:#334455ff/);
    assert.match(menu.children[2].style.cssText, /color:#808080ff;/);
    assert.equal(menu.getAttribute('role'), 'menu');
    // An unset colour keeps the light default.
    menu.children[0].dispatchEvent({ type: 'pointerenter' });
    assert.equal(menu.children[0].style.background, '#ebebeb');
    bridge.hideMenu(h);

    // A family with an unclosed quote or comment stays out of cssText, so it can't swallow the
    // declarations after it; zero font sizes and colours that aren't `#rrggbbaa` keep defaults.
    for (const fontFamily of ['"Inter', "/* Inter"]) {
        bridge.showMenu(h, JSON.stringify({ items, style: { fontFamily, fontSize: 0, lineHeight: 0, bg: 'red;x:y' } }), 10, 10, 160, false);
        menu = mounted();
        assert.ok(!menu.style.cssText.includes(fontFamily));
        assert.match(menu.style.cssText, /background:#ffffff;/);
        assert.match(menu.style.cssText, /font:13px\/18px system-ui,sans-serif;user-select:none;-webkit-user-select:none;outline:none$/);
        assert.equal(menu.style.fontFamily, fontFamily);
        assert.equal(menu.style.fontSize, undefined);
        assert.equal(menu.style.lineHeight, undefined);
        bridge.hideMenu(h);
    }
    bridge.destroy(h);
});

test('showMenu renders non-empty badges via textContent and ignores empty badges', () => {
    const xss = '<img src=x onerror=alert(1)>';
    const items = [
        { id: 'plain', title: 'Plain' },
        { id: 'empty', title: 'Empty', badge: '' },
        { id: 'host', title: 'prod-db', badge: 'offline' },
        { id: 'xss', title: 'Literal', badge: xss },
    ];
    const { body, h } = setup();
    bridge.showMenu(h, JSON.stringify({ items }), 10, 10, 160, false);
    const menu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.ok(menu, 'popup menu should be mounted');
    const findBadge = (row) => row.children.find(el => el.getAttribute('data-rune-menu-badge') !== null);

    assert.equal(findBadge(menu.children[0]), undefined);
    assert.equal(menu.children[0].getAttribute('aria-description'), null);
    assert.equal(findBadge(menu.children[1]), undefined);
    assert.equal(menu.children[1].getAttribute('aria-description'), null);

    const hostBadge = findBadge(menu.children[2]);
    assert.ok(hostBadge, 'non-empty badge mounts a trailing span');
    assert.equal(hostBadge.tagName, 'SPAN');
    assert.equal(hostBadge.textContent, 'offline');
    assert.equal(hostBadge.getAttribute('aria-hidden'), 'true');
    assert.match(hostBadge.style.cssText, /color:#616161;background:#ebebeb;/);
    assert.equal(menu.children[2].getAttribute('aria-description'), 'offline');

    const xssBadge = findBadge(menu.children[3]);
    assert.ok(xssBadge);
    assert.equal(xssBadge.textContent, xss);
    assert.equal(xssBadge.innerHTML, undefined);
    assert.equal(xssBadge.children.length, 0);
    bridge.hideMenu(h);

    // Dark default badge foreground also meets WCAG AA (>= 4.5:1) on chip fill and menu bg.
    bridge.showMenu(h, JSON.stringify({ items: [{ id: 'host', title: 'prod-db', badge: 'offline' }] }), 10, 10, 160, true);
    const darkMenu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.match(findBadge(darkMenu.children[0]).style.cssText, /color:#b3b3b3;background:#3d3d3d;/);
    bridge.hideMenu(h);

    // Explicit validated style.muted is honored; invalid values fall back to the AA default.
    bridge.showMenu(h, JSON.stringify({ items: [{ id: 'host', title: 'prod-db', badge: 'offline' }], style: { muted: '#123456ff' } }), 10, 10, 160, false);
    const styledMenu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.match(findBadge(styledMenu.children[0]).style.cssText, /color:#123456ff;/);
    bridge.hideMenu(h);

    bridge.showMenu(h, JSON.stringify({ items: [{ id: 'host', title: 'prod-db', badge: 'offline' }], style: { muted: 'red;x:y' } }), 10, 10, 160, false);
    const fallbackMenu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
    assert.match(findBadge(fallbackMenu.children[0]).style.cssText, /color:#616161;/);
    bridge.hideMenu(h);
    bridge.destroy(h);
});

test('takeTouchTimestamp captures PointerEvent.timeStamp in FIFO order, expands coalesced moves, clamps and bounds to 256', () => {
    const { win, canvas, h } = setup();
    const origPerf = globalThis.performance;
    let perfNow = 1000;
    Object.defineProperty(globalThis, 'performance', {
        value: { now: () => perfNow },
        configurable: true,
    });
    try {
        // Non-touch and non-canvas events are ignored.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', pointerId: 1, timeStamp: 100 });
        win.dispatchEvent({ type: 'pointerdown', target: {}, pointerType: 'touch', pointerId: 1, timeStamp: 100 });
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, 1)));

        // Coalesced pointermove expands in order; chorded button !== -1 is skipped.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 7, timeStamp: 200 });
        win.dispatchEvent({
            type: 'pointermove',
            target: canvas,
            pointerType: 'touch',
            pointerId: 7,
            button: -1,
            timeStamp: 230,
            getCoalescedEvents: () => [{ timeStamp: 210 }, { timeStamp: 220 }],
        });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 7, button: 0, timeStamp: 225 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 7, timeStamp: 1500 });
        assert.equal(bridge.takeTouchTimestamp(h, 7), 200);
        assert.equal(bridge.takeTouchTimestamp(h, 7), 210);
        assert.equal(bridge.takeTouchTimestamp(h, 7), 220);
        // Future timestamp (1500 > perfNow 1000) is clamped to performance.now().
        assert.equal(bridge.takeTouchTimestamp(h, 7), 1000);
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, 7)));

        // Malformed / non-positive timestamps return NaN.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 9, timeStamp: 0 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 9, timeStamp: -5 });
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, 9)));
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, 9)));

        // Bounded FIFO (max 256): pushing 262 drops the oldest 6.
        perfNow = 5000;
        for (let i = 1; i <= 262; i++) {
            win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 3, button: -1, timeStamp: i * 10 });
        }
        assert.equal(bridge.takeTouchTimestamp(h, 3), 70);
    } finally {
        Object.defineProperty(globalThis, 'performance', { value: origPerf, configurable: true });
        bridge.destroy(h);
    }
});

test('scheduleTouchHoldConfirm uses user-visible postTask, re-yields up to 2 turns on isInputPending, and cancels cleanly', async () => {
    const { events, h } = setup();
    const origScheduler = globalThis.scheduler;
    const origNav = globalThis.navigator;
    const tasks = [];
    let pendingChecks = 0;
    let inputPendingCalls = 0;
    Object.defineProperty(globalThis, 'scheduler', {
        value: {
            postTask(fn, opts) {
                const entry = { fn, opts, aborted: false };
                opts?.signal?.addEventListener?.('abort', () => { entry.aborted = true; });
                tasks.push(entry);
                return new Promise((resolve, reject) => {
                    entry.run = () => {
                        if (entry.aborted) { reject(new Error('aborted')); return; }
                        fn();
                        resolve();
                    };
                });
            },
        },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'navigator', {
        value: {
            ...origNav,
            scheduling: {
                isInputPending(opts) {
                    assert.deepEqual(opts, { includeContinuous: true });
                    inputPendingCalls += 1;
                    return pendingChecks-- > 0;
                },
            },
        },
        configurable: true,
    });
    try {
        // Re-yields at most 2 times when input stays pending, then confirms on turn 3.
        pendingChecks = 5;
        bridge.scheduleTouchHoldConfirm(h, 42);
        assert.equal(tasks.length, 1);
        assert.equal(tasks[0].opts.priority, 'user-visible');
        tasks[0].run();
        assert.equal(events.length, 0);
        assert.equal(tasks.length, 2);
        tasks[1].run();
        assert.equal(events.length, 0);
        assert.equal(tasks.length, 3);
        tasks[2].run();
        assert.deepEqual(events, [{ kind: 'touch_hold_confirm', attempt: 42 }]);
        assert.equal(inputPendingCalls, 2);

        // Simulated 700 ms stall where queued pointerup drains and cancels confirmation before it runs.
        events.length = 0;
        tasks.length = 0;
        pendingChecks = 0;
        bridge.scheduleTouchHoldConfirm(h, 43);
        assert.equal(tasks.length, 1);
        bridge.cancelTouchHoldConfirm(h);
        assert.equal(tasks[0].aborted, true);
        tasks[0].run();
        assert.deepEqual(events, []);
    } finally {
        Object.defineProperty(globalThis, 'scheduler', { value: origScheduler, configurable: true });
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        bridge.destroy(h);
    }
});

test('scheduleTouchHoldConfirm falls back to setTimeout(0) when scheduler.postTask is unavailable and clears on destroy', async () => {
    const { events, h } = setup();
    const origScheduler = globalThis.scheduler;
    Object.defineProperty(globalThis, 'scheduler', { value: undefined, configurable: true });
    try {
        bridge.scheduleTouchHoldConfirm(h, 7);
        assert.equal(events.length, 0, 'must not confirm synchronously');
        await new Promise(resolve => setTimeout(resolve, 15));
        assert.deepEqual(events, [{ kind: 'touch_hold_confirm', attempt: 7 }]);

        // destroy cancels any in-flight fallback timer.
        events.length = 0;
        bridge.scheduleTouchHoldConfirm(h, 8);
        bridge.destroy(h);
        await new Promise(resolve => setTimeout(resolve, 15));
        assert.deepEqual(events, []);
    } finally {
        Object.defineProperty(globalThis, 'scheduler', { value: origScheduler, configurable: true });
    }
});

test('supportsLiveTouchContextMenu classifies Android/Linux/ChromeOS vs Windows/iOS/iPadOS/macOS', () => {
    const cases = [
        [{ userAgentData: { platform: 'Android' }, platform: 'Linux armv8l', userAgent: 'Mozilla/5.0 (Linux; Android 15)' }, true],
        [{ userAgentData: { platform: 'Chrome OS' }, platform: 'Linux x86_64', userAgent: 'Mozilla/5.0 (X11; CrOS x86_64)' }, true],
        [{ userAgentData: { platform: 'Linux' }, platform: 'Linux x86_64', userAgent: 'Mozilla/5.0 (X11; Linux x86_64)' }, true],
        [{ platform: 'Linux armv8l', userAgent: 'Mozilla/5.0 (Android 14; Mobile; rv:130.0)' }, true],
        // Windows Chrome defers touch contextmenu until finger lift -> false.
        [{ userAgentData: { platform: 'Windows' }, platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)' }, false],
        // Spoofed Android UA on Windows Chrome where userAgentData still reports Windows -> false.
        [{ userAgentData: { platform: 'Windows' }, platform: 'Linux armv8l', userAgent: 'Mozilla/5.0 (Linux; Android 14)' }, false],
        // iOS / iPadOS (including iPadOS desktop mode MacIntel + maxTouchPoints > 1) -> false.
        [{ platform: 'iPhone', userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)', maxTouchPoints: 5 }, false],
        [{ platform: 'MacIntel', userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 }, false],
        // macOS -> false.
        [{ userAgentData: { platform: 'macOS' }, platform: 'MacIntel', userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 0 }, false],
        // Missing / empty navigator -> false.
        [null, false],
        [{}, false],
    ];
    for (const [nav, want] of cases) {
        assert.equal(bridge.supportsLiveTouchContextMenu(nav), want, JSON.stringify(nav));
    }
});

test('document contextmenu forwards touch_hold only while a canvas touch is active and leaves mouse right-click alone', () => {
    const { doc, win, canvas, events, h } = setup();
    try {
        // Stray contextmenu with no active touch on canvas sends no touch_hold.
        let prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: 5, button: 0, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(events, []);

        // Active touch on canvas: contextmenu prevents default and forwards touch_hold with pointerId.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 11, timeStamp: 100 });
        prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: 11, button: -1, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(events, [{ kind: 'touch_hold', id: 11 }]);

        // Mouse right-click contextmenu while touch is active is NOT treated as touch_hold.
        events.length = 0;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'mouse', pointerId: 1, button: 2, preventDefault() {} });
        assert.deepEqual(events, []);

        // After pointerup clears activeTouchId, a deferred post-lift contextmenu sends no touch_hold.
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 11, timeStamp: 900 });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: 11, button: 0, preventDefault() {} });
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
    }
});

test('keydown leaves media keys untouched until syncMediaKeys(true), then prevents and forwards them', () => {
    const { canvas, events, h } = setup();
    const mediaKeys = ['MediaPlayPause', 'MediaPlay', 'MediaPause', 'MediaTrackNext', 'MediaTrackPrevious', 'MediaStop', 'MediaFastForward', 'MediaRewind'];
    try {
        // Off by default: neither canvas nor focused fields prevent default or forward media keys.
        for (const name of mediaKeys) {
            assert.equal(dispatchKeydown(canvas, { key: name, code: name }), false, `canvas opt-out ${name}`);
        }
        bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        for (const name of mediaKeys) {
            assert.equal(dispatchKeydown(h.textarea, { key: name, code: name }), false, `textarea opt-out ${name}`);
        }
        assert.deepEqual(events, []);

        // Opted in: canvas prevents default and focused textarea/password forward every media key.
        bridge.syncMediaKeys(h, true);
        for (const name of mediaKeys) {
            events.length = 0;
            assert.equal(dispatchKeydown(canvas, { key: name, code: name }), true, `canvas opt-in ${name}`);
            assert.equal(dispatchKeydown(h.textarea, { key: name, code: name }), true, `textarea opt-in ${name}`);
            assert.deepEqual(events, [{
                kind: 'key',
                key: name,
                code: name,
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
                repeat: false,
            }]);
        }
        events.length = 0;
        bridge.sync(h, 'secret', '', 0, 0, 0, true);
        bridge.activate(h);
        assert.equal(dispatchKeydown(h.password, { key: 'MediaPlayPause', code: 'MediaPlayPause' }), true);
        assert.equal(events.length, 1);
        assert.equal(events[0].key, 'MediaPlayPause');
    } finally {
        bridge.destroy(h);
    }
});

test('keydown forwards BrowserBack and BrowserForward and prevents default only when Rune consumes them', () => {
    const { canvas, events, h } = setup();
    const navKeys = ['BrowserBack', 'BrowserForward'];
    try {
        // Canvas: unhandled leaves browser navigation alone; consumed prevents default.
        for (const name of navKeys) {
            bridge.syncKey(h, false);
            assert.equal(dispatchKeydown(canvas, { key: name, code: name }), false, `canvas unhandled ${name}`);
            bridge.syncKey(h, true);
            assert.equal(dispatchKeydown(canvas, { key: name, code: name }), true, `canvas consumed ${name}`);
        }

        // Focused field: forwards key to Rune; prevents default only when syncKey(h, true) runs synchronously.
        bridge.sync(h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        for (const name of navKeys) {
            events.length = 0;
            assert.equal(dispatchKeydown(h.textarea, { key: name, code: name }), false, `textarea unhandled ${name}`);
            assert.equal(events.length, 1);
            assert.equal(events[0].key, name);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('scheduleTouchHoldConfirm waits two animation frames plus user-visible task so post-stall pointerup after raf1 cancels the hold', () => {
    const { events, h } = setup();
    const origRAF = globalThis.requestAnimationFrame;
    const origCAF = globalThis.cancelAnimationFrame;
    const origScheduler = globalThis.scheduler;
    const origNav = globalThis.navigator;
    let nextRafId = 1;
    const rafs = new Map();
    const tasks = [];
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        value: cb => { const id = nextRafId++; rafs.set(id, cb); return id; },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        value: id => { rafs.delete(id); },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'scheduler', {
        value: {
            postTask(fn, opts) {
                const entry = { fn, opts, aborted: false };
                opts?.signal?.addEventListener?.('abort', () => { entry.aborted = true; });
                tasks.push(entry);
                return new Promise((resolve, reject) => {
                    entry.run = () => {
                        if (entry.aborted) { reject(new Error('aborted')); return; }
                        fn();
                        resolve();
                    };
                });
            },
        },
        configurable: true,
    });
    Object.defineProperty(globalThis, 'navigator', {
        value: { ...origNav, scheduling: { isInputPending: () => false } },
        configurable: true,
    });
    const flushOneRaf = () => {
        const batch = [...rafs.entries()];
        rafs.clear();
        for (const [, cb] of batch) cb(performance.now());
    };
    const flushTasks = () => {
        const batch = tasks.splice(0);
        for (const t of batch) t.run();
    };
    try {
        // Reproduce the measured Chromium post-stall order:
        // 1. Stale rAF schedules confirmation.
        // 2. Tasks + raf1 + post-raf1 tasks all run with isInputPending() === false.
        // 3. Waiting pointerup arrives AFTER raf1 and calls cancelTouchHoldConfirm(h).
        // 4. raf2 + trailing tasks run: touch_hold_confirm must NOT have fired.
        bridge.scheduleTouchHoldConfirm(h, 99);
        flushTasks();
        assert.deepEqual(events, [], 'must not confirm before raf1');
        flushOneRaf(); // raf1 (overdue post-stall frame)
        flushTasks();
        assert.deepEqual(events, [], 'must not confirm after only raf1 before fresh post-stall raf2');

        // Waiting pointerup arrives after raf1 commits and cancels the hold.
        bridge.cancelTouchHoldConfirm(h);
        assert.equal(rafs.size, 0, 'cancelling must cancel pending raf2 so idle page sleeps');
        flushOneRaf();
        flushTasks();
        assert.deepEqual(events, []);

        // Genuine hold (no pointerup): confirms after raf1 -> raf2 -> user-visible task.
        bridge.scheduleTouchHoldConfirm(h, 100);
        flushOneRaf(); // raf1
        assert.deepEqual(events, []);
        flushOneRaf(); // raf2
        assert.equal(tasks.length, 1);
        assert.equal(tasks[0].opts.priority, 'user-visible');
        assert.deepEqual(events, [], 'must wait for trailing user-visible task after raf2');
        flushTasks();
        assert.deepEqual(events, [{ kind: 'touch_hold_confirm', attempt: 100 }]);
        assert.equal(rafs.size, 0);
    } finally {
        Object.defineProperty(globalThis, 'requestAnimationFrame', { value: origRAF, configurable: true });
        Object.defineProperty(globalThis, 'cancelAnimationFrame', { value: origCAF, configurable: true });
        Object.defineProperty(globalThis, 'scheduler', { value: origScheduler, configurable: true });
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        bridge.destroy(h);
    }
});

test('syncA11y mirrors container roles, aria-disabled without HTML disabled, aria-busy, aria-level, and range controls', () => {
    const { events, h } = setup();

    bridge.syncA11y(h, JSON.stringify([
        { k: 'group', g: 'div', p: '#0/menu', r: [0, 0, 180, 80], o: 'menu', t: 'Actions' },
        { k: 'button', p: '#0/menu/open', r: [0, 0, 180, 28], o: 'menuitem', t: 'Open', a: 0 },
        { k: 'button', p: '#0/menu/off', r: [0, 28, 180, 28], o: 'menuitem', t: 'Disabled item', dis: true, a: 0 },
        { k: 'group', g: 'div', p: '#0/tree', r: [0, 90, 240, 80], o: 'tree', t: 'Files', b: true },
        { k: 'button', p: '#0/tree/src', r: [0, 90, 240, 28], o: 'treeitem', t: 'src', x: true, b: true, l: 1, se: false, a: 3 },
        { k: 'group', g: 'div', p: '#0/panel', r: [0, 180, 240, 60], o: 'tabpanel', t: 'Day' },
        { k: 'button', p: '#0/panel/vol', r: [0, 184, 140, 24], o: 'slider', t: 'Volume', rg: [0, 100, 40], vt: '40%', a: 5 },
        { k: 'button', p: '#0/panel/retries', r: [0, 212, 140, 24], o: 'spinbutton', t: 'Retries', rg: [1, 10, 3], vt: '3 retries', dis: true, a: 5 },
    ]));

    const menu = h.a11yNodes.get('div:#0/menu');
    assert.equal(menu.getAttribute('role'), 'menu');
    assert.equal(menu.getAttribute('aria-label'), 'Actions');
    assert.equal(menu.children.length, 2);

    const open = h.a11yNodes.get('button:#0/menu/open');
    assert.equal(open.getAttribute('role'), 'menuitem');
    assert.equal(open.getAttribute('aria-disabled'), null);
    assert.equal(open.disabled, undefined);
    open.dispatchEvent({ type: 'click', preventDefault() {} });
    assert.deepEqual(events.pop(), { kind: 'a11y_press', path: '#0/menu/open' });

    const off = h.a11yNodes.get('button:#0/menu/off');
    assert.equal(off.getAttribute('role'), 'menuitem');
    assert.equal(off.getAttribute('aria-disabled'), 'true');
    assert.equal(off.disabled, undefined, 'disabled mirror controls stay discoverable without HTML disabled');
    events.length = 0;
    off.dispatchEvent({ type: 'click', preventDefault() {} });
    assert.deepEqual(events, [], 'clicking an aria-disabled mirror button sends no a11y_press');

    const tree = h.a11yNodes.get('div:#0/tree');
    assert.equal(tree.getAttribute('role'), 'tree');
    assert.equal(tree.getAttribute('aria-label'), 'Files');
    assert.equal(tree.getAttribute('aria-busy'), 'true');

    const src = h.a11yNodes.get('button:#0/tree/src');
    assert.equal(src.getAttribute('role'), 'treeitem');
    assert.equal(src.getAttribute('aria-expanded'), 'true');
    assert.equal(src.getAttribute('aria-busy'), 'true');
    assert.equal(src.getAttribute('aria-level'), '1');
    assert.equal(src.getAttribute('aria-selected'), 'false');

    const panel = h.a11yNodes.get('div:#0/panel');
    assert.equal(panel.getAttribute('role'), 'tabpanel');
    assert.equal(panel.getAttribute('aria-label'), 'Day');

    const vol = h.a11yNodes.get('button:#0/panel/vol');
    assert.equal(vol.getAttribute('role'), 'slider');
    assert.equal(vol.getAttribute('aria-label'), 'Volume');
    assert.equal(vol.getAttribute('aria-valuemin'), '0');
    assert.equal(vol.getAttribute('aria-valuemax'), '100');
    assert.equal(vol.getAttribute('aria-valuenow'), '40');
    assert.equal(vol.getAttribute('aria-valuetext'), '40%');
    assert.equal(vol.textContent, '');

    const retries = h.a11yNodes.get('button:#0/panel/retries');
    assert.equal(retries.getAttribute('role'), 'spinbutton');
    assert.equal(retries.getAttribute('aria-label'), 'Retries');
    assert.equal(retries.getAttribute('aria-valuemin'), '1');
    assert.equal(retries.getAttribute('aria-valuemax'), '10');
    assert.equal(retries.getAttribute('aria-valuenow'), '3');
    assert.equal(retries.getAttribute('aria-valuetext'), '3 retries');
    assert.equal(retries.getAttribute('aria-disabled'), 'true');
    assert.equal(retries.textContent, '');

    // Updating clears aria-disabled, aria-busy, aria-level, and range attributes cleanly in-place.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'group', g: 'div', p: '#0/menu', r: [0, 0, 180, 80], o: 'menu', t: 'Actions' },
        { k: 'button', p: '#0/menu/off', r: [0, 28, 180, 28], o: 'menuitem', t: 'Enabled item', a: 0 },
        { k: 'group', g: 'div', p: '#0/tree', r: [0, 90, 240, 80], o: 'tree', t: 'Files' },
        { k: 'button', p: '#0/tree/src', r: [0, 90, 240, 28], o: 'treeitem', t: 'src', x: false, se: true, a: 2 },
        { k: 'group', g: 'div', p: '#0/panel', r: [0, 180, 240, 60], o: 'tabpanel', t: 'Day' },
        { k: 'button', p: '#0/panel/vol', r: [0, 184, 140, 24], t: 'Mute', a: 4 },
    ]));
    assert.equal(h.a11yNodes.get('button:#0/menu/off'), off);
    assert.equal(off.getAttribute('aria-disabled'), null);
    assert.equal(tree.getAttribute('aria-busy'), null);
    assert.equal(src.getAttribute('aria-busy'), null);
    assert.equal(src.getAttribute('aria-level'), null);
    assert.equal(vol.getAttribute('role'), null);
    assert.equal(vol.getAttribute('aria-label'), null);
    assert.equal(vol.getAttribute('aria-valuenow'), null);
    assert.equal(vol.getAttribute('aria-valuetext'), null);
    assert.equal(vol.textContent, 'Mute');

    bridge.destroy(h);
});

test('focusA11y sets and clears aria-disabled, aria-busy, and numeric range attributes on the focus proxy', () => {
    const { h } = setup();

    bridge.focusA11y(h, JSON.stringify({ o: 'slider', t: 'Volume', rg: [0, 100, 65], v: '65%', dis: true, b: true }));
    const first = h.focusProxies[h.focusTurn];
    assert.equal(first.getAttribute('role'), 'slider');
    assert.equal(first.getAttribute('aria-label'), 'Volume');
    assert.equal(first.getAttribute('aria-valuemin'), '0');
    assert.equal(first.getAttribute('aria-valuemax'), '100');
    assert.equal(first.getAttribute('aria-valuenow'), '65');
    assert.equal(first.getAttribute('aria-valuetext'), '65%');
    assert.equal(first.getAttribute('aria-disabled'), 'true');
    assert.equal(first.getAttribute('aria-busy'), 'true');
    assert.equal(first.textContent, '');

    bridge.focusA11y(h, JSON.stringify({ o: 'spinbutton', t: 'Retries', rg: [1, 10, 4], vt: '4 retries' }));
    const second = h.focusProxies[h.focusTurn];
    assert.equal(second.getAttribute('role'), 'spinbutton');
    assert.equal(second.getAttribute('aria-valuemin'), '1');
    assert.equal(second.getAttribute('aria-valuemax'), '10');
    assert.equal(second.getAttribute('aria-valuenow'), '4');
    assert.equal(second.getAttribute('aria-valuetext'), '4 retries');
    assert.equal(second.getAttribute('aria-disabled'), null);
    assert.equal(second.getAttribute('aria-busy'), null);

    // Reusing the first proxy slot clears disabled, busy, and range attributes.
    bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Apply' }));
    assert.equal(h.focusProxies[h.focusTurn], first);
    assert.equal(first.getAttribute('role'), 'button');
    assert.equal(first.getAttribute('aria-label'), 'Apply');
    assert.equal(first.getAttribute('aria-disabled'), null);
    assert.equal(first.getAttribute('aria-busy'), null);
    assert.equal(first.getAttribute('aria-valuemin'), null);
    assert.equal(first.getAttribute('aria-valuemax'), null);
    assert.equal(first.getAttribute('aria-valuenow'), null);
    assert.equal(first.getAttribute('aria-valuetext'), null);

    bridge.destroy(h);
});

test('syncA11y applies root dir/lang, per-item dir overrides, and logical text-align across patches', () => {
    const { h } = setup();

    bridge.syncA11y(h, JSON.stringify({
        p: 1,
        dir: 'rtl',
        lang: 'ar-EG',
        u: [
            { k: 'text', p: '#0/rtl', r: [0, 0, 200, 24], t: 'مرحبا', f: ['sans', 400, 20, 0, false, 'start'] },
            { k: 'text', p: '#0/end', r: [0, 28, 200, 24], t: 'نهاية', f: ['sans', 400, 20, 0, false, 'end'] },
            { k: 'text', p: '#0/island', r: [0, 56, 200, 24], t: 'README.md', dir: 'ltr', f: ['mono', 400, 20, 0, false, 'start'] },
            { k: 'group', g: 'div', p: '#0/bar', r: [0, 84, 200, 32], o: 'toolbar', t: 'Actions', dir: 'ltr' },
            { k: 'text', p: '#0/bar/inner', r: [0, 0, 80, 24], t: 'إرسال', dir: 'rtl' },
        ],
        o: {
            '': ['p:#0/rtl', 'p:#0/end', 'p:#0/island', 'div:#0/bar'],
            'div:#0/bar': ['p:#0/bar/inner'],
        },
    }));

    assert.equal(h.a11y.getAttribute('dir'), 'rtl');
    assert.equal(h.a11y.getAttribute('lang'), 'ar-EG');
    const rtl = h.a11yNodes.get('p:#0/rtl');
    const end = h.a11yNodes.get('p:#0/end');
    const island = h.a11yNodes.get('p:#0/island');
    const bar = h.a11yNodes.get('div:#0/bar');
    const inner = h.a11yNodes.get('p:#0/bar/inner');
    assert.equal(rtl.getAttribute('dir'), null);
    assert.match(rtl.style.cssText, /text-align:start;/);
    assert.match(end.style.cssText, /text-align:end;/);
    assert.equal(island.getAttribute('dir'), 'ltr');
    assert.equal(bar.getAttribute('dir'), 'ltr');
    assert.equal(inner.getAttribute('dir'), 'rtl');

    // Flip root to ltr, update lang, and clear island/bar dir when they match the new parent.
    bridge.syncA11y(h, JSON.stringify({
        p: 1,
        dir: 'ltr',
        lang: 'en-US',
        u: [
            { k: 'text', p: '#0/island', r: [0, 56, 200, 24], t: 'README.md', f: ['mono', 400, 20, 0, false, 'start'] },
            { k: 'group', g: 'div', p: '#0/bar', r: [0, 84, 200, 32], o: 'toolbar', t: 'Actions' },
        ],
    }));
    assert.equal(h.a11y.getAttribute('dir'), 'ltr');
    assert.equal(h.a11y.getAttribute('lang'), 'en-US');
    assert.equal(island.getAttribute('dir'), null);
    assert.equal(bar.getAttribute('dir'), null);
    assert.equal(inner.getAttribute('dir'), 'rtl');

    // Clearing lang with an empty string removes the attribute cleanly.
    bridge.syncA11y(h, JSON.stringify({ p: 1, lang: '' }));
    assert.equal(h.a11y.getAttribute('dir'), 'ltr');
    assert.equal(h.a11y.getAttribute('lang'), null);

    bridge.destroy(h);
});

test('syncA11y and focusA11y mirror, patch, and clear aria-roledescription on mirror nodes, proxy, and fields', () => {
    const { h } = setup();

    // Full snapshot sets aria-roledescription on mirrored article and button.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'group', p: '#0/row-1', r: [0, 0, 200, 32], g: 'article', t: 'Row one', rd: 'card' },
        { k: 'button', p: '#0/chip', r: [0, 36, 100, 24], t: 'Today', rd: 'divider' },
    ]));
    const article = h.a11yNodes.get('article:#0/row-1');
    const chip = h.a11yNodes.get('button:#0/chip');
    assert.equal(article.getAttribute('aria-roledescription'), 'card');
    assert.equal(chip.getAttribute('aria-roledescription'), 'divider');

    // Incremental patch updates and clears aria-roledescription.
    bridge.syncA11y(h, JSON.stringify({
        p: 1,
        u: [
            { k: 'group', p: '#0/row-1', r: [0, 0, 200, 32], g: 'article', t: 'Row one', rd: 'tile' },
            { k: 'button', p: '#0/chip', r: [0, 36, 100, 24], t: 'Today' },
        ],
    }));
    assert.equal(article.getAttribute('aria-roledescription'), 'tile');
    assert.equal(chip.getAttribute('aria-roledescription'), null);

    // focusA11y sets aria-roledescription on focus proxy and clears it on next focus.
    bridge.focusA11y(h, JSON.stringify({ o: 'article', t: 'Row one', rd: 'card' }));
    let proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('role'), 'article');
    assert.equal(proxy.getAttribute('aria-roledescription'), 'card');

    bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save' }));
    proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('aria-roledescription'), null);

    // Focused textbox and password field mirror and clear aria-roledescription.
    bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Command', rd: 'command bar' }));
    assert.equal(h.textarea.getAttribute('aria-roledescription'), 'command bar');
    assert.equal(h.password.getAttribute('aria-roledescription'), null);

    bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'PIN', sec: true, rd: 'PIN input' }));
    assert.equal(h.password.getAttribute('aria-roledescription'), 'PIN input');
    assert.equal(h.textarea.getAttribute('aria-roledescription'), null);

    bridge.focusA11y(h, '');
    assert.equal(h.textarea.getAttribute('aria-roledescription'), null);
    assert.equal(h.password.getAttribute('aria-roledescription'), null);

    bridge.destroy(h);
});

test('syncA11y and focusA11y mirror, patch, and clear aria-autocomplete on mirror nodes, proxy, and textarea', () => {
    const { h } = setup();

    // Full snapshot sets aria-autocomplete on a mirrored combobox.
    bridge.syncA11y(h, JSON.stringify([
        { k: 'button', p: '#0/fruit', r: [0, 0, 200, 28], t: 'Fruit', o: 'combobox', x: false, hp: 'listbox', ac: 'list', v: 'Ap' },
    ]));
    const combo = h.a11yNodes.get('button:#0/fruit');
    assert.equal(combo.getAttribute('role'), 'combobox');
    assert.equal(combo.getAttribute('aria-autocomplete'), 'list');
    assert.equal(combo.getAttribute('aria-haspopup'), 'listbox');
    assert.equal(combo.textContent, 'Ap');

    // Incremental patch updates aria-autocomplete to both, then clears it when omitted.
    bridge.syncA11y(h, JSON.stringify({
        p: 1,
        u: [
            { k: 'button', p: '#0/fruit', r: [0, 0, 200, 28], t: 'Fruit', o: 'combobox', x: true, hp: 'listbox', ct: 'fruit-list', ac: 'both', v: 'Ap' },
        ],
    }));
    assert.equal(combo.getAttribute('aria-autocomplete'), 'both');
    assert.equal(combo.getAttribute('aria-expanded'), 'true');
    assert.equal(combo.getAttribute('aria-controls'), 'fruit-list');

    bridge.syncA11y(h, JSON.stringify({
        p: 1,
        u: [
            { k: 'button', p: '#0/fruit', r: [0, 0, 200, 28], t: 'Fruit', o: 'combobox', x: false, hp: 'listbox', v: 'Ap' },
        ],
    }));
    assert.equal(combo.getAttribute('aria-autocomplete'), null);

    // focusA11y sets aria-autocomplete on both focus proxy and hidden textarea for combobox/textbox.
    bridge.focusA11y(h, JSON.stringify({ o: 'combobox', t: 'Fruit', x: false, hp: 'listbox', ac: 'inline' }));
    let proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('aria-autocomplete'), 'inline');
    assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'inline');

    // Active descendant focus keeps the field's aria-autocomplete (f.fac) on textarea while option proxy omits it.
    bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Apple', f: 'Search fruit', fac: 'list', te: true }));
    proxy = h.focusProxies[h.focusTurn];
    assert.equal(proxy.getAttribute('role'), 'option');
    assert.equal(proxy.getAttribute('aria-autocomplete'), null);
    assert.equal(h.textarea.getAttribute('aria-label'), 'Search fruit');
    assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'list');

    // Focusing an unrelated button clears textarea aria-autocomplete; clearing focus also removes it.
    bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save' }));
    assert.equal(h.textarea.getAttribute('aria-autocomplete'), null);
    bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Filter', ac: 'both' }));
    assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'both');
    bridge.focusA11y(h, '');
    assert.equal(h.textarea.getAttribute('aria-autocomplete'), null);

    bridge.destroy(h);
});

test('focusA11y mirrors read-only caret-browsing selection onto proxy attributes and DOM Selection', () => {
    const { h } = setup();
    let baseAndExtent = null;
    let cleared = 0;
    const prevGetSelection = globalThis.getSelection;
    globalThis.getSelection = () => ({
        anchorNode: baseAndExtent ? baseAndExtent[0] : null,
        setBaseAndExtent(an, ao, fn, fo) { baseAndExtent = [an, ao, fn, fo]; },
        removeAllRanges() { cleared++; baseAndExtent = null; },
    });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'text', p: '#0/doc/p1', r: [0, 0, 200, 20], t: 'Hello world' },
            { k: 'text', p: '#0/doc/p2', r: [0, 24, 200, 20], t: 'Second line' },
        ]));
        const p1 = h.a11yByPath.get('#0/doc/p1');
        const p2 = h.a11yByPath.get('#0/doc/p2');
        p1.childNodes = [{ nodeType: 3, nodeValue: 'Hello world' }];
        p2.childNodes = [{ nodeType: 3, nodeValue: 'Second line' }];

        bridge.focusA11y(h, JSON.stringify({
            o: 'group', t: 'Document', ro: true,
            sel: { ap: '#0/doc/p1', a: 5, fp: '#0/doc/p1', f: 5 },
        }));
        let proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-readonly'), 'true');
        assert.deepEqual(JSON.parse(proxy.getAttribute('data-rune-selection')), {
            ap: '#0/doc/p1', a: 5, fp: '#0/doc/p1', f: 5,
        });
        assert.deepEqual(baseAndExtent, [p1.childNodes[0], 5, p1.childNodes[0], 5]);

        bridge.focusA11y(h, JSON.stringify({
            o: 'group', t: 'Document', ro: true,
            sel: { ap: '#0/doc/p1', a: 5, fp: '#0/doc/p2', f: 6 },
        }));
        proxy = h.focusProxies[h.focusTurn];
        assert.deepEqual(baseAndExtent, [p1.childNodes[0], 5, p2.childNodes[0], 6]);

        const origContains = h.a11y.contains;
        h.a11y.contains = node => node === p1.childNodes[0] || origContains.call(h.a11y, node);
        bridge.focusA11y(h, '');
        assert.equal(cleared, 1);
        assert.equal(baseAndExtent, null);
    } finally {
        globalThis.getSelection = prevGetSelection;
        bridge.destroy(h);
    }
});

test('armed external link forwards wheel scroll and Ctrl+wheel pinch to canvas and disarms when scrolled away', () => {
    const { win, canvas, events, h } = setup();
    const wheels = [];
    let winitWheelUsed = null;
    // Simulate winit's wheel listener registered before bridge.mount by putting it at the front.
    const canvasWheels = canvas.listeners.get('wheel') ?? [];
    canvasWheels.unshift(ev => {
        wheels.push({ dx: ev.deltaX, dy: ev.deltaY, mode: ev.deltaMode, ctrl: ev.ctrlKey });
        if (winitWheelUsed !== null) bridge.syncWheel(h, winitWheelUsed);
    });
    canvas.listeners.set('wheel', canvasWheels);
    try {
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'group', g: 'div', p: '#0/sc', r: [0, 0, 320, 140], sc: [0, 0],
            },
            {
                k: 'text', p: '#0/sc/t', a: 0, r: [12, 24, 160, 20], t: 'Open docs',
                u: [{ t: 'Open ' }, { t: 'docs', h: 'https://example.com/docs', p: '#0/sc/t', i: 0 }],
            },
        ]));
        const sc = h.a11yNodes.get('div:#0/sc');
        sc.style.overflow = 'hidden';
        sc.getBoundingClientRect = () => ({ left: 0, top: 0, right: 320, bottom: 140, width: 320, height: 140 });
        const a = h.a11y.querySelectorAll('a[target="_blank"]')[0];
        assert.ok(a, 'external link mirrored as a[target="_blank"]');
        let linkRect = { left: 60, top: 24, right: 100, bottom: 44, width: 40, height: 20 };
        a.getClientRects = () => [linkRect];

        // Hover arms the external link so browser status bar / clicks work.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 32 });
        assert.equal(h.hoverLink, a);
        assert.equal(a.style.pointerEvents, 'auto');

        // Normal wheel over the armed link forwards to canvas and prevents default.
        let prevented = false;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: 0, deltaY: 240, deltaZ: 0, deltaMode: 0,
            clientX: 80, clientY: 32, shiftKey: false, ctrlKey: false, altKey: false, metaKey: false,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, true);
        assert.deepEqual(wheels, [{ dx: 0, dy: 240, mode: 0, ctrl: false }]);

        // Ctrl+wheel (pinch) leaves browser zoom un-prevented when Rune did not consume it,
        // and prevents default when Rune sets syncWheel(h, true).
        wheels.length = 0;
        prevented = false;
        winitWheelUsed = false;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: 0, deltaY: -12, deltaZ: 0, deltaMode: 0,
            clientX: 80, clientY: 32, ctrlKey: true,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, false, 'unhandled Ctrl+wheel stays with browser zoom');
        assert.deepEqual(wheels, [{ dx: 0, dy: -12, mode: 0, ctrl: true }]);

        wheels.length = 0;
        prevented = false;
        winitWheelUsed = true;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: 0, deltaY: -12, deltaZ: 0, deltaMode: 0,
            clientX: 80, clientY: 32, ctrlKey: true,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, true, 'Rune-handled Ctrl+wheel prevents browser zoom');

        wheels.length = 0;
        prevented = false;
        winitWheelUsed = null;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: 0, deltaY: -12, deltaZ: 0, deltaMode: 0,
            clientX: 80, clientY: 32, ctrlKey: true, altKey: true,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, true, 'Ctrl+Alt/Option+wheel scrolls Rune instead of leaving to browser zoom');

        // Unclaimed sideways swipe over the armed link (syncWheel(h, false)) stays un-prevented.
        wheels.length = 0;
        prevented = false;
        winitWheelUsed = false;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: -24, deltaY: 0, deltaZ: 0, deltaMode: 0,
            clientX: 80, clientY: 32,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, false, 'unclaimed sideways wheel over armed link passes through to browser');
        winitWheelUsed = null;

        // DOM_DELTA_PAGE (deltaMode === 2) also forwards wheel_page through canvas.
        events.length = 0;
        prevented = false;
        h.a11y.dispatchEvent({
            type: 'wheel', target: a, deltaX: 0, deltaY: 1, deltaZ: 0, deltaMode: 2,
            clientX: 80, clientY: 32,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, true);
        assert.ok(events.some(e => e.kind === 'wheel_page' && e.dy === -1));

        // After scroll moves the link out from under the stationary pointer, syncA11yPatch disarms it.
        linkRect = { left: 60, top: -200, right: 100, bottom: -180, width: 40, height: 20 };
        bridge.syncA11y(h, JSON.stringify({ p: 1, u: [{ k: 'group', g: 'div', p: '#0/sc', r: [0, 0, 320, 140], sc: [0, 224] }] }));
        assert.equal(h.hoverLink, null);
        assert.equal(a.style.pointerEvents, 'none');

        // Re-arm and verify window blur clears hoverLink cleanly.
        linkRect = { left: 60, top: 24, right: 100, bottom: 44, width: 40, height: 20 };
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 32 });
        assert.equal(h.hoverLink, a);
        win.dispatchEvent({ type: 'blur' });
        assert.equal(h.hoverLink, null);
        assert.equal(a.style.pointerEvents, 'none');
    } finally {
        bridge.destroy(h);
    }
});

test('armed external link keeps clicks/middle/modified/right-click with browser, promotes primary drag and forwards touch to canvas', () => {
    const { win, canvas, h } = setup();
    canvas.getBoundingClientRect = () => ({ left: 10, top: 20, right: 330, bottom: 260, width: 320, height: 240 });
    const canvasPtr = [];
    for (const type of ['pointerdown', 'pointermove', 'pointerup', 'pointercancel']) {
        canvas.addEventListener(type, ev => {
            canvasPtr.push({
                type: ev.type, pointerType: ev.pointerType, button: ev.button,
                ox: ev.offsetX, oy: ev.offsetY, id: ev.pointerId,
                coalesced: typeof ev.getCoalescedEvents === 'function' ? ev.getCoalescedEvents().length : 0,
            });
        });
    }
    try {
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'text', p: '#0/t', r: [10, 20, 200, 20], t: 'Open docs',
                u: [{ t: 'Open ' }, { t: 'docs', h: 'https://example.com/docs', p: '#0/t', i: 0 }],
            },
            {
                k: 'link', p: '#0/dis', r: [10, 50, 100, 20], t: 'Disabled', h: 'https://example.com/dis', dis: true,
            },
        ]));
        // Disabled block El::href uses pointer-events:none.
        const dis = h.a11yNodes.get('a:#0/dis');
        assert.match(dis.style.cssText, /pointer-events:none;/);

        const a = h.a11y.querySelectorAll('a[target="_blank"]')[0];
        a.getClientRects = () => [{ left: 70, top: 40, right: 110, bottom: 60, width: 40, height: 20 }];

        // 1. Plain primary click (<= 4px travel) stays with the browser: canvas sees nothing and click is un-prevented.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 50 });
        canvasPtr.length = 0;
        assert.equal(h.hoverLink, a);
        h.a11y.dispatchEvent({ type: 'pointerdown', target: a, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 1, clientX: 80, clientY: 50 });
        win.dispatchEvent({ type: 'pointermove', target: a, pointerType: 'mouse', pointerId: 1, button: -1, buttons: 1, clientX: 82, clientY: 51 });
        win.dispatchEvent({ type: 'pointerup', target: a, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 0, clientX: 82, clientY: 51 });
        let clickPrevented = false;
        h.a11y.dispatchEvent({ type: 'click', target: a, preventDefault() { clickPrevented = true; } });
        assert.deepEqual(canvasPtr, [], 'plain click must not forward to canvas');
        assert.equal(clickPrevented, false, 'plain click must stay un-prevented for browser navigation');

        // 2. Middle click, Ctrl+click, Meta+click, and right-click stay with the browser.
        for (const ev of [
            { button: 1, buttons: 4 },
            { button: 0, buttons: 1, ctrlKey: true },
            { button: 0, buttons: 1, metaKey: true },
            { button: 2, buttons: 2 },
        ]) {
            h.a11y.dispatchEvent({ type: 'pointerdown', target: a, pointerType: 'mouse', pointerId: 2, clientX: 80, clientY: 50, ...ev });
            win.dispatchEvent({ type: 'pointermove', target: a, pointerType: 'mouse', pointerId: 2, clientX: 120, clientY: 50, ...ev });
            win.dispatchEvent({ type: 'pointerup', target: a, pointerType: 'mouse', pointerId: 2, clientX: 120, clientY: 50, ...ev });
        }
        assert.deepEqual(canvasPtr, [], 'middle, modified, and secondary presses stay with browser');

        // 3. Primary drag (> 4px travel) promotes to canvas (with canvas-relative offsetX/Y), blocks dragstart,
        //    disarms link, and suppresses the trailing click.
        let dragPrevented = false;
        h.a11y.dispatchEvent({ type: 'dragstart', target: a, preventDefault() { dragPrevented = true; } });
        assert.equal(dragPrevented, true);
        h.a11y.dispatchEvent({ type: 'pointerdown', target: a, pointerType: 'mouse', pointerId: 3, button: 0, buttons: 1, clientX: 80, clientY: 50 });
        win.dispatchEvent({ type: 'pointermove', target: a, pointerType: 'mouse', pointerId: 3, button: -1, buttons: 1, clientX: 100, clientY: 50 });
        win.dispatchEvent({ type: 'pointerup', target: a, pointerType: 'mouse', pointerId: 3, button: 0, buttons: 0, clientX: 100, clientY: 50 });
        assert.equal(h.hoverLink, null, 'drag promotion disarms link');
        assert.deepEqual(canvasPtr, [
            { type: 'pointerdown', pointerType: 'mouse', button: 0, ox: 70, oy: 30, id: 3, coalesced: 0 },
            { type: 'pointermove', pointerType: 'mouse', button: -1, ox: 90, oy: 30, id: 3, coalesced: 1 },
            { type: 'pointerup', pointerType: 'mouse', button: 0, ox: 90, oy: 30, id: 3, coalesced: 0 },
        ]);
        clickPrevented = false;
        h.a11y.dispatchEvent({ type: 'click', target: a, preventDefault() { clickPrevented = true; } });
        assert.equal(clickPrevented, true, 'trailing click after promoted drag is suppressed');

        // 4. Touch starting on an armed link disarms it, prevents touchstart, and forwards to canvas.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 50 });
        assert.equal(h.hoverLink, a);
        canvasPtr.length = 0;
        let touchPrevented = false;
        h.a11y.dispatchEvent({ type: 'touchstart', target: a, preventDefault() { touchPrevented = true; } });
        assert.equal(touchPrevented, true);
        h.a11y.dispatchEvent({ type: 'pointerdown', target: a, pointerType: 'touch', pointerId: 9, button: 0, buttons: 1, clientX: 80, clientY: 50, preventDefault() {} });
        assert.equal(h.hoverLink, null, 'touch down disarms mouse hoverLink');
        h.a11y.dispatchEvent({ type: 'pointermove', target: a, pointerType: 'touch', pointerId: 9, button: -1, buttons: 1, clientX: 80, clientY: 110 });
        h.a11y.dispatchEvent({ type: 'pointerup', target: a, pointerType: 'touch', pointerId: 9, button: 0, buttons: 0, clientX: 80, clientY: 110 });
        assert.deepEqual(canvasPtr, [
            { type: 'pointerdown', pointerType: 'touch', button: 0, ox: 70, oy: 30, id: 9, coalesced: 0 },
            { type: 'pointermove', pointerType: 'touch', button: -1, ox: 70, oy: 90, id: 9, coalesced: 1 },
            { type: 'pointerup', pointerType: 'touch', button: 0, ox: 70, oy: 90, id: 9, coalesced: 0 },
        ]);
    } finally {
        bridge.destroy(h);
    }
});

test('requestPointerLock requests plain lock synchronously, upgrades unadjustedMovement in place, and handles exit and refusal', async () => {
    const { events, doc, canvas, h } = setup();
    const flushMicrotasks = () => new Promise(r => queueMicrotask(r));
    const calls = [];
    let exitCalls = 0;
    doc.pointerLockElement = null;
    doc.exitPointerLock = () => {
        exitCalls++;
        if (doc.pointerLockElement) {
            doc.pointerLockElement = null;
            doc.dispatchEvent({ type: 'pointerlockchange' });
        }
    };
    try {
        // 1. Plain requestPointerLock() runs synchronously on the first click; once locked,
        // in-place { unadjustedMovement: true } upgrade rejecting with NotSupportedError
        // (even alongside pointerlockerror) keeps the plain lock intact and caches fallback.
        canvas.requestPointerLock = opts => {
            calls.push(opts);
            if (opts && opts.unadjustedMovement) {
                doc.dispatchEvent({ type: 'pointerlockerror' });
                const err = new Error('not supported');
                err.name = 'NotSupportedError';
                return Promise.reject(err);
            }
            return Promise.resolve().then(() => {
                doc.pointerLockElement = canvas;
                // Even a stray pointerlockerror arriving between promise resolution and
                // pointerlockchange must not abort the pending lock.
                doc.dispatchEvent({ type: 'pointerlockerror' });
                doc.dispatchEvent({ type: 'pointerlockchange' });
            });
        };
        bridge.requestPointerLock(h);
        assert.deepEqual(calls, [undefined], 'first call is synchronous plain requestPointerLock()');
        await flushMicrotasks();
        await flushMicrotasks();
        await flushMicrotasks();
        assert.deepEqual(calls, [undefined, { unadjustedMovement: true }]);
        assert.equal(doc.pointerLockElement, canvas, 'plain lock stays intact after NotSupportedError upgrade');
        assert.equal(exitCalls, 0);
        assert.deepEqual(events, [{ kind: 'pointer_lock', locked: true }]);

        // 2. While locked, mouse pointermove sends movementX/movementY; touch and zero deltas are ignored.
        events.length = 0;
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: 12, movementY: -4 });
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: 0, movementY: 0 });
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'touch', movementX: 9, movementY: 9 });
        assert.deepEqual(events, [{ kind: 'pointer_motion', dx: 12, dy: -4 }]);

        // 3. Browser exits lock (Escape / tab switch): pointerlockchange sends locked: false,
        // and subsequent pointermove sends nothing.
        events.length = 0;
        doc.pointerLockElement = null;
        doc.dispatchEvent({ type: 'pointerlockchange' });
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: 25, movementY: 5 });
        assert.deepEqual(events, [{ kind: 'pointer_lock', locked: false }]);

        // 4. Subsequent grant skips unadjustedMovement upgrade (cached), and SecurityError refusal
        // (e.g. Chrome cooldown or unfocused document) reports locked: false without retrying.
        calls.length = 0;
        events.length = 0;
        canvas.requestPointerLock = opts => {
            calls.push(opts);
            const err = new Error('cooldown');
            err.name = 'SecurityError';
            return Promise.reject(err);
        };
        bridge.requestPointerLock(h);
        await flushMicrotasks();
        await flushMicrotasks();
        assert.deepEqual(calls, [undefined]);
        assert.deepEqual(events, [{ kind: 'pointer_lock', locked: false, refused: true }]);

        // 5. On a browser that DOES support unadjustedMovement, the in-place upgrade succeeds
        // and its second pointerlockchange does not emit a duplicate locked: true event.
        h.pointerLockUnadjustedFailed = false;
        calls.length = 0;
        events.length = 0;
        canvas.requestPointerLock = opts => {
            calls.push(opts);
            return Promise.resolve().then(() => {
                doc.pointerLockElement = canvas;
                doc.dispatchEvent({ type: 'pointerlockchange' });
            });
        };
        bridge.requestPointerLock(h);
        await flushMicrotasks();
        await flushMicrotasks();
        await flushMicrotasks();
        assert.deepEqual(calls, [undefined, { unadjustedMovement: true }]);
        assert.deepEqual(events, [{ kind: 'pointer_lock', locked: true }]);
        doc.pointerLockElement = null;
        doc.dispatchEvent({ type: 'pointerlockchange' });

        // 6. Legacy non-Promise browser: pointerlockerror reports refusal.
        events.length = 0;
        canvas.requestPointerLock = () => undefined;
        bridge.requestPointerLock(h);
        doc.dispatchEvent({ type: 'pointerlockerror' });
        assert.deepEqual(events, [{ kind: 'pointer_lock', locked: false, refused: true }]);

        // 7. exitPointerLock cancels a pending request so a stale late grant exits immediately,
        // and destroy() exits an active lock.
        events.length = 0;
        canvas.requestPointerLock = () => new Promise(() => {});
        bridge.requestPointerLock(h);
        bridge.exitPointerLock(h);
        doc.pointerLockElement = canvas;
        doc.dispatchEvent({ type: 'pointerlockchange' });
        assert.equal(exitCalls, 1, 'stale grant after exitPointerLock must exit immediately');
        assert.deepEqual(events, []);

        // Active lock is released on destroy().
        doc.pointerLockElement = canvas;
        h.pointerLocked = true;
    } finally {
        bridge.destroy(h);
    }
    assert.equal(doc.pointerLockElement, null);
});

test('coarse-pointer focus sites set inputMode=text and inert=false before focus() on plain and password inputs, and reset when unfocused', async () => {
    const captureFocus = (h, log) => {
        const opacityOf = el => el.style.cssText.match(/opacity:([^;]+)/)?.[1] ?? '';
        for (const [name, el] of [['textarea', h.textarea], ['password', h.password]]) {
            const orig = el.focus.bind(el);
            el.focus = opts => {
                log.push({
                    field: name,
                    inputMode: el.inputMode,
                    inert: el.inert,
                    opacity: opacityOf(el),
                });
                return orig(opts);
            };
        }
    };

    // Site 1: mount startup microtask with an initially focused plain field, then password field.
    for (const [secure, expectedField] of [[false, 'textarea'], [true, 'password']]) {
        const { doc, h } = setup({ coarse: true });
        const log = [];
        try {
            captureFocus(h, log);
            assert.equal(h.textarea.inputMode, 'none');
            assert.equal(h.password.inputMode, 'none');
            assert.equal(h.textarea.inert, true);
            assert.equal(h.password.inert, true);
            // Simulate an autofocused field synced before mount's microtask runs (activeElement is still body).
            bridge.sync(h, 'auto', secure ? '' : 'hi', 0, secure ? 0 : 2, secure ? 0 : 2, secure);
            assert.equal(log.length, 0, 'body activeElement waits for mount microtask');
            await Promise.resolve();
            assert.deepEqual(log, [{ field: expectedField, inputMode: 'text', inert: false, opacity: '0' }]);
            assert.equal(doc.activeElement, secure ? h.password : h.textarea);
        } finally {
            bridge.destroy(h);
        }
    }

    // Site 2: sync() when activeElement === canvas (tap path on iOS Safari), for plain & password fields,
    // plus Site 3: activate(), and reset when no editable field is focused (!key).
    const { doc, canvas, h } = setup({ coarse: true });
    const log = [];
    try {
        captureFocus(h, log);
        await Promise.resolve();
        assert.equal(doc.activeElement, canvas);

        // Plain field via sync() while canvas is active.
        bridge.sync(h, 'plain', 'hello', 0, 5, 5, false);
        assert.deepEqual(log, [{ field: 'textarea', inputMode: 'text', inert: false, opacity: '0' }]);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.password.inert, true);

        // Blur / non-editable focus resets both hidden inputs back to inputMode='none' and inert=true.
        log.length = 0;
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(doc.activeElement, canvas);
        assert.equal(h.textarea.inputMode, 'none');
        assert.equal(h.password.inputMode, 'none');
        assert.equal(h.textarea.inert, true);
        assert.equal(h.password.inert, true);

        // Password field via sync() while canvas is active.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        assert.deepEqual(log, [{ field: 'password', inputMode: 'text', inert: false, opacity: '0' }]);
        assert.equal(doc.activeElement, h.password);
        assert.equal(h.password.value, '', 'password input value stays empty');
        assert.equal(h.textarea.inert, true);

        // Switching directly from password field to plain field via sync() -> activate().
        log.length = 0;
        bridge.sync(h, 'plain', 'abc', 0, 3, 3, false);
        assert.deepEqual(log, [{ field: 'textarea', inputMode: 'text', inert: false, opacity: '0' }]);
        assert.equal(doc.activeElement, h.textarea);

        // Site 3: direct activate() from an unfocused body element.
        log.length = 0;
        bridge.sync(h, '', '', 0, 0, 0, false);
        doc.activeElement = doc.body;
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        assert.equal(log.length, 0);
        bridge.activate(h);
        assert.deepEqual(log, [{ field: 'password', inputMode: 'text', inert: false, opacity: '0' }]);
        assert.equal(doc.activeElement, h.password);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y mirrors unfocused textboxes, forwards click/focus to a11y_press, and focusA11y syncs textarea/password with zero duplicate proxies', () => {
    const { events, h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'textbox', p: '#0/name', r: [16, 16, 240, 32], o: 'textbox', t: 'Name', v: 'Ada', rq: true, ph: 'Your name' },
            { k: 'textbox', p: '#0/reason', r: [16, 56, 240, 72], o: 'textbox', t: 'Reason', v: 'Line 1\nLine 2', ml: true, ph: 'Explain why' },
            { k: 'textbox', p: '#0/pw', r: [16, 136, 240, 32], o: 'textbox', t: 'Password', rq: true, ph: 'Enter password' },
            { k: 'textbox', p: '#0/ro', r: [16, 176, 240, 32], o: 'textbox', t: 'Token', v: 'fixed', ro: true },
            { k: 'textbox', p: '#0/dis', r: [16, 216, 240, 32], o: 'textbox', t: 'Locked', v: 'nope', dis: true },
            { k: 'textbox', p: '#0/bad', r: [16, 256, 240, 32], o: 'textbox', t: 'Email', v: 'bad@', inv: true },
        ]));

        const name = h.a11yNodes.get('div:#0/name');
        assert.equal(name.getAttribute('role'), 'textbox');
        assert.equal(name.getAttribute('aria-label'), 'Name');
        assert.equal(name.getAttribute('aria-required'), 'true');
        assert.equal(name.getAttribute('aria-placeholder'), 'Your name');
        assert.equal(name.getAttribute('aria-multiline'), null);
        assert.equal(name.textContent, 'Ada');

        const reason = h.a11yNodes.get('div:#0/reason');
        assert.equal(reason.getAttribute('aria-multiline'), 'true');
        assert.equal(reason.textContent, 'Line 1\nLine 2');

        const pw = h.a11yNodes.get('div:#0/pw');
        assert.equal(pw.getAttribute('role'), 'textbox');
        assert.equal(pw.getAttribute('aria-label'), 'Password');
        assert.equal(pw.textContent, '', 'password mirror node carries no secret value');

        assert.equal(h.a11yNodes.get('div:#0/ro').getAttribute('aria-readonly'), 'true');
        assert.equal(h.a11yNodes.get('div:#0/dis').getAttribute('aria-disabled'), 'true');
        assert.equal(h.a11yNodes.get('div:#0/bad').getAttribute('aria-invalid'), 'true');

        // Click and focus on an enabled mirror textbox send a11y_press; disabled ignores both.
        name.dispatchEvent({ type: 'click', preventDefault() {} });
        reason.dispatchEvent({ type: 'focus' });
        const dis = h.a11yNodes.get('div:#0/dis');
        dis.dispatchEvent({ type: 'click', preventDefault() {} });
        dis.dispatchEvent({ type: 'focus' });
        assert.deepEqual(events, [
            { kind: 'a11y_press', path: '#0/name' },
            { kind: 'a11y_press', path: '#0/reason' },
        ]);

        // Focusing multiline Reason syncs aria-label + aria-multiline onto h.textarea and clears both focus proxies.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Reason', ml: true, ph: 'Explain why', inv: true }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Reason');
        assert.equal(h.textarea.getAttribute('aria-multiline'), 'true');
        assert.equal(h.textarea.getAttribute('aria-placeholder'), 'Explain why');
        assert.equal(h.textarea.getAttribute('aria-invalid'), 'true');
        assert.equal(h.canvas.getAttribute('aria-activedescendant'), null);
        for (const p of h.focusProxies) {
            assert.equal(p.getAttribute('role'), null, 'canvas focus proxies hold no duplicate textbox role');
            assert.equal(p.getAttribute('aria-label'), null);
        }

        // Focusing password field syncs aria-label + states onto h.password and resets h.textarea.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Password', sec: true, rq: true, ph: 'Enter password' }));
        assert.equal(h.password.getAttribute('aria-label'), 'Password');
        assert.equal(h.password.getAttribute('aria-required'), 'true');
        assert.equal(h.password.getAttribute('aria-placeholder'), 'Enter password');
        assert.equal(h.password.value, '');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.textarea.getAttribute('aria-multiline'), null);
        for (const p of h.focusProxies) {
            assert.equal(p.getAttribute('role'), null);
        }

        // Clearing focus resets both hidden fields cleanly.
        bridge.focusA11y(h, '');
        assert.equal(h.password.getAttribute('aria-label'), 'Password input');
        assert.equal(h.password.getAttribute('aria-required'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncVisualViewport shifts covered focused fields above the keyboard without blurring or resizing, and clears on retract or blur', () => {
    const { doc, body, canvas, h } = setup({ coarsePointer: true });
    const cpu = doc.createElement('canvas');
    cpu.setAttribute('data-rune-cpu', '');
    body.insertBefore(cpu, canvas);
    try {
        // Focus password field at mid-screen (y=260..284), already visible above h=362.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        bridge.syncCaret(h, 24, 260, 2, 24);
        assert.equal(doc.activeElement, h.password);
        assert.equal(h.password.inert, false);
        assert.equal(h.password.inputMode, 'text');

        bridge.syncVisualViewport(h, 0, 389, 699);
        bridge.syncVisualViewport(h, 0, 362, 699);
        assert.equal(doc.activeElement, h.password, 'visualViewport shrink must not blur focused password input');
        assert.equal(h.password.inert, false);
        assert.equal(h.password.inputMode, 'text');
        assert.equal(canvas.style.transform || '', '', 'already-visible field needs no canvas shift');
        assert.equal(cpu.style.transform || '', '');
        assert.equal(h.a11y.style.transform || '', '');

        // Move focus to a lower plain field (y=520..544) covered by the keyboard (visBottom=362).
        bridge.sync(h, 'bottom', 'hi', 0, 2, 2, false);
        bridge.syncCaret(h, 24, 520, 2, 24);
        assert.equal(doc.activeElement, h.textarea);
        // shift = min(544 + 16 - 362, 520 - 16, 699 - 362) = 198
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');
        assert.equal(cpu.style.transform, 'translate3d(0, -198px, 0)');
        assert.equal(h.a11y.style.transform, 'translate3d(0, -198px, 0)');
        assert.equal(h.textarea.style.top, '322px', 'hidden input tracks visual shifted caret position');

        // Keyboard retracts back to full layout height: transform clears cleanly while keeping focus.
        bridge.syncVisualViewport(h, 0, 699, 699);
        assert.equal(canvas.style.transform, '');
        assert.equal(cpu.style.transform, '');
        assert.equal(h.a11y.style.transform, '');
        assert.equal(h.textarea.style.top, '520px');
        assert.equal(doc.activeElement, h.textarea);

        // Re-open keyboard and blur: clearing focus resets transform immediately.
        bridge.syncVisualViewport(h, 0, 362, 699);
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(canvas.style.transform, '');
        assert.equal(cpu.style.transform, '');
        assert.equal(h.a11y.style.transform, '');
        assert.equal(h.textarea.inert, true);
        assert.equal(h.password.inert, true);
    } finally {
        bridge.destroy(h);
        cpu.remove();
    }

    // Embedded and document (page) modes must never overwrite canvas transform.
    for (const opts of [{ embedded: true }, { page: true }]) {
        const ctx = setup(opts);
        try {
            bridge.sync(ctx.h, 'f', 'abc', 0, 3, 3, false);
            bridge.syncCaret(ctx.h, 24, 520, 2, 24);
            bridge.syncVisualViewport(ctx.h, 0, 362, 699);
            assert.equal(ctx.canvas.style.transform || '', '');
        } finally {
            bridge.destroy(ctx.h);
        }
    }
});

test('syncVisualViewport with appHandlesKeyboard keeps translateY=0 across offsetTop and resets window.scrollY drift safely', () => {
    const { doc, win, body, canvas, h } = setup({ coarsePointer: true });
    const cpu = doc.createElement('canvas');
    cpu.setAttribute('data-rune-cpu', '');
    body.insertBefore(cpu, canvas);
    const scrollCalls = [];
    let nestedScroll = false;
    win.scrollY = 0;
    win.scrollTo = (x, y) => {
        scrollCalls.push([x, y]);
        // Simulate a browser dispatching a synchronous scroll event while scrollY is still non-zero:
        // the re-entrancy guard must prevent a scroll-event loop.
        if (nestedScroll) {
            win.dispatchEvent({ type: 'scroll' });
        }
        win.scrollY = y;
    };
    try {
        // Focus bottom field covered by keyboard.
        bridge.sync(h, 'composer', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        bridge.syncCaret(h, 24, 520, 2, 24);

        // Legacy mode (appHandlesKeyboard = false) shifts canvas upward and ignores window scroll.
        win.scrollY = 44;
        win.dispatchEvent({ type: 'scroll' });
        bridge.syncVisualViewport(h, 0, 362, 699, false);
        assert.equal(h.keyboardShiftY, 198);
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');
        assert.equal(scrollCalls.length, 0);

        // Switching to appHandlesKeyboard = true clears upward keyboardShiftY immediately,
        // keeps translateY = 0, and resets iOS accessory-bar window.scrollY drift.
        bridge.syncVisualViewport(h, 0, 362, 699, true);
        assert.equal(h.keyboardShiftY, 0);
        assert.equal(canvas.style.transform, '');
        assert.equal(cpu.style.transform, '');
        assert.equal(h.a11y.style.transform, '');
        assert.equal(h.textarea.style.top, '520px');
        assert.deepEqual(scrollCalls, [[0, 0]]);
        assert.equal(win.scrollY, 0);

        // Sub-pixel scrollY noise (<= 0.5px) is ignored by the deadband.
        scrollCalls.length = 0;
        win.scrollY = 0.4;
        win.dispatchEvent({ type: 'scroll' });
        bridge.syncVisualViewport(h, 0, 362, 699, true);
        assert.deepEqual(scrollCalls, []);

        // Scroll-only Safari drift (window scroll event without visualViewport resize) resets via
        // window.scrollTo(0, 0), and synchronous nested scroll events do not loop.
        nestedScroll = true;
        win.scrollY = 24;
        win.dispatchEvent({ type: 'scroll' });
        assert.deepEqual(scrollCalls, [[0, 0]]);
        assert.equal(win.scrollY, 0);
        nestedScroll = false;

        // Even with Safari visualViewport.offsetTop = 24, appHandlesKeyboard keeps translateY = 0
        // so the canvas stays 1:1 with Cx::visible_viewport(), Cx::keyboard_inset(), and El::anchored.
        bridge.syncVisualViewport(h, 24, 386, 699, true);
        assert.equal(h.keyboardShiftY, 0);
        assert.equal(canvas.style.transform, '');
        assert.equal(cpu.style.transform, '');
        assert.equal(h.a11y.style.transform, '');
        assert.equal(h.textarea.style.top, '520px');
    } finally {
        bridge.destroy(h);
        cpu.remove();
    }

    // Embedded and page modes never reset window.scrollY or overwrite canvas transform.
    for (const opts of [{ embedded: true }, { page: true }]) {
        const ctx = setup(opts);
        const calls = [];
        ctx.win.scrollY = 120;
        ctx.win.scrollTo = (x, y) => calls.push([x, y]);
        try {
            bridge.sync(ctx.h, 'f', 'abc', 0, 3, 3, false);
            bridge.syncCaret(ctx.h, 24, 520, 2, 24);
            bridge.syncVisualViewport(ctx.h, 24, 386, 699, true);
            ctx.win.dispatchEvent({ type: 'scroll' });
            assert.equal(ctx.canvas.style.transform || '', '');
            assert.deepEqual(calls, []);
        } finally {
            bridge.destroy(ctx.h);
        }
    }
});

test('iOS flick-down realigns stuck visualViewport pan with focus retained, defers active touch, catches delayed UIKeyboardDidHide in bounded 3-shot settle, and skips pinch-zoom/clickThrough/embedded/page', async () => {
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;

    let now = 0;
    let nextId = 1;
    const rafs = new Map();
    const timers = new Map();
    const makeFakeClock = () => {
        now = 0;
        rafs.clear();
        timers.clear();
        Object.defineProperty(globalThis, 'requestAnimationFrame', {
            value: fn => {
                const id = nextId++;
                rafs.set(id, { at: now + 16, fn });
                return id;
            },
            configurable: true,
        });
        Object.defineProperty(globalThis, 'cancelAnimationFrame', {
            value: id => { rafs.delete(id); },
            configurable: true,
        });
        globalThis.setTimeout = (fn, ms = 0) => {
            const id = nextId++;
            timers.set(id, { at: now + Math.max(0, ms), delay: ms, fn });
            return id;
        };
        globalThis.clearTimeout = id => { timers.delete(id); };
    };
    const flushNextRaf = () => {
        const entry = [...rafs.entries()][0];
        if (!entry) return false;
        const [id, item] = entry;
        rafs.delete(id);
        now = Math.max(now, item.at);
        item.fn(now);
        return true;
    };
    const flushNextTimer = () => {
        const sorted = [...timers.entries()].sort((a, b) => a[1].at - b[1].at);
        if (!sorted.length) return null;
        const [id, item] = sorted[0];
        timers.delete(id);
        now = Math.max(now, item.at);
        item.fn();
        return item.delay;
    };

    try {
        makeFakeClock();

        // 1. iOS flick-down with focus retained (win.scrollY === 0, offsetTop === 294, height: 362 -> 699).
        coarsePointer = true;
        const { doc, win, body } = installDom({ platform: 'iPhone' });
        globalThis.innerWidth = 390;
        globalThis.innerHeight = 699;
        win.innerHeight = 699;
        win.scrollX = 0;
        win.scrollY = 0;
        const vv = Object.assign(new FakeNode('visualViewport'), {
            offsetLeft: 0,
            offsetTop: 294,
            width: 390,
            height: 362,
            scale: 1,
        });
        win.visualViewport = vv;
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const h = bridge.mount(canvas, () => {}, false, false, false);
        await Promise.resolve();
        assert.equal(vv.listeners.get('resize')?.length, 1);
        assert.equal(vv.listeners.get('scroll')?.length, 1);

        let scrollCalls = 0;
        let unlockedAt = 0;
        win.scrollTo = (x, y) => {
            scrollCalls++;
            if (now >= unlockedAt) {
                win.scrollX = x;
                win.scrollY = y;
                vv.offsetLeft = 0;
                vv.offsetTop = 0;
            }
        };

        // Focus composer and open keyboard (height = 362, offsetTop = 294): keyboard is open, so no reset.
        bridge.sync(h, 'composer', 'draft', 0, 5, 5, false);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea);
        bridge.syncVisualViewport(h, 294, 656, 699, true, false);
        vv.dispatchEvent({ type: 'resize' });
        assert.equal(scrollCalls, 0, 'open keyboard pan must not trigger scrollTo');
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // Keyboard flicked down synchronously while focus stays on textarea: snaps immediately with 0 timers.
        vv.height = 699;
        bridge.syncVisualViewport(h, 294, 699, 699, true, true);
        assert.equal(scrollCalls, 1, 'stuck closed-keyboard pan must call window.scrollTo(0, 0)');
        assert.equal(vv.offsetTop, 0);
        assert.equal(doc.activeElement, h.textarea, 'focus stays retained on composer');
        assert.equal(rafs.size, 0, 'synchronous realignment schedules 0 rAFs');
        assert.equal(timers.size, 0, 'synchronous realignment schedules 0 timers');

        // Aligned visualViewport events schedule 0 rAFs and 0 timers.
        vv.dispatchEvent({ type: 'scroll' });
        assert.equal(scrollCalls, 1);
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // 2. Active-touch deferral + delayed UIKeyboardDidHide unlock at t = 250 ms caught by 350 ms shot.
        scrollCalls = 0;
        now = 0;
        unlockedAt = 250;
        vv.offsetTop = 294;
        vv.height = 362;
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerId: 7, pointerType: 'touch', button: 0 });
        vv.height = 699;
        vv.dispatchEvent({ type: 'resize' });
        bridge.syncVisualViewport(h, 294, 699, 699, true, true);
        assert.equal(scrollCalls, 0, 'active touch must defer scrollTo(0, 0)');
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // Lifting the finger at t = 0 fires immediate attempt (still locked -> schedules rAF shot).
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerId: 7, pointerType: 'touch', button: 0 });
        assert.equal(scrollCalls, 1, 'touch release attempts immediate realignment');
        assert.equal(vv.offsetTop, 294, 'still locked before UIKeyboardDidHide');
        assert.equal(rafs.size, 1, 'schedules shot 1 (rAF)');
        assert.equal(timers.size, 0);

        // Shot 1 (rAF at t = 16 ms): still locked (< 250 ms) -> schedules 120 ms timer.
        assert.equal(flushNextRaf(), true);
        assert.equal(scrollCalls, 2);
        assert.equal(vv.offsetTop, 294);
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 1);

        // Shot 2 (120 ms timer at t = 136 ms): still locked (< 250 ms) -> schedules 350 ms timer.
        assert.equal(flushNextTimer(), 120);
        assert.equal(scrollCalls, 3);
        assert.equal(vv.offsetTop, 294);
        assert.equal(timers.size, 1);

        // Shot 3 (350 ms timer at t = 486 ms >= 250 ms unlock): realigns and schedules 0 further timers.
        assert.equal(flushNextTimer(), 350);
        assert.equal(scrollCalls, 4);
        assert.equal(vv.offsetTop, 0);
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0, '0 further timers after 350 ms shot aligns');

        // 3. Hidden-field blur in checkFieldBlur triggers resetAppScrollDrift.
        scrollCalls = 0;
        unlockedAt = 0;
        vv.offsetTop = 180;
        doc.activeElement = body;
        h.textarea.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.equal(scrollCalls, 1, 'hidden-field blur realigns displaced visualViewport');
        assert.equal(vv.offsetTop, 0);

        // 3b. Repeated visualViewport scroll/resize events while a retry is pending or after exhaustion
        // execute strictly 1 immediate + 3 retry scrollTo(0, 0) calls per displacement episode, and do not
        // restart until a new alignment/keyboard-open/pinch-zoom/interaction episode resets exhaustion.
        scrollCalls = 0;
        now = 0;
        unlockedAt = Infinity;
        vv.scale = 1;
        vv.height = 699;
        vv.offsetTop = 294;
        vv.dispatchEvent({ type: 'resize' });
        assert.equal(scrollCalls, 1, 'episode starts with 1 immediate scrollTo(0, 0)');
        assert.equal(rafs.size, 1);
        // Repeated events while rAF is pending must NOT call scrollTo again.
        for (let i = 0; i < 4; i++) {
            vv.dispatchEvent({ type: 'scroll' });
            vv.dispatchEvent({ type: 'resize' });
        }
        assert.equal(scrollCalls, 1, 'pending rAF suppresses duplicate scrollTo calls on viewport bursts');
        assert.equal(rafs.size, 1);
        assert.equal(timers.size, 0);

        // Shot 1 (rAF): call #2 -> schedules 120 ms timer; bursts while timer pending do not call scrollTo.
        assert.equal(flushNextRaf(), true);
        assert.equal(scrollCalls, 2);
        assert.equal(timers.size, 1);
        vv.dispatchEvent({ type: 'scroll' });
        vv.dispatchEvent({ type: 'resize' });
        assert.equal(scrollCalls, 2, 'pending 120 ms timer suppresses duplicate scrollTo calls');

        // Shot 2 (120 ms): call #3 -> schedules 350 ms timer; bursts while timer pending do not call scrollTo.
        assert.equal(flushNextTimer(), 120);
        assert.equal(scrollCalls, 3);
        assert.equal(timers.size, 1);
        vv.dispatchEvent({ type: 'scroll' });
        bridge.syncVisualViewport(h, 294, 699, 699, true, true);
        assert.equal(scrollCalls, 3, 'pending 350 ms timer suppresses duplicate scrollTo calls');

        // Shot 3 (350 ms): call #4 -> latches exhaustion with 0 further timers.
        assert.equal(flushNextTimer(), 350);
        assert.equal(scrollCalls, 4, 'bounded episode runs strictly 1 immediate + 3 retries');
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // Further repeated viewport events after exhaustion must NOT restart another sequence.
        for (let i = 0; i < 5; i++) {
            vv.dispatchEvent({ type: 'scroll' });
            vv.dispatchEvent({ type: 'resize' });
            bridge.syncVisualViewport(h, 294, 699, 699, true, true);
        }
        assert.equal(scrollCalls, 4, 'exhausted episode must not restart on repeated viewport events');
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // Opening the keyboard clears exhaustion so a subsequent close starts a fresh episode.
        vv.height = 362;
        vv.dispatchEvent({ type: 'resize' });
        unlockedAt = 0;
        vv.height = 699;
        vv.dispatchEvent({ type: 'resize' });
        assert.equal(scrollCalls, 5, 'keyboard open/close starts a fresh realignment episode');
        assert.equal(vv.offsetTop, 0);
        assert.equal(rafs.size, 0);
        assert.equal(timers.size, 0);

        // 3c. Non-touch (mouse & pen) presses outside bridge-owned targets defer realignment until pointerup.
        for (const [pointerType, pointerId] of [['mouse', 11], ['pen', 12]]) {
            scrollCalls = 0;
            unlockedAt = 0;
            vv.scale = 1;
            vv.height = 699;
            vv.offsetTop = 210;
            win.dispatchEvent({ type: 'pointerdown', target: body, pointerId, pointerType, button: 0 });
            vv.dispatchEvent({ type: 'resize' });
            vv.dispatchEvent({ type: 'scroll' });
            bridge.syncVisualViewport(h, 210, 699, 699, true, true);
            assert.equal(scrollCalls, 0, `active ${pointerType} press outside canvas must defer scrollTo(0, 0)`);
            assert.equal(rafs.size, 0);
            assert.equal(timers.size, 0);
            win.dispatchEvent({ type: 'pointerup', target: body, pointerId, pointerType, button: 0 });
            assert.equal(scrollCalls, 1, `${pointerType} pointerup outside canvas triggers deferred realignment`);
            assert.equal(vv.offsetTop, 0);
            assert.equal(rafs.size, 0);
            assert.equal(timers.size, 0);
        }

        // 4. Pinch-zoom (scale = 2) never calls scrollTo(0, 0) and cancels any pending settle timer.
        scrollCalls = 0;
        unlockedAt = Infinity;
        vv.scale = 1;
        vv.offsetTop = 294;
        vv.dispatchEvent({ type: 'scroll' });
        assert.equal(scrollCalls, 1);
        assert.equal(rafs.size, 1);
        vv.scale = 2;
        vv.dispatchEvent({ type: 'resize' });
        assert.equal(rafs.size, 0, 'pinch-zoom cancels pending realign rAF');
        assert.equal(timers.size, 0);
        assert.equal(scrollCalls, 1, 'pinch-zoom must never call scrollTo(0, 0)');
        vv.dispatchEvent({ type: 'scroll' });
        assert.equal(scrollCalls, 1);

        // 5. destroy(h) cancels pending realign timers and removes visualViewport listeners.
        vv.scale = 1;
        vv.offsetTop = 294;
        vv.dispatchEvent({ type: 'scroll' });
        assert.equal(rafs.size, 1);
        bridge.destroy(h);
        assert.equal(rafs.size, 0, 'destroy cancels pending realign rAF');
        assert.equal(timers.size, 0, 'destroy cancels pending realign timer');
        assert.equal(vv.listeners.get('resize')?.length ?? 0, 0, 'destroy removes visualViewport resize listener');
        assert.equal(vv.listeners.get('scroll')?.length ?? 0, 0, 'destroy removes visualViewport scroll listener');

        // 6. clickThroughEmpty, embedded, and page modes never call scrollTo(0, 0).
        for (const [label, args] of [
            ['clickThroughEmpty', [false, false, false, 'data-testid', false, true]],
            ['embedded', [true, false, false, 'data-testid', false, false]],
            ['page', [false, false, true, 'data-testid', false, false]],
        ]) {
            const dom = installDom({ platform: 'iPhone' });
            globalThis.innerHeight = 699;
            dom.win.innerHeight = 699;
            dom.win.scrollY = 0;
            const modeVv = Object.assign(new FakeNode('visualViewport'), {
                offsetLeft: 0,
                offsetTop: 294,
                width: 390,
                height: 699,
                scale: 1,
            });
            dom.win.visualViewport = modeVv;
            let modeCalls = 0;
            dom.win.scrollTo = () => { modeCalls++; };
            const modeCanvas = dom.doc.createElement('canvas');
            dom.body.append(modeCanvas);
            const mh = bridge.mount(modeCanvas, () => {}, ...args);
            try {
                bridge.syncVisualViewport(mh, 294, 699, 699, true, true);
                modeVv.dispatchEvent({ type: 'resize' });
                modeVv.dispatchEvent({ type: 'scroll' });
                assert.equal(modeCalls, 0, `${label} mode must never call scrollTo(0, 0)`);
                assert.equal(rafs.size, 0);
                assert.equal(timers.size, 0);
            } finally {
                bridge.destroy(mh);
            }
        }
    } finally {
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
    }
});

test('external hidden-input blur reports field_blur, ignores window/menu/sync blurs, and activate refocuses already-focused input', async () => {
    const { doc, body, canvas, win, events, h } = setup({ coarse: true });
    let focusedDoc = true;
    doc.hasFocus = () => focusedDoc;
    const focusCalls = [];
    for (const [name, el] of [['textarea', h.textarea], ['password', h.password]]) {
        const orig = el.focus.bind(el);
        el.focus = opts => {
            focusCalls.push({ name, wasActive: doc.activeElement === el, inputMode: el.inputMode, inert: el.inert });
            return orig(opts);
        };
    }
    try {
        await Promise.resolve();
        // 1. Focus password field, then blur externally to body (iOS keyboard dismissal with no pointer event).
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.password);
        events.length = 0;

        doc.activeElement = body;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);

        // Rust answers with sync(h, '', ...) -> clears key and sets inert without stealing focus to canvas.
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(doc.activeElement, body);
        assert.equal(h.password.inert, true);
        assert.equal(h.password.inputMode, 'none');

        // 2. External blur to canvas (Lyzev trace: focusout next=BODY, focusin <CANVAS>) emits field_blur,
        // and a non-gesture sync() before the microtask must not silently reclaim focus from canvas.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        focusCalls.length = 0;

        canvas.focus();
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        assert.equal(doc.activeElement, canvas, 'sync must not reclaim focus while an external blur is pending');
        assert.equal(focusCalls.length, 0);
        await Promise.resolve();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 3. Re-tapping an already-focused field still invokes focus() inside activate() so WebKit runs elementDidRefocus.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.password);
        focusCalls.length = 0;
        bridge.activate(h);
        assert.deepEqual(focusCalls, [{ name: 'password', wasActive: true, inputMode: 'text', inert: false }]);

        // 4. Window blur (!document.hasFocus()) does NOT emit field_blur (handled by window_focus).
        events.length = 0;
        focusedDoc = false;
        doc.activeElement = body;
        h.password.dispatchEvent({ type: 'blur' });
        win.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(events, []);
        focusedDoc = true;

        // 5. Internal sync() clearing focus or switching fields does NOT emit field_blur.
        bridge.activate(h);
        events.length = 0;
        bridge.sync(h, 'plain', 'hi', 0, 2, 2, false);
        bridge.sync(h, '', '', 0, 0, 0, false);
        await Promise.resolve();
        assert.deepEqual(events, []);

        // 6. Blur during an active touch defers until pointerup: activate() suppresses it, otherwise it emits field_blur.
        bridge.sync(h, 'plain', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        events.length = 0;
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 7, timeStamp: 10 });
        canvas.focus();
        await Promise.resolve();
        assert.deepEqual(events, [], 'blur held while touch is down');
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 7, timeStamp: 20 });
        bridge.activate(h);
        await Promise.resolve();
        assert.deepEqual(events, [], 'activate() inside pointerup cancels deferred field_blur');

        // Touch cancelled without activate() flushes the deferred field_blur.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 8, timeStamp: 30 });
        canvas.focus();
        win.dispatchEvent({ type: 'pointercancel', target: canvas, pointerType: 'touch', pointerId: 8, timeStamp: 40 });
        await Promise.resolve();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'plain' }]);

        // 7. Holding keyboard shift across pointerdown -> pointerup for mouse, pen, and touch.
        for (const [pointerType, pid] of [['mouse', 11], ['pen', 12], ['touch', 13]]) {
            bridge.sync(h, 'bottom', 'hi', 0, 2, 2, false);
            bridge.activate(h);
            bridge.syncCaret(h, 24, 520, 2, 24);
            bridge.syncVisualViewport(h, 0, 362, 699);
            assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');

            // pointerdown blurs the field in Rune -> sync(h, '', ...) runs while pointer is held.
            win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType, pointerId: pid, timeStamp: 50 });
            bridge.sync(h, '', '', 0, 0, 0, false);
            assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)', `${pointerType}: transform stays held until pointerup`);

            // Window bubble pointerup clears transform after target-phase canvas pointerup has finished.
            win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType, pointerId: pid, timeStamp: 60 });
            assert.equal(canvas.style.transform, '', `${pointerType}: transform clears after pointerup`);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('next-frame focus reconciliation clears stale caret across transient window blur, delayed activeElement, visualViewport retract, and visibility return with zero idle rAFs', async () => {
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancel = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const rafQueue = [];
    let nextRafId = 1;
    let rafScheduled = 0;
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        configurable: true,
        value: cb => {
            rafScheduled += 1;
            const id = nextRafId++;
            rafQueue.push({ id, cb });
            return id;
        },
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        configurable: true,
        value: id => {
            const idx = rafQueue.findIndex(item => item.id === id);
            if (idx >= 0) rafQueue.splice(idx, 1);
        },
    });
    const flushRaf = () => {
        const batch = rafQueue.splice(0, rafQueue.length);
        for (const item of batch) item.cb(0);
    };

    const { doc, body, win, events, h } = setup({ coarse: true });
    let focusedDoc = true;
    doc.hasFocus = () => focusedDoc;
    try {
        await Promise.resolve();

        // 1. Transient window blur + field blur -> window focus with activeElement === body.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        focusedDoc = false;
        doc.activeElement = body;
        h.password.dispatchEvent({ type: 'blur' });
        win.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(events, [], 'window blur alone does not emit field_blur');
        focusedDoc = true;
        win.dispatchEvent({ type: 'focus' });
        flushRaf();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 2. blur fires while document.activeElement briefly still reports h.password, then settles to body before rAF.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(events, [], 'microtask defers when activeElement is still h.password');
        doc.activeElement = body;
        flushRaf();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 3. visualViewport retracts to 699 after a suppressed blur left activeElement === body.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        bridge.syncVisualViewport(h, 0, 362, 699);
        focusedDoc = false;
        doc.activeElement = body;
        h.password.dispatchEvent({ type: 'blur' });
        win.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        focusedDoc = true;
        bridge.syncVisualViewport(h, 0, 699, 699);
        flushRaf();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 4. visibilitychange returning from hidden when DOM focus left h.password.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        doc.hidden = true;
        doc.dispatchEvent({ type: 'visibilitychange' });
        doc.activeElement = body;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(events, []);
        doc.hidden = false;
        doc.dispatchEvent({ type: 'visibilitychange' });
        flushRaf();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 5. No blur (DOM input stays active across keyboard open/retract) keeps focus and schedules 0 rAFs.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        const rafBefore = rafScheduled;
        bridge.syncVisualViewport(h, 0, 362, 699);
        bridge.syncVisualViewport(h, 0, 699, 699);
        assert.equal(rafScheduled, rafBefore, 'focused input across visualViewport resize schedules zero rAFs');
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancel) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancel);
        else delete globalThis.cancelAnimationFrame;
    }
});

test('rapid mouse clicks reusing pointerId=1 cancel stale pointer-end fallback timer so second press keeps keyboard shift', () => {
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const timers = new Map();
    let nextTimer = 1;
    Object.defineProperty(globalThis, 'setTimeout', {
        configurable: true,
        value: (fn, _ms) => {
            const id = nextTimer++;
            timers.set(id, fn);
            return id;
        },
    });
    Object.defineProperty(globalThis, 'clearTimeout', {
        configurable: true,
        value: id => { timers.delete(id); },
    });
    const flushTimers = () => {
        const batch = [...timers.entries()];
        timers.clear();
        for (const [, fn] of batch) fn();
    };

    const { canvas, win, h } = setup({ coarse: true });
    try {
        // Press 1 (mouse pointerId=1): focus bottom field, shift up, click and release.
        bridge.sync(h, 'bottom', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        bridge.syncCaret(h, 24, 520, 2, 24);
        bridge.syncVisualViewport(h, 0, 362, 699);
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');

        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', pointerId: 1, timeStamp: 10 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', pointerId: 1, timeStamp: 20 });

        // Press 2 (same mouse pointerId=1) starts BEFORE Press 1's fallback setTimeout(0) has fired.
        // Press 2 blurs the bottom field on pointerdown -> sync('', ...) runs while pointer is held.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', pointerId: 1, timeStamp: 25 });
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');

        // Stale timer from Press 1 fires mid-Press 2: must NOT delete Press 2's pid=1 or drop shift!
        flushTimers();
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)', 'stale timer from first press must not drop keyboard shift during second press');

        // Press 2 releases: transform now clears cleanly.
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', pointerId: 1, timeStamp: 35 });
        assert.equal(canvas.style.transform, '');
    } finally {
        bridge.destroy(h);
        Object.defineProperty(globalThis, 'setTimeout', { configurable: true, value: origSetTimeout });
        Object.defineProperty(globalThis, 'clearTimeout', { configurable: true, value: origClearTimeout });
    }
});

test('blur/focusout with activeElement lagging past first rAF still reconciles on trailing check, and a new focus cancels it', async () => {
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancel = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const rafQueue = [];
    const timers = new Map();
    let nextId = 1;
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        configurable: true,
        value: cb => { const id = nextId++; rafQueue.push({ id, cb }); return id; },
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        configurable: true,
        value: id => { const i = rafQueue.findIndex(x => x.id === id); if (i >= 0) rafQueue.splice(i, 1); },
    });
    Object.defineProperty(globalThis, 'setTimeout', {
        configurable: true,
        value: (fn, _ms) => { const id = nextId++; timers.set(id, fn); return id; },
    });
    Object.defineProperty(globalThis, 'clearTimeout', {
        configurable: true,
        value: id => { timers.delete(id); },
    });
    const flushRaf = () => { for (const x of rafQueue.splice(0)) x.cb(0); };
    const flushTimers = () => { const batch = [...timers.entries()]; timers.clear(); for (const [, fn] of batch) fn(); };

    const { doc, body, events, h } = setup({ coarse: true });
    doc.hasFocus = () => true;
    try {
        await Promise.resolve();
        // 1. blur/focusout fires while activeElement lags past the first rAF, then settles to body.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        h.password.dispatchEvent({ type: 'blur' });
        h.password.dispatchEvent({ type: 'focusout' });
        await Promise.resolve();
        flushRaf(); // rAF1 fires while activeElement is still h.password (e.g. 16.6ms < 20ms lag)
        assert.deepEqual(events, []);
        doc.activeElement = body; // activeElement settles after rAF1
        flushTimers();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }]);
        bridge.sync(h, '', '', 0, 0, 0, false);

        // 2. If a new focus/activate arrives before the trailing check fires, the stale check is cancelled.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        flushRaf();
        bridge.activate(h);
        flushTimers();
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancel) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancel);
        else delete globalThis.cancelAnimationFrame;
        Object.defineProperty(globalThis, 'setTimeout', { configurable: true, value: origSetTimeout });
        Object.defineProperty(globalThis, 'clearTimeout', { configurable: true, value: origClearTimeout });
    }
});

test('delayed activeElement settle at 60ms, 500ms, 2s, and 5s+input reconciles with zero idle timers and preserves protected focus', async () => {
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancel = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    let now = 0;
    let nextId = 1;
    const scheduled = new Map();
    const scheduleAt = (fn, delay) => {
        const id = nextId++;
        scheduled.set(id, { at: now + Math.max(0, delay || 0), fn });
        return id;
    };
    const cancelId = id => { scheduled.delete(id); };
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        configurable: true,
        value: cb => scheduleAt(() => cb(now), 16),
    });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', {
        configurable: true,
        value: cancelId,
    });
    Object.defineProperty(globalThis, 'setTimeout', {
        configurable: true,
        value: (fn, ms) => scheduleAt(fn, ms),
    });
    Object.defineProperty(globalThis, 'clearTimeout', {
        configurable: true,
        value: cancelId,
    });
    const advanceTo = async targetMs => {
        while (true) {
            let earliest = null;
            for (const [id, entry] of scheduled) {
                if (entry.at <= targetMs && (!earliest || entry.at < earliest.at || (entry.at === earliest.at && id < earliest.id))) {
                    earliest = { id, at: entry.at, fn: entry.fn };
                }
            }
            if (!earliest) break;
            scheduled.delete(earliest.id);
            now = earliest.at;
            earliest.fn();
            await Promise.resolve();
        }
        now = Math.max(now, targetMs);
    };

    const { doc, win, body, canvas, events, h } = setup({ coarse: true });
    doc.hasFocus = () => true;
    try {
        await Promise.resolve();
        // Idle page with no focused field schedules zero timers or rAFs.
        assert.equal(scheduled.size, 0, 'idle unfocused page schedules zero timers');

        // 1. Settle at 60 ms, 500 ms, and 2,000 ms after blur/focusout.
        for (const settleMs of [60, 500, 2000]) {
            bridge.sync(h, 'pw', '', 0, 0, 0, true);
            bridge.activate(h);
            events.length = 0;
            const start = now;
            h.password.dispatchEvent({ type: 'blur' });
            h.password.dispatchEvent({ type: 'focusout' });
            await Promise.resolve();
            // Advance just before settleMs: activeElement is still h.password -> no premature blur.
            await advanceTo(start + settleMs - 1);
            assert.deepEqual(events, [], `no blur before activeElement settles at ${settleMs}ms`);
            // activeElement settles to body at settleMs.
            await advanceTo(start + settleMs);
            doc.activeElement = body;
            // Reconciles within bounded back-off without any extra user event.
            await advanceTo(start + settleMs + 1300);
            assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }], `reconciles settle at ${settleMs}ms`);
            assert.equal(scheduled.size, 0, `no lingering timers after ${settleMs}ms reconcile`);
            bridge.sync(h, '', '', 0, 0, 0, false);
        }

        // 2. If iOS keeps h.password focused across the entire back-off, it never blurs and stops with 0 timers.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        const keepStart = now;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        await advanceTo(keepStart + 10000);
        assert.deepEqual(events, [], 'keeping h.password as activeElement never emits field_blur');
        assert.equal(scheduled.size, 0, 'bounded back-off stops completely with 0 timers');

        // 3. Settle arbitrarily late (5,000 ms, past the bounded back-off): caught by focusin or next user input.
        doc.activeElement = canvas;
        doc.dispatchEvent({ type: 'focusin', target: canvas });
        await Promise.resolve();
        assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }], 'document focusin catches arbitrarily late focus transfer');
        bridge.sync(h, '', '', 0, 0, 0, false);

        // And when late settle goes to body (no focusin), next user input (keydown / wheel / pointermove) catches it.
        for (const [label, fire] of [
            ['keydown', () => win.dispatchEvent({ type: 'keydown', target: body, key: 'Escape' })],
            ['wheel', () => win.dispatchEvent({ type: 'wheel', target: canvas, deltaY: 10 })],
            ['pointermove', () => win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'mouse', pointerId: 1 })],
        ]) {
            bridge.sync(h, 'pw', '', 0, 0, 0, true);
            bridge.activate(h);
            events.length = 0;
            const lateStart = now;
            h.password.dispatchEvent({ type: 'blur' });
            await Promise.resolve();
            await advanceTo(lateStart + 5000);
            assert.equal(scheduled.size, 0, `back-off stopped before 5s (${label})`);
            assert.deepEqual(events, []);
            doc.activeElement = body;
            fire();
            await Promise.resolve();
            assert.deepEqual(events, [{ kind: 'field_blur', key: 'pw' }], `5s late settle to body caught by ${label}`);
            assert.equal(scheduled.size, 0);
            bridge.sync(h, '', '', 0, 0, 0, false);
        }

        // 4. Protected visualViewport relayout while activeElement stays h.password schedules 0 timers and emits 0 blurs.
        bridge.sync(h, 'pw', '', 0, 0, 0, true);
        bridge.activate(h);
        events.length = 0;
        bridge.syncVisualViewport(h, 0, 362, 699);
        bridge.syncVisualViewport(h, 0, 699, 699);
        await Promise.resolve();
        assert.equal(scheduled.size, 0, 'protected visualViewport resize schedules 0 timers');
        assert.deepEqual(events, []);

        // 5. In-gesture refocus cancels an active back-off immediately with 0 blurs and 0 timers.
        const tapStart = now;
        h.password.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        await advanceTo(tapStart + 60);
        assert.ok(scheduled.size > 0, 'back-off is active before refocus');
        bridge.activate(h);
        assert.equal(scheduled.size, 0, 'activate() cancels active back-off immediately');
        await advanceTo(tapStart + 5000);
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancel) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancel);
        else delete globalThis.cancelAnimationFrame;
        Object.defineProperty(globalThis, 'setTimeout', { configurable: true, value: origSetTimeout });
        Object.defineProperty(globalThis, 'clearTimeout', { configurable: true, value: origClearTimeout });
    }
});

test('syncA11y mirrors ordered lists as <ol> with start attribute and preserves native list markers on <ol>/<li> while keeping <ul> list-style:none', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'ol', p: '#0/ord1', r: [0, 0, 200, 40] },
            { k: 'group', g: 'li', p: '#0/ord1/i0', r: [0, 0, 200, 20], a: 0 },
            { k: 'text', p: '#0/ord1/i0/b0', r: [20, 0, 180, 20], t: 'First', a: 1 },
            { k: 'group', g: 'ol', p: '#0/ord3', r: [0, 50, 200, 40], st: 3 },
            { k: 'group', g: 'li', p: '#0/ord3/i0', r: [0, 50, 200, 20], a: 3 },
            { k: 'text', p: '#0/ord3/i0/b0', r: [20, 50, 180, 20], t: 'Third', a: 4 },
            { k: 'group', g: 'ul', p: '#0/bul', r: [0, 100, 200, 40] },
            { k: 'group', g: 'li', p: '#0/bul/i0', r: [0, 100, 200, 20], a: 6 },
            { k: 'text', p: '#0/bul/i0/b0', r: [20, 100, 180, 20], t: 'Bullet', a: 7 },
        ]));

        const [ol1, ol3, ul] = h.a11y.children;
        assert.equal(ol1.tagName, 'OL');
        assert.equal(ol1.getAttribute('start'), null, 'default start=1 omits start attribute');
        assert.equal(ol1.children[0].tagName, 'LI');
        assert.ok(!ol1.style.cssText.includes('list-style:none'), '<ol> keeps native decimal marker semantics');
        assert.ok(!ol1.children[0].style.cssText.includes('list-style:none'), '<li> inherits list-style from parent list');

        assert.equal(ol3.tagName, 'OL');
        assert.equal(ol3.getAttribute('start'), '3', 'ordered list starting at 3 sets start="3"');
        assert.equal(ol3.children[0].tagName, 'LI');

        assert.equal(ul.tagName, 'UL');
        assert.equal(ul.getAttribute('start'), null);
        assert.ok(ul.style.cssText.includes('list-style:none'), '<ul> keeps list-style:none');

        // Patch start from 3 -> 5 -> cleared (default 1).
        bridge.syncA11y(h, JSON.stringify({ p: 1, u: [{ k: 'group', g: 'ol', p: '#0/ord3', r: [0, 50, 200, 40], st: 5 }] }));
        assert.equal(ol3.getAttribute('start'), '5');
        bridge.syncA11y(h, JSON.stringify({ p: 1, u: [{ k: 'group', g: 'ol', p: '#0/ord3', r: [0, 50, 200, 40] }] }));
        assert.equal(ol3.getAttribute('start'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('same-origin block El::href and relative inline links support native browser link interactions while routing plain clicks through Rune', () => {
    const { win, canvas, events, h } = setup();
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, right: 400, bottom: 300, width: 400, height: 300 });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'link', p: '#0/chat', r: [10, 10, 120, 24], t: 'Chat 123', h: '/chat/123' },
            { k: 'link', p: '#0/ext', r: [10, 40, 120, 24], t: 'External', h: 'https://example.com/docs' },
            {
                k: 'text', p: '#0/msg', r: [10, 80, 300, 24],
                u: [
                    { t: 'See ' },
                    { t: 'thread', h: '/chat/456', p: '#0/msg', i: 0 },
                    { t: ' or ' },
                    { t: '@alice', p: '#0/msg', i: 1 },
                    { t: ' or ' },
                    { t: 'bad', h: 'javascript:alert(1)', p: '#0/msg', i: 2 },
                ],
            },
        ]));

        // 1. Block El::href("/chat/123"): pointer-events:auto, real href, no target="_blank".
        const chat = h.a11yNodes.get('a:#0/chat');
        assert.equal(chat.href, '/chat/123');
        assert.equal(chat.target, undefined);
        assert.match(chat.style.cssText, /pointer-events:auto;/);
        chat.getClientRects = () => [{ left: 10, top: 10, right: 130, bottom: 34, width: 120, height: 24 }];

        // Hovering over canvas coords of a block El::href must NOT arm/disarm it via hoverLink.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 50, clientY: 20 });
        assert.equal(h.hoverLink, null, 'block El::href stays permanently armed without entering hoverLink');
        win.dispatchEvent({ type: 'blur' });
        assert.notEqual(chat.style.pointerEvents, 'none', 'disarmLink must never disable block El::href');

        // Plain unmodified primary click prevents browser navigation and routes through a11y_press.
        events.length = 0;
        let prevented = false;
        chat.dispatchEvent({ type: 'click', button: 0, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(events, [{ kind: 'a11y_press', path: '#0/chat' }]);

        // Middle-click and Cmd/Ctrl/Shift/Alt+click stay with the browser (not prevented, no a11y_press).
        for (const mod of [
            { button: 1 },
            { button: 0, metaKey: true },
            { button: 0, ctrlKey: true },
            { button: 0, shiftKey: true },
            { button: 0, altKey: true },
        ]) {
            events.length = 0;
            prevented = false;
            chat.dispatchEvent({ type: 'click', ...mod, preventDefault() { prevented = true; } });
            assert.equal(prevented, false, `modified/middle click stays native: ${JSON.stringify(mod)}`);
            assert.deepEqual(events, []);
        }

        // External block El::href keeps target="_blank" and lets plain click navigate natively.
        const ext = h.a11yNodes.get('a:#0/ext');
        assert.equal(ext.target, '_blank');
        events.length = 0;
        prevented = false;
        ext.dispatchEvent({ type: 'click', button: 0, preventDefault() { prevented = true; } });
        assert.equal(prevented, false);
        assert.deepEqual(events, []);

        // Promoted drag (> 4px) starting on same-origin block El::href suppresses trailing click (no a11y_press).
        events.length = 0;
        h.a11y.dispatchEvent({ type: 'pointerdown', target: chat, pointerType: 'mouse', pointerId: 4, button: 0, buttons: 1, clientX: 40, clientY: 20 });
        win.dispatchEvent({ type: 'pointermove', target: chat, pointerType: 'mouse', pointerId: 4, button: -1, buttons: 1, clientX: 80, clientY: 20 });
        win.dispatchEvent({ type: 'pointerup', target: chat, pointerType: 'mouse', pointerId: 4, button: 0, buttons: 0, clientX: 80, clientY: 20 });
        prevented = false;
        chat.dispatchEvent({ type: 'click', button: 0, preventDefault() { prevented = true; } });
        assert.equal(prevented, true, 'promoted drag cancels trailing click');
        assert.deepEqual(events.filter(e => e.kind === 'a11y_press'), [], 'promoted drag must not fire a11y_press');

        // 2. Inline relative link "/chat/456" vs opaque action link "@alice" vs unsafe "javascript:".
        const msg = h.a11yNodes.get('p:#0/msg');
        const anchors = msg.children.filter(c => c.tagName === 'A');
        assert.equal(anchors.length, 2, 'unsafe javascript: link collapses to plain text');
        const [relLink, opaqueLink] = anchors;
        assert.equal(relLink.href, '/chat/456');
        assert.equal(relLink.target, undefined);
        assert.equal(opaqueLink.href, '#');
        assert.equal(opaqueLink._opaqueLink, true);

        relLink.getClientRects = () => [{ left: 40, top: 80, right: 100, bottom: 100, width: 60, height: 20 }];
        opaqueLink.getClientRects = () => [{ left: 120, top: 80, right: 170, bottom: 100, width: 50, height: 20 }];

        // Hovering over the opaque action link does NOT arm it.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 140, clientY: 90 });
        assert.equal(h.hoverLink, null, 'opaque non-URL inline link must not be hover-armed');

        // Hovering over the relative inline link arms pointer-events:auto for status bar / middle / right click.
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 60, clientY: 90 });
        assert.equal(h.hoverLink, relLink);
        assert.equal(relLink.style.pointerEvents, 'auto');

        // Unmodified primary click sends a11y_link; Cmd/Ctrl/middle click stays with browser.
        events.length = 0;
        prevented = false;
        relLink.dispatchEvent({ type: 'click', button: 0, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(events, [{ kind: 'a11y_link', path: '#0/msg', link: 0 }]);

        for (const mod of [{ button: 1 }, { button: 0, metaKey: true }, { button: 0, ctrlKey: true }]) {
            events.length = 0;
            prevented = false;
            relLink.dispatchEvent({ type: 'click', ...mod, preventDefault() { prevented = true; } });
            assert.equal(prevented, false);
            assert.deepEqual(events, []);
        }

        // Pointer leave disarms the inline relative link back to none.
        relLink.dispatchEvent({ type: 'pointerleave' });
        assert.equal(h.hoverLink, null);
        assert.equal(relLink.style.pointerEvents, 'none');
    } finally {
        bridge.destroy(h);
    }
});

test('macOS right-click armMenu flushes layout synchronously and does not suppress contextmenu if engine still targets canvas', () => {
    const { doc, win, canvas, events, h } = setup({ platform: 'MacIntel' });
    try {
        assert.equal(bridge.isMac(), true);
        bridge.syncA11y(h, JSON.stringify([
            { k: 'text', p: '#0/p', r: [10, 10, 200, 30], t: 'Hello macOS' },
        ]));
        const p = h.a11yNodes.get('p:#0/p');
        let flushCalls = 0;
        p.getBoundingClientRect = () => {
            if (p.style.pointerEvents === 'auto') flushCalls++;
            return { left: 10, top: 10, right: 210, bottom: 40, width: 200, height: 30 };
        };

        // 1. macOS right-click on text arms p, flushes layout synchronously on pointerdown, and sends secondary_browser.
        events.length = 0;
        bridge.syncSecondary(h, 'text');
        canvas.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', button: 2, clientX: 50, clientY: 20, shiftKey: false, preventDefault() {} });
        assert.equal(h.menu, 'browser');
        assert.equal(p.style.pointerEvents, 'auto');
        assert.ok(flushCalls >= 1, 'armMenu flushes layout synchronously after setting pointerEvents=auto');
        assert.deepEqual(events.filter(e => e.kind !== 'mods'), [{ kind: 'a11y_flush' }, { kind: 'secondary_browser' }]);

        // Safari/Firefox race: contextmenu still resolves event.target === canvas -> MUST NOT preventDefault when h.menu === 'browser'.
        let prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 2, preventDefault() { prevented = true; } });
        assert.equal(prevented, false, 'contextmenu must not be suppressed after armMenu armed browser menu');

        // Window blur disarms the browser menu and restores pointerEvents.
        win.dispatchEvent({ type: 'blur' });
        assert.equal(h.menu, '');
        assert.equal(p.style.pointerEvents, undefined);

        // 2. macOS Ctrl+click (button=0, ctrlKey=true) also triggers armAt on pointerdown.
        events.length = 0;
        bridge.syncSecondary(h, 'text');
        canvas.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', button: 0, ctrlKey: true, clientX: 50, clientY: 20, shiftKey: false, preventDefault() {} });
        assert.equal(h.menu, 'browser');
        prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 0, ctrlKey: true, preventDefault() { prevented = true; } });
        assert.equal(prevented, false);
        win.dispatchEvent({ type: 'blur' });

        // 3. Rune-owned right-click (secondary === 'app' without Shift) sets h.menu = 'rune' and DOES preventDefault.
        events.length = 0;
        bridge.syncSecondary(h, 'app');
        canvas.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', button: 2, clientX: 50, clientY: 20, shiftKey: false, preventDefault() {} });
        assert.equal(h.menu, 'rune');
        assert.deepEqual(events.filter(e => e.kind !== 'mods'), []);
        prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 2, preventDefault() { prevented = true; } });
        assert.equal(prevented, true, 'Rune-owned contextmenu stays suppressed for browser');
        assert.equal(h.menu, '');

        // 4. Shift+right-click overrides 'app' claim so browser menu opens even if target === canvas.
        events.length = 0;
        bridge.syncSecondary(h, 'app');
        canvas.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', button: 2, clientX: 50, clientY: 20, shiftKey: true, preventDefault() {} });
        assert.equal(h.menu, 'browser');
        prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 2, shiftKey: true, preventDefault() { prevented = true; } });
        assert.equal(prevented, false, 'Shift+right-click opens browser menu even when target === canvas');
        win.dispatchEvent({ type: 'blur' });

        // 5. Stray un-armed contextmenu on canvas (h.menu === '') is still suppressed.
        prevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 2, preventDefault() { prevented = true; } });
        assert.equal(prevented, true, 'un-armed canvas contextmenu remains prevented');

        // 6. El::control_click_presses (secondary === 'primary') suppresses browser menu on macOS
        //    Ctrl+click without sending secondary_browser, even when Shift is held.
        for (const shiftKey of [false, true]) {
            events.length = 0;
            bridge.syncSecondary(h, 'primary');
            canvas.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', button: 0, ctrlKey: true, clientX: 50, clientY: 20, shiftKey, preventDefault() {} });
            assert.equal(h.menu, 'rune');
            assert.deepEqual(events.filter(e => e.kind !== 'mods'), []);
            prevented = false;
            doc.dispatchEvent({ type: 'contextmenu', target: canvas, button: 0, ctrlKey: true, shiftKey, preventDefault() { prevented = true; } });
            assert.equal(prevented, true, `control_click_presses must suppress browser contextmenu (shiftKey=${shiftKey})`);
            assert.equal(h.menu, '');
        }
    } finally {
        bridge.destroy(h);
    }
});

test('semantic single-line inputMode/autofill use hidden <form> <input> and support paired credential autofill', () => {
    const { doc, canvas, events, h } = setup({ coarse: true });
    try {
        canvas.focus();
        assert.equal(h.form.tagName, 'FORM');
        assert.equal(h.form.getAttribute('novalidate'), '');
        assert.equal(h.form.getAttribute('autocomplete'), 'on');
        assert.deepEqual(h.form.children, [h.input, h.password]);
        let submitPrevented = false;
        h.form.dispatchEvent({ type: 'submit', preventDefault() { submitPrevented = true; } });
        assert.equal(submitPrevented, true);

        const focusModes = [];
        h.input.onFocus = () => focusModes.push(h.input.inputMode);
        bridge.sync(h, 'email', '', 0, 0, 0, false, true, 'email', 'username', 'pw', true, 'current-password', 'password');
        assert.equal(doc.activeElement, h.input);
        assert.deepEqual(focusModes, ['email'], 'inputMode must be email before focus() on coarse pointers');
        assert.equal(h.input.type, 'text', 'active email input stays selection-safe type=text');
        assert.equal(h.input.inputMode, 'email');
        assert.equal(h.input.getAttribute('autocapitalize'), 'none');
        assert.equal(h.input.getAttribute('autocorrect'), 'off');
        assert.equal(h.input.spellcheck, false);
        assert.equal(h.input.autocomplete, 'username');
        assert.equal(h.textarea.inert, true);
        assert.equal(h.password.inert, false, 'paired password peer is exposed to password managers');
        assert.equal(h.password.getAttribute('aria-hidden'), 'true');
        assert.equal(h.password.autocomplete, 'current-password');

        events.length = 0;
        h.input.value = 'a@b.co';
        h.input.setSelectionRange(6, 6, 'forward');
        h.input.dispatchEvent({ type: 'input', isComposing: false });
        assert.deepEqual(events, [{
            kind: 'edit', key: 'email', base: 0, expected: '', start: 0, end: 0, text: 'a@b.co', anchor: 6, focus: 6,
        }]);

        events.length = 0;
        h.password.value = 'pw-from-manager';
        h.password.dispatchEvent({ type: 'input' });
        assert.equal(h.password.value, '');
        assert.deepEqual(events, [{ kind: 'autofill', key: 'pw', text: 'pw-from-manager', secure: true }]);

        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Email address', rq: true }));
        assert.equal(h.input.getAttribute('aria-label'), 'Email address');
        assert.equal(h.input.getAttribute('aria-required'), 'true');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');

        events.length = 0;
        bridge.sync(h, 'pw', '', 0, 0, 0, true, true, 'text', 'new-password', 'email', false, 'username', 'email');
        assert.equal(doc.activeElement, h.password);
        assert.equal(h.password.autocomplete, 'new-password');
        assert.equal(h.input.inert, false);
        assert.equal(h.input.getAttribute('aria-hidden'), 'true');
        assert.equal(h.input.type, 'email', 'unfocused email peer exposes type=email to password managers');
        assert.equal(h.input.autocomplete, 'username');
        h.input.value = 'ada@example.com';
        h.input.dispatchEvent({ type: 'input' });
        assert.equal(h.input.value, '');
        assert.deepEqual(events, [{ kind: 'autofill', key: 'email', text: 'ada@example.com', secure: false }]);

        bridge.sync(h, 'search', '', 0, 0, 0, false, true, 'search', '');
        assert.equal(h.field, h.input);
        assert.equal(h.input.type, 'search');
        assert.equal(h.input.inputMode, 'search');
        assert.equal(h.input.getAttribute('enterkeyhint'), 'search');
        assert.equal(h.password.inert, true, 'no peer leaves password inert');

        bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url');
        assert.equal(h.input.type, 'url');
        assert.equal(h.input.inputMode, 'url');
        assert.equal(h.input.getAttribute('enterkeyhint'), null);
        assert.equal(h.input.autocomplete, 'url');

        bridge.sync(h, 'kbd-only', '', 0, 0, 0, false, true, 'none', 'off');
        assert.equal(h.input.inputMode, 'none');
        assert.equal(h.input.autocomplete, 'off');

        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(h.textarea.inert, true);
        assert.equal(h.input.inert, true);
        assert.equal(h.password.inert, true);
        assert.equal(h.peerKey, '');
    } finally {
        bridge.destroy(h);
    }
});

test('paste and drop accept non-PNG raster images via createImageBitmap transcode and reject SVG/oversized', async () => {
    const origCreateBitmap = globalThis.createImageBitmap;
    const origOffscreen = globalThis.OffscreenCanvas;
    const { events, h } = setup();
    try {
        const fakePngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3, 4]);
        let bitmapCalls = 0;
        let closedCount = 0;
        let nextSize = [4, 4];
        Object.defineProperty(globalThis, 'createImageBitmap', {
            value: async () => {
                bitmapCalls++;
                return { width: nextSize[0], height: nextSize[1], close() { closedCount++; } };
            },
            configurable: true,
        });
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class FakeOffscreenCanvas {
                constructor(w, bh) { this.width = w; this.height = bh; }
                getContext() { return { drawImage() {} }; }
                async convertToBlob(opts) {
                    assert.equal(opts.type, 'image/png');
                    return new Blob([fakePngBytes], { type: 'image/png' });
                }
            },
            configurable: true,
        });

        bridge.sync(h, 'editor', '', 0, 0, 0, false);
        const jpegFile = new Blob([new Uint8Array([0xff, 0xd8, 0xff])], { type: 'image/jpeg' });
        h.textarea.dispatchEvent({
            type: 'paste',
            preventDefault() {},
            clipboardData: {
                items: [{ kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile }],
                files: [jpegFile],
                getData: () => '',
            },
        });
        assert.equal(events.at(-1).kind, 'paste');
        assert.equal(events.at(-1).image, true);

        const captured = [];
        const ctx2 = setup();
        try {
            const h2 = bridge.mount(ctx2.canvas, msg => {
                const ev = JSON.parse(msg);
                if (ev.kind === 'paste' && ev.image) captured.push(bridge.pastedImage(h2, 1024));
            }, false, false, false);
            try {
                bridge.sync(h2, 'url', '', 0, 0, 0, false, true, 'url', '');
                const webpFile = new Blob([new Uint8Array([0x52, 0x49, 0x46, 0x46])], { type: 'image/webp' });
                h2.input.dispatchEvent({
                    type: 'paste',
                    preventDefault() {},
                    clipboardData: {
                        items: [{ kind: 'file', type: 'image/webp', getAsFile: () => webpFile }],
                        files: [webpFile],
                        getData: () => '',
                    },
                });
                const outWebp = await captured.pop();
                assert.deepEqual(outWebp, fakePngBytes);
                assert.equal(bitmapCalls, 1);
                assert.equal(closedCount, 1);

                const rawPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 9, 9, 9]);
                const pngFile = new Blob([rawPng], { type: 'image/png' });
                h2.input.dispatchEvent({
                    type: 'paste',
                    preventDefault() {},
                    clipboardData: {
                        items: [
                            { kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile },
                            { kind: 'file', type: 'image/png', getAsFile: () => pngFile },
                        ],
                        files: [jpegFile, pngFile],
                        getData: () => '',
                    },
                });
                const outPng = await captured.pop();
                assert.deepEqual(outPng, rawPng);
                assert.equal(bitmapCalls, 1, 'PNG fast path must skip createImageBitmap');

                ctx2.canvas.dispatchEvent({
                    type: 'drop',
                    preventDefault() {},
                    dataTransfer: { files: [jpegFile] },
                });
                const outDrop = await captured.pop();
                assert.deepEqual(outDrop, fakePngBytes);
                assert.equal(bitmapCalls, 2);
                assert.equal(closedCount, 2);

                const svgFile = new Blob(['<svg/>'], { type: 'image/svg+xml' });
                h2.input.dispatchEvent({
                    type: 'paste',
                    preventDefault() {},
                    clipboardData: {
                        items: [{ kind: 'file', type: 'image/svg+xml', getAsFile: () => svgFile }],
                        files: [svgFile],
                        getData: () => '',
                    },
                });
                assert.equal(captured.length, 0, 'image/svg+xml must not set image:true');

                nextSize = [10000, 10000];
                h2.input.dispatchEvent({
                    type: 'paste',
                    preventDefault() {},
                    clipboardData: {
                        items: [{ kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile }],
                        files: [jpegFile],
                        getData: () => '',
                    },
                });
                const outTooBig = await captured.pop();
                assert.equal(outTooBig, undefined);
                assert.equal(closedCount, 3);
            } finally {
                bridge.destroy(h2);
            }
        } finally {
            bridge.destroy(ctx2.h);
        }
    } finally {
        bridge.destroy(h);
        Object.defineProperty(globalThis, 'createImageBitmap', { value: origCreateBitmap, configurable: true });
        Object.defineProperty(globalThis, 'OffscreenCanvas', { value: origOffscreen, configurable: true });
    }
});

test('showMenu clamps to window.visualViewport for mobile keyboards and pinch-zoom, and syncCaret offsets embedded/page canvases without visualViewport drift', () => {
    const { doc, win, h } = setup();
    try {
        Object.defineProperty(globalThis, 'innerWidth', { value: 390, configurable: true });
        Object.defineProperty(globalThis, 'innerHeight', { value: 844, configurable: true });
        win.visualViewport = { offsetLeft: 0, offsetTop: 0, width: 390, height: 360, scale: 1 };
        const spec = JSON.stringify({ items: [{ id: 'a', title: 'Cut' }, { id: 'b', title: 'Copy' }] });
        bridge.showMenu(h, spec, 20, 320, 160, false);
        const menu = doc.body.children.find(n => n.getAttribute('data-rune-menu') === '');
        assert.ok(menu);
        assert.ok(menu.style.cssText.includes('max-height:352px'), 'max-height must follow visualViewport');
        assert.equal(menu.style.top, '240px', 'menu must flip above software keyboard');
        bridge.hideMenu(h);

        Object.defineProperty(globalThis, 'innerWidth', { value: 800, configurable: true });
        Object.defineProperty(globalThis, 'innerHeight', { value: 600, configurable: true });
        win.visualViewport = { offsetLeft: 100, offsetTop: 150, width: 400, height: 300, scale: 2 };
        bridge.showMenu(h, spec, 450, 420, 160, false);
        const zoomedMenu = doc.body.children.find(n => n.getAttribute('data-rune-menu') === '');
        assert.ok(zoomedMenu);
        assert.ok(zoomedMenu.style.cssText.includes('max-height:292px'));
        assert.equal(zoomedMenu.style.left, '336px');
        assert.equal(zoomedMenu.style.top, '340px');
        bridge.hideMenu(h);

        bridge.sync(h, 'f', 'hi', 0, 2, 2, false);
        bridge.syncCaret(h, 40, 200, 2, 20);
        assert.equal(h.textarea.style.left, '40px');
        assert.equal(h.textarea.style.top, '200px');
        assert.equal(h.input.style.left, '40px');
        assert.equal(h.input.style.top, '200px');
        assert.equal(h.password.style.left, '40px');
        assert.equal(h.password.style.top, '200px');

        const embCanvas = doc.createElement('canvas');
        let embRect = { left: 120, top: 180, right: 520, bottom: 480, width: 400, height: 300 };
        embCanvas.getBoundingClientRect = () => embRect;
        doc.body.append(embCanvas);
        const he = bridge.mount(embCanvas, () => {}, true, false, false);
        try {
            bridge.sync(he, 'f', 'hi', 0, 2, 2, false, true, 'email', '');
            bridge.syncCaret(he, 15, 25, 2, 18);
            assert.equal(he.input.style.left, '135px');
            assert.equal(he.input.style.top, '205px');

            embRect = { left: 120, top: 60, right: 520, bottom: 360, width: 400, height: 300 };
            win.dispatchEvent({ type: 'scroll' });
            assert.equal(he.input.style.left, '135px');
            assert.equal(he.input.style.top, '85px');
        } finally {
            bridge.destroy(he);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y and focusA11y expose role="feed" and aria-posinset/aria-setsize on non-button articles', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/rows', r: [0, 0, 400, 240], g: 'div', o: 'feed', t: 'Activity', i: 'rows' },
            { k: 'group', p: '#0/rows/row-11', r: [0, 40, 400, 40], g: 'article', a: 0, t: 'Row 11', i: 'row-11', n: [12, 400] },
        ]));
        const feed = h.a11yNodes.get('div:#0/rows');
        const article = h.a11yNodes.get('article:#0/rows/row-11');
        assert.ok(feed);
        assert.ok(article);
        assert.equal(feed.getAttribute('role'), 'feed');
        assert.equal(feed.getAttribute('aria-label'), 'Activity');
        assert.equal(feed.getAttribute('aria-posinset'), null);
        assert.equal(feed.getAttribute('aria-setsize'), null);
        assert.equal(article.tagName, 'ARTICLE');
        assert.equal(article.getAttribute('role'), null);
        assert.equal(article.getAttribute('aria-posinset'), '12');
        assert.equal(article.getAttribute('aria-setsize'), '400');

        // Clearing item.n in an update removes stale aria-posinset/aria-setsize from the article.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/rows', r: [0, 0, 400, 240], g: 'div', o: 'feed', t: 'Activity', i: 'rows' },
            { k: 'group', p: '#0/rows/row-11', r: [0, 40, 400, 40], g: 'article', a: 0, t: 'Row 11', i: 'row-11' },
        ]));
        assert.equal(article.getAttribute('aria-posinset'), null);
        assert.equal(article.getAttribute('aria-setsize'), null);

        // focusA11y exposes role="article" with aria-posinset and aria-setsize on the focus proxy.
        bridge.focusA11y(h, JSON.stringify({ o: 'article', t: 'Row 11', n: [12, 400] }));
        const proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('role'), 'article');
        assert.equal(proxy.getAttribute('aria-label'), 'Row 11');
        assert.equal(proxy.getAttribute('aria-posinset'), '12');
        assert.equal(proxy.getAttribute('aria-setsize'), '400');

        // Unknown set size (-1 or null) maps to aria-setsize="-1" on mirror nodes and focus proxy.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/rows', r: [0, 0, 400, 240], g: 'div', o: 'feed', t: 'Activity', i: 'rows' },
            { k: 'group', p: '#0/rows/row-11', r: [0, 40, 400, 40], g: 'article', a: 0, t: 'Row 11', i: 'row-11', n: [12, -1] },
        ]));
        assert.equal(article.getAttribute('aria-posinset'), '12');
        assert.equal(article.getAttribute('aria-setsize'), '-1');

        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/rows', r: [0, 0, 400, 240], g: 'div', o: 'feed', t: 'Activity', i: 'rows' },
            { k: 'group', p: '#0/rows/row-11', r: [0, 40, 400, 40], g: 'article', a: 0, t: 'Row 11', i: 'row-11', n: [12, null] },
        ]));
        assert.equal(article.getAttribute('aria-posinset'), '12');
        assert.equal(article.getAttribute('aria-setsize'), '-1');

        bridge.focusA11y(h, JSON.stringify({ o: 'article', t: 'Row 11', n: [12, -1] }));
        const unknownProxy = h.focusProxies[h.focusTurn];
        assert.equal(unknownProxy.getAttribute('role'), 'article');
        assert.equal(unknownProxy.getAttribute('aria-posinset'), '12');
        assert.equal(unknownProxy.getAttribute('aria-setsize'), '-1');
    } finally {
        bridge.destroy(h);
    }
});

test('legacy writeClipboard fallback does not emit spurious field_blur or hijack copyText while a Rune field is focused', async () => {
    const platformMod = await import('./platform.js');
    const origNav = globalThis.navigator;
    const { doc, events, h } = setup();
    try {
        // Focus a Rune text field with a backward selection and Shift held.
        bridge.sync(h, 'notes', 'hello world', 1, 8, 2, false, false);
        bridge.activate(h);
        h.textarea.dispatchEvent({ type: 'focus' });
        h.shift = true;
        events.length = 0;

        // Wire browser-like relatedTarget + focusin/focusout/select + execCommand on the test DOM.
        const origFocus = h.textarea.focus.bind(h.textarea);
        const origCreate = doc.createElement;
        let copiedText = null;
        doc.createElement = (tag) => {
            const el = origCreate(tag);
            el.select = () => {
                el.selectionStart = 0;
                el.selectionEnd = el.value.length;
            };
            el.focus = () => {
                const prev = doc.activeElement;
                if (prev === el) return;
                doc.activeElement = el;
                if (prev) {
                    prev.dispatchEvent({ type: 'blur', relatedTarget: el });
                    prev.dispatchEvent({ type: 'focusout', relatedTarget: el });
                }
                doc.dispatchEvent({ type: 'focusin', target: el });
                if (el.onFocus) el.onFocus();
            };
            return el;
        };
        h.textarea.focus = () => {
            const prev = doc.activeElement;
            origFocus();
            if (prev !== h.textarea) h.textarea.dispatchEvent({ type: 'focus' });
        };
        doc.execCommand = (cmd) => {
            assert.equal(cmd, 'copy');
            const active = doc.activeElement;
            const copyEvent = {
                type: 'copy',
                target: active,
                defaultPrevented: false,
                preventDefault() { this.defaultPrevented = true; },
                clipboardData: { setData(_, val) { copiedText = val; } },
            };
            doc.dispatchEvent(copyEvent);
            if (!copyEvent.defaultPrevented) copiedText = active.value;
            return true;
        };

        Object.defineProperty(globalThis, 'navigator', { value: {}, configurable: true });
        await platformMod.writeClipboard('copied value', '', new Uint8Array());
        await Promise.resolve();

        assert.equal(copiedText, 'copied value');
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 8);
        assert.equal(h.textarea.selectionDirection, 'backward');
        assert.equal(h.shift, true, 'transient clipboard focus hop must not drop held Shift');
        assert.equal(events.some(e => e.kind === 'field_blur'), false, 'must not emit spurious field_blur');

        // Also verify document copy listener with h.copyText does not hijack fallback copy when unfocused.
        bridge.sync(h, '', '', 0, 0, 0, false, false);
        bridge.syncCopy(h, 'stale selectable text');
        doc.activeElement = doc.body;
        copiedText = null;
        await platformMod.writeClipboard('button copy', '', new Uint8Array());
        assert.equal(copiedText, 'button copy');
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        bridge.destroy(h);
    }
});

test('syncA11y and focusA11y mirror, patch, and clear aria-current on mirror nodes, proxy, and inputs', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'nav', p: '#0/nav', r: [0, 0, 200, 100], t: 'Sections' },
            { k: 'link', p: '#0/nav/home', a: 0, r: [0, 0, 200, 32], t: 'Home', h: '/', cu: 'page' },
            { k: 'button', p: '#0/nav/step', a: 0, r: [0, 36, 200, 32], t: 'Step 2', cu: 'step' },
            { k: 'link', p: '#0/nav/other', a: 0, r: [0, 72, 200, 28], t: 'Settings', h: '/settings' },
        ]));
        const home = h.a11yNodes.get('a:#0/nav/home');
        const step = h.a11yNodes.get('button:#0/nav/step');
        const other = h.a11yNodes.get('a:#0/nav/other');
        assert.equal(home.getAttribute('aria-current'), 'page');
        assert.equal(step.getAttribute('aria-current'), 'step');
        assert.equal(other.getAttribute('aria-current'), null);

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'link', p: '#0/nav/home', r: [0, 0, 200, 32], t: 'Home', h: '/', cu: 'location' },
                { k: 'button', p: '#0/nav/step', r: [0, 36, 200, 32], t: 'Step 2' },
            ],
        }));
        assert.equal(home.getAttribute('aria-current'), 'location');
        assert.equal(step.getAttribute('aria-current'), null);

        bridge.focusA11y(h, JSON.stringify({ o: 'link', t: 'Home', cu: 'page' }));
        let proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('role'), 'link');
        assert.equal(proxy.getAttribute('aria-current'), 'page');

        bridge.focusA11y(h, JSON.stringify({ o: 'link', t: 'Settings' }));
        proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-current'), null);

        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Today', cu: 'date' }));
        assert.equal(h.textarea.getAttribute('aria-current'), 'date');
        bridge.focusA11y(h, '');
        assert.equal(h.textarea.getAttribute('aria-current'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y and focusA11y mirror, update, and clear aria-sort, aria-keyshortcuts, aria-rowspan, and aria-colspan', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'div', o: 'table', p: '#0/tbl', r: [0, 0, 400, 120], rc: 4, cc: 4 },
            { k: 'group', g: 'div', o: 'columnheader', p: '#0/tbl/hdr', a: 0, r: [0, 0, 120, 24], t: 'Name', so: 'ascending', ks: 'Ctrl+S' },
            { k: 'group', g: 'div', o: 'cell', p: '#0/tbl/merged', a: 0, r: [0, 24, 160, 48], t: 'Wages', ri: 1, ci: 1, rs: 2, cs: 3 },
            { k: 'group', g: 'div', o: 'cell', p: '#0/tbl/plain', a: 0, r: [160, 24, 80, 24], t: 'Total', ri: 1, ci: 4 },
            { k: 'button', p: '#0/save', r: [0, 80, 80, 28], t: 'Save', ks: 'Ctrl+S' },
        ]));
        const hdr = h.a11yNodes.get('div:#0/tbl/hdr');
        const merged = h.a11yNodes.get('div:#0/tbl/merged');
        const plain = h.a11yNodes.get('div:#0/tbl/plain');
        const save = h.a11yNodes.get('button:#0/save');
        assert.equal(hdr.getAttribute('aria-sort'), 'ascending');
        assert.equal(hdr.getAttribute('aria-keyshortcuts'), 'Ctrl+S');
        assert.equal(merged.getAttribute('aria-rowspan'), '2');
        assert.equal(merged.getAttribute('aria-colspan'), '3');
        assert.equal(save.getAttribute('aria-keyshortcuts'), 'Ctrl+S');
        assert.equal(plain.getAttribute('aria-sort'), null);
        assert.equal(plain.getAttribute('aria-keyshortcuts'), null);
        assert.equal(plain.getAttribute('aria-rowspan'), null);
        assert.equal(plain.getAttribute('aria-colspan'), null);

        // Incremental patch updates all four attributes.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', o: 'columnheader', p: '#0/tbl/hdr', r: [0, 0, 120, 24], t: 'Name', so: 'descending', ks: 'Meta+S' },
                { k: 'group', g: 'div', o: 'cell', p: '#0/tbl/merged', r: [0, 24, 160, 48], t: 'Wages', ri: 1, ci: 1, rs: 3, cs: 4 },
                { k: 'button', p: '#0/save', r: [0, 80, 80, 28], t: 'Save', ks: 'Meta+S' },
            ],
        }));
        assert.equal(hdr.getAttribute('aria-sort'), 'descending');
        assert.equal(hdr.getAttribute('aria-keyshortcuts'), 'Meta+S');
        assert.equal(merged.getAttribute('aria-rowspan'), '3');
        assert.equal(merged.getAttribute('aria-colspan'), '4');
        assert.equal(save.getAttribute('aria-keyshortcuts'), 'Meta+S');

        // Incremental patch omitting all four removes their DOM attributes.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', o: 'columnheader', p: '#0/tbl/hdr', r: [0, 0, 120, 24], t: 'Name' },
                { k: 'group', g: 'div', o: 'cell', p: '#0/tbl/merged', r: [0, 24, 160, 48], t: 'Wages', ri: 1, ci: 1 },
                { k: 'button', p: '#0/save', r: [0, 80, 80, 28], t: 'Save' },
            ],
        }));
        assert.equal(hdr.getAttribute('aria-sort'), null);
        assert.equal(hdr.getAttribute('aria-keyshortcuts'), null);
        assert.equal(merged.getAttribute('aria-rowspan'), null);
        assert.equal(merged.getAttribute('aria-colspan'), null);
        assert.equal(save.getAttribute('aria-keyshortcuts'), null);

        // Focus proxy mirrors, updates, and clears all four attributes.
        bridge.focusA11y(h, JSON.stringify({ o: 'columnheader', t: 'Name', so: 'ascending', ks: 'Ctrl+S', rs: 2, cs: 3 }));
        let proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-sort'), 'ascending');
        assert.equal(proxy.getAttribute('aria-keyshortcuts'), 'Ctrl+S');
        assert.equal(proxy.getAttribute('aria-rowspan'), '2');
        assert.equal(proxy.getAttribute('aria-colspan'), '3');

        bridge.focusA11y(h, JSON.stringify({ o: 'columnheader', t: 'Name', so: 'descending', ks: 'Meta+S', rs: 3, cs: 4 }));
        proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-sort'), 'descending');
        assert.equal(proxy.getAttribute('aria-keyshortcuts'), 'Meta+S');
        assert.equal(proxy.getAttribute('aria-rowspan'), '3');
        assert.equal(proxy.getAttribute('aria-colspan'), '4');

        bridge.focusA11y(h, JSON.stringify({ o: 'columnheader', t: 'Name' }));
        proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-sort'), null);
        assert.equal(proxy.getAttribute('aria-keyshortcuts'), null);
        assert.equal(proxy.getAttribute('aria-rowspan'), null);
        assert.equal(proxy.getAttribute('aria-colspan'), null);

        // Focused text input mirrors and clears aria-keyshortcuts, including when transitioning
        // to an active descendant without a shortcut (or with its own proxy shortcut).
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Search', ks: 'Control+K' }));
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), 'Control+K');
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'First result', f: 'Search', fac: 'list' }));
        proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('role'), 'option');
        assert.equal(proxy.getAttribute('aria-keyshortcuts'), null);
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), null);

        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Command', ks: 'Meta+K' }));
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), 'Meta+K');
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Run', f: 'Command', ks: 'Enter' }));
        proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('aria-keyshortcuts'), 'Enter');
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), null);

        h.field = h.input;
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Filter', ks: 'Control+F' }));
        assert.equal(h.input.getAttribute('aria-keyshortcuts'), 'Control+F');
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Match', f: 'Filter' }));
        assert.equal(h.input.getAttribute('aria-keyshortcuts'), null);
        assert.equal(h.focusProxies[h.focusTurn].getAttribute('aria-keyshortcuts'), null);
        h.field = h.textarea;

        bridge.focusA11y(h, '');
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), null);
        assert.equal(h.input.getAttribute('aria-keyshortcuts'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y renders custom accessibility actions as non-tabbable buttons that dispatch a11y_custom', () => {
    const { h, events: sent } = setup({ page: true });
    try {
        const items = [
            { k: 'group', g: 'article', p: '0/row-1', r: [0, 0, 240, 40], t: 'Row one' },
            { k: 'button', p: '0/row-1', r: [0, 0, 1, 1], t: 'Open', a: 0, ca: 'open' },
            { k: 'button', p: '0/row-1', r: [0, 0, 1, 1], t: 'More', a: 0, ca: 'more' },
        ];
        bridge.syncA11y(h, JSON.stringify(items));

        const article = h.a11yByPath.get('0/row-1');
        assert.ok(article, 'row article stays registered in a11yByPath');
        assert.equal(article.tagName, 'ARTICLE');
        const buttons = article.children.filter(c => c.tagName === 'BUTTON');
        assert.equal(buttons.length, 2);
        assert.equal(buttons[0].textContent, 'Open');
        assert.equal(buttons[0].tabIndex, -1, 'custom actions must never become Tab stops even in document mode');
        assert.equal(buttons[0].getAttribute('data-rune-a11y-action'), 'open');
        assert.equal(buttons[1].textContent, 'More');
        assert.equal(buttons[1].tabIndex, -1);
        assert.equal(buttons[1].getAttribute('data-rune-a11y-action'), 'more');

        sent.length = 0;
        let prevented = false;
        buttons[1].dispatchEvent({ type: 'click', preventDefault() { prevented = true; } });
        assert.ok(prevented);
        assert.deepEqual(sent, [{ kind: 'a11y_custom', path: '0/row-1', id: 'more' }]);

        // Incremental patch removes one action without touching the other.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            d: ['button:0/row-1\x1fmore'],
            o: { 'article:0/row-1': ['button:0/row-1\x1fopen'] },
        }));
        assert.equal(article.children.filter(c => c.tagName === 'BUTTON').length, 1);
        assert.equal(h.a11yByPath.get('0/row-1'), article);
    } finally {
        bridge.destroy(h);
    }
});

test('keydown forwards Space, sibling control keys, printable shortcuts, and Cmd/Ctrl+V on stray proxies after text focus ends', () => {
    const { doc, canvas, events, h } = setup();
    try {
        // While a Rune text field is active on textarea, input, or password, Space and ordinary
        // characters stay browser text input and Cmd/Ctrl+V stays un-prevented for paste.
        const activeConfigs = [
            { field: h.textarea, args: ['plain', 'hi', 0, 2, 2, false] },
            { field: h.input, args: ['email', 'hi', 0, 2, 2, false, true, 'email', 'email'] },
            { field: h.password, args: ['secret', '', 0, 0, 0, true] },
        ];
        for (const { field, args } of activeConfigs) {
            events.length = 0;
            bridge.sync(h, ...args);
            bridge.activate(h);
            assert.equal(dispatchKeydown(field, { key: ' ', code: 'Space' }), false);
            assert.equal(dispatchKeydown(field, { key: 'j', code: 'KeyJ' }), false);
            assert.equal(dispatchKeydown(field, { key: 'v', code: 'KeyV', ctrlKey: true }), false);
            assert.equal(events.length, 0);
        }

        // End text focus: h.key becomes '' and h.field resets to h.textarea.
        bridge.sync(h, '', '', 0, 0, 0, false);

        // Simulate DOM focus lingering on each hidden proxy (textarea, semantic input, or password)
        // for a turn after text focus ended, even with residual value/selection.
        for (const field of [h.textarea, h.input, h.password]) {
            events.length = 0;
            field._inert = false;
            field.value = 'stale';
            field.selectionStart = 2;
            field.selectionEnd = 3;
            doc.activeElement = field;

            assert.equal(dispatchKeydown(field, { key: ' ', code: 'Space' }), true);
            assert.equal(doc.activeElement, canvas, 'stray proxy focus must return to canvas after forwarding Space');
            assert.deepEqual(events[0], {
                kind: 'key',
                key: ' ',
                code: 'Space',
                shift: false,
                ctrl: false,
                alt: false,
                meta: false,
                repeat: false,
            });

            // Sibling editing/control keys, printable shortcuts, and Ctrl+V also forward on every proxy.
            events.length = 0;
            doc.activeElement = field;
            for (const [k, code, extra] of [
                ['Enter', 'Enter', {}],
                ['Tab', 'Tab', {}],
                ['Escape', 'Escape', {}],
                ['Backspace', 'Backspace', {}],
                ['Delete', 'Delete', {}],
                ['ArrowDown', 'ArrowDown', {}],
                ['Insert', 'Insert', {}],
                ['j', 'KeyJ', {}],
                ['v', 'KeyV', { ctrlKey: true }],
            ]) {
                assert.equal(dispatchKeydown(field, { key: k, code, ...extra }), true, field.tagName + ' ' + k);
            }
            assert.deepEqual(events.map(e => e.key), ['Enter', 'Tab', 'Escape', 'Backspace', 'Delete', 'ArrowDown', 'Insert', 'j', 'v']);

            // Browser shortcuts stay un-prevented when !h.key (F5/F12 untouched; Ctrl+R forwarded un-prevented).
            events.length = 0;
            assert.equal(dispatchKeydown(field, { key: 'F5', code: 'F5' }), false);
            assert.equal(dispatchKeydown(field, { key: 'F12', code: 'F12' }), false);
            assert.equal(dispatchKeydown(field, { key: 'r', code: 'KeyR', ctrlKey: true }), false);
            assert.deepEqual(events.map(e => e.key), ['r']);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('beforeinput forwards Space, Enter, and Delete/Backspace from stray proxies when text focus has ended', () => {
    const { doc, body, events, h } = setup({ page: true });
    try {
        // Active field: beforeinput insertText ' ' is left to browser editing.
        bridge.sync(h, 'field', 'abc', 0, 1, 1, false);
        bridge.activate(h);
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'insertText', data: ' ' }), false);
        assert.equal(events.length, 0);

        // Focus leaves text; simulate stray focus remaining on h.input in page mode.
        bridge.sync(h, '', '', 0, 0, 0, false);
        h.input._inert = false;
        h.input.value = 'abc';
        h.input.selectionStart = 1;
        h.input.selectionEnd = 1;
        doc.activeElement = h.input;

        assert.equal(dispatchBeforeInput(h.input, { inputType: 'insertText', data: ' ' }), true);
        assert.equal(doc.activeElement, body, 'page mode releases stray proxy focus via blur instead of focusing canvas');
        assert.equal(dispatchBeforeInput(h.input, { inputType: 'insertLineBreak' }), true);
        assert.equal(dispatchBeforeInput(h.input, { inputType: 'deleteContentBackward' }), true);
        assert.equal(dispatchBeforeInput(h.input, { inputType: 'deleteContentForward' }), true);
        assert.deepEqual(events.map(e => e.key), [' ', 'Enter', 'Backspace', 'Delete']);
    } finally {
        bridge.destroy(h);
    }
});

test('sync clearing text focus tears down IME composition, ignores trailing composition/select events, and blurs fallback proxy', async () => {
    const { doc, body, canvas, events, h } = setup();
    try {
        bridge.sync(h, 'field', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea);

        // Start IME composition and simulate a non-focusable canvas whose focus() is a no-op.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'hini';
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'ni' });
        assert.equal(h.composing, true);
        assert.equal(h.composition, 'ni');

        const origFocus = canvas.focus.bind(canvas);
        canvas.focus = () => {};
        bridge.sync(h, '', '', 0, 0, 0, false);
        canvas.focus = origFocus;

        assert.equal(h.composing, false);
        assert.equal(h.composition, '');
        assert.equal(doc.activeElement, body, 'active.blur() fallback must clear proxy focus when canvas.focus() does not take it');

        // Wait a microtask to ensure the queued compositionupdate microtask drops silently.
        await Promise.resolve();
        assert.equal(events.length, 0);

        // Trailing compositionend/compositionstart/compositionupdate/select after !h.key must not
        // emit edit/preedit/sync/selection or leave h.composing stuck true.
        h.textarea.value = 'committed';
        h.textarea.dispatchEvent({ type: 'compositionend' });
        assert.equal(h.textarea.value, '');
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'late' });
        doc.activeElement = h.textarea;
        h.textarea.dispatchEvent({ type: 'select' });
        await Promise.resolve();

        assert.equal(h.composing, false);
        assert.equal(h.composition, '');
        assert.equal(events.length, 0);

        // Space keydown is not blocked by stale IME state and forwards cleanly.
        assert.equal(dispatchKeydown(h.textarea, { key: ' ', code: 'Space' }), true);
        assert.deepEqual(events.map(e => e.key), [' ']);
    } finally {
        bridge.destroy(h);
    }
});

test('Safari gesturestart and gesturechange only prevent native pinch-zoom when Rune claims it', () => {
    const { doc, win, body } = installDom({ platform: 'MacIntel' });
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 10, top: 20, right: 410, bottom: 320, width: 400, height: 300 });
    body.append(canvas);
    const events = [];
    let shouldClaim = false;
    let h;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        events.push(ev);
        if (ev.kind === 'gesture_start') bridge.syncGesture(h, shouldClaim);
    }, false, false, false);
    const dispatchGesture = (type, target, extra = {}) => {
        let prevented = false;
        doc.dispatchEvent({ type, target, preventDefault() { prevented = true; }, ...extra });
        return prevented;
    };
    try {
        // 1. Unclaimed gesturestart/gesturechange on canvas leaves Safari pinch-zoom untouched.
        shouldClaim = false;
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 60, clientY: 90 }), false);
        assert.deepEqual(events, [{ kind: 'gesture_start', x: 50, y: 70 }]);
        assert.equal(dispatchGesture('gesturechange', canvas), false);
        dispatchGesture('gestureend', canvas);

        // 2. Claimed gesturestart/gesturechange prevents Safari zoom until gestureend.
        events.length = 0;
        shouldClaim = true;
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 110, clientY: 120 }), true);
        assert.deepEqual(events, [{ kind: 'gesture_start', x: 100, y: 100 }]);
        assert.equal(dispatchGesture('gesturechange', canvas), true);
        dispatchGesture('gestureend', canvas);
        assert.equal(dispatchGesture('gesturechange', canvas), false, 'gestureend clears active claim');

        // 3. Window blur clears active gesture claim so stray gesturechange is not prevented.
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 50, clientY: 50 }), true);
        win.dispatchEvent({ type: 'blur' });
        assert.equal(dispatchGesture('gesturechange', canvas), false);

        // 4. Armed a11y child is owned by Rune; missing clientX/clientY omits x/y so Rust uses pointer().
        events.length = 0;
        const link = doc.createElement('a');
        h.a11y.append(link);
        shouldClaim = true;
        assert.equal(dispatchGesture('gesturestart', link), true);
        assert.deepEqual(events, [{ kind: 'gesture_start' }]);
        dispatchGesture('gestureend', link);

        // 5. Gesture outside Rune's elements (host page in embedded mode) never queries or prevents.
        events.length = 0;
        const hostDiv = doc.createElement('div');
        body.append(hostDiv);
        shouldClaim = true;
        assert.equal(dispatchGesture('gesturestart', hostDiv, { clientX: 15, clientY: 25 }), false);
        assert.deepEqual(events, []);
        assert.equal(dispatchGesture('gesturechange', hostDiv), false);
    } finally {
        bridge.destroy(h);
    }

    // 6. Document mode (page=true) and fitHeight=true never install gesturestart blockers.
    for (const opts of [{ embedded: false, fitHeight: false, page: true }, { embedded: true, fitHeight: true, page: false }]) {
        const s = setup(opts);
        try {
            let prevented = false;
            s.doc.dispatchEvent({
                type: 'gesturestart', target: s.canvas, clientX: 40, clientY: 40,
                preventDefault() { prevented = true; },
            });
            assert.equal(prevented, false);
            assert.equal(s.events.some(e => e.kind === 'gesture_start'), false);
        } finally {
            bridge.destroy(s.h);
        }
    }
});

test('keydown leaves browser shortcuts un-prevented in focused text inputs unless Rune consumes them', () => {
    const { doc, body } = installDom({ platform: 'Linux x86_64' });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    let consumeKeys = new Set();
    let h;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        events.push(ev);
        if (ev.kind === 'key') bridge.syncKey(h, consumeKeys.has(ev.key.toLowerCase()));
    }, false, false, false);
    try {
        const activeConfigs = [
            { field: h.textarea, args: ['plain', 'hello', 0, 2, 2, false] },
            { field: h.input, args: ['single', 'hello', 0, 2, 2, false, true, 'search', ''] },
            { field: h.password, args: ['secret', '', 0, 0, 0, true] },
        ];
        const browserChords = [
            { key: 'l', code: 'KeyL', ctrlKey: true },
            { key: 'r', code: 'KeyR', ctrlKey: true },
            { key: 'R', code: 'KeyR', ctrlKey: true, shiftKey: true },
            { key: 'f', code: 'KeyF', ctrlKey: true },
            { key: 'g', code: 'KeyG', ctrlKey: true },
            { key: 'G', code: 'KeyG', ctrlKey: true, shiftKey: true },
            { key: 't', code: 'KeyT', ctrlKey: true },
            { key: 'w', code: 'KeyW', ctrlKey: true },
            { key: 'n', code: 'KeyN', ctrlKey: true },
            { key: '=', code: 'Equal', ctrlKey: true },
            { key: '+', code: 'Equal', ctrlKey: true, shiftKey: true },
            { key: '-', code: 'Minus', ctrlKey: true },
            { key: '0', code: 'Digit0', ctrlKey: true },
            { key: 'i', code: 'KeyI', ctrlKey: true, altKey: true },
            { key: 'j', code: 'KeyJ', ctrlKey: true, altKey: true },
            { key: 'u', code: 'KeyU', ctrlKey: true, altKey: true },
            { key: 'A', code: 'KeyA', ctrlKey: true, shiftKey: true },
            { key: 'I', code: 'KeyI', ctrlKey: true, shiftKey: true },
            { key: 'J', code: 'KeyJ', ctrlKey: true, shiftKey: true },
            { key: 'C', code: 'KeyC', ctrlKey: true, shiftKey: true },
        ];
        for (const { field, args } of activeConfigs) {
            bridge.sync(h, ...args);
            bridge.activate(h);
            consumeKeys = new Set();
            events.length = 0;
            for (const chord of browserChords) {
                assert.equal(
                    dispatchKeydown(field, chord),
                    false,
                    `${field.tagName} unconsumed browser shortcut ${chord.key} must not call preventDefault`,
                );
            }
            assert.equal(events.length, browserChords.length, 'browser chords still offer app handlers a turn');

            // When an app handler explicitly consumes a browser shortcut (e.g. in-app Cmd/Ctrl+F or zoom),
            // syncKey(h, true) prevents the browser's default action.
            consumeKeys = new Set(['a', 'f', 'l', '+', '0']);
            assert.equal(dispatchKeydown(field, { key: 'A', code: 'KeyA', ctrlKey: true, shiftKey: true }), true);
            assert.equal(dispatchKeydown(field, { key: 'f', code: 'KeyF', ctrlKey: true }), true);
            assert.equal(dispatchKeydown(field, { key: 'l', code: 'KeyL', ctrlKey: true }), true);
            assert.equal(dispatchKeydown(field, { key: '+', code: 'Equal', ctrlKey: true, shiftKey: true }), true);
            assert.equal(dispatchKeydown(field, { key: '0', code: 'Digit0', ctrlKey: true }), true);
            assert.equal(dispatchKeydown(field, { key: 'r', code: 'KeyR', ctrlKey: true }), false);

            // Text-editing and non-browser chords stay prevented even when consumeKeys is empty.
            consumeKeys = new Set();
            const editingChords = [
                { key: 'a', code: 'KeyA', ctrlKey: true },
                { key: 'c', code: 'KeyC', ctrlKey: true },
                { key: 'x', code: 'KeyX', ctrlKey: true },
                { key: 'z', code: 'KeyZ', ctrlKey: true },
                { key: 'Z', code: 'KeyZ', ctrlKey: true, shiftKey: true },
                { key: 'y', code: 'KeyY', ctrlKey: true },
                { key: 'b', code: 'KeyB', ctrlKey: true },
                { key: 'i', code: 'KeyI', ctrlKey: true },
                { key: 'u', code: 'KeyU', ctrlKey: true },
                { key: 'k', code: 'KeyK', ctrlKey: true },
                { key: 'w', code: 'KeyW', ctrlKey: true, altKey: true },
                { key: 'ArrowLeft', code: 'ArrowLeft', ctrlKey: true },
                { key: 'Enter', code: 'Enter', ctrlKey: true },
            ];
            for (const chord of editingChords) {
                assert.equal(
                    dispatchKeydown(field, chord),
                    true,
                    `${field.tagName} editing/app chord ${chord.key} must stay prevented`,
                );
            }
            // Cmd/Ctrl+V stays un-prevented in focused fields so the browser fires paste.
            events.length = 0;
            assert.equal(dispatchKeydown(field, { key: 'v', code: 'KeyV', ctrlKey: true }), false);
            assert.equal(events.length, 0);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('keydown handles macOS DevTools, PWA window shortcuts, and canvas synchronous copy cleanly', () => {
    // macOS DevTools chords (including Option-transformed glyphs) vs non-DevTools chords.
    const mac = setup({ platform: 'MacIntel' });
    try {
        bridge.sync(mac.h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(mac.h);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'l', code: 'KeyL', metaKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'f', code: 'KeyF', metaKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'C', code: 'KeyC', metaKey: true, shiftKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'c', code: 'KeyC', metaKey: true, altKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'Dead', code: 'KeyI', metaKey: true, altKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: '∆', code: 'KeyJ', metaKey: true, altKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ç', code: 'KeyC', metaKey: true, altKey: true }), false);
        // Plain Cmd+C in a focused field stays prevented for Rune text copy.
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'c', code: 'KeyC', metaKey: true }), true);
        // Cmd+Shift+I is not macOS DevTools; Cmd+Option+G (Dvorak physical KeyU) is not View Source.
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'I', code: 'KeyI', metaKey: true, shiftKey: true }), true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'g', code: 'KeyU', metaKey: true, altKey: true }), true);

        // Installed app window (PWA): Cmd/Ctrl+T/W/N belong to the app even inside a text field,
        // while Cmd/Ctrl+L/R/F still pass through to the browser unless consumed.
        const origNav = globalThis.navigator;
        Object.defineProperty(globalThis, 'navigator', {
            value: { platform: 'MacIntel', standalone: true },
            configurable: true,
        });
        try {
            assert.equal(dispatchKeydown(mac.h.textarea, { key: 't', code: 'KeyT', metaKey: true }), true);
            assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', metaKey: true }), true);
            assert.equal(dispatchKeydown(mac.h.textarea, { key: 'n', code: 'KeyN', metaKey: true }), true);
            assert.equal(dispatchKeydown(mac.h.textarea, { key: 'r', code: 'KeyR', metaKey: true }), false);
            assert.equal(dispatchKeydown(mac.h.textarea, { key: 'f', code: 'KeyF', metaKey: true }), false);
        } finally {
            Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        }

        // Unfocused canvas: browser shortcuts stay un-prevented until syncKey(h, true), and plain
        // Cmd+C with read-only El::selectable copyText stays un-prevented so document copy fires.
        bridge.sync(mac.h, '', '', 0, 0, 0, false);
        assert.equal(dispatchKeydown(mac.canvas, { key: 'f', code: 'KeyF', metaKey: true }), false);
        bridge.syncKey(mac.h, true);
        assert.equal(dispatchKeydown(mac.canvas, { key: 'f', code: 'KeyF', metaKey: true }), true);
        // syncKey resets after each keydown so it never leaks to the next key.
        assert.equal(dispatchKeydown(mac.canvas, { key: 'r', code: 'KeyR', metaKey: true }), false);

        bridge.syncCopy(mac.h, 'selected text');
        bridge.syncKey(mac.h, true);
        assert.equal(dispatchKeydown(mac.canvas, { key: 'c', code: 'KeyC', metaKey: true }), false);
        bridge.syncCopy(mac.h, '');
        bridge.syncKey(mac.h, true);
        assert.equal(dispatchKeydown(mac.canvas, { key: 'c', code: 'KeyC', metaKey: true }), true);
    } finally {
        bridge.destroy(mac.h);
    }
});
test('openFilePicker handles open, multi-select, cancel, read, and save-download/FSA handles', async () => {
    const { doc, body, events, h } = setup();
    try {
        // 1. Single/multi open via <input type="file">.
        let clickedInput = null;
        const origCreate = doc.createElement;
        doc.createElement = tag => {
            const node = origCreate.call(doc, tag);
            node.click = () => { clickedInput = node; };
            return node;
        };
        const filters = JSON.stringify([{ name: 'CSV', extensions: ['csv', '*.tsv'] }]);
        bridge.openFilePicker(h, 7, 'open', true, filters, '');
        assert.ok(clickedInput, 'picker should click a hidden <input type="file">');
        assert.equal(clickedInput.type, 'file');
        assert.equal(clickedInput.multiple, true);
        assert.equal(clickedInput.accept, '.csv,.tsv');
        assert.equal(clickedInput.getAttribute('aria-label'), 'Choose files');
        assert.equal(clickedInput.parentElement, body);

        // Deliver two picked files and claim + read them.
        const fileA = { name: 'a.csv', async arrayBuffer() { return new TextEncoder().encode('col1,col2').buffer; } };
        const fileB = { name: 'b.tsv', async arrayBuffer() { return new TextEncoder().encode('x\ty').buffer; } };
        clickedInput.files = [fileA, fileB];
        let claimedIds = [];
        const origSend = h.send;
        h.send = (ev, after) => {
            events.push(ev);
            if (ev.files) {
                for (const f of ev.files) {
                    assert.equal(bridge.claimPickedFile(f.id), true);
                    claimedIds.push(f.id);
                }
            }
            after?.();
        };
        clickedInput.dispatchEvent({ type: 'change' });
        assert.equal(clickedInput.parentElement, null, 'input removed after change');
        const openEv = events.at(-1);
        assert.equal(openEv.kind, 'file_dialog');
        assert.equal(openEv.id, 7);
        assert.deepEqual(openEv.files.map(f => f.name), ['a.csv', 'b.tsv']);
        assert.equal(new TextDecoder().decode(await bridge.readPickedFile(claimedIds[0])), 'col1,col2');
        assert.equal(bridge.pickedFile(claimedIds[0]), fileA);
        await assert.rejects(() => bridge.writePickedFile(claimedIds[0], new Uint8Array([1])), /read-only/);
        for (const id of claimedIds) bridge.releasePickedFile(id);
        assert.equal(bridge.pickedFile(claimedIds[0]), undefined);

        // 2. Cancel event answers cancel: true.
        clickedInput = null;
        bridge.openFilePicker(h, 8, 'open', false, '[]', '');
        assert.equal(clickedInput.multiple, false);
        clickedInput.dispatchEvent({ type: 'cancel' });
        assert.deepEqual(events.at(-1), { kind: 'file_dialog', id: 8, cancel: true });

        // 3. Save picker with showSaveFilePicker (FSA) supports writing + AbortError cancellation.
        const written = [];
        let fsaOpts = null;
        globalThis.showSaveFilePicker = async (opts) => {
            fsaOpts = opts;
            return {
                name: 'chosen.json',
                async createWritable() {
                    return {
                        async write(bytes) { written.push(new Uint8Array(bytes)); },
                        async close() {},
                    };
                },
            };
        };
        try {
            claimedIds = [];
            bridge.openFilePicker(h, 9, 'save', false, JSON.stringify([{ name: 'JSON', extensions: ['json'] }]), 'out.json');
            await new Promise(r => setTimeout(r, 0));
            assert.equal(fsaOpts.suggestedName, 'out.json');
            assert.deepEqual(fsaOpts.types[0].accept['application/octet-stream'], ['.json']);
            assert.equal(events.at(-1).id, 9);
            assert.equal(events.at(-1).files[0].name, 'chosen.json');
            await bridge.writePickedFile(claimedIds[0], new TextEncoder().encode('{"saved":1}'));
            assert.equal(new TextDecoder().decode(written[0]), '{"saved":1}');
            bridge.releasePickedFile(claimedIds[0]);

            // AbortError maps to cancel: true.
            globalThis.showSaveFilePicker = async () => { const e = new Error('aborted'); e.name = 'AbortError'; throw e; };
            bridge.openFilePicker(h, 10, 'save', false, '[]', 'out.json');
            await new Promise(r => setTimeout(r, 0));
            assert.deepEqual(events.at(-1), { kind: 'file_dialog', id: 10, cancel: true });
        } finally {
            delete globalThis.showSaveFilePicker;
        }

        // 4. Fallback save picker without showSaveFilePicker triggers <a download> on write.
        claimedIds = [];
        let clickedLink = null;
        doc.createElement = tag => {
            const node = origCreate.call(doc, tag);
            node.click = () => { clickedLink = node; };
            return node;
        };
        const origCreateObj = URL.createObjectURL;
        const origRevokeObj = URL.revokeObjectURL;
        URL.createObjectURL = () => 'blob:test-save';
        URL.revokeObjectURL = () => {};
        try {
            bridge.openFilePicker(h, 11, 'save', false, '[]', 'backup.txt');
            await Promise.resolve();
            assert.equal(events.at(-1).id, 11);
            assert.equal(events.at(-1).files[0].name, 'backup.txt');
            await bridge.writePickedFile(claimedIds[0], new TextEncoder().encode('data'));
            assert.ok(clickedLink);
            assert.equal(clickedLink.download, 'backup.txt');
            assert.equal(clickedLink.href, 'blob:test-save');
            bridge.releasePickedFile(claimedIds[0]);
        } finally {
            URL.createObjectURL = origCreateObj;
            URL.revokeObjectURL = origRevokeObj;
            h.send = origSend;
        }
    } finally {
        bridge.destroy(h);
    }
});

test('openFilePicker waits for change or cancel after window focus and cleans up listeners', async () => {
    const { doc, win, body, events, h } = setup();
    let destroyed = false;
    const origSend = h.send;
    const claimedIds = [];
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    try {
        let clickedInput = null;
        let throwOnClick = false;
        const origCreate = doc.createElement;
        doc.createElement = tag => {
            const node = origCreate.call(doc, tag);
            node.click = () => {
                clickedInput = node;
                if (throwOnClick) throw new Error('blocked');
            };
            return node;
        };
        h.send = (ev, after) => {
            events.push(ev);
            if (ev.files) {
                for (const f of ev.files) {
                    assert.equal(bridge.claimPickedFile(f.id), true);
                    claimedIds.push(f.id);
                }
            }
            after?.();
        };

        const listenerCount = (node, name) => (node.listeners.get(name) ?? []).length;
        const baseFocusListeners = listenerCount(win, 'focus');

        // 1. Regaining window focus does not schedule a cancel timer or drop a late pick,
        //    and the picked file remains readable when arrayBuffer() resolves asynchronously.
        let scheduledTimers = 0;
        globalThis.setTimeout = fn => {
            scheduledTimers += 1;
            fn();
            return scheduledTimers;
        };
        globalThis.clearTimeout = () => {};
        let releaseRead;
        const slowFile = {
            name: 'late.mp4',
            type: 'video/mp4',
            size: 5,
            arrayBuffer: () => new Promise(resolve => {
                releaseRead = () => resolve(new TextEncoder().encode('video').buffer);
            }),
        };
        bridge.openFilePicker(h, 81, 'open', true, '[]', '');
        const firstInput = clickedInput;
        assert.equal(listenerCount(win, 'focus'), baseFocusListeners, 'no window focus listener added');
        win.dispatchEvent({ type: 'focus' });
        assert.equal(scheduledTimers, 0, 'no focus cancel timer scheduled');
        assert.equal(events.filter(e => e.kind === 'file_dialog' && e.id === 81).length, 0);
        assert.equal(firstInput.parentElement, body, 'input stays attached while awaiting change/cancel');

        firstInput.files = [slowFile];
        firstInput.dispatchEvent({ type: 'change' });
        firstInput.dispatchEvent({ type: 'cancel' });
        const late = events.filter(e => e.kind === 'file_dialog' && e.id === 81);
        assert.equal(late.length, 1);
        assert.deepEqual(late[0].files.map(f => f.name), ['late.mp4']);
        assert.equal(firstInput.parentElement, null);
        assert.equal(listenerCount(firstInput, 'change'), 0);
        assert.equal(listenerCount(firstInput, 'cancel'), 0);
        assert.equal(h.cancelFilePicker, null);

        const readPromise = bridge.readPickedFile(claimedIds[0]);
        await Promise.resolve();
        releaseRead();
        assert.equal(new TextDecoder().decode(await readPromise), 'video');

        // 2. A cancel event arriving after window focus resolves once as cancel and cleans up.
        clickedInput = null;
        bridge.openFilePicker(h, 82, 'open', false, '[]', '');
        const cancelInput = clickedInput;
        win.dispatchEvent({ type: 'focus' });
        assert.equal(events.filter(e => e.kind === 'file_dialog' && e.id === 82).length, 0);
        cancelInput.dispatchEvent({ type: 'cancel' });
        cancelInput.files = [{ name: 'ignored.txt' }];
        cancelInput.dispatchEvent({ type: 'change' });
        assert.deepEqual(
            events.filter(e => e.kind === 'file_dialog' && e.id === 82),
            [{ kind: 'file_dialog', id: 82, cancel: true }],
        );
        assert.equal(cancelInput.parentElement, null);
        assert.equal(listenerCount(cancelInput, 'change'), 0);
        assert.equal(listenerCount(cancelInput, 'cancel'), 0);
        assert.equal(h.cancelFilePicker, null);

        // 3. A synchronous error from input.click() removes listeners and reports the error.
        clickedInput = null;
        throwOnClick = true;
        bridge.openFilePicker(h, 83, 'open', false, '[]', '');
        throwOnClick = false;
        const failedInput = clickedInput;
        assert.equal(failedInput.parentElement, null);
        assert.equal(listenerCount(failedInput, 'change'), 0);
        assert.equal(listenerCount(failedInput, 'cancel'), 0);
        assert.equal(h.cancelFilePicker, null);
        await Promise.resolve();
        assert.deepEqual(
            events.filter(e => e.kind === 'file_dialog' && e.id === 83),
            [{ kind: 'file_dialog', id: 83, error: 'blocked' }],
        );

        // 4. Superseding a pending picker detaches and unsubscribes the earlier input.
        clickedInput = null;
        bridge.openFilePicker(h, 84, 'open', false, '[]', '');
        const supersededInput = clickedInput;
        clickedInput = null;
        bridge.openFilePicker(h, 85, 'open', false, '[]', '');
        const pendingInput = clickedInput;
        assert.equal(supersededInput.parentElement, null);
        assert.equal(listenerCount(supersededInput, 'change'), 0);
        assert.equal(listenerCount(supersededInput, 'cancel'), 0);
        supersededInput.files = [{ name: 'stale.txt' }];
        supersededInput.dispatchEvent({ type: 'change' });
        assert.equal(events.filter(e => e.kind === 'file_dialog' && e.id === 84).length, 0);

        // 5. Destroying the bridge while a picker is open cleans up without emitting an event.
        bridge.destroy(h);
        destroyed = true;
        assert.equal(pendingInput.parentElement, null);
        assert.equal(listenerCount(pendingInput, 'change'), 0);
        assert.equal(listenerCount(pendingInput, 'cancel'), 0);
        assert.equal(h.cancelFilePicker, null);
        pendingInput.dispatchEvent({ type: 'cancel' });
        assert.equal(events.filter(e => e.kind === 'file_dialog' && e.id === 85).length, 0);
        assert.equal(scheduledTimers, 0);
    } finally {
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        for (const id of claimedIds) bridge.releasePickedFile(id);
        h.send = origSend;
        if (!destroyed) bridge.destroy(h);
    }
});

test('readPickedFileRange slices Blob without reading the whole file', async () => {
    const { doc, events, h } = setup();
    try {
        let clickedInput = null;
        const origCreate = doc.createElement;
        doc.createElement = tag => {
            const node = origCreate.call(doc, tag);
            node.click = () => { clickedInput = node; };
            return node;
        };
        const payload = new Uint8Array(64);
        for (let i = 0; i < payload.length; i++) payload[i] = i;
        const slices = [];
        const makeRangeFile = (name) => ({
            name,
            size: payload.length,
            async arrayBuffer() {
                throw new Error('whole-file arrayBuffer() must not be called by readPickedFileRange');
            },
            slice(start, end) {
                slices.push([start, end]);
                const sub = payload.slice(start, end);
                return { async arrayBuffer() { return sub.buffer; } };
            },
        });

        let claimedIds = [];
        const origSend = h.send;
        h.send = (ev, after) => {
            events.push(ev);
            if (ev.files) {
                for (const f of ev.files) {
                    assert.equal(bridge.claimPickedFile(f.id), true);
                    claimedIds.push(f.id);
                }
            }
            after?.();
        };
        try {
            bridge.openFilePicker(h, 19, 'open', false, '[]', '');
            clickedInput.files = [makeRangeFile('large.bin')];
            clickedInput.dispatchEvent({ type: 'change' });
            const id = claimedIds[0];

            // Offset 0, mid-file, extending past EOF, at/past EOF, and len == 0.
            assert.deepEqual(await bridge.readPickedFileRange(id, 0, 5), payload.slice(0, 5));
            assert.deepEqual(await bridge.readPickedFileRange(id, 10, 20), payload.slice(10, 20));
            assert.deepEqual(await bridge.readPickedFileRange(id, 58, 128), payload.slice(58, 64));
            assert.deepEqual(await bridge.readPickedFileRange(id, 64, 80), new Uint8Array(0));
            assert.deepEqual(await bridge.readPickedFileRange(id, 200, 220), new Uint8Array(0));
            assert.deepEqual(await bridge.readPickedFileRange(id, 10, 10), new Uint8Array(0));

            // Sequential multi-chunk streaming reproduces the entire file.
            const assembled = [];
            for (let off = 0; ; ) {
                const chunk = await bridge.readPickedFileRange(id, off, off + 13);
                if (!chunk.length) break;
                assembled.push(...chunk);
                off += chunk.length;
            }
            assert.deepEqual(new Uint8Array(assembled), payload);
            assert.ok(slices.length > 0, 'readPickedFileRange should use Blob.slice');

            // Invalid / unsafe integer bounds throw RangeError.
            await assert.rejects(() => bridge.readPickedFileRange(id, -1, 5), RangeError);
            await assert.rejects(() => bridge.readPickedFileRange(id, 10, 5), RangeError);
            await assert.rejects(() => bridge.readPickedFileRange(id, Number.MAX_SAFE_INTEGER + 1, Number.MAX_SAFE_INTEGER + 4), RangeError);

            bridge.releasePickedFile(id);
            assert.equal(await bridge.readPickedFileRange(id, 0, 4), undefined);

            // FSA save handle slices via getFile().slice(start, end).
            globalThis.showSaveFilePicker = async () => ({
                name: 'fsa.bin',
                async getFile() { return makeRangeFile('fsa.bin'); },
            });
            try {
                claimedIds = [];
                bridge.openFilePicker(h, 20, 'save', false, '[]', 'fsa.bin');
                await new Promise(r => setTimeout(r, 0));
                assert.deepEqual(await bridge.readPickedFileRange(claimedIds[0], 4, 12), payload.slice(4, 12));
                bridge.releasePickedFile(claimedIds[0]);
            } finally {
                delete globalThis.showSaveFilePicker;
            }

            // Fallback download-only save handle rejects ranged reads as write-only.
            claimedIds = [];
            bridge.openFilePicker(h, 201, 'save', false, '[]', 'dl.bin');
            await Promise.resolve();
            await assert.rejects(() => bridge.readPickedFileRange(claimedIds[0], 0, 4), /write-only/);
            bridge.releasePickedFile(claimedIds[0]);
        } finally {
            h.send = origSend;
        }
    } finally {
        bridge.destroy(h);
    }
});

test('openFilePicker forwards MIME patterns to accept and FSA types and gives <input type="file"> an aria-label', async () => {
    const { doc, body, events, h } = setup();
    try {
        let clickedInput = null;
        const origCreate = doc.createElement;
        doc.createElement = tag => {
            const node = origCreate.call(doc, tag);
            node.click = () => { clickedInput = node; };
            return node;
        };

        // 1. MIME-only filter: FileDialogOptions::new().filter("Images", &["image/*"]) -> accept="image/*", aria-label from title.
        const imageMime = JSON.stringify([{ name: 'Images', extensions: ['image/*'] }]);
        bridge.openFilePicker(h, 21, 'open', false, imageMime, '', 'Pick an image');
        assert.ok(clickedInput);
        assert.equal(clickedInput.accept, 'image/*');
        assert.equal(clickedInput.getAttribute('aria-label'), 'Pick an image');
        assert.equal(clickedInput.parentElement, body);
        clickedInput.dispatchEvent({ type: 'cancel' });

        // 2. Mixed MIME patterns + extensions, case normalization, deduplication, and invalid slash rejection.
        clickedInput = null;
        const mixed = JSON.stringify([
            { name: 'Images', extensions: ['IMAGE/*', 'image/*', 'png', '.jpg', '*.webp', 'image/svg+xml'] },
            { name: 'Docs', extensions: ['application/pdf', 'image/', '/png', 'a/b/c', 'text/plain; charset=utf-8', '*', '*/*'] },
        ]);
        bridge.openFilePicker(h, 22, 'open', false, mixed, '', '   ');
        assert.equal(clickedInput.accept, 'image/*,.png,.jpg,.webp,image/svg+xml,application/pdf');
        assert.equal(clickedInput.getAttribute('aria-label'), 'Choose file', 'whitespace title falls back to singular default');
        clickedInput.dispatchEvent({ type: 'cancel' });

        // 3. Multi-select empty title falls back to plural default; wildcard/invalid-only filters omit accept.
        clickedInput = null;
        const invalidOnly = JSON.stringify([{ name: 'Bad', extensions: ['*', '*.*', '*/*', 'image/', '/png'] }]);
        bridge.openFilePicker(h, 23, 'open', true, invalidOnly, '', '');
        assert.equal(clickedInput.accept, undefined);
        assert.equal(clickedInput.getAttribute('aria-label'), 'Choose files');
        clickedInput.dispatchEvent({ type: 'cancel' });

        // 4. Save picker (FSA) maps MIME patterns into types[].accept keys without prefixing dots.
        const seenOpts = [];
        globalThis.showSaveFilePicker = async (opts) => {
            seenOpts.push(opts);
            const e = new Error('aborted');
            e.name = 'AbortError';
            throw e;
        };
        try {
            // MIME-only filter
            bridge.openFilePicker(h, 24, 'save', false, imageMime, 'photo.png', 'Save image');
            await new Promise(r => setTimeout(r, 0));
            assert.deepEqual(seenOpts.at(-1).types, [
                { description: 'Images', accept: { 'image/*': [] } },
            ]);

            // Mixed MIME + extensions filter
            const mixedSave = JSON.stringify([
                { name: 'Images', extensions: ['image/*', 'png', '.jpg'] },
                { name: 'Photos', extensions: ['IMAGE/PNG', 'image/jpeg', 'png'] },
                { name: 'JSON', extensions: ['json'] },
                { name: '', extensions: ['application/pdf'] },
            ]);
            bridge.openFilePicker(h, 25, 'save', false, mixedSave, 'export.png', '');
            await new Promise(r => setTimeout(r, 0));
            assert.deepEqual(seenOpts.at(-1).types, [
                { description: 'Images', accept: { 'image/*': ['.png', '.jpg'] } },
                { description: 'Photos', accept: { 'image/png': ['.png'], 'image/jpeg': [] } },
                { description: 'JSON', accept: { 'application/octet-stream': ['.json'] } },
                { description: 'application/pdf', accept: { 'application/pdf': [] } },
            ]);

            // Wildcard/invalid-only filter omits opts.types
            bridge.openFilePicker(h, 26, 'save', false, invalidOnly, 'any.bin', '');
            await new Promise(r => setTimeout(r, 0));
            assert.equal('types' in seenOpts.at(-1), false);
            assert.equal(events.at(-1).cancel, true);
        } finally {
            delete globalThis.showSaveFilePicker;
        }
    } finally {
        bridge.destroy(h);
    }
});

test('syncWebImages renders display-only <img> elements without crossOrigin, reuses nodes, nests clips, and cleans up', () => {
    const { h, doc } = setup();
    try {
        // Lazy layer creation: empty sync creates no DOM layer.
        bridge.syncWebImages(h, '[]');
        assert.equal(h.webImages, null);

        // 1. Mount two unclipped images: layer sits directly before a11y, aria-hidden, pointer-events:none.
        bridge.syncWebImages(h, JSON.stringify([
            { id: '10', u: 'https://cdn.example.com/a.png', r: [20, 30, 64, 48], rad: [12, 12, 12, 12], f: 'cover', p: '0% 100%', n: true, o: 0.75 },
            { id: '20', u: 'https://cdn.example.com/b.png', r: [100, 30, 40, 40], m: [0, 1, -1, 0, 140, 30] },
        ]));
        assert.ok(h.webImages, 'webImages layer must be created');
        assert.equal(h.webImages.getAttribute('data-rune-web-images'), '');
        assert.equal(h.webImages.getAttribute('aria-hidden'), 'true');
        assert.ok(h.webImages.style.cssText.includes('pointer-events:none'));
        const bodyKids = doc.body.children;
        assert.ok(bodyKids.indexOf(h.webImages) < bodyKids.indexOf(h.a11y), 'webImages must precede a11y in DOM order');
        assert.equal(h.webImages.children.length, 2);

        const imgA = h.webImages.children[0];
        const imgB = h.webImages.children[1];
        assert.equal(imgA.tagName, 'IMG');
        assert.equal(imgA.src, 'https://cdn.example.com/a.png');
        assert.equal(imgA.crossOrigin, undefined, 'must never set crossOrigin so cross-origin images display without CORS');
        assert.equal(imgA.getAttribute('crossorigin'), null);
        assert.equal(imgA.alt, '');
        assert.equal(imgA.decoding, 'async');
        assert.equal(imgA.draggable, false);
        assert.equal(imgA.getAttribute('aria-hidden'), 'true');
        assert.ok(imgA.style.cssText.includes('left:20px;top:30px;width:64px;height:48px'));
        assert.ok(imgA.style.cssText.includes('object-fit:cover;object-position:0% 100%'));
        assert.ok(imgA.style.cssText.includes('border-radius:12px 12px 12px 12px'));
        assert.ok(imgA.style.cssText.includes('image-rendering:pixelated'));
        assert.ok(imgA.style.cssText.includes('opacity:0.75'));
        assert.ok(imgB.style.cssText.includes('transform:matrix(0,1,-1,0,140,30)'));

        // 2. Add hard clip + rounded clip wrapper and reorder B before A: must reuse exact same <img> elements.
        let srcWrites = 0;
        const origSrc = imgA.src;
        Object.defineProperty(imgA, 'src', {
            get() { return origSrc; },
            set() { srcWrites += 1; },
            configurable: true,
        });
        bridge.syncWebImages(h, JSON.stringify([
            { id: '20', u: 'https://cdn.example.com/b.png', r: [100, 30, 40, 40] },
            {
                id: '10',
                u: 'https://cdn.example.com/a.png',
                r: [20, 30, 64, 48],
                c: [10, 40, 80, 38],
                rc: [[15, 25, 90, 80, 16, 16, 16, 16]],
            },
        ]));
        assert.equal(srcWrites, 0, 'moving or clipping an image must not reassign img.src');
        assert.equal(h.webImages.children.length, 2);
        assert.equal(h.webImages.children[0], imgB, 'paint order must update in DOM');
        const outerClip = h.webImages.children[1];
        assert.equal(outerClip.tagName, 'DIV');
        assert.ok(outerClip.style.cssText.includes('left:10px;top:40px;width:80px;height:38px;overflow:hidden'));
        const roundClip = outerClip.children[0];
        assert.equal(roundClip.tagName, 'DIV');
        // Relative to outerClip origin (10, 40): (15-10, 25-40) = (5, -15).
        assert.ok(roundClip.style.cssText.includes('left:5px;top:-15px;width:90px;height:80px;overflow:hidden;pointer-events:none;border-radius:16px 16px 16px 16px'));
        assert.equal(roundClip.children[0], imgA, 'imgA must be moved inside nested clip wrappers without recreation');
        // Relative to roundClip origin (15, 25): (20-15, 30-25) = (5, 5).
        assert.ok(imgA.style.cssText.includes('left:5px;top:5px;width:64px;height:48px'));

        // 3. Unwrap back to 0 clips and remove imgB: imgA stays reused directly in layer.
        bridge.syncWebImages(h, JSON.stringify([
            { id: '10', u: 'https://cdn.example.com/a.png', r: [24, 34, 64, 48] },
        ]));
        assert.equal(h.webImages.children.length, 1);
        assert.equal(h.webImages.children[0], imgA);
        assert.ok(imgA.style.cssText.includes('left:24px;top:34px;width:64px;height:48px'));

        // 4. Keyboard shift moves webImages alongside canvas and a11y.
        bridge.sync(h, 'field', 'abc', 0, 3, 3, false);
        bridge.syncCaret(h, 20, 420, 2, 20);
        bridge.syncVisualViewport(h, 0, 300, 600);
        assert.ok(h.webImages.style.transform.includes('translate3d(0, -'), 'keyboard shift must translate webImages');

        // 5. Empty sync removes layer cleanly.
        bridge.syncWebImages(h, '[]');
        assert.equal(h.webImages, null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncWebImages follows page height in document mode and cleans up on destroy', () => {
    const { h } = setup({ page: true });
    try {
        bridge.syncPage(h, 1800, false);
        bridge.syncWebImages(h, JSON.stringify([
            { id: '1', u: '/hero.webp', r: [0, 900, 320, 180] },
        ]));
        assert.ok(h.webImages);
        assert.ok(h.webImages.style.cssText.includes('position:absolute'));
        assert.ok(h.webImages.style.cssText.includes('height:1800px'));

        bridge.syncPage(h, 2400, false);
        assert.equal(h.webImages.style.height, '2400px');

        const layer = h.webImages;
        bridge.destroy(h);
        assert.equal(h.webImages, null);
        assert.equal(layer.parentElement, null);
    } finally {
        bridge.destroy(h);
    }
});

test('cssEscape follows CSSOM escaping for numeric-leading and punctuation element ids', () => {
    const savedCss = globalThis.CSS;
    Object.defineProperty(globalThis, 'CSS', { value: undefined, configurable: true, writable: true });
    try {
        assert.equal(bridge.cssEscape('3d-device-view'), '\\33 d-device-view');
        assert.equal(bridge.cssEscape('0'), '\\30 ');
        assert.equal(bridge.cssEscape('-1a'), '-\\31 a');
        assert.equal(bridge.cssEscape('-'), '\\-');
        assert.equal(bridge.cssEscape('--html'), '--html');
        assert.equal(bridge.cssEscape('_intro'), '_intro');
        assert.equal(bridge.cssEscape('views'), 'views');
    } finally {
        Object.defineProperty(globalThis, 'CSS', { value: savedCss, configurable: true, writable: true });
    }
});

test('presented hands off scroll anchor with numeric-leading id from static export to live mirror via CSSOM escaping', () => {
    const { doc, win, body, h } = setup({ page: true });
    const savedRaf = globalThis.requestAnimationFrame;
    const savedCustomEvent = globalThis.CustomEvent;
    const savedCss = globalThis.CSS;
    const rafQueue = [];
    const scrolls = [];
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        value: fn => { rafQueue.push(fn); return rafQueue.length; },
        configurable: true,
        writable: true,
    });
    Object.defineProperty(globalThis, 'CustomEvent', {
        value: class CustomEvent { constructor(type, init = {}) { this.type = type; this.bubbles = !!init.bubbles; } },
        configurable: true,
        writable: true,
    });
    Object.defineProperty(globalThis, 'CSS', { value: undefined, configurable: true, writable: true });
    try {
        win.scrollY = 240;
        win.scrollTo = opts => scrolls.push(opts);
        h.lastScrollAt = -1000;

        // Build static export DOM under document with a numeric-leading heading id.
        doc.append(body);
        const staticStyle = doc.createElement('style');
        staticStyle.setAttribute('data-rune-static', '');
        const staticRoot = doc.createElement('main');
        staticRoot.setAttribute('data-rune-static', '');
        staticRoot.id = 'root';
        const staticHeading = doc.createElement('h2');
        staticHeading.id = '3d-device-view';
        staticHeading.getBoundingClientRect = () => ({ left: 0, top: 40, right: 300, bottom: 72, width: 300, height: 32 });
        staticRoot.append(staticHeading);
        body.append(staticStyle, staticRoot);

        // Populate live mirror with matching numeric-leading heading id at a slightly different y.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'heading', p: '#0/3d-device-view', r: [0, 300, 300, 32], l: 2, t: '3D Device View', i: '3d-device-view' },
        ]));
        const liveHeading = h.a11y.children.find(el => el.tagName === 'H2');
        assert.equal(liveHeading.id, '3d-device-view');
        liveHeading.getBoundingClientRect = () => ({ left: 0, top: 64, right: 300, bottom: 96, width: 300, height: 32 });

        // Two rAF ticks trigger dropStatic(), which strips static ids and anchors scroll to `#\33 d-device-view`.
        bridge.presented(h);
        while (rafQueue.length) rafQueue.shift()();

        assert.equal(staticStyle.parentElement, null, 'static style tag removed');
        assert.equal(staticHeading.hasAttribute('id'), false, 'static export heading id stripped');
        assert.equal(liveHeading.id, '3d-device-view', 'live mirror keeps numeric-leading id');
        assert.deepEqual(scrolls, [{ top: 264, behavior: 'instant' }]);
    } finally {
        Object.defineProperty(globalThis, 'requestAnimationFrame', { value: savedRaf, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'CSS', { value: savedCss, configurable: true, writable: true });
        bridge.destroy(h);
    }
});

test('presented skips sticky and fixed static export elements when picking the scroll anchor (#13468)', () => {
    const runCase = ({ menuPos, nested = false, outerPos = 'static', includeSection = true }) => {
        const { doc, win, body, h } = setup({ page: true });
        const savedRaf = globalThis.requestAnimationFrame;
        const savedCustomEvent = globalThis.CustomEvent;
        const savedGetComputedStyle = globalThis.getComputedStyle;
        const rafQueue = [];
        const scrolls = [];
        const positions = new Map();
        Object.defineProperty(globalThis, 'requestAnimationFrame', {
            value: fn => { rafQueue.push(fn); return rafQueue.length; },
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'CustomEvent', {
            value: class CustomEvent { constructor(type, init = {}) { this.type = type; this.bubbles = !!init.bubbles; } },
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'getComputedStyle', {
            value: node => ({ position: positions.get(node) ?? 'relative', direction: 'ltr' }),
            configurable: true,
            writable: true,
        });
        try {
            win.scrollY = 700;
            win.scrollTo = opts => scrolls.push(opts);
            h.lastScrollAt = -1000;

            doc.append(body);
            positions.set(body, outerPos);
            const staticRoot = doc.createElement('main');
            staticRoot.setAttribute('data-rune-static', '');

            const menuEl = doc.createElement('nav');
            menuEl.id = 'menu';
            menuEl.getBoundingClientRect = () => ({ left: 0, top: 0, right: 200, bottom: 400, width: 200, height: 400 });
            if (nested) {
                const wrapper = doc.createElement('aside');
                positions.set(wrapper, menuPos);
                wrapper.append(menuEl);
                staticRoot.append(wrapper);
            } else {
                positions.set(menuEl, menuPos);
                staticRoot.append(menuEl);
            }

            if (includeSection) {
                const section = doc.createElement('h2');
                section.id = 'section';
                section.getBoundingClientRect = () => ({ left: 220, top: 40, right: 800, bottom: 80, width: 580, height: 40 });
                staticRoot.append(section);
            }
            body.append(staticRoot);

            const items = [
                { k: 'heading', p: '#0/menu', r: [0, 60, 200, 400], l: 2, t: 'Menu', i: 'menu' },
            ];
            if (includeSection) {
                items.push({ k: 'heading', p: '#0/section', r: [220, 764, 580, 40], l: 2, t: 'Section', i: 'section' });
            }
            bridge.syncA11y(h, JSON.stringify(items));
            const liveMenu = h.a11y.querySelector('#menu');
            liveMenu.getBoundingClientRect = () => ({ left: 0, top: -640, right: 200, bottom: -240, width: 200, height: 400 });
            if (includeSection) {
                const liveSection = h.a11y.querySelector('#section');
                liveSection.getBoundingClientRect = () => ({ left: 220, top: 64, right: 800, bottom: 104, width: 580, height: 40 });
            }

            bridge.presented(h);
            while (rafQueue.length) rafQueue.shift()();
            return scrolls;
        } finally {
            Object.defineProperty(globalThis, 'requestAnimationFrame', { value: savedRaf, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'getComputedStyle', { value: savedGetComputedStyle, configurable: true, writable: true });
            bridge.destroy(h);
        }
    };

    for (const menuPos of ['sticky', 'fixed']) {
        assert.deepEqual(runCase({ menuPos }), [{ top: 724, behavior: 'instant' }], `${menuPos} element skipped`);
        assert.deepEqual(runCase({ menuPos, nested: true }), [{ top: 724, behavior: 'instant' }], `descendant of ${menuPos} ancestor skipped`);
        assert.deepEqual(runCase({ menuPos, includeSection: false }), [], `only ${menuPos} element keeps scrollY`);
    }
    // In-flow control (and sticky ancestor outside [data-rune-static] does not suppress anchoring).
    assert.deepEqual(runCase({ menuPos: 'relative' }), [{ top: 60, behavior: 'instant' }]);
    assert.deepEqual(runCase({ menuPos: 'relative', outerPos: 'sticky' }), [{ top: 60, behavior: 'instant' }]);
});

test('syncA11y applies, patches, and clears CSS text-transform from item.f without affecting plain 6-element fonts', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'text', p: '#0/plain', r: [0, 0, 120, 20], s: 14, t: 'Hello', f: ['sans', 400, 18, 0, false, 'start'] },
            { k: 'text', p: '#0/upper', r: [0, 24, 120, 20], s: 14, t: 'Straße', f: ['sans', 500, 18, 0, false, 'start', 'uppercase'] },
            { k: 'heading', p: '#0/lower', r: [0, 48, 120, 24], s: 18, l: 2, t: 'TITLE', f: ['sans', 600, 22, 0, false, 'start', 'lowercase'] },
            { k: 'text', p: '#0/bad', r: [0, 76, 120, 20], s: 14, t: 'Safe', f: ['sans', 400, 18, 0, false, 'start', 'uppercase;color:red'] },
        ]));
        const plain = h.a11yNodes.get('p:#0/plain');
        const upper = h.a11yNodes.get('p:#0/upper');
        const lower = h.a11yNodes.get('h2:#0/lower');
        const bad = h.a11yNodes.get('p:#0/bad');
        assert.ok(!plain.style.cssText.includes('text-transform:'), `plain text must not emit text-transform: ${plain.style.cssText}`);
        assert.match(upper.style.cssText, /text-transform:uppercase;/);
        assert.equal(upper.textContent, 'Straße');
        assert.match(lower.style.cssText, /text-transform:lowercase;/);
        assert.ok(!bad.style.cssText.includes('text-transform:'), `invalid text-transform must be ignored: ${bad.style.cssText}`);
        assert.ok(!bad.style.cssText.includes('color:red'));

        // Patch uppercase -> lowercase -> cleared (6-element font array).
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'text', p: '#0/upper', r: [0, 24, 120, 20], s: 14, t: 'Straße', f: ['sans', 500, 18, 0, false, 'start', 'lowercase'] },
                { k: 'heading', p: '#0/lower', r: [0, 48, 120, 24], s: 18, l: 2, t: 'TITLE', f: ['sans', 600, 22, 0, false, 'start'] },
            ],
        }));
        assert.match(upper.style.cssText, /text-transform:lowercase;/);
        assert.ok(!lower.style.cssText.includes('text-transform:'), `clearing text-transform must remove it: ${lower.style.cssText}`);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y and focusA11y mirror scrollbar range, orientation, controls, and aria-label without textContent', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/bar', r: [288, 0, 12, 160], o: 'scrollbar', t: 'Document position', rg: [0, 100, 25], vt: 'Line 25 of 100', or: 'vertical', ct: 'content' },
        ]));
        const bar = h.a11yNodes.get('button:#0/bar');
        assert.equal(bar.getAttribute('role'), 'scrollbar');
        assert.equal(bar.getAttribute('aria-label'), 'Document position');
        assert.equal(bar.getAttribute('aria-valuemin'), '0');
        assert.equal(bar.getAttribute('aria-valuemax'), '100');
        assert.equal(bar.getAttribute('aria-valuenow'), '25');
        assert.equal(bar.getAttribute('aria-valuetext'), 'Line 25 of 100');
        assert.equal(bar.getAttribute('aria-orientation'), 'vertical');
        assert.equal(bar.getAttribute('aria-controls'), 'content');
        assert.equal(bar.textContent, '');

        bridge.focusA11y(h, JSON.stringify({
            o: 'scrollbar',
            t: 'Code position',
            rg: [0, 100, 25],
            v: 'Line 25 of 100',
            or: 'vertical',
            ct: 'content',
        }));
        const proxy = h.focusProxies[h.focusTurn];
        assert.equal(proxy.getAttribute('role'), 'scrollbar');
        assert.equal(proxy.getAttribute('aria-label'), 'Code position');
        assert.equal(proxy.getAttribute('aria-valuemin'), '0');
        assert.equal(proxy.getAttribute('aria-valuemax'), '100');
        assert.equal(proxy.getAttribute('aria-valuenow'), '25');
        assert.equal(proxy.getAttribute('aria-valuetext'), 'Line 25 of 100');
        assert.equal(proxy.getAttribute('aria-orientation'), 'vertical');
        assert.equal(proxy.getAttribute('aria-controls'), 'content');
        assert.equal(proxy.textContent, '');
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y and focusA11y write data-testid on mirror nodes and focused text inputs without duplicating on canvas focus proxies', () => {
    const { h } = setup();
    try {
        // Snapshot: plain unmirrored container div (no role) + repeated child rows + unfocused textbox.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'div', p: '#0/pane', r: [0, 0, 320, 200], ti: 'pane-wrap' },
            { k: 'group', g: 'div', p: '#0/pane/r0', r: [0, 0, 320, 32], a: 0, ti: 'row' },
            { k: 'button', p: '#0/pane/r0/btn', r: [8, 4, 80, 24], a: 1, t: 'Open', ti: 'open-btn' },
            { k: 'group', g: 'div', p: '#0/pane/r1', r: [0, 32, 320, 32], a: 0, ti: 'row' },
            { k: 'textbox', o: 'textbox', p: '#0/email', r: [0, 80, 200, 28], t: 'Email', ti: 'email-input' },
        ]));
        const pane = h.a11yNodes.get('div:#0/pane');
        assert.equal(pane.getAttribute('data-testid'), 'pane-wrap');
        assert.equal(pane.getAttribute('role'), null);
        const r0 = h.a11yNodes.get('div:#0/pane/r0');
        const r1 = h.a11yNodes.get('div:#0/pane/r1');
        assert.equal(r0.getAttribute('data-testid'), 'row');
        assert.equal(r1.getAttribute('data-testid'), 'row');
        assert.equal(r0.parentElement, pane);
        assert.equal(h.a11yNodes.get('button:#0/pane/r0/btn').getAttribute('data-testid'), 'open-btn');
        assert.equal(h.a11yNodes.get('div:#0/email').getAttribute('data-testid'), 'email-input');

        // Incremental patch updates and clears data-testid cleanly.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', p: '#0/pane', r: [0, 0, 320, 200], ti: 'pane-updated' },
                { k: 'button', p: '#0/pane/r0/btn', r: [8, 4, 80, 24], t: 'Open' },
            ],
        }));
        assert.equal(pane.getAttribute('data-testid'), 'pane-updated');
        assert.equal(h.a11yNodes.get('button:#0/pane/r0/btn').getAttribute('data-testid'), null);

        // Focused single-line <input> carries data-testid while textarea/password do not.
        bridge.sync(h, '#0/email', 'a@b.c', 0, 5, 5, false, true, 'email', '', '', false, '', '', 'email-input');
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Email', ti: 'email-input' }));
        assert.equal(h.input.getAttribute('data-testid'), 'email-input');
        assert.equal(h.textarea.getAttribute('data-testid'), null);
        assert.equal(h.password.getAttribute('data-testid'), null);
        for (const p of h.focusProxies) assert.equal(p.getAttribute('data-testid'), null);

        // Focused <textarea> moves data-testid to textarea and clears <input>.
        bridge.sync(h, '#0/notes', 'hi', 0, 2, 2, false, false, 'text', '', '', false, '', '', 'notes-area');
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Notes', ml: true, ti: 'notes-area' }));
        assert.equal(h.textarea.getAttribute('data-testid'), 'notes-area');
        assert.equal(h.input.getAttribute('data-testid'), null);
        assert.equal(h.password.getAttribute('data-testid'), null);

        // Focused <input type="password"> carries data-testid and clears textarea/input.
        bridge.sync(h, '#0/pw', '', 0, 0, 0, true, true, 'text', '', '', false, '', '', 'pw-field');
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Password', sec: true, ti: 'pw-field' }));
        assert.equal(h.password.getAttribute('data-testid'), 'pw-field');
        assert.equal(h.textarea.getAttribute('data-testid'), null);
        assert.equal(h.input.getAttribute('data-testid'), null);

        // Active-descendant textbox puts fti on activeText and keeps canvas focus proxy free of data-testid.
        bridge.sync(h, '#0/pal', '', 0, 0, 0, false, true, 'text', '', '', false, '', '', 'pal-input');
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Run', f: 'Command', fti: 'pal-input', ti: 'opt-ignored' }));
        assert.equal(h.textarea.getAttribute('data-testid'), 'pal-input');
        for (const p of h.focusProxies) assert.equal(p.getAttribute('data-testid'), null);

        // Focused non-textbox control (button) clears fields and never sets data-testid on canvas focus proxy.
        bridge.sync(h, '', '', 0, 0, 0, false);
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Open', ti: 'should-not-duplicate' }));
        assert.equal(h.textarea.getAttribute('data-testid'), null);
        assert.equal(h.input.getAttribute('data-testid'), null);
        assert.equal(h.password.getAttribute('data-testid'), null);
        for (const p of h.focusProxies) assert.equal(p.getAttribute('data-testid'), null);

        // Blur clears everything.
        bridge.focusA11y(h, '');
        assert.equal(h.textarea.getAttribute('data-testid'), null);
        assert.equal(h.input.getAttribute('data-testid'), null);
        assert.equal(h.password.getAttribute('data-testid'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('mount honors custom testIdAttr (normalized to lowercase) and falls back to data-testid on unsafe names', () => {
    const ctx = setup();
    bridge.destroy(ctx.h);
    const hCustom = bridge.mount(ctx.canvas, () => {}, false, false, false, 'data-QA');
    try {
        bridge.syncA11y(hCustom, JSON.stringify([
            { k: 'button', p: '#0/go', r: [0, 0, 80, 24], t: 'Go', ti: 'go-btn' },
        ]));
        const btn = hCustom.a11yNodes.get('button:#0/go');
        assert.equal(btn.getAttribute('data-qa'), 'go-btn');
        assert.equal(btn.getAttribute('data-testid'), null);

        bridge.focusA11y(hCustom, JSON.stringify({ o: 'textbox', t: 'Search', ti: 'search-box' }));
        assert.equal(hCustom.textarea.getAttribute('data-qa'), 'search-box');
        assert.equal(hCustom.textarea.getAttribute('data-testid'), null);
    } finally {
        bridge.destroy(hCustom);
    }

    for (const bad of ['', 'onclick', 'id', 'aria-label', 'data-rune-a11y', 'bad attr']) {
        const hBad = bridge.mount(ctx.canvas, () => {}, false, false, false, bad);
        try {
            assert.equal(hBad.testIdAttr, 'data-testid', `expected fallback for ${JSON.stringify(bad)}`);
            bridge.syncA11y(hBad, JSON.stringify([
                { k: 'group', g: 'div', p: '#0/box', r: [0, 0, 40, 20], ti: 'box' },
            ]));
            assert.equal(hBad.a11yNodes.get('div:#0/box').getAttribute('data-testid'), 'box');
        } finally {
            bridge.destroy(hBad);
        }
    }
});

test('syncMods forwards CapsLock, NumLock, ScrollLock, AltGraph, and Hyper from getModifierState', () => {
    const { h, win, canvas, events } = setup();
    try {
        const active = new Set(['CapsLock', 'AltGraph', 'Hyper']);
        win.dispatchEvent({
            type: 'keydown',
            target: canvas,
            key: 'AltGraph',
            shiftKey: false,
            ctrlKey: false,
            altKey: false,
            metaKey: false,
            getModifierState: name => active.has(name),
        });
        const mods = events.filter(e => e.kind === 'mods');
        assert.equal(mods.length, 1);
        assert.deepEqual(mods[0], {
            kind: 'mods',
            shift: false, ctrl: false, alt: false, meta: false,
            capsLock: true, numLock: false, scrollLock: false, altGraph: true, hyper: true,
        });

        active.delete('AltGraph');
        active.delete('Hyper');
        active.add('NumLock');
        active.add('ScrollLock');
        win.dispatchEvent({
            type: 'keyup',
            target: canvas,
            key: 'AltGraph',
            shiftKey: false,
            ctrlKey: false,
            altKey: false,
            metaKey: false,
            getModifierState: name => active.has(name),
        });
        const next = events.filter(e => e.kind === 'mods');
        assert.equal(next.length, 2);
        assert.deepEqual(next[1], {
            kind: 'mods',
            shift: false, ctrl: false, alt: false, meta: false,
            capsLock: true, numLock: true, scrollLock: true, altGraph: false, hyper: false,
        });
    } finally {
        bridge.destroy(h);
    }
});

test('syncInhibitShortcuts locks in fullscreen when focused, unlocks on blur/exit/disable/destroy, and reports unsupported', async () => {
    const { win, doc, h, events } = setup();
    doc.visibilityState = 'visible';
    doc.hasFocus = () => true;
    const root = doc.documentElement;
    let lockCalls = 0;
    let unlockCalls = 0;
    const prevKeyboard = globalThis.navigator.keyboard;
    try {
        // Missing navigator.keyboard reports unsupported.
        delete globalThis.navigator.keyboard;
        bridge.syncInhibitShortcuts(h, true);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit'), [{ kind: 'shortcuts_inhibit', status: 'unsupported' }]);
        bridge.syncInhibitShortcuts(h, false);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'inactive' });

        // With navigator.keyboard: stays inactive outside fullscreen, locks on fullscreen enter.
        globalThis.navigator.keyboard = {
            lock() { lockCalls++; return Promise.resolve(); },
            unlock() { unlockCalls++; },
        };
        bridge.syncInhibitShortcuts(h, true);
        await Promise.resolve();
        assert.equal(lockCalls, 0, 'must not call keyboard.lock() outside fullscreen');

        doc.fullscreenElement = root;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(lockCalls, 1);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'active' });

        // Blur unlocks immediately and reports inactive.
        win.dispatchEvent({ type: 'blur' });
        assert.equal(unlockCalls, 1);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'inactive' });

        // Refocus re-locks while still in fullscreen.
        win.dispatchEvent({ type: 'focus' });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(lockCalls, 2);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'active' });

        // Fullscreen exit unlocks immediately.
        doc.fullscreenElement = null;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        assert.equal(unlockCalls, 2);
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'inactive' });

        // Re-enter fullscreen and destroy unlocks cleanly.
        doc.fullscreenElement = root;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(lockCalls, 3);
    } finally {
        bridge.destroy(h);
        if (prevKeyboard === undefined) delete globalThis.navigator.keyboard;
        else globalThis.navigator.keyboard = prevKeyboard;
    }
    assert.equal(unlockCalls, 3);
});

test('syncInhibitShortcuts guards stale lock promises across owners and checks embedded canvas focus', async () => {
    const { doc, body, canvas: initCanvas, h: initH } = setup();
    bridge.destroy(initH);
    initCanvas.remove();

    const containerA = doc.createElement('div');
    const containerB = doc.createElement('div');
    const canvasA = doc.createElement('canvas');
    const canvasB = doc.createElement('canvas');
    containerA.append(canvasA);
    containerB.append(canvasB);
    body.append(containerA, containerB);

    const eventsA = [];
    const eventsB = [];
    doc.visibilityState = 'visible';
    doc.hasFocus = () => true;
    const prevKeyboard = globalThis.navigator.keyboard;
    let resolveFirst;
    let resolveSecond;
    let lockCalls = 0;
    let unlockCalls = 0;
    const hA = bridge.mount(canvasA, msg => eventsA.push(JSON.parse(msg)), true, false, false);
    const hB = bridge.mount(canvasB, msg => eventsB.push(JSON.parse(msg)), true, false, false);
    try {
        globalThis.navigator.keyboard = {
            lock() {
                lockCalls++;
                return new Promise(r => {
                    if (lockCalls === 1) resolveFirst = r;
                    else resolveSecond = r;
                });
            },
            unlock() { unlockCalls++; },
        };

        // Embedded handle with focus elsewhere on the page stays inactive even in fullscreen.
        doc.fullscreenElement = containerA;
        doc.activeElement = body;
        bridge.syncInhibitShortcuts(hA, true);
        assert.equal(lockCalls, 0, 'unfocused embedded canvas must not call keyboard.lock()');

        // Focusing first canvas acquires pending lock #1.
        doc.activeElement = canvasA;
        doc.dispatchEvent({ type: 'focusin', target: canvasA });
        assert.equal(lockCalls, 1);

        // Before lock #1 resolves, second embedded canvas enters fullscreen, takes focus, and starts lock #2.
        doc.fullscreenElement = containerB;
        doc.activeElement = canvasB;
        bridge.syncInhibitShortcuts(hB, true);
        assert.equal(lockCalls, 2);

        // Resolve lock #2 (becomes active owner), then resolve stale lock #1 -> must NOT call unlock()!
        resolveSecond();
        await Promise.resolve();
        await Promise.resolve();
        assert.deepEqual(eventsB.filter(e => e.kind === 'shortcuts_inhibit').at(-1), { kind: 'shortcuts_inhibit', status: 'active' });

        resolveFirst();
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(unlockCalls, 0, 'stale promise from first handle must not unlock newer owner');
        assert.deepEqual(eventsA.filter(e => e.kind === 'shortcuts_inhibit'), []);
    } finally {
        bridge.destroy(hA);
        bridge.destroy(hB);
        if (prevKeyboard === undefined) delete globalThis.navigator.keyboard;
        else globalThis.navigator.keyboard = prevKeyboard;
    }
    assert.equal(unlockCalls, 1, 'destroying active owner unlocks exactly once');
});

test('syncInhibitShortcuts unlocks a pending lock that resolves after disable or destroy and ignores stale focus flags', async () => {
    const { doc, body, canvas: initCanvas, h: initH } = setup();
    bridge.destroy(initH);
    initCanvas.remove();

    const container = doc.createElement('div');
    const canvas = doc.createElement('canvas');
    container.append(canvas);
    body.append(container);
    doc.visibilityState = 'visible';
    doc.hasFocus = () => true;
    doc.fullscreenElement = container;

    const events = [];
    const prevKeyboard = globalThis.navigator.keyboard;
    let resolvePending;
    let lockCalls = 0;
    let unlockCalls = 0;
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), true, false, false);
    try {
        globalThis.navigator.keyboard = {
            lock() {
                lockCalls++;
                return new Promise(r => { resolvePending = r; });
            },
            unlock() { unlockCalls++; },
        };

        // Even if cached h.focused is stale true, live DOM activeElement on body prevents lock.
        h.focused = true;
        doc.activeElement = body;
        bridge.syncInhibitShortcuts(h, true);
        assert.equal(lockCalls, 0, 'stale h.focused must not bypass live DOM focus check');

        // Focus canvas -> pending lock starts.
        doc.activeElement = canvas;
        bridge.syncPage(h, 200, true);
        assert.equal(lockCalls, 1);

        // Disable while lock() is still pending -> when promise resolves with no newer owner, unlock() must run!
        bridge.syncInhibitShortcuts(h, false);
        assert.equal(unlockCalls, 0);
        resolvePending();
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(unlockCalls, 1, 'stale pending lock must unlock once resolved when no newer owner exists');
        assert.deepEqual(events.filter(e => e.kind === 'shortcuts_inhibit'), []);
    } finally {
        bridge.destroy(h);
        if (prevKeyboard === undefined) delete globalThis.navigator.keyboard;
        else globalThis.navigator.keyboard = prevKeyboard;
    }
});

test('syncKeepAwake acquires, stays idempotent, releases on disable, and releases on destroy', async () => {
    const { doc, h } = setup();
    doc.visibilityState = 'visible';
    const requests = [];
    const sentinels = [];
    globalThis.navigator.wakeLock = {
        request(kind) {
            requests.push(kind);
            const listeners = new Map();
            const sentinel = {
                released: false,
                releaseCalls: 0,
                addEventListener(type, fn) {
                    if (!listeners.has(type)) listeners.set(type, []);
                    listeners.get(type).push(fn);
                },
                async release() {
                    this.releaseCalls++;
                    this.released = true;
                    for (const fn of listeners.get('release') ?? []) fn();
                },
            };
            sentinels.push(sentinel);
            return Promise.resolve(sentinel);
        },
    };
    try {
        bridge.syncKeepAwake(h, true);
        // Second enable while pending is idempotent.
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        await Promise.resolve();
        assert.deepEqual(requests, ['screen']);
        assert.equal(sentinels.length, 1);
        assert.equal(sentinels[0].released, false);

        // Idempotent enable while already held.
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        assert.equal(requests.length, 1);

        // Disable releases cleanly.
        bridge.syncKeepAwake(h, false);
        assert.equal(sentinels[0].releaseCalls, 1);
        assert.equal(sentinels[0].released, true);

        // Re-enable acquires a fresh sentinel, then destroy releases it.
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(sentinels.length, 2);
        assert.equal(sentinels[1].released, false);
    } finally {
        bridge.destroy(h);
    }
    assert.equal(sentinels[1].releaseCalls, 1);
    assert.equal(sentinels[1].released, true);
});

test('syncKeepAwake re-acquires Screen Wake Lock on visibilitychange when visible', async () => {
    const { doc, h } = setup();
    doc.visibilityState = 'visible';
    const sentinels = [];
    globalThis.navigator.wakeLock = {
        request() {
            const listeners = new Map();
            const sentinel = {
                released: false,
                addEventListener(type, fn) {
                    if (!listeners.has(type)) listeners.set(type, []);
                    listeners.get(type).push(fn);
                },
                simulateSystemRelease() {
                    this.released = true;
                    for (const fn of listeners.get('release') ?? []) fn();
                },
                async release() { this.released = true; },
            };
            sentinels.push(sentinel);
            return Promise.resolve(sentinel);
        },
    };
    try {
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(sentinels.length, 1);

        // Browser auto-releases wake lock when tab hides.
        doc.visibilityState = 'hidden';
        sentinels[0].simulateSystemRelease();
        doc.dispatchEvent({ type: 'visibilitychange' });
        await Promise.resolve();
        assert.equal(sentinels.length, 1);

        // Returning to visible re-acquires automatically.
        doc.visibilityState = 'visible';
        doc.dispatchEvent({ type: 'visibilitychange' });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(sentinels.length, 2);
        assert.equal(sentinels[1].released, false);
    } finally {
        bridge.destroy(h);
    }
});

test('syncKeepAwake releases late sentinel when disabled mid-request and fails soft if unsupported/denied', async () => {
    const { doc, h } = setup();
    doc.visibilityState = 'visible';
    try {
        // Unsupported navigator.wakeLock is a clean no-op.
        delete globalThis.navigator.wakeLock;
        bridge.syncKeepAwake(h, true);
        bridge.syncKeepAwake(h, false);

        // Rejected request fails soft without throwing.
        globalThis.navigator.wakeLock = { request: () => Promise.reject(new Error('NotAllowedError')) };
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(h.wakeLockPending, false);
        assert.equal(h.wakeLockSentinel, null);

        // Disabling while a request is still in flight releases the resolved sentinel immediately.
        let resolveLock;
        globalThis.navigator.wakeLock = {
            request: () => new Promise(res => { resolveLock = res; }),
        };
        bridge.syncKeepAwake(h, true);
        await Promise.resolve();
        bridge.syncKeepAwake(h, false);
        let lateReleased = 0;
        resolveLock({ released: false, async release() { lateReleased++; this.released = true; } });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(lateReleased, 1);
        assert.equal(h.wakeLockSentinel, null);
    } finally {
        bridge.destroy(h);
    }
});

test('RUNE_AUTOMATION flag and mount automation parameter resolve cleanly with default off non-regression', () => {
    const prev = globalThis.RUNE_AUTOMATION;
    try {
        delete globalThis.RUNE_AUTOMATION;
        // Default off: mirror controls remain click-through and textbox stays a <div>.
        const off = setup();
        try {
            assert.equal(off.h.automation, false);
            bridge.syncA11y(off.h, JSON.stringify([
                { k: 'button', p: '#0/save', r: [10, 20, 100, 36], t: 'Save' },
                { k: 'button', p: '#0/cb', r: [10, 64, 24, 24], o: 'checkbox', t: 'Agree', c: 'false' },
                { k: 'textbox', p: '#0/search', r: [10, 96, 200, 32], o: 'textbox', t: 'Search', v: 'abc', ti: 'search' },
                { k: 'group', g: 'div', p: '#0/card', r: [0, 0, 300, 200], ti: 'card' },
            ]));
            assert.match(off.h.a11yNodes.get('button:#0/save').style.cssText, /pointer-events:none/);
            assert.match(off.h.a11yNodes.get('button:#0/cb').style.cssText, /pointer-events:none/);
            assert.match(off.h.a11yNodes.get('div:#0/search').style.cssText, /pointer-events:none/);
            assert.equal(off.h.a11yNodes.get('div:#0/search').tagName, 'DIV');
            assert.match(off.h.a11yNodes.get('div:#0/card').style.cssText, /pointer-events:none/);
        } finally {
            bridge.destroy(off.h);
        }

        // Truthy globalThis.RUNE_AUTOMATION variants enable automation mode; falsy strings disable even when mount arg is true.
        for (const [val, arg, want] of [
            [true, false, true],
            [1, false, true],
            ['1', false, true],
            ['true', false, true],
            ['on', false, true],
            [false, true, false],
            [0, true, false],
            ['0', true, false],
            ['false', true, false],
            ['off', true, false],
            ['', true, false],
            [undefined, true, true],
            [undefined, false, false],
        ]) {
            if (val === undefined) delete globalThis.RUNE_AUTOMATION;
            else globalThis.RUNE_AUTOMATION = val;
            const { doc, body } = installDom();
            const canvas = doc.createElement('canvas');
            body.append(canvas);
            const h = bridge.mount(canvas, () => {}, false, false, false, 'data-testid', arg);
            try {
                assert.equal(h.automation, want, `RUNE_AUTOMATION=${JSON.stringify(val)}, arg=${arg}`);
            } finally {
                bridge.destroy(h);
            }
        }
    } finally {
        if (prev === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prev;
    }
});

test('RUNE_AUTOMATION makes mirror controls pointer-actionable and forwards click, dblclick, hover, and right-click without double-fire', () => {
    const prev = globalThis.RUNE_AUTOMATION;
    globalThis.RUNE_AUTOMATION = true;
    const { doc, win, canvas, events, h } = setup({ platform: 'Linux x86_64' });
    try {
        assert.equal(h.automation, true);
        // Mirror root stays click-through so empty canvas regions still hit the canvas directly.
        assert.match(h.a11y.style.cssText, /pointer-events:none/);

        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/save', r: [20, 40, 120, 36], t: 'Save', ti: 'save-btn' },
            { k: 'button', p: '#0/save', r: [20, 40, 1, 1], t: 'Archive', ca: 'archive' },
            { k: 'button', p: '#0/check', r: [20, 90, 100, 24], o: 'checkbox', t: 'Remember', c: 'false' },
            { k: 'button', p: '#0/radio', r: [20, 120, 100, 24], o: 'radio', t: 'Option A', c: 'false' },
            { k: 'textbox', g: 'input', p: '#0/name', r: [20, 160, 220, 32], o: 'textbox', t: 'Name', v: 'Ada', ti: 'name-in' },
            { k: 'group', g: 'div', p: '#0/card', r: [10, 10, 300, 250], ti: 'card' },
            { k: 'group', g: 'div', p: '#0/plain', r: [0, 0, 400, 300] },
            { k: 'group', g: 'li', p: '#0/row1', r: [20, 210, 200, 28], t: 'Row 1' },
            { k: 'image', p: '#0/img', r: [260, 20, 48, 48], t: 'Avatar' },
            { k: 'progressbar', p: '#0/prog', r: [20, 250, 200, 8], t: 'Loading' },
        ]));

        const save = h.a11yNodes.get('button:#0/save');
        const customAct = h.a11yNodes.get('button:#0/save\x1farchive');
        const check = h.a11yNodes.get('button:#0/check');
        const radio = h.a11yNodes.get('button:#0/radio');
        const nameIn = h.a11yNodes.get('input:#0/name');
        const card = h.a11yNodes.get('div:#0/card');
        const plain = h.a11yNodes.get('div:#0/plain');
        const row1 = h.a11yNodes.get('li:#0/row1');
        const img = h.a11yNodes.get('div:#0/img');
        const prog = h.a11yNodes.get('div:#0/prog');

        // Exact layout geometry + pointer-events:auto on actionable controls and [data-testid] / li / image / progressbar.
        for (const el of [save, check, radio, nameIn, card, row1, img, prog]) {
            assert.match(el.style.cssText, /pointer-events:auto/, `${el.tagName} must be pointer-actionable`);
        }
        assert.match(save.style.cssText, /left:20px;top:40px;width:120px;height:36px;/);
        assert.match(customAct.style.cssText, /pointer-events:none/, '1x1 custom action buttons stay click-through');
        assert.match(plain.style.cssText, /pointer-events:none/, 'plain unlabelled non-testid groups stay click-through');

        // Capture pointer events forwarded onto canvas (simulating browser capture on win for pointerup + canvas target).
        const canvasEvents = [];
        canvas.addEventListener('pointermove', ev => canvasEvents.push(ev));
        canvas.addEventListener('pointerdown', ev => canvasEvents.push(ev));
        canvas.addEventListener('pointerup', ev => canvasEvents.push(ev));

        // 1. hover() over mirror control sends hover to Rune.
        events.length = 0;
        h.a11y.dispatchEvent({ type: 'pointermove', target: save, pointerType: 'mouse', clientX: 80, clientY: 58 });
        assert.deepEqual(events.filter(e => e.kind === 'hover'), [{ kind: 'hover', x: 80, y: 58 }]);

        // 2. Primary click() on <button> forwards pointerdown + pointerup with coordinates/modifiers and suppresses duplicate a11y_press.
        events.length = 0;
        canvasEvents.length = 0;
        let downPrevented = false;
        h.a11y.dispatchEvent({
            type: 'pointerdown', target: save, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 1,
            clientX: 80, clientY: 58, shiftKey: true, ctrlKey: false, altKey: false, metaKey: false,
            preventDefault() { downPrevented = true; },
        });
        assert.equal(downPrevented, true, 'non-textbox mirror pointerdown prevents focus steal from canvas');
        win.dispatchEvent({
            type: 'pointerup', target: save, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 0,
            clientX: 80, clientY: 58, shiftKey: true, ctrlKey: false, altKey: false, metaKey: false,
        });
        save.dispatchEvent({ type: 'click', target: save, button: 0, detail: 1, preventDefault() {} });

        assert.deepEqual(canvasEvents.map(e => [e.type, e.button, e.clientX, e.clientY, e.shiftKey]), [
            ['pointerdown', 0, 80, 58, true],
            ['pointerup', 0, 80, 58, true],
        ]);
        assert.deepEqual(events.filter(e => e.kind === 'a11y_press'), [], 'pointer click must not double-fire a11y_press');

        // 3. Programmatic/keyboard click (no preceding pointerdown) STILL sends a11y_press.
        events.length = 0;
        save.dispatchEvent({ type: 'click', target: save, button: 0, detail: 0, preventDefault() {} });
        assert.deepEqual(events, [{ kind: 'a11y_press', path: '#0/save' }]);

        // 4. dblclick() forwards both pointerdown/pointerup pairs (plus initial move when coords change) and suppresses both trailing clicks.
        events.length = 0;
        canvasEvents.length = 0;
        for (const detail of [1, 2]) {
            h.a11y.dispatchEvent({ type: 'pointerdown', target: check, pointerType: 'mouse', pointerId: 2, button: 0, buttons: 1, clientX: 50, clientY: 100, preventDefault() {} });
            win.dispatchEvent({ type: 'pointerup', target: check, pointerType: 'mouse', pointerId: 2, button: 0, buttons: 0, clientX: 50, clientY: 100 });
            check.dispatchEvent({ type: 'click', target: check, button: 0, detail, preventDefault() {} });
        }
        assert.deepEqual(canvasEvents.map(e => [e.type, e.button, e.clientX, e.clientY]), [
            ['pointermove', -1, 50, 100],
            ['pointerdown', 0, 50, 100],
            ['pointerup', 0, 50, 100],
            ['pointerdown', 0, 50, 100],
            ['pointerup', 0, 50, 100],
        ]);
        assert.deepEqual(events.filter(e => e.kind === 'a11y_press'), [], 'dblclick must not double-fire a11y_press');

        // 5. Right-click (button: 2) on mirror control forwards pointerdown + pointerup to canvas and routes through syncSecondary/contextmenu.
        events.length = 0;
        canvasEvents.length = 0;
        // Simulate winit/Rust claiming the secondary menu on canvas pointerdown, and browser capture phase delivering forwarded pointerup to win.
        const origDispatch = canvas.dispatchEvent.bind(canvas);
        canvas.dispatchEvent = ev => {
            if (ev.type === 'pointerup' && ev.button === 2) {
                win.dispatchEvent({ ...ev, target: canvas });
            }
            origDispatch(ev);
            if (ev.type === 'pointerdown' && ev.button === 2) {
                bridge.syncSecondary(h, 'app');
            }
        };
        h.a11y.dispatchEvent({ type: 'pointerdown', target: save, pointerType: 'mouse', pointerId: 3, button: 2, buttons: 2, clientX: 85, clientY: 60, shiftKey: false });
        win.dispatchEvent({ type: 'pointerup', target: save, pointerType: 'mouse', pointerId: 3, button: 2, buttons: 0, clientX: 85, clientY: 60, shiftKey: false });
        let ctxPrevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: save, button: 2, preventDefault() { ctxPrevented = true; } });
        assert.equal(ctxPrevented, true, 'Rune-claimed right-click on mirror control suppresses browser contextmenu');
        assert.deepEqual(canvasEvents.map(e => [e.type, e.button, e.clientX, e.clientY]), [
            ['pointermove', -1, 85, 60],
            ['pointerdown', 2, 85, 60],
            ['pointerup', 2, 85, 60],
        ]);
        assert.deepEqual(events.filter(e => e.kind === 'secondary_browser'), []);

        // When Rune does NOT claim the right-click, browser contextmenu stays allowed and secondary_browser is sent.
        events.length = 0;
        canvas.dispatchEvent = ev => {
            if (ev.type === 'pointerup' && ev.button === 2) {
                win.dispatchEvent({ ...ev, target: canvas });
            }
            origDispatch(ev);
            if (ev.type === 'pointerdown' && ev.button === 2) {
                bridge.syncSecondary(h, 'text');
            }
        };
        h.a11y.dispatchEvent({ type: 'pointerdown', target: save, pointerType: 'mouse', pointerId: 4, button: 2, buttons: 2, clientX: 85, clientY: 60, shiftKey: false });
        win.dispatchEvent({ type: 'pointerup', target: save, pointerType: 'mouse', pointerId: 4, button: 2, buttons: 0, clientX: 85, clientY: 60, shiftKey: false });
        ctxPrevented = false;
        doc.dispatchEvent({ type: 'contextmenu', target: save, button: 2, preventDefault() { ctxPrevented = true; } });
        assert.equal(ctxPrevented, false, 'unclaimed right-click allows browser contextmenu');
        assert.equal(events.some(e => e.kind === 'secondary_browser'), true);
    } finally {
        bridge.destroy(h);
        if (prev === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prev;
    }

    // 6. macOS right-click & Ctrl+click on a mirror control forward pointerdown to canvas (arming on pointerdown).
    globalThis.RUNE_AUTOMATION = true;
    const macCtx = setup({ platform: 'MacIntel' });
    try {
        bridge.syncA11y(macCtx.h, JSON.stringify([
            { k: 'button', p: '#0/item', r: [20, 20, 100, 32], t: 'Row' },
        ]));
        const row = macCtx.h.a11yNodes.get('button:#0/item');
        const origDispatch = macCtx.canvas.dispatchEvent.bind(macCtx.canvas);
        const macCanvasDowns = [];
        macCtx.canvas.dispatchEvent = ev => {
            if (ev.type === 'pointerdown') {
                macCanvasDowns.push([ev.button, ev.ctrlKey, ev.clientX, ev.clientY]);
                bridge.syncSecondary(macCtx.h, 'app');
            }
            origDispatch(ev);
        };
        macCtx.h.a11y.dispatchEvent({ type: 'pointerdown', target: row, pointerType: 'mouse', pointerId: 10, button: 0, buttons: 1, ctrlKey: true, clientX: 40, clientY: 30, shiftKey: false });
        let prevented = false;
        macCtx.doc.dispatchEvent({ type: 'contextmenu', target: row, button: 0, ctrlKey: true, preventDefault() { prevented = true; } });
        assert.equal(prevented, true, 'macOS Ctrl+click on mirror control routes to canvas and suppresses browser menu when Rune claims it');
        assert.deepEqual(macCanvasDowns, [[0, true, 40, 30]]);
    } finally {
        bridge.destroy(macCtx.h);
        if (prev === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prev;
    }
});

test('RUNE_AUTOMATION renders real <input>/<textarea> mirror textboxes with direct fill(), password secrecy, and zero duplicate hidden fields', async () => {
    const prev = globalThis.RUNE_AUTOMATION;
    globalThis.RUNE_AUTOMATION = true;
    const { doc, canvas, events, h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'textbox', g: 'input', p: '#0/search', r: [16, 16, 240, 32], o: 'searchbox', t: 'Search', v: 'initial', ph: 'Find...', ti: 'search-in' },
            { k: 'textbox', g: 'textarea', p: '#0/bio', r: [16, 60, 240, 80], o: 'textbox', t: 'Bio', v: 'line 1', ml: true, ph: 'About you' },
            { k: 'textbox', g: 'input', p: '#0/pw', r: [16, 150, 240, 32], o: 'textbox', t: 'Password', sec: true, ph: 'Secret' },
            { k: 'textbox', g: 'input', p: '#0/combo', r: [16, 190, 240, 32], o: 'combobox', t: 'Country', v: 'NZ', x: false, ac: 'list', iph: 'Pick country' },
            { k: 'textbox', g: 'input', p: '#0/ro', r: [16, 230, 240, 32], o: 'textbox', t: 'Token', v: 'fixed', ro: true },
            { k: 'textbox', g: 'input', p: '#0/dis', r: [16, 270, 240, 32], o: 'textbox', t: 'Locked', v: 'nope', dis: true },
        ]));

        const search = h.a11yNodes.get('input:#0/search');
        const bio = h.a11yNodes.get('textarea:#0/bio');
        const pw = h.a11yNodes.get('input:#0/pw');
        const combo = h.a11yNodes.get('input:#0/combo');
        const ro = h.a11yNodes.get('input:#0/ro');
        const dis = h.a11yNodes.get('input:#0/dis');

        assert.equal(search.tagName, 'INPUT');
        assert.equal(search.type, 'search');
        assert.equal(search.getAttribute('role'), 'searchbox');
        assert.equal(search.getAttribute('aria-label'), 'Search');
        assert.equal(search.getAttribute('placeholder'), 'Find...');
        assert.equal(search.getAttribute('data-testid'), 'search-in');
        assert.equal(search.value, 'initial');

        assert.equal(bio.tagName, 'TEXTAREA');
        assert.equal(bio.value, 'line 1');
        assert.equal(bio.getAttribute('aria-multiline'), 'true');

        assert.equal(pw.tagName, 'INPUT');
        assert.equal(pw.type, 'password');
        assert.equal(pw.value, '');

        assert.equal(combo.tagName, 'INPUT');
        assert.equal(combo.getAttribute('role'), 'combobox');
        assert.equal(combo.value, 'NZ');
        assert.equal(combo.getAttribute('placeholder'), 'Pick country', 'HTML placeholder survives on automation combobox inputs');
        assert.equal(combo.getAttribute('aria-placeholder'), null, 'combobox must not carry aria-placeholder');
        assert.equal(combo.getAttribute('aria-multiline'), null, 'combobox must not carry aria-multiline');

        assert.equal(ro.readOnly, true);
        assert.equal(dis.getAttribute('aria-disabled'), 'true');

        // 1. Direct fill() on an unfocused mirror <input> without any prior canvas click sends a11y_value.
        events.length = 0;
        search.focus();
        search.value = 'updated query';
        search.dispatchEvent({ type: 'input' });
        assert.deepEqual(events.filter(e => e.kind === 'a11y_value'), [
            { kind: 'a11y_value', path: '#0/search', text: 'updated query' },
        ]);

        // After Rust commits focus & syncs mirror + focusA11y, hidden bridge fields stay inert with no duplicate testId/aria-label.
        bridge.sync(h, '#0/search', 'updated query', 0, 13, 13, false, true, 'text', '', '', false, '', '', 'search-in');
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Search', ti: 'search-in' }));
        assert.equal(h.textarea.inert, true);
        assert.equal(h.input.inert, true);
        assert.equal(h.password.inert, true);
        assert.equal(h.textarea.getAttribute('data-testid'), null);
        assert.equal(h.input.getAttribute('data-testid'), null);
        assert.equal(doc.activeElement, search, 'DOM focus stays on the mirror <input>');

        // Pointer release / activity reconciliation must NOT treat focus on the mirror <input> as lost.
        events.length = 0;
        globalThis.window.dispatchEvent({ type: 'pointerdown', target: search, pointerId: 20, pointerType: 'mouse', button: 0 });
        globalThis.window.dispatchEvent({ type: 'pointerup', target: search, pointerId: 20, pointerType: 'mouse', button: 0 });
        await Promise.resolve();
        assert.deepEqual(events.filter(e => e.kind === 'field_blur'), [], 'mirror <input> focus must not trigger spurious field_blur');

        // Repeated fill() and clear('') on focused mirror <input> work cleanly.
        events.length = 0;
        search.value = '';
        search.dispatchEvent({ type: 'input' });
        assert.deepEqual(events, [{ kind: 'a11y_value', path: '#0/search', text: '' }]);

        // 2. Direct fill() on unfocused multiline <textarea> sends multiline a11y_value.
        events.length = 0;
        bio.value = 'first\nsecond';
        bio.dispatchEvent({ type: 'input' });
        assert.deepEqual(events, [{ kind: 'a11y_value', path: '#0/bio', text: 'first\nsecond' }]);

        // 3. Password fill() sends a11y_value and immediately clears DOM value; single-char typing sends secure and clears DOM value.
        events.length = 0;
        pw.value = 's3cr3t';
        pw.dispatchEvent({ type: 'input' });
        assert.equal(pw.value, '', 'password mirror DOM value must clear immediately after fill');
        assert.deepEqual(events, [{ kind: 'a11y_value', path: '#0/pw', text: 's3cr3t' }]);

        events.length = 0;
        pw.value = 'x';
        pw.dispatchEvent({ type: 'input', inputType: 'insertText', data: 'x' });
        assert.equal(pw.value, '', 'password mirror DOM value must clear immediately after typing');
        assert.deepEqual(events, [
            { kind: 'a11y_press', path: '#0/pw' },
            { kind: 'secure', key: '#0/pw', text: 'x' },
        ]);

        // 4. Read-only and disabled mirror inputs revert unauthorized mutations and send no a11y_value.
        events.length = 0;
        ro.value = 'hacked';
        ro.dispatchEvent({ type: 'input' });
        assert.equal(ro.value, 'fixed');
        dis.value = 'hacked';
        dis.dispatchEvent({ type: 'input' });
        assert.equal(dis.value, 'nope');
        assert.deepEqual(events, []);

        // 5. Enter / Escape keydown on mirror <input> forwards key to Rune; blur outside sends field_blur.
        events.length = 0;
        bridge.sync(h, '#0/search', 'updated query', 0, 13, 13, false, true);
        let enterPrevented = false;
        search.dispatchEvent({ type: 'keydown', key: 'Enter', code: 'Enter', shiftKey: false, ctrlKey: false, altKey: false, metaKey: false, repeat: false, preventDefault() { enterPrevented = true; } });
        assert.equal(enterPrevented, true);
        assert.equal(events.some(e => e.kind === 'key' && e.key === 'Enter'), true);

        events.length = 0;
        search.dispatchEvent({ type: 'blur', relatedTarget: doc.body });
        assert.deepEqual(events, [{ kind: 'field_blur', key: '#0/search' }]);
        assert.equal(doc.activeElement, search);
        bridge.sync(h, '', '', 0, 0, 0, false, false);
        assert.equal(doc.activeElement, canvas, 'clearing active key returns DOM focus to canvas');
    } finally {
        bridge.destroy(h);
        if (prev === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prev;
    }
});

test('canvas dragenter/dragover/dragleave/drop route to Rune drop targets with no text field focused and expose File bytes', async () => {
    const ctx = setup();
    try {
        ctx.canvas.getBoundingClientRect = () => ({ left: 20, top: 10, width: 400, height: 300 });
        const seen = [];
        const claimedIds = [];
        let effectToReturn = 'copy';
        let claimNextDrop = true;
        const h = bridge.mount(ctx.canvas, msg => {
            const ev = JSON.parse(msg);
            seen.push(ev);
            if (ev.kind === 'file_drag_over') {
                bridge.syncDrop(h, effectToReturn);
            } else if (ev.kind === 'file_drop') {
                if (claimNextDrop) {
                    for (const f of ev.files) {
                        assert.equal(bridge.claimPickedFile(f.id), true);
                        claimedIds.push(f.id);
                    }
                    bridge.syncDropClaimed(h, true);
                } else {
                    bridge.syncDropClaimed(h, false);
                }
            }
        }, false, false, false);
        try {
            // 1. dragenter & dragover with NO focused text field prevent default and apply Rune's dropEffect.
            let enterPrevented = false;
            const enterDt = { types: ['Files'], effectAllowed: 'copyMove', dropEffect: '' };
            ctx.canvas.dispatchEvent({
                type: 'dragenter',
                clientX: 70,
                clientY: 50,
                shiftKey: true,
                ctrlKey: false,
                altKey: false,
                metaKey: false,
                dataTransfer: enterDt,
                preventDefault() { enterPrevented = true; },
            });
            assert.equal(enterPrevented, true);
            assert.equal(enterDt.dropEffect, 'copy');
            assert.deepEqual(seen.at(-1), {
                kind: 'file_drag_over',
                x: 50,
                y: 40,
                shift: true,
                ctrl: false,
                alt: false,
                meta: false,
                allowed: 'copyMove',
            });

            // 2. dragover with syncDrop(h, 'move') sets dropEffect = 'move'; syncDrop(h, 'none') sets 'none'.
            effectToReturn = 'move';
            const moveDt = { types: ['Files'], effectAllowed: 'all', dropEffect: '' };
            let overPrevented = false;
            ctx.canvas.dispatchEvent({
                type: 'dragover',
                clientX: 120,
                clientY: 90,
                shiftKey: false,
                ctrlKey: false,
                altKey: false,
                metaKey: false,
                dataTransfer: moveDt,
                preventDefault() { overPrevented = true; },
            });
            assert.equal(overPrevented, true);
            assert.equal(moveDt.dropEffect, 'move');

            effectToReturn = 'none';
            const noneDt = { types: ['Files'], effectAllowed: 'all', dropEffect: '' };
            ctx.canvas.dispatchEvent({
                type: 'dragover',
                clientX: 300,
                clientY: 200,
                dataTransfer: noneDt,
                preventDefault() {},
            });
            assert.equal(noneDt.dropEffect, 'none', 'refused target without focused text field sets dropEffect none');

            // 3. Moving from canvas to sibling a11y mirror does NOT send file_drag_leave; leaving to body does.
            ctx.canvas.dispatchEvent({ type: 'dragleave', relatedTarget: h.a11y });
            assert.equal(seen.some(e => e.kind === 'file_drag_leave'), false);
            ctx.canvas.dispatchEvent({ type: 'dragleave', relatedTarget: ctx.doc.body });
            assert.equal(seen.at(-1).kind, 'file_drag_leave');

            // 4. Dropping files with no focused text field delivers file_drop with name/type/size and readable bytes.
            const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3]);
            const filePng = {
                name: 'photo.png',
                type: 'image/png',
                size: pngBytes.length,
                async arrayBuffer() { return pngBytes.buffer.slice(0); },
            };
            const fileNote = {
                name: 'note.txt',
                type: 'text/plain',
                size: 5,
                async arrayBuffer() { return new TextEncoder().encode('hello').buffer; },
            };
            let dropPrevented = false;
            await ctx.canvas.dispatchEvent({
                type: 'drop',
                clientX: 90,
                clientY: 70,
                dataTransfer: { types: ['Files'], effectAllowed: 'copy', files: [filePng, fileNote] },
                preventDefault() { dropPrevented = true; },
            });
            assert.equal(dropPrevented, true);
            const dropEv = seen.at(-1);
            assert.equal(dropEv.kind, 'file_drop');
            assert.equal(dropEv.x, 70);
            assert.equal(dropEv.y, 60);
            assert.equal(dropEv.files.length, 2);
            assert.equal(dropEv.files[0].name, 'photo.png');
            assert.equal(dropEv.files[0].type, 'image/png');
            assert.equal(dropEv.files[0].size, pngBytes.length);
            assert.equal(dropEv.files[1].name, 'note.txt');
            assert.equal(dropEv.files[1].type, 'text/plain');
            assert.equal(dropEv.files[1].size, 5);
            assert.deepEqual(await bridge.readPickedFile(claimedIds[0]), pngBytes);
            assert.equal(new TextDecoder().decode(await bridge.readPickedFile(claimedIds[1])), 'hello');
            assert.equal(bridge.pickedFile(claimedIds[0]), filePng);
            for (const id of claimedIds) bridge.releasePickedFile(id);
            assert.equal(bridge.pickedFile(claimedIds[0]), undefined);
            assert.equal(seen.some(e => e.kind === 'paste'), false, 'no focused field and claimed drop must not emit paste');
        } finally {
            bridge.destroy(h);
        }
    } finally {
        bridge.destroy(ctx.h);
    }
});

test('web drop target takes precedence over focused text field and falls back to paste only when unclaimed', async () => {
    const ctx = setup();
    try {
        const seen = [];
        let claimDrop = true;
        let dropEffect = 'copy';
        const h = bridge.mount(ctx.canvas, msg => {
            const ev = JSON.parse(msg);
            seen.push(ev);
            if (ev.kind === 'file_drag_over') {
                bridge.syncDrop(h, dropEffect);
            } else if (ev.kind === 'file_drop') {
                if (claimDrop) {
                    for (const f of ev.files) bridge.claimPickedFile(f.id);
                    bridge.syncDropClaimed(h, true);
                } else {
                    bridge.syncDropClaimed(h, false);
                }
            }
        }, false, false, false);
        try {
            // Focus a text field inside a drop pane.
            bridge.sync(h, 'composer', '', 0, 0, 0, false, false);

            // 1. Claimed drop wins over focused text field (no paste emitted).
            const txtFile = {
                name: 'notes.txt',
                type: 'text/plain',
                size: 4,
                async text() { return 'body'; },
                async arrayBuffer() { return new TextEncoder().encode('body').buffer; },
            };
            ctx.canvas.dispatchEvent({
                type: 'drop',
                clientX: 40,
                clientY: 40,
                dataTransfer: { types: ['Files'], files: [txtFile] },
                preventDefault() {},
            });
            await new Promise(r => setTimeout(r, 0));
            const claimedDrop = seen.find(e => e.kind === 'file_drop');
            assert.ok(claimedDrop);
            assert.equal(seen.some(e => e.kind === 'paste'), false, 'claimed Rune drop target must not fall back to focused-field paste');
            for (const f of claimedDrop.files) bridge.releasePickedFile(f.id);

            // 2. When no drop target accepts during dragover, focused field still gets dropEffect = 'copy'.
            seen.length = 0;
            dropEffect = 'none';
            const dt = { types: ['Files'], effectAllowed: 'all', dropEffect: '' };
            ctx.canvas.dispatchEvent({
                type: 'dragover',
                clientX: 10,
                clientY: 10,
                dataTransfer: dt,
                preventDefault() {},
            });
            assert.equal(dt.dropEffect, 'copy', 'focused text field keeps copy dropEffect when no drop target accepts');

            // 3. Unclaimed drop settles unused picked handles and falls back to focused-field paste.
            claimDrop = false;
            ctx.canvas.dispatchEvent({
                type: 'drop',
                clientX: 10,
                clientY: 10,
                dataTransfer: { types: ['Files'], files: [txtFile] },
                preventDefault() {},
            });
            await new Promise(r => setTimeout(r, 0));
            const unclaimedDrop = seen.find(e => e.kind === 'file_drop');
            assert.ok(unclaimedDrop);
            assert.equal(bridge.pickedFile(unclaimedDrop.files[0].id), undefined, 'unclaimed drop handle must be settled immediately');
            const fallbackPaste = seen.find(e => e.kind === 'paste');
            assert.ok(fallbackPaste, 'unclaimed drop must fall back to focused-field paste');
            assert.equal(fallbackPaste.text, 'body');
            assert.equal(fallbackPaste.files.length, 1);
            assert.equal(fallbackPaste.files[0].name, 'notes.txt');

            // 4. Drop landed on mirrored a11y layer also reaches file_drop.
            seen.length = 0;
            claimDrop = true;
            h.a11y.dispatchEvent({
                type: 'drop',
                clientX: 30,
                clientY: 30,
                dataTransfer: { types: ['Files'], files: [txtFile] },
                preventDefault() {},
            });
            await new Promise(r => setTimeout(r, 0));
            const a11yDrop = seen.find(e => e.kind === 'file_drop');
            assert.ok(a11yDrop, 'drop on a11y mirror must route to file_drop');
            for (const f of a11yDrop.files) bridge.releasePickedFile(f.id);
        } finally {
            bridge.destroy(h);
        }
    } finally {
        bridge.destroy(ctx.h);
    }
});

test('canvas text dragover/drop routes to text_drag_over and text_drop only when accepted/claimed', async () => {
    const ctx = setup();
    try {
        const seen = [];
        let dropEffect = 'copy';
        let claim = true;
        const h = bridge.mount(ctx.canvas, raw => {
            const ev = JSON.parse(raw);
            seen.push(ev);
            if (ev.kind === 'text_drag_over') bridge.syncDrop(h, dropEffect);
            if (ev.kind === 'text_drop') bridge.syncDropClaimed(h, claim);
        }, false, false, false);
        try {
            let prevented = false;
            const dt = { types: ['text/plain'], files: [], effectAllowed: 'copy', dropEffect: '', getData: t => t === 'text/plain' ? 'dragged snippet' : '' };
            ctx.canvas.dispatchEvent({ type: 'dragover', clientX: 25, clientY: 15, dataTransfer: dt, preventDefault() { prevented = true; } });
            assert.equal(seen.at(-1).kind, 'text_drag_over');
            assert.equal(prevented, true);
            assert.equal(dt.dropEffect, 'copy');

            dropEffect = 'none';
            prevented = false;
            ctx.canvas.dispatchEvent({ type: 'dragover', clientX: 120, clientY: 80, dataTransfer: dt, preventDefault() { prevented = true; } });
            assert.equal(prevented, false);

            prevented = false;
            ctx.canvas.dispatchEvent({ type: 'drop', clientX: 25, clientY: 15, dataTransfer: dt, preventDefault() { prevented = true; } });
            assert.equal(seen.at(-1).kind, 'text_drop');
            assert.equal(seen.at(-1).text, 'dragged snippet');
            assert.equal(prevented, true);

            claim = false;
            prevented = false;
            ctx.canvas.dispatchEvent({ type: 'drop', clientX: 120, clientY: 80, dataTransfer: dt, preventDefault() { prevented = true; } });
            assert.equal(prevented, false);
        } finally {
            bridge.destroy(h);
        }
    } finally {
        bridge.destroy(ctx.h);
    }
});

test('syncA11y renders positioned_text runs as absolutely positioned spans and links with exact textContent and caret selection', () => {
    const { h, events } = setup();
    let baseAndExtent = null;
    const prevGetSelection = globalThis.getSelection;
    globalThis.getSelection = () => ({
        anchorNode: baseAndExtent?.[0] ?? null,
        setBaseAndExtent(an, ao, fn, fo) { baseAndExtent = [an, ao, fn, fo]; },
        removeAllRanges() { baseAndExtent = null; },
    });
    try {
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'text',
                p: '#0/pdf',
                r: [20, 30, 600, 400],
                s: 14,
                f: ['sans', 400, 17.5, 0, false, 'start'],
                e: true,
                u: [
                    { t: 'Header line\n', r: [10, 20, 88, 14] },
                    { t: 'See ', r: [10, 50, 32, 14] },
                    { t: 'docs', h: 'https://example.com/docs', p: '#0/pdf', i: 0, d: 'Open docs', r: [42, 50, 32, 14] },
                    { t: ' now', r: [74, 50, 32, 14] },
                ],
            },
        ]));
        const p = h.a11yByPath.get('#0/pdf');
        assert.ok(p, 'positioned_text mirror element exists');
        assert.equal(p.tagName, 'P');
        assert.equal(p.children.length, 4);
        assert.equal(p.children[0].tagName, 'SPAN');
        assert.equal(p.children[0].textContent, 'Header line\n');
        assert.match(p.children[0].style.cssText, /position:absolute;left:10px;top:20px;width:88px;height:14px;/);
        assert.equal(p.children[2].tagName, 'A');
        assert.equal(p.children[2].textContent, 'docs');
        assert.equal(p.children[2].getAttribute('aria-description'), 'Open docs');
        assert.match(p.children[2].style.cssText, /position:absolute;left:42px;top:50px;width:32px;height:14px;/);
        assert.equal(
            p.children.map(c => c.textContent).join(''),
            'Header line\nSee docs now',
        );
        // Attach synthetic DOM text nodes on each child (matching real browser textContent) so
        // syncMirrorSelection walks positioned spans & links identically to browsers.
        p.childNodes = p.children;
        for (const child of p.children) {
            child.childNodes = [{ nodeType: 3, nodeValue: child.textContent }];
        }
        bridge.focusA11y(h, JSON.stringify({
            o: 'group',
            t: 'Doc',
            ro: true,
            sel: { ap: '#0/pdf', a: 12, fp: '#0/pdf', f: 20 },
        }));
        assert.deepEqual(baseAndExtent, [
            p.children[0].childNodes[0], 12,
            p.children[2].childNodes[0], 4,
        ]);
        assert.equal(events.length, 0);
    } finally {
        globalThis.getSelection = prevGetSelection;
        bridge.destroy(h);
    }
});

test('multiple embedded islands on one document keep isolated a11y mirrors, focus proxies, ResizeObservers, pointer/copy routing, and clean unmount', async () => {
    const origResizeObserver = globalThis.ResizeObserver;
    const origRafDesc = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRafDesc = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const rafQueue = [];
    Object.defineProperty(globalThis, 'requestAnimationFrame', { value: cb => { rafQueue.push(cb); return rafQueue.length; }, configurable: true, writable: true });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', { value: () => {}, configurable: true, writable: true });
    const observers = [];
    globalThis.ResizeObserver = class FakeResizeObserver {
        constructor(cb) {
            this.cb = cb;
            this.observed = [];
            this.disconnected = false;
            observers.push(this);
        }
        observe(el) { this.observed.push(el); }
        disconnect() { this.disconnected = true; }
        trigger() { if (!this.disconnected) this.cb(); }
    };

    const { doc, body, win, canvas: canvasA, events: eventsA, h: hA } = setup({ embedded: true });
    let hB = null;
    try {
        // Place both canvases inside one shared DOM parent at distinct offsets to prove sibling mirrors never overlap.
        const container = doc.createElement('div');
        body.append(container);
        canvasA.id = 'island-list';
        canvasA.offsetLeft = 10;
        canvasA.offsetTop = 20;
        canvasA.offsetWidth = 300;
        canvasA.offsetHeight = 200;
        canvasA.getBoundingClientRect = () => ({ left: 10, top: 20, right: 310, bottom: 220, width: 300, height: 200 });
        container.append(canvasA);

        const canvasB = doc.createElement('canvas');
        canvasB.id = 'island-board';
        canvasB.offsetLeft = 330;
        canvasB.offsetTop = 20;
        canvasB.offsetWidth = 420;
        canvasB.offsetHeight = 260;
        canvasB.getBoundingClientRect = () => ({ left: 330, top: 20, right: 750, bottom: 280, width: 420, height: 260 });
        container.append(canvasB);

        // Remount island A inside the shared container so its a11y mirror and ResizeObserver bind to container + canvasA.
        bridge.destroy(hA);
        observers.length = 0;
        eventsA.length = 0;
        const eventsB = [];
        const islandA = bridge.mount(canvasA, msg => eventsA.push(JSON.parse(msg)), true, false, false);
        hB = bridge.mount(canvasB, msg => eventsB.push(JSON.parse(msg)), true, false, false);

        try {
            // 1. Isolated [data-rune-a11y] mirrors tagged with each canvas id and positioned over each canvas's box.
            assert.notEqual(islandA.a11y, hB.a11y);
            assert.equal(islandA.a11y.getAttribute('data-rune-canvas-id'), 'island-list');
            assert.equal(hB.a11y.getAttribute('data-rune-canvas-id'), 'island-board');
            assert.equal(islandA.a11y.style.left, '10px');
            assert.equal(islandA.a11y.style.width, '300px');
            assert.equal(hB.a11y.style.left, '330px');
            assert.equal(hB.a11y.style.width, '420px');
            assert.equal(observers.length, 2, 'each embedded island registers its own ResizeObserver');
            assert.deepEqual(observers[0].observed, [canvasA]);
            assert.deepEqual(observers[1].observed, [canvasB]);

            // Resizing canvasB updates only island B's mirror box.
            canvasB.offsetWidth = 500;
            canvasB.offsetHeight = 310;
            observers[1].trigger();
            assert.equal(hB.a11y.style.width, '500px');
            assert.equal(hB.a11y.style.height, '310px');
            assert.equal(islandA.a11y.style.width, '300px');

            // 2. Populating mirrors keeps DOM children strictly isolated per island.
            bridge.syncA11y(islandA, JSON.stringify([{ k: 'button', p: '#0/list-btn', r: [0, 0, 100, 32], t: 'List Item' }]));
            bridge.syncA11y(hB, JSON.stringify([{ k: 'button', p: '#0/board-btn', r: [0, 0, 120, 32], t: 'Board Card' }]));
            assert.equal(islandA.a11yNodes.has('button:#0/list-btn'), true);
            assert.equal(islandA.a11yNodes.has('button:#0/board-btn'), false);
            assert.equal(hB.a11yNodes.has('button:#0/board-btn'), true);
            assert.equal(hB.a11yNodes.has('button:#0/list-btn'), false);

            // 3. Focus proxies have unique per-island DOM IDs (no colliding rune-focus-0 across islands).
            bridge.focusA11y(islandA, JSON.stringify({ o: 'button', t: 'List Item' }));
            bridge.focusA11y(hB, JSON.stringify({ o: 'button', t: 'Board Card' }));
            const activeA = canvasA.getAttribute('aria-activedescendant');
            const activeB = canvasB.getAttribute('aria-activedescendant');
            assert.ok(activeA && activeB);
            assert.notEqual(activeA, activeB, 'sibling islands must not share aria-activedescendant IDs');

            // 4. Independent pointer/modifier/copy routing.
            eventsA.length = 0;
            eventsB.length = 0;
            win.dispatchEvent({ type: 'pointerdown', target: canvasA, pointerId: 1, pointerType: 'mouse', shiftKey: true, ctrlKey: false, altKey: false, metaKey: false });
            win.dispatchEvent({ type: 'pointerup', target: canvasA, pointerId: 1, pointerType: 'mouse', shiftKey: true, ctrlKey: false, altKey: false, metaKey: false });
            assert.equal(eventsA.some(e => e.kind === 'mods' && e.shift === true), true);
            assert.equal(eventsB.length, 0, 'pointerdown on island A must not emit modifier events on island B');

            // Copy only serves the focused island and never hijacks page copy when body is active.
            bridge.syncCopy(islandA, 'from-list');
            bridge.syncCopy(hB, 'from-board');
            const runCopy = () => {
                let copied = null;
                let prevented = false;
                doc.dispatchEvent({
                    type: 'copy',
                    target: doc.activeElement,
                    preventDefault() { prevented = true; },
                    clipboardData: { setData(_, val) { copied = val; } },
                });
                return { copied, prevented };
            };
            doc.activeElement = body;
            assert.deepEqual(runCopy(), { copied: null, prevented: false }, 'embedded islands must not hijack page copy when body is active');
            canvasA.focus();
            assert.deepEqual(runCopy(), { copied: 'from-list', prevented: true });
            canvasB.focus();
            assert.deepEqual(runCopy(), { copied: 'from-board', prevented: true });

            // 5. Focus handoff between islands: focusing island B's text field blurs island A's text field cleanly.
            eventsA.length = 0;
            eventsB.length = 0;
            bridge.sync(islandA, 'field-a', 'alpha', 0, 5, 5, false);
            bridge.activate(islandA);
            assert.equal(doc.activeElement, islandA.textarea);
            islandA.textarea.dispatchEvent({ type: 'focus' });

            bridge.sync(hB, 'field-b', 'beta', 0, 4, 4, false);
            bridge.activate(hB);
            assert.equal(doc.activeElement, hB.textarea);
            doc.dispatchEvent({ type: 'focusin', target: hB.textarea });
            await Promise.resolve();
            assert.equal(eventsA.some(e => e.kind === 'field_blur' && e.key === 'field-a'), true, 'island A blurs when island B takes focus');
            assert.equal(eventsB.some(e => e.kind === 'field_blur'), false, 'island B keeps focus');

            // 6. Live regions and focus proxies created on island A are cleaned up on destroy(islandA),
            //    while island B stays 100% live and functional.
            bridge.announceA11y(islandA, 'List updated', false);
            const liveBeforeUnmount = islandA.live.polite;
            assert.ok(liveBeforeUnmount.parentElement, 'island A live region mounted');

            bridge.destroy(islandA);
            for (const cb of rafQueue.splice(0)) cb();
            assert.equal(liveBeforeUnmount.textContent, '', 'disposed island rAF callback does not populate removed live region');
            assert.equal(observers[0].disconnected, true, 'island A ResizeObserver disconnected on unmount');
            assert.equal(observers[1].disconnected, false, 'island B ResizeObserver stays connected');
            assert.equal(islandA.a11y.parentElement, null, 'island A a11y mirror removed');
            assert.equal(islandA.form.parentElement, null, 'island A hidden form removed');
            assert.equal(islandA.textarea.parentElement, null, 'island A hidden textarea removed');
            assert.equal(liveBeforeUnmount.parentElement, null, 'island A live region removed');
            assert.equal(canvasA.children.length, 0, 'island A focus proxies removed from canvas');
            assert.equal(canvasA.getAttribute('aria-activedescendant'), null, 'island A aria-activedescendant cleared');

            // Island B remains completely intact and responsive after island A unmounts.
            assert.equal(hB.a11y.parentElement, container);
            assert.equal(hB.form.parentElement, body);
            assert.equal(canvasB.getAttribute('aria-activedescendant'), activeB);
            eventsA.length = 0;
            eventsB.length = 0;
            win.dispatchEvent({ type: 'pointerdown', target: canvasB, pointerId: 2, pointerType: 'mouse', shiftKey: false, ctrlKey: true, altKey: false, metaKey: false });
            assert.equal(eventsA.length, 0, 'unmounted island A receives zero events');
            assert.equal(eventsB.some(e => e.kind === 'mods' && e.ctrl === true), true, 'island B still receives events');
            bridge.sync(hB, '', '', 0, 0, 0, false);
            canvasB.focus();
            assert.deepEqual(runCopy(), { copied: 'from-board', prevented: true }, 'island B copy still works');
        } finally {
            bridge.destroy(islandA);
        }
    } finally {
        if (hB) bridge.destroy(hB);
        bridge.destroy(hA);
        globalThis.ResizeObserver = origResizeObserver;
        if (origRafDesc) Object.defineProperty(globalThis, 'requestAnimationFrame', origRafDesc);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRafDesc) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRafDesc);
        else delete globalThis.cancelAnimationFrame;
    }
});

test('automation mode: clearing focus in island A never steals DOM focus from island B mirror textbox', () => {
    const { doc, body, canvas: canvasA, h: hInit } = setup({ embedded: true });
    bridge.destroy(hInit);
    const canvasB = doc.createElement('canvas');
    canvasA.id = 'auto-a';
    canvasB.id = 'auto-b';
    body.append(canvasB);
    const hA = bridge.mount(canvasA, () => {}, true, false, false, 'data-testid', true);
    const hB = bridge.mount(canvasB, () => {}, true, false, false, 'data-testid', true);
    try {
        bridge.syncA11y(hA, JSON.stringify([{ k: 'textbox', g: 'input', p: '#0/a', r: [0, 0, 180, 32], o: 'textbox', t: 'Field A', v: '' }]));
        bridge.syncA11y(hB, JSON.stringify([{ k: 'textbox', g: 'input', p: '#0/b', r: [0, 0, 180, 32], o: 'textbox', t: 'Field B', v: '' }]));
        const inputB = hB.a11yNodes.get('input:#0/b');
        assert.ok(inputB && inputB._autoTextbox);

        bridge.sync(hB, '#0/b', 'typing in B', 0, 11, 11, false, true);
        inputB.focus();
        assert.equal(doc.activeElement, inputB);

        // Island A clears its key while island B's automation textbox is focused: must not steal focus!
        bridge.sync(hA, '', '', 0, 0, 0, false, false);
        assert.equal(doc.activeElement, inputB, 'clearing island A must not steal focus from island B automation textbox');
    } finally {
        bridge.destroy(hA);
        bridge.destroy(hB);
    }
});

test('setFullScreen and toggleFullScreen target documentElement for full-window pages, update strictly from fullscreenchange, and handle rejections and missing APIs', async () => {
    const { events, doc, h } = setup();
    const flushMicrotasks = () => new Promise(r => queueMicrotask(r));
    const root = doc.documentElement;
    const reqCalls = [];
    let exitCalls = 0;
    doc.fullscreenElement = null;
    doc.fullscreenEnabled = true;

    try {
        // 1. Missing APIs are safe no-ops and never flip state optimistically.
        bridge.setFullScreen(h, true);
        bridge.toggleFullScreen(h);
        bridge.setFullScreen(h, false);
        assert.deepEqual(events, []);

        // 2. Rejected requestFullscreen promise is swallowed cleanly without flipping state.
        let unhandled = 0;
        const onUnhandled = () => { unhandled++; };
        process.on('unhandledRejection', onUnhandled);
        try {
            root.requestFullscreen = () => {
                reqCalls.push('reject');
                return Promise.reject(Object.assign(new Error('denied'), { name: 'NotAllowedError' }));
            };
            bridge.setFullScreen(h, true);
            assert.deepEqual(reqCalls, ['reject'], 'requestFullscreen must be called synchronously');
            assert.deepEqual(events, [], 'must not emit fullscreen event optimistically');
            await flushMicrotasks();
            await new Promise(r => setTimeout(r, 0));
            assert.equal(unhandled, 0, 'rejected requestFullscreen must not trigger unhandledRejection');
            assert.deepEqual(events, []);
        } finally {
            process.off('unhandledRejection', onUnhandled);
        }

        // 3. Explicit fullscreenEnabled === false skips calling requestFullscreen.
        reqCalls.length = 0;
        doc.fullscreenEnabled = false;
        bridge.setFullScreen(h, true);
        assert.deepEqual(reqCalls, []);
        doc.fullscreenEnabled = true;

        // 4. Synchronous throw from requestFullscreen is caught cleanly.
        root.requestFullscreen = () => { reqCalls.push('throw'); throw new Error('boom'); };
        bridge.setFullScreen(h, true);
        assert.deepEqual(reqCalls, ['throw']);
        assert.deepEqual(events, []);

        // 5. Enter updates strictly on fullscreenchange; duplicate webkitfullscreenchange is ignored.
        reqCalls.length = 0;
        root.requestFullscreen = () => { reqCalls.push('enter'); return Promise.resolve(); };
        doc.exitFullscreen = () => { exitCalls++; return Promise.resolve(); };
        bridge.toggleFullScreen(h);
        assert.deepEqual(reqCalls, ['enter']);
        assert.deepEqual(events, [], 'still false until fullscreenchange fires');

        doc.fullscreenElement = root;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        doc.dispatchEvent({ type: 'webkitfullscreenchange' });
        assert.deepEqual(events, [{ kind: 'fullscreen', active: true }]);

        // Redundant setFullScreen(true) while already fullscreen is a no-op.
        bridge.setFullScreen(h, true);
        assert.deepEqual(reqCalls, ['enter']);

        // 6. Toggle while fullscreen exits via document.exitFullscreen, updating on fullscreenchange.
        events.length = 0;
        bridge.toggleFullScreen(h);
        assert.equal(exitCalls, 1);
        assert.deepEqual(events, [], 'must not exit optimistically before fullscreenchange');

        doc.fullscreenElement = null;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        assert.deepEqual(events, [{ kind: 'fullscreen', active: false }]);

        // 7. Synchronous fullscreenchange inside requestFullscreen is deferred via h.syncing microtask.
        events.length = 0;
        root.requestFullscreen = () => {
            doc.fullscreenElement = root;
            doc.dispatchEvent({ type: 'fullscreenchange' });
        };
        bridge.setFullScreen(h, true);
        assert.deepEqual(events, [], 're-entrant fullscreenchange must defer while h.syncing is true');
        await flushMicrotasks();
        assert.deepEqual(events, [{ kind: 'fullscreen', active: true }]);
    } finally {
        bridge.destroy(h);
    }
});

test('inline embedded canvases target canvas.parentElement and stay isolated across sibling islands', async () => {
    const { doc, body, canvas: canvasInit, h: hInit } = setup({ embedded: true });
    bridge.destroy(hInit);
    canvasInit.remove();

    const containerA = doc.createElement('div');
    const containerB = doc.createElement('div');
    const canvasA = doc.createElement('canvas');
    const canvasB = doc.createElement('canvas');
    containerA.append(canvasA);
    containerB.append(canvasB);
    body.append(containerA, containerB);

    const eventsA = [];
    const eventsB = [];
    const calls = [];
    doc.fullscreenElement = null;
    doc.fullscreenEnabled = true;
    doc.documentElement.requestFullscreen = () => { calls.push('doc'); };
    containerA.requestFullscreen = () => { calls.push('A'); return Promise.resolve(); };
    containerB.requestFullscreen = () => { calls.push('B'); return Promise.resolve(); };
    doc.exitFullscreen = () => { calls.push('exit'); return Promise.resolve(); };

    const hA = bridge.mount(canvasA, msg => eventsA.push(JSON.parse(msg)), true, false, false);
    const hB = bridge.mount(canvasB, msg => eventsB.push(JSON.parse(msg)), true, false, false);
    try {
        bridge.setFullScreen(hA, true);
        assert.deepEqual(calls, ['A'], 'embedded canvas must fullscreen its container, not documentElement');

        doc.fullscreenElement = containerA;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        assert.deepEqual(eventsA, [{ kind: 'fullscreen', active: true }]);
        assert.deepEqual(eventsB, [], 'sibling island must stay non-fullscreen');

        // Island B requesting exit must NOT exit island A's fullscreen.
        bridge.setFullScreen(hB, false);
        assert.deepEqual(calls, ['A']);

        // Island A exiting calls document.exitFullscreen and clears only island A on fullscreenchange.
        eventsA.length = 0;
        bridge.setFullScreen(hA, false);
        assert.deepEqual(calls, ['A', 'exit']);
        doc.fullscreenElement = null;
        doc.dispatchEvent({ type: 'fullscreenchange' });
        assert.deepEqual(eventsA, [{ kind: 'fullscreen', active: false }]);
        assert.deepEqual(eventsB, []);

        // Pre-fullscreen mount reports active: true on a microtask.
        doc.fullscreenElement = containerB;
        const lateEvents = [];
        const hLate = bridge.mount(canvasB, msg => lateEvents.push(JSON.parse(msg)), true, false, false);
        assert.deepEqual(lateEvents, []);
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(lateEvents, [{ kind: 'fullscreen', active: true }]);
        bridge.destroy(hLate);
    } finally {
        bridge.destroy(hA);
        bridge.destroy(hB);
    }
});

test('app-drawn El::ime_cursor focuses hidden textarea, positions caret, and routes composition/commit without breaking plain keys or copy', async () => {
    const { doc, canvas, events, h } = setup();
    try {
        // Place canvas in focus (normal post-boot state).
        canvas.focus();
        assert.equal(doc.activeElement, canvas);

        // Position caret and enable appIme (key === '', appIme === true).
        bridge.syncCaret(h, 42, 64, 2, 18);
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, h.textarea, 'appIme must focus hidden textarea when canvas holds focus');
        assert.equal(h.textarea.inert, false);
        assert.equal(h.input.inert, true);
        assert.equal(h.password.inert, true);
        assert.equal(h.textarea.getAttribute('autocapitalize'), 'off');
        assert.equal(h.textarea.getAttribute('autocorrect'), 'off');
        assert.equal(h.textarea.getAttribute('autocomplete'), 'off');
        assert.equal(h.textarea.spellcheck, false);
        assert.equal(h.textarea.style.left, '42px');
        assert.equal(h.textarea.style.top, '64px');
        assert.equal(h.textarea.style.width, '2px');
        assert.equal(h.textarea.style.height, '18px');

        // Enabled notification arrives once (deferred microtask during sync).
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'enabled' }]);
        events.length = 0;

        // Repeated activate() must not emit a duplicate enabled event.
        bridge.activate(h);
        assert.equal(events.length, 0);

        // Plain hardware key is prevented and forwarded once as Key without releasing textarea focus.
        let keyPrevented = false;
        h.textarea.dispatchEvent({
            type: 'keydown',
            key: 'a',
            code: 'KeyA',
            isComposing: false,
            preventDefault() { keyPrevented = true; },
        });
        assert.equal(keyPrevented, true);
        assert.equal(doc.activeElement, h.textarea, 'plain key in appIme must keep textarea focused');
        assert.deepEqual(events, [{
            kind: 'key', key: 'a', code: 'KeyA',
            shift: false, ctrl: false, alt: false, meta: false, repeat: false,
        }]);
        events.length = 0;

        // Dead key stays un-prevented so browser native composition runs.
        let deadPrevented = false;
        h.textarea.dispatchEvent({
            type: 'keydown',
            key: 'Dead',
            code: 'KeyE',
            altKey: true,
            isComposing: false,
            preventDefault() { deadPrevented = true; },
        });
        assert.equal(deadPrevented, false);
        assert.equal(events.length, 0);

        // CJK / CDP Input.imeSetComposition sequence: compositionstart -> compositionupdate -> input -> compositionend.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: '日本' });
        h.textarea._value = '日本';
        h.textarea.selectionStart = 0;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '日本', isComposing: true });
        // Escape during active composition must NOT be prevented or sent to on_key.
        let escPrevented = false;
        h.textarea.dispatchEvent({
            type: 'keydown',
            key: 'Escape',
            code: 'Escape',
            isComposing: false,
            preventDefault() { escPrevented = true; },
        });
        assert.equal(escPrevented, false);
        // Same-target sync() mid-composition preserves active composition state and textarea value.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(h.composing, true);
        assert.equal(h.textarea.value, '日本');

        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '日本', start: 0, end: 1 }]);
        events.length = 0;

        // Selection change within preedit (clause move) emits updated range and deduplicates repeats.
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 2;
        h.textarea.dispatchEvent({ type: 'select' });
        h.textarea.dispatchEvent({ type: 'select' });
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '日本', start: 1, end: 2 }]);
        events.length = 0;

        // Confirm composition + Safari trailing insertFromComposition must emit commit once and empty textarea.
        h.textarea.dispatchEvent({ type: 'compositionend', data: '日本' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertFromComposition', data: '日本', isComposing: false });
        assert.equal(h.textarea.value, '');
        assert.equal(h.composing, false);
        assert.deepEqual(events, [{ kind: 'ime', phase: 'commit', text: '日本' }]);
        events.length = 0;
        await new Promise(r => queueMicrotask(r));

        // compositionupdate without input still emits preedit on microtask; empty compositionend cancels once.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: '´' });
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '´', start: 1, end: 1 }]);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionend', data: '' });
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '' }]);
        events.length = 0;

        // CDP Input.insertText / emoji picker via cancelable beforeinput emits commit without dropping focus.
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'insertText', data: 'hello 😀' }), true);
        assert.equal(doc.activeElement, h.textarea);
        assert.deepEqual(events, [{ kind: 'ime', phase: 'commit', text: 'hello 😀' }]);
        events.length = 0;

        // Non-cancelable beforeinput falls through to input listener and commits once.
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'insertReplacementText', data: 'é', cancelable: false }), false);
        h.textarea._value = 'é';
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertReplacementText', data: 'é', isComposing: false });
        assert.equal(h.textarea.value, '');
        assert.deepEqual(events, [{ kind: 'ime', phase: 'commit', text: 'é' }]);
        events.length = 0;

        // Soft-keyboard delete in appIme sends Backspace and preserves textarea focus.
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'deleteContentBackward' }), true);
        assert.equal(doc.activeElement, h.textarea);
        assert.deepEqual(events, [{
            kind: 'key', key: 'Backspace', code: 'Backspace',
            shift: false, ctrl: false, alt: false, meta: false, repeat: false,
        }]);
        events.length = 0;

        // Copy event for selectable / caret_browsing copyText still works while textarea holds appIme focus.
        bridge.syncCopy(h, 'selected text');
        let copied = '';
        let copyPrevented = false;
        doc.dispatchEvent({
            type: 'copy',
            clipboardData: { setData(mime, data) { if (mime === 'text/plain') copied = data; } },
            preventDefault() { copyPrevented = true; },
        });
        assert.equal(copyPrevented, true);
        assert.equal(copied, 'selected text');

        // Keyboard visualViewport shift activates for appIme.
        bridge.syncCaret(h, 42, 520, 2, 20);
        bridge.syncVisualViewport(h, 0, 400, 800);
        assert.ok(h.keyboardShiftY > 0, 'keyboardShift must lift covered appIme caret');

        // Transitioning appIme -> built-in text_input restores field semantics and emits disabled once.
        bridge.sync(h, 'field', 'abc', 0, 3, 3, false, false, 'text', '', '', false, '', '', '', false);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.textarea.value, 'abc');
        assert.equal(h.textarea.getAttribute('autocapitalize'), 'sentences');
        assert.equal(h.textarea.getAttribute('autocorrect'), 'on');
        assert.equal(h.textarea.spellcheck, true);
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'disabled' }]);
        events.length = 0;

        // Transitioning built-in text_input -> appIme keeps textarea focused, empties it, emits enabled.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.textarea.value, '');
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'enabled' }]);
        events.length = 0;

        // Turning appIme off returns focus to canvas, parks textarea, and emits disabled.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false);
        assert.equal(doc.activeElement, canvas);
        assert.equal(h.textarea.inert, true);
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'disabled' }]);
    } finally {
        bridge.destroy(h);
    }
});

test('appIme external blur emits disabled without field_blur, cancelIme clears state, and page/embedded isolation holds', async () => {
    const { doc, body, canvas, events, h } = setup({ embedded: true });
    const outside = doc.createElement('input');
    body.append(outside);
    try {
        // When another DOM element holds focus on an embedded page, sync(appIme=true) must not steal it.
        outside.focus();
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, outside);
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, []);

        // User gesture (activate) focuses textarea and emits enabled.
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea);
        assert.deepEqual(events, [{ kind: 'ime', phase: 'enabled' }]);
        events.length = 0;

        // Start a composition, then cancelIme clears composition state and textarea value.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea._value = 'に';
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'に', isComposing: true });
        events.length = 0;
        bridge.cancelIme(h);
        assert.equal(h.composing, false);
        assert.equal(h.textarea.value, '');

        // External blur moving focus to outside input emits ime disabled and never sends field_blur.
        outside.focus();
        await new Promise(r => queueMicrotask(r));
        assert.deepEqual(events, [{ kind: 'ime', phase: 'disabled' }]);
        assert.equal(events.some(e => e.kind === 'field_blur'), false);
    } finally {
        bridge.destroy(h);
    }
});

test('compositioncancel clears stuck composing without committing, and initial empty appIme preedit emits once', async () => {
    const { events, h } = setup();
    try {
        // Built-in text input: compositioncancel restores DOM value and selection, clears
        // h.composing, drops queued compositionupdate microtask, and emits empty preedit + sync.
        bridge.sync(h, 'field', 'hello', 0, 2, 2, false);
        bridge.activate(h);
        events.length = 0;

        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'heかllo';
        h.textarea.selectionStart = 3;
        h.textarea.selectionEnd = 3;
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'か' });
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
        await Promise.resolve();
        assert.equal(h.composing, false);
        assert.equal(h.textarea.value, 'hello');
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 2);
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'hello', start: 2, end: 2, text: '', anchor: 2, focus: 2 },
            { kind: 'sync' },
        ]);
        // Duplicate/idle compositioncancel is a no-op.
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
        assert.deepEqual(events, []);

        // appIme: initial empty preedit (with no prior non-empty preedit) emits once, and
        // subsequent duplicate empty preedits are suppressed.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.activate(h);
        await Promise.resolve();
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea._value = '';
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '', isComposing: true });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '', isComposing: true });
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '' }]);
        events.length = 0;

        // appIme: compositioncancel without compositionend clears state and emits empty preedit once.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea._value = 'に';
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'に' });
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
        h.textarea.dispatchEvent({ type: 'compositionend', data: '' });
        await Promise.resolve();
        assert.equal(h.composing, false);
        assert.equal(h.textarea.value, '');
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '' }]);
        events.length = 0;

        // appIme: compositionupdate('') with no prior compositionstart also emits empty preedit once.
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: '' });
        await Promise.resolve();
        assert.deepEqual(events, [{ kind: 'ime', phase: 'preedit', text: '' }]);
    } finally {
        bridge.destroy(h);
    }
});

test('appIme activates in document (page) mode on user gesture and stays parked when disabled', () => {
    const { doc, body, events, h } = setup({ page: true });
    try {
        doc.activeElement = body;
        bridge.activate(h);
        assert.equal(doc.activeElement, body, 'page mode without key or appIme leaves focus alone');

        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea, 'page mode with appIme focuses hidden textarea');
        assert.deepEqual(events, [{ kind: 'ime', phase: 'enabled' }]);
    } finally {
        bridge.destroy(h);
    }
});

test('appIme leaves Ctrl+V and Cmd+V un-prevented so native paste reaches on_paste without breaking other chords or stray proxies', () => {
    const { doc, canvas, events, h } = setup();
    try {
        canvas.focus();
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, h.textarea);
        events.length = 0;

        // Ctrl+V, Cmd+V, and uppercase Ctrl+Shift+V / CapsLock stay un-prevented with no synthetic keydown.
        for (const extra of [
            { key: 'v', code: 'KeyV', ctrlKey: true },
            { key: 'v', code: 'KeyV', metaKey: true },
            { key: 'V', code: 'KeyV', ctrlKey: true, shiftKey: true },
            { key: 'V', code: 'KeyV', metaKey: true, shiftKey: true },
        ]) {
            assert.equal(dispatchKeydown(h.textarea, extra), false, `appIme must not prevent ${JSON.stringify(extra)}`);
            assert.equal(doc.activeElement, h.textarea);
        }
        assert.deepEqual(events, []);

        // Following native paste event is prevented on the DOM textarea and forwarded to Rune.
        let pastePrevented = false;
        h.textarea.dispatchEvent({
            type: 'paste',
            clipboardData: {
                getData(mime) {
                    if (mime === 'text/plain') return 'pasted text';
                    if (mime === 'text/html') return '<b>pasted text</b>';
                    return '';
                },
                items: [],
                files: [],
            },
            preventDefault() { pastePrevented = true; },
        });
        assert.equal(pastePrevented, true);
        assert.equal(h.textarea.value, '');
        assert.equal(doc.activeElement, h.textarea);
        assert.deepEqual(events, [{
            kind: 'paste',
            text: 'pasted text',
            html: '<b>pasted text</b>',
            image: false,
            files: [],
        }]);
        events.length = 0;

        // AltGr+V is not a paste chord; it stays prevented and forwards as a printable key.
        assert.equal(dispatchKeydown(h.textarea, {
            key: 'v',
            code: 'KeyV',
            ctrlKey: true,
            altKey: true,
            getModifierState: mod => mod === 'AltGraph',
        }), true);
        assert.equal(events.length, 1);
        assert.equal(events[0].key, 'v');
        events.length = 0;

        // Cut (Ctrl+X) and editing chords (Ctrl+A) remain prevented and forwarded; Ctrl+R stays browser-owned.
        assert.equal(dispatchKeydown(h.textarea, { key: 'x', code: 'KeyX', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(h.textarea, { key: 'a', code: 'KeyA', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(h.textarea, { key: 'r', code: 'KeyR', ctrlKey: true }), false);
        assert.deepEqual(events.map(e => e.key), ['x', 'a', 'r']);
        assert.equal(doc.activeElement, h.textarea);
        events.length = 0;

        // Plain Ctrl+C stays un-prevented when unused (so selectable copy works) and stays prevented if consumed without copyText.
        bridge.syncCopy(h, '');
        assert.equal(dispatchKeydown(h.textarea, { key: 'c', code: 'KeyC', ctrlKey: true }), false);
        assert.equal(events.length, 1);
        events.length = 0;

        // While appIme owns textarea, stray input/password proxies still forward Ctrl+V and ignore paste.
        for (const stray of [h.input, h.password]) {
            events.length = 0;
            stray._inert = false;
            doc.activeElement = stray;
            assert.equal(dispatchKeydown(stray, { key: 'v', code: 'KeyV', ctrlKey: true }), true, stray.tagName);
            assert.deepEqual(events.map(e => e.key), ['v']);
            events.length = 0;
            let strayPastePrevented = false;
            stray.dispatchEvent({
                type: 'paste',
                clipboardData: { getData: () => 'ignored', items: [], files: [] },
                preventDefault() { strayPastePrevented = true; },
            });
            assert.equal(strayPastePrevented, false);
            assert.deepEqual(events, []);
        }

        // After appIme turns off, stray textarea proxy resumes preventing/forwarding Ctrl+V and returning focus to canvas.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false);
        events.length = 0;
        h.textarea._inert = false;
        doc.activeElement = h.textarea;
        assert.equal(dispatchKeydown(h.textarea, { key: 'v', code: 'KeyV', ctrlKey: true }), true);
        assert.equal(doc.activeElement, canvas);
        assert.deepEqual(events.map(e => e.key), ['v']);
        events.length = 0;
        let inactivePastePrevented = false;
        h.textarea.dispatchEvent({
            type: 'paste',
            clipboardData: { getData: () => 'ignored', items: [], files: [] },
            preventDefault() { inactivePastePrevented = true; },
        });
        assert.equal(inactivePastePrevented, false);
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
    }
});

test('appIme Ctrl+C stays prevented when consumed without copyText and un-prevented when copyText is set', () => {
    const { doc, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    let h = null;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        if (ev.kind === 'key' && ev.key === 'c' && h) bridge.syncKey(h, true);
    }, false, false, false);
    try {
        canvas.focus();
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.syncCopy(h, '');
        assert.equal(dispatchKeydown(h.textarea, { key: 'c', code: 'KeyC', ctrlKey: true }), true);
        bridge.syncCopy(h, 'selectable copy');
        assert.equal(dispatchKeydown(h.textarea, { key: 'c', code: 'KeyC', ctrlKey: true }), false);
        assert.equal(doc.activeElement, h.textarea);
    } finally {
        bridge.destroy(h);
    }
});

test('navigatorPlatformHint encodes userAgentData, platform, userAgent, mobile flag and strips unit separators', () => {
    assert.equal(bridge.navigatorPlatformHint(null), '\x1f\x1f\x1f0');
    assert.equal(
        bridge.navigatorPlatformHint({
            userAgentData: { platform: 'Linux', mobile: false },
            platform: 'Linux x86_64',
            userAgent: 'Mozilla/5.0 (X11; Linux x86_64)',
        }),
        'Linux\x1fLinux x86_64\x1fMozilla/5.0 (X11; Linux x86_64)\x1f0',
    );
    assert.equal(
        bridge.navigatorPlatformHint({
            userAgentData: { platform: 'Android', mobile: true },
            platform: 'Linux armv8l',
            userAgent: 'Mozilla/5.0 (Linux; Android 15)',
        }),
        'Android\x1fLinux armv8l\x1fMozilla/5.0 (Linux; Android 15)\x1f1',
    );
    assert.equal(
        bridge.navigatorPlatformHint({
            platform: 'Win\x1f32',
            userAgent: 'UA\x1fX',
        }),
        '\x1fWin 32\x1fUA X\x1f0',
    );
});

test('middle-click autoscroll suppresses Linux primary-selection paste, prevents canvas auxclick, preserves idle link middle-click, and forwards cancelling events', async () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 300, right: 400, bottom: 300 });
    body.append(canvas);
    const events = [];
    const canvasPtrEvents = [];
    canvas.addEventListener('pointerdown', ev => canvasPtrEvents.push(['down', ev.button, ev.pointerId]));
    canvas.addEventListener('pointerup', ev => canvasPtrEvents.push(['up', ev.button, ev.pointerId]));

    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), false, false, false);
    const makePaste = text => {
        let prevented = false;
        const ev = {
            type: 'paste',
            clipboardData: { getData: mime => (mime === 'text/plain' ? text : ''), items: [], files: [] },
            preventDefault() { prevented = true; },
        };
        return { ev, get prevented() { return prevented; } };
    };
    const makeBeforeInput = inputType => {
        let prevented = false;
        const ev = { type: 'beforeinput', inputType, isComposing: false, preventDefault() { prevented = true; } };
        return { ev, get prevented() { return prevented; } };
    };
    const makeMouse = (type, button, extra = {}) => {
        let prevented = false;
        const ev = { type, button, pointerType: 'mouse', pointerId: 1, clientX: 50, clientY: 50, preventDefault() { prevented = true; }, ...extra };
        return { ev, get prevented() { return prevented; } };
    };
    try {
        // Focus a Rune text field so the hidden textarea is active.
        bridge.sync(h, 'msg', 'hi', 0, 2, 2, false, false, 'text', '', '', false, '', '', '', false);
        bridge.activate(h);
        events.length = 0;

        // 1. Canvas auxclick with button === 1 is prevented; non-middle auxclick is left alone.
        const midAux = makeMouse('auxclick', 1, { target: canvas });
        canvas.dispatchEvent(midAux.ev);
        assert.equal(midAux.prevented, true, 'canvas middle auxclick prevented');
        const rightAux = makeMouse('auxclick', 2, { target: canvas });
        canvas.dispatchEvent(rightAux.ev);
        assert.equal(rightAux.prevented, false, 'canvas non-middle auxclick untouched');

        // 2. Hidden IME field blocks middle pointerdown/mousedown/auxclick directly.
        for (const type of ['pointerdown', 'mousedown', 'auxclick']) {
            const m = makeMouse(type, 1, { target: h.textarea });
            h.textarea.dispatchEvent(m.ev);
            assert.equal(m.prevented, true, `field middle ${type} prevented`);
        }

        // 3. Idle paste into focused field works normally.
        const pIdle = makePaste('normal');
        h.textarea.dispatchEvent(pIdle.ev);
        assert.equal(pIdle.prevented, true);
        assert.deepEqual(events.filter(e => e.kind === 'paste').map(e => e.text), ['normal']);
        events.length = 0;

        // 4. Mirror link can be hovered and middle-clicked normally when autoscroll is inactive.
        bridge.syncA11y(h, JSON.stringify([{
            k: 'text', p: '#0/docs', r: [20, 20, 120, 30], t: 'Docs',
            u: [{ t: 'Docs', h: 'https://example.com', p: '#0/docs', i: 0 }],
        }]));
        const link = h.a11y.querySelectorAll('a[href]')[0];
        link.getClientRects = () => [{ left: 20, top: 20, width: 120, height: 30, right: 140, bottom: 50 }];
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 40, clientY: 30 });
        assert.equal(h.hoverLink, link, 'link armed on hover when idle');
        const idleLinkDown = makeMouse('pointerdown', 1, { target: link, clientX: 40, clientY: 30 });
        h.a11y.dispatchEvent(idleLinkDown.ev);
        assert.equal(idleLinkDown.prevented, false, 'idle middle-click on link stays with browser');
        const idleLinkAux = makeMouse('auxclick', 1, { target: link, clientX: 40, clientY: 30 });
        h.a11y.dispatchEvent(idleLinkAux.ev);
        assert.equal(idleLinkAux.prevented, false, 'idle middle auxclick on link stays with browser');

        // 5. Starting autoscroll disarms the hover link and blocks arming links while latched (buttons === 0).
        bridge.syncAutoscroll(h, true);
        assert.equal(h.hoverLink, null, 'syncAutoscroll(true) disarms active hover link');
        canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 45, clientY: 30 });
        assert.equal(h.hoverLink, null, 'latched autoscroll does not arm links on hover');

        // 6. While autoscroll is active, Linux primary-selection paste & beforeinput insertFromPaste are suppressed.
        const biActive = makeBeforeInput('insertFromPaste');
        h.textarea.dispatchEvent(biActive.ev);
        assert.equal(biActive.prevented, true, 'insertFromPaste prevented while autoscroll active');
        const pActive = makePaste('primary-sel');
        h.textarea.dispatchEvent(pActive.ev);
        assert.equal(pActive.prevented, true);
        assert.deepEqual(events.filter(e => e.kind === 'paste'), [], 'paste not forwarded during autoscroll');

        // 7. While autoscroll is active, field keydown forwards printable keys and Ctrl+V with preventDefault to cancel.
        assert.equal(dispatchKeydown(h.textarea, { key: 'Shift', code: 'ShiftLeft' }), false, 'bare modifier ignored');
        assert.equal(dispatchKeydown(h.textarea, { key: 'a', code: 'KeyA' }), true, 'printable key prevented and forwarded');
        assert.equal(dispatchKeydown(h.textarea, { key: 'v', code: 'KeyV', ctrlKey: true }), true, 'Ctrl+V prevented and forwarded while active');
        assert.deepEqual(events.filter(e => e.kind === 'key').map(e => e.key), ['a', 'v']);
        events.length = 0;

        // 8. Ending autoscroll via a second middle-click held past a macrotask still suppresses paste on release.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, button: 1, pointerType: 'mouse', pointerId: 7 });
        bridge.syncAutoscroll(h, false);
        // Trailing synchronous paste right after release is suppressed.
        const pSync = makePaste('primary-sync');
        h.textarea.dispatchEvent(pSync.ev);
        assert.equal(pSync.prevented, true);
        assert.deepEqual(events.filter(e => e.kind === 'paste'), [], 'sync paste suppressed right after autoscroll ends');
        // Wait for macrotask while second middle button is still held.
        await new Promise(r => setTimeout(r, 0));
        // Releasing that middle button re-arms suppression for its trailing auxclick/paste.
        win.dispatchEvent({ type: 'pointerup', target: canvas, button: 1, pointerType: 'mouse', pointerId: 7 });
        const pUp = makePaste('primary-after-hold');
        h.textarea.dispatchEvent(pUp.ev);
        assert.equal(pUp.prevented, true);
        assert.deepEqual(events.filter(e => e.kind === 'paste'), [], 'paste after held-cancel middle release suppressed');

        // 9. Immediate Ctrl+V clears suppression right away without waiting for setTimeout(0).
        assert.equal(dispatchKeydown(h.textarea, { key: 'v', code: 'KeyV', ctrlKey: true }), false);
        const pCtrlV = makePaste('clipboard-paste');
        h.textarea.dispatchEvent(pCtrlV.ev);
        assert.deepEqual(events.filter(e => e.kind === 'paste').map(e => e.text), ['clipboard-paste']);
        events.length = 0;

        // 10. Clicking a mirrored link while autoscroll is active prevents default, forwards down+up, and suppresses click.
        canvasPtrEvents.length = 0;
        bridge.syncAutoscroll(h, true);
        const activeLinkDown = makeMouse('pointerdown', 0, { target: link, pointerId: 9, clientX: 40, clientY: 30 });
        h.a11y.dispatchEvent(activeLinkDown.ev);
        assert.equal(activeLinkDown.prevented, true, 'mirror pointerdown prevented during autoscroll');
        win.dispatchEvent({ type: 'pointerup', target: link, button: 0, pointerType: 'mouse', pointerId: 9, clientX: 40, clientY: 30 });
        assert.deepEqual(canvasPtrEvents, [['down', 0, 9], ['up', 0, 9]], 'forwarded cancelling press + release to canvas');
        let clickPrevented = false;
        h.a11y.dispatchEvent({ type: 'click', target: link, preventDefault() { clickPrevented = true; } });
        assert.equal(clickPrevented, true, 'link click suppressed when dismissing autoscroll');

        // 11. Window blur clears autoscroll and paste suppression cleanly.
        win.dispatchEvent({ type: 'blur' });
        assert.equal(h.autoscroll, false);
        assert.equal(h.suppressMiddlePaste, false);
        assert.equal(h.middleDownInAutoscroll, false);
    } finally {
        bridge.destroy(h);
    }
});

test('takePointerTelemetry and takeTouchTelemetry capture W3C Pointer Events Level 3 pen, mouse, and touch fields', () => {
    const { win, canvas, h } = setup();
    const out = new Float64Array(10);
    try {
        assert.equal(bridge.takePointerTelemetry(h, false, out), false);
        assert.ok(Number.isNaN(out[0]));

        // Pen pointerdown with full telemetry + barrel button (buttons bit 1 = 2).
        win.dispatchEvent({
            type: 'pointerdown',
            target: canvas,
            pointerType: 'pen',
            pointerId: 14,
            pressure: 0.625,
            tiltX: 22,
            tiltY: -15,
            twist: 135,
            width: 4,
            height: 3,
            tangentialPressure: 0.25,
            button: 0,
            buttons: 3,
            timeStamp: 100,
        });
        assert.equal(bridge.takePointerTelemetry(h, false, out), true);
        assert.equal(out[0], 2); // pen
        assert.equal(out[1], 14);
        assert.equal(out[2], 0.625);
        assert.equal(out[3], 22);
        assert.equal(out[4], -15);
        assert.equal(out[5], 135);
        assert.equal(out[6], 4);
        assert.equal(out[7], 3);
        assert.equal(out[8], 0.25);
        assert.equal(out[9], 2); // barrel

        // Coalesced pen pointermove drains in FIFO order with eraser flag (buttons bit 5 = 32).
        win.dispatchEvent({
            type: 'pointermove',
            target: canvas,
            pointerType: 'pen',
            pointerId: 14,
            button: -1,
            buttons: 32,
            timeStamp: 120,
            getCoalescedEvents: () => [
                { pressure: 0.4, tiltX: 10, tiltY: 5, twist: 10, width: 2, height: 2, tangentialPressure: 0 },
                { pressure: 0.8, tiltX: 18, tiltY: 9, twist: 20, width: 3, height: 3, tangentialPressure: -0.5 },
            ],
        });
        assert.equal(bridge.takePointerTelemetry(h, true, out), true);
        assert.equal(out[2], 0.4);
        assert.ok(Number.isNaN(out[8]), 'zero tangentialPressure omitted');
        assert.equal(out[9], 1); // eraser
        assert.equal(bridge.takePointerTelemetry(h, true, out), true);
        assert.equal(out[2], 0.8);
        assert.equal(out[8], -0.5);
        assert.equal(out[9], 1);

        // Mouse reports kind 0 with NaN synthetic pressure and contact size.
        win.dispatchEvent({
            type: 'pointerdown',
            target: canvas,
            pointerType: 'mouse',
            pointerId: 1,
            pressure: 0.5,
            width: 1,
            height: 1,
            button: 0,
            buttons: 1,
            timeStamp: 150,
        });
        assert.equal(bridge.takePointerTelemetry(h, false, out), true);
        assert.equal(out[0], 0);
        assert.equal(out[1], 1);
        assert.ok(Number.isNaN(out[2]));
        assert.ok(Number.isNaN(out[6]));
        assert.ok(Number.isNaN(out[7]));

        // Touch telemetry travels alongside timestamp.
        win.dispatchEvent({
            type: 'pointerdown',
            target: canvas,
            pointerType: 'touch',
            pointerId: 9,
            pressure: 0.75,
            width: 24,
            height: 20,
            timeStamp: 50,
        });
        const ts = bridge.takeTouchTelemetry(h, 9, out);
        assert.equal(typeof ts, 'number');
        assert.equal(out[0], 1);
        assert.equal(out[1], 9);
        assert.equal(out[2], 0.75);
        assert.equal(out[6], 24);
        assert.equal(out[7], 20);
    } finally {
        bridge.destroy(h);
    }
});


test('clickThroughEmpty mounts with pointer-events:none, preserves host focus, transitions cleanly without flicker, and restores on destroy', async () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostBtn = doc.createElement('button');
    body.append(hostBtn);
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 10, top: 20, width: 400, height: 300, right: 410, bottom: 320 });
    let peValue = 'auto';
    let peWrites = 0;
    Object.defineProperty(canvas.style, 'pointerEvents', {
        configurable: true,
        get() { return peValue; },
        set(v) { peValue = v; peWrites++; },
    });
    body.append(canvas);

    const events = [];
    const forwarded = [];
    canvas.addEventListener('pointermove', ev => forwarded.push({ type: ev.type, x: ev.offsetX, y: ev.offsetY }));

    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), false, false, false, 'data-testid', false, true);
    try {
        assert.equal(canvas.style.pointerEvents, 'none', 'starts in pass-through mode');
        await Promise.resolve();
        assert.equal(doc.activeElement, body, 'clickThroughEmpty full-viewport overlay must not steal initial focus from host page');

        // Sync button rect [100, 50, 220, 90] in canvas-local CSS points (viewport [110..230, 70..110]).
        // Verify Float32Array is copied out of caller buffer (subsequent mutation must not corrupt hit rects).
        const src = new Float32Array([100, 50, 220, 90]);
        bridge.syncClickThrough(h, false, src);
        src.fill(0);
        assert.equal(canvas.style.pointerEvents, 'none');

        const writesBefore = peWrites;
        // Move over empty region -> stays pointer-events:none with zero style writes and zero forwarding.
        win.dispatchEvent({ type: 'pointermove', target: hostBtn, pointerType: 'mouse', pointerId: 1, clientX: 30, clientY: 40 });
        assert.equal(canvas.style.pointerEvents, 'none');
        assert.equal(peWrites, writesBefore);
        assert.equal(forwarded.length, 0);

        // Move into button rect (local 150, 70 => client 160, 90) -> flips to auto and forwards move to canvas.
        win.dispatchEvent({ type: 'pointermove', target: hostBtn, pointerType: 'mouse', pointerId: 1, clientX: 160, clientY: 90 });
        assert.equal(canvas.style.pointerEvents, 'auto');
        assert.equal(peWrites, writesBefore + 1);
        assert.deepEqual(forwarded, [{ type: 'pointermove', x: 150, y: 70 }]);

        // Move within the same button rect -> zero redundant style writes (no flicker).
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'mouse', pointerId: 1, clientX: 170, clientY: 95 });
        assert.equal(canvas.style.pointerEvents, 'auto');
        assert.equal(peWrites, writesBefore + 1);

        // Move off button into empty canvas space -> flips to none and emits deferred leave.
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'mouse', pointerId: 1, clientX: 310, clientY: 95 });
        assert.equal(canvas.style.pointerEvents, 'none');
        assert.equal(peWrites, writesBefore + 2);
        await Promise.resolve();
        assert.ok(events.some(e => e.kind === 'leave'), 'leaving Rune hit rect notifies runtime');

        // Moving back onto button then leaving browser viewport (pointerout relatedTarget=null) resets to none.
        win.dispatchEvent({ type: 'pointermove', target: hostBtn, pointerType: 'mouse', pointerId: 1, clientX: 160, clientY: 90 });
        assert.equal(canvas.style.pointerEvents, 'auto');
        win.dispatchEvent({ type: 'pointerout', target: canvas, relatedTarget: null });
        assert.equal(canvas.style.pointerEvents, 'none');
    } finally {
        bridge.destroy(h);
    }
    assert.equal(canvas.style.pointerEvents, 'auto', 'destroy restores original canvas pointer-events');
});

test('clickThroughEmpty pins pointer-events:auto during active drag, capture, and popup menu then releases cleanly', async () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostEl = doc.createElement('div');
    body.append(hostEl);
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 400, right: 500, bottom: 400 });
    body.append(canvas);

    const events = [];
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), false, false, false, 'data-testid', false, true);
    try {
        bridge.syncClickThrough(h, false, new Float32Array([40, 40, 140, 80]));
        // Hover button -> auto.
        win.dispatchEvent({ type: 'pointermove', target: hostEl, pointerType: 'mouse', pointerId: 1, clientX: 80, clientY: 60 });
        assert.equal(canvas.style.pointerEvents, 'auto');

        // Start press/drag on canvas + Rust capture flag.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 1, clientX: 80, clientY: 60 });
        bridge.syncClickThrough(h, true, new Float32Array([40, 40, 140, 80]));

        // Drag far out into empty canvas region -> stays auto with zero flicker.
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'mouse', pointerId: 1, buttons: 1, clientX: 400, clientY: 320 });
        assert.equal(canvas.style.pointerEvents, 'auto', 'active drag over empty space stays intercepting');

        // Release in empty space: Rust clears capture, then window bubble finishes pressedPointers -> flips to none.
        bridge.syncClickThrough(h, false, new Float32Array([40, 40, 140, 80]));
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 0, clientX: 400, clientY: 320 });
        assert.equal(canvas.style.pointerEvents, 'none', 'releasing drag over empty space returns to pass-through');

        // DOM popup menu over empty space pins canvas to auto while open, lets menu item receive pointerdown, and releases on hideMenu.
        bridge.showMenu(h, JSON.stringify({ items: [{ kind: 'item', id: 'copy', label: 'Copy' }] }), 260, 260, 120, false);
        assert.equal(canvas.style.pointerEvents, 'auto', 'open DOM popup menu keeps canvas capturing');
        const menuEl = h.menu.menus[0].menu;
        const menuDown = {
            type: 'pointerdown', target: menuEl, pointerType: 'mouse', pointerId: 2, button: 0, clientX: 270, clientY: 270,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(menuDown);
        assert.equal(menuDown.propagationStopped, false, 'clicks inside DOM popup menu must not be intercepted');
        bridge.hideMenu(h);
        assert.equal(canvas.style.pointerEvents, 'none', 'closing DOM popup menu restores pass-through over empty space');

        // Stationary cursor under a dynamically appearing/disappearing popover updates synchronously.
        win.dispatchEvent({ type: 'pointermove', target: hostEl, pointerType: 'mouse', pointerId: 1, clientX: 250, clientY: 200 });
        assert.equal(canvas.style.pointerEvents, 'none');
        bridge.syncClickThrough(h, false, new Float32Array([200, 150, 320, 260]));
        assert.equal(canvas.style.pointerEvents, 'auto', 'popover opening under stationary cursor intercepts immediately');
        events.length = 0;
        bridge.syncClickThrough(h, false, new Float32Array([]));
        assert.equal(canvas.style.pointerEvents, 'none', 'popover closing under stationary cursor passes through immediately');
        await Promise.resolve();
        assert.ok(events.some(e => e.kind === 'leave'), 'closing popover under stationary cursor emits deferred leave');
    } finally {
        bridge.destroy(h);
    }
});

test('clickThroughEmpty forwards direct touch/mouse press and wheel on hit rects while passing empty events to host DOM', () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostBtn = doc.createElement('button');
    body.append(hostBtn);
    const canvas = doc.createElement('canvas');
    let canvasTop = 0;
    canvas.getBoundingClientRect = () => ({ left: 0, top: canvasTop, width: 500, height: 400, right: 500, bottom: canvasTop + 400 });
    body.append(canvas);

    const events = [];
    const canvasEvents = [];
    for (const type of ['pointermove', 'pointerdown', 'pointerup', 'wheel']) {
        canvas.addEventListener(type, ev => canvasEvents.push({ type: ev.type, pointerType: ev.pointerType, x: ev.offsetX ?? ev.clientX, y: ev.offsetY ?? ev.clientY }));
    }

    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), true, false, false, 'data-testid', false, true);
    try {
        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));

        // 1. Direct click on empty region passes through untouched to hostBtn.
        const emptyDown = {
            type: 'pointerdown', target: hostBtn, pointerType: 'mouse', pointerId: 1, button: 0, buttons: 1, clientX: 20, clientY: 20,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(emptyDown);
        assert.equal(emptyDown.defaultPrevented, false);
        assert.equal(emptyDown.propagationStopped, false);
        assert.equal(canvas.style.pointerEvents, 'none');
        assert.equal(canvasEvents.length, 0);

        // 2. Direct touch tap on Rune button (no prior hover while pointer-events:none) intercepts cleanly.
        const touchDown = {
            type: 'pointerdown', target: hostBtn, pointerType: 'touch', pointerId: 7, button: 0, buttons: 1, clientX: 150, clientY: 70,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(touchDown);
        assert.equal(touchDown.defaultPrevented, true, 'direct touch tap on Rune rect must not activate host DOM');
        assert.equal(touchDown.propagationStopped, true);
        assert.equal(canvas.style.pointerEvents, 'auto');
        assert.deepEqual(canvasEvents.map(e => e.type), ['pointerdown']);

        // Follow-up touch move & release on original host target continue forwarding to canvas.
        const touchMove = {
            type: 'pointermove', target: hostBtn, pointerType: 'touch', pointerId: 7, button: -1, buttons: 1, clientX: 165, clientY: 72,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(touchMove);
        assert.equal(touchMove.propagationStopped, true);

        const touchUp = {
            type: 'pointerup', target: hostBtn, pointerType: 'touch', pointerId: 7, button: 0, buttons: 0, clientX: 165, clientY: 72,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(touchUp);
        assert.equal(touchUp.propagationStopped, true);
        assert.deepEqual(canvasEvents.map(e => e.type), ['pointerdown', 'pointermove', 'pointerup']);
        assert.equal(canvas.style.pointerEvents, 'none', 'touch release clears hover so canvas returns to pass-through');

        // Synthetic compatibility click on hostBtn right after intercepted tap is suppressed.
        const compatClick = {
            type: 'click', target: hostBtn, defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(compatClick);
        assert.equal(compatClick.defaultPrevented, true);
        assert.equal(compatClick.propagationStopped, true);

        // 3. Wheel over empty region passes through without preventDefault; wheel over hit rect forwards to canvas.
        canvasEvents.length = 0;
        const emptyWheel = {
            type: 'wheel', target: hostBtn, clientX: 20, clientY: 20, deltaX: 0, deltaY: 60, deltaMode: 0,
            defaultPrevented: false, preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(emptyWheel);
        assert.equal(emptyWheel.defaultPrevented, false);
        assert.equal(canvasEvents.length, 0);

        const hitWheel = {
            type: 'wheel', target: hostBtn, clientX: 150, clientY: 70, deltaX: 0, deltaY: 60, deltaMode: 0,
            defaultPrevented: false, preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(hitWheel);
        assert.equal(canvas.style.pointerEvents, 'auto');
        assert.equal(hitWheel.defaultPrevented, true, 'wheel over Rune surface prevents host page scroll');
        assert.ok(events.some(e => e.kind === 'hover' && e.x === 150 && e.y === 70));
        assert.equal(canvasEvents.filter(e => e.type === 'wheel').length, 1);

        // 4. Host page scroll moves canvas out from under stationary pointer -> flips to none.
        canvasTop = 200;
        win.dispatchEvent({ type: 'scroll' });
        assert.equal(canvas.style.pointerEvents, 'none', 'scrolling canvas away from stationary pointer restores pass-through');
    } finally {
        bridge.destroy(h);
    }

    // 5. Document mode ignores clickThroughEmpty.
    const docCanvas = doc.createElement('canvas');
    docCanvas.style.pointerEvents = 'auto';
    body.append(docCanvas);
    const docH = bridge.mount(docCanvas, () => {}, false, true, true, 'data-testid', false, true);
    try {
        assert.equal(docH.clickThroughEmpty, false);
        assert.equal(docCanvas.style.pointerEvents, 'auto');
    } finally {
        bridge.destroy(docH);
    }
});

test('clickThroughEmpty prevents touch scroll hijack over hit rects and releases cleanly on touchend/touchcancel/destroy', () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostEl = doc.createElement('div');
    body.append(hostEl);
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 400, right: 500, bottom: 400 });
    body.append(canvas);

    const registered = [];
    const origAdd = win.addEventListener.bind(win);
    const origRemove = win.removeEventListener.bind(win);
    const removed = [];
    win.addEventListener = (name, handler, options) => {
        registered.push({ name, handler, options });
        return origAdd(name, handler, options);
    };
    win.removeEventListener = (name, handler, options) => {
        removed.push({ name, handler, options });
        return origRemove(name, handler, options);
    };

    const h = bridge.mount(canvas, () => {}, false, false, false, 'data-testid', false, true);
    try {
        const tsReg = registered.find(r => r.name === 'touchstart' && r.options?.capture === true && r.options?.passive === false);
        const tmReg = registered.find(r => r.name === 'touchmove' && r.options?.capture === true && r.options?.passive === false);
        assert.ok(tsReg, 'touchstart registered in capture phase with passive:false');
        assert.ok(tmReg, 'touchmove registered in capture phase with passive:false');

        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));

        // Touch over empty region must NOT preventDefault so host page scrolls normally.
        const emptyStart = {
            type: 'touchstart', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 1, clientX: 20, clientY: 20 }],
            touches: [{ identifier: 1, clientX: 20, clientY: 20 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(emptyStart);
        assert.equal(emptyStart.defaultPrevented, false);

        const emptyMove = {
            type: 'touchmove', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 1, clientX: 25, clientY: 60 }],
            touches: [{ identifier: 1, clientX: 25, clientY: 60 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(emptyMove);
        assert.equal(emptyMove.defaultPrevented, false);

        // Touch starting over hit rect calls preventDefault on touchstart and subsequent touchmove (even dragged into empty space).
        const hitStart = {
            type: 'touchstart', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 2, clientX: 150, clientY: 70 }],
            touches: [{ identifier: 2, clientX: 150, clientY: 70 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(hitStart);
        assert.equal(hitStart.defaultPrevented, true, 'touchstart on Rune hit rect prevents host touch-action panning');

        const dragMove = {
            type: 'touchmove', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 2, clientX: 350, clientY: 300 }],
            touches: [{ identifier: 2, clientX: 350, clientY: 300 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(dragMove);
        assert.equal(dragMove.defaultPrevented, true, 'touchmove for tracked touch prevents host scroll');

        // Releasing tracked touch on touchend clears tracking so subsequent touchmove is not prevented.
        win.dispatchEvent({
            type: 'touchend', target: hostEl,
            changedTouches: [{ identifier: 2, clientX: 350, clientY: 300 }],
            touches: [],
        });
        const afterEndMove = {
            type: 'touchmove', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 2, clientX: 360, clientY: 310 }],
            touches: [{ identifier: 2, clientX: 360, clientY: 310 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(afterEndMove);
        assert.equal(afterEndMove.defaultPrevented, false, 'touchend clears tracked touch identifier');

        // Active capture flag catches touchstart even outside hit rect and touchcancel clears it.
        bridge.syncClickThrough(h, true, new Float32Array([100, 50, 220, 90]));
        const capturedStart = {
            type: 'touchstart', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 3, clientX: 10, clientY: 10 }],
            touches: [{ identifier: 3, clientX: 10, clientY: 10 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(capturedStart);
        assert.equal(capturedStart.defaultPrevented, true, 'touchstart prevented while Rune capture is active');
        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));

        win.dispatchEvent({
            type: 'touchcancel', target: hostEl,
            changedTouches: [{ identifier: 3, clientX: 10, clientY: 10 }],
            touches: [],
        });
        const afterCancelMove = {
            type: 'touchmove', target: hostEl, cancelable: true, defaultPrevented: false,
            changedTouches: [{ identifier: 3, clientX: 15, clientY: 20 }],
            touches: [{ identifier: 3, clientX: 15, clientY: 20 }],
            preventDefault() { this.defaultPrevented = true; },
        };
        win.dispatchEvent(afterCancelMove);
        assert.equal(afterCancelMove.defaultPrevented, false, 'touchcancel clears tracked touch identifier');
    } finally {
        bridge.destroy(h);
    }
    assert.ok(removed.some(r => r.name === 'touchstart' && r.options?.capture === true && r.options?.passive === false), 'destroy cleans up touchstart listener');
    assert.ok(removed.some(r => r.name === 'touchmove' && r.options?.capture === true && r.options?.passive === false), 'destroy cleans up touchmove listener');
});

test('clickThroughEmpty suppresses mid-hold contextmenu and post-release click after >500ms hold/drag', () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostBtn = doc.createElement('button');
    body.append(hostBtn);
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 400, right: 500, bottom: 400 });
    body.append(canvas);

    const origPerf = Object.getOwnPropertyDescriptor(globalThis, 'performance');
    let now = 1000;
    Object.defineProperty(globalThis, 'performance', { value: { now: () => now }, configurable: true });
    const h = bridge.mount(canvas, () => {}, false, false, false, 'data-testid', false, true);
    try {
        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));

        const mkEvent = (type, extra = {}) => ({
            type, target: hostBtn, defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
            ...extra,
        });

        // Press over Rune hit rect at t=1000.
        const down = mkEvent('pointerdown', { pointerType: 'touch', pointerId: 9, button: 0, buttons: 1, clientX: 150, clientY: 70 });
        win.dispatchEvent(down);
        assert.equal(down.defaultPrevented, true);

        // Advance >500ms while still held: mid-hold contextmenu on host must be suppressed and must not clear suppression.
        now = 1800;
        const midCtx = mkEvent('contextmenu', { clientX: 150, clientY: 70 });
        win.dispatchEvent(midCtx);
        assert.equal(midCtx.defaultPrevented, true, 'mid-hold contextmenu after >500ms is prevented');
        assert.equal(midCtx.propagationStopped, true, 'mid-hold contextmenu after >500ms stops propagation');

        // A second mid-hold event (e.g. another contextmenu) is still suppressed while pointer stays down.
        now = 2100;
        const midCtx2 = mkEvent('contextmenu', { clientX: 150, clientY: 70 });
        win.dispatchEvent(midCtx2);
        assert.equal(midCtx2.defaultPrevented, true, 'suppression stays armed while pointer remains captured');

        // Release at t=2200 (>1200ms after press): refreshes suppression window for post-release mouseup + click.
        now = 2200;
        const up = mkEvent('pointerup', { pointerType: 'touch', pointerId: 9, button: 0, buttons: 0, clientX: 150, clientY: 70 });
        win.dispatchEvent(up);
        assert.equal(up.defaultPrevented, true);

        now = 2201;
        const postMouseUp = mkEvent('mouseup', { button: 0, clientX: 150, clientY: 70 });
        win.dispatchEvent(postMouseUp);
        assert.equal(postMouseUp.defaultPrevented, true);
        assert.equal(postMouseUp.propagationStopped, true);

        now = 2202;
        const postClick = mkEvent('click', { button: 0, clientX: 150, clientY: 70 });
        win.dispatchEvent(postClick);
        assert.equal(postClick.defaultPrevented, true, 'post-release click after >500ms hold is prevented');
        assert.equal(postClick.propagationStopped, true, 'post-release click after >500ms hold stops propagation');

        // Once the post-release click consumes the window (with zero captured pointers), a later host click passes through.
        now = 2210;
        const hostClick = mkEvent('click', { button: 0, clientX: 20, clientY: 20 });
        win.dispatchEvent(hostClick);
        assert.equal(hostClick.defaultPrevented, false);
        assert.equal(hostClick.propagationStopped, false);
    } finally {
        bridge.destroy(h);
        if (origPerf) Object.defineProperty(globalThis, 'performance', origPerf);
    }
});

test('clickThroughEmpty stops propagation on consumed forwarded wheel and restores borrowed canvas pointer-events on destroy', () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostEl = doc.createElement('div');
    body.append(hostEl);

    // Borrowed embedded canvas with an explicit host inline pointer-events value.
    const borrowed = doc.createElement('canvas');
    borrowed.style.pointerEvents = 'all';
    borrowed.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 400, right: 500, bottom: 400 });
    body.append(borrowed);

    const h = bridge.mount(borrowed, () => {}, true, false, false, 'data-testid', false, true);
    try {
        assert.equal(borrowed.style.pointerEvents, 'none', 'mount sets pointer-events:none after saving original');
        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));

        // Consumed forwarded wheel over hit rect cancels default AND stops propagation.
        const consumedWheel = {
            type: 'wheel', target: hostEl, clientX: 150, clientY: 70, deltaX: 0, deltaY: 60, deltaMode: 0,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(consumedWheel);
        assert.equal(consumedWheel.defaultPrevented, true);
        assert.equal(consumedWheel.propagationStopped, true, 'consumed forwarded wheel stops propagation to host listeners');

        // Unconsumed Ctrl+wheel pinch-zoom leaves both defaultPrevented and propagationStopped false.
        const pinchWheel = {
            type: 'wheel', target: hostEl, clientX: 150, clientY: 70, deltaX: 0, deltaY: -10, deltaMode: 0, ctrlKey: true,
            defaultPrevented: false, propagationStopped: false,
            preventDefault() { this.defaultPrevented = true; },
            stopPropagation() { this.propagationStopped = true; },
        };
        win.dispatchEvent(pinchWheel);
        assert.equal(pinchWheel.defaultPrevented, false);
        assert.equal(pinchWheel.propagationStopped, false, 'unconsumed forwarded wheel does not stop propagation');
    } finally {
        bridge.destroy(h);
    }
    assert.equal(borrowed.style.pointerEvents, 'all', 'destroy restores borrowed embedded canvas original pointer-events');

    // Borrowed embedded canvas with no inline pointer-events ('') restores to '' on destroy.
    const unsetCanvas = doc.createElement('canvas');
    unsetCanvas.style.pointerEvents = '';
    body.append(unsetCanvas);
    const h2 = bridge.mount(unsetCanvas, () => {}, true, false, false, 'data-testid', false, true);
    try {
        assert.equal(unsetCanvas.style.pointerEvents, 'none');
    } finally {
        bridge.destroy(h2);
    }
    assert.equal(unsetCanvas.style.pointerEvents, '', 'destroy restores empty original pointer-events');
});
test('preserveHostFocus never steals DOM focus on mount, background redraws, non-focusing clicks, or document copy', async () => {
    const { doc, body } = installDom({ platform: 'Linux x86_64' });
    const hostInput = doc.createElement('input');
    body.append(hostInput);
    hostInput.focus();
    assert.equal(doc.activeElement, hostInput);

    // Full-viewport canvas with preserveHostFocus=true (without clickThroughEmpty):
    // must NOT auto-focus on mount even when activeElement is document.body.
    const fullCanvas = doc.createElement('canvas');
    let fullCanvasFocusCalls = 0;
    const origFullFocus = fullCanvas.focus.bind(fullCanvas);
    fullCanvas.focus = (...args) => { fullCanvasFocusCalls += 1; return origFullFocus(...args); };
    body.append(fullCanvas);
    doc.activeElement = body;
    const fullH = bridge.mount(fullCanvas, () => {}, false, false, false, 'data-testid', false, false, true);
    try {
        await Promise.resolve();
        assert.equal(doc.activeElement, body, 'full-viewport preserveHostFocus must not focus canvas on mount');
        assert.equal(fullCanvasFocusCalls, 0);

        // Background frames: sync, syncA11y, focusA11y, syncCopy, and non-focusing activate() must not steal focus.
        bridge.sync(fullH, '', '', 0, 0, 0, false);
        bridge.syncA11y(fullH, JSON.stringify([{ k: 'button', p: 'nav/home', t: 'Home', r: [0, 0, 80, 32] }]));
        bridge.focusA11y(fullH, '');
        bridge.syncCopy(fullH, 'rune selection');
        bridge.activate(fullH);
        assert.equal(doc.activeElement, body);
        assert.equal(fullCanvasFocusCalls, 0);

        // Document copy while document.body is active must not hijack host page copy.
        let copied = '';
        const copyEv = {
            type: 'copy',
            target: body,
            defaultPrevented: false,
            preventDefault() { this.defaultPrevented = true; },
            clipboardData: { setData(_t, v) { copied = v; } },
        };
        doc.dispatchEvent(copyEv);
        assert.equal(copyEv.defaultPrevented, false);
        assert.equal(copied, '');
    } finally {
        bridge.destroy(fullH);
    }

    // Embedded canvas with focused host input: mount, background frames, and pointer clicks without Rune focus keep hostInput focused.
    hostInput.focus();
    assert.equal(doc.activeElement, hostInput);
    const canvas = doc.createElement('canvas');
    let canvasFocusCalls = 0;
    const origFocus = canvas.focus.bind(canvas);
    canvas.focus = (...args) => { canvasFocusCalls += 1; return origFocus(...args); };
    body.append(canvas);

    const h = bridge.mount(canvas, () => {}, true, false, false, 'data-testid', false, false, true);
    try {
        await Promise.resolve();
        assert.equal(doc.activeElement, hostInput, 'embedded mount preserves host input focus');

        // Pointerdown/mousedown prevent default so the browser does not auto-focus canvas,
        // and activate() with no focused Rune control/field stays a no-op.
        const pd = { type: 'pointerdown', target: canvas, pointerType: 'mouse', pointerId: 1, button: 0, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        const md = { type: 'mousedown', target: canvas, button: 0, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(pd);
        canvas.dispatchEvent(md);
        bridge.sync(h, '', '', 0, 0, 0, false);
        bridge.syncRuneFocus(h, false);
        bridge.activate(h);
        assert.equal(pd.defaultPrevented, true);
        assert.equal(md.defaultPrevented, true);
        assert.equal(doc.activeElement, hostInput, 'non-focusing click keeps host input focused');
        assert.equal(canvasFocusCalls, 0);
    } finally {
        bridge.destroy(h);
    }
});

test('preserveHostFocus allows explicit text input and control focus with a11y parity and releases back to host on Escape or blur', async () => {
    const { doc, body } = installDom({ platform: 'Linux x86_64' });
    const hostInput = doc.createElement('input');
    const hostOther = doc.createElement('button');
    body.append(hostInput, hostOther);

    const canvas = doc.createElement('canvas');
    let canvasFocusCalls = 0;
    const origFocus = canvas.focus.bind(canvas);
    canvas.focus = (...args) => { canvasFocusCalls += 1; return origFocus(...args); };
    body.append(canvas);

    const events = [];
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), true, false, false, 'data-testid', false, false, true);
    try {
        // 1. Explicit click into Rune text input: focuses hidden textarea and remembers hostInput.
        hostInput.focus();
        bridge.syncRuneFocus(h, true);
        bridge.sync(h, 'search', 'hi', 0, 2, 2, false);
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Search' }));
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea, 'clicking Rune text input focuses text proxy');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Search');
        assert.equal(canvasFocusCalls, 0);

        // Unhandled Escape in text field blurs Rune field and restores focus to hostInput (never canvas).
        events.length = 0;
        const escField = { type: 'keydown', key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        h.textarea.dispatchEvent(escField);
        assert.ok(events.some(e => e.kind === 'field_blur' && e.key === 'search'));
        assert.equal(doc.activeElement, hostInput, 'Escape in Rune text field returns focus to prior host element');
        assert.equal(canvasFocusCalls, 0);

        // Syncing cleared text field after blur also keeps focus on hostInput without focusing canvas.
        bridge.syncRuneFocus(h, false);
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(doc.activeElement, hostInput);
        assert.equal(canvasFocusCalls, 0);

        // 2. Programmatic/Rune-handled blur of a focused text field releases directly back to hostInput (never canvas).
        bridge.syncRuneFocus(h, true);
        bridge.sync(h, 'search', 'abc', 0, 3, 3, false);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea);
        bridge.syncRuneFocus(h, false);
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(doc.activeElement, hostInput, 'clearing Rune text focus releases back to hostInput');
        assert.equal(canvasFocusCalls, 0);

        // 3. Moving focus from Rune text field to a focusable Rune button (Tab inside widget) moves DOM focus to canvas.
        bridge.syncRuneFocus(h, true);
        bridge.sync(h, 'search', 'abc', 0, 3, 3, false);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.textarea);
        bridge.sync(h, '', '', 0, 0, 0, false);
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Submit' }));
        assert.equal(doc.activeElement, canvas, 'Tab from Rune text input to Rune button moves focus to canvas');
        assert.ok(canvas.getAttribute('aria-activedescendant'), 'a11y active-descendant parity preserved');

        // Releasing Rune control focus via syncRuneFocus(false) returns focus to hostInput.
        bridge.syncRuneFocus(h, false);
        bridge.focusA11y(h, '');
        assert.equal(doc.activeElement, hostInput, 'blurring Rune control returns focus to prior host element');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);

        // 4. Focusing a non-text Rune control then pressing unhandled Escape emits canvas_blur and restores hostInput.
        events.length = 0;
        bridge.syncRuneFocus(h, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, canvas);
        const escCanvas = { type: 'keydown', key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(escCanvas);
        assert.ok(events.some(e => e.kind === 'canvas_blur'));
        assert.equal(doc.activeElement, hostInput);

        // 5. Clicking a different host element while canvas holds Rune focus emits canvas_blur and does NOT pull focus back.
        events.length = 0;
        bridge.syncRuneFocus(h, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, canvas);
        hostOther.focus();
        doc.dispatchEvent({ type: 'focusin', target: hostOther });
        await Promise.resolve();
        assert.ok(events.some(e => e.kind === 'canvas_blur'));
        bridge.syncRuneFocus(h, false);
        assert.equal(doc.activeElement, hostOther, 'focus stays on newly focused host element');
    } finally {
        bridge.destroy(h);
    }
});

test('preserveHostFocus supports Tab entry without trapping Tab, popup menu focus handoff, and clickThroughEmpty composition', async () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    globalThis.innerWidth = 800;
    const hostInput = doc.createElement('input');
    const hostButton = doc.createElement('button');
    body.append(hostInput, hostButton);

    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 0, top: 0, width: 500, height: 400, right: 500, bottom: 400 });
    body.append(canvas);

    const events = [];
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), true, false, false, 'data-testid', false, true, true);
    try {
        await Promise.resolve();
        assert.equal(canvas.style.pointerEvents, 'none', 'clickThroughEmpty composes with preserveHostFocus');

        // Explicit Tab entry onto canvas remembers relatedTarget; unhandled Tab when no Rune control is focused is NOT prevented.
        hostInput.focus();
        canvas.focus();
        canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: hostInput });
        const tabEv = { type: 'keydown', key: 'Tab', code: 'Tab', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(tabEv);
        assert.equal(tabEv.defaultPrevented, false, 'Tab on unfocused canvas passes through to host tab flow');

        // Unhandled Escape on canvas returns focus to prior hostInput (relatedTarget from Tab).
        const escEv = { type: 'keydown', key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(escEv);
        assert.equal(doc.activeElement, hostInput, 'Escape on Tab-focused canvas restores prior host focus');

        // Opening a Rune popup menu focuses the menu, and Escape returns focus cleanly to hostInput (not canvas).
        const spec = JSON.stringify({ items: [{ id: 'a', title: 'Action' }] });
        bridge.showMenu(h, spec, 40, 40, 160, false);
        const menu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
        assert.ok(menu);
        assert.equal(doc.activeElement, menu);
        assert.equal(canvas.style.pointerEvents, 'auto', 'clickThroughEmpty pins pointer-events:auto while menu is open');
        doc.dispatchEvent({ type: 'keydown', key: 'Escape', preventDefault() {}, stopPropagation() {} });
        assert.equal(doc.activeElement, hostInput, 'Escape closing popup menu restores hostInput instead of canvas');
        assert.equal(canvas.style.pointerEvents, 'none', 'clickThroughEmpty restores pointer-events:none after menu closes');

        // Opening a popup menu then clicking an outside host button dismisses without stealing focus back to hostInput or canvas.
        bridge.showMenu(h, spec, 40, 40, 160, false);
        doc.dispatchEvent({ type: 'pointerdown', target: hostButton });
        hostButton.focus();
        assert.equal(doc.activeElement, hostButton, 'clicking external host element while menu is open keeps focus on clicked host element');

        // Click-through hit rect hover/click over non-focusing surface does not steal focus from hostButton.
        bridge.syncClickThrough(h, false, new Float32Array([100, 50, 220, 90]));
        win.dispatchEvent({ type: 'pointermove', target: hostButton, clientX: 150, clientY: 70, pointerType: 'mouse', pointerId: 1 });
        assert.equal(canvas.style.pointerEvents, 'auto');
        bridge.activate(h);
        assert.equal(doc.activeElement, hostButton, 'non-focusing hit-rect interaction preserves host focus');
    } finally {
        bridge.destroy(h);
    }
});

test('full-window and document apps synchronize <html lang> while embedded and click-through islands leave host lang untouched', () => {
    // 1. Full-window mount on host page with no <html lang> applies fallback and restores on destroy.
    {
        const { doc, h } = setup();
        assert.equal(doc.documentElement.getAttribute('lang'), 'en', 'missing <html lang> gets WCAG 3.1.1 fallback');
        bridge.syncA11y(h, JSON.stringify({ p: 1, lang: 'ar-EG' }));
        assert.equal(h.a11y.getAttribute('lang'), 'ar-EG');
        assert.equal(doc.documentElement.getAttribute('lang'), 'ar-EG');
        bridge.syncA11y(h, JSON.stringify({ p: 1, lang: '' }));
        assert.equal(h.a11y.getAttribute('lang'), null);
        assert.equal(doc.documentElement.getAttribute('lang'), 'en', 'clearing explicit lang keeps fallback while mounted');
        bridge.destroy(h);
        assert.equal(doc.documentElement.getAttribute('lang'), null, 'destroy restores original missing <html lang>');
    }

    // 2. Host page with existing <html lang="fr"> preserves it across override, clear, and destroy.
    {
        const { doc, body } = installDom();
        doc.documentElement.setAttribute('lang', 'fr');
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const h = bridge.mount(canvas, () => {}, false, false, true);
        try {
            assert.equal(doc.documentElement.getAttribute('lang'), 'fr');
            bridge.syncA11y(h, JSON.stringify({ p: 1, lang: 'de-DE' }));
            assert.equal(doc.documentElement.getAttribute('lang'), 'de-DE');
            bridge.syncA11y(h, JSON.stringify({ p: 1, lang: '' }));
            assert.equal(doc.documentElement.getAttribute('lang'), 'fr');
        } finally {
            bridge.destroy(h);
        }
        assert.equal(doc.documentElement.getAttribute('lang'), 'fr');
    }

    // 3. Embedded and click-through islands never mutate <html lang>.
    for (const [embedded, clickThrough] of [[true, false], [false, true]]) {
        const { doc, body } = installDom();
        doc.documentElement.setAttribute('lang', 'ja');
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const h = bridge.mount(canvas, () => {}, embedded, false, false, 'data-testid', false, clickThrough, false);
        try {
            bridge.syncA11y(h, JSON.stringify({ p: 1, lang: 'es-ES' }));
            assert.equal(h.a11y.getAttribute('lang'), 'es-ES');
            assert.equal(doc.documentElement.getAttribute('lang'), 'ja', 'embedded/click-through must not mutate <html lang>');
        } finally {
            bridge.destroy(h);
        }
        assert.equal(doc.documentElement.getAttribute('lang'), 'ja');
    }
});

test('semantic <main> skip-link target receives programmatic focus in document mode without breaking native hash scroll', () => {
    const { doc, events, h } = setup({ page: true });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'link', p: '#0/skip', r: [0, 0, 140, 24], t: 'Skip to main content', h: '#main-content' },
            { k: 'group', g: 'main', p: '#0/main', r: [0, 40, 320, 400], i: 'main-content' },
            { k: 'heading', p: '#0/main/h1', r: [0, 0, 200, 32], l: 1, t: 'Welcome', a: 1 },
        ]));

        const skipLink = h.a11yNodes.get('a:#0/skip');
        const mainEl = h.a11yNodes.get('main:#0/main');
        assert.ok(skipLink && mainEl);
        assert.equal(mainEl.getAttribute('tabindex'), '-1', '<main id> is programmatically focusable for skip links');
        assert.equal(mainEl.tabIndex, -1);

        let prevented = false;
        skipLink.dispatchEvent({
            type: 'click',
            button: 0,
            defaultPrevented: false,
            preventDefault() { prevented = true; },
        });
        assert.equal(prevented, false, 'same-page #fragment skip link preserves native hash scroll');
        assert.equal(doc.activeElement, mainEl, 'activating skip link moves DOM focus to <main>');
        assert.equal(events.some(e => e.kind === 'a11y_press'), false);

        // Removing id clears tabindex="-1" cleanly.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'main', p: '#0/main', r: [0, 40, 320, 400] },
        ]));
        assert.equal(mainEl.getAttribute('tabindex'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('announceA11y pre-mounts polite/assertive live regions, coalesces same-frame messages per lane, and re-announces repeats', () => {
    const origRafDesc = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const rafQueue = [];
    Object.defineProperty(globalThis, 'requestAnimationFrame', {
        value: cb => { rafQueue.push(cb); return rafQueue.length; },
        configurable: true,
        writable: true,
    });
    const { h } = setup();
    try {
        // Both live regions exist and are mounted immediately after mount(), before any announcement.
        const polite = h.live?.polite;
        const assertive = h.live?.assertive;
        assert.ok(polite && (polite.parentNode || polite.parentElement), 'polite region pre-mounted');
        assert.ok(assertive && (assertive.parentNode || assertive.parentElement), 'assertive region pre-mounted');
        assert.equal(polite.getAttribute('role'), 'status');
        assert.equal(polite.getAttribute('aria-live'), 'polite');
        assert.equal(polite.getAttribute('aria-atomic'), 'true');
        assert.equal(polite.getAttribute('aria-relevant'), 'additions text');
        assert.equal(assertive.getAttribute('role'), 'alert');
        assert.equal(assertive.getAttribute('aria-live'), 'assertive');
        assert.equal(assertive.getAttribute('aria-atomic'), 'true');
        assert.equal(assertive.getAttribute('aria-relevant'), 'additions text');

        // Same-frame calls in the polite lane coalesce on a single rAF; assertive stays isolated.
        bridge.announceA11y(h, 'First.', false);
        bridge.announceA11y(h, 'Second', false);
        bridge.announceA11y(h, 'Invalid email address', true);
        assert.equal(rafQueue.length, 2);

        rafQueue.shift()();
        assert.equal(polite.textContent, 'First. Second');
        assert.equal(assertive.textContent, '');
        rafQueue.shift()();
        assert.equal(assertive.textContent, 'Invalid email address');

        // Identical consecutive announcements clear before flushing on the next frame.
        bridge.announceA11y(h, 'Copied', false);
        rafQueue.shift()();
        assert.equal(polite.textContent, 'Copied');
        bridge.announceA11y(h, 'Copied', false);
        assert.equal(polite.textContent, '');
        rafQueue.shift()();
        assert.equal(polite.textContent, 'Copied');

        // Trailing U+200B markers are stripped before blank-checking and joining.
        bridge.announceA11y(h, '\u200B', false);
        assert.equal(rafQueue.length, 0);
        assert.equal(polite.textContent, 'Copied');
        bridge.announceA11y(h, 'Saved.\u200B', false);
        bridge.announceA11y(h, 'Copied', false);
        assert.equal(rafQueue.length, 1);
        rafQueue.shift()();
        assert.equal(polite.textContent, 'Saved. Copied');
        // Alternating U+200B repeat on a later frame still clears and re-announces cleanly.
        bridge.announceA11y(h, 'Saved. Copied\u200B', false);
        assert.equal(polite.textContent, '');
        rafQueue.shift()();
        assert.equal(polite.textContent, 'Saved. Copied');

        bridge.destroy(h);
        assert.equal(h.live, null);
        assert.equal(polite.parentElement, null);
        assert.equal(assertive.parentElement, null);
    } finally {
        if (!h.disposed) bridge.destroy(h);
        if (origRafDesc) Object.defineProperty(globalThis, 'requestAnimationFrame', origRafDesc);
        else delete globalThis.requestAnimationFrame;
    }
});

test('syncMods skips getModifierState on touch while preserving basic modifier flags and existing lock bits', () => {
    const { h, win, canvas, events } = setup();
    try {
        // Seed CapsLock via a non-touch keyboard event first.
        win.dispatchEvent({
            type: 'keydown',
            target: canvas,
            key: 'CapsLock',
            shiftKey: false,
            ctrlKey: false,
            altKey: false,
            metaKey: false,
            getModifierState: name => name === 'CapsLock',
        });
        events.length = 0;

        // Touch events update the 4 cheap boolean modifier flags (e.g. Shift+Tap on iPad keyboard)
        // and preserve CapsLock, while never calling the 5 expensive getModifierState lookups.
        let touchModCalls = 0;
        for (const type of ['pointerdown', 'pointermove', 'pointerup', 'pointerover', 'pointerout']) {
            win.dispatchEvent({
                type,
                target: canvas,
                pointerType: 'touch',
                pointerId: 5,
                shiftKey: true,
                ctrlKey: false,
                altKey: false,
                metaKey: true,
                getModifierState: () => { touchModCalls++; return false; },
            });
        }
        assert.equal(touchModCalls, 0, 'touch pointer events must skip 5x getModifierState in syncMods');
        const touchMods = events.filter(e => e.kind === 'mods');
        assert.equal(touchMods.length, 1, 'identical repeat touch modifier flags must dedupe');
        assert.equal(touchMods[0].shift, true);
        assert.equal(touchMods[0].meta, true);
        assert.equal(touchMods[0].capsLock, true, 'touch events must preserve existing lock bits');

        events.length = 0;
        let mouseModCalls = 0;
        win.dispatchEvent({
            type: 'pointerdown',
            target: canvas,
            pointerType: 'mouse',
            pointerId: 1,
            shiftKey: false,
            ctrlKey: true,
            altKey: false,
            metaKey: false,
            getModifierState: name => { mouseModCalls++; return name === 'NumLock'; },
        });
        assert.equal(mouseModCalls, 5);
        const mouseMods = events.filter(e => e.kind === 'mods');
        assert.equal(mouseMods.length, 1);
        assert.equal(mouseMods[0].ctrl, true);
        assert.equal(mouseMods[0].capsLock, false);
        assert.equal(mouseMods[0].numLock, true);
    } finally {
        bridge.destroy(h);
    }
});

test('touch telemetry Float64Array ring buffer preserves interleaved multi-touch FIFO order across wraparound', () => {
    const { win, canvas, h } = setup();
    const origPerf = globalThis.performance;
    Object.defineProperty(globalThis, 'performance', {
        value: { now: () => 5000 },
        configurable: true,
    });
    const out = new Float64Array(10);
    try {
        // Advance touchHead to 252 so subsequent pushes straddle the 256-entry wrap boundary (252..255, 0..3).
        for (let i = 1; i <= 252; i++) {
            win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 99, button: -1, timeStamp: i });
            assert.equal(bridge.takeTouchTimestamp(h, 99), i);
        }
        assert.equal(h.touchHead, 252);
        assert.equal(h.touchLen, 0);

        const samples = [
            [11, 100, 0.1, 10, 11],
            [22, 110, 0.2, 20, 21],
            [11, 120, 0.3, 12, 13],
            [22, 130, 0.4, 22, 23], // slot 63 (wrap edge)
            [11, 140, 0.5, 14, 15], // slot 0 (wrapped)
            [22, 150, 0.6, 24, 25], // slot 1
            [11, 160, 0.7, 16, 17], // slot 2
            [22, 170, 0.8, 26, 27], // slot 3
        ];
        for (const [id, ts, pressure, width, height] of samples) {
            win.dispatchEvent({
                type: 'pointermove',
                target: canvas,
                pointerType: 'touch',
                pointerId: id,
                button: -1,
                pressure,
                width,
                height,
                timeStamp: ts,
            });
        }

        // Pop every pointer-22 sample from the middle across the 63 -> 0 wrap boundary first.
        for (const [ts, pressure, width, height] of [
            [110, 0.2, 20, 21],
            [130, 0.4, 22, 23],
            [150, 0.6, 24, 25],
            [170, 0.8, 26, 27],
        ]) {
            assert.equal(bridge.takeTouchTelemetry(h, 22, out), ts);
            assert.equal(out[0], 1);
            assert.equal(out[1], 22);
            assert.equal(out[2], pressure);
            assert.equal(out[6], width);
            assert.equal(out[7], height);
        }
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, 22, out)));
        assert.ok(Number.isNaN(out[0]));

        // All four pointer-11 samples shifted across the wrap boundary must remain intact in FIFO order.
        for (const [ts, pressure, width, height] of [
            [100, 0.1, 10, 11],
            [120, 0.3, 12, 13],
            [140, 0.5, 14, 15],
            [160, 0.7, 16, 17],
        ]) {
            assert.equal(bridge.takeTouchTelemetry(h, 11, out), ts);
            assert.equal(out[0], 1);
            assert.equal(out[1], 11);
            assert.equal(out[2], pressure);
            assert.equal(out[6], width);
            assert.equal(out[7], height);
        }
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, 11, out)));
        assert.equal(h.touchLen, 0);

        // Coalesced moves also preserve FIFO order while wrapped.
        win.dispatchEvent({
            type: 'pointermove',
            target: canvas,
            pointerType: 'touch',
            pointerId: 33,
            button: -1,
            timeStamp: 230,
            getCoalescedEvents: () => [
                { pressure: 0.35, width: 13, height: 15, timeStamp: 215 },
                { pressure: 0.45, width: 14, height: 16, timeStamp: 225 },
            ],
        });
        assert.equal(bridge.takeTouchTelemetry(h, 33, out), 215);
        assert.equal(out[2], 0.35);
        assert.equal(bridge.takeTouchTelemetry(h, 33, out), 225);
        assert.equal(out[2], 0.45);
    } finally {
        Object.defineProperty(globalThis, 'performance', { value: origPerf, configurable: true });
        bridge.destroy(h);
    }
});

function packNvUpdates(items) {
    const nums = new Float64Array(items.length * 14);
    const clips = [];
    for (let k = 0; k < items.length; k += 1) {
        const it = items[k];
        const off = k * 14;
        const big = BigInt(it.id);
        nums[off] = Number(big & 0xffffffffn);
        nums[off + 1] = Number((big >> 32n) & 0xffffffffn);
        if (it.hide) {
            nums[off + 12] = 16;
            continue;
        }
        const [cx, cy, cw, ch] = it.c;
        const [ix, iy, iw, ih] = it.i;
        nums[off + 2] = cx; nums[off + 3] = cy; nums[off + 4] = cw; nums[off + 5] = ch;
        nums[off + 6] = ix; nums[off + 7] = iy; nums[off + 8] = iw; nums[off + 9] = ih;
        nums[off + 10] = it.r ?? 0;
        nums[off + 11] = it.o ?? 1;
        let flags = 0;
        if (it.in) flags |= 1;
        if (it.occ) flags |= 2;
        const cpChanged = it.cpChanged ?? (it.cp !== undefined);
        if (cpChanged) flags |= 8;
        if (it.cp) {
            flags |= 4;
            if (cpChanged) clips.push(it.cp);
        }
        nums[off + 12] = flags;
        nums[off + 13] = it.z ?? 1;
    }
    return [nums, clips.join('\0')];
}

function syncNv(h, items, { scale = 1, prune = false } = {}) {
    const [nums, clips] = packNvUpdates(items);
    bridge.syncNativeViews(h, scale, prune, nums, clips);
}
test('syncNativeViews mounts under-layer with isolated stacking context, routes pointer/wheel via clip-path hit-shield, and supports embedded/page/degrade modes (#8628)', () => {
    const makeSlot = (doc, id) => {
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', String(id));
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        clipEl.insertBefore(containerEl, null);
        return { clipEl, containerEl };
    };

    // 1. Viewport mode: under-layer before canvas (z-index -1), isolation: isolate on body,
    //    hit-shield before a11y, canvas pointer-events: none, pointer/wheel forwarding, and cleanup.
    {
        const { h, doc, body, canvas } = setup();
        try {
            canvas.style.pointerEvents = 'auto';
            canvas.style.cursor = 'pointer';
            const slot = makeSlot(doc, 1);
            bridge.attachNativeView(h, '1', slot.clipEl, slot.containerEl, true);
            assert.ok(h.nativeViewsUnder, 'under-layer must be created');
            assert.equal(h.nativeViews, null, 'above-layer must stay lazy');
            assert.equal(slot.clipEl.parentElement, h.nativeViewsUnder);
            assert.equal(body.style.isolation, 'isolate');
            assert.ok(body.children.indexOf(h.nativeViewsUnder) < body.children.indexOf(canvas));
            assert.ok(h.nativeViewsUnder.style.cssText.includes('z-index:-1'));

            const shieldCp = "path(evenodd, 'M0 0H800V844H0Z M20 40H320V240H20Z M20 40H320V76H20Z')";
            const [nums, clips] = packNvUpdates([
                { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], z: 1 },
            ]);
            nums[12] |= 32; // NV_FLAG_UNDER
            bridge.syncNativeViews(h, 1, false, nums, clips, true, shieldCp);

            assert.ok(h.nativeViewsShield, 'hit-shield must be created');
            assert.ok(body.children.indexOf(h.nativeViewsShield) < body.children.indexOf(h.a11y));
            assert.equal(h.nativeViewsShield.style.display, 'block');
            assert.equal(h.nativeViewsShield.style.pointerEvents, 'auto');
            assert.equal(h.nativeViewsShield.style.clipPath, shieldCp);
            assert.equal(h.nativeViewsShield.style.cursor, 'pointer');
            assert.equal(canvas.style.pointerEvents, 'none');
            assert.equal(slot.clipEl.style.visibility, 'visible');
            assert.equal(slot.clipEl.style.clipPath ?? '', '');

            // Under-hosted slots apply and clear encoded rounded ancestor clip-paths.
            const underCp = 'inset(0px 0px 0px 0px round 12px 12px 12px 12px)';
            const [rcNums, rcClips] = packNvUpdates([
                { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], cp: underCp, z: 1 },
            ]);
            rcNums[12] |= 32; // NV_FLAG_UNDER
            bridge.syncNativeViews(h, 1, false, rcNums, rcClips, false, '');
            assert.equal(slot.clipEl.style.clipPath, underCp);
            const [clrNums, clrClips] = packNvUpdates([
                { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], cp: '', z: 1 },
            ]);
            clrNums[12] |= 32; // NV_FLAG_UNDER
            bridge.syncNativeViews(h, 1, false, clrNums, clrClips, false, '');
            assert.equal(slot.clipEl.style.clipPath, '');

            // Pointer and wheel events on the shield forward to the canvas.
            const seen = [];
            canvas.addEventListener('pointerdown', e => seen.push(`down:${e.clientX},${e.clientY}`));
            canvas.addEventListener('pointermove', e => seen.push(`move:${e.clientX},${e.clientY}`));
            canvas.addEventListener('pointerup', e => seen.push(`up:${e.clientX},${e.clientY}`));
            canvas.addEventListener('wheel', e => {
                seen.push(`wheel:${e.deltaY}`);
                e.preventDefault();
            });
            h.nativeViewsShield.dispatchEvent({ type: 'pointerdown', clientX: 50, clientY: 50, pointerId: 3, pointerType: 'mouse', button: 0, buttons: 1, preventDefault() {} });
            h.nativeViewsShield.dispatchEvent({ type: 'pointermove', clientX: 60, clientY: 55, pointerId: 3, pointerType: 'mouse', button: -1, buttons: 1 });
            h.nativeViewsShield.dispatchEvent({ type: 'pointerup', clientX: 60, clientY: 55, pointerId: 3, pointerType: 'mouse', button: 0, buttons: 0 });
            let wheelPrevented = false;
            h.nativeViewsShield.dispatchEvent({ type: 'wheel', deltaX: 0, deltaY: 24, clientX: 50, clientY: 50, preventDefault() { wheelPrevented = true; } });
            assert.deepEqual(seen, ['down:50,50', 'move:60,55', 'up:60,55', 'wheel:24']);
            assert.equal(wheelPrevented, true);

            // Shield-only update (empty slot updates) updates clip-path without touching slot.
            const movedCp = "path(evenodd, 'M0 0H800V844H0Z M20 40H320V240H20Z M20 80H320V116H20Z')";
            bridge.syncNativeViews(h, 1, false, new Float64Array(0), '', true, movedCp);
            assert.equal(h.nativeViewsShield.style.clipPath, movedCp);

            // Fully occluded under-slot stays visible (so translucent scrims show it) and disables
            // interactivity; clearing shield restores canvas pointer-events.
            const [occNums, occClips] = packNvUpdates([
                { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], occ: true, z: 1 },
            ]);
            occNums[12] |= 32;
            bridge.syncNativeViews(h, 1, false, occNums, occClips, true, '');
            assert.equal(slot.clipEl.style.visibility, 'visible');
            assert.equal(slot.clipEl.style.pointerEvents, 'none');
            assert.equal(slot.clipEl.inert, true);
            assert.equal(h.nativeViewsShield.style.display, 'none');
            assert.equal(h.nativeViewsShield.style.pointerEvents, 'none');
            assert.equal(canvas.style.pointerEvents, 'auto');

            // Transitioning from Under -> Above moves the slot to nativeViews and applies clip-path.
            const aboveCp = "path(evenodd, 'M0 0H300V200H0Z M0 0H300V36H0Z')";
            const [abNums, abClips] = packNvUpdates([
                { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], cp: aboveCp, z: 1 },
            ]);
            bridge.syncNativeViews(h, 1, false, abNums, abClips, false, '');
            assert.equal(slot.clipEl.parentElement, h.nativeViews);
            assert.equal(slot.clipEl.style.clipPath, aboveCp);

            // Detach removes under/above/shield layers and restores container isolation & pointerEvents.
            bridge.detachNativeViews(h);
            assert.equal(h.nativeViewsUnder, null);
            assert.equal(h.nativeViewsShield, null);
            assert.equal(body.style.isolation, '');
            assert.equal(canvas.style.pointerEvents, 'auto');
        } finally {
            bridge.destroy(h);
        }
    }

    // 2. Embedded mode: preserves underlay CpuCanvas as canvas.previousElementSibling and isolates wrapper.
    {
        const { h: outerH, doc, body } = setup();
        bridge.destroy(outerH);
        const host = doc.createElement('div');
        const cpu = doc.createElement('canvas');
        cpu.setAttribute('data-rune-cpu', '');
        const canvas = doc.createElement('canvas');
        canvas.offsetWidth = 320;
        canvas.offsetHeight = 180;
        canvas.offsetLeft = 4;
        canvas.offsetTop = 6;
        host.append(cpu, canvas);
        body.append(host);
        const h = bridge.mount(canvas, () => {}, true, false, false);
        try {
            const slot = makeSlot(doc, 2);
            bridge.attachNativeView(h, '2', slot.clipEl, slot.containerEl, true);
            assert.equal(host.style.isolation, 'isolate');
            assert.equal(canvas.previousElementSibling, cpu);
            assert.ok(host.children.indexOf(h.nativeViewsUnder) < host.children.indexOf(cpu));
            assert.equal(h.nativeViewsUnder.style.width, '320px');
            assert.equal(h.nativeViewsUnder.style.height, '180px');
        } finally {
            bridge.destroy(h);
        }
    }

    // 3. Page (web_document) mode: under-layer inserts before band and syncPage updates both heights.
    {
        const { h, doc, body } = setup({ page: true });
        try {
            const slot = makeSlot(doc, 3);
            bridge.attachNativeView(h, '3', slot.clipEl, slot.containerEl, true);
            const [nums, clips] = packNvUpdates([
                { id: '3', c: [0, 120, 300, 160], i: [0, 0, 300, 160], z: 1 },
            ]);
            nums[12] |= 32;
            bridge.syncNativeViews(h, 1, false, nums, clips, true, "path(evenodd, 'M0 0H800V2400H0Z M0 120H300V280H0Z')");
            assert.ok(body.children.indexOf(h.nativeViewsUnder) < body.children.indexOf(h.band));
            bridge.syncPage(h, 2400, false);
            assert.equal(h.nativeViewsUnder.style.height, '2400px');
            assert.equal(h.nativeViewsShield.style.height, '2400px');
        } finally {
            bridge.destroy(h);
        }
    }

    // 4. Direct ShadowRoot child: canvas.parentElement is null, so under-layer, shield, and
    //    above-layer stay inside the ShadowRoot (never falling back to document.body, never
    //    calling getBoundingClientRect or getComputedStyle on the ShadowRoot), while isolation
    //    applies to shadowRoot.host and restores on detach.
    {
        const { h: outerH, doc, body } = setup();
        bridge.destroy(outerH);
        const origGcsDesc = Object.getOwnPropertyDescriptor(globalThis, 'getComputedStyle');
        const origGcs = globalThis.getComputedStyle;
        const host = doc.createElement('div');
        body.append(host);
        const shadowChildren = [];
        const shadowRoot = {
            nodeType: 11,
            host,
            children: shadowChildren,
            get firstElementChild() { return shadowChildren[0] ?? null; },
            getBoundingClientRect() { throw new Error('must not call getBoundingClientRect on ShadowRoot'); },
            insertBefore(node, ref) {
                const prevIdx = shadowChildren.indexOf(node);
                if (prevIdx >= 0) shadowChildren.splice(prevIdx, 1);
                node.parentElement = null;
                node.parentNode = shadowRoot;
                node.getRootNode = () => shadowRoot;
                Object.defineProperty(node, 'previousElementSibling', {
                    configurable: true,
                    get() { const i = shadowChildren.indexOf(node); return i > 0 ? shadowChildren[i - 1] : null; },
                });
                Object.defineProperty(node, 'nextElementSibling', {
                    configurable: true,
                    get() { const i = shadowChildren.indexOf(node); return i >= 0 ? (shadowChildren[i + 1] ?? null) : null; },
                });
                node.remove = () => {
                    const i = shadowChildren.indexOf(node);
                    if (i >= 0) shadowChildren.splice(i, 1);
                    node.parentNode = null;
                };
                const i = ref ? shadowChildren.indexOf(ref) : -1;
                if (i >= 0) shadowChildren.splice(i, 0, node);
                else shadowChildren.push(node);
                return node;
            },
            append(...nodes) { for (const n of nodes) this.insertBefore(n, null); },
        };
        Object.defineProperty(globalThis, 'getComputedStyle', {
            configurable: true,
            value: el => {
                if (el === shadowRoot) throw new TypeError('getComputedStyle called on ShadowRoot');
                return origGcs(el);
            },
        });
        const canvas = doc.createElement('canvas');
        canvas.offsetWidth = 300;
        canvas.offsetHeight = 150;
        canvas.offsetLeft = 8;
        canvas.offsetTop = 10;
        shadowRoot.append(canvas);
        const h = bridge.mount(canvas, () => {}, true, false, false);
        try {
            const slot = makeSlot(doc, 4);
            bridge.attachNativeView(h, '4', slot.clipEl, slot.containerEl, true);
            const shieldCp = "path(evenodd, 'M0 0H300V150H0Z M10 10H290V140H10Z')";
            const [nums, clips] = packNvUpdates([
                { id: '4', c: [10, 10, 280, 130], i: [0, 0, 280, 130], z: 1 },
            ]);
            nums[12] |= 32;
            bridge.syncNativeViews(h, 1, false, nums, clips, true, shieldCp);

            assert.ok(shadowChildren.includes(h.nativeViewsUnder), 'under-layer must mount in ShadowRoot');
            assert.ok(shadowChildren.includes(h.nativeViewsShield), 'shield must mount in ShadowRoot');
            assert.ok(!body.children.includes(h.nativeViewsUnder), 'under-layer must not mount in body');
            assert.ok(!body.children.includes(h.nativeViewsShield), 'shield must not mount in body');
            assert.ok(shadowChildren.indexOf(h.nativeViewsUnder) < shadowChildren.indexOf(canvas));
            assert.ok(shadowChildren.indexOf(h.nativeViewsShield) > shadowChildren.indexOf(canvas));
            assert.ok(h.nativeViewsUnder.style.cssText.includes('position:absolute'));
            assert.equal(h.nativeViewsUnder.style.width, '300px');
            assert.equal(h.nativeViewsUnder.style.height, '150px');
            assert.equal(h.nativeViewsShield.style.width, '300px');
            assert.equal(h.nativeViewsShield.style.height, '150px');
            assert.equal(host.style.isolation, 'isolate');
            assert.equal(shadowRoot.style, undefined);

            bridge.detachNativeViews(h);
            assert.ok(!shadowChildren.some(n => n.hasAttribute?.('data-rune-native-views-under')));
            assert.ok(!shadowChildren.some(n => n.hasAttribute?.('data-rune-native-views-shield')));
            assert.equal(host.style.isolation, '');
        } finally {
            if (origGcsDesc) Object.defineProperty(globalThis, 'getComputedStyle', origGcsDesc);
            bridge.destroy(h);
        }
    }
});

test('syncNativeViews mounts overlay layer, syncs geometry/clip-path/occlusion/z-index without reparenting iframes, and hides on unmount', () => {
    const { h, doc } = setup();
    try {
        // Lazy layer creation: empty sync creates no DOM layer.
        syncNv(h, []);
        assert.equal(h.nativeViews, null);

        const makeSlot = id => {
            const clipEl = doc.createElement('div');
            clipEl.setAttribute('data-rune-native-view-id', String(id));
            const containerEl = doc.createElement('div');
            containerEl.setAttribute('data-rune-native-view-container', '');
            clipEl.insertBefore(containerEl, null);
            const iframe = doc.createElement('iframe');
            containerEl.insertBefore(iframe, null);
            return { clipEl, containerEl, iframe };
        };

        const slotA = makeSlot(1);
        const slotB = makeSlot(2);
        bridge.attachNativeView(h, '1', slotA.clipEl, slotA.containerEl);
        bridge.attachNativeView(h, '2', slotB.clipEl, slotB.containerEl);

        assert.ok(h.nativeViews, 'nativeViews layer must be created');
        assert.equal(h.nativeViews.getAttribute('data-rune-native-views'), '');
        assert.ok(h.nativeViews.style.cssText.includes('pointer-events:none'));
        assert.ok(h.nativeViews.style.cssText.includes('z-index:2'));
        assert.ok(slotA.clipEl.style.cssText.includes('left:0;top:0'));
        assert.ok(slotA.containerEl.style.cssText.includes('left:0;top:0'));
        assert.ok(h.nativeViewStyle, 'container auto-sizing style rule must be installed');
        const bodyKids = doc.body.children;
        assert.ok(bodyKids.indexOf(h.nativeViews) > bodyKids.indexOf(h.a11y), 'nativeViews must follow a11y in DOM order');

        const cp = "path(evenodd, 'M0 0H200V95H0Z M20 10H80V40H20Z')";
        syncNv(h, [
            { id: '1', c: [10, 0, 200, 95], i: [0, -25, 200, 120], r: 12, o: 0.85, cp, z: 1 },
            { id: '2', c: [40, 50, 160, 80], i: [0, 0, 160, 80], in: true, z: 2 },
        ]);

        assert.equal(slotA.clipEl.style.transform, 'translate3d(10px,0px,0)');
        assert.equal(slotA.clipEl.style.width, '200px');
        assert.equal(slotA.clipEl.style.height, '95px');
        assert.equal(slotA.clipEl.style.display, 'block');
        assert.equal(slotA.clipEl.style.visibility, 'visible');
        assert.equal(slotA.clipEl.style.pointerEvents, 'auto');
        assert.equal(slotA.clipEl.style.zIndex, '1');
        assert.equal(slotA.clipEl.style.opacity, '0.85');
        assert.equal(slotA.clipEl.style.clipPath, cp);
        assert.equal(slotA.clipEl.inert, false);
        assert.equal(slotA.containerEl.style.transform, 'translate3d(0px,-25px,0)');
        assert.equal(slotA.containerEl.style.width, '200px');
        assert.equal(slotA.containerEl.style.height, '120px');
        assert.equal(slotA.containerEl.style.borderRadius, '12px');

        assert.equal(slotB.clipEl.style.pointerEvents, 'none');
        assert.equal(slotB.clipEl.style.zIndex, '2');
        assert.equal(slotB.clipEl.inert, true);
        assert.equal(slotB.containerEl.style.pointerEvents, 'none');

        // Reordering z-index flips stacking via CSS z-index WITHOUT moving iframe wrappers in DOM.
        let moves = 0;
        const origInsert = h.nativeViews.insertBefore.bind(h.nativeViews);
        h.nativeViews.insertBefore = (node, ref) => { moves += 1; return origInsert(node, ref); };
        syncNv(h, [
            { id: '2', c: [40, 50, 160, 80], i: [0, 0, 160, 80], occ: true, cp: 'inset(50%)', z: 1 },
            { id: '1', c: [10, 0, 200, 95], i: [0, -25, 200, 120], r: 12, cp: '', z: 2 },
        ]);
        assert.equal(moves, 0, 'z-order changes must never reparent live iframe wrappers');
        assert.equal(slotA.clipEl.style.zIndex, '2');
        assert.equal(slotA.clipEl.style.clipPath, '');
        assert.equal(slotB.clipEl.style.visibility, 'hidden');
        assert.equal(slotB.clipEl.style.pointerEvents, 'none');
        assert.equal(slotB.clipEl.style.zIndex, '1');
        assert.equal(slotB.clipEl.style.clipPath, 'inset(50%)');
        assert.equal(slotB.clipEl.inert, true);

        // Keyboard shift translates nativeViews alongside canvas, a11y, and webImages.
        bridge.sync(h, 'field', 'abc', 0, 3, 3, false);
        bridge.syncCaret(h, 20, 420, 2, 20);
        bridge.syncVisualViewport(h, 0, 300, 600);
        assert.ok(h.nativeViews.style.transform.includes('translate3d(0, -'), 'keyboard shift must translate nativeViews');

        // Hide record hides slot without reparenting (preserving in_window() and iframe state).
        syncNv(h, [{ id: '1', hide: true }, { id: '2', hide: true }]);
        assert.equal(slotA.clipEl.style.display, 'none');
        assert.equal(slotA.clipEl.style.pointerEvents, 'none');
        assert.equal(slotA.clipEl.parentElement, h.nativeViews);
        assert.equal(slotA.clipEl.inert, true);

        // Detach removes layer, style, and sentinels while preserving app-owned container and iframe.
        bridge.detachNativeViews(h);
        assert.equal(h.nativeViews, null);
        assert.equal(h.nativeViewStyle, null);
        assert.equal(slotA.clipEl.parentElement, null);
        assert.equal(slotA.iframe.parentElement, slotA.containerEl);
    } finally {
        bridge.destroy(h);
    }
});

test('syncNativeViews diffs styles without cssText rewrites, snaps DPR, handles occlusion/clear/u64 IDs, and prunes on request', () => {
    const { h, doc } = setup();
    try {
        const trackStyle = el => {
            const writes = [];
            const raw = el.style;
            el.style = new Proxy(raw, {
                set(target, prop, value) {
                    writes.push([String(prop), value]);
                    target[prop] = value;
                    return true;
                },
            });
            return writes;
        };
        const makeSlot = id => {
            const clipEl = doc.createElement('div');
            clipEl.setAttribute('data-rune-native-view-id', String(id));
            const containerEl = doc.createElement('div');
            containerEl.setAttribute('data-rune-native-view-container', '');
            clipEl.insertBefore(containerEl, null);
            bridge.attachNativeView(h, id, clipEl, containerEl);
            return { clipEl, containerEl, clipWrites: trackStyle(clipEl), innerWrites: trackStyle(containerEl) };
        };

        const bigId = '9007199254740999'; // (1n << 53n) + 7n, exceeds f64 safe integer precision
        const a = makeSlot('1');
        const b = makeSlot(bigId);
        const cp = "path(evenodd, 'M0 0H100V80H0Z M10 10H30V30H10Z')";

        syncNv(h, [
            { id: '1', c: [10.3, 20.1, 100, 80], i: [0, -12.6, 100, 92], r: 8, o: 0.5, cp, z: 1 },
            { id: bigId, c: [5, 5, 60, 40], i: [0, 0, 60, 40], z: 2 },
        ], { scale: 2 });

        // DPR = 2 snapping: 10.3 -> 10.5, 20.1 -> 20, -12.6 -> -12.5.
        assert.equal(a.clipEl.style.transform, 'translate3d(10.5px,20px,0)');
        assert.equal(a.containerEl.style.transform, 'translate3d(0px,-12.5px,0)');
        assert.equal(b.clipEl.style.transform, 'translate3d(5px,5px,0)');
        assert.equal(a.clipWrites.some(([p]) => p === 'cssText'), false, 'sync must never rewrite clipEl.style.cssText');
        assert.equal(a.innerWrites.some(([p]) => p === 'cssText'), false, 'sync must never rewrite containerEl.style.cssText');

        // (a) Move-only update on `a` writes ONLY `clipEl.style.transform`; `b` is untouched.
        a.clipWrites.length = 0; a.innerWrites.length = 0;
        b.clipWrites.length = 0; b.innerWrites.length = 0;
        syncNv(h, [
            { id: '1', c: [14.7, 20.1, 100, 80], i: [0, -12.6, 100, 92], r: 8, o: 0.5, cp, cpChanged: false, z: 1 },
        ], { scale: 2 });
        assert.deepEqual(a.clipWrites, [['transform', 'translate3d(14.5px,20px,0)']]);
        assert.deepEqual(a.innerWrites, []);
        assert.deepEqual(b.clipWrites, []);
        assert.deepEqual(b.innerWrites, []);

        // (b) DPR = 1.5 snapping (10.4 * 1.5 = 15.6 -> 16 / 1.5; 20.1 * 1.5 = 30.15 -> 30 / 1.5 = 20).
        a.clipWrites.length = 0;
        syncNv(h, [
            { id: '1', c: [10.4, 20.1, 100, 80], i: [0, 0, 100, 80], r: 8, o: 0.5, cp, cpChanged: false, z: 1 },
        ], { scale: 1.5 });
        assert.equal(a.clipEl.style.transform, `translate3d(${16 / 1.5}px,20px,0)`);

        // (c) Occlusion toggle hides and restores clipPath; opacity/borderRadius/clipPath clear to ''.
        syncNv(h, [
            { id: '1', c: [10, 20, 100, 80], i: [0, 0, 100, 80], r: 8, o: 0.5, occ: true, cp: 'inset(50%)', z: 1 },
        ], { scale: 1 });
        assert.equal(a.clipEl.style.visibility, 'hidden');
        assert.equal(a.clipEl.style.clipPath, 'inset(50%)');
        syncNv(h, [
            { id: '1', c: [10, 20, 100, 80], i: [0, 0, 100, 80], r: 8, o: 0.5, occ: false, cp, z: 1 },
        ], { scale: 1 });
        assert.equal(a.clipEl.style.visibility, 'visible');
        assert.equal(a.clipEl.style.clipPath, cp);
        syncNv(h, [
            { id: '1', c: [10, 20, 100, 80], i: [0, 0, 100, 80], r: 0, o: 1, cp: '', z: 1 },
        ], { scale: 1 });
        assert.equal(a.clipEl.style.opacity, '');
        assert.equal(a.clipEl.style.clipPath, '');
        assert.equal(a.containerEl.style.borderRadius, '');

        // Missing slot with a clip-path still advances the clip cursor for subsequent slots.
        syncNv(h, [
            { id: '999', c: [0, 0, 10, 10], i: [0, 0, 10, 10], cp: 'inset(10%)', z: 1 },
            { id: '1', c: [10, 20, 100, 80], i: [0, 0, 100, 80], cp: 'inset(25%)', z: 2 },
        ], { scale: 1 });
        assert.equal(a.clipEl.style.clipPath, 'inset(25%)');

        // (e) Hide/show preserves parent attachment without rewriting cssText.
        a.clipWrites.length = 0;
        syncNv(h, [{ id: '1', hide: true }]);
        assert.equal(a.clipEl.parentElement, h.nativeViews);
        assert.equal(a.clipEl.style.display, 'none');
        assert.equal(a.clipWrites.some(([p]) => p === 'cssText'), false);
        a.clipWrites.length = 0;
        syncNv(h, [{ id: '1', c: [10, 20, 100, 80], i: [0, 0, 100, 80], cp: 'inset(25%)', cpChanged: false, z: 2 }]);
        assert.equal(a.clipEl.style.display, 'block');
        assert.equal(a.clipWrites.some(([p]) => p === 'cssText'), false);

        // (f) prune = true removes detached slots and clears nativeViewFocusedId; prune = false skips scan.
        h.nativeViewFocusedId = bigId;
        b.clipEl.remove();
        syncNv(h, [], { prune: false });
        assert.equal(h.nativeViewSlots.has(bigId), true);
        syncNv(h, [], { prune: true });
        assert.equal(h.nativeViewSlots.has(bigId), false);
        assert.equal(h.nativeViewFocusedId, null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncNativeViews skips stale re-parented slots without mutating new owner or desyncing clipPaths, and avoids 1px clipped content jitter', () => {
    const { h: hA, doc } = setup();
    const canvasB = doc.createElement('canvas');
    doc.body.append(canvasB);
    const hB = bridge.mount(canvasB, () => {}, false, false, false, 'data-testid');
    try {
        const makeEl = id => {
            const clipEl = doc.createElement('div');
            clipEl.setAttribute('data-rune-native-view-id', String(id));
            const containerEl = doc.createElement('div');
            containerEl.setAttribute('data-rune-native-view-container', '');
            clipEl.insertBefore(containerEl, null);
            return { clipEl, containerEl };
        };

        // (a1) Canvas B adopts slot 1 before canvas A emits HIDE: B's wrapper stays untouched.
        const s1 = makeEl('1');
        bridge.attachNativeView(hA, '1', s1.clipEl, s1.containerEl);
        syncNv(hA, [{ id: '1', c: [0, 0, 100, 50], i: [0, 0, 100, 50], z: 1 }]);
        hA.nativeViewFocusedId = '1';

        bridge.attachNativeView(hB, '1', s1.clipEl, s1.containerEl);
        syncNv(hB, [{ id: '1', c: [30, 40, 200, 90], i: [0, 0, 200, 90], z: 3 }]);
        assert.equal(s1.clipEl.parentElement, hB.nativeViews);

        syncNv(hA, [{ id: '1', hide: true }]);
        assert.equal(hA.nativeViewSlots.has('1'), false);
        assert.equal(hA.nativeViewFocusedId, null);
        assert.equal(s1.clipEl.parentElement, hB.nativeViews);
        assert.equal(s1.clipEl.style.display, 'block');
        assert.equal(s1.clipEl.style.pointerEvents, 'auto');
        assert.equal(s1.clipEl.inert, false);
        assert.equal(s1.clipEl.style.transform, 'translate3d(30px,40px,0)');

        // (a2) Canvas B adopts slot 2 before canvas A emits a clip-path update followed by valid slot 3:
        // slot 2 is untouched by A, A drops slot 2 + focus, and slot 3 still gets its exact clipPath.
        const s2 = makeEl('2');
        const s3 = makeEl('3');
        bridge.attachNativeView(hA, '2', s2.clipEl, s2.containerEl);
        bridge.attachNativeView(hA, '3', s3.clipEl, s3.containerEl);
        syncNv(hA, [
            { id: '2', c: [0, 0, 80, 40], i: [0, 0, 80, 40], z: 1 },
            { id: '3', c: [0, 50, 80, 40], i: [0, 0, 80, 40], z: 2 },
        ]);
        hA.nativeViewFocusedId = '2';

        bridge.attachNativeView(hB, '2', s2.clipEl, s2.containerEl);
        syncNv(hB, [{ id: '2', c: [12, 16, 150, 70], i: [0, 0, 150, 70], cp: 'inset(5%)', z: 4 }]);

        syncNv(hA, [
            { id: '2', c: [99, 99, 10, 10], i: [0, 0, 10, 10], cp: 'inset(40%)', z: 1 },
            { id: '3', c: [0, 50, 80, 40], i: [0, 0, 80, 40], cp: 'inset(15%)', z: 2 },
        ]);
        assert.equal(hA.nativeViewSlots.has('2'), false);
        assert.equal(hA.nativeViewFocusedId, null);
        assert.equal(s2.clipEl.style.transform, 'translate3d(12px,16px,0)');
        assert.equal(s2.clipEl.style.clipPath, 'inset(5%)');
        assert.equal(s3.clipEl.style.clipPath, 'inset(15%)');

        // (b) Fractional clip move with constant content origin (cx + ix, cy + iy) preserves scx + six and scy + siy.
        const parseT = el => {
            const m = /^translate3d\((-?[\d.]+)px,(-?[\d.]+)px,0\)$/.exec(el.style.transform);
            assert.ok(m, `unexpected transform: ${el.style.transform}`);
            assert.ok(!el.style.transform.includes('-0px'), `must not emit -0px: ${el.style.transform}`);
            return [Number(m[1]), Number(m[2])];
        };
        for (const [scale, contentX, contentY, clips] of [
            [2, 10.2, 20.2, [[10.0, 20.0], [10.3, 20.3], [10.4, 20.1], [10.6, 20.6]]],
            [1.5, 10.2, 15.2, [[10.0, 15.0], [10.4, 15.4], [10.5, 15.1], [10.7, 15.6]]],
        ]) {
            const expectedX = Math.round(contentX * scale) / scale;
            const expectedY = Math.round(contentY * scale) / scale;
            for (const [cx, cy] of clips) {
                syncNv(hA, [{ id: '3', c: [cx, cy, 80, 40], i: [contentX - cx, contentY - cy, 80, 40], cpChanged: false, z: 2 }], { scale });
                const [scx, scy] = parseT(s3.clipEl);
                const [six, siy] = parseT(s3.containerEl);
                assert.ok(Math.abs((scx + six) - expectedX) < 1e-12, `scale=${scale} cx=${cx}: ${scx}+${six} != ${expectedX}`);
                assert.ok(Math.abs((scy + siy) - expectedY) < 1e-12, `scale=${scale} cy=${cy}: ${scy}+${siy} != ${expectedY}`);
            }
        }
    } finally {
        bridge.destroy(hA);
        bridge.destroy(hB);
    }
});

test('nativeViews focus handoff handles Enter, Refused, ClickedIn, iframe blur, TabbedOut, Reclaim, and external blur', async () => {
    const { h, doc, win, canvas, events } = setup();
    try {
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '7');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        const firstInput = doc.createElement('input');
        firstInput.type = 'text';
        const lastButton = doc.createElement('button');
        containerEl.insertBefore(firstInput, null);
        containerEl.insertBefore(lastButton, null);
        clipEl.insertBefore(containerEl, null);

        bridge.attachNativeView(h, '7', clipEl, containerEl);
        syncNv(h, [{ id: '7', c: [0, 0, 200, 100], i: [0, 0, 200, 100], z: 1 }]);

        // 1. Forward Enter focuses first focusable child and emits `entered`.
        events.length = 0;
        bridge.focusNativeView(h, JSON.stringify({ kind: 'enter', id: '7', backward: false, seq: 11 }));
        await Promise.resolve();
        assert.equal(doc.activeElement, firstInput);
        assert.equal(bridge.hasNativeViewFocus(h), true);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'entered', id: '7', seq: 11 }],
        );

        // 2. Internal Tab from firstInput does NOT emit tabbed_out; Shift+Tab at firstInput DOES.
        events.length = 0;
        let prevented = false;
        h.nativeViews.dispatchEvent({ type: 'keydown', target: firstInput, key: 'Tab', shiftKey: false, preventDefault() { prevented = true; } });
        assert.equal(prevented, false);
        assert.equal(events.filter(e => e.kind === 'native_view_focus').length, 0);

        h.nativeViews.dispatchEvent({ type: 'keydown', target: firstInput, key: 'Tab', shiftKey: true, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'tabbed_out', id: '7', backward: true }],
        );

        // 3. Backward Enter focuses last focusable child (`lastButton`), and forward Tab exits.
        events.length = 0;
        bridge.focusNativeView(h, JSON.stringify({ kind: 'enter', id: '7', backward: true, seq: 12 }));
        await Promise.resolve();
        assert.equal(doc.activeElement, lastButton);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'entered', id: '7', seq: 12 }],
        );

        events.length = 0;
        prevented = false;
        h.nativeViews.dispatchEvent({ type: 'keydown', target: lastButton, key: 'Tab', shiftKey: false, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'tabbed_out', id: '7', backward: false }],
        );

        // 4. Reclaim restores DOM focus back to the Rune canvas.
        bridge.focusNativeView(h, JSON.stringify({ kind: 'reclaim', id: '7' }));
        await Promise.resolve();
        assert.equal(doc.activeElement, canvas);
        assert.equal(bridge.hasNativeViewFocus(h), false);

        // 5. Direct user click-in (`focusin`) reports `clicked_in` and arms Tab sentinels.
        events.length = 0;
        firstInput.focus();
        h.nativeViews.dispatchEvent({ type: 'focusin', target: firstInput });
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'clicked_in', id: '7' }],
        );
        const slot = h.nativeViewSlots.get('7');
        assert.equal(slot.startSentinel.tabIndex, 0);
        assert.equal(slot.endSentinel.tabIndex, 0);

        // Landing on end sentinel (cross-origin iframe Tab exit) emits `tabbed_out` forward.
        events.length = 0;
        h.nativeViews.dispatchEvent({ type: 'focusin', target: slot.endSentinel });
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'tabbed_out', id: '7', backward: false }],
        );
        assert.equal(slot.endSentinel.tabIndex, -1);

        // 6. Cross-origin iframe click-in via window blur with document.activeElement === iframe.
        const iframe = doc.createElement('iframe');
        containerEl.insertBefore(iframe, null);
        events.length = 0;
        doc.activeElement = iframe;
        win.dispatchEvent({ type: 'blur' });
        await Promise.resolve();
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'clicked_in', id: '7' }],
        );

        // 7. Going inert while focused reclaims focus back to canvas even if inert drops focus to body.
        syncNv(h, [{ id: '7', c: [0, 0, 200, 100], i: [0, 0, 200, 100], in: true, z: 1 }]);
        await Promise.resolve();
        assert.equal(doc.activeElement, canvas);

        // 8. Entering an inert slot emits `refused`.
        events.length = 0;
        bridge.focusNativeView(h, JSON.stringify({ kind: 'enter', id: '7', backward: false, seq: 13 }));
        await Promise.resolve();
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'refused', id: '7', seq: 13 }],
        );

        // 9. Focus leaving hosted DOM to an external host element emits `blurred` and Reclaim does NOT steal host focus.
        syncNv(h, [{ id: '7', c: [0, 0, 200, 100], i: [0, 0, 200, 100], z: 1 }]);
        const hostInput = doc.createElement('input');
        doc.body.append(hostInput);
        firstInput.focus();
        h.nativeViews.dispatchEvent({ type: 'focusin', target: firstInput });
        events.length = 0;
        hostInput.focus();
        h.nativeViews.dispatchEvent({ type: 'focusout', target: firstInput, relatedTarget: hostInput });
        await Promise.resolve();
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'blurred', id: '7' }],
        );
        bridge.focusNativeView(h, JSON.stringify({ kind: 'reclaim', id: '7' }));
        await Promise.resolve();
        assert.equal(doc.activeElement, hostInput, 'reclaim must not steal focus from external host element');
    } finally {
        bridge.destroy(h);
    }
});

test('nativeViews large form (>256 focusable inputs) does not exit Tab early and enters last input backward', async () => {
    const { h, doc, events } = setup();
    try {
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '9');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        const inputs = [];
        for (let i = 0; i < 300; i++) {
            const inp = doc.createElement('input');
            inp.type = 'text';
            containerEl.insertBefore(inp, null);
            inputs.push(inp);
        }
        clipEl.insertBefore(containerEl, null);

        bridge.attachNativeView(h, '9', clipEl, containerEl);
        syncNv(h, [{ id: '9', c: [0, 0, 200, 100], i: [0, 0, 200, 100], z: 1 }]);

        // Tab on the 256th input (index 255) stays inside the form.
        events.length = 0;
        let prevented = false;
        h.nativeViews.dispatchEvent({ type: 'keydown', target: inputs[255], key: 'Tab', shiftKey: false, preventDefault() { prevented = true; } });
        assert.equal(prevented, false);
        assert.equal(events.filter(e => e.kind === 'native_view_focus').length, 0);

        // Backward Enter focuses the true last input (index 299), and forward Tab exits there.
        bridge.focusNativeView(h, JSON.stringify({ kind: 'enter', id: '9', backward: true, seq: 21 }));
        await Promise.resolve();
        assert.equal(doc.activeElement, inputs[299]);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'entered', id: '9', seq: 21 }],
        );

        events.length = 0;
        prevented = false;
        h.nativeViews.dispatchEvent({ type: 'keydown', target: inputs[299], key: 'Tab', shiftKey: false, preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(
            events.filter(e => e.kind === 'native_view_focus'),
            [{ kind: 'native_view_focus', event: 'tabbed_out', id: '9', backward: false }],
        );
    } finally {
        bridge.destroy(h);
    }
});

test('nativeViews follows page height in document mode, chains unhandled wheel to canvas, and cleans up on destroy', () => {
    const { h, doc, canvas } = setup({ page: true });
    try {
        bridge.syncPage(h, 1800, false);
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '3');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        const scroller = doc.createElement('div');
        scroller.style.overflowY = 'auto';
        scroller.scrollHeight = 500;
        scroller.clientHeight = 100;
        scroller.scrollTop = 0;
        containerEl.insertBefore(scroller, null);
        clipEl.insertBefore(containerEl, null);

        bridge.attachNativeView(h, '3', clipEl, containerEl);
        assert.ok(h.nativeViews.style.cssText.includes('position:absolute'));
        assert.ok(h.nativeViews.style.cssText.includes('height:1800px'));

        bridge.syncPage(h, 2400, false);
        assert.equal(h.nativeViews.style.height, '2400px');

        // Wheel downward while inner scroller has room stays with hosted DOM (not forwarded).
        let forwardedWheels = 0;
        canvas.addEventListener('wheel', () => { forwardedWheels += 1; });
        h.nativeViews.dispatchEvent({ type: 'wheel', target: scroller, deltaX: 0, deltaY: 40, preventDefault() {} });
        assert.equal(forwardedWheels, 0, 'scrollable hosted child must keep wheel while not at boundary');

        // Wheel upward at scrollTop === 0 chains to Rune canvas.
        h.nativeViews.dispatchEvent({ type: 'wheel', target: scroller, deltaX: 0, deltaY: -40, preventDefault() {} });
        assert.equal(forwardedWheels, 1, 'boundary wheel must chain to Rune canvas');

        const layer = h.nativeViews;
        bridge.destroy(h);
        assert.equal(h.nativeViews, null);
        assert.equal(layer.parentElement, null);
        assert.equal(clipEl.parentElement, null);
    } finally {
        bridge.destroy(h);
    }
});

test('beforeinput historyUndo and historyRedo prevent default and forward platform Undo/Redo key chords', () => {
    // iOS / iPadOS / macOS: metaKey: true, ctrlKey: false.
    for (const platform of ['iPhone', 'MacIntel']) {
        const { events, h } = setup({ platform });
            try {
                bridge.sync(h, 'composer', 'hello world', 0, 11, 11, false);
                bridge.activate(h);
                events.length = 0;

                assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyUndo' }), true);
                assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyRedo' }), true);
                assert.deepEqual(events, [
                    { kind: 'key', key: 'z', code: 'KeyZ', shift: false, ctrl: false, alt: false, meta: true, repeat: false },
                    { kind: 'key', key: 'z', code: 'KeyZ', shift: true, ctrl: false, alt: false, meta: true, repeat: false },
                ]);

                // Single-line semantic <input> and secure <password> also intercept historyUndo/Redo.
                events.length = 0;
                bridge.sync(h, 'email', 'a@b.co', 0, 6, 6, false, true, 'email', 'email');
                assert.equal(dispatchBeforeInput(h.input, { inputType: 'historyUndo' }), true);
                // Inactive textarea is ignored while h.input is the active field.
                assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyUndo' }), false);
                assert.deepEqual(events, [
                    { kind: 'key', key: 'z', code: 'KeyZ', shift: false, ctrl: false, alt: false, meta: true, repeat: false },
                ]);

                events.length = 0;
                bridge.sync(h, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password');
                assert.equal(dispatchBeforeInput(h.password, { inputType: 'historyUndo' }), true);
                assert.equal(events.length, 1);
                assert.equal(events[0].meta, true);

                // While actively composing, preventDefault still fires but no Undo key is forwarded.
                events.length = 0;
                bridge.sync(h, 'composer', 'hello', 0, 5, 5, false);
                assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyUndo', isComposing: true }), true);
                h.textarea.dispatchEvent({ type: 'compositionstart' });
                assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyRedo' }), true);
                assert.equal(events.length, 0);
            } finally {
                bridge.destroy(h);
            }
        }

    // Non-Mac / Android / Linux: ctrlKey: true, metaKey: false.
    const { events, h } = setup({ platform: 'Linux armv8l' });
    try {
        bridge.sync(h, 'composer', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        events.length = 0;

        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyUndo' }), true);
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyRedo' }), true);
        assert.deepEqual(events, [
            { kind: 'key', key: 'z', code: 'KeyZ', shift: false, ctrl: true, alt: false, meta: false, repeat: false },
            { kind: 'key', key: 'z', code: 'KeyZ', shift: true, ctrl: true, alt: false, meta: false, repeat: false },
        ]);
    } finally {
        bridge.destroy(h);
    }
});

test('rapid QuickType/dictation input bursts advance mirrored state optimistically, deduplicate compositionupdate microtasks, and reconcile on sync', async () => {
    const { canvas, events, h } = setup();
    try {
        // 1. Back-to-back iOS QuickType autocorrect + space + dictation burst before sync().
        bridge.sync(h, 'field', 'teh', 0, 3, 3, false);
        bridge.activate(h);
        events.length = 0;

        h.textarea.value = 'the';
        h.textarea.setSelectionRange(3, 3, 'forward');
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertReplacementText', isComposing: false });

        h.textarea.value = 'the ';
        h.textarea.setSelectionRange(4, 4, 'forward');
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', isComposing: false });

        h.textarea.value = 'the quick brown';
        h.textarea.setSelectionRange(15, 15, 'forward');
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', isComposing: false });

        assert.deepEqual(events, [
            { kind: 'edit', key: 'field', base: 0, expected: 'teh', start: 1, end: 3, text: 'he', anchor: 3, focus: 3 },
            { kind: 'edit', key: 'field', base: 0, expected: 'the', start: 3, end: 3, text: ' ', anchor: 4, focus: 4 },
            { kind: 'edit', key: 'field', base: 0, expected: 'the ', start: 4, end: 4, text: 'quick brown', anchor: 15, focus: 15 },
        ]);
        assert.equal(h.value, 'the quick brown');
        assert.equal(h.domValue, 'the quick brown');
        assert.deepEqual(h.selection, [15, 15, 'forward']);

        // Re-activating after focus collapse restores the optimistic caret, not the stale pre-burst caret.
        canvas.focus();
        h.textarea.selectionStart = 0;
        h.textarea.selectionEnd = 0;
        bridge.activate(h);
        assert.equal(h.textarea.selectionStart, 15);
        assert.equal(h.textarea.selectionEnd, 15);

        // 2. Back-to-back edits across CRLF preserve untouched \r\n offsets without sync() in between.
        events.length = 0;
        bridge.sync(h, 'field', 'a\r\nb', 0, 4, 4, false);
        h.textarea.value = 'Xa\nb';
        h.textarea.setSelectionRange(1, 1, 'forward');
        h.textarea.dispatchEvent({ type: 'input', isComposing: false });
        h.textarea.value = 'Xa\nbY';
        h.textarea.setSelectionRange(5, 5, 'forward');
        h.textarea.dispatchEvent({ type: 'input', isComposing: false });
        assert.deepEqual(events, [
            { kind: 'edit', key: 'field', base: 0, expected: 'a\r\nb', start: 0, end: 0, text: 'X', anchor: 1, focus: 1 },
            { kind: 'edit', key: 'field', base: 0, expected: 'Xa\r\nb', start: 5, end: 5, text: 'Y', anchor: 6, focus: 6 },
        ]);
        assert.equal(h.value, 'Xa\r\nbY');
        assert.equal(h.domValue, 'Xa\nbY');

        // 3. Deferred sync() cleanly reconciles if Rust clamped or transformed the optimistic burst.
        events.length = 0;
        bridge.sync(h, 'field', 'clamp', 0, 5, 5, false);
        assert.equal(h.value, 'clamp');
        assert.equal(h.domValue, 'clamp');
        assert.equal(h.textarea.value, 'clamp');
        h.textarea.value = 'clamp!';
        h.textarea.setSelectionRange(6, 6, 'forward');
        h.textarea.dispatchEvent({ type: 'input', isComposing: false });
        assert.equal(events[0].expected, 'clamp');

        // 4. Synchronous sync() inside callback (e.g. max_len clamp / formatter) must NOT be
        // overwritten by changed()'s optimistic update.
        const ctxSync = setup();
        let hSync;
        try {
            const syncEvents = [];
            hSync = bridge.mount(ctxSync.canvas, msg => {
                const ev = JSON.parse(msg);
                syncEvents.push(ev);
                if (ev.kind === 'edit') {
                    // Simulate Rust clamping 'abcdef' -> 'abc' synchronously during web_edit_context.
                    bridge.sync(hSync, 'capped', 'abc', 0, 3, 3, false);
                }
            }, false, false, false);
            bridge.sync(hSync, 'capped', 'ab', 0, 2, 2, false);
            bridge.activate(hSync);
            hSync.textarea.value = 'abcdef';
            hSync.textarea.setSelectionRange(6, 6, 'forward');
            hSync.textarea.dispatchEvent({ type: 'input', isComposing: false });
            assert.equal(syncEvents.length, 1);
            assert.equal(syncEvents[0].expected, 'ab');
            assert.equal(hSync.value, 'abc', 'authoritative synchronous sync must win over optimistic value');
            assert.equal(hSync.domValue, 'abc');
            assert.equal(hSync.textarea.value, 'abc');
            assert.deepEqual(hSync.selection, [3, 3, 'forward']);
        } finally {
            if (hSync) bridge.destroy(hSync);
            bridge.destroy(ctxSync.h);
        }

        // 5. compositionupdate + synchronous input must not double-emit preedit, Safari trailing
        // insertFromComposition after compositionend must not duplicate edit, and a subsequent
        // input before sync() diffs cleanly against the committed composition.
        events.length = 0;
        bridge.sync(h, 'field', 'hi', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'hiに';
        h.textarea.setSelectionRange(3, 3, 'forward');
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'に' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', isComposing: true });
        await Promise.resolve();
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'hi', start: 2, end: 2, text: 'に', anchor: 3, focus: 3 },
        ], 'queued compositionupdate microtask must be cancelled by synchronous input');
        assert.equal(h.value, 'hi', 'preedit must not advance committed snapshot');
        assert.equal(h.domValue, 'hi');

        events.length = 0;
        h.textarea.value = 'hi日本';
        h.textarea.setSelectionRange(4, 4, 'forward');
        h.textarea.dispatchEvent({ type: 'compositionend', data: '日本' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertFromComposition', isComposing: false });
        h.textarea.value = 'hi日本!';
        h.textarea.setSelectionRange(5, 5, 'forward');
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', isComposing: false });
        assert.deepEqual(events, [
            { kind: 'edit', key: 'field', base: 0, expected: 'hi', start: 2, end: 2, text: '日本', anchor: 4, focus: 4 },
            { kind: 'sync' },
            { kind: 'edit', key: 'field', base: 0, expected: 'hi日本', start: 4, end: 4, text: '!', anchor: 5, focus: 5 },
        ]);

        // 6. Stale compositionupdate microtask from an ended composition cannot fire into a new one.
        events.length = 0;
        bridge.sync(h, 'field', 'a', 0, 1, 1, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'aか';
        h.textarea.setSelectionRange(2, 2, 'forward');
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'か' });
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'か' });
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        await Promise.resolve();
        assert.equal(events.length, 0, 'stale compositionupdate microtask from prior session must be ignored');
    } finally {
        bridge.destroy(h);
    }
});

test('iOS Safari data.items-only photo paste offers original files, downscales >4 MP transcodes, retries 0.5x, and zeroes canvas in finally', async () => {
    const origCreateBitmap = globalThis.createImageBitmap;
    const origOffscreen = globalThis.OffscreenCanvas;
    const { events, h } = setup();
    try {
        // 1. data.files empty + data.items contains file (iOS Safari photo paste):
        // original JPEG bytes must be offered in `files` without PNG transcoding.
        bridge.sync(h, 'composer', '', 0, 0, 0, false);
        const jpegBytes = new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10]);
        const jpegFile = new Blob([jpegBytes], { type: 'image/jpeg' });
        Object.defineProperty(jpegFile, 'name', { value: 'IMG_0001.JPG' });

        let claimedId = null;
        const ctxOffer = setup();
        let hOffer;
        try {
            let offeredEvent = null;
            hOffer = bridge.mount(ctxOffer.canvas, msg => {
                const ev = JSON.parse(msg);
                if (ev.kind === 'paste') {
                    offeredEvent = ev;
                    if (ev.files?.length) {
                        claimedId = ev.files[0].id;
                        assert.equal(bridge.claimWebFile(claimedId), true);
                    }
                }
            }, false, false, false);
            bridge.sync(hOffer, 'composer', '', 0, 0, 0, false);
            hOffer.textarea.dispatchEvent({
                type: 'paste',
                preventDefault() {},
                clipboardData: {
                    files: [],
                    items: [
                        { kind: 'string', type: 'text/plain' },
                        { kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile },
                    ],
                    getData: () => '',
                },
            });
            assert.ok(offeredEvent);
            assert.equal(offeredEvent.image, true);
            assert.equal(offeredEvent.files.length, 1);
            assert.equal(offeredEvent.files[0].name, 'IMG_0001.JPG');
            assert.equal(offeredEvent.files[0].type, 'image/jpeg');
            assert.equal(offeredEvent.files[0].size, jpegBytes.length);
            const rawRead = await bridge.readWebFile(claimedId, 1024);
            assert.deepEqual(rawRead, jpegBytes);
            bridge.releaseWebFile(claimedId);
            claimedId = null;

            // Secure password field must still withhold files and images even from data.items.
            offeredEvent = null;
            bridge.sync(hOffer, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password');
            hOffer.password.dispatchEvent({
                type: 'paste',
                preventDefault() {},
                clipboardData: {
                    files: [],
                    items: [{ kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile }],
                    getData: () => 'secret-paste',
                },
            });
            assert.deepEqual(offeredEvent, { kind: 'paste', text: 'secret-paste', html: '', image: false, files: [] });
        } finally {
            if (claimedId !== null) bridge.releaseWebFile(claimedId);
            if (hOffer) bridge.destroy(hOffer);
            bridge.destroy(ctxOffer.h);
        }

        // 2. 12 MP (4032x3024) transcode: downscales proportionally to <= 4_000_000 px, retries
        // once at 0.5x when PNG exceeds max, and always zeroes canvas.width = canvas.height = 0.
        const createdCanvases = [];
        const drawCalls = [];
        let closedCount = 0;
        let blobMode = 'fit';
        const smallPng = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 1, 2, 3, 4]);
        const bigPng = new Uint8Array(2048);

        Object.defineProperty(globalThis, 'createImageBitmap', {
            value: async () => ({ width: 4032, height: 3024, close() { closedCount++; } }),
            configurable: true,
        });
        Object.defineProperty(globalThis, 'OffscreenCanvas', {
            value: class TrackingOffscreenCanvas {
                constructor(w, bh) {
                    this.width = w;
                    this.height = bh;
                    this.initial = [w, bh];
                    this.encodeSizes = [];
                    createdCanvases.push(this);
                }
                getContext() {
                    return {
                        drawImage: (_bmp, x, y, dw, dh) => drawCalls.push([x, y, dw, dh]),
                    };
                }
                async convertToBlob() {
                    this.encodeSizes.push([this.width, this.height]);
                    if (blobMode === 'throw') throw new Error('encode failed');
                    if (blobMode === 'retry' && this.encodeSizes.length === 1) {
                        return new Blob([bigPng], { type: 'image/png' });
                    }
                    return new Blob([smallPng], { type: 'image/png' });
                }
            },
            configurable: true,
        });

        const runPaste = async (max) => {
            let promise;
            const ctx = setup();
            let hc;
            try {
                hc = bridge.mount(ctx.canvas, msg => {
                    const ev = JSON.parse(msg);
                    if (ev.kind === 'paste' && ev.image) promise = bridge.pastedImage(hc, max);
                }, false, false, false);
                bridge.sync(hc, 'editor', '', 0, 0, 0, false);
                hc.textarea.dispatchEvent({
                    type: 'paste',
                    preventDefault() {},
                    clipboardData: {
                        files: [],
                        items: [{ kind: 'file', type: 'image/jpeg', getAsFile: () => jpegFile }],
                        getData: () => '',
                    },
                });
                return await promise;
            } finally {
                if (hc) bridge.destroy(hc);
                bridge.destroy(ctx.h);
            }
        };

        // Pass 1: 12 MP downscaled to <= 4_000_000 px with aspect ratio preserved.
        blobMode = 'fit';
        const outFit = await runPaste(1024);
        assert.deepEqual(outFit, smallPng);
        const c1 = createdCanvases.at(-1);
        assert.equal(c1.initial[0], 2309);
        assert.equal(c1.initial[1], 1732);
        assert.ok(c1.initial[0] * c1.initial[1] <= 4_000_000);
        assert.ok(Math.abs(c1.initial[0] / c1.initial[1] - 4032 / 3024) < 0.01);
        assert.deepEqual(drawCalls.at(-1), [0, 0, 2309, 1732]);
        assert.equal(c1.width, 0, 'canvas.width must be zeroed in finally');
        assert.equal(c1.height, 0, 'canvas.height must be zeroed in finally');
        assert.equal(closedCount, 1);

        // Pass 2: First PNG exceeds max -> retries once at 0.5x scale (1154x866) and succeeds.
        blobMode = 'retry';
        const outRetry = await runPaste(1024);
        assert.deepEqual(outRetry, smallPng);
        const c2 = createdCanvases.at(-1);
        assert.deepEqual(c2.encodeSizes, [[2309, 1732], [1154, 866]]);
        assert.deepEqual(drawCalls.at(-1), [0, 0, 1154, 866]);
        assert.equal(c2.width, 0);
        assert.equal(c2.height, 0);
        assert.equal(closedCount, 2);

        // Pass 3: Error inside convertToBlob still zeroes canvas and closes bitmap in finally.
        blobMode = 'throw';
        const outErr = await runPaste(1024);
        assert.equal(outErr, undefined);
        const c3 = createdCanvases.at(-1);
        assert.equal(c3.width, 0);
        assert.equal(c3.height, 0);
        assert.equal(closedCount, 3);
    } finally {
        bridge.destroy(h);
        Object.defineProperty(globalThis, 'createImageBitmap', { value: origCreateBitmap, configurable: true });
        Object.defineProperty(globalThis, 'OffscreenCanvas', { value: origOffscreen, configurable: true });
    }
});

test('sync wires enterkeyhint for all 7 variants, InputMode::Search default, secure fields, and clears on blur', () => {
    const { h } = setup();
    try {
        // Multi-line <textarea> receives all 7 explicit enterkeyhint tokens.
        for (const hint of ['enter', 'done', 'go', 'next', 'previous', 'search', 'send']) {
            bridge.sync(h, 'composer', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, hint);
            assert.equal(h.field, h.textarea);
            assert.equal(h.textarea.getAttribute('enterkeyhint'), hint);
        }

        // Single-line semantic <input> receives explicit enterkeyhint and clears stale attr on textarea.
        bridge.sync(h, 'email', '', 0, 0, 0, false, true, 'email', 'email', '', false, '', '', '', false, 'next');
        assert.equal(h.field, h.input);
        assert.equal(h.input.getAttribute('enterkeyhint'), 'next');
        assert.equal(h.textarea.getAttribute('enterkeyhint'), null);

        // InputMode::Search defaults to enterkeyhint="search" when hint is empty.
        bridge.sync(h, 'search', '', 0, 0, 0, false, true, 'search', '', '', false, '', '', '', false, '');
        assert.equal(h.input.getAttribute('enterkeyhint'), 'search');

        // Explicit enterkeyhint overrides InputMode::Search default.
        bridge.sync(h, 'search', '', 0, 0, 0, false, true, 'search', '', '', false, '', '', '', false, 'go');
        assert.equal(h.input.getAttribute('enterkeyhint'), 'go');

        // Plain field with empty enterKeyHint removes enterkeyhint attribute.
        bridge.sync(h, 'plain', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, '');
        assert.equal(h.textarea.getAttribute('enterkeyhint'), null);

        // Secure password field supports explicit enterkeyhint and omits it by default.
        bridge.sync(h, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password', '', false, '', '', '', false, 'done');
        assert.equal(h.password.getAttribute('enterkeyhint'), 'done');
        bridge.sync(h, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password', '', false, '', '', '', false, '');
        assert.equal(h.password.getAttribute('enterkeyhint'), null);

        // Clearing focus removes enterkeyhint from all parked hidden fields.
        bridge.sync(h, 'composer', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, 'send');
        assert.equal(h.textarea.getAttribute('enterkeyhint'), 'send');
        bridge.sync(h, '', '', 0, 0, 0, false);
        assert.equal(h.textarea.getAttribute('enterkeyhint'), null);
        assert.equal(h.input.getAttribute('enterkeyhint'), null);
        assert.equal(h.password.getAttribute('enterkeyhint'), null);

        // 'enterkeyhint' is reserved and cannot be used as a custom testId attribute.
        const ctxRes = setup();
        const hRes = bridge.mount(ctxRes.canvas, () => {}, false, false, false, 'enterkeyhint');
        try {
            assert.equal(hRes.testIdAttr, 'data-testid');
        } finally {
            bridge.destroy(hRes);
            bridge.destroy(ctxRes.h);
        }
    } finally {
        bridge.destroy(h);
    }
});
test('wheelLineHeight measures default CSS line height, falls back safely, and cleans up probe', () => {
    const makeDoc = ({ rectH = 19.2, offsetH = 0, useDocEl = false, throwRect = false } = {}) => {
        const container = {
            children: [],
            appendChild(node) { this.children.push(node); node.parentElement = this; return node; },
            removeChild(node) { this.children = this.children.filter(c => c !== node); node.parentElement = null; },
        };
        let created = null;
        const doc = {
            body: useDocEl ? null : container,
            documentElement: useDocEl ? container : null,
            createElement(tag) {
                const attrs = new Map();
                created = {
                    tagName: tag.toUpperCase(),
                    style: { cssText: '' },
                    textContent: '',
                    offsetHeight: offsetH,
                    setAttribute(k, v) { attrs.set(k, v); },
                    getAttribute(k) { return attrs.get(k); },
                    getBoundingClientRect() {
                        if (throwRect) throw new Error('boom');
                        return { height: rectH };
                    },
                    remove() { container.removeChild(this); },
                };
                return created;
            },
        };
        return { doc, container, getCreated: () => created };
    };

    const ok = makeDoc({ rectH: 19.2 });
    assert.equal(bridge.wheelLineHeight(ok.doc), 19.2);
    assert.equal(ok.container.children.length, 0, 'probe must be removed after measurement');
    assert.equal(ok.getCreated().getAttribute('aria-hidden'), 'true');
    assert.match(ok.getCreated().style.cssText, /all:initial/);
    assert.match(ok.getCreated().style.cssText, /font-size:medium/);
    assert.match(ok.getCreated().style.cssText, /line-height:normal/);

    const off = makeDoc({ rectH: 0, offsetH: 21 });
    assert.equal(bridge.wheelLineHeight(off.doc), 21);
    assert.equal(off.container.children.length, 0);

    const docEl = makeDoc({ rectH: 18, useDocEl: true });
    assert.equal(bridge.wheelLineHeight(docEl.doc), 18);
    assert.equal(docEl.container.children.length, 0);

    for (const bad of [0, -4, Number.NaN, Number.POSITIVE_INFINITY]) {
        const b = makeDoc({ rectH: bad, offsetH: 0 });
        assert.ok(Number.isNaN(bridge.wheelLineHeight(b.doc)), `expected NaN for rectH=${bad}`);
        assert.equal(b.container.children.length, 0);
    }

    assert.ok(Number.isNaN(bridge.wheelLineHeight(null)));
    assert.ok(Number.isNaN(bridge.wheelLineHeight({})));

    const boom = makeDoc({ throwRect: true });
    assert.ok(Number.isNaN(bridge.wheelLineHeight(boom.doc)), 'throwing getBoundingClientRect must return NaN');
    assert.equal(boom.container.children.length, 0, 'probe must be removed even on throw');

    const badDoc = {
        body: { appendChild() { throw new Error('append'); } },
        createElement() { throw new Error('create'); },
    };
    assert.ok(Number.isNaN(bridge.wheelLineHeight(badDoc)), 'throwing createElement must return NaN');

    const throwingGetterDoc = {
        get body() { throw new Error('getter'); },
    };
    assert.ok(Number.isNaN(bridge.wheelLineHeight(throwingGetterDoc)), 'throwing doc.body getter must return NaN');

    const badAppendDoc = {
        body: { appendChild() { throw new Error('append'); } },
        createElement() { return { style: {}, remove() { throw new Error('remove'); } }; },
    };
    assert.ok(Number.isNaN(bridge.wheelLineHeight(badAppendDoc)), 'throwing appendChild/remove must return NaN');

    const badRemove = makeDoc({ rectH: 19 });
    const origCreate = badRemove.doc.createElement.bind(badRemove.doc);
    badRemove.doc.createElement = tag => {
        const el = origCreate(tag);
        el.remove = () => { throw new Error('remove'); };
        return el;
    };
    badRemove.container.removeChild = () => { throw new Error('removeChild'); };
    assert.equal(bridge.wheelLineHeight(badRemove.doc), 19, 'throwing cleanup must not mask measured height');
});

test('isMac matches KeyPlatform::from_browser_platform with userAgentData.platform precedence', () => {
    assert.equal(bridge.isMac({ userAgentData: { platform: 'macOS' }, platform: 'Linux x86_64' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: 'iOS' }, platform: 'Linux armv8l' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: 'Linux' }, platform: 'MacIntel' }), false);
    assert.equal(bridge.isMac({ userAgentData: { platform: 'Windows' }, platform: 'MacIntel' }), false);
    // Empty, whitespace, or case-insensitive "unknown" userAgentData.platform falls back to navigator.platform.
    assert.equal(bridge.isMac({ userAgentData: { platform: 'Unknown' }, platform: 'MacIntel' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: 'UNKNOWN' }, platform: 'iPhone' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: '  ' }, platform: 'iPad' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: '' }, platform: 'iPod' }), true);
    assert.equal(bridge.isMac({ userAgentData: { platform: 'unknown' }, platform: 'Win32' }), false);
    assert.equal(bridge.isMac({ platform: 'MacIntel' }), true);
    assert.equal(bridge.isMac({ platform: 'Linux x86_64' }), false);
    assert.equal(bridge.isMac(undefined), false);

    // beforeinput historyUndo honors userAgentData.platform over stale navigator.platform.
    const origNav = globalThis.navigator;
    const { events, h } = setup({ platform: 'Linux x86_64' });
    try {
        Object.defineProperty(globalThis, 'navigator', {
            value: { platform: 'Linux x86_64', userAgentData: { platform: 'macOS' } },
            configurable: true,
        });
        bridge.sync(h, 'composer', 'abc', 0, 3, 3, false);
        bridge.activate(h);
        events.length = 0;
        assert.equal(dispatchBeforeInput(h.textarea, { inputType: 'historyUndo' }), true);
        assert.deepEqual(events, [
            { kind: 'key', key: 'z', code: 'KeyZ', shift: false, ctrl: false, alt: false, meta: true, repeat: false },
        ]);
    } finally {
        Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        bridge.destroy(h);
    }
});

test('compositionend suppresses Safari trailing insertFromComposition even when send({ kind: "sync" }) runs bridge.sync synchronously', async () => {
    const ctx = setup();
    let hSync;
    const seen = [];
    try {
        hSync = bridge.mount(ctx.canvas, msg => {
            const ev = JSON.parse(msg);
            seen.push(ev);
            if (ev.kind === 'edit' || ev.kind === 'sync') {
                // Real wasm32 callback synchronously reconciles via bridge.sync() on edit and sync.
                bridge.sync(hSync, 'field', 'hi日本', 0, 4, 4, false);
            }
        }, false, false, false);
        bridge.sync(hSync, 'field', 'hi', 0, 2, 2, false);
        bridge.activate(hSync);
        seen.length = 0;

        hSync.textarea.dispatchEvent({ type: 'compositionstart' });
        hSync.textarea.value = 'hi日本';
        hSync.textarea.setSelectionRange(4, 4, 'forward');
        hSync.textarea.dispatchEvent({ type: 'compositionend', data: '日本' });
        // Safari fires trailing insertFromComposition in the same turn after compositionend.
        hSync.textarea.dispatchEvent({ type: 'input', inputType: 'insertFromComposition', isComposing: false });
        assert.deepEqual(seen, [
            { kind: 'edit', key: 'field', base: 0, expected: 'hi', start: 2, end: 2, text: '日本', anchor: 4, focus: 4 },
            { kind: 'sync' },
        ], 'synchronous bridge.sync inside send({ kind: "sync" }) must not wipe compositionJustEnded');

        // Microtask clears compositionJustEnded cleanly without interfering with subsequent input.
        await Promise.resolve();
        assert.equal(hSync.compositionJustEnded, false);
        seen.length = 0;
        hSync.textarea.value = 'hi日本!';
        hSync.textarea.setSelectionRange(5, 5, 'forward');
        hSync.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', isComposing: false });
        assert.deepEqual(seen, [
            { kind: 'edit', key: 'field', base: 0, expected: 'hi日本', start: 4, end: 4, text: '!', anchor: 5, focus: 5 },
        ]);
    } finally {
        if (hSync) bridge.destroy(hSync);
        bridge.destroy(ctx.h);
    }
});

test('enterkeyhint stays consistent across automation textboxes, parkHiddenFields, and wantAppIme transitions', () => {
    const ctx = setup();
    const hAuto = bridge.mount(ctx.canvas, () => {}, false, false, false, 'data-testid', true);
    try {
        // Seed a hidden field with enterkeyhint before activating an automation mirror textbox.
        bridge.sync(hAuto, 'plain', 'abc', 0, 3, 3, false, false, 'text', '', '', false, '', '', '', false, 'send');
        assert.equal(hAuto.textarea.getAttribute('enterkeyhint'), 'send');

        bridge.syncA11y(hAuto, JSON.stringify([
            { k: 'textbox', g: 'textarea', p: '#0/chat', r: [0, 0, 240, 60], o: 'textbox', t: 'Message', v: 'hi', ml: true, ti: 'chat-in' },
            { k: 'textbox', g: 'input', p: '#0/search', r: [0, 70, 240, 32], o: 'searchbox', t: 'Search', v: '', ti: 'search-in' },
        ]));
        const chatEl = hAuto.a11yByPath.get('#0/chat');
        const searchEl = hAuto.a11yByPath.get('#0/search');
        assert.ok(chatEl?._autoTextbox && searchEl?._autoTextbox);

        // Switching to automation textbox parks hidden fields (clearing their enterkeyhint)
        // and applies enterkeyhint to the focused automation textbox.
        bridge.sync(hAuto, '#0/chat', 'hi', 0, 2, 2, false, true, 'text', '', '', false, '', '', 'chat-in', false, 'send');
        assert.equal(hAuto.textarea.getAttribute('enterkeyhint'), null, 'parkHiddenFields must clear enterkeyhint');
        assert.equal(hAuto.input.getAttribute('enterkeyhint'), null);
        assert.equal(hAuto.password.getAttribute('enterkeyhint'), null);
        assert.equal(chatEl.getAttribute('enterkeyhint'), 'send');

        // Clearing enterKeyHint removes attribute from automation textbox.
        bridge.sync(hAuto, '#0/chat', 'hi', 0, 2, 2, false, true, 'text', '', '', false, '', '', 'chat-in', false, '');
        assert.equal(chatEl.getAttribute('enterkeyhint'), null);

        // InputMode::Search default also applies on automation textbox when hint is empty.
        bridge.sync(hAuto, '#0/search', '', 0, 0, 0, false, true, 'search', '', '', false, '', '', 'search-in', false, '');
        assert.equal(searchEl.getAttribute('enterkeyhint'), 'search');

        // Transitioning from single-line semantic <input> / secure <password> with enterkeyhint to wantAppIme
        // must clear enterkeyhint on [h.input, h.password] as well as h.textarea.
        bridge.sync(hAuto, 'email', '', 0, 0, 0, false, true, 'email', 'email', '', false, '', '', '', false, 'next');
        assert.equal(hAuto.input.getAttribute('enterkeyhint'), 'next');
        bridge.sync(hAuto, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true, '');
        assert.equal(hAuto.input.getAttribute('enterkeyhint'), null, 'wantAppIme must clear enterkeyhint on h.input');
        assert.equal(hAuto.password.getAttribute('enterkeyhint'), null, 'wantAppIme must clear enterkeyhint on h.password');
        assert.equal(hAuto.textarea.getAttribute('enterkeyhint'), null);

        bridge.sync(hAuto, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password', '', false, '', '', '', false, 'done');
        assert.equal(hAuto.password.getAttribute('enterkeyhint'), 'done');
        bridge.sync(hAuto, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true, '');
        assert.equal(hAuto.password.getAttribute('enterkeyhint'), null, 'wantAppIme must clear enterkeyhint on h.password');
    } finally {
        bridge.destroy(hAuto);
        bridge.destroy(ctx.h);
    }
});

test('presented hands off [data-rune-static] in web_document and full-window modes, strips data-rune-scroll-y, and transfers focus', () => {
    // 1. web_document mode: focus inside static snapshot moves to matching live mirror anchor.
    {
        const { doc, body, win, h } = setup({ page: true });
        const rafQueue = [];
        const savedRaf = globalThis.requestAnimationFrame;
        const savedCustomEvent = globalThis.CustomEvent;
        Object.defineProperty(globalThis, 'requestAnimationFrame', {
            value: fn => { rafQueue.push(fn); return rafQueue.length; },
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'CustomEvent', {
            value: class CustomEvent { constructor(type, init) { this.type = type; this.bubbles = !!init?.bubbles; } },
            configurable: true,
            writable: true,
        });
        try {
            const scrollCalls = [];
            win.scrollY = 0;
            h.lastScrollAt = -1000;
            doc.append(body);
            const staticStyle = doc.createElement('style');
            staticStyle.setAttribute('data-rune-static', '');
            const staticRoot = doc.createElement('main');
            staticRoot.setAttribute('data-rune-static', '');
            staticRoot.setAttribute('data-rune-scroll-y', '240');
            win.scrollTo = opts => {
                scrollCalls.push({ opts, staticStillPresent: staticRoot.hasAttribute('data-rune-static') });
                if (typeof opts === 'object' && opts && typeof opts.top === 'number') win.scrollY = opts.top;
            };
            const staticLink = doc.createElement('a');
            staticLink.id = 'docs-link';
            staticRoot.append(staticLink);
            body.append(staticStyle, staticRoot);
            staticLink.focus();
            assert.equal(doc.activeElement, staticLink);

            bridge.syncA11y(h, JSON.stringify([
                { k: 'link', p: '#0/docs-link', r: [0, 20, 120, 24], t: 'Docs', h: '/docs', i: 'docs-link' },
            ]));
            const liveLink = h.a11y.querySelector('#docs-link');
            assert.ok(liveLink, 'live mirror must contain matching anchor');

            bridge.presented(h);
            while (rafQueue.length) rafQueue.shift()();

            assert.equal(scrollCalls.length, 1, 'saved data-rune-scroll-y must be restored once');
            assert.deepEqual(scrollCalls[0].opts, { top: 240, behavior: 'instant' });
            assert.equal(scrollCalls[0].staticStillPresent, true, 'scroll must restore before removing [data-rune-static]');
            assert.equal(win.scrollY, 240);
            assert.equal(staticStyle.parentElement, null);
            assert.equal(staticRoot.hasAttribute('data-rune-static'), false);
            assert.equal(staticRoot.hasAttribute('data-rune-scroll-y'), false);
            assert.equal(staticRoot.hasAttribute('data-rune-static-hidden'), true);
            assert.equal(doc.activeElement, liveLink, 'focus must transfer from static snapshot to live mirror anchor');
        } finally {
            Object.defineProperty(globalThis, 'requestAnimationFrame', { value: savedRaf, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
            bridge.destroy(h);
        }
    }

    // 2. Full-window app mode (!page): cached static snapshot still hands off on presented() and focuses canvas.
    {
        const { doc, body, canvas, h } = setup({ page: false });
        const rafQueue = [];
        const savedRaf = globalThis.requestAnimationFrame;
        const savedCustomEvent = globalThis.CustomEvent;
        Object.defineProperty(globalThis, 'requestAnimationFrame', {
            value: fn => { rafQueue.push(fn); return rafQueue.length; },
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'CustomEvent', {
            value: class CustomEvent { constructor(type, init) { this.type = type; this.bubbles = !!init?.bubbles; } },
            configurable: true,
            writable: true,
        });
        try {
            doc.append(body);
            const staticStyle = doc.createElement('style');
            staticStyle.setAttribute('data-rune-static', '');
            const staticRoot = doc.createElement('div');
            staticRoot.setAttribute('data-rune-static', '');
            const staticBtn = doc.createElement('button');
            staticRoot.append(staticBtn);
            body.append(staticStyle, staticRoot);
            staticBtn.focus();

            bridge.presented(h);
            while (rafQueue.length) rafQueue.shift()();

            assert.equal(staticStyle.parentElement, null);
            assert.equal(staticRoot.hasAttribute('data-rune-static'), false);
            assert.equal(staticRoot.hasAttribute('data-rune-static-hidden'), true);
            assert.equal(doc.activeElement, canvas, 'full-window app mode falls back focus to canvas');
        } finally {
            Object.defineProperty(globalThis, 'requestAnimationFrame', { value: savedRaf, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
            bridge.destroy(h);
        }
    }
});

test('web_document keeps an offscreen canvas over the viewport until the first frame presents (#13471)', () => {
    const makeScrolled = (scrollY, page = true) => {
        const { doc, win, body } = installDom();
        win.scrollY = scrollY;
        win.innerHeight = 800;
        doc.documentElement.scrollHeight = 4860;
        const canvas = doc.createElement('canvas');
        canvas.style.transform = 'translate3d(0,0,0)';
        canvas.getBoundingClientRect = () => {
            const m = /translate3d\(0,\s*(-?[\d.]+)(?:px)?,\s*0\)/.exec(canvas.style.transform ?? '');
            const docTop = m ? Number(m[1]) : 0;
            const top = docTop - win.scrollY;
            return { left: 0, top, right: 1000, bottom: top + 1312, width: 1000, height: 1312 };
        };
        body.append(canvas);
        const h = bridge.mount(canvas, () => {}, false, false, page);
        return { doc, win, canvas, h };
    };

    // 1. Opened scrolled past the canvas: moved over scrollY on mount and band wrapper covers it.
    {
        const { win, canvas, h } = makeScrolled(2000);
        const savedCustomEvent = globalThis.CustomEvent;
        Object.defineProperty(globalThis, 'CustomEvent', {
            value: class CustomEvent { constructor(type, init) { this.type = type; this.bubbles = !!init?.bubbles; } },
            configurable: true,
            writable: true,
        });
        try {
            assert.equal(canvas.style.transform, 'translate3d(0,2000px,0)');
            assert.equal(h.band.style.height, '4860px');

            // Still overlapping the viewport: leave transform alone.
            win.scrollY = 2200;
            win.dispatchEvent({ type: 'scroll' });
            assert.equal(canvas.style.transform, 'translate3d(0,2000px,0)');

            // Scrolled wholly below the canvas: follow scrollY again.
            win.scrollY = 3500;
            win.dispatchEvent({ type: 'scroll' });
            assert.equal(canvas.style.transform, 'translate3d(0,3500px,0)');

            // Scrolled back up above the canvas (including negative overscroll): clamp to 0.
            win.scrollY = -40;
            win.dispatchEvent({ type: 'scroll' });
            assert.equal(canvas.style.transform, 'translate3d(0,0px,0)');

            // Shorter pre-present syncPage still keeps the band unclipped until presented().
            win.scrollY = 2000;
            win.dispatchEvent({ type: 'scroll' });
            bridge.syncPage(h, 1312, false);
            assert.equal(h.band.style.height, '4860px');

            // Once presented, band height returns to the live page height and scrolls stop moving it.
            canvas.style.transform = 'translate3d(0,1744px,0)';
            bridge.presented(h);
            assert.equal(h.band.style.height, '1312px');
            win.scrollY = 4000;
            win.dispatchEvent({ type: 'scroll' });
            assert.equal(canvas.style.transform, 'translate3d(0,1744px,0)');
        } finally {
            Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
            bridge.destroy(h);
        }
    }

    // 2. Opened scrolled while the canvas still overlaps the viewport: transform is untouched.
    {
        const { canvas, h } = makeScrolled(660);
        try {
            assert.equal(canvas.style.transform, 'translate3d(0,0,0)');
            assert.equal(h.band.style.height, '4860px');
        } finally {
            bridge.destroy(h);
        }
    }

    // 3. Full-window mode (!page) is untouched.
    {
        const { canvas, h } = makeScrolled(2000, false);
        try {
            assert.equal(canvas.style.transform, 'translate3d(0,0,0)');
        } finally {
            bridge.destroy(h);
        }
    }
});

test('holdStaticForA11y keeps [data-rune-static] until first syncA11y flush or explicit release', () => {
    for (const mode of ['patch', 'snapshot', 'release']) {
        const { doc, body, canvas, h } = setup({ page: false });
        const rafQueue = [];
        const savedRaf = globalThis.requestAnimationFrame;
        const savedCustomEvent = globalThis.CustomEvent;
        Object.defineProperty(globalThis, 'requestAnimationFrame', {
            value: fn => { rafQueue.push(fn); return rafQueue.length; },
            configurable: true,
            writable: true,
        });
        Object.defineProperty(globalThis, 'CustomEvent', {
            value: class CustomEvent { constructor(type, init) { this.type = type; this.bubbles = !!init?.bubbles; } },
            configurable: true,
            writable: true,
        });
        try {
            doc.append(body);
            const staticStyle = doc.createElement('style');
            staticStyle.setAttribute('data-rune-static', '');
            const staticRoot = doc.createElement('div');
            staticRoot.setAttribute('data-rune-static', '');
            const staticBtn = doc.createElement('button');
            staticRoot.append(staticBtn);
            body.append(staticStyle, staticRoot);
            staticBtn.focus();

            bridge.holdStaticForA11y(h, true);
            bridge.presented(h);
            while (rafQueue.length) rafQueue.shift()();

            assert.equal(staticRoot.hasAttribute('data-rune-static'), true, `${mode}: static root stays until mirror flush`);
            assert.equal(staticRoot.hasAttribute('data-rune-static-hidden'), false);

            if (mode === 'patch') bridge.syncA11y(h, '{"p":1,"d":[],"u":[]}');
            else if (mode === 'snapshot') bridge.syncA11y(h, '[]');
            else bridge.holdStaticForA11y(h, false);

            assert.equal(staticStyle.parentElement, null);
            assert.equal(staticRoot.hasAttribute('data-rune-static'), false, `${mode}: static root hands off`);
            assert.equal(staticRoot.hasAttribute('data-rune-static-hidden'), true);
            assert.equal(doc.activeElement, canvas);
        } finally {
            Object.defineProperty(globalThis, 'requestAnimationFrame', { value: savedRaf, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
            bridge.destroy(h);
        }
    }
});

test('takeWheelMeta queues DOM_DELTA_PIXEL metadata in FIFO order, delta-matches safely, evicts capture-stopped entries, and preserves forwarded wheelDelta', async () => {
    const { win, canvas, h } = setup();
    const out = new Float64Array(5);
    const seen = [];
    // Simulate winit's bubble-phase wheel listener registered before bridge.mount by unshifting it.
    const canvasWheels = canvas.listeners.get('wheel') ?? [];
    const syncWinitConsumer = event => {
        if (event.deltaMode !== 0) return;
        const buf = new Float64Array(5);
        const ok = bridge.takeWheelMeta(h, -event.deltaX, -event.deltaY, buf);
        seen.push({ ok, vals: [...buf] });
    };
    canvasWheels.unshift(syncWinitConsumer);
    canvas.listeners.set('wheel', canvasWheels);
    try {
        assert.equal(bridge.takeWheelMeta(h, 0, -100, out), false);
        assert.ok(Number.isNaN(out[0]));

        // 1. Direct canvas wheel captures metadata in capture phase before winit runs, and consume removes it.
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 100,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        assert.equal(seen.length, 1);
        assert.equal(seen[0].ok, true);
        assert.deepEqual(seen[0].vals, [0, 0, 100, 0, -120]);
        assert.equal(bridge.takeWheelMeta(h, 0, -100, out), false, 'consume must remove matched wheel metadata');
        assert.ok(Number.isNaN(out[0]));

        // 2. Absent legacy wheelDelta fields on DOM_DELTA_PIXEL write NaN in lanes 3..4;
        //    DOM_DELTA_LINE (1) and DOM_DELTA_PAGE (2) are ignored and never pollute the queue.
        seen.length = 0;
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 42,
            preventDefault() {},
        });
        assert.equal(seen.length, 1);
        assert.equal(seen[0].ok, true);
        assert.equal(seen[0].vals[0], 0);
        assert.equal(seen[0].vals[1], 0);
        assert.equal(seen[0].vals[2], 42);
        assert.ok(Number.isNaN(seen[0].vals[3]));
        assert.ok(Number.isNaN(seen[0].vals[4]));

        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 1,
            deltaX: 0,
            deltaY: 3,
            preventDefault() {},
        });
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 2,
            deltaX: 0,
            deltaY: 1,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        assert.equal(bridge.takeWheelMeta(h, 0, -3, out), false, 'DOM_DELTA_LINE must not be queued');
        assert.equal(bridge.takeWheelMeta(h, 0, -1, out), false, 'DOM_DELTA_PAGE must not be queued');

        // 3. Queued multi-event delivery: when winit queues multiple wheel events while its runner
        //    is busy (so bubble phase completes before Rust consumes either), both stay in FIFO
        //    order and match their respective logical (-deltaX, -deltaY) within 0.05 px.
        canvasWheels.shift(); // remove synchronous consumer to simulate queued winit delivery
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 100,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 80,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        // Mismatched delta (and tolerance > 0.05 px or non-finite) returns false without wiping valid entries.
        assert.equal(bridge.takeWheelMeta(h, 0, -40, out), false, 'mismatched delta must be rejected');
        assert.ok(Number.isNaN(out[0]));
        assert.equal(bridge.takeWheelMeta(h, 0, -100.06, out), false, 'delta outside 0.05 px tolerance must be rejected');
        assert.equal(bridge.takeWheelMeta(h, Number.NaN, -100, out), false, 'non-finite expected delta must be rejected');

        // Consume event1 (with minor DPR rounding within 0.05 px) then event2 in FIFO order.
        assert.equal(bridge.takeWheelMeta(h, 0, -100.03, out), true, 'event1 must survive bubble phase for queued delivery');
        assert.deepEqual([...out], [0, 0, 100, 0, -120]);
        assert.equal(bridge.takeWheelMeta(h, 0, -80, out), true, 'event2 must follow event1 in FIFO order');
        assert.deepEqual([...out], [0, 0, 80, 0, -120]);
        assert.equal(bridge.takeWheelMeta(h, 0, -80, out), false);

        // 4. stopImmediatePropagation():
        //    4a. An earlier bubble listener stops propagation of event1 so winit never receives it;
        //        when event2 is later consumed, stale event1 ahead of it is discarded.
        let blockNext = true;
        const stopListener = event => {
            if (blockNext) {
                blockNext = false;
                event.stopImmediatePropagation();
            }
        };
        canvasWheels.unshift(stopListener);
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 50,
            wheelDeltaX: 0,
            wheelDeltaY: -150,
            preventDefault() {},
        });
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 120,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        canvasWheels.shift(); // remove stopListener
        assert.equal(bridge.takeWheelMeta(h, 0, -120, out), true, 'event2 must match past stale stopped event1');
        assert.deepEqual([...out], [0, 0, 120, 0, -120]);
        assert.equal(bridge.takeWheelMeta(h, 0, -50, out), false, 'older unmatched event1 ahead of match must be discarded');

        //    4b. When winit queues an event and calls stopImmediatePropagation(), the entry remains consumable synchronously.
        const winitStopAndQueue = event => { event.stopImmediatePropagation(); };
        canvasWheels.unshift(winitStopAndQueue);
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 66.67,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        canvasWheels.shift();
        assert.equal(bridge.takeWheelMeta(h, 0, -66.67, out), true);
        assert.deepEqual([...out], [0, 0, 66.67, 0, -120]);

        //    4c. Capture-phase stopImmediatePropagation() before winit:
        //        A 100 px / -120 notch stopped in capture must be evicted on microtask flush so a
        //        subsequent equal-delta 100 px / -300 trackpad event receives -300 (never stale -120),
        //        while a legitimately queued winit event (runner.rs busy) that reaches bubble survives
        //        microtask flush and returns its exact metadata.
        let stopInCapture = true;
        const captureStopper = event => {
            if (stopInCapture) {
                stopInCapture = false;
                event.stopImmediatePropagation();
            }
        };
        canvas.addEventListener('wheel', captureStopper, { capture: true });
        try {
            // Stopped 100 px / -120 notch in capture (after bridge capture, before winit bubble).
            canvas.dispatchEvent({
                type: 'wheel',
                target: canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                preventDefault() {},
            });
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(h, 0, -100, out), false, 'capture-stopped 100 px / -120 notch must be evicted on microtask flush');

            // Subsequent equal-delta 100 px / -300 trackpad event (queued while runner.rs is busy)
            // reaches bubble, survives microtask flush, and returns -300 (never stale -120).
            canvas.dispatchEvent({
                type: 'wheel',
                target: canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -300,
                preventDefault() {},
            });
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(h, 0, -100, out), true, 'legitimately queued wheel reaching bubble must survive microtask flush');
            assert.deepEqual([...out], [0, 0, 100, 0, -300], 'subsequent equal-delta trackpad event must return -300, never stale -120');

            // Same sequence with synchronous winit consume and no intervening microtask flush:
            // capture-stopped 100 px / -120 is still evicted before the 100 px / -300 event consumes.
            stopInCapture = true;
            canvasWheels.unshift(syncWinitConsumer);
            seen.length = 0;
            try {
                canvas.dispatchEvent({
                    type: 'wheel',
                    target: canvas,
                    deltaMode: 0,
                    deltaX: 0,
                    deltaY: 100,
                    wheelDeltaX: 0,
                    wheelDeltaY: -120,
                    preventDefault() {},
                });
                assert.equal(seen.length, 0, 'capture-stopped event must not reach winit');
                canvas.dispatchEvent({
                    type: 'wheel',
                    target: canvas,
                    deltaMode: 0,
                    deltaX: 0,
                    deltaY: 100,
                    wheelDeltaX: 0,
                    wheelDeltaY: -300,
                    preventDefault() {},
                });
                assert.equal(seen.length, 1);
                assert.equal(seen[0].ok, true);
                assert.deepEqual(seen[0].vals, [0, 0, 100, 0, -300], 'synchronous equal-delta trackpad event after capture-stopped notch must return -300');
            } finally {
                canvasWheels.shift();
            }

            // Real-browser per-listener microtask checkpoint (eventPhase === 2 between capture and
            // bubble on trusted events): must NOT prematurely evict before winit/bubble runs.
            const trustedEvent = {
                type: 'wheel',
                target: canvas,
                eventPhase: 2,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                preventDefault() {},
            };
            const allWheel = [...(canvas.listeners.get('wheel') ?? [])];
            const capSet = canvas._captureListeners.get('wheel');
            for (const fn of allWheel) if (capSet?.has(fn)) fn(trustedEvent);
            await Promise.resolve(); // per-listener microtask checkpoint before bubble
            for (const fn of allWheel) if (!capSet?.has(fn)) fn(trustedEvent);
            trustedEvent.eventPhase = 0;
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(h, 0, -100, out), true, 'trusted event must survive per-listener microtask checkpoint between capture and bubble');
            assert.deepEqual([...out], [0, 0, 100, 0, -120]);

            // Trusted event stopped in capture (eventPhase transitions to 0 without bubble running):
            // must be ignored/evicted even before any timer fires.
            const stoppedTrusted = {
                type: 'wheel',
                target: canvas,
                eventPhase: 2,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                preventDefault() {},
            };
            for (const fn of allWheel) if (capSet?.has(fn)) fn(stoppedTrusted);
            await Promise.resolve();
            stoppedTrusted.eventPhase = 0; // dispatch ended via stopImmediatePropagation before bubble
            assert.equal(bridge.takeWheelMeta(h, 0, -100, out), false, 'finished capture-stopped trusted event must not be consumed');
        } finally {
            canvas.removeEventListener('wheel', captureStopper, { capture: true });
        }

        // 5. Bounded FIFO cap (64): pushing 70 events drops the oldest 6 and retains the newest 64.
        for (let i = 1; i <= 70; i++) {
            canvas.dispatchEvent({
                type: 'wheel',
                target: canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: i,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                preventDefault() {},
            });
        }
        assert.equal(bridge.takeWheelMeta(h, 0, -1, out), false, 'oldest overflowed entry must be dropped');
        assert.equal(bridge.takeWheelMeta(h, 0, -6, out), false, '6th overflowed entry must be dropped');
        assert.equal(bridge.takeWheelMeta(h, 0, -7, out), true, '7th entry is oldest retained within cap 64');
        assert.equal(out[2], 7);
        assert.equal(bridge.takeWheelMeta(h, 0, -70, out), true, 'newest entry must match and clear older entries');
        assert.equal(out[2], 70);
        assert.equal(bridge.takeWheelMeta(h, 0, -70, out), false);

        // 6. Forwarded wheel events from a11y and nativeViews preserve original wheelDeltaX/wheelDeltaY,
        //    do not double-push through the canvas capture listener, and survive queued delivery.
        const savedWheelEvent = globalThis.WheelEvent;
        Object.defineProperty(globalThis, 'WheelEvent', {
            value: class FakeWheelEvent {
                constructor(type, init = {}) {
                    this.type = type;
                    this.deltaMode = init.deltaMode ?? 0;
                    this.deltaX = init.deltaX ?? 0;
                    this.deltaY = init.deltaY ?? 0;
                    this.deltaZ = init.deltaZ ?? 0;
                    this.wheelDeltaX = 0; // mirrors browser new WheelEvent(...) zeroing legacy fields
                    this.wheelDeltaY = 0;
                    this.defaultPrevented = false;
                }
                preventDefault() { this.defaultPrevented = true; }
            },
            configurable: true,
            writable: true,
        });
        try {
            // 6a. Synchronous consume from a11y overlay layer (no double-push).
            canvasWheels.unshift(syncWinitConsumer);
            seen.length = 0;
            h.a11y.dispatchEvent({
                type: 'wheel',
                target: h.a11y,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 80,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                clientX: 40,
                clientY: 20,
                preventDefault() {},
            });
            assert.equal(seen.length, 1);
            assert.equal(seen[0].ok, true);
            assert.deepEqual(seen[0].vals, [0, 0, 80, 0, -120], 'a11y forwarded wheel must preserve original wheelDeltaY');
            assert.equal(bridge.takeWheelMeta(h, 0, -80, out), false, 'forwarded wheel must not double-push metadata');

            // 6b. Queued delivery from nativeViews overlay layer (consumed after dispatch returns).
            canvasWheels.shift();
            const clipEl = globalThis.document.createElement('div');
            const containerEl = globalThis.document.createElement('div');
            bridge.attachNativeView(h, 1, clipEl, containerEl);
            h.nativeViews.dispatchEvent({
                type: 'wheel',
                target: containerEl,
                deltaMode: 0,
                deltaX: 100,
                deltaY: 0,
                wheelDeltaX: -120,
                wheelDeltaY: 0,
                preventDefault() {},
            });
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(h, -100, 0, out), true, 'forwarded nativeViews wheel must survive queued delivery and microtask flush');
            assert.deepEqual([...out], [0, 100, 0, -120, 0], 'nativeViews forwarded wheel must preserve original wheelDeltaX');
            assert.equal(bridge.takeWheelMeta(h, -100, 0, out), false, 'forwarded nativeViews wheel must not double-push');

            // 6c. Forwarded wheel stopped in capture on canvas is evicted on microtask flush so
            //     a subsequent equal-delta forwarded wheel receives its own wheelDeltaY.
            let stopForwarded = true;
            const stopForwardedCapture = event => {
                if (stopForwarded) {
                    stopForwarded = false;
                    event.stopImmediatePropagation();
                }
            };
            canvas.addEventListener('wheel', stopForwardedCapture, { capture: true });
            try {
                h.a11y.dispatchEvent({
                    type: 'wheel',
                    target: h.a11y,
                    deltaMode: 0,
                    deltaX: 0,
                    deltaY: 100,
                    wheelDeltaX: 0,
                    wheelDeltaY: -120,
                    clientX: 40,
                    clientY: 20,
                    preventDefault() {},
                });
                await Promise.resolve();
                assert.equal(bridge.takeWheelMeta(h, 0, -100, out), false, 'capture-stopped forwarded wheel must be evicted on microtask flush');
                h.a11y.dispatchEvent({
                    type: 'wheel',
                    target: h.a11y,
                    deltaMode: 0,
                    deltaX: 0,
                    deltaY: 100,
                    wheelDeltaX: 0,
                    wheelDeltaY: -300,
                    clientX: 40,
                    clientY: 20,
                    preventDefault() {},
                });
                await Promise.resolve();
                assert.equal(bridge.takeWheelMeta(h, 0, -100, out), true, 'subsequent forwarded wheel reaching bubble must survive microtask flush');
                assert.deepEqual([...out], [0, 0, 100, 0, -300]);
            } finally {
                canvas.removeEventListener('wheel', stopForwardedCapture, { capture: true });
            }
        } finally {
            Object.defineProperty(globalThis, 'WheelEvent', { value: savedWheelEvent, configurable: true, writable: true });
        }
    } finally {
        bridge.destroy(h);
    }

    // 7. fitHeight mode marks bubble reachability so queued wheel survives microtask flush,
    //    evicts capture-stopped entries, and destroy clears queue & listeners.
    const fit = setup({ fitHeight: true });
    try {
        fit.canvas.dispatchEvent({
            type: 'wheel',
            target: fit.canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 100,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
        await Promise.resolve();
        assert.equal(bridge.takeWheelMeta(fit.h, 0, -100, out), true, 'fitHeight must mark bubble reachability and retain queued wheel metadata across microtask flush');
        assert.deepEqual([...out], [0, 0, 100, 0, -120]);

        let stopFit = true;
        const fitCaptureStopper = event => {
            if (stopFit) {
                stopFit = false;
                event.stopImmediatePropagation();
            }
        };
        fit.canvas.addEventListener('wheel', fitCaptureStopper, { capture: true });
        try {
            fit.canvas.dispatchEvent({
                type: 'wheel',
                target: fit.canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -120,
                preventDefault() {},
            });
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(fit.h, 0, -100, out), false, 'fitHeight capture-stopped notch must be evicted on microtask flush');
            fit.canvas.dispatchEvent({
                type: 'wheel',
                target: fit.canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: 100,
                wheelDeltaX: 0,
                wheelDeltaY: -300,
                preventDefault() {},
            });
            await Promise.resolve();
            assert.equal(bridge.takeWheelMeta(fit.h, 0, -100, out), true);
            assert.deepEqual([...out], [0, 0, 100, 0, -300]);
        } finally {
            fit.canvas.removeEventListener('wheel', fitCaptureStopper, { capture: true });
        }

        fit.canvas.dispatchEvent({
            type: 'wheel',
            target: fit.canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: 90,
            wheelDeltaX: 0,
            wheelDeltaY: -120,
            preventDefault() {},
        });
    } finally {
        bridge.destroy(fit.h);
    }
    assert.equal((fit.canvas.listeners.get('wheel') ?? []).length, 0, 'destroy must remove canvas wheel listeners');
    assert.equal(bridge.takeWheelMeta(fit.h, 0, -90, out), false, 'destroy must clear queued wheel metadata');
    void win;
});

test('wheel events capture canvas-relative clientX/clientY for pixel, line, and page deltas after blur', () => {
    const { win, canvas, events, h } = setup({ platform: 'MacIntel' });
    canvas.getBoundingClientRect = () => ({ left: 20, top: 30, right: 820, bottom: 630, width: 800, height: 600 });
    canvas.clientLeft = 2;
    canvas.clientTop = 4;
    const out = new Float64Array(7);
    try {
        // Blur without any prior pointermove (inactive macOS window).
        win.dispatchEvent({ type: 'blur' });

        // DOM_DELTA_PIXEL records padding-box-relative [x, y] into out[5..7].
        canvas.dispatchEvent({
            type: 'wheel', target: canvas, deltaMode: 0, deltaX: 0, deltaY: 120,
            wheelDeltaX: 0, wheelDeltaY: -120, clientX: 222, clientY: 134,
            preventDefault() {},
        });
        assert.equal(bridge.takeWheelMeta(h, 0, -120, out, 0), true);
        assert.deepEqual([...out], [0, 0, 120, 0, -120, 200, 100]);

        // DOM_DELTA_LINE matches only when expectedMode === 1 and carries [x, y].
        canvas.dispatchEvent({
            type: 'wheel', target: canvas, deltaMode: 1, deltaX: 0, deltaY: 3,
            clientX: 322, clientY: 234, preventDefault() {},
        });
        assert.equal(bridge.takeWheelMeta(h, 0, -3, out, 0), false);
        assert.ok(Number.isNaN(out[5]) && Number.isNaN(out[6]));
        assert.equal(bridge.takeWheelMeta(h, 0, -3, out, 1), true);
        assert.equal(out[0], 1);
        assert.equal(out[5], 300);
        assert.equal(out[6], 200);

        // Missing clientX/clientY writes NaN rather than fabricating (0, 0).
        canvas.dispatchEvent({
            type: 'wheel', target: canvas, deltaMode: 0, deltaX: 0, deltaY: 50,
            preventDefault() {},
        });
        assert.equal(bridge.takeWheelMeta(h, 0, -50, out, 0), true);
        assert.ok(Number.isNaN(out[5]) && Number.isNaN(out[6]));

        // DOM_DELTA_PAGE forwards canvas-relative x/y on wheel_page (and omits them when absent).
        events.length = 0;
        canvas.dispatchEvent({
            type: 'wheel', target: canvas, deltaMode: 2, deltaX: 0, deltaY: 1,
            clientX: 122, clientY: 84, preventDefault() {},
        });
        canvas.dispatchEvent({
            type: 'wheel', target: canvas, deltaMode: 2, deltaX: 0, deltaY: -1,
            preventDefault() {},
        });
        const pages = events.filter(e => e.kind === 'wheel_page');
        assert.equal(pages.length, 2);
        assert.equal(pages[0].x, 100);
        assert.equal(pages[0].y, 50);
        assert.equal('x' in pages[1], false);
        assert.equal('y' in pages[1], false);
    } finally {
        bridge.destroy(h);
    }
});

test('focusA11y wraps context-owned proxies in persistent semantic container/row wrappers, hides inactive proxy, and cleans up on destroy', () => {
    const { body, canvas, h } = setup();
    let container = null;
    try {
        // 1. 1-level item role (`listitem` -> `list`): sets container role + label, keeps row role="none",
        //    and hides the inactive proxy with aria-hidden="true".
        bridge.focusA11y(h, JSON.stringify({ o: 'listitem', t: 'Row 1', co: 'list', cl: 'Inbox', n: [1, 3] }));
        assert.ok(h.focusContainer && h.focusRow, 'focus wrappers lazily allocated');
        container = h.focusContainer;
        assert.equal(canvas.children.length, 0, 'focusContainer lives outside canvas fallback content');
        assert.equal(h.focusContainer.parentElement, body, 'full-window focusContainer mounts on document.body');
        assert.equal(canvas.getAttribute('aria-owns'), h.focusContainer.id, 'canvas owns external focusContainer via aria-owns');
        assert.equal(h.focusContainer.getAttribute('data-rune-focus-container'), '');
        assert.equal(h.focusContainer.children[0], h.focusRow);
        assert.equal(h.focusRow.getAttribute('data-rune-focus-row'), '');
        assert.deepEqual(h.focusRow.children, h.focusProxies, 'focusProxies stay under focusRow in order');

        let active = h.focusProxies[h.focusTurn];
        let inactive = h.focusProxies[h.focusTurn ^ 1];
        assert.equal(canvas.getAttribute('aria-activedescendant'), active.id);
        assert.equal(h.focusContainer.getAttribute('role'), 'list');
        assert.equal(h.focusContainer.getAttribute('aria-label'), 'Inbox');
        assert.equal(h.focusRow.getAttribute('role'), 'none');
        assert.equal(h.focusRow.getAttribute('aria-rowindex'), null);
        assert.equal(active.getAttribute('role'), 'listitem');
        assert.equal(active.getAttribute('aria-label'), 'Row 1');
        assert.equal(active.getAttribute('aria-posinset'), '1');
        assert.equal(active.getAttribute('aria-setsize'), '3');
        assert.equal(active.getAttribute('aria-hidden'), null, 'active proxy is visible to AT');
        assert.equal(inactive.getAttribute('aria-hidden'), 'true', 'inactive proxy is hidden from AT');
        assert.equal(inactive.getAttribute('role'), null);

        // 2. Container attributes (`listbox` with aria-label, aria-multiselectable, aria-orientation).
        bridge.focusA11y(h, JSON.stringify({
            o: 'option', t: 'Apple', co: 'listbox', cl: 'Fruits', cms: true, cor: 'vertical', s: true, n: [1, 4],
        }));
        active = h.focusProxies[h.focusTurn];
        inactive = h.focusProxies[h.focusTurn ^ 1];
        assert.equal(h.focusContainer.getAttribute('role'), 'listbox');
        assert.equal(h.focusContainer.getAttribute('aria-label'), 'Fruits');
        assert.equal(h.focusContainer.getAttribute('aria-multiselectable'), 'true');
        assert.equal(h.focusContainer.getAttribute('aria-orientation'), 'vertical');
        assert.equal(h.focusRow.getAttribute('role'), 'none');
        assert.equal(active.getAttribute('role'), 'option');
        assert.equal(active.getAttribute('aria-hidden'), null);
        assert.equal(inactive.getAttribute('aria-hidden'), 'true');

        // 3. 2-level cell roles (`cell` in `table`, `gridcell` in `grid`, `columnheader`, `rowheader`):
        //    sets table/grid container + rowcount/colcount AND role="row" + aria-rowindex on focusRow.
        bridge.focusA11y(h, JSON.stringify({
            o: 'cell', t: 'Total', co: 'table', cl: 'Summary', crc: 10, ccc: 4, rri: 3, ci: 2,
        }));
        active = h.focusProxies[h.focusTurn];
        assert.equal(h.focusContainer.getAttribute('role'), 'table');
        assert.equal(h.focusContainer.getAttribute('aria-label'), 'Summary');
        assert.equal(h.focusContainer.getAttribute('aria-rowcount'), '10');
        assert.equal(h.focusContainer.getAttribute('aria-colcount'), '4');
        assert.equal(h.focusContainer.getAttribute('aria-multiselectable'), null, 'stale container attrs cleared');
        assert.equal(h.focusContainer.getAttribute('aria-orientation'), null, 'stale container attrs cleared');
        assert.equal(h.focusRow.getAttribute('role'), 'row');
        assert.equal(h.focusRow.getAttribute('aria-rowindex'), '3');
        assert.equal(active.getAttribute('role'), 'cell');
        assert.equal(active.getAttribute('aria-colindex'), '2');

        bridge.focusA11y(h, JSON.stringify({
            o: 'gridcell', t: 'Q1', co: 'grid', cl: 'Budget', crc: 12, ccc: 4, rri: 2, ci: 1,
        }));
        active = h.focusProxies[h.focusTurn];
        assert.equal(h.focusContainer.getAttribute('role'), 'grid');
        assert.equal(h.focusContainer.getAttribute('aria-label'), 'Budget');
        assert.equal(h.focusRow.getAttribute('role'), 'row');
        assert.equal(h.focusRow.getAttribute('aria-rowindex'), '2');
        assert.equal(active.getAttribute('role'), 'gridcell');

        // 4. WAI-ARIA required-parent fallback map when JSON omits `co`.
        for (const [role, expectedContainer, expectRow] of [
            ['listitem', 'list', false],
            ['option', 'listbox', false],
            ['treeitem', 'tree', false],
            ['tab', 'tablist', false],
            ['menuitem', 'menu', false],
            ['menuitemcheckbox', 'menu', false],
            ['menuitemradio', 'menu', false],
            ['row', 'grid', false],
            ['gridcell', 'grid', true],
            ['cell', 'table', true],
            ['columnheader', 'grid', true],
            ['rowheader', 'grid', true],
        ]) {
            bridge.focusA11y(h, JSON.stringify({ o: role, t: `Item ${role}`, ri: expectRow ? 5 : undefined }));
            assert.equal(h.focusContainer.getAttribute('role'), expectedContainer, `fallback container for ${role}`);
            assert.equal(h.focusRow.getAttribute('role'), expectRow ? 'row' : 'none', `row wrapper for ${role}`);
            assert.equal(h.focusRow.getAttribute('aria-rowindex'), expectRow ? '5' : null, `rowindex for ${role}`);
        }

        // 5. Explicit `co` overrides default fallback (`menubar`, `radiogroup`, `feed`, `treegrid`).
        for (const [role, co] of [
            ['menuitem', 'menubar'],
            ['radio', 'radiogroup'],
            ['article', 'feed'],
            ['row', 'treegrid'],
        ]) {
            bridge.focusA11y(h, JSON.stringify({ o: role, t: `Named ${role}`, co }));
            assert.equal(h.focusContainer.getAttribute('role'), co);
            assert.equal(h.focusRow.getAttribute('role'), 'none');
        }

        // 6. Standalone controls reset both wrappers to role="none" and strip all container/row ARIA.
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save' }));
        assert.equal(h.focusContainer.getAttribute('role'), 'none');
        assert.equal(h.focusContainer.getAttribute('aria-label'), null);
        assert.equal(h.focusContainer.getAttribute('aria-rowcount'), null);
        assert.equal(h.focusContainer.getAttribute('aria-colcount'), null);
        assert.equal(h.focusRow.getAttribute('role'), 'none');
        assert.equal(h.focusRow.getAttribute('aria-rowindex'), null);
        assert.equal(h.focusProxies[h.focusTurn].getAttribute('role'), 'button');
        assert.equal(h.focusProxies[h.focusTurn].getAttribute('aria-hidden'), null);
        assert.equal(h.focusProxies[h.focusTurn ^ 1].getAttribute('aria-hidden'), 'true');

        // 7. Native textbox focus and clearing focus reset both wrappers and hide both proxies.
        bridge.focusA11y(h, JSON.stringify({ o: 'listitem', t: 'Row 2', co: 'list', cl: 'Inbox' }));
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Search' }));
        assert.equal(h.focusContainer.getAttribute('role'), 'none');
        assert.equal(h.focusContainer.getAttribute('aria-label'), null);
        assert.equal(h.focusRow.getAttribute('role'), 'none');
        for (const p of h.focusProxies) assert.equal(p.getAttribute('aria-hidden'), 'true');

        bridge.focusA11y(h, JSON.stringify({ o: 'gridcell', t: 'Cell', co: 'grid', rri: 2 }));
        bridge.focusA11y(h, '');
        assert.equal(h.focusContainer.getAttribute('role'), 'none');
        assert.equal(h.focusRow.getAttribute('role'), 'none');
        assert.equal(h.focusRow.getAttribute('aria-rowindex'), null);
        for (const p of h.focusProxies) assert.equal(p.getAttribute('aria-hidden'), 'true');
    } finally {
        bridge.destroy(h);
    }
    assert.equal(h.focusContainer, null);
    assert.equal(h.focusRow, null);
    assert.equal(h.focusProxies, null);
    assert.equal(canvas.children.length, 0, 'canvas remains free of fallback focusContainer');
    assert.equal(canvas.getAttribute('aria-owns'), null, 'destroy clears canvas aria-owns token');
    assert.ok(!body.children.includes(container), 'destroy removes external focusContainer from document.body');
});

test('preserveHostFocus inline canvas supports forward/backward Tab loop, single-press Shift+Tab re-entry, text-input & mirrorField handoff, Escape redirect, and ShadowRoot (#6516)', async () => {
    // 1. Full forward & backward Tab loop across #before -> canvas(Island one, Island two) -> #after.
    {
        const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
        const before = doc.createElement('button');
        const canvas = doc.createElement('canvas');
        const after = doc.createElement('button');
        body.append(before, canvas, after);

        const stops = ['one', 'two'];
        let focusedIdx = -1;
        let modalOpen = false;
        const events = [];
        let h;
        const dispatchKeyOnCanvas = (shift = false) => {
            // Simulate winit running before bridge.js's canvas keydown listener:
            if (focusedIdx === -1) {
                bridge.syncKey(h, false);
            } else if (!shift) {
                if (focusedIdx + 1 < stops.length) {
                    focusedIdx += 1;
                    bridge.syncKey(h, true);
                    bridge.syncRuneFocus(h, true);
                } else if (modalOpen) {
                    focusedIdx = 0;
                    bridge.syncKey(h, true);
                    bridge.syncRuneFocus(h, true);
                } else {
                    focusedIdx = -1;
                    bridge.syncKey(h, false);
                    bridge.syncTabExit(h);
                    bridge.syncRuneFocus(h, false);
                }
            } else if (focusedIdx > 0) {
                focusedIdx -= 1;
                bridge.syncKey(h, true);
                bridge.syncRuneFocus(h, true);
            } else if (modalOpen) {
                focusedIdx = stops.length - 1;
                bridge.syncKey(h, true);
                bridge.syncRuneFocus(h, true);
            } else {
                focusedIdx = -1;
                bridge.syncKey(h, false);
                bridge.syncTabExit(h);
                bridge.syncRuneFocus(h, false);
            }
            const ev = { type: 'keydown', key: 'Tab', code: 'Tab', shiftKey: shift, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            canvas.dispatchEvent(ev);
            return ev;
        };

        h = bridge.mount(canvas, msg => {
            const ev = JSON.parse(msg);
            events.push(ev);
            if (ev.kind === 'tab_enter') {
                focusedIdx = ev.backward ? stops.length - 1 : 0;
                bridge.syncRuneFocus(h, true);
            }
        }, true, false, false, 'data-testid', false, false, true);

        try {
            // Tab from #before -> browser focuses canvas -> bridge emits tab_enter(backward: false) -> lands on "one".
            before.focus();
            win.dispatchEvent({ type: 'keydown', target: before, key: 'Tab', code: 'Tab', shiftKey: false });
            canvas.focus();
            canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: before });
            assert.deepEqual(events.filter(e => e.kind === 'tab_enter'), [{ kind: 'tab_enter', backward: false }]);
            assert.equal(focusedIdx, 0, 'forward Tab entry lands on first stop');
            assert.equal(h.runeFocused, true);

            // Tab from "one" -> "two": consumed, preventDefault() called.
            const t1 = dispatchKeyOnCanvas(false);
            assert.equal(t1.defaultPrevented, true, 'internal Tab must be prevented');
            assert.equal(focusedIdx, 1);

            // Modal open wraps instead of exiting.
            modalOpen = true;
            const tm = dispatchKeyOnCanvas(false);
            assert.equal(tm.defaultPrevented, true, 'open modal traps Tab');
            assert.equal(focusedIdx, 0);
            const tm2 = dispatchKeyOnCanvas(false);
            assert.equal(tm2.defaultPrevented, true);
            assert.equal(focusedIdx, 1);
            modalOpen = false;

            // Tab from "two" (boundary): unconsumed, syncTabExit skips releaseHostFocus, defaultPrevented === false!
            const t2 = dispatchKeyOnCanvas(false);
            assert.equal(t2.defaultPrevented, false, 'boundary Tab must let browser advance to #after');
            assert.equal(doc.activeElement, canvas, 'DOM focus stays on canvas so browser advances from inline position');
            assert.equal(h.runeFocused, false);
            assert.equal(h.priorHostFocus, null);

            // Browser advances to #after; Shift+Tab from #after re-enters in one press on "two"!
            after.focus();
            events.length = 0;
            win.dispatchEvent({ type: 'keydown', target: after, key: 'Tab', code: 'Tab', shiftKey: true });
            canvas.focus();
            canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: after });
            assert.deepEqual(events.filter(e => e.kind === 'tab_enter'), [{ kind: 'tab_enter', backward: true }]);
            assert.equal(focusedIdx, 1, 'Shift+Tab re-entry lands directly on last stop');

            // Shift+Tab from "two" -> "one" (consumed), then Shift+Tab from "one" -> Backward exit (unconsumed).
            const st1 = dispatchKeyOnCanvas(true);
            assert.equal(st1.defaultPrevented, true);
            assert.equal(focusedIdx, 0);
            const st2 = dispatchKeyOnCanvas(true);
            assert.equal(st2.defaultPrevented, false, 'boundary Shift+Tab lets browser return to #before');
            assert.equal(doc.activeElement, canvas);
            assert.equal(h.runeFocused, false);

            // Pointerdown clears any armed host Tab direction so clicking canvas does not trigger tab_enter.
            before.focus();
            events.length = 0;
            win.dispatchEvent({ type: 'keydown', target: before, key: 'Tab', code: 'Tab', shiftKey: false });
            win.dispatchEvent({ type: 'pointerdown', target: canvas });
            canvas.focus();
            canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: before });
            assert.equal(events.filter(e => e.kind === 'tab_enter').length, 0, 'pointerdown clears pendingHostTabDir');

            // Browser-chrome entry (relatedTarget === null + :focus-visible) uses h.shift.
            before.focus();
            events.length = 0;
            canvas.matches = sel => sel === ':focus-visible';
            win.dispatchEvent({ type: 'keydown', target: win, key: 'Shift', code: 'ShiftLeft', shiftKey: true });
            canvas.focus();
            canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: null });
            assert.deepEqual(events.filter(e => e.kind === 'tab_enter'), [{ kind: 'tab_enter', backward: true }]);
        } finally {
            bridge.destroy(h);
        }
    }

    // 2. Text input (h.textarea) & automation mirrorField boundary Tab exit + Escape redirect.
    {
        const { doc, body } = installDom({ platform: 'Linux x86_64' });
        const before = doc.createElement('button');
        const canvas = doc.createElement('canvas');
        body.append(before, canvas);

        const events = [];
        let tabBoundary = false;
        let redirectEscape = false;
        let h;
        h = bridge.mount(canvas, msg => {
            const ev = JSON.parse(msg);
            events.push(ev);
            if (ev.kind === 'key' && ev.key === 'Tab') {
                if (tabBoundary) {
                    bridge.syncKey(h, false);
                    bridge.syncTabExit(h);
                    bridge.syncRuneFocus(h, false);
                    bridge.sync(h, '', '', 0, 0, 0, false);
                } else {
                    bridge.syncKey(h, true);
                }
            } else if ((ev.kind === 'field_blur' || ev.kind === 'canvas_blur') && ev.escape) {
                if (redirectEscape) {
                    bridge.syncKey(h, true);
                } else {
                    bridge.syncRuneFocus(h, false);
                    bridge.sync(h, '', '', 0, 0, 0, false);
                }
            }
        }, true, false, false, 'data-testid', true, false, true);

        try {
            // Hidden textarea: internal Tab stays prevented.
            before.focus();
            bridge.syncRuneFocus(h, true);
            bridge.sync(h, 'input-1', 'hello', 0, 5, 5, false);
            bridge.activate(h);
            assert.equal(doc.activeElement, h.textarea);

            tabBoundary = false;
            const innerTab = { type: 'keydown', key: 'Tab', code: 'Tab', shiftKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            h.textarea.dispatchEvent(innerTab);
            assert.equal(innerTab.defaultPrevented, true, 'consumed Tab inside text field calls preventDefault');

            // Hidden textarea: boundary Tab moves focus synchronously to canvas without tab_enter and leaves defaultPrevented false!
            events.length = 0;
            tabBoundary = true;
            const exitTab = { type: 'keydown', key: 'Tab', code: 'Tab', shiftKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            h.textarea.dispatchEvent(exitTab);
            assert.equal(exitTab.defaultPrevented, false, 'boundary Tab from text field must NOT preventDefault');
            assert.equal(doc.activeElement, canvas, 'boundary Tab from text field hands DOM focus to canvas');
            assert.equal(events.filter(e => e.kind === 'tab_enter').length, 0, 'handoff to canvas must suppress tab_enter');

            // Automation mirrorField (_autoTextbox): boundary Tab hands off to canvas cleanly too.
            bridge.syncA11y(h, JSON.stringify([{ k: 'textbox', p: 'mirror-1', t: 'Name', r: [0, 0, 120, 32] }]));
            const mirrorEl = h.a11y.children.find(el => el._autoTextbox);
            assert.ok(mirrorEl);
            bridge.syncRuneFocus(h, true);
            bridge.sync(h, 'mirror-1', 'abc', 0, 3, 3, false);
            bridge.activate(h);
            assert.equal(doc.activeElement, mirrorEl);
            events.length = 0;
            const mirrorExitTab = { type: 'keydown', key: 'Tab', code: 'Tab', shiftKey: true, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            mirrorEl.dispatchEvent(mirrorExitTab);
            assert.equal(mirrorExitTab.defaultPrevented, false, 'boundary Shift+Tab from mirrorField must NOT preventDefault');
            assert.equal(doc.activeElement, canvas);
            assert.equal(events.filter(e => e.kind === 'tab_enter').length, 0);

            // Escape sends escape: true; if on_focus_exit redirects (syncKey(true)), focus stays inside Rune.
            before.focus();
            bridge.syncRuneFocus(h, true);
            bridge.activate(h);
            assert.equal(doc.activeElement, canvas);
            events.length = 0;
            redirectEscape = true;
            const escRedirect = { type: 'keydown', key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            canvas.dispatchEvent(escRedirect);
            assert.ok(events.some(e => e.kind === 'canvas_blur' && e.escape === true));
            assert.equal(doc.activeElement, canvas, 'redirected Escape must keep DOM focus on canvas');

            // Without redirect, Escape releases back to prior host element (#before).
            redirectEscape = false;
            const escRelease = { type: 'keydown', key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            canvas.dispatchEvent(escRelease);
            assert.equal(doc.activeElement, before, 'non-redirected Escape restores prior host focus');
        } finally {
            bridge.destroy(h);
        }
    }

    // 3. ShadowRoot host: activeElementIn(h) and rawTarget(event) handle shadow-hosted canvases and siblings.
    {
        const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
        const host = doc.createElement('div');
        body.append(host);
        const shadowRoot = {
            activeElement: null,
            host,
        };
        host.shadowRoot = shadowRoot;

        const wireShadowEl = el => {
            el.getRootNode = () => shadowRoot;
            const origFocus = el.focus.bind(el);
            el.focus = (...args) => {
                shadowRoot.activeElement = el;
                doc.activeElement = host;
                return origFocus(...args);
            };
            const origBlur = el.blur.bind(el);
            el.blur = (...args) => {
                if (shadowRoot.activeElement === el) shadowRoot.activeElement = null;
                return origBlur(...args);
            };
            return el;
        };

        const shadowBefore = wireShadowEl(doc.createElement('button'));
        const shadowCanvas = wireShadowEl(doc.createElement('canvas'));
        const shadowAfter = wireShadowEl(doc.createElement('button'));
        body.append(shadowBefore, shadowCanvas, shadowAfter);

        const events = [];
        let h;
        h = bridge.mount(shadowCanvas, msg => {
            const ev = JSON.parse(msg);
            events.push(ev);
            if (ev.kind === 'tab_enter') {
                bridge.syncRuneFocus(h, true);
                bridge.sync(h, 'shadow-input', 'x', 0, 1, 1, false);
                wireShadowEl(h.textarea);
                bridge.activate(h);
            } else if (ev.kind === 'key' && ev.key === 'Tab') {
                bridge.syncKey(h, false);
                bridge.syncTabExit(h);
                bridge.syncRuneFocus(h, false);
                bridge.sync(h, '', '', 0, 0, 0, false);
            }
        }, true, false, false, 'data-testid', false, false, true);

        try {
            // External Tab from shadowBefore (retargeted at window to host, composedPath()[0] === shadowBefore):
            shadowBefore.focus();
            win.dispatchEvent({
                type: 'keydown',
                target: host,
                composedPath: () => [shadowBefore, shadowRoot, host, body, doc, win],
                key: 'Tab',
                code: 'Tab',
                shiftKey: false,
            });
            shadowCanvas.focus();
            shadowCanvas.dispatchEvent({ type: 'focus', target: shadowCanvas, relatedTarget: shadowBefore });
            assert.deepEqual(events.filter(e => e.kind === 'tab_enter'), [{ kind: 'tab_enter', backward: false }]);
            assert.equal(shadowRoot.activeElement, h.textarea, 'ShadowRoot tab_enter activates text proxy');

            // Boundary Tab exit from shadow textarea hands focus synchronously to shadowCanvas without preventDefault.
            events.length = 0;
            const tabOut = { type: 'keydown', key: 'Tab', code: 'Tab', shiftKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
            h.textarea.dispatchEvent(tabOut);
            assert.equal(tabOut.defaultPrevented, false);
            assert.equal(shadowRoot.activeElement, shadowCanvas);
            assert.equal(events.filter(e => e.kind === 'tab_enter').length, 0);
        } finally {
            bridge.destroy(h);
        }
    }
});
test('preserveHostFocus retains pendingHostTabDir past microtasks, skips mirror textboxes/links and NativeView descendants on boundary exit, and prevents default on redirected Escape (#6516)', async () => {
    const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
    const before = doc.createElement('button');
    const canvas = doc.createElement('canvas');
    const after = doc.createElement('button');
    body.append(before, canvas, after);

    const events = [];
    let redirectEscape = false;
    let nvBoundaryExit = true;
    let h;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        events.push(ev);
        if (ev.kind === 'tab_enter') {
            bridge.syncRuneFocus(h, true);
        } else if (ev.kind === 'canvas_blur' && ev.escape) {
            if (redirectEscape) {
                bridge.syncKey(h, true);
            } else {
                bridge.syncRuneFocus(h, false);
            }
        } else if (ev.kind === 'native_view_focus' && ev.event === 'tabbed_out') {
            if (nvBoundaryExit) {
                bridge.syncTabExit(h);
                bridge.syncRuneFocus(h, false);
            }
        }
    }, true, false, false, 'data-testid', true, false, true);

    try {
        // 1. Macrotask retention of pendingHostTabDir: microtasks draining between keydown and
        //    the browser's default Tab focus action must NOT clear pendingHostTabDir prematurely.
        after.focus();
        events.length = 0;
        win.dispatchEvent({ type: 'keydown', target: after, key: 'Tab', code: 'Tab', shiftKey: true });
        await Promise.resolve();
        await Promise.resolve();
        assert.equal(h.pendingHostTabDir, 'backward', 'microtasks must not clear pendingHostTabDir before native focus');
        canvas.focus();
        canvas.dispatchEvent({ type: 'focus', target: canvas, relatedTarget: after });
        assert.deepEqual(events.filter(e => e.kind === 'tab_enter'), [{ kind: 'tab_enter', backward: true }]);
        assert.equal(h.pendingHostTabDir, null, 'consuming focus clears pendingHostTabDir');

        // An unconsumed Tab to another host control DOES clear on macrotask (setTimeout 0).
        bridge.syncRuneFocus(h, false);
        before.focus();
        win.dispatchEvent({ type: 'keydown', target: before, key: 'Tab', code: 'Tab', shiftKey: false });
        assert.equal(h.pendingHostTabDir, 'forward');
        await new Promise(resolve => setTimeout(resolve, 0));
        assert.equal(h.pendingHostTabDir, null, 'macrotask timer clears unused pendingHostTabDir');

        // 2. Mirror textboxes, block links, and inline links stay out of host Tab order (tabIndex === -1)
        //    AND h.a11y + h.nativeViews are marked inert synchronously during boundary Tab exit, then restored.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'textbox', p: 'tb', t: 'Query', r: [0, 0, 120, 28] },
            { k: 'link', p: 'lnk', t: 'Docs', h: 'https://example.com', r: [0, 32, 80, 20] },
            { k: 'text', p: 'rich', t: 'Read docs', r: [0, 56, 120, 20], u: [{ t: 'docs', h: 'https://example.com', p: 'rich', i: 0 }] },
        ]));
        const mirrorTextbox = h.a11y.children.find(el => el._autoTextbox);
        const mirrorBlockLink = h.a11y.children.find(el => el.tagName === 'A');
        const mirrorRich = h.a11y.children.find(el => el.tagName === 'P');
        const mirrorInlineLink = mirrorRich?.children?.find(el => el.tagName === 'A');
        assert.ok(mirrorTextbox && mirrorBlockLink && mirrorInlineLink);
        assert.equal(mirrorTextbox.tabIndex, -1, 'automation mirror textbox stays out of host Tab order under preserveHostFocus');
        assert.equal(mirrorBlockLink.tabIndex, -1, 'mirrored block link stays out of host Tab order under preserveHostFocus');
        assert.equal(mirrorInlineLink.tabIndex, -1, 'mirrored inline link stays out of host Tab order under preserveHostFocus');

        // Attach a visible NativeView with a focusable descendant input right after canvas.
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '7');
        const containerEl = doc.createElement('div');
        const nvInput = doc.createElement('input');
        containerEl.append(nvInput);
        bridge.attachNativeView(h, 7, clipEl, containerEl);
        syncNv(h, [{ id: 7, c: [0, 0, 200, 40], i: [0, 0, 200, 40] }]);
        assert.equal(h.a11y.inert, false);
        assert.equal(h.nativeViews.inert, false);

        // Forward boundary Tab from NativeView input: hands focus to canvas, marks BOTH a11y and
        // nativeViews inert synchronously (so native Tab skips straight to #after), defaultPrevented === false!
        nvInput.focus();
        bridge.syncRuneFocus(h, true);
        nvBoundaryExit = true;
        const nvTabEv = { type: 'keydown', target: nvInput, key: 'Tab', code: 'Tab', shiftKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        h.nativeViews.dispatchEvent(nvTabEv);
        assert.equal(nvTabEv.defaultPrevented, false, 'NativeView boundary Tab lets browser advance to #after');
        assert.equal(doc.activeElement, canvas, 'DOM focus moves to canvas before native Tab advances');
        assert.equal(h.a11y.inert, true, 'a11y mirror temporarily inert during boundary Tab exit');
        assert.equal(h.nativeViews.inert, true, 'nativeViews layer temporarily inert during boundary Tab exit');
        await new Promise(resolve => setTimeout(resolve, 0));
        assert.equal(h.a11y.inert, false, 'a11y mirror inert restored on macrotask');
        assert.equal(h.nativeViews.inert, false, 'nativeViews layer inert restored on macrotask');

        // Canvas boundary Tab exit ALSO marks both subtrees inert synchronously and restores on macrotask.
        bridge.syncRuneFocus(h, true);
        canvas.focus();
        bridge.syncKey(h, false);
        bridge.syncTabExit(h);
        bridge.syncRuneFocus(h, false);
        const canvasTabEv = { type: 'keydown', target: canvas, key: 'Tab', code: 'Tab', shiftKey: false, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(canvasTabEv);
        assert.equal(canvasTabEv.defaultPrevented, false);
        assert.equal(h.a11y.inert, true);
        assert.equal(h.nativeViews.inert, true);
        await new Promise(resolve => setTimeout(resolve, 0));
        assert.equal(h.a11y.inert, false);
        assert.equal(h.nativeViews.inert, false);

        // 3. Redirected Escape on canvas calls event.preventDefault(); released Escape does NOT.
        before.focus();
        bridge.syncRuneFocus(h, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, canvas);
        redirectEscape = true;
        const escRedirect = { type: 'keydown', target: canvas, key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(escRedirect);
        assert.equal(escRedirect.defaultPrevented, true, 'redirected Escape must call event.preventDefault()');
        assert.equal(doc.activeElement, canvas, 'redirected Escape keeps focus inside Rune');

        redirectEscape = false;
        const escRelease = { type: 'keydown', target: canvas, key: 'Escape', code: 'Escape', defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
        canvas.dispatchEvent(escRelease);
        assert.equal(escRelease.defaultPrevented, false, 'released Escape lets default host handling proceed');
        assert.equal(doc.activeElement, before, 'released Escape restores prior host focus');
    } finally {
        bridge.destroy(h);
    }
});

test('appIme paste targeting an a11y mirror button or text node delivers text, html, image, and files once without double-delivery (#6652)', async () => {
    const { doc, body, canvas, events, h } = setup();
    try {
        canvas.focus();
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, h.textarea);
        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/cell', r: [10, 10, 120, 32], t: 'Selected cell' },
        ]));
        const btn = h.a11yNodes.get('button:#0/cell');
        assert.ok(btn, 'a11y mirror button mounted');
        events.length = 0;

        // 1. Ctrl+V on hidden textarea stays un-prevented; subsequent paste targeting the a11y
        //    mirror button (and bubbling to document) delivers once with text, html, image, and files.
        assert.equal(dispatchKeydown(h.textarea, { key: 'v', code: 'KeyV', ctrlKey: true }), false);
        assert.deepEqual(events, []);

        const pngBytes = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
        const imgFile = {
            name: 'clip.png',
            type: 'image/png',
            size: pngBytes.length,
            arrayBuffer: async () => pngBytes.buffer.slice(0),
        };
        const makePasteEvent = (target, text, html = '', files = [], items = []) => {
            let prevented = false;
            const ev = {
                type: 'paste',
                target,
                clipboardData: {
                    getData(mime) {
                        if (mime === 'text/plain') return text;
                        if (mime === 'text/html') return html;
                        return '';
                    },
                    items,
                    files,
                },
                preventDefault() { prevented = true; },
            };
            return { ev, isPrevented: () => prevented };
        };

        // Simulate bubbling from a11y -> document with a fake preventDefault that does not toggle
        // `defaultPrevented`, verifying both WeakSet dedup and exact single delivery.
        const origEventsLen = events.length;
        const { ev: btnPaste, isPrevented: btnPrevented } = makePasteEvent(
            btn,
            'replacement',
            '<b>replacement</b>',
            [imgFile],
            [{ kind: 'file', type: 'image/png', getAsFile: () => imgFile }],
        );
        h.a11y.dispatchEvent(btnPaste);
        doc.dispatchEvent(btnPaste);
        assert.equal(btnPrevented(), true);
        assert.equal(events.length - origEventsLen, 1, 'paste bubbling from a11y to document must deliver once');
        assert.equal(events[0].kind, 'paste');
        assert.equal(events[0].text, 'replacement');
        assert.equal(events[0].html, '<b>replacement</b>');
        assert.equal(events[0].image, true);
        assert.equal(events[0].files.length, 1);
        assert.equal(events[0].files[0].name, 'clip.png');
        events.length = 0;

        // 2. Text node inside an a11y mirror button also resolves through the same path.
        const textNode = Object.assign(doc.createTextNode('Selected cell'), { nodeType: 3 });
        btn.append(textNode);
        const { ev: textPaste, isPrevented: textPrevented } = makePasteEvent(textNode, 'from text node');
        h.a11y.dispatchEvent(textPaste);
        doc.dispatchEvent(textPaste);
        assert.equal(textPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'from text node', html: '', image: false, files: [] }]);
        events.length = 0;

        // 3. Normal paste targeting h.textarea directly and bubbling to document delivers once (no double-delivery).
        const { ev: fieldPaste, isPrevented: fieldPrevented } = makePasteEvent(h.textarea, 'direct textarea');
        h.textarea.dispatchEvent(fieldPaste);
        doc.dispatchEvent(fieldPaste);
        assert.equal(fieldPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'direct textarea', html: '', image: false, files: [] }]);
        events.length = 0;

        // 4. Paste targeting document.body or canvas while h.textarea holds appIme focus delivers via document.
        const { ev: bodyPaste, isPrevented: bodyPrevented } = makePasteEvent(body, 'body fallback');
        doc.dispatchEvent(bodyPaste);
        assert.equal(bodyPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'body fallback', html: '', image: false, files: [] }]);
        events.length = 0;

        // 5. Paste when DOM focus itself sits on the a11y mirror button still delivers once.
        doc.activeElement = btn;
        const { ev: focusedBtnPaste, isPrevented: focusedBtnPrevented } = makePasteEvent(btn, 'focused button');
        h.a11y.dispatchEvent(focusedBtnPaste);
        doc.dispatchEvent(focusedBtnPaste);
        assert.equal(focusedBtnPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'focused button', html: '', image: false, files: [] }]);
        events.length = 0;

        // 6. Autoscroll and suppressMiddlePaste prevent default and drop mirror pastes; Ctrl+V clears suppression.
        doc.activeElement = h.textarea;
        bridge.syncAutoscroll(h, true);
        const { ev: autoPaste, isPrevented: autoPrevented } = makePasteEvent(btn, 'dropped autoscroll');
        h.a11y.dispatchEvent(autoPaste);
        doc.dispatchEvent(autoPaste);
        assert.equal(autoPrevented(), true);
        assert.deepEqual(events, []);

        bridge.syncAutoscroll(h, false);
        assert.equal(h.suppressMiddlePaste, true);
        const { ev: midPaste, isPrevented: midPrevented } = makePasteEvent(btn, 'dropped middle paste');
        h.a11y.dispatchEvent(midPaste);
        doc.dispatchEvent(midPaste);
        assert.equal(midPrevented(), true);
        assert.deepEqual(events, []);

        assert.equal(dispatchKeydown(h.textarea, { key: 'v', code: 'KeyV', ctrlKey: true }), false);
        assert.equal(h.suppressMiddlePaste, false);
        const { ev: afterClear, isPrevented: afterClearPrevented } = makePasteEvent(btn, 'after ctrl+v');
        h.a11y.dispatchEvent(afterClear);
        assert.equal(afterClearPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'after ctrl+v', html: '', image: false, files: [] }]);
        events.length = 0;

        // Ordinary mode: Ctrl+V, Cmd+V, and Shift+Insert on a focused a11y mirror button also clear
        // suppressMiddlePaste so the following paste event is not discarded.
        for (const chordEv of [
            { target: btn, key: 'v', code: 'KeyV', ctrlKey: true },
            { target: btn, key: 'v', code: 'KeyV', metaKey: true },
            { target: btn, key: 'Insert', code: 'Insert', shiftKey: true },
        ]) {
            doc.activeElement = btn;
            bridge.syncAutoscroll(h, true);
            bridge.syncAutoscroll(h, false);
            assert.equal(h.suppressMiddlePaste, true);
            assert.equal(dispatchKeydown(h.a11y, chordEv), false);
            assert.equal(h.suppressMiddlePaste, false, `mirror keydown must clear suppressMiddlePaste for ${chordEv.key}`);
            const { ev: mirrorAfter, isPrevented: mirrorAfterPrevented } = makePasteEvent(btn, `mirror-${chordEv.key}`);
            h.a11y.dispatchEvent(mirrorAfter);
            assert.equal(mirrorAfterPrevented(), true);
            assert.deepEqual(events, [{ kind: 'paste', text: `mirror-${chordEv.key}`, html: '', image: false, files: [] }]);
            events.length = 0;
        }
        doc.activeElement = h.textarea;

        // 7. Native host inputs, textareas, and contenteditable elements are never hijacked even while appIme is active.
        const hostInput = doc.createElement('input');
        const hostTextarea = doc.createElement('textarea');
        const hostEditable = doc.createElement('div');
        hostEditable.setAttribute('contenteditable', 'true');
        const hostEditableChild = doc.createElement('span');
        hostEditable.append(hostEditableChild);
        body.append(hostInput, hostTextarea, hostEditable);
        for (const nativeTarget of [hostInput, hostTextarea, hostEditable, hostEditableChild]) {
            doc.activeElement = nativeTarget;
            const { ev, isPrevented } = makePasteEvent(nativeTarget, 'host text');
            doc.dispatchEvent(ev);
            assert.equal(isPrevented(), false, `must not hijack paste on ${nativeTarget.tagName}`);
            assert.deepEqual(events, []);
        }

        // 8. A focused built-in Rune field receives non-editable a11y mirror paste once, while idle ignores it.
        doc.activeElement = h.textarea;
        bridge.sync(h, 'editor', 'hello', 0, 5, 5, false);
        events.length = 0;
        const { ev: builtInPaste, isPrevented: builtInPrevented } = makePasteEvent(btn, 'built-in paste');
        h.a11y.dispatchEvent(builtInPaste);
        doc.dispatchEvent(builtInPaste);
        assert.equal(builtInPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'built-in paste', html: '', image: false, files: [] }]);

        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false);
        events.length = 0;
        const { ev: idlePaste, isPrevented: idlePrevented } = makePasteEvent(btn, 'ignored idle');
        h.a11y.dispatchEvent(idlePaste);
        doc.dispatchEvent(idlePaste);
        assert.equal(idlePrevented(), false);
        assert.deepEqual(events, []);

        // 9. Verify pastedImage reads the PNG captured during an a11y mirror paste.
        const imgCanvas = doc.createElement('canvas');
        body.append(imgCanvas);
        let imagePromise = null;
        let hImg = null;
        hImg = bridge.mount(imgCanvas, msg => {
            const ev = JSON.parse(msg);
            if (ev.kind === 'paste' && ev.image && hImg) imagePromise = bridge.pastedImage(hImg, 1024);
        }, false, false, false);
        try {
            imgCanvas.focus();
            bridge.sync(hImg, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
            bridge.syncA11y(hImg, JSON.stringify([
                { k: 'button', p: '#0/cell', r: [10, 10, 120, 32], t: 'Cell' },
            ]));
            const imgBtn = hImg.a11yNodes.get('button:#0/cell');
            const { ev: imgPaste, isPrevented: imgPrevented } = makePasteEvent(
                imgBtn,
                '',
                '',
                [imgFile],
                [{ kind: 'file', type: 'image/png', getAsFile: () => imgFile }],
            );
            hImg.a11y.dispatchEvent(imgPaste);
            assert.equal(imgPrevented(), true);
            assert.ok(imagePromise, 'a11y mirror paste must expose h.image for pastedImage');
            assert.deepEqual(await imagePromise, pngBytes);
        } finally {
            bridge.destroy(hImg);
        }
    } finally {
        bridge.destroy(h);
    }
});

test('appIme a11y mirror paste isolates embedded islands, supports page mode, and respects automation mirror textboxes (#6652)', () => {
    // 1. Multiple embedded islands both in appIme mode stay strictly isolated.
    const { doc, body, canvas: canvasA, events: eventsA, h: hA } = setup({ embedded: true });
    const canvasB = doc.createElement('canvas');
    body.append(canvasB);
    const eventsB = [];
    const hB = bridge.mount(canvasB, msg => eventsB.push(JSON.parse(msg)), true, false, false);
    try {
        canvasA.focus();
        bridge.sync(hA, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.sync(hB, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.syncA11y(hA, JSON.stringify([{ k: 'button', p: '#0/a', r: [0, 0, 80, 24], t: 'A' }]));
        bridge.syncA11y(hB, JSON.stringify([{ k: 'button', p: '#0/b', r: [0, 0, 80, 24], t: 'B' }]));
        const btnA = hA.a11yNodes.get('button:#0/a');
        doc.activeElement = hA.textarea;
        eventsA.length = 0;
        eventsB.length = 0;

        let prevented = false;
        const pasteA = {
            type: 'paste',
            target: btnA,
            clipboardData: { getData: m => (m === 'text/plain' ? 'for-A' : ''), items: [], files: [] },
            preventDefault() { prevented = true; },
        };
        hA.a11y.dispatchEvent(pasteA);
        doc.dispatchEvent(pasteA);
        assert.equal(prevented, true);
        assert.deepEqual(eventsA, [{ kind: 'paste', text: 'for-A', html: '', image: false, files: [] }]);
        assert.deepEqual(eventsB, [], 'unfocused embedded island must not receive island A paste');

        // Unrelated host div paste when body is active is ignored by both embedded islands.
        const hostDiv = doc.createElement('div');
        body.append(hostDiv);
        doc.activeElement = body;
        eventsA.length = 0;
        eventsB.length = 0;
        let hostPrevented = false;
        doc.dispatchEvent({
            type: 'paste',
            target: hostDiv,
            clipboardData: { getData: () => 'host', items: [], files: [] },
            preventDefault() { hostPrevented = true; },
        });
        assert.equal(hostPrevented, false);
        assert.deepEqual(eventsA, []);
        assert.deepEqual(eventsB, []);
    } finally {
        bridge.destroy(hA);
        bridge.destroy(hB);
    }

    // 2. Page (web_document) mode delivers appIme a11y mirror paste cleanly.
    const pageCtx = setup({ page: true });
    try {
        bridge.sync(pageCtx.h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.activate(pageCtx.h);
        bridge.syncA11y(pageCtx.h, JSON.stringify([{ k: 'button', p: '#0/pbtn', r: [0, 0, 80, 24], t: 'PageBtn' }]));
        const pBtn = pageCtx.h.a11yNodes.get('button:#0/pbtn');
        pageCtx.events.length = 0;
        let pagePrevented = false;
        const pEv = {
            type: 'paste',
            target: pBtn,
            clipboardData: { getData: m => (m === 'text/plain' ? 'page-paste' : ''), items: [], files: [] },
            preventDefault() { pagePrevented = true; },
        };
        pageCtx.h.a11y.dispatchEvent(pEv);
        pageCtx.doc.dispatchEvent(pEv);
        assert.equal(pagePrevented, true);
        assert.deepEqual(pageCtx.events, [{ kind: 'paste', text: 'page-paste', html: '', image: false, files: [] }]);
        pageCtx.events.length = 0;

        // Page mode: Ctrl+V / Cmd+V on a focused a11y mirror button clears suppressMiddlePaste too.
        pageCtx.doc.activeElement = pBtn;
        bridge.syncAutoscroll(pageCtx.h, true);
        bridge.syncAutoscroll(pageCtx.h, false);
        assert.equal(pageCtx.h.suppressMiddlePaste, true);
        assert.equal(dispatchKeydown(pageCtx.h.a11y, { target: pBtn, key: 'v', code: 'KeyV', metaKey: true }), false);
        assert.equal(pageCtx.h.suppressMiddlePaste, false);
        let pageAfterPrevented = false;
        pageCtx.h.a11y.dispatchEvent({
            type: 'paste',
            target: pBtn,
            clipboardData: { getData: m => (m === 'text/plain' ? 'page-after-cmd-v' : ''), items: [], files: [] },
            preventDefault() { pageAfterPrevented = true; },
        });
        assert.equal(pageAfterPrevented, true);
        assert.deepEqual(pageCtx.events, [{ kind: 'paste', text: 'page-after-cmd-v', html: '', image: false, files: [] }]);
    } finally {
        bridge.destroy(pageCtx.h);
    }

    // 3. Automation mode: mirror textbox (<input> inside a11y) is never hijacked, while Ctrl+V
    //    on a focused mirror button during appIme stays un-prevented so native paste fires.
    const prevAuto = globalThis.RUNE_AUTOMATION;
    globalThis.RUNE_AUTOMATION = true;
    const autoCtx = setup();
    try {
        autoCtx.canvas.focus();
        bridge.sync(autoCtx.h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.syncA11y(autoCtx.h, JSON.stringify([
            { k: 'button', p: '#0/btn', r: [0, 0, 80, 24], t: 'Cell' },
            { k: 'textbox', g: 'input', p: '#0/tb', r: [0, 30, 120, 24], o: 'textbox', t: 'Field', v: '' },
        ]));
        const autoBtn = autoCtx.h.a11yNodes.get('button:#0/btn');
        const autoTb = autoCtx.h.a11yNodes.get('input:#0/tb');
        autoCtx.events.length = 0;

        // Automation mirror textbox paste is ignored by appIme paste fallback.
        let tbPrevented = false;
        const tbEv = {
            type: 'paste',
            target: autoTb,
            clipboardData: { getData: () => 'native-tb', items: [], files: [] },
            preventDefault() { tbPrevented = true; },
        };
        autoCtx.h.a11y.dispatchEvent(tbEv);
        autoCtx.doc.dispatchEvent(tbEv);
        assert.equal(tbPrevented, false);
        assert.deepEqual(autoCtx.events, []);

        // Ctrl+V keydown on a mirror button in automation mode stays un-prevented under appIme.
        assert.equal(dispatchKeydown(autoCtx.h.a11y, { target: autoBtn, key: 'v', code: 'KeyV', ctrlKey: true }), false);
        assert.deepEqual(autoCtx.events, []);
    } finally {
        bridge.destroy(autoCtx.h);
        if (prevAuto === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prevAuto;
    }
});

test('phase-tagged 256-slot touchRing matches Ended/Cancelled timestamps, drains stale moves, and isolates other touches', () => {
    const { win, canvas, h } = setup();
    const origPerf = globalThis.performance;
    Object.defineProperty(globalThis, 'performance', {
        value: { now: () => 10000 },
        configurable: true,
    });
    const out = new Float64Array(10);
    const PHASE_DOWN = 1;
    const PHASE_MOVE = 2;
    const PHASE_UP = 3;
    const PHASE_CANCEL = 4;
    try {
        // 1. Burst of 120 coalesced moves (well beyond old 64-slot cap) + long hold + pointerup:
        // Ended must return the pointerup timestamp (900) and drain all unconsumed moves for id=7,
        // without disturbing another finger (id=8) or a subsequent tap reusing id=7.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 7, pressure: 0.4, timeStamp: 100 });
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 8, pressure: 0.5, timeStamp: 105 });
        for (let i = 0; i < 120; i++) {
            win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 7, button: -1, pressure: 0.45, timeStamp: 110 + i * 2 });
        }
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 8, button: -1, pressure: 0.55, timeStamp: 360 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 7, pressure: 0.1, timeStamp: 900 });
        // Second tap reusing pointerId 7 queued immediately after the first pointerup.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 7, pressure: 0.6, timeStamp: 1000 });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 7, button: -1, pressure: 0.65, timeStamp: 1010 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 7, pressure: 0.2, timeStamp: 1050 });

        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_DOWN), 100);
        assert.equal(out[2], 0.4);
        // Only consume 2 of the 120 moves before Ended arrives.
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_MOVE), 110);
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_MOVE), 112);
        // Ended jumps straight to pointerup (900) and drains the remaining 118 stale moves for id=7.
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_UP), 900);
        assert.equal(out[2], 0.1);

        // Other finger (id=8) remained completely intact in FIFO order.
        assert.equal(bridge.takeTouchTelemetry(h, 8, out, PHASE_DOWN), 105);
        assert.equal(bridge.takeTouchTelemetry(h, 8, out, PHASE_MOVE), 360);

        // Subsequent tap reusing pointerId 7 remained completely intact.
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_DOWN), 1000);
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_MOVE), 1010);
        // Late Moved request must NOT cross the pointerup boundary (returns NaN, leaving up intact).
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, 7, out, PHASE_MOVE)));
        assert.equal(bridge.takeTouchTelemetry(h, 7, out, PHASE_UP), 1050);
        assert.equal(h.touchLen, 0);

        // 2. pointercancel matches PHASE_CANCEL and drains stale moves for that pointer.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 12, timeStamp: 2000 });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 12, button: -1, timeStamp: 2010 });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 12, button: -1, timeStamp: 2020 });
        win.dispatchEvent({ type: 'pointercancel', target: canvas, pointerType: 'touch', pointerId: 12, timeStamp: 2090 });
        assert.equal(bridge.takeTouchTelemetry(h, 12, out, PHASE_DOWN), 2000);
        assert.equal(bridge.takeTouchTelemetry(h, 12, out, PHASE_CANCEL), 2090);
        assert.equal(h.touchLen, 0);

        // 3. Evicted/missing UP1 with full second tap (DOWN2 -> MOVE2 -> UP2) reusing pointerId 15:
        // Ended1 must stop at DOWN2 (returning NaN), drain only MOVE1, and leave DOWN2/MOVE2/UP2 intact!
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 15, button: -1, timeStamp: 3000 });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 15, button: -1, timeStamp: 3010 });
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 15, timeStamp: 3200 });
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 15, button: -1, timeStamp: 3210 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 15, timeStamp: 3250 });
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, 15, out, PHASE_UP)));
        assert.equal(bridge.takeTouchTelemetry(h, 15, out, PHASE_DOWN), 3200);
        assert.equal(bridge.takeTouchTelemetry(h, 15, out, PHASE_MOVE), 3210);
        assert.equal(bridge.takeTouchTelemetry(h, 15, out, PHASE_UP), 3250);
        assert.equal(h.touchLen, 0);

        // 4. Opposite terminal boundary: CANCEL1 followed by DOWN2/UP2 must not let Ended1 steal UP2.
        win.dispatchEvent({ type: 'pointermove', target: canvas, pointerType: 'touch', pointerId: 16, button: -1, timeStamp: 4000 });
        win.dispatchEvent({ type: 'pointercancel', target: canvas, pointerType: 'touch', pointerId: 16, timeStamp: 4050 });
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 16, timeStamp: 4100 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 16, timeStamp: 4150 });
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, 16, out, PHASE_UP)));
        assert.equal(bridge.takeTouchTelemetry(h, 16, out, PHASE_CANCEL), 4050);
        assert.equal(bridge.takeTouchTelemetry(h, 16, out, PHASE_DOWN), 4100);
        assert.equal(bridge.takeTouchTelemetry(h, 16, out, PHASE_UP), 4150);
        assert.equal(h.touchLen, 0);
    } finally {
        Object.defineProperty(globalThis, 'performance', { value: origPerf, configurable: true });
        bridge.destroy(h);
    }
});

test('Safari GestureEvent forwards incremental scale/rotation phases, suppresses concurrent Ctrl+wheel, and avoids touchscreen double-fire', () => {
    const { doc, win, body } = installDom({ platform: 'MacIntel' });
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 10, top: 20, right: 410, bottom: 320, width: 400, height: 300 });
    body.append(canvas);
    let shouldClaim = true;
    let wheelWakes = 0;
    canvas.addEventListener('wheel', ev => {
        if (ev.deltaX === 0 && ev.deltaY === 0) wheelWakes++;
    });
    let h;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        if (ev.kind === 'gesture_start') bridge.syncGesture(h, shouldClaim);
    }, false, false, false);
    const dispatchGesture = (type, target, extra = {}) => {
        let prevented = false;
        doc.dispatchEvent({ type, target, preventDefault() { prevented = true; }, ...extra });
        return prevented;
    };
    const out = new Float64Array(6);
    const metaOut = new Float64Array(5);
    try {
        // 1. Trackpad pinch + rotation emits Began -> Changed -> Changed -> Ended with incremental
        // scale (scale / prevScale - 1) and CCW rotation (-(rotation - prevRotation)).
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 60, clientY: 90, scale: 1.0, rotation: 0 }), true);
        assert.equal(bridge.isWebGestureActive(h), true);
        assert.equal(wheelWakes, 1);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.deepEqual([...out], [0, 0, 0, 50, 70, 0]);
        // Synthetic wheel wake must NOT pollute wheelMetaQueue.
        assert.equal(bridge.takeWheelMeta(h, 0, 0, metaOut), false);

        assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 65, clientY: 95, scale: 1.25, rotation: 10 }), true);
        assert.equal(wheelWakes, 2);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.equal(out[0], 1);
        assert.ok(Math.abs(out[1] - 0.25) < 1e-9);
        assert.equal(out[2], -10);
        assert.equal(out[3], 55);
        assert.equal(out[4], 75);
        assert.equal(out[5], 0);

        // Concurrent Safari Ctrl+wheel during active gesture is stopped at DOM capture
        // (preventDefault + stopImmediatePropagation) so bubble listeners (winit) never see it.
        let ctrlWheelPrevented = false;
        let ctrlWheelReachedBubble = false;
        const bubbleSpy = ev => {
            if (ev.ctrlKey && ev.deltaY === -12) ctrlWheelReachedBubble = true;
        };
        canvas.addEventListener('wheel', bubbleSpy);
        canvas.dispatchEvent({
            type: 'wheel',
            target: canvas,
            deltaMode: 0,
            deltaX: 0,
            deltaY: -12,
            ctrlKey: true,
            altKey: false,
            preventDefault() { ctrlWheelPrevented = true; },
        });
        canvas.removeEventListener('wheel', bubbleSpy);
        assert.equal(ctrlWheelPrevented, true);
        assert.equal(ctrlWheelReachedBubble, false, 'duplicate Ctrl+wheel stopped at capture before winit');
        assert.equal(bridge.takeWheelMeta(h, 0, 12, metaOut), false);

        assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 70, clientY: 100, scale: 1.5, rotation: 25 }), true);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.equal(out[0], 1);
        assert.ok(Math.abs(out[1] - 0.2) < 1e-9);
        assert.equal(out[2], -15);
        assert.equal(out[3], 60);
        assert.equal(out[4], 80);

        // Zero-delta gesturechange does not emit a redundant Changed event.
        const wakesBefore = wheelWakes;
        assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 70, clientY: 100, scale: 1.5, rotation: 25 }), true);
        assert.equal(wheelWakes, wakesBefore);
        assert.equal(bridge.takeWebGesture(h, out), false);

        dispatchGesture('gestureend', canvas, { clientX: 70, clientY: 100, scale: 1.5, rotation: 25 });
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.deepEqual([...out], [2, 0, 0, 60, 80, 0]);
        assert.equal(bridge.takeWebGesture(h, out), false);

        // 2. Window blur during an active trackpad gesture emits a cancelled Ended event preserving lastX/lastY.
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 50, clientY: 55, scale: 1.0, rotation: 0 }), true);
        assert.equal(bridge.takeWebGesture(h, out), true); // drain Began
        assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 85, clientY: 95, scale: 1.1, rotation: 0 }), true);
        assert.equal(bridge.takeWebGesture(h, out), true); // drain Changed (updates lastX=75, lastY=75)
        win.dispatchEvent({ type: 'blur' });
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.deepEqual([...out], [2, 0, 0, 75, 75, 1]);

        // 3. Mid-gesture touchscreen pointerdown cancels trackpad forwarding cleanly at lastX/lastY.
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 90, clientY: 110, scale: 1.0, rotation: 0 }), true);
        assert.equal(bridge.takeWebGesture(h, out), true); // drain Began (lastX=80, lastY=90)
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 40, timeStamp: 90 });
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(bridge.takeWebGesture(h, out), true);
        assert.deepEqual([...out], [2, 0, 0, 80, 90, 1]);
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 40, timeStamp: 95 });

        // 4. Bounded inactivity timeout (1500 ms, reset on gesturechange) cancels a missed gestureend.
        const origSetTimeout = globalThis.setTimeout;
        const origClearTimeout = globalThis.clearTimeout;
        const timers = new Map();
        let nextTimerId = 1;
        globalThis.setTimeout = (fn, ms) => {
            const id = nextTimerId++;
            timers.set(id, { fn, ms });
            return id;
        };
        globalThis.clearTimeout = id => { timers.delete(id); };
        try {
            assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 70, clientY: 80, scale: 1.0, rotation: 0 }), true);
            assert.equal(bridge.takeWebGesture(h, out), true); // drain Began (lastX=60, lastY=60)
            assert.equal(timers.size, 1);
            const firstId = [...timers.keys()][0];
            assert.equal(timers.get(firstId).ms, 1500);
            // gesturechange resets the inactivity timer.
            assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 74, clientY: 84, scale: 1.2, rotation: 0 }), true);
            assert.equal(bridge.takeWebGesture(h, out), true); // drain Changed (lastX=64, lastY=64)
            assert.equal(timers.has(firstId), false, 'old watchdog timer cleared on gesturechange');
            assert.equal(timers.size, 1);
            const secondId = [...timers.keys()][0];
            // Firing watchdog cancels forwarding at lastX/lastY and restores idle (Ctrl+wheel unsuppressed).
            timers.get(secondId).fn();
            assert.equal(bridge.isWebGestureActive(h), false);
            assert.equal(bridge.takeWebGesture(h, out), true);
            assert.deepEqual([...out], [2, 0, 0, 64, 64, 1]);
            let postTimeoutBubble = false;
            const postSpy = () => { postTimeoutBubble = true; };
            canvas.addEventListener('wheel', postSpy);
            canvas.dispatchEvent({
                type: 'wheel',
                target: canvas,
                deltaMode: 0,
                deltaX: 0,
                deltaY: -12,
                ctrlKey: true,
                altKey: false,
                preventDefault() {},
            });
            canvas.removeEventListener('wheel', postSpy);
            assert.equal(postTimeoutBubble, true, 'Ctrl+wheel reaches winit again once inactivity watchdog fires');
        } finally {
            globalThis.setTimeout = origSetTimeout;
            globalThis.clearTimeout = origClearTimeout;
        }

        // 5. Active touchscreen contacts suppress GestureEvent forwarding (Touch recognizer owns pinch/rotate)
        // while still preventing Safari native page zoom.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 41, timeStamp: 100 });
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 80, clientY: 80, scale: 1.0, rotation: 0 }), true);
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(bridge.takeWebGesture(h, out), false);
        assert.equal(dispatchGesture('gesturechange', canvas, { clientX: 80, clientY: 80, scale: 1.3, rotation: 15 }), true);
        assert.equal(bridge.takeWebGesture(h, out), false);
        dispatchGesture('gestureend', canvas, { clientX: 80, clientY: 80, scale: 1.3, rotation: 15 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 41, timeStamp: 200 });

        // 6. Unclaimed gesturestart neither prevents default nor forwards phases.
        shouldClaim = false;
        assert.equal(dispatchGesture('gesturestart', canvas, { clientX: 80, clientY: 80, scale: 1.0, rotation: 0 }), false);
        assert.equal(bridge.isWebGestureActive(h), false);
        assert.equal(bridge.takeWebGesture(h, out), false);
    } finally {
        bridge.destroy(h);
    }
});

test('typed fastCallback routes all 10 non-text tags without JSON, preserves 9-bit mods and signed/fractional coords, and normalizes non-finite values to 0', async () => {
    const { doc, win, body } = installDom();
    const canvas = doc.createElement('canvas');
    canvas.getBoundingClientRect = () => ({ left: 10, top: 20, right: 210, bottom: 120, width: 200, height: 100 });
    body.append(canvas);

    const jsonEvents = [];
    const fastEvents = [];
    const h = bridge.mount(
        canvas,
        msg => jsonEvents.push(JSON.parse(msg)),
        false, false, false, 'data-testid', false, false, false,
        (tag, arg0, x, y) => fastEvents.push([tag, arg0, x, y]),
    );

    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const origIdle = globalThis.requestIdleCallback;
    const origCancelIdle = globalThis.cancelIdleCallback;
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');
    let nextId = 1;
    const active = new Map();
    const timers = [];
    globalThis.setTimeout = (fn, ms) => { const id = nextId++; active.set(id, { fn, ms }); timers.push({ kind: 'timeout', id, ms }); return id; };
    globalThis.clearTimeout = id => { active.delete(id); };
    globalThis.requestIdleCallback = (fn, opts) => { const id = nextId++; active.set(id, { fn, opts }); timers.push({ kind: 'idle', id, opts }); return id; };
    globalThis.cancelIdleCallback = id => { active.delete(id); };
    Object.defineProperty(globalThis, 'requestAnimationFrame', { value: undefined, configurable: true, writable: true });
    Object.defineProperty(globalThis, 'cancelAnimationFrame', { value: undefined, configurable: true, writable: true });
    Object.defineProperty(globalThis, 'scheduler', { value: undefined, configurable: true, writable: true });

    try {
        // Tag 1 (FAST_MODS): all 9 modifier bits including Hyper (1 << 8 = 256).
        const allLocks = new Set(['CapsLock', 'NumLock', 'ScrollLock', 'AltGraph', 'Hyper']);
        win.dispatchEvent({
            type: 'keydown',
            target: canvas,
            shiftKey: true, ctrlKey: true, altKey: true, metaKey: true,
            getModifierState: name => allLocks.has(name),
        });
        assert.deepEqual(fastEvents.pop(), [1, 511, 0, 0]);
        // Only Hyper + Shift (1 | 256 = 257).
        win.dispatchEvent({
            type: 'keydown',
            target: canvas,
            shiftKey: true, ctrlKey: false, altKey: false, metaKey: false,
            getModifierState: name => name === 'Hyper',
        });
        assert.deepEqual(fastEvents.pop(), [1, 257, 0, 0]);

        // Tag 2 (FAST_POINTER_CANCEL): pointercancel (0) and lostpointercapture (1).
        canvas.dispatchEvent({ type: 'pointercancel', pointerType: 'mouse' });
        assert.deepEqual(fastEvents.pop(), [2, 0, 0, 0]);
        canvas.dispatchEvent({ type: 'lostpointercapture', pointerType: 'mouse' });
        assert.deepEqual(fastEvents.pop(), [2, 1, 0, 0]);

        // Tag 3 (FAST_A11Y_SETTLE) & Tag 4 (FAST_A11Y_IDLE).
        bridge.scheduleA11y(h, 42, 150);
        active.get(timers.at(-1).id).fn();
        assert.deepEqual(fastEvents.pop(), [3, 42, 0, 0]);

        bridge.scheduleA11yIdle(h, 77, 100);
        const idleEntry = timers.findLast(t => t.kind === 'idle');
        active.get(idleEntry.id).fn();
        assert.deepEqual(fastEvents.pop(), [4, 77, 0, 0]);

        // Tag 5 (FAST_A11Y_FLUSH).
        h.a11y.dispatchEvent({ type: 'focusin' });
        assert.deepEqual(fastEvents.pop(), [5, 0, 0, 0]);

        // Tag 6 (FAST_POINTER_MOTION): preserves negative/fractional and normalizes NaN/Infinity to 0.
        h.pointerLocked = true;
        doc.pointerLockElement = canvas;
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: -12.5, movementY: 7.25 });
        assert.deepEqual(fastEvents.pop(), [6, 0, -12.5, 7.25]);
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: Number.NaN, movementY: Number.POSITIVE_INFINITY });
        assert.deepEqual(fastEvents.pop(), [6, 0, 0, 0]);
        doc.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', movementX: Number.NEGATIVE_INFINITY, movementY: -3.5 });
        assert.deepEqual(fastEvents.pop(), [6, 0, 0, -3.5]);
        h.pointerLocked = false;
        doc.pointerLockElement = null;

        // Tag 7 (FAST_HOVER): preserves negative/fractional and normalizes non-finite coords to 0.
        h.a11y.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', clientX: 5.5, clientY: 32.75 });
        assert.deepEqual(fastEvents.pop(), [7, 0, -4.5, 12.75]);
        h.a11y.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', clientX: Number.NaN, clientY: Number.POSITIVE_INFINITY });
        assert.deepEqual(fastEvents.pop(), [7, 0, 0, 0]);

        // Tag 9 (FAST_TOUCH_HANDLE_DRAG): touch handle grab stays JSON, high-frequency drag uses fastCallback.
        bridge.syncTouchHandles(h, true, 40, 30, 50, true, 100, 30, 50, true);
        const startHandle = h.touchHandles.start.el;
        startHandle.dispatchEvent({ type: 'pointerdown', pointerType: 'touch', pointerId: 9, clientX: 50, clientY: 60, preventDefault() {}, stopPropagation() {} });
        assert.equal(jsonEvents.length, 1);
        assert.equal(jsonEvents[0].kind, 'touch_handle_grab');
        jsonEvents.length = 0;
        startHandle.dispatchEvent({ type: 'pointermove', pointerType: 'touch', pointerId: 9, clientX: 55.5, clientY: 62.25, preventDefault() {}, stopPropagation() {} });
        assert.deepEqual(fastEvents.pop(), [9, 0, 45.5, 42.25]);
        startHandle.dispatchEvent({ type: 'pointermove', pointerType: 'touch', pointerId: 9, clientX: Number.NaN, clientY: Number.NEGATIVE_INFINITY, preventDefault() {}, stopPropagation() {} });
        assert.deepEqual(fastEvents.pop(), [9, 0, 0, 0]);

        // Tag 10 (FAST_TOUCH_HOLD_CONFIRM).
        timers.length = 0;
        bridge.scheduleTouchHoldConfirm(h, 99);
        const holdTimer = timers.at(-1);
        active.get(holdTimer.id).fn();
        assert.deepEqual(fastEvents.pop(), [10, 99, 0, 0]);

        // Syncing deferral queues fastCallback on microtask; disposed handle drops queued fast events.
        h.syncing = true;
        h.a11y.dispatchEvent({ type: 'focusin' });
        assert.equal(fastEvents.length, 0);
        h.syncing = false;
        await Promise.resolve();
        assert.deepEqual(fastEvents.pop(), [5, 0, 0, 0]);

        // Zero JSON callbacks were emitted for any of the fast events above.
        assert.equal(jsonEvents.length, 0);

        // Tag 8 (FAST_SCROLL) in page mode, including non-finite scrollY normalization.
        const pageCanvas = doc.createElement('canvas');
        body.append(pageCanvas);
        const pageJson = [];
        const pageFast = [];
        const hp = bridge.mount(
            pageCanvas,
            msg => pageJson.push(JSON.parse(msg)),
            false, false, true, 'data-testid', false, false, false,
            (tag, arg0, x, y) => pageFast.push([tag, arg0, x, y]),
        );
        try {
            win.scrollY = 240.5;
            await Promise.resolve();
            assert.deepEqual(pageFast.pop(), [8, 0, 240.5, 0]);
            win.scrollY = Number.NaN;
            win.dispatchEvent({ type: 'scroll' });
            assert.deepEqual(pageFast.pop(), [8, 0, 0, 0]);
            assert.equal(pageJson.length, 0);
        } finally {
            bridge.destroy(hp);
        }
    } finally {
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        globalThis.requestIdleCallback = origIdle;
        globalThis.cancelIdleCallback = origCancelIdle;
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
        if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
        else delete globalThis.scheduler;
        bridge.destroy(h);
    }
});

test('adjacent in-place CPU island canvas (data-rune-canvas + data-rune-cpu) is never shifted as an underlay sibling', () => {
    const { doc, body, canvas, h } = setup({ coarsePointer: true });
    const prevIsland = doc.createElement('canvas');
    prevIsland.setAttribute('data-rune-canvas', '');
    prevIsland.setAttribute('data-rune-cpu', '');
    prevIsland.style.transform = 'translate3d(10px, 0, 0)';
    body.insertBefore(prevIsland, canvas);
    try {
        bridge.sync(h, 'bottom', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        bridge.syncCaret(h, 24, 520, 2, 24);
        bridge.syncVisualViewport(h, 0, 362, 699);
        assert.equal(canvas.style.transform, 'translate3d(0, -198px, 0)');
        assert.equal(prevIsland.style.transform, 'translate3d(10px, 0, 0)', 'preceding in-place island must stay untouched');
    } finally {
        bridge.destroy(h);
        assert.equal(prevIsland.style.transform, 'translate3d(10px, 0, 0)', 'destroy must not clear preceding island transform');
        prevIsland.remove();
    }
});

test('canvas wheel uses three-state wheelUsed so unclaimed swipes and page wheels pass through to browser (#7122)', () => {
    const { doc, body } = installDom({ platform: 'MacIntel' });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    let winitClaim = null;
    let pageClaim = null;
    let h;
    // Register simulated winit bubble listener before bridge.mount (matches real browser order).
    canvas.addEventListener('wheel', ev => {
        if (ev.deltaMode !== 2 && winitClaim !== null) bridge.syncWheel(h, winitClaim);
    });
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        if (ev.kind === 'wheel_page' && pageClaim !== null) bridge.syncWheel(h, pageClaim);
    }, false, false, false);
    try {
        const dispatchWheel = (extra = {}) => {
            let prevented = false;
            canvas.dispatchEvent({
                type: 'wheel', target: canvas, deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0,
                clientX: 40, clientY: 40, shiftKey: false, ctrlKey: false, altKey: false, metaKey: false,
                preventDefault() { prevented = true; },
                ...extra,
            });
            return prevented;
        };

        // Initial wheelUsed is null: plain wheel defaults to prevented, Ctrl+wheel defaults to un-prevented.
        assert.equal(h.wheelUsed, null);
        assert.equal(dispatchWheel({ deltaX: -20, deltaY: 0 }), true);
        assert.equal(h.wheelUsed, null);
        assert.equal(dispatchWheel({ deltaY: -12, ctrlKey: true }), false);
        assert.equal(h.wheelUsed, null);

        // Synchronous winit syncWheel(h, false) leaves an unclaimed sideways swipe un-prevented and resets to null.
        winitClaim = false;
        assert.equal(dispatchWheel({ deltaX: -24, deltaY: 0 }), false);
        assert.equal(h.wheelUsed, null);

        // Stale syncWheel(h, false) arriving before a fresh wheel event is cleared at capture and never leaks.
        winitClaim = null;
        bridge.syncWheel(h, false);
        assert.equal(dispatchWheel({ deltaX: -24, deltaY: 0 }), true);
        assert.equal(h.wheelUsed, null);

        // Synchronous winit syncWheel(h, true) prevents both normal scroll/swipe and Ctrl+wheel pinch.
        winitClaim = true;
        assert.equal(dispatchWheel({ deltaX: -24, deltaY: 0 }), true);
        assert.equal(dispatchWheel({ deltaY: -12, ctrlKey: true }), true);
        winitClaim = null;

        // DOM_DELTA_PAGE (deltaMode === 2) respects synchronous syncWheel from wheel_page callback
        // and ignores any stale pre-event verdict.
        bridge.syncWheel(h, true);
        pageClaim = false;
        assert.equal(dispatchWheel({ deltaX: -1, deltaY: 0, deltaMode: 2 }), false);
        bridge.syncWheel(h, false);
        pageClaim = true;
        assert.equal(dispatchWheel({ deltaX: 0, deltaY: 1, deltaMode: 2 }), true);
    } finally {
        bridge.destroy(h);
    }
});

test('browserShortcut covers macOS/non-macOS browser chords, Emacs Ctrl separation, function/nav keys, AltGraph, and PWA (#7122)', () => {
    // 1. Non-macOS (Linux/Windows): canvas (!inField) vs stray proxy (!inField) vs focused field (inField).
    const lin = setup({ platform: 'Linux x86_64' });
    try {
        // Canvas (unfocused text field): browser shortcuts stay un-prevented until syncKey(h, true).
        for (const ev of [
            { key: 'BrowserHome', code: 'BrowserHome' },
            { key: 'BrowserRefresh', code: 'BrowserRefresh' },
            { key: 'BrowserSearch', code: 'BrowserSearch' },
            { key: 'BrowserFavorites', code: 'BrowserFavorites' },
            { key: 'BrowserStop', code: 'BrowserStop' },
            { key: 'F1', code: 'F1' },
            { key: 'F6', code: 'F6' },
            { key: 'F11', code: 'F11' },
            { key: 'Tab', code: 'Tab', ctrlKey: true },
            { key: 'Tab', code: 'Tab', ctrlKey: true, shiftKey: true },
            { key: 'PageUp', code: 'PageUp', ctrlKey: true },
            { key: 'PageDown', code: 'PageDown', ctrlKey: true },
            { key: '1', code: 'Digit1', ctrlKey: true },
            { key: '9', code: 'Digit9', ctrlKey: true },
            { key: 'p', code: 'KeyP', ctrlKey: true },
            { key: 's', code: 'KeyS', ctrlKey: true },
            { key: 'd', code: 'KeyD', ctrlKey: true },
            { key: 'o', code: 'KeyO', ctrlKey: true },
            { key: 'j', code: 'KeyJ', ctrlKey: true },
            { key: 'h', code: 'KeyH', ctrlKey: true },
            { key: 'A', code: 'KeyA', ctrlKey: true, shiftKey: true },
            { key: 'B', code: 'KeyB', ctrlKey: true, shiftKey: true },
            { key: 'O', code: 'KeyO', ctrlKey: true, shiftKey: true },
            { key: 'J', code: 'KeyJ', ctrlKey: true, shiftKey: true },
            { key: 'u', code: 'KeyU', ctrlKey: true },
            { key: 'b', code: 'KeyB', ctrlKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', altKey: true },
            { key: 'ArrowRight', code: 'ArrowRight', altKey: true },
            { key: 'Home', code: 'Home', altKey: true },
            { key: 'd', code: 'KeyD', altKey: true },
            { key: '3', code: 'Digit3', altKey: true },
        ]) {
            assert.equal(dispatchKeydown(lin.canvas, ev), false, `Linux canvas ${JSON.stringify(ev)} must pass to browser`);
        }

        // AltGraph is never treated as a browser shortcut.
        assert.equal(
            dispatchKeydown(lin.canvas, { key: 'l', code: 'KeyL', ctrlKey: true, altKey: true, getModifierState: m => m === 'AltGraph' }),
            true,
            'AltGraph must not match browser shortcuts',
        );

        // App-consumed browser shortcut prevents default via syncKey(h, true).
        bridge.syncKey(lin.h, true);
        assert.equal(dispatchKeydown(lin.canvas, { key: 'F11', code: 'F11' }), true);
        bridge.syncKey(lin.h, true);
        assert.equal(dispatchKeydown(lin.canvas, { key: 'ArrowLeft', code: 'ArrowLeft', altKey: true }), true);
        bridge.syncKey(lin.h, true);
        assert.equal(dispatchKeydown(lin.canvas, { key: 'h', code: 'KeyH', ctrlKey: true }), true);
        bridge.syncKey(lin.h, true);
        assert.equal(dispatchKeydown(lin.canvas, { key: 'A', code: 'KeyA', ctrlKey: true, shiftKey: true }), true);

        // Stray proxy (!inField): forwards non-F5/F12 function keys & nav keys un-prevented while skipping F5/F12.
        bridge.sync(lin.h, '', '', 0, 0, 0, false);
        lin.events.length = 0;
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'F11', code: 'F11' }), false);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'BrowserRefresh', code: 'BrowserRefresh' }), false);
        assert.deepEqual(lin.events.map(e => e.key), ['F11', 'BrowserRefresh']);
        lin.events.length = 0;
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'F5', code: 'F5' }), false);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'F12', code: 'F12' }), false);
        assert.deepEqual(lin.events, []);

        // Focused text field (inField): Ctrl+U/B, Alt+D/1..9, and F11 stay prevented, while Alt+Left/Right/Home pass through.
        bridge.sync(lin.h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(lin.h);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'u', code: 'KeyU', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'b', code: 'KeyB', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'F11', code: 'F11' }), true);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'ArrowLeft', code: 'ArrowLeft', altKey: true }), false);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'ArrowRight', code: 'ArrowRight', altKey: true }), false);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'Home', code: 'Home', altKey: true }), false);
    } finally {
        bridge.destroy(lin.h);
    }

    // 2. macOS: Cmd shortcuts vs Emacs Ctrl+<letter> separation and standalone PWA guards.
    const mac = setup({ platform: 'MacIntel' });
    try {
        for (const ev of [
            { key: '[', code: 'BracketLeft', metaKey: true },
            { key: ']', code: 'BracketRight', metaKey: true },
            { key: 'y', code: 'KeyY', metaKey: true },
            { key: 'h', code: 'KeyH', metaKey: true },
            { key: ',', code: 'Comma', metaKey: true },
            { key: 'm', code: 'KeyM', metaKey: true },
            { key: 'q', code: 'KeyQ', metaKey: true },
            { key: 'p', code: 'KeyP', metaKey: true },
            { key: 's', code: 'KeyS', metaKey: true },
            { key: 'd', code: 'KeyD', metaKey: true },
            { key: 'o', code: 'KeyO', metaKey: true },
            { key: 'j', code: 'KeyJ', metaKey: true },
            { key: 'A', code: 'KeyA', metaKey: true, shiftKey: true },
            { key: 'B', code: 'KeyB', metaKey: true, shiftKey: true },
            { key: 'O', code: 'KeyO', metaKey: true, shiftKey: true },
            { key: 'J', code: 'KeyJ', metaKey: true, shiftKey: true },
            { key: '1', code: 'Digit1', metaKey: true },
            { key: '¬', code: 'KeyL', metaKey: true, altKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', metaKey: true, altKey: true },
            { key: 'ArrowRight', code: 'ArrowRight', metaKey: true, altKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', metaKey: true },
            { key: 'ArrowRight', code: 'ArrowRight', metaKey: true },
            { key: 'Tab', code: 'Tab', ctrlKey: true },
            { key: 'PageDown', code: 'PageDown', ctrlKey: true },
        ]) {
            assert.equal(dispatchKeydown(mac.canvas, ev), false, `macOS canvas ${JSON.stringify(ev)} must pass to browser`);
        }

        // macOS Emacs Ctrl+<letter> chords and Cmd+Shift+ArrowLeft (selection) stay prevented.
        for (const ev of [
            { key: 'f', code: 'KeyF', ctrlKey: true },
            { key: 'p', code: 'KeyP', ctrlKey: true },
            { key: 'n', code: 'KeyN', ctrlKey: true },
            { key: 'd', code: 'KeyD', ctrlKey: true },
            { key: 'h', code: 'KeyH', ctrlKey: true },
            { key: 'r', code: 'KeyR', ctrlKey: true },
            { key: 'l', code: 'KeyL', ctrlKey: true },
            { key: 'A', code: 'KeyA', ctrlKey: true, shiftKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', altKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', metaKey: true, shiftKey: true },
        ]) {
            assert.equal(dispatchKeydown(mac.canvas, ev), true, `macOS non-browser ${JSON.stringify(ev)} must stay prevented`);
        }

        // Inside a focused macOS text field, Cmd+Left/Right stays prevented for line navigation.
        bridge.sync(mac.h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(mac.h);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ArrowLeft', code: 'ArrowLeft', metaKey: true }), true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ArrowRight', code: 'ArrowRight', metaKey: true }), true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'f', code: 'KeyF', ctrlKey: true }), true);

        // Standalone PWA: Cmd+1..9, Ctrl+Tab, and Cmd+Option+Left/Right belong to the app.
        const origNav = globalThis.navigator;
        Object.defineProperty(globalThis, 'navigator', {
            value: { platform: 'MacIntel', standalone: true },
            configurable: true,
        });
        try {
            bridge.sync(mac.h, '', '', 0, 0, 0, false);
            assert.equal(dispatchKeydown(mac.canvas, { key: '1', code: 'Digit1', metaKey: true }), true);
            assert.equal(dispatchKeydown(mac.canvas, { key: 'Tab', code: 'Tab', ctrlKey: true }), true);
            assert.equal(dispatchKeydown(mac.canvas, { key: 'ArrowLeft', code: 'ArrowLeft', metaKey: true, altKey: true }), true);
            assert.equal(dispatchKeydown(mac.canvas, { key: 't', code: 'KeyT', metaKey: true }), true);
            assert.equal(dispatchKeydown(mac.canvas, { key: 'A', code: 'KeyA', metaKey: true, shiftKey: true }), true);
            assert.equal(dispatchKeydown(mac.canvas, { key: 'p', code: 'KeyP', metaKey: true }), false);
        } finally {
            Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        }
    } finally {
        bridge.destroy(mac.h);
    }
});

test('keydown defers preventDefault on unconsumed macOS Control chords in active text fields', () => {
    const mountWith = ({ platform, automation = false }) => {
        const { doc, body } = installDom({ platform });
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const events = [];
        let consumeCtrlW = false;
        let h;
        h = bridge.mount(canvas, msg => {
            const ev = JSON.parse(msg);
            events.push(ev);
            if (ev.kind === 'key' && consumeCtrlW && ev.ctrl && (ev.key.toLowerCase() === 'w' || ev.code === 'KeyW')) {
                bridge.syncKey(h, true);
            }
        }, false, false, false, 'data-testid', automation);
        return { doc, canvas, events, h, setConsume(v) { consumeCtrlW = v; } };
    };

    // 1. macOS text proxy: unconsumed non-built-in Ctrl chords stay un-prevented and still forward.
    const mac = mountWith({ platform: 'MacIntel' });
    try {
        bridge.sync(mac.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(mac.h);
        mac.events.length = 0;

        // Stale syncKey(true) before keydown must not leak into an unconsumed chord.
        bridge.syncKey(mac.h, true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        assert.deepEqual(mac.events, [
            { kind: 'key', key: 'w', code: 'KeyW', shift: false, ctrl: true, alt: false, meta: false, repeat: false },
        ]);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'u', code: 'KeyU', ctrlKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'W', code: 'KeyW', ctrlKey: true, shiftKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true, altKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'a', code: 'KeyA', ctrlKey: true, altKey: true }), false);

        // Single-line input shares the same deferred pass-through.
        bridge.sync(mac.h, 'single', 'one two', 0, 7, 7, false, true, 'text', '');
        bridge.activate(mac.h);
        assert.equal(dispatchKeydown(mac.h.input, { key: 'w', code: 'KeyW', ctrlKey: true }), false);

        // 2. Consumed Ctrl+W prevents default synchronously, then resets for the next press.
        bridge.sync(mac.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(mac.h);
        mac.setConsume(true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), true);
        mac.setConsume(false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), false);

        // 3. Built-in macOS control_binding_on chords (held & !SHIFT == CTRL) stay prevented.
        for (const ch of ['a', 'b', 'e', 'f', 'p', 'n', 'd', 'h', 'k']) {
            assert.equal(
                dispatchKeydown(mac.h.textarea, { key: ch, code: `Key${ch.toUpperCase()}`, ctrlKey: true }),
                true,
                `Ctrl+${ch} must stay prevented`,
            );
            assert.equal(
                dispatchKeydown(mac.h.textarea, { key: ch.toUpperCase(), code: `Key${ch.toUpperCase()}`, ctrlKey: true, shiftKey: true }),
                true,
                `Ctrl+Shift+${ch} must stay prevented`,
            );
        }
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'K', code: 'KeyK', ctrlKey: true }), true);
        // Non-ASCII layouts fall back to physical KeyA-KeyZ (matching Rust `web_key`), while ASCII
        // layouts preserve logical `event.key` (e.g. Dvorak/Colemak).
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ф', code: 'KeyA', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ц', code: 'KeyW', ctrlKey: true }), false);
        mac.setConsume(true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'ц', code: 'KeyW', ctrlKey: true }), true);
        mac.setConsume(false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyA', ctrlKey: true }), false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'a', code: 'KeyQ', ctrlKey: true }), true);

        // 4. Editing, delete, function, media, modifier, dead/IME, and Cmd+Ctrl chords stay prevented.
        for (const ev of [
            { key: 'Enter', code: 'Enter', ctrlKey: true },
            { key: 'ArrowUp', code: 'ArrowUp', ctrlKey: true },
            { key: 'ArrowLeft', code: 'ArrowLeft', ctrlKey: true, altKey: true },
            { key: 'Backspace', code: 'Backspace', ctrlKey: true },
            { key: 'Delete', code: 'Delete', ctrlKey: true },
            { key: 'F1', code: 'F1', ctrlKey: true },
            { key: 'MediaPlayPause', code: 'MediaPlayPause', ctrlKey: true },
            { key: 'Control', code: 'ControlLeft', ctrlKey: true },
            { key: 'Dead', code: 'KeyW', ctrlKey: true },
            { key: 'Process', code: 'KeyW', ctrlKey: true },
            { key: 'w', code: 'KeyW', ctrlKey: true, metaKey: true },
        ]) {
            assert.equal(dispatchKeydown(mac.h.textarea, ev), true, `${JSON.stringify(ev)} must stay prevented`);
        }

        // 5. appImeField (El::ime_cursor, !inField), stray proxy, and canvas keep Ctrl+W prevented.
        bridge.sync(mac.h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(mac.h.appIme, true);
        assert.equal(mac.doc.activeElement, mac.h.textarea);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'u', code: 'KeyU', ctrlKey: true }), true);
        bridge.sync(mac.h, '', '', 0, 0, 0, false);
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(mac.canvas, { key: 'w', code: 'KeyW', ctrlKey: true }), true);

        // 6. End-to-end deleteWordBackward after unconsumed Ctrl+W (mid-field, offset 0, secure).
        bridge.sync(mac.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(mac.h);
        mac.events.length = 0;
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        assert.equal(dispatchBeforeInput(mac.h.textarea, { inputType: 'deleteWordBackward' }), false);
        mac.h.textarea.value = 'one ';
        mac.h.textarea.setSelectionRange(4, 4, 'forward');
        mac.h.textarea.dispatchEvent({ type: 'input', inputType: 'deleteWordBackward', isComposing: false });
        assert.deepEqual(mac.events.at(-1), {
            kind: 'edit', key: 'field', base: 0, expected: 'one two', start: 4, end: 7, text: '', anchor: 4, focus: 4,
        });

        bridge.sync(mac.h, 'field', 'one two', 0, 0, 0, false);
        mac.events.length = 0;
        assert.equal(dispatchKeydown(mac.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        assert.equal(dispatchBeforeInput(mac.h.textarea, { inputType: 'deleteWordBackward' }), true);
        assert.deepEqual(mac.events.at(-1), {
            kind: 'key', key: 'Backspace', code: 'Backspace', shift: false, ctrl: false, alt: true, meta: false, repeat: false,
        });

        bridge.sync(mac.h, 'secret', '', 0, 0, 0, true);
        bridge.activate(mac.h);
        mac.events.length = 0;
        assert.equal(dispatchKeydown(mac.h.password, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        assert.equal(dispatchBeforeInput(mac.h.password, { inputType: 'deleteWordBackward' }), true);
        assert.deepEqual(mac.events.at(-1), {
            kind: 'key', key: 'Backspace', code: 'Backspace', shift: false, ctrl: false, alt: true, meta: false, repeat: false,
        });
    } finally {
        bridge.destroy(mac.h);
    }

    // 7. macOS automation mirror textbox (_autoTextbox) defers Ctrl+W identically.
    const auto = mountWith({ platform: 'MacIntel', automation: true });
    try {
        bridge.syncA11y(auto.h, JSON.stringify([{ k: 'textbox', p: 'mirror-1', t: 'Prompt', r: [0, 0, 120, 32] }]));
        const mirrorEl = auto.h.a11y.children.find(el => el._autoTextbox);
        assert.ok(mirrorEl);
        bridge.sync(auto.h, 'mirror-1', 'one two', 0, 7, 7, false);
        bridge.activate(auto.h);
        auto.events.length = 0;
        assert.equal(dispatchKeydown(mirrorEl, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        assert.deepEqual(auto.events, [
            { kind: 'key', key: 'w', code: 'KeyW', shift: false, ctrl: true, alt: false, meta: false, repeat: false },
        ]);
        auto.setConsume(true);
        assert.equal(dispatchKeydown(mirrorEl, { key: 'w', code: 'KeyW', ctrlKey: true }), true);
        auto.setConsume(false);
        assert.equal(dispatchKeydown(mirrorEl, { key: 'f', code: 'KeyF', ctrlKey: true }), true);
    } finally {
        bridge.destroy(auto.h);
    }

    // 8. Non-macOS keeps existing contract (Ctrl+U/B prevented; Ctrl+W is browser shortcut outside PWA).
    const lin = mountWith({ platform: 'Linux x86_64' });
    try {
        bridge.sync(lin.h, 'field', 'hello', 0, 5, 5, false);
        bridge.activate(lin.h);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'u', code: 'KeyU', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'b', code: 'KeyB', ctrlKey: true }), true);
        assert.equal(dispatchKeydown(lin.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), false);
        const origNav = globalThis.navigator;
        Object.defineProperty(globalThis, 'navigator', {
            value: { platform: 'Linux x86_64', standalone: true },
            configurable: true,
        });
        try {
            assert.equal(dispatchKeydown(lin.h.textarea, { key: 'w', code: 'KeyW', ctrlKey: true }), true);
        } finally {
            Object.defineProperty(globalThis, 'navigator', { value: origNav, configurable: true });
        }
    } finally {
        bridge.destroy(lin.h);
    }
});

test('macOS Ctrl+(Shift+)ArrowLeft/Right pass through to focused synced text proxies', () => {
    const mountWith = platform => {
        const { doc, body } = installDom({ platform });
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const events = [];
        const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), false, false, false, 'data-testid', false);
        return { doc, canvas, events, h };
    };
    const chords = [
        { key: 'ArrowLeft', code: 'ArrowLeft', ctrlKey: true },
        { key: 'ArrowRight', code: 'ArrowRight', ctrlKey: true },
        { key: 'ArrowLeft', code: 'ArrowLeft', ctrlKey: true, shiftKey: true },
        { key: 'ArrowRight', code: 'ArrowRight', ctrlKey: true, shiftKey: true },
    ];
    const mac = mountWith('MacIntel');
    try {
        bridge.sync(mac.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(mac.h);
        mac.events.length = 0;
        for (const ev of chords) {
            assert.equal(dispatchKeydown(mac.h.textarea, ev), false, `${JSON.stringify(ev)} must pass through`);
        }
        assert.deepEqual(mac.events, [], 'pass-through chords must not send key events to Rune');

        // Simulated native word-left movement and Shift selection flow back via selectionchange.
        mac.h.textarea.selectionStart = 4;
        mac.h.textarea.selectionEnd = 4;
        mac.h.textarea.selectionDirection = 'forward';
        mac.h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(mac.events.at(-1), {
            kind: 'selection', key: 'field', base: 0, expected: 'one two', anchor: 4, focus: 4,
        });
        mac.h.textarea.selectionStart = 0;
        mac.h.textarea.selectionEnd = 4;
        mac.h.textarea.selectionDirection = 'backward';
        mac.h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(mac.events.at(-1), {
            kind: 'selection', key: 'field', base: 0, expected: 'one two', anchor: 4, focus: 0,
        });

        // Single-line input shares the pass-through.
        bridge.sync(mac.h, 'single', 'one two', 0, 0, 0, false, true, 'text', '');
        bridge.activate(mac.h);
        mac.events.length = 0;
        assert.equal(dispatchKeydown(mac.h.input, chords[1]), false);
        assert.deepEqual(mac.events, []);

        // Clamped, unsynchronized, secure, and appIme proxies keep Rune navigation.
        bridge.sync(mac.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(mac.h);
        mac.h.clamped = true;
        assert.equal(dispatchKeydown(mac.h.textarea, chords[0]), true);
        mac.h.clamped = false;
        mac.h.textarea.value = 'stale';
        assert.equal(dispatchKeydown(mac.h.textarea, chords[0]), true);
        bridge.sync(mac.h, 'secret', '', 0, 0, 0, true);
        bridge.activate(mac.h);
        assert.equal(dispatchKeydown(mac.h.password, chords[0]), true);
        bridge.sync(mac.h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        assert.equal(dispatchKeydown(mac.h.textarea, chords[0]), true);
    } finally {
        bridge.destroy(mac.h);
    }
    const lin = mountWith('Linux x86_64');
    try {
        bridge.sync(lin.h, 'field', 'one two', 0, 7, 7, false);
        bridge.activate(lin.h);
        for (const ev of chords) {
            assert.equal(dispatchKeydown(lin.h.textarea, ev), true);
        }
    } finally {
        bridge.destroy(lin.h);
    }
});

test('focusA11y mounts external canvas-aligned overlay, syncs embedded box & proxy bounds, and integrates print/tab-exit (#7477)', async () => {
    // 1. Embedded island: absolute overlay sibling alongside a11y with immediate + resize box sync.
    {
        const { doc, win, body } = installDom({ platform: 'Linux x86_64' });
        const host = doc.createElement('div');
        const canvas = doc.createElement('canvas');
        canvas.offsetLeft = 24;
        canvas.offsetTop = 40;
        canvas.offsetWidth = 320;
        canvas.offsetHeight = 180;
        host.append(canvas);
        body.append(host);
        const h = bridge.mount(canvas, () => {}, true, false, false, 'data-testid', false, false, true);
        let container = null;
        try {
            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Run', r: [12.34, 28.66, 96, 32] }));
            container = h.focusContainer;
            assert.equal(canvas.children.length, 0, 'embedded canvas must not host fallback focusContainer');
            assert.equal(container.parentElement, host, 'embedded focusContainer mounts in canvas parent');
            assert.equal(container.nextElementSibling, h.a11y, 'embedded focusContainer mounts alongside a11y');
            assert.equal(container.id, `rune-focus-container-${h.instanceId}`);
            assert.ok(
                container.style.cssText.startsWith('position:absolute;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;'),
                `unexpected embedded overlay cssText: ${container.style.cssText}`,
            );
            assert.equal(container.style.left, '24px');
            assert.equal(container.style.top, '40px');
            assert.equal(container.style.width, '320px');
            assert.equal(container.style.height, '180px');
            assert.equal(h.focusRow.style.cssText, 'position:absolute;inset:0;margin:0;padding:0;border:0;pointer-events:none;');

            const active = h.focusProxies[h.focusTurn];
            const inactive = h.focusProxies[h.focusTurn ^ 1];
            assert.equal(
                active.style.cssText,
                'position:absolute;left:12.3px;top:28.7px;width:96px;height:32px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;',
            );
            assert.equal(
                inactive.style.cssText,
                'position:absolute;left:0;top:0;width:0;height:0;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;',
            );

            // Window resize keeps embedded focusContainer aligned with canvas box.
            canvas.offsetLeft = 10;
            canvas.offsetTop = 16;
            canvas.offsetWidth = 400;
            canvas.offsetHeight = 220;
            win.dispatchEvent({ type: 'resize' });
            assert.equal(container.style.left, '10px');
            assert.equal(container.style.top, '16px');
            assert.equal(container.style.width, '400px');
            assert.equal(container.style.height, '220px');

            // Missing f.r defaults active proxy rect to 0x0 at origin.
            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Fallback' }));
            assert.equal(
                h.focusProxies[h.focusTurn].style.cssText,
                'position:absolute;left:0px;top:0px;width:0px;height:0px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;',
            );

            // preserveHostFocus: focusContainer descendants count as bridge-owned (never recorded
            // as priorHostFocus), and Tab exit suspends focusContainer inert until the next tick.
            canvas.dispatchEvent({ type: 'focus', relatedTarget: h.focusProxies[h.focusTurn] });
            assert.equal(h.priorHostFocus, null, 'focusContainer proxy is bridge-owned, not host focus');
            bridge.syncRuneFocus(h, true);
            bridge.syncKey(h, false);
            bridge.syncTabExit(h);
            bridge.syncRuneFocus(h, false);
            canvas.dispatchEvent({
                type: 'keydown',
                key: 'Tab',
                code: 'Tab',
                shiftKey: false,
                defaultPrevented: false,
                preventDefault() { this.defaultPrevented = true; },
            });
            assert.equal(container.inert, true, 'tab-exit suspends focusContainer subtree');
            await new Promise(resolve => setTimeout(resolve, 10));
            assert.equal(container.inert, false, 'tab-exit restores focusContainer inert state');
        } finally {
            bridge.destroy(h);
        }
        assert.ok(!host.children.includes(container), 'destroy removes embedded focusContainer');
    }

    // 2. Full-window app: fixed overlay on body + @media print selector includes focusContainer.
    {
        const { doc, body, canvas, h } = setup({ embedded: false, page: false });
        try {
            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Play', r: [4, 8, 64, 24] }));
            assert.equal(canvas.children.length, 0);
            assert.equal(h.focusContainer.parentElement, body);
            assert.equal(
                h.focusContainer.style.cssText,
                'position:fixed;inset:0;overflow:hidden;overflow:clip;pointer-events:none;z-index:1;color:transparent;forced-color-adjust:none;',
            );
            const printStyle = doc.head.children.find(n => n.tagName === 'STYLE' && String(n.textContent).includes('@media print'));
            assert.ok(printStyle, 'full-window mode installs @media print style');
            assert.ok(
                printStyle.textContent.includes('[data-rune-focus-container]'),
                `print style must scale focusContainer: ${printStyle.textContent}`,
            );
        } finally {
            bridge.destroy(h);
        }
    }
});

test('focusA11y enforces WAI-ARIA 1.2 single-owner aria-owns while preserving host canvas tokens (#7477)', () => {
    const { canvas, h } = setup();
    canvas.setAttribute('aria-owns', 'host-drawer host-tooltip');
    try {
        // 1. Canvas-focused control: canvas adds focusContainer id while keeping host tokens; fields own nothing.
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 20, 80, 32] }));
        const cid = h.focusContainer.id;
        let active = h.focusProxies[h.focusTurn];
        assert.equal(canvas.getAttribute('aria-owns'), `host-drawer host-tooltip ${cid}`);
        assert.equal(canvas.getAttribute('aria-activedescendant'), active.id);
        assert.equal(h.textarea.getAttribute('aria-owns'), null);
        assert.equal(h.textarea.getAttribute('aria-activedescendant'), null);
        assert.equal(h.input.getAttribute('aria-owns'), null);
        assert.equal(h.input.getAttribute('aria-activedescendant'), null);

        // 2. Named non-editable tree/grid (f.f present, f.te absent): stays owned by canvas, NOT inert textarea,
        //    and never leaks the tree's label onto the hidden textarea.
        bridge.focusA11y(h, JSON.stringify({ id: 'tree-1', o: 'treeitem', t: 'src', co: 'tree', f: 'Workspace Files', r: [10, 40, 180, 24] }));
        active = h.focusProxies[h.focusTurn];
        assert.equal(canvas.getAttribute('aria-owns'), `host-drawer host-tooltip ${cid}`);
        assert.equal(canvas.getAttribute('aria-activedescendant'), active.id);
        assert.equal(h.textarea.getAttribute('aria-owns'), null);
        assert.equal(h.textarea.getAttribute('aria-activedescendant'), null);
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input', 'non-editable tree must not label hidden textarea');
        assert.equal(h.input.getAttribute('aria-owns'), null);
        assert.equal(h.input.getAttribute('aria-activedescendant'), null);

        // 3. Labeled editable field labels textarea, then moving to an unlabeled editable combobox/field
        //    (f.te: true, f.f empty) resets textarea aria-label to the default 'Text input' and keeps ownership on textarea.
        bridge.focusA11y(h, JSON.stringify({ id: 'opt-0', o: 'option', t: 'Prior', f: 'Prior Filter', te: true, r: [10, 50, 200, 28] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Prior Filter');
        bridge.focusA11y(h, JSON.stringify({ id: 'opt-1', o: 'option', t: 'Apple', f: '', te: true, r: [10, 56, 200, 28] }));
        active = h.focusProxies[h.focusTurn];
        assert.equal(canvas.getAttribute('aria-owns'), 'host-drawer host-tooltip');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), cid);
        assert.equal(h.textarea.getAttribute('aria-activedescendant'), active.id);
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input', 'unlabeled editable field resets stale textarea label');
        assert.equal(h.input.getAttribute('aria-owns'), null);
        assert.equal(h.input.getAttribute('aria-activedescendant'), null);

        // 4. Switching active editable field to <input> transfers single ownership from textarea to input.
        h.field = h.input;
        bridge.focusA11y(h, JSON.stringify({ id: 'opt-2', o: 'option', t: 'Banana', f: 'Search fruit', te: true, r: [10, 84, 200, 28] }));
        active = h.focusProxies[h.focusTurn];
        assert.equal(canvas.getAttribute('aria-owns'), 'host-drawer host-tooltip');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), null);
        assert.equal(h.textarea.getAttribute('aria-activedescendant'), null);
        assert.equal(h.input.getAttribute('aria-owns'), cid);
        assert.equal(h.input.getAttribute('aria-activedescendant'), active.id);

        // 4. Plain textbox clears ownership and aria-activedescendant across all bridge elements.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Notes', r: [10, 10, 200, 32] }));
        assert.equal(canvas.getAttribute('aria-owns'), 'host-drawer host-tooltip');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), null);
        assert.equal(h.textarea.getAttribute('aria-activedescendant'), null);
        assert.equal(h.input.getAttribute('aria-owns'), null);
        assert.equal(h.input.getAttribute('aria-activedescendant'), null);

        // 5. Return to canvas control, then blur clears ownership while keeping host tokens.
        h.field = h.textarea;
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 20, 80, 32] }));
        assert.equal(canvas.getAttribute('aria-owns'), `host-drawer host-tooltip ${cid}`);
        bridge.focusA11y(h, '');
        assert.equal(canvas.getAttribute('aria-owns'), 'host-drawer host-tooltip');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), null);
        assert.equal(h.input.getAttribute('aria-owns'), null);

        // 6. Re-focus before destroy: destroy strips only focusContainer id and preserves host tokens.
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 20, 80, 32] }));
        assert.equal(canvas.getAttribute('aria-owns'), `host-drawer host-tooltip ${cid}`);
    } finally {
        bridge.destroy(h);
    }
    assert.equal(canvas.getAttribute('aria-owns'), 'host-drawer host-tooltip', 'destroy preserves host canvas aria-owns');
    assert.equal(canvas.getAttribute('aria-activedescendant'), null);
    assert.equal(h.textarea.getAttribute('aria-owns'), null);
    assert.equal(h.input.getAttribute('aria-owns'), null);
});

test('focusA11y updates geometry-only moves in place without flipping focusTurn or rewriting aria-activedescendant (#7477)', () => {
    const { canvas, h } = setup();
    try {
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 20, 80, 32] }));
        const turn0 = h.focusTurn;
        const proxy0 = h.focusProxies[turn0];
        assert.equal(canvas.getAttribute('aria-activedescendant'), proxy0.id);

        let adWrites = 0;
        const origSetAttr = canvas.setAttribute.bind(canvas);
        canvas.setAttribute = (name, value) => {
            if (name === 'aria-activedescendant') adWrites++;
            return origSetAttr(name, value);
        };

        // Geometry-only scroll / live_offset updates: same semantic signature, only f.r changes.
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 52.4, 80, 32] }));
        assert.equal(h.focusTurn, turn0, 'geometry-only update must not flip focusTurn');
        assert.equal(adWrites, 0, 'geometry-only update must not rewrite aria-activedescendant');
        assert.equal(
            proxy0.style.cssText,
            'position:absolute;left:10px;top:52.4px;width:80px;height:32px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;',
        );

        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [15.06, 88, 92.5, 36] }));
        assert.equal(h.focusTurn, turn0);
        assert.equal(adWrites, 0);
        assert.equal(
            proxy0.style.cssText,
            'position:absolute;left:15.1px;top:88px;width:92.5px;height:36px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;',
        );

        // Semantic change (label changes) flips focusTurn and updates aria-activedescendant.
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Saved', r: [15.06, 88, 92.5, 36] }));
        assert.equal(h.focusTurn, turn0 ^ 1, 'semantic change must flip focusTurn');
        assert.equal(adWrites, 1, 'semantic change must update aria-activedescendant');
        const proxy1 = h.focusProxies[h.focusTurn];
        assert.equal(canvas.getAttribute('aria-activedescendant'), proxy1.id);
        assert.equal(proxy1.getAttribute('aria-label'), 'Saved');
        assert.equal(
            proxy1.style.cssText,
            'position:absolute;left:15.1px;top:88px;width:92.5px;height:36px;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;color:transparent;',
        );
        assert.equal(proxy0.getAttribute('aria-hidden'), 'true');
        assert.equal(
            proxy0.style.cssText,
            'position:absolute;left:0;top:0;width:0;height:0;margin:0;padding:0;border:0;overflow:hidden;pointer-events:none;',
        );

        // Two distinct controls with identical role, label, and state but different target id MUST flip
        // focusTurn and update aria-activedescendant (without leaking f.id onto the proxy DOM id).
        bridge.focusA11y(h, JSON.stringify({ id: '41', o: 'button', t: 'Delete', r: [10, 120, 80, 32] }));
        const deleteTurn0 = h.focusTurn;
        const deleteProxy0 = h.focusProxies[deleteTurn0];
        assert.equal(deleteProxy0.id, `rune-focus-${h.instanceId}-${deleteTurn0}`, 'proxy DOM id stays bridge-owned');
        const writesBeforeSecondDelete = adWrites;

        // Same id moving in geometry stays in place without flipping.
        bridge.focusA11y(h, JSON.stringify({ id: '41', o: 'button', t: 'Delete', r: [10, 140, 80, 32] }));
        assert.equal(h.focusTurn, deleteTurn0, 'same target id geometry move keeps focusTurn stable');
        assert.equal(adWrites, writesBeforeSecondDelete);

        // Moving focus to a second identical "Delete" button with id '42' flips focusTurn.
        bridge.focusA11y(h, JSON.stringify({ id: '42', o: 'button', t: 'Delete', r: [10, 180, 80, 32] }));
        assert.equal(h.focusTurn, deleteTurn0 ^ 1, 'distinct target id with identical label must flip focusTurn');
        assert.equal(adWrites, writesBeforeSecondDelete + 1, 'distinct target id must update aria-activedescendant');
        const deleteProxy1 = h.focusProxies[h.focusTurn];
        assert.equal(deleteProxy1.id, `rune-focus-${h.instanceId}-${h.focusTurn}`);
        assert.equal(canvas.getAttribute('aria-activedescendant'), deleteProxy1.id);

        // Clearing focus resets focusActive so re-focusing the same item re-activates aria-activedescendant.
        const writesBeforeClear = adWrites;
        bridge.focusA11y(h, '');
        assert.equal(canvas.getAttribute('aria-activedescendant'), null);
        bridge.focusA11y(h, JSON.stringify({ id: '42', o: 'button', t: 'Delete', r: [10, 180, 80, 32] }));
        assert.equal(adWrites, writesBeforeClear + 1, 're-focusing after blur must re-activate aria-activedescendant');
        assert.equal(canvas.getAttribute('aria-activedescendant'), h.focusProxies[h.focusTurn].id);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y allows click on aria-disabled mirror button only when dp is true and never on custom actions', () => {
    const { events, h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/upgrade', r: [0, 0, 120, 32], t: 'Upgrade', dis: true, dp: true },
            { k: 'button', p: '#0/locked', r: [0, 36, 120, 32], t: 'Locked', dis: true },
            { k: 'button', p: '#0/custom', r: [0, 72, 120, 32], t: 'Extra', ca: 'extra', dis: true, dp: true },
        ]));

        const upgrade = h.a11yNodes.get('button:#0/upgrade');
        const locked = h.a11yNodes.get('button:#0/locked');
        const custom = h.a11yNodes.get('button:#0/custom\x1fextra');

        assert.equal(upgrade.getAttribute('aria-disabled'), 'true');
        assert.equal(locked.getAttribute('aria-disabled'), 'true');
        assert.equal(custom.getAttribute('aria-disabled'), 'true');

        events.length = 0;
        upgrade.dispatchEvent({ type: 'click', preventDefault() {} });
        assert.deepEqual(events, [{ kind: 'a11y_press', path: '#0/upgrade' }]);

        events.length = 0;
        locked.dispatchEvent({ type: 'click', preventDefault() {} });
        custom.dispatchEvent({ type: 'click', preventDefault() {} });
        assert.deepEqual(events, [], 'non-pressable aria-disabled and custom-action buttons must not fire');

        // Clearing dp in-place immediately blocks clicks again while keeping aria-disabled="true".
        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/upgrade', r: [0, 0, 120, 32], t: 'Upgrade', dis: true },
        ]));
        assert.equal(h.a11yNodes.get('button:#0/upgrade'), upgrade);
        assert.equal(upgrade.getAttribute('aria-disabled'), 'true');
        events.length = 0;
        upgrade.dispatchEvent({ type: 'click', preventDefault() {} });
        assert.deepEqual(events, [], 'clearing dp must stop firing a11y_press');
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y patch.fl and focusA11y f.fl localize hidden input fallback labels and reset to English (#8019)', () => {
    const { h } = setup();
    try {
        // Initial mount defaults stay English.
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.input.getAttribute('aria-label'), 'Text input');
        assert.equal(h.password.getAttribute('aria-label'), 'Password input');

        // 1. Patch fl updates all three idle hidden inputs to German.
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Texteingabe', 'Passworteingabe'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');

        // 2. Explicit field label is preserved when patch.fl updates fallback labels.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Suchfeld', r: [0, 0, 180, 28] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Suchfeld');
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Eingabefeld', 'Kennwortfeld'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Suchfeld', 'explicit field label must not be clobbered');
        assert.equal(h.input.getAttribute('aria-label'), 'Eingabefeld');
        assert.equal(h.password.getAttribute('aria-label'), 'Kennwortfeld');

        // 3. focusA11y with f.fl applies German defaults immediately (deferred-patch race) for
        //    unlabeled <textarea>, <input>, <input type="password">, active_descendant, and blur.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: '', fl: ['Texteingabe', 'Passworteingabe'], r: [0, 0, 180, 28] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');

        h.field = h.input;
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: '', fl: ['Texteingabe', 'Passworteingabe'], r: [0, 32, 180, 28] }));
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');

        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: '', sec: true, fl: ['Texteingabe', 'Passworteingabe'], r: [0, 64, 180, 28] }));
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');

        // active_descendant on unlabeled editable field falls back to localized textInputLabel;
        // labeled editable field keeps f.f.
        h.field = h.textarea;
        bridge.focusA11y(h, JSON.stringify({ id: 'opt-0', o: 'option', t: 'Apfel', f: '', te: true, fl: ['Texteingabe', 'Passworteingabe'], r: [0, 96, 180, 24] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');

        bridge.focusA11y(h, JSON.stringify({ id: 'opt-1', o: 'option', t: 'Birne', f: 'Suchfeld', te: true, fl: ['Texteingabe', 'Passworteingabe'], r: [0, 120, 180, 24] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Suchfeld');

        // Blur restores localized defaults on all three hidden inputs.
        bridge.focusA11y(h, '');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');

        // 4. Reset back to English via focusA11y and syncA11y restores default names cleanly.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: '', fl: ['Text input', 'Password input'], r: [0, 0, 180, 28] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.input.getAttribute('aria-label'), 'Text input');
        assert.equal(h.password.getAttribute('aria-label'), 'Password input');

        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Texteingabe', 'Passworteingabe'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Texteingabe');
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Text input', 'Password input'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.input.getAttribute('aria-label'), 'Text input');
        assert.equal(h.password.getAttribute('aria-label'), 'Password input');

        // 5. Explicit field label equal to the old fallback ("Text input" / "Password input")
        //    must survive a locale switch to German without being overwritten.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Text input', r: [0, 0, 180, 28] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Texteingabe', 'Passworteingabe'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input', 'explicit "Text input" label must survive locale switch');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');

        // Same for explicit "Passworteingabe" on password field when switching back to English.
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Passworteingabe', sec: true, r: [0, 64, 180, 28] }));
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Text input', 'Password input'] }));
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe', 'explicit password label equal to previous fallback must survive locale switch');
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.input.getAttribute('aria-label'), 'Text input');

        // Same for active_descendant host whose explicit f.f equals the old fallback.
        bridge.focusA11y(h, JSON.stringify({ id: 'opt-2', o: 'option', t: 'Kirsche', f: 'Text input', te: true, r: [0, 120, 180, 24] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        bridge.syncA11y(h, JSON.stringify({ p: 1, fl: ['Texteingabe', 'Passworteingabe'] }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input', 'explicit active_descendant host label equal to old fallback must survive locale switch');
        assert.equal(h.input.getAttribute('aria-label'), 'Texteingabe');
        assert.equal(h.password.getAttribute('aria-label'), 'Passworteingabe');
    } finally {
        bridge.destroy(h);
    }
});

test('touch telemetry normalizes negative iOS pointerId, handles iOS 18.2 zeroed coalesced samples, and keeps outer non-positive timeStamp as NaN', () => {
    const { win, canvas, h } = setup();
    const origPerf = globalThis.performance;
    let perfNow = 1000;
    Object.defineProperty(globalThis, 'performance', { value: { now: () => perfNow }, configurable: true });
    const out = new Float64Array(10);
    const rawNeg = -1680392814;
    const normNeg = rawNeg >>> 0; // 2614574482
    const PHASE_DOWN = 1;
    const PHASE_MOVE = 2;
    const PHASE_UP = 3;
    try {
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: rawNeg, pressure: 0.5, timeStamp: 200 });
        win.dispatchEvent({
            type: 'pointermove',
            target: canvas,
            pointerType: 'touch',
            pointerId: rawNeg,
            button: -1,
            timeStamp: 230,
            getCoalescedEvents: () => [
                { pointerId: 0, timeStamp: 0, pressure: 0.6 },
                { pointerId: 0, timeStamp: 215, pressure: 0.7 },
                { pointerId: rawNeg, timeStamp: -1, pressure: 0.8 },
            ],
        });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: rawNeg, timeStamp: 260 });

        assert.equal(bridge.takeTouchTelemetry(h, normNeg, out, PHASE_DOWN), 200);
        assert.equal(out[1], normNeg);
        assert.equal(bridge.takeTouchTelemetry(h, normNeg, out, PHASE_MOVE), 230, 'coalesced timeStamp === 0 falls back to outer');
        assert.equal(out[1], normNeg, 'coalesced pointerId === 0 falls back to outer');
        assert.equal(out[2], 0.6);
        assert.equal(bridge.takeTouchTelemetry(h, rawNeg, out, PHASE_MOVE), 215, 'raw signed lookup matches and keeps positive coalesced timeStamp');
        assert.equal(out[1], normNeg);
        assert.equal(out[2], 0.7);
        assert.equal(bridge.takeTouchTelemetry(h, normNeg, out, PHASE_MOVE), 230, 'coalesced negative timeStamp falls back to outer');
        assert.equal(out[1], normNeg);
        assert.equal(bridge.takeTouchTelemetry(h, normNeg, out, PHASE_UP), 260);
        assert.equal(out[1], normNeg);
        assert.ok(Number.isNaN(bridge.takeTouchTelemetry(h, normNeg, out, PHASE_UP)));

        // Outer events with timeStamp 0 or negative still yield NaN.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: rawNeg, timeStamp: 0 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: rawNeg, timeStamp: -5 });
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, normNeg)));
        assert.ok(Number.isNaN(bridge.takeTouchTimestamp(h, normNeg)));
    } finally {
        Object.defineProperty(globalThis, 'performance', { value: origPerf, configurable: true });
        bridge.destroy(h);
    }
});

test('document contextmenu normalizes negative active pointerId while keeping sentinel -1 fallback unless -1 is active', () => {
    const { doc, win, canvas, events, h } = setup();
    const rawNeg = -1680392814;
    const normNeg = rawNeg >>> 0;
    const normMinusOne = (-1) >>> 0;
    try {
        // 1. Active positive touch 11: legacy sentinel pointerId -1 or 0 falls back to 11.
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: 11, timeStamp: 100 });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: -1, button: -1, preventDefault() {} });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: 0, button: -1, preventDefault() {} });
        assert.deepEqual(events, [{ kind: 'touch_hold', id: 11 }, { kind: 'touch_hold', id: 11 }]);

        // 2. When -1 itself is an active second touch, pointerId -1 emits (-1 >>> 0).
        events.length = 0;
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: -1, timeStamp: 110 });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: -1, button: -1, preventDefault() {} });
        assert.deepEqual(events, [{ kind: 'touch_hold', id: normMinusOne }]);
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: -1, timeStamp: 120 });
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: 11, timeStamp: 130 });

        // 3. Active negative touch (-1680392814): emits normalized u32 for both matching and sentinel contextmenu, and clears on pointerup.
        events.length = 0;
        win.dispatchEvent({ type: 'pointerdown', target: canvas, pointerType: 'touch', pointerId: rawNeg, timeStamp: 200 });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: rawNeg, button: -1, preventDefault() {} });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: -1, button: -1, preventDefault() {} });
        assert.deepEqual(events, [{ kind: 'touch_hold', id: normNeg }, { kind: 'touch_hold', id: normNeg }]);

        events.length = 0;
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'touch', pointerId: rawNeg, timeStamp: 300 });
        doc.dispatchEvent({ type: 'contextmenu', target: canvas, pointerType: 'touch', pointerId: rawNeg, button: -1, preventDefault() {} });
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
    }
});

test('forwardPointerToCanvas preserves src.timeStamp when forwarding touches from a11y links', () => {
    const { canvas, h } = setup();
    const origPE = globalThis.PointerEvent;
    const forwarded = [];
    canvas.addEventListener('pointerdown', e => forwarded.push(e));
    canvas.addEventListener('pointerup', e => forwarded.push(e));
    class StubPointerEvent {
        constructor(type, init) {
            Object.assign(this, { type, defaultPrevented: false }, init);
        }
        get timeStamp() { return 99999; }
        preventDefault() { this.defaultPrevented = true; }
    }
    Object.defineProperty(globalThis, 'PointerEvent', { value: StubPointerEvent, configurable: true, writable: true });
    try {
        bridge.syncA11y(h, JSON.stringify([{
            k: 'text', p: '#0/docs', r: [20, 20, 120, 30], t: 'Docs',
            u: [{ t: 'Docs', h: 'https://example.com', p: '#0/docs', i: 0 }],
        }]));
        const link = h.a11y.querySelectorAll('a[href]')[0];
        h.a11y.dispatchEvent({
            type: 'pointerdown',
            target: link,
            pointerType: 'touch',
            pointerId: -1680392814,
            clientX: 40,
            clientY: 30,
            timeStamp: 1234.5,
            preventDefault() {},
        });
        h.a11y.dispatchEvent({
            type: 'pointerup',
            target: link,
            pointerType: 'touch',
            pointerId: -1680392814,
            clientX: 40,
            clientY: 30,
            timeStamp: 1289.25,
            preventDefault() {},
        });
        assert.equal(forwarded.length, 2);
        assert.equal(forwarded[0].timeStamp, 1234.5);
        assert.equal(forwarded[0].pointerId, -1680392814);
        assert.equal(forwarded[1].timeStamp, 1289.25);
    } finally {
        if (origPE === undefined) delete globalThis.PointerEvent;
        else Object.defineProperty(globalThis, 'PointerEvent', { value: origPE, configurable: true, writable: true });
        bridge.destroy(h);
    }
});

test('sync wires autocapitalize and autocorrect overrides, preserves defaults, and clamps secure fields', () => {
    const { h } = setup();
    try {
        // Empty overrides preserve InputMode::Text defaults on <textarea>.
        bridge.sync(h, 'plain', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, '', '', '');
        assert.equal(h.field, h.textarea);
        assert.equal(h.textarea.getAttribute('autocapitalize'), 'sentences');
        assert.equal(h.textarea.getAttribute('autocorrect'), 'on');
        assert.equal(h.textarea.spellcheck, true);

        // Explicit autocapitalize overrides keep autocorrect heuristic intact when empty.
        for (const mode of ['none', 'words', 'sentences', 'characters']) {
            bridge.sync(h, 'plain', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, '', mode, '');
            assert.equal(h.textarea.getAttribute('autocapitalize'), mode);
            assert.equal(h.textarea.getAttribute('autocorrect'), 'on');
            assert.equal(h.textarea.spellcheck, true);
        }

        // Explicit autocorrect="off" disables autocorrect and spellcheck without changing autocapitalize heuristic.
        bridge.sync(h, 'plain', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, '', '', 'off');
        assert.equal(h.textarea.getAttribute('autocapitalize'), 'sentences');
        assert.equal(h.textarea.getAttribute('autocorrect'), 'off');
        assert.equal(h.textarea.spellcheck, false);

        // Explicit overrides on single-line semantic <input> override email/search heuristics.
        bridge.sync(h, 'email', '', 0, 0, 0, false, true, 'email', 'email', '', false, '', '', '', false, '', 'words', 'on');
        assert.equal(h.field, h.input);
        assert.equal(h.input.getAttribute('autocapitalize'), 'words');
        assert.equal(h.input.getAttribute('autocorrect'), 'on');
        assert.equal(h.input.spellcheck, true);

        // Clearing overrides restores email heuristics.
        bridge.sync(h, 'email', '', 0, 0, 0, false, true, 'email', 'email', '', false, '', '', '', false, '', '', '');
        assert.equal(h.input.getAttribute('autocapitalize'), 'none');
        assert.equal(h.input.getAttribute('autocorrect'), 'off');
        assert.equal(h.input.spellcheck, false);

        // Secure password fields stay clamped regardless of explicit overrides.
        bridge.sync(h, 'pw', '', 0, 0, 0, true, true, 'text', 'current-password', '', false, '', '', '', false, '', 'characters', 'on');
        assert.equal(h.field, h.password);
        assert.equal(h.password.getAttribute('autocapitalize'), 'off');
        assert.equal(h.password.getAttribute('autocorrect'), 'off');
        assert.equal(h.password.spellcheck, false);
    } finally {
        bridge.destroy(h);
    }
});

test('sync keeps type="url" unless non-secure explicit overrides enable autocapitalize or autocorrect', () => {
    const { h } = setup();
    try {
        // Default URL input keeps type="url" and inputMode="url".
        bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', '', '');
        assert.equal(h.field, h.input);
        assert.equal(h.input.type, 'url');
        assert.equal(h.input.inputMode, 'url');
        assert.equal(h.input.getAttribute('autocapitalize'), 'none');
        assert.equal(h.input.getAttribute('autocorrect'), 'off');
        assert.equal(h.input.spellcheck, false);

        // Disabling overrides keep type="url".
        for (const [cap, corr] of [['none', ''], ['off', ''], ['', 'off'], ['none', 'off'], ['off', 'off']]) {
            bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', cap, corr);
            assert.equal(h.input.type, 'url', `expected type="url" for cap=${cap}, corr=${corr}`);
            assert.equal(h.input.inputMode, 'url');
        }

        // Enabling autocapitalize switches to type="text" while preserving inputMode="url".
        for (const cap of ['sentences', 'words', 'characters']) {
            bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', cap, '');
            assert.equal(h.input.type, 'text', `expected type="text" for cap=${cap}`);
            assert.equal(h.input.inputMode, 'url');
            assert.equal(h.input.getAttribute('autocapitalize'), cap);
            assert.equal(h.input.getAttribute('autocorrect'), 'off');
            assert.equal(h.input.spellcheck, false);
        }

        // Enabling autocorrect switches to type="text" while preserving inputMode="url".
        for (const cap of ['', 'none']) {
            bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', cap, 'on');
            assert.equal(h.input.type, 'text', `expected type="text" for cap=${cap}, corr=on`);
            assert.equal(h.input.inputMode, 'url');
            assert.equal(h.input.getAttribute('autocapitalize'), 'none');
            assert.equal(h.input.getAttribute('autocorrect'), 'on');
            assert.equal(h.input.spellcheck, true);
        }

        // Autofill-only URL keeps type="url" when unset and preserves inputMode="url" on fallback.
        bridge.sync(h, 'site-af', '', 0, 0, 0, false, true, 'text', 'url', '', false, '', '', '', false, '', '', '');
        assert.equal(h.input.type, 'url');
        bridge.sync(h, 'site-af', '', 0, 0, 0, false, true, 'text', 'url', '', false, '', '', '', false, '', 'words', '');
        assert.equal(h.input.type, 'text');
        assert.equal(h.input.inputMode, 'url');
        assert.equal(h.input.getAttribute('autocapitalize'), 'words');

        // Clearing overrides restores type="url".
        bridge.sync(h, 'site', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', '', '');
        assert.equal(h.input.type, 'url');
        assert.equal(h.input.inputMode, 'url');

        // Secure URL input remains password-typed and clamped despite enabling overrides.
        bridge.sync(h, 'pw-url', '', 0, 0, 0, true, true, 'url', 'current-password', '', false, '', '', '', false, '', 'words', 'on');
        assert.equal(h.field, h.password);
        assert.equal(h.password.type, 'password');
        assert.equal(h.password.getAttribute('autocapitalize'), 'off');
        assert.equal(h.password.getAttribute('autocorrect'), 'off');
        assert.equal(h.password.spellcheck, false);
    } finally {
        bridge.destroy(h);
    }
});

test('automation textboxes apply autocapitalize, autocorrect, and secure clamping on sync and a11y handoff', () => {
    const ctx = setup();
    const hAuto = bridge.mount(ctx.canvas, () => {}, false, false, false, 'data-testid', true);
    try {
        // 1. Direct sync on existing automation mirror textboxes.
        bridge.syncA11y(hAuto, JSON.stringify([
            { k: 'textbox', g: 'textarea', p: '#0/note', r: [0, 0, 240, 60], o: 'textbox', t: 'Note', v: '', ml: true },
            { k: 'textbox', g: 'input', p: '#0/url', r: [0, 70, 240, 32], o: 'textbox', t: 'Website', v: '' },
            { k: 'textbox', g: 'input', p: '#0/pw', r: [0, 110, 240, 32], o: 'textbox', t: 'Password', sec: true },
        ]));
        const noteEl = hAuto.a11yByPath.get('#0/note');
        const urlEl = hAuto.a11yByPath.get('#0/url');
        const pwEl = hAuto.a11yByPath.get('#0/pw');

        bridge.sync(hAuto, '#0/note', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, 'send', 'characters', 'off');
        assert.equal(noteEl.getAttribute('autocapitalize'), 'characters');
        assert.equal(noteEl.getAttribute('autocorrect'), 'off');
        assert.equal(noteEl.spellcheck, false);
        assert.equal(noteEl.getAttribute('enterkeyhint'), 'send');

        bridge.sync(hAuto, '#0/url', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', 'words', 'on');
        assert.equal(urlEl.type, 'text');
        assert.equal(urlEl.inputMode, 'url');
        assert.equal(urlEl.getAttribute('autocapitalize'), 'words');
        assert.equal(urlEl.getAttribute('autocorrect'), 'on');
        assert.equal(urlEl.spellcheck, true);

        bridge.sync(hAuto, '#0/url', '', 0, 0, 0, false, true, 'url', 'url', '', false, '', '', '', false, '', '', '');
        assert.equal(urlEl.type, 'url');
        assert.equal(urlEl.inputMode, 'url');
        assert.equal(urlEl.getAttribute('autocapitalize'), 'none');
        assert.equal(urlEl.getAttribute('autocorrect'), 'off');
        assert.equal(urlEl.spellcheck, false);

        bridge.sync(hAuto, '#0/pw', '', 0, 0, 0, true, true, 'text', 'current-password', '', false, '', '', '', false, 'done', 'characters', 'on');
        assert.equal(pwEl.type, 'password');
        assert.equal(pwEl.getAttribute('autocapitalize'), 'off');
        assert.equal(pwEl.getAttribute('autocorrect'), 'off');
        assert.equal(pwEl.spellcheck, false);
        assert.equal(pwEl.getAttribute('enterkeyhint'), 'done');

        // 2. Accessibility handoff when sync runs before the automation textbox mounts.
        bridge.sync(hAuto, '#0/late-url', '', 0, 0, 0, false, true, 'text', 'url', '', false, '', '', '', false, 'go', 'words', 'on');
        bridge.syncA11y(hAuto, JSON.stringify([
            { k: 'textbox', g: 'input', p: '#0/late-url', r: [0, 0, 240, 32], o: 'textbox', t: 'Late URL', v: '' },
        ]));
        const lateUrl = hAuto.a11yByPath.get('#0/late-url');
        assert.equal(lateUrl.type, 'text');
        assert.equal(lateUrl.inputMode, 'url');
        assert.equal(lateUrl.getAttribute('autocapitalize'), 'words');
        assert.equal(lateUrl.getAttribute('autocorrect'), 'on');
        assert.equal(lateUrl.spellcheck, true);
        assert.equal(lateUrl.getAttribute('enterkeyhint'), 'go');

        // 3. Incremental a11y patch handoff clamps secure automation textboxes too.
        bridge.sync(hAuto, '#0/late-pw', '', 0, 0, 0, true, true, 'text', 'new-password', '', false, '', '', '', false, 'done', 'characters', 'on');
        bridge.syncA11y(hAuto, JSON.stringify({
            p: 1,
            u: [{ k: 'textbox', g: 'input', p: '#0/late-pw', r: [0, 40, 240, 32], o: 'textbox', t: 'Late PW', sec: true }],
        }));
        const latePw = hAuto.a11yByPath.get('#0/late-pw');
        assert.equal(latePw.type, 'password');
        assert.equal(latePw.getAttribute('autocapitalize'), 'off');
        assert.equal(latePw.getAttribute('autocorrect'), 'off');
        assert.equal(latePw.spellcheck, false);
        assert.equal(latePw.getAttribute('enterkeyhint'), 'done');
    } finally {
        bridge.destroy(hAuto);
        bridge.destroy(ctx.h);
    }
});
test('syncA11y applies item.lg (including empty reset) and wraps span_lang runs', () => {
    const { h } = setup({ page: true });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'section', p: '0/jp', r: [0, 0, 200, 40], t: 'JP', lg: 'ja' },
            { k: 'text', p: '0/jp/reset', r: [0, 0, 100, 20], t: 'Reset', a: 0, lg: '' },
            { k: 'text', p: '0/mixed', r: [0, 40, 200, 20], u: [
                { t: 'Hi ' },
                { t: 'monde', lg: 'fr' },
                { t: 'link', h: 'https://example.com', p: '0/mixed', i: 0, lg: 'ja' },
            ] },
        ]));
        const jp = h.a11yByPath.get('0/jp');
        const reset = h.a11yByPath.get('0/jp/reset');
        const mixed = h.a11yByPath.get('0/mixed');
        assert.equal(jp.getAttribute('lang'), 'ja');
        assert.equal(reset.getAttribute('lang'), '');
        assert.equal(mixed.children.length, 3);
        assert.equal(mixed.children[0].tagName, '#TEXT');
        assert.equal(mixed.children[0].textContent, 'Hi ');
        assert.equal(mixed.children[1].tagName, 'SPAN');
        assert.equal(mixed.children[1].getAttribute('lang'), 'fr');
        assert.equal(mixed.children[1].textContent, 'monde');
        assert.equal(mixed.children[2].tagName, 'A');
        assert.equal(mixed.children[2].getAttribute('lang'), 'ja');
        assert.equal(mixed.children[2].textContent, 'link');

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'text', p: '0/jp/reset', r: [0, 0, 100, 20], t: 'Reset' }],
        }));
        assert.equal(reset.getAttribute('lang'), null);
    } finally {
        bridge.destroy(h);
    }
});
test('syncA11y wraps marked runs in transparent <mark> elements', () => {
    const { h } = setup({ page: true });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'text', p: '0/m', r: [0, 0, 200, 20], u: [
                { t: 'Hi ' },
                { t: 'world', mk: true },
                { t: 'link', h: 'https://example.com', p: '0/m', i: 0, mk: true },
            ] },
        ]));
        const m = h.a11yByPath.get('0/m');
        assert.equal(m.children.length, 3);
        assert.equal(m.children[0].tagName, '#TEXT');
        assert.equal(m.children[1].tagName, 'MARK');
        assert.equal(m.children[1].textContent, 'world');
        assert.match(m.children[1].style.cssText, /background:transparent/);
        assert.equal(m.children[2].tagName, 'A');
        assert.equal(m.children[2].children.length, 1);
        assert.equal(m.children[2].children[0].tagName, 'MARK');
        assert.equal(m.children[2].children[0].textContent, 'link');
    } finally {
        bridge.destroy(h);
    }
});
test('focused Rune fields receive native document/a11y/canvas paste, non-Latin KeyV and Shift+Insert stay un-prevented, and Shift+right-click arms app_field', () => {
    const makePaste = (target, text, html = '', files = [], items = []) => {
        let prevented = false;
        const ev = {
            type: 'paste',
            target,
            defaultPrevented: false,
            clipboardData: {
                getData: mime => (mime === 'text/plain' ? text : mime === 'text/html' ? html : ''),
                items,
                files,
            },
            preventDefault() {
                prevented = true;
                this.defaultPrevented = true;
            },
        };
        return { ev, isPrevented: () => prevented };
    };

    const { doc, win, body, canvas, events, h } = setup();
    let winitBubbleKeys = [];
    // Simulate rune-window's bubble-phase canvas keydown listener.
    canvas.addEventListener('keydown', ev => { winitBubbleKeys.push(ev.key); });
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'button', p: '#0/btn', r: [0, 0, 80, 24], t: 'Btn' },
        ]));
        const btn = h.a11yNodes.get('button:#0/btn');

        // 1. Initial sync with editing == false (body active, domFocused === false) skips focusInput
        //    and receives document paste via clipboardData without window keydown emitting field_blur.
        doc.activeElement = body;
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        assert.equal(h.domFocused, false);
        assert.equal(doc.activeElement, body);
        events.length = 0;
        dispatchKeydown(win, { target: body, key: 'v', code: 'KeyV', ctrlKey: true });
        assert.deepEqual(events.filter(e => e.kind === 'field_blur'), []);
        const pBody = makePaste(body, 'from-body');
        doc.dispatchEvent(pBody.ev);
        assert.equal(pBody.isPrevented(), true);
        assert.deepEqual(events.filter(e => e.kind !== 'mods'), [{ kind: 'paste', text: 'from-body', html: '', image: false, files: [] }]);

        // Canvas active with pendingFieldBlur (domFocused === false) also keeps h.key and delivers canvas paste.
        canvas.focus();
        h.pendingFieldBlur = true;
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        assert.equal(h.domFocused, false);
        assert.equal(doc.activeElement, canvas);
        events.length = 0;
        dispatchKeydown(win, { target: canvas, key: 'v', code: 'KeyV', ctrlKey: true });
        assert.deepEqual(events.filter(e => e.kind === 'field_blur'), []);
        const pCanvas = makePaste(canvas, 'from-canvas', '<b>from-canvas</b>');
        doc.dispatchEvent(pCanvas.ev);
        assert.equal(pCanvas.isPrevented(), true);
        assert.deepEqual(events.filter(e => e.kind !== 'mods'), [{ kind: 'paste', text: 'from-canvas', html: '<b>from-canvas</b>', image: false, files: [] }]);
        h.pendingFieldBlur = false;

        // 2. Single-line input and password fields: ownsPaste uses h.field; password strips html/image/files.
        bridge.sync(h, 'email', '', 0, 0, 0, false, true, 'email', 'email');
        bridge.activate(h);
        assert.equal(doc.activeElement, h.input);
        events.length = 0;
        const pInputBtn = makePaste(btn, 'a@b.c');
        h.a11y.dispatchEvent(pInputBtn.ev);
        doc.dispatchEvent(pInputBtn.ev);
        assert.equal(pInputBtn.isPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'a@b.c', html: '', image: false, files: [] }]);

        bridge.sync(h, 'secret', '', 0, 0, 0, true);
        bridge.activate(h);
        assert.equal(doc.activeElement, h.password);
        events.length = 0;
        const fakeFile = { name: 'a.png', type: 'image/png', size: 4 };
        const pPw = makePaste(btn, 's3cr3t', '<i>s3cr3t</i>', [fakeFile], [{ kind: 'file', type: 'image/png', getAsFile: () => fakeFile }]);
        h.a11y.dispatchEvent(pPw.ev);
        doc.dispatchEvent(pPw.ev);
        assert.equal(pPw.isPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 's3cr3t', html: '', image: false, files: [] }]);

        // Secure field with image-, file-, or HTML-only clipboard prevents default without sending an empty paste.
        for (const [label, targetEl, pOnly] of [
            ['image-item-a11y', h.a11y, makePaste(btn, '', '', [], [{ kind: 'file', type: 'image/png', getAsFile: () => { throw new Error('must not read file on secure paste'); } }])],
            ['file', h.password, makePaste(h.password, '', '', [fakeFile], [])],
            ['html', h.password, makePaste(h.password, '', '<b>only-html</b>')],
        ]) {
            events.length = 0;
            targetEl.dispatchEvent(pOnly.ev);
            assert.equal(pOnly.isPrevented(), true, `secure ${label}-only paste must preventDefault`);
            assert.deepEqual(events, [], `secure ${label}-only paste must not send empty paste`);
        }

        // 3. Pasting directly on h.field and bubbling to document delivers exactly once.
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        events.length = 0;
        const pDirect = makePaste(h.textarea, 'once');
        h.textarea.dispatchEvent(pDirect.ev);
        doc.dispatchEvent(pDirect.ev);
        assert.equal(pDirect.isPrevented(), true);
        assert.deepEqual(events, [{ kind: 'paste', text: 'once', html: '', image: false, files: [] }]);

        // 4. Field paste chords (including Shift+V paste-plain and non-Latin KeyV) stay un-prevented
        //    on h.textarea; non-macOS canvas capture strictly matches edit_command_on (Ctrl+V & Shift+Insert).
        const fieldPasteChords = [
            { key: 'v', code: 'KeyV', ctrlKey: true },
            { key: 'v', code: 'KeyV', metaKey: true },
            { key: 'V', code: 'KeyV', ctrlKey: true, shiftKey: true },
            { key: 'V', code: 'KeyV', metaKey: true, shiftKey: true },
            { key: 'Insert', code: 'Insert', shiftKey: true },
            { key: 'м', code: 'KeyV', ctrlKey: true },
            { key: 'ω', code: 'KeyV', ctrlKey: true },
            { key: 'ر', code: 'KeyV', metaKey: true },
            { key: 'v', code: 'Period', ctrlKey: true },
        ];
        for (const chord of fieldPasteChords) {
            events.length = 0;
            bridge.syncAutoscroll(h, true);
            bridge.syncAutoscroll(h, false);
            assert.equal(dispatchKeydown(h.textarea, chord), false, `textarea must not prevent ${JSON.stringify(chord)}`);
            assert.equal(h.suppressMiddlePaste, false, `textarea must clear suppressMiddlePaste for ${JSON.stringify(chord)}`);
            assert.deepEqual(events, []);
        }
        const linuxCanvasPaste = [
            { key: 'v', code: 'KeyV', ctrlKey: true },
            { key: 'V', code: 'KeyV', ctrlKey: true }, // CapsLock (shiftKey=false)
            { key: 'Insert', code: 'Insert', shiftKey: true },
            { key: 'м', code: 'KeyV', ctrlKey: true },
            { key: 'ω', code: 'KeyV', ctrlKey: true },
            { key: 'v', code: 'Period', ctrlKey: true },
        ];
        canvas.focus();
        for (const chord of linuxCanvasPaste) {
            winitBubbleKeys = [];
            bridge.syncAutoscroll(h, true);
            bridge.syncAutoscroll(h, false);
            assert.equal(dispatchKeydown(canvas, chord), false, `canvas must not prevent ${JSON.stringify(chord)}`);
            assert.equal(h.suppressMiddlePaste, false, `canvas must clear suppressMiddlePaste for ${JSON.stringify(chord)}`);
            assert.deepEqual(winitBubbleKeys, [], `canvas paste chord must stop before bubble listener: ${JSON.stringify(chord)}`);
        }
        // Non-macOS Meta+V and Ctrl+Shift+V are NOT captured on canvas (reach Rune / app shortcuts).
        for (const appChord of [
            { key: 'v', code: 'KeyV', metaKey: true },
            { key: 'V', code: 'KeyV', ctrlKey: true, shiftKey: true },
            { key: 'V', code: 'KeyV', metaKey: true, shiftKey: true },
        ]) {
            winitBubbleKeys = [];
            assert.equal(dispatchKeydown(canvas, appChord), true, `linux canvas must not swallow ${JSON.stringify(appChord)}`);
            assert.deepEqual(winitBubbleKeys, [appChord.key]);
        }

        // 5. Shift+Insert in appIme also stays un-prevented without forwarding Insert.
        bridge.sync(h, '', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', true);
        bridge.activate(h);
        events.length = 0;
        assert.equal(dispatchKeydown(h.textarea, { key: 'Insert', code: 'Insert', shiftKey: true }), false);
        assert.deepEqual(events, []);

        // 6. Autoscroll active or idle (no field/appIme) still routes Ctrl+V to bubble & prevents default.
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        canvas.focus();
        bridge.syncAutoscroll(h, true);
        winitBubbleKeys = [];
        assert.equal(dispatchKeydown(canvas, { key: 'v', code: 'KeyV', ctrlKey: true }), true);
        assert.deepEqual(winitBubbleKeys, ['v']);
        bridge.syncAutoscroll(h, false);

        bridge.sync(h, '', '', 0, 0, 0, false);
        winitBubbleKeys = [];
        assert.equal(dispatchKeydown(canvas, { key: 'v', code: 'KeyV', ctrlKey: true }), true);
        assert.deepEqual(winitBubbleKeys, ['v']);

        // 7. Non-paste chords: Dvorak 'k' on KeyV, Ctrl+Alt+V, Ctrl+Meta+V, Ctrl+Insert, and AltGraph.
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        bridge.activate(h);
        const nonPaste = [
            { label: 'Dvorak Ctrl+K (KeyV)', key: 'k', code: 'KeyV', ctrlKey: true },
            { label: 'Ctrl+Alt+V', key: 'v', code: 'KeyV', ctrlKey: true, altKey: true },
            { label: 'Ctrl+Meta+V', key: 'v', code: 'KeyV', ctrlKey: true, metaKey: true },
            { label: 'Ctrl+Insert', key: 'Insert', code: 'Insert', ctrlKey: true },
        ];
        for (const { label, ...chord } of nonPaste) {
            events.length = 0;
            winitBubbleKeys = [];
            assert.equal(dispatchKeydown(h.textarea, chord), true, `textarea must prevent ${label}`);
            assert.equal(events.length, 1, `textarea must forward ${label}`);
            assert.equal(dispatchKeydown(canvas, chord), true, `canvas must prevent ${label}`);
            assert.deepEqual(winitBubbleKeys, [chord.key], `canvas must pass ${label} to bubble listener`);
        }
        // AltGraph+V lets the browser type the glyph in a focused field and passes through canvas bubble (never paste).
        const altGr = { key: 'v', code: 'KeyV', ctrlKey: true, altKey: true, getModifierState: m => m === 'AltGraph' };
        events.length = 0;
        winitBubbleKeys = [];
        bridge.syncAutoscroll(h, true);
        bridge.syncAutoscroll(h, false);
        assert.equal(dispatchKeydown(h.textarea, altGr), false, 'AltGraph+V stays un-prevented so the character types');
        assert.equal(h.suppressMiddlePaste, true, 'AltGraph+V must not clear suppressMiddlePaste');
        assert.equal(dispatchKeydown(canvas, altGr), true, 'canvas AltGraph+V is not treated as paste');
        assert.deepEqual(winitBubbleKeys, ['v']);
        assert.equal(h.suppressMiddlePaste, true);

        // 8. Unrelated host editable elements are never stolen even when h.key is active.
        const hostInput = doc.createElement('input');
        const hostCe = doc.createElement('div');
        hostCe.setAttribute('contenteditable', 'true');
        body.append(hostInput, hostCe);
        for (const hostEl of [hostInput, hostCe]) {
            doc.activeElement = hostEl;
            events.length = 0;
            const pHost = makePaste(hostEl, 'host');
            doc.dispatchEvent(pHost.ev);
            assert.equal(pHost.isPrevented(), false);
            assert.deepEqual(events, []);
            const pBtnWhileHost = makePaste(btn, 'host-active');
            h.a11y.dispatchEvent(pBtnWhileHost.ev);
            assert.equal(pBtnWhileHost.isPrevented(), false);
            assert.deepEqual(events, []);
        }

        // 9. Secondary claim 'app_field': plain right-click stays Rune's; Shift+right-click arms h.field;
        //    non-field 'app' with Shift+right-click stays browser 'text' without arming h.field.
        bridge.sync(h, 'prompt', 'hi', 0, 2, 2, false);
        events.length = 0;
        bridge.syncSecondary(h, 'app_field');
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', button: 2, clientX: 40, clientY: 50, shiftKey: false });
        assert.equal(h.menu, 'rune');
        assert.equal(Boolean(h.fieldArmed), false);
        assert.deepEqual(events.filter(e => e.kind === 'secondary_browser'), []);

        bridge.syncSecondary(h, 'app_field');
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', button: 2, clientX: 40, clientY: 50, shiftKey: true });
        assert.equal(h.menu, 'browser');
        assert.equal(h.fieldArmed, true);
        assert.equal(h.field.style.pointerEvents, 'auto');
        assert.deepEqual(events.filter(e => e.kind === 'secondary_browser'), [{ kind: 'secondary_browser' }]);

        // Non-field 'app' (or unfocused field B while field A is focused) never arms h.field.
        events.length = 0;
        bridge.syncSecondary(h, 'app');
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', button: 2, clientX: 40, clientY: 50, shiftKey: true });
        assert.equal(h.menu, 'browser');
        assert.equal(h.fieldArmed, false);
        assert.equal(h.field.style.pointerEvents, 'none');

        // Even if 'app_field' arrives with no focused field (h.key === ''), fall back to 'text' without arming.
        bridge.sync(h, '', '', 0, 0, 0, false);
        bridge.syncSecondary(h, 'app_field');
        win.dispatchEvent({ type: 'pointerup', target: canvas, pointerType: 'mouse', button: 2, clientX: 40, clientY: 50, shiftKey: true });
        assert.equal(h.menu, 'browser');
        assert.equal(h.fieldArmed, false);
        assert.equal(h.field.style.pointerEvents, 'none');
    } finally {
        bridge.destroy(h);
    }

    // 9b. macOS canvas capture: only Cmd+V (and non-Latin Cmd+KeyV) is captured; Ctrl+V,
    //     Shift+Insert, and Cmd+Shift+V pass through to rune-window / Rune.
    const macCtx = setup({ platform: 'MacIntel' });
    let macBubble = [];
    macCtx.canvas.addEventListener('keydown', ev => { macBubble.push(ev.key); });
    try {
        macCtx.doc.activeElement = macCtx.body;
        bridge.sync(macCtx.h, 'prompt', 'hi', 0, 2, 2, false);
        for (const chord of [
            { key: 'v', code: 'KeyV', metaKey: true },
            { key: 'ر', code: 'KeyV', metaKey: true },
            { key: 'v', code: 'Period', metaKey: true },
        ]) {
            macBubble = [];
            assert.equal(dispatchKeydown(macCtx.canvas, chord), false, `mac canvas must capture ${JSON.stringify(chord)}`);
            assert.deepEqual(macBubble, []);
        }
        for (const appChord of [
            { key: 'v', code: 'KeyV', ctrlKey: true },
            { key: 'Insert', code: 'Insert', shiftKey: true },
            { key: 'V', code: 'KeyV', metaKey: true, shiftKey: true },
            { key: 'v', code: 'KeyV', metaKey: true, altKey: true },
        ]) {
            macBubble = [];
            assert.equal(dispatchKeydown(macCtx.canvas, appChord), true, `mac canvas must not swallow ${JSON.stringify(appChord)}`);
            assert.deepEqual(macBubble, [appChord.key]);
        }
    } finally {
        bridge.destroy(macCtx.h);
    }

    // 9c. preserveHostFocus: body paste stays host's; canvas paste delivers when canvas holds focus.
    const phf = setup();
    const phfCanvas = phf.doc.createElement('canvas');
    phf.body.append(phfCanvas);
    const phfEvents = [];
    const phfH = bridge.mount(phfCanvas, msg => phfEvents.push(JSON.parse(msg)), true, false, false, 'data-testid', false, false, true);
    try {
        phf.doc.activeElement = phf.body;
        bridge.sync(phfH, 'prompt', 'hi', 0, 2, 2, false);
        phfEvents.length = 0;
        const pHostBody = makePaste(phf.body, 'host-body');
        phf.doc.dispatchEvent(pHostBody.ev);
        assert.equal(pHostBody.isPrevented(), false);
        assert.deepEqual(phfEvents, []);

        phfCanvas.focus();
        phfEvents.length = 0;
        const pPhfCanvas = makePaste(phfCanvas, 'rune-canvas');
        phf.doc.dispatchEvent(pPhfCanvas.ev);
        assert.equal(pPhfCanvas.isPrevented(), true);
        assert.deepEqual(phfEvents, [{ kind: 'paste', text: 'rune-canvas', html: '', image: false, files: [] }]);
    } finally {
        bridge.destroy(phfH);
        bridge.destroy(phf.h);
    }

    // 10. Automation mode: mirror button respects h.key paste chords (including Cyrillic KeyV) and
    //     mirror textbox is never hijacked by document/a11y paste while accepting non-Latin KeyV.
    const prevAuto = globalThis.RUNE_AUTOMATION;
    globalThis.RUNE_AUTOMATION = true;
    const auto = setup();
    try {
        bridge.sync(auto.h, '#0/tb', '', 0, 0, 0, false);
        bridge.syncA11y(auto.h, JSON.stringify([
            { k: 'button', p: '#0/ab', r: [0, 0, 80, 24], t: 'B' },
            { k: 'textbox', g: 'input', p: '#0/tb', r: [0, 30, 120, 24], o: 'textbox', t: 'Field', v: '' },
        ]));
        const ab = auto.h.a11yNodes.get('button:#0/ab');
        const tb = auto.h.a11yNodes.get('input:#0/tb');
        auto.events.length = 0;

        assert.equal(dispatchKeydown(auto.h.a11y, { target: ab, key: 'v', code: 'KeyV', ctrlKey: true }), false);
        assert.equal(dispatchKeydown(auto.h.a11y, { target: ab, key: 'м', code: 'KeyV', ctrlKey: true }), false);
        assert.deepEqual(auto.events, []);
        assert.equal(dispatchKeydown(auto.h.a11y, { target: ab, key: 'V', code: 'KeyV', ctrlKey: true, shiftKey: true }), true);
        assert.equal(auto.events.length, 1);
        auto.events.length = 0;

        assert.equal(dispatchKeydown(tb, { key: 'м', code: 'KeyV', ctrlKey: true }), false);
        assert.equal(dispatchKeydown(tb, { key: 'k', code: 'KeyV', ctrlKey: true }), true);
        assert.equal(auto.events.length, 1);
        assert.equal(auto.events[0].key, 'k');

        auto.events.length = 0;
        const pTb = makePaste(tb, 'native-mirror');
        auto.h.a11y.dispatchEvent(pTb.ev);
        auto.doc.dispatchEvent(pTb.ev);
        assert.equal(pTb.isPrevented(), false);
        assert.deepEqual(auto.events, []);
    } finally {
        bridge.destroy(auto.h);
        if (prevAuto === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prevAuto;
    }

    // 10b. macOS automation mirror button forwards Shift+Insert to Rune when not in app-IME mode (Cmd+V stays un-prevented).
    globalThis.RUNE_AUTOMATION = true;
    const macAuto = setup({ platform: 'MacIntel' });
    try {
        bridge.sync(macAuto.h, '#0/tb', '', 0, 0, 0, false);
        bridge.syncA11y(macAuto.h, JSON.stringify([{ k: 'button', p: '#0/ab', r: [0, 0, 80, 24], t: 'B' }]));
        const macBtn = macAuto.h.a11yNodes.get('button:#0/ab');
        macAuto.events.length = 0;
        assert.equal(dispatchKeydown(macAuto.h.a11y, { target: macBtn, key: 'v', code: 'KeyV', metaKey: true }), false);
        assert.deepEqual(macAuto.events, []);
        assert.equal(dispatchKeydown(macAuto.h.a11y, { target: macBtn, key: 'Insert', code: 'Insert', shiftKey: true }), true);
        assert.deepEqual(macAuto.events.map(e => e.key), ['Insert']);
    } finally {
        bridge.destroy(macAuto.h);
        if (prevAuto === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prevAuto;
    }
});
test('IME sync hardening: collapsed reselect ignores direction, unchanged semantics skip DOM writes, compositionend dedups sync, and SwiftKey replacement stays clean', () => {
    // 1. Collapsed caret reselect with Chromium's selectionDirection === 'none' does not call setSelectionRange.
    const { events, h } = setup();
    try {
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        let selCalls = 0;
        const origSetSel = h.textarea.setSelectionRange.bind(h.textarea);
        h.textarea.setSelectionRange = (...args) => { selCalls += 1; return origSetSel(...args); };
        h.textarea.selectionStart = 5;
        h.textarea.selectionEnd = 5;
        h.textarea.selectionDirection = 'none';
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        assert.equal(selCalls, 0, 'collapsed caret with selectionDirection="none" must not call setSelectionRange');

        // Non-collapsed selection direction mismatch still calls setSelectionRange.
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 4;
        h.textarea.selectionDirection = 'forward';
        bridge.sync(h, 'prompt', 'hello', 0, 4, 1, false);
        assert.equal(selCalls, 1);

        // 2. Unchanged applyInputSemantics / sync does not call setAttribute, removeAttribute, inputMode, or spellcheck setters.
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        let attrWrites = 0;
        let attrRemoves = 0;
        let inputModeWrites = 0;
        let spellcheckWrites = 0;
        const origSetAttr = h.textarea.setAttribute.bind(h.textarea);
        const origRemAttr = h.textarea.removeAttribute.bind(h.textarea);
        h.textarea.setAttribute = (...args) => { attrWrites += 1; return origSetAttr(...args); };
        h.textarea.removeAttribute = (...args) => { attrRemoves += 1; return origRemAttr(...args); };
        let curInputMode = h.textarea.inputMode;
        Object.defineProperty(h.textarea, 'inputMode', {
            configurable: true,
            get: () => curInputMode,
            set: v => { inputModeWrites += 1; curInputMode = v; },
        });
        let curSpellcheck = h.textarea.spellcheck;
        Object.defineProperty(h.textarea, 'spellcheck', {
            configurable: true,
            get: () => curSpellcheck,
            set: v => { spellcheckWrites += 1; curSpellcheck = v; },
        });
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        assert.equal(attrWrites, 0, 'unchanged sync must not call setAttribute');
        assert.equal(attrRemoves, 0, 'unchanged sync must not call removeAttribute');
        assert.equal(inputModeWrites, 0, 'unchanged sync must not write inputMode');
        assert.equal(spellcheckWrites, 0, 'unchanged sync must not write spellcheck');

        // Changed semantics still write.
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false, false, 'search', '', '', false, '', '', '', false, 'send', 'none', 'off');
        assert.ok(attrWrites >= 3);
        assert.equal(inputModeWrites, 1);
        assert.equal(spellcheckWrites, 1);

        // 3. compositionend still sends { kind: 'sync' } when changed() did not trigger an applied sync.
        bridge.sync(h, 'prompt', '', 0, 0, 0, false);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'hi';
        h.textarea.setSelectionRange(2, 2, 'none');
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'hi' });
        assert.deepEqual(events.map(e => e.kind), ['edit', 'sync']);
    } finally {
        bridge.destroy(h);
    }

    // 4. compositionend skips duplicate { kind: 'sync' } when edit already ran cancelIme + sync(),
    //    and simulated SwiftKey "Anyt" -> "" (empty preedit + soft cancelIme) -> "Anything " ends cleanly.
    const ctx = setup();
    const seen = [];
    let model = '';
    let hLive;
    let liveSyncCalls = 0;
    try {
        hLive = bridge.mount(ctx.canvas, msg => {
            const ev = JSON.parse(msg);
            seen.push(ev);
            if (ev.kind === 'preedit' && ev.text === '' && ev.start === ev.end) {
                // Simulate runtime soft-reset flushing cancelIme + sync on empty no-op preedit.
                liveSyncCalls += 1;
                bridge.cancelIme(hLive);
                bridge.sync(hLive, 'prompt', model, 0, model.length, model.length, false);
            } else if (ev.kind === 'edit') {
                model = model.slice(0, ev.start) + ev.text + model.slice(ev.end);
                liveSyncCalls += 1;
                bridge.cancelIme(hLive);
                bridge.sync(hLive, 'prompt', model, 0, ev.anchor, ev.focus, false);
            }
        }, false, false, false);
        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        bridge.activate(hLive);
        seen.length = 0;

        let midAttrWrites = 0;
        let midSelWrites = 0;
        const origSetAttr = hLive.textarea.setAttribute.bind(hLive.textarea);
        const origSetSel = hLive.textarea.setSelectionRange.bind(hLive.textarea);
        hLive.textarea.setAttribute = (...args) => { midAttrWrites += 1; return origSetAttr(...args); };
        hLive.textarea.setSelectionRange = (...args) => { midSelWrites += 1; return origSetSel(...args); };
        hLive.textarea.selectionDirection = 'none';

        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.value = 'Anyt';
        hLive.textarea.selectionStart = 4;
        hLive.textarea.selectionEnd = 4;
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'Anyt' });
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'Anyt', isComposing: true });

        // SwiftKey clears composing span before inserting completion "Anything ".
        hLive.textarea.value = '';
        hLive.textarea.selectionStart = 0;
        hLive.textarea.selectionEnd = 0;
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: '' });
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '', isComposing: true });
        assert.equal(midAttrWrites, 0, 'empty-preedit resync must not mutate unchanged attributes');
        assert.equal(midSelWrites, 0, 'empty-preedit resync must not call setSelectionRange on collapsed caret');

        // Subsequent non-empty compositionupdate re-arms h.composing before commit.
        hLive.textarea.value = 'Anything ';
        hLive.textarea.selectionStart = 9;
        hLive.textarea.selectionEnd = 9;
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'Anything ' });
        assert.equal(hLive.composing, true, 'non-empty compositionupdate must restore h.composing after soft cancelIme');
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'Anything ', isComposing: true });

        const syncsBeforeEnd = liveSyncCalls;
        hLive.textarea.dispatchEvent({ type: 'compositionend', data: 'Anything ' });
        assert.equal(model, 'Anything ');
        assert.equal(hLive.textarea.value, 'Anything ');
        assert.equal(hLive.composing, false);
        assert.equal(liveSyncCalls, syncsBeforeEnd + 1, 'compositionend must not trigger duplicate sync');
        assert.equal(seen.some(e => e.kind === 'sync'), false, 'compositionend skips redundant sync message when edit already synced');
        assert.equal(midAttrWrites, 0);
        assert.equal(midSelWrites, 0);

        // 5. Stray isComposing input or compositionupdate after a completed compositionend
        //    must NOT re-arm h.composing (prevents resurrecting stuck composing from #8470).
        hLive.textarea.value = 'Anything !';
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '!', isComposing: true });
        assert.equal(hLive.composing, false, 'stray isComposing input after compositionend must not re-arm');
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: '!' });
        assert.equal(hLive.composing, false, 'stray compositionupdate after compositionend must not re-arm');

        // Also stays disarmed after compositioncancel, non-composing input, blur, or programmatic text change.
        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        model = '';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositioncancel' });
        hLive.textarea.value = 'x';
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'x', isComposing: true });
        assert.equal(hLive.composing, false, 'must not re-arm after compositioncancel');

        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', data: 'a', isComposing: false });
        hLive.textarea.value = 'ab';
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'b', isComposing: true });
        assert.equal(hLive.composing, false, 'non-composing input clears imeSoftReset');

        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        model = '';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        hLive.textarea.dispatchEvent({ type: 'blur' });
        hLive.textarea.value = 'z';
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'z' });
        assert.equal(hLive.composing, false, 'blur clears imeSoftReset');

        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        model = '';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        bridge.sync(hLive, 'prompt', 'reset', 0, 5, 5, false);
        hLive.textarea.value = 'reset!';
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '!', isComposing: true });
        assert.equal(hLive.composing, false, 'sync with changed text clears imeSoftReset');

        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false, false, 'numeric');
        assert.equal(hLive.imeSoftReset, false, 'same-field inputMode change clears imeSoftReset');

        // Soft reset followed by direct isComposing input (no compositionupdate) re-arms once and ends cleanly.
        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        model = '';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        bridge.sync(hLive, 'prompt', '', 0, 0, 0, false);
        hLive.textarea.value = 'ok';
        hLive.textarea.selectionStart = 2;
        hLive.textarea.selectionEnd = 2;
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'ok', isComposing: true });
        assert.equal(hLive.composing, true, 'isComposing input after soft cancelIme re-arms h.composing');
        assert.equal(hLive.imeSoftReset, false, 're-arm consumes imeSoftReset');
        hLive.textarea.dispatchEvent({ type: 'compositionend', data: 'ok' });
        assert.equal(hLive.composing, false);
        assert.equal(model, 'ok');
    } finally {
        if (hLive) bridge.destroy(hLive);
        bridge.destroy(ctx.h);
    }
});

test('mid-field IME empty preedit anchors at caret instead of EOF and preserves external syncs', async () => {
    const ctx = setup();
    const seen = [];
    const selCalls = [];
    let model = 'abcdefghij';
    let modelAnchor = 10;
    let modelFocus = 10;
    let hLive;
    const resetField = (text, anchor, focus = anchor) => {
        model = text;
        modelAnchor = anchor;
        modelFocus = focus;
        bridge.sync(hLive, 'prompt', text, 0, anchor, focus, false);
        seen.length = 0;
        selCalls.length = 0;
    };
    try {
        hLive = bridge.mount(ctx.canvas, msg => {
            const ev = JSON.parse(msg);
            seen.push(ev);
            if (ev.kind === 'key') {
                if (ev.key === 'Home') { modelAnchor = 0; modelFocus = 0; }
                else if (ev.key === 'ArrowRight') {
                    modelFocus = Math.min(model.length, modelFocus + 1);
                    modelAnchor = modelFocus;
                }
                bridge.sync(hLive, 'prompt', model, 0, modelAnchor, modelFocus, false);
                hLive.textarea.selectionDirection = 'none';
            } else if (ev.kind === 'preedit' && ev.text === '' && ev.start === ev.end) {
                // Mirror Rust web_edit: apply anchor/focus on empty no-op preedit and soft-reset.
                modelAnchor = ev.anchor;
                modelFocus = ev.focus;
                bridge.cancelIme(hLive);
                bridge.sync(hLive, 'prompt', model, 0, modelAnchor, modelFocus, false);
            } else if (ev.kind === 'edit') {
                model = model.slice(0, ev.start) + ev.text + model.slice(ev.end);
                modelAnchor = ev.anchor;
                modelFocus = ev.focus;
                bridge.cancelIme(hLive);
                bridge.sync(hLive, 'prompt', model, 0, modelAnchor, modelFocus, false);
            }
        }, false, false, false);
        bridge.sync(hLive, 'prompt', 'abcdefghij', 0, 10, 10, false);
        bridge.activate(hLive);
        const origSetSel = hLive.textarea.setSelectionRange.bind(hLive.textarea);
        hLive.textarea.setSelectionRange = (...args) => {
            selCalls.push(args);
            return origSetSel(...args);
        };

        // 1. Click moves caret from 10 to 3; compositionupdate microtask fires before browser
        //    writes 'n' into textarea.value.
        bridge.sync(hLive, 'prompt', 'abcdefghij', 0, 3, 3, false);
        hLive.textarea.selectionDirection = 'none';
        seen.length = 0;
        selCalls.length = 0;
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.deepEqual(seen, [
            { kind: 'preedit', key: 'prompt', base: 0, expected: 'abcdefghij', start: 3, end: 3, text: '', anchor: 3, focus: 3 },
        ]);
        assert.equal(hLive.textarea.selectionStart, 3);
        assert.equal(hLive.textarea.selectionEnd, 3);
        assert.deepEqual(selCalls, [], 'empty mid-field preedit must not call setSelectionRange');
        assert.equal(hLive.imeSoftReset, true);

        // Browser inserts 'n' at offset 3 and later commits '你' -> 'abc你defghij'.
        hLive.textarea.value = 'abcndefghij';
        hLive.textarea.selectionStart = 4;
        hLive.textarea.selectionEnd = 4;
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'n', isComposing: true });
        assert.equal(hLive.composing, true, 'isComposing input re-arms after soft reset');
        hLive.textarea.value = 'abc你defghij';
        hLive.textarea.selectionStart = 4;
        hLive.textarea.selectionEnd = 4;
        hLive.textarea.dispatchEvent({ type: 'compositionend', data: '你' });
        assert.equal(model, 'abc你defghij');
        assert.equal(hLive.textarea.value, 'abc你defghij');
        assert.equal(hLive.textarea.selectionStart, 4);

        // 2. Keyboard navigation (Home, ArrowRight x 3) from EOF to offset 3.
        resetField('abcdefghij', 10);
        for (const k of ['Home', 'ArrowRight', 'ArrowRight', 'ArrowRight']) {
            hLive.textarea.dispatchEvent({ type: 'keydown', key: k, code: k, preventDefault() {} });
        }
        assert.equal(hLive.textarea.selectionStart, 3);
        seen.length = 0;
        selCalls.length = 0;
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.equal(seen[0].start, 3);
        assert.equal(seen[0].end, 3);
        assert.equal(hLive.textarea.selectionStart, 3);
        assert.deepEqual(selCalls, []);
        hLive.textarea.value = 'abc你defghij';
        hLive.textarea.selectionStart = 4;
        hLive.textarea.selectionEnd = 4;
        hLive.textarea.dispatchEvent({ type: 'compositionend', data: '你' });
        assert.equal(model, 'abc你defghij');

        // 3. Clearing an active mid-field preedit back to unchanged text via input keeps caret at 3.
        resetField('abcdefghij', 3);
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.value = 'abcndefghij';
        hLive.textarea.selectionStart = 4;
        hLive.textarea.selectionEnd = 4;
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'n', isComposing: true });
        seen.length = 0;
        hLive.textarea.value = 'abcdefghij';
        hLive.textarea.selectionStart = 3;
        hLive.textarea.selectionEnd = 3;
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: '' });
        hLive.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '', isComposing: true });
        assert.deepEqual(seen, [
            { kind: 'preedit', key: 'prompt', base: 0, expected: 'abcdefghij', start: 3, end: 3, text: '', anchor: 3, focus: 3 },
        ]);
        assert.equal(hLive.textarea.selectionStart, 3);
        assert.deepEqual(selCalls, []);

        // 4. Mid-field CJK, CRLF, and mid-surrogate boundary safety.
        resetField('你好世界', 1);
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'm' });
        await Promise.resolve();
        assert.equal(seen[0].start, 1);
        assert.equal(seen[0].end, 1);
        assert.equal(hLive.textarea.selectionStart, 1);
        hLive.textarea.value = '你吗好世界';
        hLive.textarea.selectionStart = 2;
        hLive.textarea.selectionEnd = 2;
        hLive.textarea.dispatchEvent({ type: 'compositionend', data: '吗' });
        assert.equal(model, '你吗好世界');

        resetField('a\r\nb\r\nc', 3);
        hLive.textarea.selectionDirection = 'none';
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.equal(seen[0].start, 3);
        assert.equal(seen[0].end, 3);
        assert.equal(seen[0].anchor, 3);
        assert.equal(hLive.textarea.selectionStart, 2);

        resetField('a😀b', 1);
        hLive.textarea.selectionStart = 2;
        hLive.textarea.selectionEnd = 2;
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.equal(seen[0].start, 1, 'no-op diff must snap off a split surrogate pair');
        assert.equal(seen[0].end, 1);

        // 5. Non-collapsed forward and backward mid-field selections remain intact.
        resetField('abcdefghij', 3, 6);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.deepEqual(seen[0], { kind: 'preedit', key: 'prompt', base: 0, expected: 'abcdefghij', start: 6, end: 6, text: '', anchor: 3, focus: 6 });
        assert.equal(hLive.textarea.selectionStart, 3);
        assert.equal(hLive.textarea.selectionEnd, 6);
        assert.deepEqual(selCalls, []);

        resetField('abcdefghij', 6, 3);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'n' });
        await Promise.resolve();
        assert.deepEqual(seen[0], { kind: 'preedit', key: 'prompt', base: 0, expected: 'abcdefghij', start: 6, end: 6, text: '', anchor: 6, focus: 3 });
        assert.equal(hLive.textarea.selectionStart, 3);
        assert.equal(hLive.textarea.selectionEnd, 6);
        assert.equal(hLive.textarea.selectionDirection, 'backward');
        assert.deepEqual(selCalls, []);

        // 6. Mid-field recomposition matching existing text before the caret is preserved.
        resetField('abcdefghij', 3);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        hLive.textarea.dispatchEvent({ type: 'compositionupdate', data: 'abc' });
        await Promise.resolve();
        assert.deepEqual(seen, [
            { kind: 'preedit', key: 'prompt', base: 0, expected: 'abcdefghij', start: 0, end: 3, text: 'abc', anchor: 3, focus: 3 },
        ]);
        hLive.textarea.dispatchEvent({ type: 'compositioncancel' });

        // 7. Genuine external Rust sync when not composing (and after cancelIme) still updates selection.
        resetField('abcdefghij', 3);
        bridge.sync(hLive, 'prompt', 'abcdefghij', 0, 10, 10, false);
        assert.equal(hLive.textarea.selectionStart, 10);
        assert.deepEqual(selCalls, [[10, 10, 'forward']]);

        resetField('abcdefghij', 3);
        hLive.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(hLive);
        bridge.sync(hLive, 'prompt', 'abcdefghij', 0, 7, 7, false);
        assert.equal(hLive.textarea.selectionStart, 7);
        assert.deepEqual(selCalls, [[7, 7, 'forward']]);
    } finally {
        if (hLive) bridge.destroy(hLive);
        bridge.destroy(ctx.h);
    }
});

test('syncA11y and focusA11y mirror aria-modal from mo flag and clear it when unset', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/dlg', r: [0, 0, 320, 200], g: 'div', o: 'dialog', t: 'Confirm', mo: true },
            { k: 'group', p: '#0/plain', r: [0, 0, 320, 200], g: 'div', o: 'dialog', t: 'Info' },
        ]));
        const dlg = h.a11yNodes.get('div:#0/dlg');
        const plain = h.a11yNodes.get('div:#0/plain');
        assert.equal(dlg.getAttribute('aria-modal'), 'true');
        assert.equal(plain.getAttribute('aria-modal'), null);
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/dlg', r: [0, 0, 320, 200], g: 'div', o: 'dialog', t: 'Confirm' },
        ]));
        assert.equal(dlg.getAttribute('aria-modal'), null);
        bridge.focusA11y(h, JSON.stringify({ id: '1', o: 'dialog', t: 'Confirm', r: [0, 0, 320, 200], mo: true }));
        assert.equal(h.focusProxies[h.focusTurn].getAttribute('aria-modal'), 'true');
        bridge.focusA11y(h, JSON.stringify({ id: '2', o: 'dialog', t: 'Info', r: [0, 0, 320, 200] }));
        assert.equal(h.focusProxies[h.focusTurn].getAttribute('aria-modal'), null);
    } finally {
        bridge.destroy(h);
    }
});
test('syncA11yPatch marks masked roots inert and aria-hidden without recreating nodes or clobbering pre-hidden elements', () => {
    const { h, events } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', p: '#0/pane', r: [0, 0, 300, 200] },
                { k: 'text', p: '#0/pane/r0', r: [0, 0, 300, 20], t: 'Row 0' },
                { k: 'link', p: '#0/pane/link', r: [0, 20, 120, 20], t: 'Docs', h: 'https://example.com' },
                { k: 'button', p: '#0/bg', r: [0, 210, 100, 24], t: 'Background' },
                { k: 'button', p: '#0/drop-me', r: [0, 240, 100, 24], t: 'Drop me' },
                { k: 'group', g: 'div', p: '#0/pre-hidden', r: [0, 270, 100, 24], t: 'Pre' },
            ],
            o: {
                '': ['div:#0/pane', 'button:#0/bg', 'button:#0/drop-me', 'div:#0/pre-hidden'],
                'div:#0/pane': ['p:#0/pane/r0', 'a:#0/pane/link'],
            },
        }));
        const pane = h.a11yNodes.get('div:#0/pane');
        const row = h.a11yNodes.get('p:#0/pane/r0');
        const link = h.a11yNodes.get('a:#0/pane/link');
        const bg = h.a11yNodes.get('button:#0/bg');
        const preHidden = h.a11yNodes.get('div:#0/pre-hidden');
        preHidden.inert = true;
        preHidden.setAttribute('aria-hidden', 'true');
        h.hoverLink = link;
        h.hoverClientX = NaN;

        // Open modal: background roots stay mounted with the exact same DOM node identity.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'div', p: '#0/dlg', r: [10, 10, 200, 100], o: 'dialog', t: 'Confirm', mo: true }],
            o: { '': ['div:#0/pane', 'button:#0/bg', 'button:#0/drop-me', 'div:#0/pre-hidden', 'div:#0/dlg'] },
            m: ['button:#0/bg', 'button:#0/drop-me', 'div:#0/pane', 'div:#0/pre-hidden'],
        }));
        const dlg = h.a11yNodes.get('div:#0/dlg');
        assert.equal(dlg.getAttribute('aria-modal'), 'true');
        assert.equal(dlg.inert, false);
        assert.equal(dlg.getAttribute('aria-hidden'), null);
        assert.equal(h.a11yNodes.get('div:#0/pane'), pane);
        assert.equal(h.a11yNodes.get('p:#0/pane/r0'), row);
        assert.equal(pane.inert, true);
        assert.equal(pane.getAttribute('aria-hidden'), 'true');
        assert.equal(row.getAttribute('aria-hidden'), null, 'only top-most masked root carries aria-hidden');
        assert.equal(bg.inert, true);
        assert.equal(bg.getAttribute('aria-hidden'), 'true');
        assert.equal(h.hoverLink, null, 'hover link inside masked root is disarmed');

        // Clicking a masked button must not dispatch a11y_press.
        bg.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press').length, 0);

        // Omitting `m` while modal stays open preserves existing masks; deleting removes from h.a11yMasked.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            d: ['button:#0/drop-me'],
            u: [{ k: 'group', g: 'div', p: '#0/dlg', r: [10, 10, 200, 100], o: 'dialog', t: 'Confirm 2', mo: true }],
        }));
        assert.equal(pane.inert, true);
        assert.equal(h.a11yMasked.has('button:#0/drop-me'), false);

        // Close modal: masks clear cleanly while preserving DOM node identity and pre-existing hidden state.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            d: ['div:#0/dlg'],
            o: { '': ['div:#0/pane', 'button:#0/bg', 'div:#0/pre-hidden'] },
            m: [],
        }));
        assert.equal(h.a11yNodes.has('div:#0/dlg'), false);
        assert.equal(h.a11yNodes.get('div:#0/pane'), pane);
        assert.equal(h.a11yNodes.get('p:#0/pane/r0'), row);
        assert.equal(h.a11yNodes.get('button:#0/bg'), bg);
        assert.equal(pane.inert, false);
        assert.equal(pane.getAttribute('aria-hidden'), null);
        assert.equal(bg.inert, false);
        assert.equal(bg.getAttribute('aria-hidden'), null);
        assert.equal(preHidden.inert, true, 'pre-existing inert preserved');
        assert.equal(preHidden.getAttribute('aria-hidden'), 'true', 'pre-existing aria-hidden preserved');
        assert.equal(h.a11yMasked.size, 0);

        bg.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press' && e.path === '#0/bg').length, 1);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11yPatch leaves unmasked modal-exempt siblings interactive while masking background roots', () => {
    const { h, events } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'button', p: '#0/bg', r: [0, 0, 100, 24], t: 'Background' },
                { k: 'button', p: '#0/chrome-close', r: [200, 0, 32, 24], t: 'Close' },
            ],
            o: { '': ['button:#0/bg', 'button:#0/chrome-close'] },
        }));
        const bg = h.a11yNodes.get('button:#0/bg');
        const close = h.a11yNodes.get('button:#0/chrome-close');
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'div', p: '#0/dlg', r: [10, 40, 200, 100], o: 'dialog', t: 'Confirm', mo: true }],
            o: { '': ['button:#0/bg', 'button:#0/chrome-close', 'div:#0/dlg'] },
            m: ['button:#0/bg'],
        }));
        assert.equal(bg.inert, true);
        assert.equal(h.a11yNodes.get('button:#0/chrome-close'), close);
        assert.equal(close.inert, false);
        assert.equal(close.getAttribute('aria-hidden'), null);
        close.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press' && e.path === '#0/chrome-close').length, 1);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11yPatch nested modals mask outer modal on open and keep page background masked until outer closes', () => {
    const { h, events } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'button', p: '#0/bg', r: [0, 0, 100, 24], t: 'Background' }],
            o: { '': ['button:#0/bg'] },
        }));
        const bg = h.a11yNodes.get('button:#0/bg');

        // Open modal A.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', p: '#0/dlg-a', r: [10, 10, 240, 160], o: 'dialog', t: 'Outer', mo: true },
                { k: 'button', p: '#0/dlg-a/a-btn', r: [10, 10, 100, 24], t: 'Outer action' },
            ],
            o: { '': ['button:#0/bg', 'div:#0/dlg-a'], 'div:#0/dlg-a': ['button:#0/dlg-a/a-btn'] },
            m: ['button:#0/bg'],
        }));
        const dlgA = h.a11yNodes.get('div:#0/dlg-a');
        const aBtn = h.a11yNodes.get('button:#0/dlg-a/a-btn');
        assert.equal(bg.inert, true);
        assert.equal(dlgA.inert, false);

        // Open modal B inside modal A: both bg and dlg-a masked; dlg-b stays interactive.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', g: 'div', p: '#0/dlg-a/dlg-b', r: [20, 20, 160, 90], o: 'dialog', t: 'Inner', mo: true },
                { k: 'button', p: '#0/dlg-a/dlg-b/b-btn', r: [20, 20, 100, 24], t: 'Inner action' },
            ],
            o: {
                '': ['button:#0/bg', 'div:#0/dlg-a', 'div:#0/dlg-a/dlg-b'],
                'div:#0/dlg-a/dlg-b': ['button:#0/dlg-a/dlg-b/b-btn'],
            },
            m: ['button:#0/bg', 'div:#0/dlg-a'],
        }));
        const dlgB = h.a11yNodes.get('div:#0/dlg-a/dlg-b');
        const bBtn = h.a11yNodes.get('button:#0/dlg-a/dlg-b/b-btn');
        assert.equal(bg.inert, true);
        assert.equal(bg.getAttribute('aria-hidden'), 'true');
        assert.equal(dlgA.inert, true);
        assert.equal(dlgA.getAttribute('aria-hidden'), 'true');
        assert.equal(dlgB.inert, false);
        assert.equal(dlgB.getAttribute('aria-hidden'), null);
        aBtn.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press' && e.path === '#0/dlg-a/a-btn').length, 0);
        bBtn.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press' && e.path === '#0/dlg-a/dlg-b/b-btn').length, 1);

        // Close modal B: dlg-a unmasks with identical DOM node, bg remains masked.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            d: ['button:#0/dlg-a/dlg-b/b-btn', 'div:#0/dlg-a/dlg-b'],
            o: { '': ['button:#0/bg', 'div:#0/dlg-a'] },
            m: ['button:#0/bg'],
        }));
        assert.equal(h.a11yNodes.get('div:#0/dlg-a'), dlgA);
        assert.equal(dlgA.inert, false);
        assert.equal(dlgA.getAttribute('aria-hidden'), null);
        assert.equal(bg.inert, true);
        assert.equal(bg.getAttribute('aria-hidden'), 'true');
        aBtn.dispatchEvent({ type: 'click', preventDefault() {}, defaultPrevented: false, button: 0 });
        assert.equal(events.filter(e => e.kind === 'a11y_press' && e.path === '#0/dlg-a/a-btn').length, 1);

        // Close modal A: bg restores with identical DOM node.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            d: ['button:#0/dlg-a/a-btn', 'div:#0/dlg-a'],
            o: { '': ['button:#0/bg'] },
            m: [],
        }));
        assert.equal(h.a11yNodes.get('button:#0/bg'), bg);
        assert.equal(bg.inert, false);
        assert.equal(bg.getAttribute('aria-hidden'), null);
        assert.equal(h.a11yMasked.size, 0);
    } finally {
        bridge.destroy(h);
    }
});

test('clamped hidden textarea mirror intercepts copy/cut via syncFieldCopy, forwards Backspace/Delete, and skips unchanged peer/inactive writes', () => {
    const { doc, canvas, h: initialH } = setup();
    bridge.destroy(initialH);
    const events = [];
    const fullText = 'HEAD-' + 'x'.repeat(60000) + '-TAIL';
    const tailSlice = fullText.slice(-512);
    let h;
    h = bridge.mount(canvas, msg => {
        const ev = JSON.parse(msg);
        events.push(ev);
        if (ev.kind === 'field_copy' && ev.key === 'composer') {
            bridge.syncFieldCopy(h, fullText);
        } else if (ev.kind === 'field_cut' && ev.key === 'composer') {
            bridge.syncFieldCopy(h, fullText);
            // Simulate Rust committing the cut and syncing the cleared field synchronously.
            bridge.sync(h, 'composer', '', 0, 0, 0, false, false, 'text', '', '', false, '', '', '', false, '', '', '', false);
        }
    });
    try {
        canvas.focus();
        // Forward clamped selection (anchor = 0, focus = 512, clamped = true).
        bridge.sync(h, 'composer', tailSlice, fullText.length - 512, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.clamped, true);
        assert.equal(h.textarea.value.length, 512);
        assert.deepEqual([h.textarea.selectionStart, h.textarea.selectionEnd, h.textarea.selectionDirection], [0, 512, 'forward']);

        // Repeated sync with same clamped text skips redundant attribute/value writes on inactive fields.
        let removeCalls = 0;
        const origRemove = h.input.removeAttribute.bind(h.input);
        h.input.removeAttribute = name => { removeCalls += 1; return origRemove(name); };
        bridge.sync(h, 'composer', tailSlice, fullText.length - 512, 0, 500, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        assert.equal(removeCalls, 0, 'steady clamped sync must not remove absent attributes on inactive fields');
        h.input.removeAttribute = origRemove;
        assert.deepEqual([h.textarea.selectionStart, h.textarea.selectionEnd], [0, 500]);

        // Backspace and Delete forward as key events while clamped even with a non-empty DOM selection.
        events.length = 0;
        for (const name of ['Backspace', 'Delete']) {
            let prevented = false;
            h.textarea.dispatchEvent({ type: 'keydown', key: name, code: name, isComposing: false, preventDefault() { prevented = true; } });
            assert.equal(prevented, true, `${name} must be prevented when clamped`);
        }
        assert.deepEqual(events.map(e => [e.kind, e.key]), [['key', 'Backspace'], ['key', 'Delete']]);

        // Native DOM `copy` on a clamped field serves the full model selection via syncFieldCopy.
        events.length = 0;
        let copied = '';
        let copyPrevented = false;
        doc.dispatchEvent({
            type: 'copy',
            clipboardData: { setData(mime, data) { if (mime === 'text/plain') copied = data; } },
            preventDefault() { copyPrevented = true; },
        });
        assert.equal(copyPrevented, true);
        assert.equal(copied, fullText);
        assert.deepEqual(events, [{ kind: 'field_copy', key: 'composer' }]);

        // `data-rune-clipboard` target bypasses field clipboard interception.
        events.length = 0;
        let bypassPrevented = false;
        doc.dispatchEvent({
            type: 'copy',
            target: { hasAttribute: name => name === 'data-rune-clipboard' },
            clipboardData: { setData() {} },
            preventDefault() { bypassPrevented = true; },
        });
        assert.equal(bypassPrevented, false);
        assert.deepEqual(events, []);

        // Backward clamped selection preserves direction before cut.
        const headSlice = fullText.slice(0, 512);
        bridge.sync(h, 'composer', headSlice, 0, 512, 0, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        assert.deepEqual([h.textarea.selectionStart, h.textarea.selectionEnd, h.textarea.selectionDirection], [0, 512, 'backward']);

        // Native DOM `cut` serves full text even when Rust synchronously clears & resyncs `h.clamped = false`.
        events.length = 0;
        let cutText = '';
        let cutPrevented = false;
        doc.dispatchEvent({
            type: 'cut',
            clipboardData: { setData(mime, data) { if (mime === 'text/plain') cutText = data; } },
            preventDefault() { cutPrevented = true; },
        });
        assert.equal(cutPrevented, true);
        assert.equal(cutText, fullText);
        assert.equal(h.clamped, false);
        assert.equal(h.textarea.value, '');
        assert.deepEqual(events, [{ kind: 'field_cut', key: 'composer' }]);

        // Unclamped selection leaves native copy/cut untouched.
        bridge.sync(h, 'composer', 'hello', 0, 0, 5, false);
        assert.equal(h.clamped, false);
        events.length = 0;
        let nativePrevented = false;
        doc.dispatchEvent({
            type: 'copy',
            clipboardData: { setData() {} },
            preventDefault() { nativePrevented = true; },
        });
        assert.equal(nativePrevented, false);
        assert.deepEqual(events, []);
    } finally {
        bridge.destroy(h);
    }
});

test('clamped hidden textarea mirror preserves selection bounds on repeating-char replacement and IME cancel', async () => {
    const { doc, canvas, h: initialH } = setup();
    bridge.destroy(initialH);
    const events = [];
    const applyClamped = (doc, ev, clampedStart, clampedEnd, selA, selB) => {
        if (ev.kind !== 'edit') return doc;
        const a = ev.start, b = ev.end;
        const expStart = clampedStart && a === 0 && selA < ev.base && ev.base + b === selB;
        const expEnd = clampedEnd && b === ev.expected.length && selB > ev.base + ev.expected.length && ev.base + a === selA;
        const from = expStart ? selA : ev.base + a;
        const to = expEnd ? selB : ev.base + b;
        return doc.slice(0, from) + ev.text + doc.slice(to);
    };
    const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)));
    try {
        canvas.focus();
        const full = 'a'.repeat(20_000);
        const tail = full.slice(-512);
        const base = full.length - 512;

        // 1. Select-all of "a".repeat(20_000) and type "a" or "b" -> final text is "a" / "b".
        for (const ch of ['a', 'b']) {
            bridge.sync(h, 'composer', tail, base, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
            events.length = 0;
            h.textarea.value = ch;
            h.textarea.setSelectionRange(1, 1);
            h.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', data: ch, isComposing: false });
            assert.equal(events.length, 1);
            assert.equal(events[0].kind, 'edit');
            assert.equal(events[0].start, 0);
            assert.equal(events[0].end, 512);
            assert.equal(events[0].text, ch);
            assert.equal(applyClamped(full, events[0], true, false, 0, 20_000), ch);
        }

        // 2. IME compositionend committing "a" over select-all of "a".repeat(20_000) -> "a".
        bridge.sync(h, 'composer', tail, base, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'a';
        h.textarea.setSelectionRange(1, 1);
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'a' });
        await Promise.resolve();
        assert.deepEqual(
            events.map(e => [e.kind, e.start, e.end, e.text]),
            [['preedit', 0, 512, 'a']],
        );
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'a' });
        const commitEv = events.find(e => e.kind === 'edit');
        assert.ok(commitEv);
        assert.equal(commitEv.start, 0);
        assert.equal(commitEv.end, 512);
        assert.equal(commitEv.text, 'a');
        assert.equal(applyClamped(full, commitEv, true, false, 0, 20_000), 'a');

        // 3. Backward clamped selection: HEAD + "a".repeat(20_000) + TAIL, typing "a" keeps end == 516 and start == 4.
        const backSlice = 'HEAD' + 'a'.repeat(512);
        bridge.sync(h, 'composer', backSlice, 0, 516, 4, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        events.length = 0;
        h.textarea.value = 'HEADa';
        h.textarea.setSelectionRange(5, 5);
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertText', data: 'a', isComposing: false });
        assert.equal(events[0].start, 4);
        assert.equal(events[0].end, 516);
        assert.equal(events[0].text, 'a');

        // 4. Edit outside the clamped selection still diffs minimally instead of wiping the selection.
        const outerSlice = 'a'.repeat(100) + 'teh';
        bridge.sync(h, 'composer', outerSlice, 5000, 0, 100, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        events.length = 0;
        h.textarea.value = 'a'.repeat(100) + 'the';
        h.textarea.setSelectionRange(103, 103);
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertReplacementText', data: 'the', isComposing: false });
        assert.equal(events[0].start, 101);
        assert.equal(events[0].end, 103);
        assert.equal(events[0].text, 'he');

        // 5. Cancelled compositionend restoring original DOM value keeps h.clamped, emits a no-op
        //    edit with restored slice endpoints, and reselects the mirror range even if collapsed.
        for (const collapse of [false, true]) {
            bridge.sync(h, 'composer', tail, base, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
            h.textarea.dispatchEvent({ type: 'compositionstart' });
            h.textarea.value = 'あ';
            h.textarea.setSelectionRange(1, 1);
            h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'あ' });
            await Promise.resolve();
            events.length = 0;
            h.textarea.value = tail;
            if (!collapse) h.textarea.setSelectionRange(0, 512, 'forward');
            h.textarea.dispatchEvent({ type: 'compositionend', data: '' });
            const cancelEv = events.find(e => e.kind === 'edit');
            assert.ok(cancelEv);
            assert.equal(cancelEv.start, cancelEv.end);
            assert.equal(cancelEv.text, '');
            assert.equal(cancelEv.cancel, true);
            assert.equal(cancelEv.anchor, 0);
            assert.equal(cancelEv.focus, 512);
            assert.equal(h.clamped, true);
            assert.deepEqual([h.textarea.selectionStart, h.textarea.selectionEnd], [0, 512]);
        }

        // 6. Genuine commit/paste/input of the exact 512 mirrored 'a's over 20,000 'a's emits a
        //    full 0..512 replacement (not a cancel/no-op) so Rust shrinks 20,000 -> 512.
        for (const mode of ['compositionend', 'insertFromPaste', 'insertText']) {
            bridge.sync(h, 'composer', tail, base, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
            events.length = 0;
            if (mode === 'compositionend') {
                h.textarea.dispatchEvent({ type: 'compositionstart' });
                h.textarea.value = tail;
                h.textarea.setSelectionRange(512, 512);
                h.textarea.dispatchEvent({ type: 'compositionupdate', data: tail });
                await Promise.resolve();
                events.length = 0;
                h.textarea.dispatchEvent({ type: 'compositionend', data: tail });
            } else {
                h.textarea.value = tail;
                h.textarea.setSelectionRange(512, 512);
                h.textarea.dispatchEvent({ type: 'input', inputType: mode, data: mode === 'insertText' ? tail : null, isComposing: false });
            }
            const ev = events.find(e => e.kind === 'edit');
            assert.ok(ev, `${mode} must emit edit`);
            assert.equal(ev.cancel, undefined);
            assert.equal(ev.start, 0);
            assert.equal(ev.end, 512);
            assert.equal(ev.text, tail);
            assert.equal(h.clamped, false);
            assert.equal(applyClamped(full, ev, true, false, 0, 20_000).length, 512);
        }

        // 7. Pre-preedit collapsed selectionchange after compositionstart must not overwrite the
        //    clamped selection or compRange before an identical 512-char commit.
        bridge.sync(h, 'composer', tail, base, 0, 512, false, false, 'text', '', '', false, '', '', '', false, '', '', '', true);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = tail;
        h.textarea.setSelectionRange(512, 512);
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0, 'pre-preedit selectionchange must not emit selection on clamped range');
        assert.deepEqual(h.selection, [0, 512, 'forward']);
        assert.equal(h.compRange, null);
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: tail });
        await Promise.resolve();
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionend', data: tail });
        const clampedCommit = events.find(e => e.kind === 'edit');
        assert.ok(clampedCommit, 'clamped commit after pre-preedit selectionchange must emit edit');
        assert.equal(clampedCommit.cancel, undefined);
        assert.equal(clampedCommit.start, 0);
        assert.equal(clampedCommit.end, 512);
        assert.equal(clampedCommit.text, tail);
        assert.equal(h.clamped, false);
        assert.equal(applyClamped(full, clampedCommit, true, false, 0, 20_000).length, 512);
    } finally {
        bridge.destroy(h);
    }
});
test('embedded canvas inside a ShadowRoot mounts mirror/fields/layers/styles into the shadow root, syncs ResizeObserver box, fullscreens host, and cleans up (#6517)', () => {
    const origResizeObserver = globalThis.ResizeObserver;
    const origGetComputedStyleDesc = Object.getOwnPropertyDescriptor(globalThis, 'getComputedStyle');
    const observers = [];
    class FakeResizeObserver {
        constructor(cb) {
            this.cb = cb;
            this.observed = [];
            this.disconnected = false;
            observers.push(this);
        }
        observe(el) { this.observed.push(el); }
        disconnect() { this.disconnected = true; }
        trigger() { this.cb(); }
    }
    const makeShadowRoot = host => {
        const sr = {
            nodeType: 11,
            host,
            children: [],
            fullscreenElement: null,
            activeElement: null,
            append(...nodes) {
                for (const node of nodes) {
                    if (node.parentNode) node.remove();
                    node.parentElement = null;
                    node.parentNode = sr;
                    node.getRootNode = () => sr;
                    node.remove = () => {
                        const i = sr.children.indexOf(node);
                        if (i >= 0) sr.children.splice(i, 1);
                        node.parentNode = null;
                        node.parentElement = null;
                    };
                    Object.defineProperty(node, 'nextSibling', {
                        configurable: true,
                        get() {
                            const i = sr.children.indexOf(node);
                            return i >= 0 ? (sr.children[i + 1] ?? null) : null;
                        },
                    });
                    Object.defineProperty(node, 'nextElementSibling', {
                        configurable: true,
                        get() {
                            const i = sr.children.indexOf(node);
                            return i >= 0 ? (sr.children[i + 1] ?? null) : null;
                        },
                    });
                    sr.children.push(node);
                }
            },
            insertBefore(node, ref) {
                if (node.parentNode) node.remove();
                sr.append(node);
                const cur = sr.children.indexOf(node);
                if (cur >= 0) sr.children.splice(cur, 1);
                const i = ref ? sr.children.indexOf(ref) : -1;
                if (i >= 0) sr.children.splice(i, 0, node);
                else sr.children.push(node);
                return node;
            },
            contains(node) {
                if (sr.children.includes(node)) return true;
                return sr.children.some(c => typeof c.contains === 'function' && c.contains(node));
            },
        };
        return sr;
    };

    try {
        globalThis.ResizeObserver = FakeResizeObserver;
        const { doc, body } = installDom({ platform: 'Linux x86_64' });
        const head = doc.head;
        const host = doc.createElement('div');
        body.append(host);
        const shadowRoot = makeShadowRoot(host);
        host.shadowRoot = shadowRoot;

        Object.defineProperty(globalThis, 'getComputedStyle', {
            configurable: true,
            value: el => {
                if (el === shadowRoot || el?.nodeType === 11) {
                    throw new TypeError('getComputedStyle cannot be called on a ShadowRoot');
                }
                return { position: el.style?.position || 'static' };
            },
        });

        // 1. Direct child of ShadowRoot (canvas.parentElement === null, parentNode === shadowRoot).
        const canvas = doc.createElement('canvas');
        canvas.id = 'island';
        canvas.offsetLeft = 10;
        canvas.offsetTop = 12;
        canvas.offsetWidth = 300;
        canvas.offsetHeight = 160;
        shadowRoot.append(canvas);
        assert.equal(canvas.parentElement, null);
        assert.equal(canvas.parentNode, shadowRoot);

        const fsCalls = [];
        doc.fullscreenEnabled = true;
        doc.fullscreenElement = null;
        doc.documentElement.requestFullscreen = () => { fsCalls.push('doc'); };
        host.requestFullscreen = () => { fsCalls.push('host'); return Promise.resolve(); };

        const events = [];
        const h = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), true, false, false);
        try {
            assert.equal(host.style.position, 'relative', 'shadow host becomes positioned containing block');
            assert.ok(shadowRoot.children.includes(h.a11y), 'a11y mirror mounts inside shadow root');
            assert.ok(shadowRoot.children.includes(h.textarea), 'hidden textarea mounts inside shadow root');
            assert.ok(shadowRoot.children.includes(h.form), 'hidden form mounts inside shadow root');
            assert.equal(body.children.includes(h.a11y), false);
            assert.equal(body.children.includes(h.textarea), false);
            assert.equal(body.children.includes(h.form), false);
            assert.ok(h.a11y.style.cssText.includes('position:absolute'));

            // ResizeObserver observes the canvas and syncEmbeddedMirrorBox updates overlay dimensions.
            assert.equal(observers.length, 1);
            assert.deepEqual(observers[0].observed, [canvas]);
            assert.equal(h.a11y.style.width, '300px');
            assert.equal(h.a11y.style.height, '160px');
            canvas.offsetWidth = 420;
            canvas.offsetHeight = 200;
            observers[0].trigger();
            assert.equal(h.a11y.style.width, '420px');
            assert.equal(h.a11y.style.height, '200px');

            // focusContainer, webImages, nativeViews, and nativeViewStyle mount inside shadowRoot.
            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Ok', r: [0, 0, 40, 20] }));
            assert.ok(shadowRoot.children.includes(h.focusContainer));
            assert.equal(h.focusContainer.style.width, '420px');

            bridge.syncWebImages(h, JSON.stringify([
                { id: '1', u: 'https://cdn.example.com/a.png', r: [0, 0, 20, 20] },
            ]));
            assert.ok(shadowRoot.children.includes(h.webImages));
            assert.ok(shadowRoot.children.indexOf(h.webImages) < shadowRoot.children.indexOf(h.a11y));

            bridge.attachNativeView(h, 'nv1', doc.createElement('div'), doc.createElement('div'));
            assert.ok(shadowRoot.children.includes(h.nativeViews));
            assert.ok(shadowRoot.children.includes(h.nativeViewStyle));
            assert.equal(head.children.includes(h.nativeViewStyle), false);

            // Fullscreen targets shadow host (not ShadowRoot) and detects host or inner shadow fullscreen.
            bridge.setFullScreen(h, true);
            assert.deepEqual(fsCalls, ['host']);
            doc.fullscreenElement = host;
            doc.dispatchEvent({ type: 'fullscreenchange' });
            assert.deepEqual(events.filter(e => e.kind === 'fullscreen'), [{ kind: 'fullscreen', active: true }]);

            events.length = 0;
            doc.fullscreenElement = host;
            shadowRoot.fullscreenElement = canvas;
            doc.dispatchEvent({ type: 'fullscreenchange' });
            assert.deepEqual(events.filter(e => e.kind === 'fullscreen'), []);

            doc.fullscreenElement = null;
            shadowRoot.fullscreenElement = null;
            doc.dispatchEvent({ type: 'fullscreenchange' });
            assert.deepEqual(events.filter(e => e.kind === 'fullscreen'), [{ kind: 'fullscreen', active: false }]);
        } finally {
            bridge.destroy(h);
        }
        assert.equal(observers[0].disconnected, true);
        assert.deepEqual(shadowRoot.children, [canvas], 'destroy removes all bridge nodes from shadow root');

        // 2. Canvas inside a wrapper element inside a ShadowRoot: wrapper is styled/fullscreened,
        //    while hidden fields stay in the shadow root.
        const wrapper = doc.createElement('div');
        wrapper.requestFullscreen = () => { fsCalls.push('wrapper'); return Promise.resolve(); };
        shadowRoot.append(wrapper);
        const nested = doc.createElement('canvas');
        nested.getRootNode = () => shadowRoot;
        wrapper.append(nested);
        fsCalls.length = 0;
        const hNested = bridge.mount(nested, () => {}, true, false, false);
        try {
            assert.equal(wrapper.style.position, 'relative');
            assert.equal(hNested.a11y.parentElement, wrapper);
            assert.ok(shadowRoot.children.includes(hNested.textarea));
            bridge.setFullScreen(hNested, true);
            assert.deepEqual(fsCalls, ['wrapper']);
        } finally {
            bridge.destroy(hNested);
        }

        // 3. Detached canvas (getRootNode() === canvas) still falls back to position:fixed on body.
        const detached = doc.createElement('canvas');
        detached.getRootNode = () => detached;
        const hDet = bridge.mount(detached, () => {}, true, false, false);
        try {
            assert.ok(hDet.a11y.style.cssText.includes('position:fixed'));
            assert.ok(body.children.includes(hDet.a11y));
        } finally {
            bridge.destroy(hDet);
        }
    } finally {
        globalThis.ResizeObserver = origResizeObserver;
        if (origGetComputedStyleDesc) Object.defineProperty(globalThis, 'getComputedStyle', origGetComputedStyleDesc);
        else delete globalThis.getComputedStyle;
    }
});

test('shadow DOM activeElement resolves across select, copy, sync mirror focus, and auto-textbox handoff', () => {
    const { doc, body } = installDom({ platform: 'Linux x86_64' });
    const host = doc.createElement('div');
    body.append(host);
    const shadowRoot = {
        nodeType: 11,
        host,
        children: [],
        activeElement: null,
        fullscreenElement: null,
        append(...nodes) {
            for (const node of nodes) {
                if (node.parentNode) node.remove();
                node.parentElement = null;
                node.parentNode = shadowRoot;
                node.getRootNode = () => shadowRoot;
                const origFocus = node.focus?.bind(node);
                node.focus = opts => {
                    origFocus?.(opts);
                    doc.activeElement = host;
                    shadowRoot.activeElement = node;
                };
                node.remove = () => {
                    const i = shadowRoot.children.indexOf(node);
                    if (i >= 0) shadowRoot.children.splice(i, 1);
                    node.parentNode = null;
                };
                shadowRoot.children.push(node);
            }
        },
        insertBefore(node, ref) {
            shadowRoot.append(node);
            const cur = shadowRoot.children.indexOf(node);
            if (cur >= 0) shadowRoot.children.splice(cur, 1);
            const i = ref ? shadowRoot.children.indexOf(ref) : -1;
            if (i >= 0) shadowRoot.children.splice(i, 0, node);
            else shadowRoot.children.push(node);
            return node;
        },
        contains(node) {
            return shadowRoot.children.includes(node)
                || shadowRoot.children.some(c => typeof c.contains === 'function' && c.contains(node));
        },
    };
    host.shadowRoot = shadowRoot;

    const canvas = doc.createElement('canvas');
    shadowRoot.append(canvas);
    const events = [];
    const h = bridge.mount(canvas, json => events.push(JSON.parse(json)), true, false, false, 'data-testid', true);
    try {
        // 1. Copy event sees canvas focused inside ShadowRoot while document.activeElement is host.
        bridge.syncCopy(h, 'shadow-secret');
        doc.activeElement = host;
        shadowRoot.activeElement = canvas;
        let copied = null;
        let prevented = false;
        doc.dispatchEvent({
            type: 'copy',
            target: host,
            clipboardData: { setData: (t, v) => { if (t === 'text/plain') copied = v; } },
            preventDefault: () => { prevented = true; },
        });
        assert.equal(copied, 'shadow-secret');
        assert.equal(prevented, true);

        // 2. Select event on hidden textarea inside ShadowRoot emits selection while doc.activeElement is host.
        h.key = 'name';
        h.field = h.textarea;
        h.base = 0;
        h.value = 'hello';
        h.domValue = 'hello';
        h.textarea.value = 'hello';
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 4;
        doc.activeElement = host;
        shadowRoot.activeElement = h.textarea;
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'select', target: h.textarea });
        const sel = events.find(e => e.kind === 'select' || e.kind === 'selection');
        assert.ok(sel, `expected selection event, got ${JSON.stringify(events)}`);

        // 3. Automation mirror field focus inside ShadowRoot sets h.domFocused during sync & handoff.
        const mirror = doc.createElement('input');
        mirror.getRootNode = () => shadowRoot;
        mirror.focus = () => {
            doc.activeElement = host;
            shadowRoot.activeElement = mirror;
        };
        mirror._autoTextbox = true;
        h.a11yByPath.set('name', mirror);
        h.a11y.append(mirror);
        h.domFocused = false;
        doc.activeElement = host;
        shadowRoot.activeElement = h.textarea;
        bridge.sync(h, 'name', 'hello', 0, 0, 5, false, true);
        assert.equal(shadowRoot.activeElement, mirror);
        assert.equal(h.domFocused, true);

        // 4. syncA11y auto-textbox handoff transfers focus from hidden textarea inside ShadowRoot.
        doc.activeElement = host;
        shadowRoot.activeElement = h.textarea;
        h.key = 'name2';
        h.a11yByPath.clear();
        bridge.syncA11y(h, JSON.stringify([{ k: 'textbox', g: 'input', p: 'name2', o: 'textbox', t: 'Name', v: '', r: [0, 0, 100, 24] }]));
        const created = h.a11yByPath.get('name2');
        assert.ok(created && created._autoTextbox);
        assert.equal(doc.activeElement === created || shadowRoot.activeElement === created, true);
    } finally {
        bridge.destroy(h);
    }
});

test('focusA11y clears all stale syncFieldA11y ARIA attributes from activeText when moving to proxy controls', () => {
    const { h } = setup();
    try {
        const staleAttrs = [
            'aria-description',
            'aria-roledescription',
            'aria-disabled',
            'aria-readonly',
            'aria-invalid',
            'aria-required',
            'aria-placeholder',
            'aria-current',
            'aria-keyshortcuts',
            'aria-multiline',
            'data-testid',
        ];
        const richTextbox = {
            o: 'textbox',
            t: 'Email',
            d: 'Enter a valid email address',
            rd: 'email input',
            dis: true,
            ro: true,
            inv: true,
            rq: true,
            ph: 'ada@example.com',
            ac: 'both',
            cu: 'true',
            ks: 'Control+E',
            ml: true,
            ti: 'email-field',
        };

        // 1. Textarea -> editable combobox option (activeText stays focused and owns aria-activedescendant).
        bridge.focusA11y(h, JSON.stringify(richTextbox));
        for (const attr of staleAttrs) {
            assert.notEqual(h.textarea.getAttribute(attr), null, `expected ${attr} on focused textarea`);
        }
        assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'both');

        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Apple', f: 'Search fruit', fac: 'list', te: true }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Search fruit');
        assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'list');
        for (const attr of staleAttrs) {
            assert.equal(h.textarea.getAttribute(attr), null, `stale ${attr} leaked onto textarea`);
        }

        // 2. Textarea -> plain canvas button (also clears f.fti and aria-autocomplete, resets label).
        bridge.focusA11y(h, JSON.stringify(richTextbox));
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Submit' }));
        assert.equal(h.textarea.getAttribute('aria-label'), 'Text input');
        assert.equal(h.textarea.getAttribute('aria-autocomplete'), null);
        for (const attr of staleAttrs) {
            assert.equal(h.textarea.getAttribute(attr), null, `stale ${attr} leaked onto textarea on button focus`);
        }

        // 3. Single-line <input> -> editable searchbox proxy (preserves fti/fac overrides when supplied).
        h.field = h.input;
        bridge.focusA11y(h, JSON.stringify({ ...richTextbox, ml: false }));
        assert.equal(h.input.getAttribute('aria-invalid'), 'true');
        assert.equal(h.input.getAttribute('aria-required'), 'true');
        bridge.focusA11y(h, JSON.stringify({ o: 'searchbox', t: 'Filter', f: 'Filter', te: true, fti: 'filter-box' }));
        assert.equal(h.input.getAttribute('aria-label'), 'Filter');
        assert.equal(h.input.getAttribute('data-testid'), 'filter-box');
        assert.equal(h.input.getAttribute('aria-autocomplete'), null);
        for (const attr of staleAttrs) {
            if (attr === 'data-testid') continue;
            assert.equal(h.input.getAttribute(attr), null, `stale ${attr} leaked onto input`);
        }

        // 4. Unchanged arrow-key navigation across combobox options keeps fti/aria-autocomplete without churning.
        h.field = h.textarea;
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Alpha', f: 'Commands', fac: 'list', fti: 'cmd', te: true }));
        let acWrites = 0;
        let tiWrites = 0;
        const origSet = h.textarea.setAttribute.bind(h.textarea);
        const origRemove = h.textarea.removeAttribute.bind(h.textarea);
        h.textarea.setAttribute = (k, v) => { if (k === 'aria-autocomplete') acWrites++; if (k === 'data-testid') tiWrites++; return origSet(k, v); };
        h.textarea.removeAttribute = k => { if (k === 'aria-autocomplete') acWrites++; if (k === 'data-testid') tiWrites++; return origRemove(k); };
        bridge.focusA11y(h, JSON.stringify({ o: 'option', t: 'Beta', f: 'Commands', fac: 'list', fti: 'cmd', te: true }));
        assert.equal(acWrites, 0, 'unchanged aria-autocomplete must not churn DOM');
        assert.equal(tiWrites, 0, 'unchanged data-testid must not churn DOM');

        // 5. Same-owner textbox highlighting its own suggestion preserves aria-required, aria-invalid,
        //    and description attributes (while clearing aria-keyshortcuts), then clears once focus
        //    moves to a different field key or non-editable control.
        h.textarea.setAttribute = origSet;
        h.textarea.removeAttribute = origRemove;
        bridge.sync(h, '#0/email', 'ada', 0, 3, 3, false);
        bridge.focusA11y(h, JSON.stringify(richTextbox));
        h.textarea.setAttribute('aria-describedby', 'email-err');
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'ada@example.com',
            f: 'Email',
            fac: 'list',
            fti: 'email-field',
            te: true,
        }));
        assert.equal(h.textarea.getAttribute('aria-required'), 'true', 'same owner must keep aria-required');
        assert.equal(h.textarea.getAttribute('aria-invalid'), 'true', 'same owner must keep aria-invalid');
        assert.equal(h.textarea.getAttribute('aria-description'), 'Enter a valid email address', 'same owner must keep aria-description');
        assert.equal(h.textarea.getAttribute('aria-describedby'), 'email-err', 'same owner must keep aria-describedby');
        assert.equal(h.textarea.getAttribute('aria-placeholder'), 'ada@example.com', 'same owner must keep aria-placeholder');
        assert.equal(h.textarea.getAttribute('aria-autocomplete'), 'list');
        assert.equal(h.textarea.getAttribute('data-testid'), 'email-field');
        assert.equal(h.textarea.getAttribute('aria-keyshortcuts'), null, 'active descendant clears aria-keyshortcuts');

        // Navigating to a second suggestion of the same owner continues preserving its semantics.
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'grace@example.com',
            f: 'Email',
            fac: 'list',
            fti: 'email-field',
            te: true,
        }));
        assert.equal(h.textarea.getAttribute('aria-required'), 'true');
        assert.equal(h.textarea.getAttribute('aria-invalid'), 'true');
        assert.equal(h.textarea.getAttribute('aria-description'), 'Enter a valid email address');

        // Geometry-only update on the same field key and payload hits the early return without flipping focusTurn.
        const turnBeforeScroll = h.focusTurn;
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'grace@example.com',
            f: 'Email',
            fac: 'list',
            fti: 'email-field',
            te: true,
            r: [0, 12, 120, 20],
        }));
        assert.equal(h.focusTurn, turnBeforeScroll, 'same-owner geometry update must not flip focusTurn');
        assert.equal(h.textarea.getAttribute('aria-required'), 'true');

        // Moving to a different field key with the exact same proxy payload and DOM owner (h.textarea)
        // must not early-return and must clear the prior field's stale ARIA attributes.
        const sharedOptionPayload = JSON.stringify({
            o: 'option',
            t: 'grace@example.com',
            f: 'Email',
            fac: 'list',
            fti: 'email-field',
            te: true,
            r: [0, 12, 120, 20],
        });
        bridge.sync(h, '#0/other-email', '', 0, 0, 0, false);
        bridge.focusA11y(h, sharedOptionPayload);
        assert.equal(h.textarea.getAttribute('aria-required'), null, 'different owner with identical payload must clear aria-required');
        assert.equal(h.textarea.getAttribute('aria-invalid'), null, 'different owner with identical payload must clear aria-invalid');
        assert.equal(h.textarea.getAttribute('aria-description'), null, 'different owner with identical payload must clear aria-description');

        // Even when h.key changes without an intermediate sync(), focusFieldKey still prevents skipping cleanup.
        bridge.sync(h, '#0/email-a', '', 0, 0, 0, false);
        bridge.focusA11y(h, JSON.stringify(richTextbox));
        bridge.focusA11y(h, sharedOptionPayload);
        assert.equal(h.textarea.getAttribute('aria-required'), 'true');
        h.key = '#0/email-b';
        bridge.focusA11y(h, sharedOptionPayload);
        assert.equal(h.textarea.getAttribute('aria-required'), null, 'direct key change with identical payload must clear aria-required');
        assert.equal(h.textarea.getAttribute('aria-invalid'), null);
        assert.equal(h.textarea.getAttribute('aria-description'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('applyA11yItem clears stale textContent/_sig, textbox listeners/tabIndex on noContent transitions, and stale main tabindex', () => {
    const { h, events: sent } = setup();
    const installDomTextContent = node => {
        const initial = node.textContent;
        delete node.textContent;
        const readText = cur => {
            if (cur.tagName === '#TEXT') return String(cur.textContent ?? '');
            if (cur !== node && Object.prototype.hasOwnProperty.call(cur, 'textContent')) {
                return String(cur.textContent ?? '') + cur.children.map(readText).join('');
            }
            return cur.children.map(readText).join('');
        };
        Object.defineProperty(node, 'textContent', {
            configurable: true,
            get() { return readText(node); },
            set(value) {
                const str = value == null ? '' : String(value);
                node.replaceChildren(...(str ? [document.createTextNode(str)] : []));
            },
        });
        if (initial !== undefined) node.textContent = initial;
    };
    try {
        // 1. Reused div transitioning from non-automation textbox to image/group/progressbar clears
        //    old text, _sig, textbox click/focus listeners, and tabIndex.
        h.page = true;
        bridge.syncA11y(h, JSON.stringify([
            { k: 'textbox', p: '#0/slot', r: [0, 0, 120, 24], o: 'textbox', t: 'Note', v: 'draft value' },
        ]));
        const slot = h.a11yNodes.get('div:#0/slot');
        installDomTextContent(slot);
        assert.equal(slot.textContent, 'draft value');
        assert.equal(slot._textboxBound, true);
        assert.equal(slot.tabIndex, 0);

        sent.length = 0;
        let prevented = false;
        slot.dispatchEvent({ type: 'click', preventDefault() { prevented = true; } });
        assert.equal(prevented, true);
        assert.deepEqual(sent.filter(m => m.kind === 'a11y_press'), [{ kind: 'a11y_press', path: '#0/slot' }]);

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'image', p: '#0/slot', r: [0, 0, 120, 24], t: 'Preview' }],
        }));
        assert.equal(h.a11yNodes.get('div:#0/slot'), slot);
        assert.equal(slot.getAttribute('role'), 'img');
        assert.equal(slot.getAttribute('aria-label'), 'Preview');
        assert.equal(slot.textContent, '', 'stale textbox text must be cleared on image transition');
        assert.equal(slot._textboxBound, false, 'image transition must clear _textboxBound');
        assert.equal(slot.getAttribute('tabindex'), null, 'image transition must remove tabindex attribute');
        assert.equal(slot.tabIndex, -1, 'image transition must reset tabIndex to -1');
        assert.equal(slot.listeners.get('click')?.length ?? 0, 0, 'image transition must remove textbox click listener');
        assert.equal(slot.listeners.get('focus')?.length ?? 0, 0, 'image transition must remove textbox focus listener');

        sent.length = 0;
        prevented = false;
        slot.dispatchEvent({ type: 'click', preventDefault() { prevented = true; } });
        slot.dispatchEvent({ type: 'focus' });
        assert.equal(prevented, false, 'former textbox click handler must not preventDefault');
        assert.deepEqual(sent.filter(m => m.kind === 'a11y_press'), [], 'former textbox handlers must not fire on image');

        // Reverting back to textbox with the identical value must repopulate textContent and rebind listeners.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'textbox', p: '#0/slot', r: [0, 0, 120, 24], o: 'textbox', t: 'Note', v: 'draft value' }],
        }));
        assert.equal(slot.textContent, 'draft value');
        assert.equal(slot._textboxBound, true);
        assert.equal(slot.tabIndex, 0);
        sent.length = 0;
        slot.dispatchEvent({ type: 'focus' });
        assert.deepEqual(sent.filter(m => m.kind === 'a11y_press'), [{ kind: 'a11y_press', path: '#0/slot' }]);

        // Transitioning from textbox to a scrolled group clears stale direct text and listeners
        // without dropping _scrollContent; real DOM textContent reflects only the descendant 'Child'.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', p: '#0/slot', r: [0, 0, 120, 80], sc: [0, 12] },
                { k: 'text', p: '#0/slot/0', r: [0, 0, 100, 20], t: 'Child' },
            ],
            o: { 'div:#0/slot': ['p:#0/slot/0'] },
        }));
        assert.ok(slot._scrollContent, 'scroll content wrapper must survive textbox -> group transition');
        assert.deepEqual(slot.children, [slot._scrollContent], 'group host must drop stale direct text node and keep only _scrollContent');
        assert.equal(slot.textContent, 'Child', 'real DOM textContent must contain only descendant text');
        assert.equal(slot._scrollContent.firstElementChild?.textContent, 'Child');
        assert.equal(slot._textboxBound, false);
        assert.equal(slot.getAttribute('tabindex'), null);
        assert.equal(slot.tabIndex, -1);
        sent.length = 0;
        prevented = false;
        slot.dispatchEvent({ type: 'click', target: slot._scrollContent.firstElementChild, preventDefault() { prevented = true; } });
        assert.equal(prevented, false, 'bubbled child click must not trigger former textbox handler');
        assert.deepEqual(sent.filter(m => m.kind === 'a11y_press'), []);

        // Transitioning from textbox -> progressbar also clears textbox listeners and tabIndex.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'textbox', p: '#0/slot', r: [0, 0, 120, 24], o: 'textbox', t: 'Note', v: 'x' }],
        }));
        assert.equal(slot._textboxBound, true);
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'progressbar', p: '#0/slot', r: [0, 0, 120, 8], t: 'Loading', rg: [0, 100, 50] }],
        }));
        assert.equal(slot._textboxBound, false);
        assert.equal(slot.getAttribute('tabindex'), null);
        assert.equal(slot.tabIndex, -1);
        assert.equal(slot.listeners.get('click')?.length ?? 0, 0);
        assert.equal(slot.listeners.get('focus')?.length ?? 0, 0);

        // 2. Div losing role="main" while keeping its id clears the tabindex="-1" added for skip links.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/pane', r: [0, 0, 300, 200], o: 'main', i: 'primary' },
        ]));
        const pane = h.a11yNodes.get('div:#0/pane');
        assert.equal(pane.getAttribute('tabindex'), '-1');

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', p: '#0/pane', r: [0, 0, 300, 200], o: 'region', i: 'primary' }],
        }));
        assert.equal(pane.getAttribute('role'), 'region');
        assert.equal(pane.getAttribute('id'), 'primary');
        assert.equal(pane.getAttribute('tabindex'), null, 'stale tabindex="-1" must clear when leaving role=main');
    } finally {
        bridge.destroy(h);
    }
});

test('focusA11y syncs and clears aria-busy, aria-haspopup, aria-controls, and aria-owns on focused text fields', () => {
    const { h } = setup();
    try {
        // 1. Plain focused textarea receives b/hp/ct/ow and clears them when omitted.
        bridge.sync(h, '#0/search', 'ru', 0, 2, 2, false);
        bridge.focusA11y(h, JSON.stringify({
            o: 'textbox',
            t: 'Search',
            b: true,
            hp: 'listbox',
            ct: 'results-list',
            ow: 'results-list helper-tip',
        }));
        assert.equal(h.textarea.getAttribute('aria-busy'), 'true');
        assert.equal(h.textarea.getAttribute('aria-haspopup'), 'listbox');
        assert.equal(h.textarea.getAttribute('aria-controls'), 'results-list');
        assert.equal(h.textarea.getAttribute('aria-owns'), 'results-list helper-tip');

        // 2. Same-owner suggestion highlighting preserves b/hp/ct and merges focusContainer id into aria-owns.
        const cid = h.focusContainer.id;
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'Rune',
            f: 'Search',
            fac: 'list',
            te: true,
        }));
        assert.equal(h.textarea.getAttribute('aria-busy'), 'true');
        assert.equal(h.textarea.getAttribute('aria-haspopup'), 'listbox');
        assert.equal(h.textarea.getAttribute('aria-controls'), 'results-list');
        assert.equal(h.textarea.getAttribute('aria-owns'), `results-list helper-tip ${cid}`);

        // 3. Returning to plain textbox removes focusContainer id while keeping f.ow tokens.
        bridge.focusA11y(h, JSON.stringify({
            o: 'textbox',
            t: 'Search',
            hp: 'listbox',
            ct: 'results-list',
            ow: 'results-list helper-tip',
        }));
        assert.equal(h.textarea.getAttribute('aria-busy'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), 'results-list helper-tip');

        // 4. Switching to a different field's editable option clears prior f.ow/hp/ct while keeping focusContainer id.
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'Rune',
            f: 'Search',
            fac: 'list',
            te: true,
        }));
        bridge.sync(h, '#0/other', '', 0, 0, 0, false);
        bridge.focusA11y(h, JSON.stringify({
            o: 'option',
            t: 'Other',
            f: 'Other',
            fac: 'list',
            te: true,
        }));
        assert.equal(h.textarea.getAttribute('aria-haspopup'), null);
        assert.equal(h.textarea.getAttribute('aria-controls'), null);
        assert.equal(h.textarea.getAttribute('aria-owns'), cid);

        // 5. Moving to a canvas button removes focusContainer id from textarea too.
        bridge.sync(h, '', '', 0, 0, 0, false);
        bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Close' }));
        assert.equal(h.textarea.getAttribute('aria-owns'), null);

        // 6. Single-line input and password field also sync and clear b/hp/ct/ow.
        bridge.sync(h, '#0/email', '', 0, 0, 0, false, true, 'email');
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Email', b: true, hp: 'menu', ct: 'm1', ow: 'm1' }));
        assert.equal(h.input.getAttribute('aria-busy'), 'true');
        assert.equal(h.input.getAttribute('aria-haspopup'), 'menu');
        assert.equal(h.input.getAttribute('aria-controls'), 'm1');
        assert.equal(h.input.getAttribute('aria-owns'), 'm1');

        bridge.sync(h, '#0/pw', '', 0, 0, 0, true);
        bridge.focusA11y(h, JSON.stringify({ o: 'textbox', t: 'Password', sec: true, b: true, ct: 'pw-rules', ow: 'pw-rules' }));
        assert.equal(h.input.getAttribute('aria-busy'), null);
        assert.equal(h.input.getAttribute('aria-owns'), null);
        assert.equal(h.password.getAttribute('aria-busy'), 'true');
        assert.equal(h.password.getAttribute('aria-controls'), 'pw-rules');
        assert.equal(h.password.getAttribute('aria-owns'), 'pw-rules');

        bridge.focusA11y(h, '');
        assert.equal(h.password.getAttribute('aria-busy'), null);
        assert.equal(h.password.getAttribute('aria-controls'), null);
        assert.equal(h.password.getAttribute('aria-owns'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('ensureA11yNode replaces mismatched tag in place without detaching and preserves focus only when active', () => {
    const { doc, canvas, events, h } = setup();
    bridge.destroy(h);
    const ha = bridge.mount(canvas, msg => events.push(JSON.parse(msg)), false, false, false, 'data-testid', true);
    try {
        // Automation mode with omitted item.g: key is div:#0/field, domTag flips input <-> textarea via item.ml.
        bridge.syncA11y(ha, JSON.stringify([
            { k: 'text', p: '#0/before', r: [0, 0, 80, 20], t: 'Before' },
            { k: 'textbox', p: '#0/field', r: [0, 24, 160, 24], o: 'textbox', t: 'Bio', v: 'hi' },
            { k: 'text', p: '#0/after', r: [0, 52, 80, 20], t: 'After' },
        ]));
        const beforeEl = ha.a11yNodes.get('p:#0/before');
        const inputEl = ha.a11yNodes.get('div:#0/field');
        const afterEl = ha.a11yNodes.get('p:#0/after');
        assert.equal(inputEl.tagName, 'INPUT');
        const parent = inputEl.parentElement;
        const idx0 = parent.children.indexOf(inputEl);
        assert.equal(parent.children[idx0 - 1], beforeEl);
        assert.equal(parent.children[idx0 + 1], afterEl);

        // Focus the input, then flip ml: true in a patch WITHOUT patch.o.
        bridge.sync(ha, '#0/field', 'hi', 0, 2, 2, false);
        inputEl.focus();
        assert.equal(doc.activeElement, inputEl);
        events.length = 0;

        bridge.syncA11y(ha, JSON.stringify({
            p: 1,
            u: [{ k: 'textbox', p: '#0/field', r: [0, 24, 160, 60], o: 'textbox', t: 'Bio', v: 'hi', ml: true }],
        }));
        const textareaEl = ha.a11yNodes.get('div:#0/field');
        assert.equal(textareaEl.tagName, 'TEXTAREA');
        assert.notEqual(textareaEl, inputEl);
        assert.equal(inputEl.parentElement, null, 'old input must be detached');
        assert.equal(textareaEl.parentElement, parent, 'replacement textarea must stay mounted without patch.o');
        assert.equal(parent.children.indexOf(textareaEl), idx0, 'replacement must keep exact sibling index');
        assert.equal(doc.activeElement, textareaEl, 'focus must transfer from replaced active input');
        assert.equal(ha.a11yByPath.get('#0/field'), textareaEl);
        assert.deepEqual(events.filter(m => m.kind === 'field_blur' || m.kind === 'a11y_press'), []);

        // When NOT focused, flipping textarea -> input keeps sibling index and does not steal focus.
        canvas.focus();
        assert.equal(doc.activeElement, canvas);
        bridge.syncA11y(ha, JSON.stringify({
            p: 1,
            u: [{ k: 'textbox', p: '#0/field', r: [0, 24, 160, 24], o: 'textbox', t: 'Bio', v: 'hi' }],
        }));
        const input2 = ha.a11yNodes.get('div:#0/field');
        assert.equal(input2.tagName, 'INPUT');
        assert.equal(parent.children.indexOf(input2), idx0);
        assert.equal(doc.activeElement, canvas, 'unfocused tag replacement must not steal focus');

        // Explicit item.g ('input' -> 'textarea' -> 'input') changes the cache key (input:#0/gfield
        // vs textarea:#0/gfield); replace in place and transfer focus under h.syncing with both patch.d
        // (no patch.o) and full-snapshot cursor replacement (with strict DOM insertBefore check).
        const origInsertBefore = ha.a11y.insertBefore.bind(ha.a11y);
        ha.a11y.insertBefore = (node, ref) => {
            if (ref && (ref.parentNode ?? ref.parentElement ?? null) !== ha.a11y) {
                const err = new Error('NotFoundError: reference node is not a child of this node');
                err.name = 'NotFoundError';
                throw err;
            }
            return origInsertBefore(node, ref);
        };

        bridge.syncA11y(ha, JSON.stringify([
            { k: 'text', p: '#0/head', r: [0, 0, 80, 20], t: 'Head' },
            { k: 'textbox', g: 'input', p: '#0/gfield', r: [0, 24, 160, 24], o: 'textbox', t: 'Note', v: 'abc' },
            { k: 'text', p: '#0/tail', r: [0, 52, 80, 20], t: 'Tail' },
        ]));
        const gInput = ha.a11yNodes.get('input:#0/gfield');
        assert.equal(gInput.tagName, 'INPUT');
        const gIdx = ha.a11y.children.indexOf(gInput);
        bridge.sync(ha, '#0/gfield', 'abc', 0, 3, 3, false);
        gInput.focus();
        assert.equal(doc.activeElement, gInput);
        events.length = 0;

        // Patch with patch.d deleting old key and patch.u inserting new key (omitting patch.o).
        bridge.syncA11y(ha, JSON.stringify({
            p: 1,
            d: ['input:#0/gfield'],
            u: [{ k: 'textbox', g: 'textarea', p: '#0/gfield', r: [0, 24, 160, 60], o: 'textbox', t: 'Note', v: 'abc', ml: true }],
        }));
        const gTextarea = ha.a11yNodes.get('textarea:#0/gfield');
        assert.equal(ha.a11yNodes.has('input:#0/gfield'), false);
        assert.equal(gTextarea.tagName, 'TEXTAREA');
        assert.equal(gInput.parentElement, null);
        assert.equal(ha.a11y.children.indexOf(gTextarea), gIdx, 'explicit item.g patch must preserve sibling index without patch.o');
        assert.equal(doc.activeElement, gTextarea, 'explicit item.g patch must transfer focus to textarea');
        assert.equal(ha.a11yByPath.get('#0/gfield'), gTextarea);
        assert.deepEqual(events.filter(m => m.kind === 'field_blur' || m.kind === 'a11y_press'), []);

        // Full snapshot replacing the exact node held as the insertion cursor must update cursor (no NotFoundError)
        // and preserve order and focus (both explicit item.g textarea -> input and same-key div -> input).
        bridge.syncA11y(ha, JSON.stringify([
            { k: 'textbox', g: 'input', p: '#0/gfield', r: [0, 0, 160, 24], o: 'textbox', t: 'Note', v: 'abc' },
            { k: 'text', p: '#0/tail', r: [0, 28, 80, 20], t: 'Tail' },
        ]));
        const gInput2 = ha.a11yNodes.get('input:#0/gfield');
        const tailEl = ha.a11yNodes.get('p:#0/tail');
        assert.equal(gInput2.tagName, 'INPUT');
        assert.equal(doc.activeElement, gInput2, 'full snapshot cross-key replacement must preserve focus');
        const gIdx2 = ha.a11y.children.indexOf(gInput2);
        assert.equal(ha.a11y.children[gIdx2 + 1], tailEl, 'replaced cursor node must stay before tail');

        // Full snapshot with omitted item.g where firstItem(h.a11y) is the replaced node itself (same key).
        bridge.syncA11y(ha, JSON.stringify([
            { k: 'textbox', p: '#0/lead', r: [0, 0, 160, 24], o: 'textbox', t: 'Lead', v: '1' },
            { k: 'text', p: '#0/follow', r: [0, 28, 80, 20], t: 'Follow' },
        ]));
        const leadIn = ha.a11yNodes.get('div:#0/lead');
        const followEl = ha.a11yNodes.get('p:#0/follow');
        assert.equal(leadIn.tagName, 'INPUT');
        bridge.sync(ha, '#0/lead', '1', 0, 1, 1, false);
        leadIn.focus();
        events.length = 0;
        bridge.syncA11y(ha, JSON.stringify([
            { k: 'textbox', p: '#0/lead', r: [0, 0, 160, 60], o: 'textbox', t: 'Lead', v: '1', ml: true },
            { k: 'text', p: '#0/follow', r: [0, 64, 80, 20], t: 'Follow' },
        ]));
        const leadTa = ha.a11yNodes.get('div:#0/lead');
        assert.equal(leadTa.tagName, 'TEXTAREA');
        assert.equal(ha.a11y.children[ha.a11y.children.indexOf(leadTa) + 1], followEl);
        assert.equal(doc.activeElement, leadTa);
        assert.deepEqual(events.filter(m => m.kind === 'field_blur' || m.kind === 'a11y_press'), []);
    } finally {
        bridge.destroy(ha);
    }
});

test('applyA11yItem mirrors and clears aria-selected, aria-checked, and aria-pressed on non-button nodes', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/grid', r: [0, 0, 200, 80], o: 'grid' },
            { k: 'group', p: '#0/row0', a: 0, r: [0, 0, 200, 24], o: 'row', se: true },
            { k: 'text', p: '#0/cell0', a: 1, r: [0, 0, 100, 24], o: 'gridcell', t: 'A1', se: false },
            { k: 'group', p: '#0/ti0', r: [0, 30, 200, 24], o: 'treeitem', se: true, c: 'mixed' },
            { k: 'group', p: '#0/tb0', r: [0, 60, 80, 24], o: 'button', pr: 'true', t: 'Pin' },
        ]));
        const rowEl = h.a11yNodes.get('div:#0/row0');
        const cellEl = h.a11yNodes.get('p:#0/cell0');
        const tiEl = h.a11yNodes.get('div:#0/ti0');
        const tbEl = h.a11yNodes.get('div:#0/tb0');
        assert.equal(rowEl.getAttribute('aria-selected'), 'true');
        assert.equal(cellEl.getAttribute('aria-selected'), 'false');
        assert.equal(tiEl.getAttribute('aria-selected'), 'true');
        assert.equal(tiEl.getAttribute('aria-checked'), 'mixed');
        assert.equal(tbEl.getAttribute('aria-pressed'), 'true');

        // Updating and clearing removes stale attributes on non-button nodes.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', p: '#0/row0', r: [0, 0, 200, 24], o: 'row', se: false },
                { k: 'text', p: '#0/cell0', r: [0, 0, 100, 24], o: 'gridcell', t: 'A1' },
                { k: 'group', p: '#0/ti0', r: [0, 30, 200, 24], o: 'group', t: 'Plain' },
                { k: 'group', p: '#0/tb0', r: [0, 60, 80, 24], o: 'group', t: 'Plain' },
            ],
        }));
        assert.equal(rowEl.getAttribute('aria-selected'), 'false');
        assert.equal(cellEl.getAttribute('aria-selected'), null);
        assert.equal(tiEl.getAttribute('aria-selected'), null);
        assert.equal(tiEl.getAttribute('aria-checked'), null);
        assert.equal(tbEl.getAttribute('aria-pressed'), null);
    } finally {
        bridge.destroy(h);
    }
});
test('syncA11y renders semantic container roles with expected tags, roles, and non-void nesting', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', p: '#0/doc', r: [0, 0, 320, 400], g: 'div', o: 'document' },
            { k: 'group', p: '#0/code', a: 0, r: [0, 0, 300, 40], g: 'div', o: 'code' },
            { k: 'text', p: '#0/code-line', a: 1, r: [0, 0, 300, 20], t: 'let x = 1;' },
            { k: 'text', p: '#0/code-leaf', a: 0, r: [0, 44, 120, 20], o: 'code', t: 'fn()' },
            { k: 'group', p: '#0/quote', a: 0, r: [0, 70, 300, 30], g: 'blockquote' },
            { k: 'text', p: '#0/quote-line', a: 4, r: [0, 70, 300, 20], t: 'Quoted' },
            { k: 'group', p: '#0/sep', a: 0, r: [0, 108, 300, 1], g: 'div', o: 'separator', t: 'Break', or: 'horizontal' },
            { k: 'text', p: '#0/sep-child', a: 6, r: [0, 108, 40, 1], t: '' },
            { k: 'group', p: '#0/note', a: 0, r: [0, 120, 300, 24], g: 'div', o: 'note', t: 'Heads up' },
            { k: 'group', p: '#0/list', a: 0, r: [0, 150, 200, 40], g: 'ul', t: 'Sections' },
            { k: 'group', p: '#0/item', a: 9, r: [0, 150, 200, 20], g: 'li' },
        ]));

        const docEl = h.a11yNodes.get('div:#0/doc');
        const codeEl = h.a11yNodes.get('div:#0/code');
        const codeLine = h.a11yNodes.get('p:#0/code-line');
        const codeLeaf = h.a11yNodes.get('p:#0/code-leaf');
        const quoteEl = h.a11yNodes.get('blockquote:#0/quote');
        const quoteLine = h.a11yNodes.get('p:#0/quote-line');
        const sepEl = h.a11yNodes.get('div:#0/sep');
        const sepChild = h.a11yNodes.get('p:#0/sep-child');
        const noteEl = h.a11yNodes.get('div:#0/note');
        const listEl = h.a11yNodes.get('ul:#0/list');
        const itemEl = h.a11yNodes.get('li:#0/item');

        assert.equal(docEl.tagName, 'DIV');
        assert.equal(docEl.getAttribute('role'), 'document');
        assert.equal(codeEl.tagName, 'DIV');
        assert.equal(codeEl.getAttribute('role'), 'code');
        assert.equal(codeLine.parentElement, codeEl);
        assert.equal(codeLeaf.tagName, 'P');
        assert.equal(codeLeaf.getAttribute('role'), 'code');
        assert.equal(quoteEl.tagName, 'BLOCKQUOTE');
        assert.equal(quoteEl.getAttribute('role'), null);
        assert.equal(quoteLine.parentElement, quoteEl);
        assert.equal(sepEl.tagName, 'DIV');
        assert.equal(sepEl.getAttribute('role'), 'separator');
        assert.equal(sepEl.getAttribute('aria-label'), 'Break');
        assert.equal(sepEl.getAttribute('aria-orientation'), 'horizontal');
        assert.equal(sepChild.parentElement, sepEl);
        assert.equal(noteEl.tagName, 'DIV');
        assert.equal(noteEl.getAttribute('role'), 'note');
        assert.equal(noteEl.getAttribute('aria-label'), 'Heads up');
        assert.equal(listEl.tagName, 'UL');
        assert.equal(listEl.getAttribute('role'), null);
        assert.equal(listEl.getAttribute('aria-label'), 'Sections');
        assert.equal(itemEl.parentElement, listEl);

        // Incremental patch clears orientation on separator and updates quote child text cleanly.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [
                { k: 'group', p: '#0/sep', r: [0, 108, 300, 1], g: 'div', o: 'separator' },
                { k: 'text', p: '#0/quote-line', r: [0, 70, 300, 20], t: 'Updated' },
            ],
        }));
        assert.equal(sepEl.getAttribute('role'), 'separator');
        assert.equal(sepEl.getAttribute('aria-orientation'), null);
        assert.equal(sepEl.getAttribute('aria-label'), null);
        assert.equal(quoteLine.textContent, 'Updated');
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y puts ul/ol on _scrollContent inside a role=none viewport for scrollable lists and toggles cleanly', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'ul', p: '#0/list', r: [0, 0, 220, 120], sc: [0, 24], t: 'Sections', i: 'nav-list', ti: 'sidebar' },
            { k: 'group', g: 'li', p: '#0/list/i0', a: 0, r: [0, 0, 220, 24] },
            { k: 'text', p: '#0/list/i0/t', a: 1, r: [0, 0, 220, 24], t: 'First' },
            { k: 'group', g: 'ol', p: '#0/ord', r: [0, 140, 220, 80], sc: [0, 10], st: 3, t: 'Steps' },
            { k: 'group', g: 'li', p: '#0/ord/i0', a: 3, r: [0, 140, 220, 24] },
            { k: 'text', p: '#0/qleaf', r: [0, 240, 120, 20], o: 'blockquote', t: 'Quoted' },
        ]));

        const outer = h.a11yNodes.get('ul:#0/list');
        assert.equal(outer.tagName, 'DIV');
        assert.equal(outer.getAttribute('role'), 'none');
        assert.equal(outer.getAttribute('aria-label'), null);
        assert.equal(outer.getAttribute('id'), null);
        assert.equal(outer.getAttribute('data-testid'), 'sidebar');

        const inner = outer._scrollContent;
        assert.ok(inner);
        assert.equal(inner.tagName, 'UL');
        assert.equal(inner.getAttribute('role'), null);
        assert.equal(inner.getAttribute('aria-label'), 'Sections');
        assert.equal(inner.id, 'nav-list');
        assert.equal(inner.getAttribute('data-rune-scroll-content'), '');
        assert.equal(inner.style.transform, 'translate3d(0px,-24px,0)');
        assert.ok(inner.style.cssText.includes('list-style:none'));
        const li0 = h.a11yNodes.get('li:#0/list/i0');
        assert.equal(li0.parentElement, inner);
        assert.ok(inner.children.every(c => c.tagName === 'LI'));

        const ordOuter = h.a11yNodes.get('ol:#0/ord');
        assert.equal(ordOuter.tagName, 'DIV');
        assert.equal(ordOuter.getAttribute('role'), 'none');
        assert.equal(ordOuter._scrollContent.tagName, 'OL');
        assert.equal(ordOuter._scrollContent.getAttribute('start'), '3');
        assert.equal(ordOuter._scrollContent.getAttribute('aria-label'), 'Steps');
        assert.ok(!ordOuter._scrollContent.style.cssText.includes('list-style:none'));

        const qleaf = h.a11yNodes.get('p:#0/qleaf');
        assert.equal(qleaf.tagName, 'P');
        assert.equal(qleaf.getAttribute('role'), 'blockquote');
        assert.equal(qleaf.textContent, 'Quoted');

        // Incremental scroll + label update keeps outer/inner nodes and updates transform/label only.
        let liCssWrites = 0;
        let liCss = li0.style.cssText;
        Object.defineProperty(li0.style, 'cssText', { get() { return liCss; }, set(v) { liCssWrites++; liCss = v; }, configurable: true });
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'ul', p: '#0/list', r: [0, 0, 220, 120], sc: [0, 60], t: 'Topics', i: 'nav-list' }],
        }));
        assert.equal(h.a11yNodes.get('ul:#0/list'), outer);
        assert.equal(outer._scrollContent, inner);
        assert.equal(inner.style.transform, 'translate3d(0px,-60px,0)');
        assert.equal(inner.getAttribute('aria-label'), 'Topics');
        assert.equal(liCssWrites, 0);

        // Toggling scroll off via patch (without patch.o) replaces div->ul and preserves li children.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'ul', p: '#0/list', r: [0, 0, 220, 120], t: 'Topics', i: 'nav-list' }],
        }));
        const plainUl = h.a11yNodes.get('ul:#0/list');
        assert.equal(plainUl.tagName, 'UL');
        assert.equal(plainUl.getAttribute('role'), null);
        assert.equal(plainUl.getAttribute('aria-label'), 'Topics');
        assert.equal(plainUl.id, 'nav-list');
        assert.equal(li0.parentElement, plainUl);

        // Toggling scroll back on via patch (without patch.o) restores div[role=none]>ul and keeps li children.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'ul', p: '#0/list', r: [0, 0, 220, 120], sc: [0, 12], t: 'Topics' }],
        }));
        const backOuter = h.a11yNodes.get('ul:#0/list');
        assert.equal(backOuter.tagName, 'DIV');
        assert.equal(backOuter.getAttribute('role'), 'none');
        assert.equal(backOuter._scrollContent.tagName, 'UL');
        assert.equal(li0.parentElement, backOuter._scrollContent);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y wraps role=separator inside ul/ol in presentational li, unwraps on reparent, and removes cleanly', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'ul', p: '#0/list', r: [0, 0, 240, 100], sc: [0, 0], t: 'Messages' },
            { k: 'group', g: 'li', p: '#0/list/m1', a: 0, r: [0, 0, 240, 24] },
            { k: 'group', g: 'div', p: '#0/list/sep', a: 0, r: [0, 28, 240, 1], o: 'separator', t: 'Today', or: 'horizontal' },
            { k: 'group', g: 'li', p: '#0/list/m2', a: 0, r: [0, 34, 240, 24] },
            { k: 'group', g: 'ol', p: '#0/ord', r: [0, 110, 240, 60] },
            { k: 'group', g: 'div', p: '#0/ord/sep', a: 4, r: [0, 130, 240, 1], o: 'separator' },
            { k: 'group', g: 'div', p: '#0/box', r: [0, 180, 240, 40], o: 'document' },
        ]));

        const ul = h.a11yNodes.get('ul:#0/list')._scrollContent;
        const m1 = h.a11yNodes.get('li:#0/list/m1');
        const sep = h.a11yNodes.get('div:#0/list/sep');
        const m2 = h.a11yNodes.get('li:#0/list/m2');
        const ol = h.a11yNodes.get('ol:#0/ord');
        const ordSep = h.a11yNodes.get('div:#0/ord/sep');
        const box = h.a11yNodes.get('div:#0/box');

        assert.ok(ul.children.every(c => c.tagName === 'LI'), 'ul must only contain direct li children');
        const wrap = ul.children[1];
        assert.equal(wrap.tagName, 'LI');
        assert.equal(wrap.getAttribute('role'), 'none');
        assert.ok(wrap.style.cssText.includes('counter-increment:none'));
        assert.deepEqual(wrap.children, [sep]);
        assert.equal(sep.tagName, 'DIV');
        assert.equal(sep.getAttribute('role'), 'separator');
        assert.equal(sep.getAttribute('aria-label'), 'Today');
        assert.equal(sep.getAttribute('aria-orientation'), 'horizontal');
        assert.deepEqual(ul.children, [m1, wrap, m2]);

        assert.ok(ol.children.every(c => c.tagName === 'LI'), 'ol must only contain direct li children');
        assert.equal(ol.children[0].getAttribute('role'), 'none');
        assert.deepEqual(ol.children[0].children, [ordSep]);

        // Reordering via patch keeps the same wrapper in the new slot.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            o: { 'ul:#0/list': ['li:#0/list/m2', 'div:#0/list/sep', 'li:#0/list/m1'] },
        }));
        assert.deepEqual(ul.children, [m2, wrap, m1]);

        // Reparenting separator out of ul into a div removes the wrapper li.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            o: {
                'ul:#0/list': ['li:#0/list/m2', 'li:#0/list/m1'],
                'div:#0/box': ['div:#0/list/sep'],
            },
        }));
        assert.deepEqual(ul.children, [m2, m1]);
        assert.deepEqual(box.children, [sep]);
        assert.equal(sep._listWrap, null);
        assert.equal(wrap.parentElement, null);

        // Deleting separator inside ol via patch removes its wrapper li too.
        bridge.syncA11y(h, JSON.stringify({ p: 1, d: ['div:#0/ord/sep'] }));
        assert.deepEqual(ol.children, []);
        assert.equal(h.a11yNodes.get('div:#0/ord/sep'), undefined);
    } finally {
        bridge.destroy(h);
    }
});

test('mount marks [data-rune-a11y] with translate="no" and class="notranslate" without altering host elements (#9860)', () => {
    for (const [label, embedded, page] of [
        ['full-window', false, false],
        ['embedded', true, false],
        ['document', false, true],
    ]) {
        const { doc, body } = installDom();
        const host = embedded ? doc.createElement('div') : body;
        if (embedded) body.append(host);
        const canvas = doc.createElement('canvas');
        canvas.id = `canvas-${label}`;
        host.append(canvas);
        const h = bridge.mount(canvas, () => {}, embedded, false, page);
        try {
            assert.equal(h.a11y.getAttribute('translate'), 'no', `${label}: [data-rune-a11y] sets translate="no"`);
            assert.equal(h.a11y.getAttribute('class'), 'notranslate', `${label}: [data-rune-a11y] sets class="notranslate"`);
            assert.equal(doc.documentElement.getAttribute('translate'), null, `${label}: host <html> translate stays untouched`);
            assert.equal(canvas.getAttribute('translate'), null, `${label}: host <canvas> translate stays untouched`);
            assert.equal(host.getAttribute('translate'), null, `${label}: host container translate stays untouched`);

            bridge.syncA11y(h, JSON.stringify({ p: 1, dir: 'rtl', lang: 'ar-EG' }));
            assert.equal(h.a11y.getAttribute('translate'), 'no', `${label}: syncA11y preserves translate="no"`);
            assert.equal(h.a11y.getAttribute('class'), 'notranslate', `${label}: syncA11y preserves class="notranslate"`);
            bridge.syncA11y(h, JSON.stringify({ p: 1, dir: '', lang: '' }));
            assert.equal(h.a11y.getAttribute('translate'), 'no', `${label}: clearing dir/lang preserves translate="no"`);
            assert.equal(h.a11y.getAttribute('class'), 'notranslate', `${label}: clearing dir/lang preserves class="notranslate"`);

            h.a11y.setAttribute('translate', 'yes');
            bridge.syncA11y(h, JSON.stringify({ p: 1, dir: 'ltr', lang: 'en' }));
            assert.equal(h.a11y.getAttribute('translate'), 'yes', `${label}: syncA11y does not overwrite explicit translate override`);
        } finally {
            bridge.destroy(h);
        }
    }
});

test('forwardPointerToCanvas and forwardWheelToCanvas unconditionally pin own offsetX/offsetY against Chromium HiDPI dispatch scaling (#10252)', () => {
    const origPEDesc = Object.getOwnPropertyDescriptor(globalThis, 'PointerEvent');
    const origWEDesc = Object.getOwnPropertyDescriptor(globalThis, 'WheelEvent');
    let dpr = 2;
    const blinkOffset = (ev, axis) => {
        const client = axis === 'x' ? ev.clientX : ev.clientY;
        if (!ev.target) return client;
        const r = ev.target.getBoundingClientRect();
        const origin = axis === 'x' ? r.left + (ev.target.clientLeft || 0) : r.top + (ev.target.clientTop || 0);
        return (client - origin) / dpr;
    };
    class BlinkPointerEvent {
        constructor(type, init = {}) {
            Object.assign(this, { type, defaultPrevented: false }, init);
        }
        get offsetX() { return blinkOffset(this, 'x'); }
        get offsetY() { return blinkOffset(this, 'y'); }
        preventDefault() { this.defaultPrevented = true; }
    }
    class BlinkWheelEvent {
        constructor(type, init = {}) {
            Object.assign(this, { type, defaultPrevented: false }, init);
        }
        get offsetX() { return blinkOffset(this, 'x'); }
        get offsetY() { return blinkOffset(this, 'y'); }
        preventDefault() { this.defaultPrevented = true; }
    }

    const mountWithShield = (rect, border) => {
        const { doc, canvas, h } = setup();
        canvas.getBoundingClientRect = () => rect;
        if (border) {
            canvas.clientLeft = border.left;
            canvas.clientTop = border.top;
        }
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '1');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        clipEl.insertBefore(containerEl, null);
        bridge.attachNativeView(h, '1', clipEl, containerEl, true);
        const [nums, clips] = packNvUpdates([
            { id: '1', c: [20, 40, 300, 200], i: [0, 0, 300, 200], z: 1 },
        ]);
        nums[12] |= 32; // NV_FLAG_UNDER
        bridge.syncNativeViews(h, dpr, false, nums, clips, true, "path(evenodd, 'M0 0H1600V900H0Z')");
        return { canvas, h };
    };

    const assertPinned = (ev, ox, oy, label) => {
        assert.equal(Object.hasOwn(ev, 'offsetX'), true, `${label}: offsetX must be an own property`);
        assert.equal(Object.hasOwn(ev, 'offsetY'), true, `${label}: offsetY must be an own property`);
        const dx = Object.getOwnPropertyDescriptor(ev, 'offsetX');
        const dy = Object.getOwnPropertyDescriptor(ev, 'offsetY');
        assert.equal(dx.configurable, true, `${label}: offsetX must be configurable`);
        assert.equal(dy.configurable, true, `${label}: offsetY must be configurable`);
        assert.equal(ev.offsetX, ox, `${label}: offsetX`);
        assert.equal(ev.offsetY, oy, `${label}: offsetY`);
    };

    Object.defineProperty(globalThis, 'PointerEvent', { value: BlinkPointerEvent, configurable: true, writable: true });
    Object.defineProperty(globalThis, 'WheelEvent', { value: BlinkWheelEvent, configurable: true, writable: true });
    try {
        // 1. Full-viewport canvas at (0, 0) across DPR 1 / 1.5 / 2 / 3 (where pre-dispatch
        //    offsetX/Y equals clientX/Y and previously skipped Object.defineProperty).
        const pointerTypes = ['pointerover', 'pointermove', 'pointerdown', 'pointerup', 'pointercancel', 'pointerout'];
        for (const scale of [1, 1.5, 2, 3]) {
            dpr = scale;
            const { canvas, h } = mountWithShield({ left: 0, top: 0, right: 1600, bottom: 900, width: 1600, height: 900 });
            try {
                const seen = [];
                for (const type of [...pointerTypes, 'wheel']) {
                    canvas.addEventListener(type, ev => {
                        seen.push(ev);
                        if (type === 'wheel') ev.preventDefault();
                    });
                }
                const cx = scale === 1.5 ? 1234.5 : 1234;
                const cy = scale === 1.5 ? 28.25 : 28;
                for (const type of pointerTypes) {
                    h.nativeViewsShield.dispatchEvent({
                        type,
                        clientX: cx,
                        clientY: cy,
                        pointerId: 7,
                        pointerType: 'mouse',
                        button: type === 'pointermove' ? -1 : 0,
                        buttons: type === 'pointerdown' ? 1 : 0,
                        preventDefault() {},
                    });
                }
                let wheelPrevented = false;
                h.nativeViewsShield.dispatchEvent({
                    type: 'wheel',
                    deltaX: 0,
                    deltaY: 10,
                    clientX: cx,
                    clientY: cy,
                    preventDefault() { wheelPrevented = true; },
                });
                assert.equal(seen.length, pointerTypes.length + 1, `dpr=${scale}: all forwarded events delivered`);
                for (const ev of seen) {
                    assertPinned(ev, cx, cy, `dpr=${scale} ${ev.type}`);
                    if (ev.type === 'pointermove') {
                        const coalesced = ev.getCoalescedEvents();
                        assert.equal(coalesced.length, 1);
                        assertPinned(coalesced[0], cx, cy, `dpr=${scale} coalesced pointermove`);
                    }
                }
                assert.equal(wheelPrevented, true, `dpr=${scale}: wheel preventDefault propagates`);
            } finally {
                bridge.destroy(h);
            }
        }

        // 2. Offset + bordered canvas matches padding-box origin (clientX - rect.left - clientLeft),
        //    including negative coordinates while captured outside the canvas edge.
        dpr = 2;
        {
            const { canvas, h } = mountWithShield(
                { left: 40, top: 80, right: 840, bottom: 680, width: 800, height: 600 },
                { left: 2, top: 3 },
            );
            try {
                const seen = [];
                canvas.addEventListener('pointerdown', ev => seen.push(ev));
                canvas.addEventListener('pointermove', ev => seen.push(ev));
                canvas.addEventListener('wheel', ev => seen.push(ev));
                h.nativeViewsShield.dispatchEvent({
                    type: 'pointerdown', clientX: 142.5, clientY: 183.25,
                    pointerId: 8, pointerType: 'mouse', button: 0, buttons: 1, preventDefault() {},
                });
                h.nativeViewsShield.dispatchEvent({
                    type: 'pointermove', clientX: 10, clientY: 20,
                    pointerId: 8, pointerType: 'mouse', button: -1, buttons: 1,
                });
                h.nativeViewsShield.dispatchEvent({
                    type: 'wheel', deltaX: 0, deltaY: 12, clientX: 142.5, clientY: 183.25, preventDefault() {},
                });
                assert.equal(seen.length, 3);
                assertPinned(seen[0], 100.5, 100.25, 'offset bordered pointerdown');
                assertPinned(seen[1], -32, -63, 'negative captured pointermove');
                assertPinned(seen[2], 100.5, 100.25, 'offset bordered wheel');
            } finally {
                bridge.destroy(h);
            }
        }

        // 3. Plain-object fallback (when PointerEvent/WheelEvent globals are absent) still pins offsets.
        delete globalThis.PointerEvent;
        delete globalThis.WheelEvent;
        {
            const { canvas, h } = mountWithShield({ left: 0, top: 0, right: 800, bottom: 600, width: 800, height: 600 });
            try {
                const seen = [];
                canvas.addEventListener('pointerdown', ev => seen.push(ev));
                canvas.addEventListener('wheel', ev => seen.push(ev));
                h.nativeViewsShield.dispatchEvent({
                    type: 'pointerdown', clientX: 250, clientY: 90,
                    pointerId: 9, pointerType: 'mouse', button: 0, buttons: 1, preventDefault() {},
                });
                h.nativeViewsShield.dispatchEvent({
                    type: 'wheel', deltaX: 0, deltaY: 16, clientX: 250, clientY: 90, preventDefault() {},
                });
                assert.equal(seen.length, 2);
                assertPinned(seen[0], 250, 90, 'fallback pointerdown');
                assertPinned(seen[1], 250, 90, 'fallback wheel');
            } finally {
                bridge.destroy(h);
            }
        }
    } finally {
        if (origPEDesc) Object.defineProperty(globalThis, 'PointerEvent', origPEDesc);
        else delete globalThis.PointerEvent;
        if (origWEDesc) Object.defineProperty(globalThis, 'WheelEvent', origWEDesc);
        else delete globalThis.WheelEvent;
    }
});

test('scheduleA11y, scheduleA11yIdle, and scheduleTouchHoldConfirm cancel pre-install handles on the original clock after a mid-flight swap', () => {
    const { events, h } = setup();
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origCancelRic = Object.getOwnPropertyDescriptor(globalThis, 'cancelIdleCallback');
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');

    const makeClock = (startId) => {
        let nextId = startId;
        const timers = new Map();
        const idle = new Map();
        const rafs = new Map();
        const cleared = { timer: [], idle: [], raf: [] };
        return {
            timers,
            idle,
            rafs,
            cleared,
            install() {
                globalThis.setTimeout = (fn) => { const id = nextId++; timers.set(id, fn); return id; };
                globalThis.clearTimeout = (id) => { cleared.timer.push(id); timers.delete(id); };
                Object.defineProperty(globalThis, 'requestIdleCallback', {
                    value: (fn) => { const id = nextId++; idle.set(id, fn); return id; },
                    configurable: true,
                    writable: true,
                });
                Object.defineProperty(globalThis, 'cancelIdleCallback', {
                    value: (id) => { cleared.idle.push(id); idle.delete(id); },
                    configurable: true,
                    writable: true,
                });
                Object.defineProperty(globalThis, 'requestAnimationFrame', {
                    value: (fn) => { const id = nextId++; rafs.set(id, fn); return id; },
                    configurable: true,
                    writable: true,
                });
                Object.defineProperty(globalThis, 'cancelAnimationFrame', {
                    value: (id) => { cleared.raf.push(id); rafs.delete(id); },
                    configurable: true,
                    writable: true,
                });
            },
        };
    };

    Object.defineProperty(globalThis, 'scheduler', { value: undefined, configurable: true, writable: true });
    try {
        const nativeClock = makeClock(1);
        const fakeClock = makeClock(1_000_000_000_001);
        nativeClock.install();

        // 1. scheduleA11yIdle + stale callback protection across clock swap.
        bridge.scheduleA11yIdle(h, 1, 100);
        const [preIdleTimerId] = nativeClock.timers.keys();
        const [preIdleId] = nativeClock.idle.keys();
        const staleDue = nativeClock.idle.get(preIdleId);

        fakeClock.install();
        bridge.scheduleA11yIdle(h, 2, 100);
        assert.deepEqual(nativeClock.cleared.timer, [preIdleTimerId]);
        assert.deepEqual(nativeClock.cleared.idle, [preIdleId]);
        assert.deepEqual(fakeClock.cleared.timer, []);
        assert.deepEqual(fakeClock.cleared.idle, []);

        // A late pre-install callback must be ignored and must not clear the post-install schedule.
        staleDue();
        assert.equal(events.length, 0);
        assert.equal(fakeClock.timers.size, 1);
        assert.equal(fakeClock.idle.size, 1);
        const [postIdleTimerId] = fakeClock.timers.keys();
        const [postIdleId] = fakeClock.idle.keys();
        assert.ok(postIdleTimerId >= 1_000_000_000_001);
        assert.ok(postIdleId >= 1_000_000_000_001);

        // 2. scheduleA11y replaces post-install idle on fake clock, then pre-install swap cancels on native clock.
        nativeClock.install();
        bridge.scheduleA11y(h, 3, 150);
        assert.deepEqual(fakeClock.cleared.timer, [postIdleTimerId]);
        assert.deepEqual(fakeClock.cleared.idle, [postIdleId]);
        const [preSettleId] = [...nativeClock.timers.keys()].slice(-1);
        const staleSettle = nativeClock.timers.get(preSettleId);

        fakeClock.install();
        bridge.scheduleA11y(h, 4, 150);
        assert.equal(nativeClock.cleared.timer.at(-1), preSettleId);
        staleSettle();
        assert.equal(events.length, 0);
        const [postSettleId] = fakeClock.timers.keys();
        fakeClock.timers.get(postSettleId)();
        assert.deepEqual(events.pop(), { kind: 'a11y_settle', attempt: 4 });

        // 3. scheduleTouchHoldConfirm cancels pre-install rAF on native clock and post-install rAF on fake clock.
        nativeClock.install();
        bridge.scheduleTouchHoldConfirm(h, 10);
        const [preRafId] = nativeClock.rafs.keys();

        fakeClock.install();
        bridge.scheduleTouchHoldConfirm(h, 11);
        assert.deepEqual(nativeClock.cleared.raf, [preRafId]);
        assert.deepEqual(fakeClock.cleared.raf, []);
        const [postRafId] = fakeClock.rafs.keys();
        assert.ok(postRafId >= 1_000_000_000_001);
        bridge.cancelTouchHoldConfirm(h);
        assert.deepEqual(fakeClock.cleared.raf, [postRafId]);
    } finally {
        bridge.destroy(h);
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
        else delete globalThis.requestIdleCallback;
        if (origCancelRic) Object.defineProperty(globalThis, 'cancelIdleCallback', origCancelRic);
        else delete globalThis.cancelIdleCallback;
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
        if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
        else delete globalThis.scheduler;
    }
});

test('scheduleA11yIdle captures requestIdleCallback and cancelIdleCallback together across a synchronous clock swap and tolerates throwing cancel functions', () => {
    const { events, h } = setup();
    const origSetTimeout = globalThis.setTimeout;
    const origClearTimeout = globalThis.clearTimeout;
    const origRic = Object.getOwnPropertyDescriptor(globalThis, 'requestIdleCallback');
    const origCancelRic = Object.getOwnPropertyDescriptor(globalThis, 'cancelIdleCallback');
    const origRaf = Object.getOwnPropertyDescriptor(globalThis, 'requestAnimationFrame');
    const origCancelRaf = Object.getOwnPropertyDescriptor(globalThis, 'cancelAnimationFrame');
    const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');

    Object.defineProperty(globalThis, 'scheduler', { value: undefined, configurable: true, writable: true });
    try {
        // 1. Synchronous clock swap inside setTimeout must not mismatch requestIdleCallback and cancelIdleCallback.
        const cancelledFirst = [];
        const cancelledSecond = [];
        let firstRicCalls = 0;
        let secondRicCalls = 0;
        const setRic = (req, cancel) => {
            Object.defineProperty(globalThis, 'requestIdleCallback', { value: req, configurable: true, writable: true });
            Object.defineProperty(globalThis, 'cancelIdleCallback', { value: cancel, configurable: true, writable: true });
        };
        setRic(
            () => { firstRicCalls += 1; return 41; },
            (id) => { cancelledFirst.push(id); },
        );
        globalThis.setTimeout = () => {
            setRic(
                () => { secondRicCalls += 1; return 9_000_000_000_001; },
                (id) => { cancelledSecond.push(id); },
            );
            return 7;
        };
        globalThis.clearTimeout = () => {};

        bridge.scheduleA11yIdle(h, 1, 100);
        assert.equal(firstRicCalls, 1);
        assert.equal(secondRicCalls, 0);
        bridge.cancelA11y(h);
        assert.deepEqual(cancelledFirst, [41], 'cancels using the cancelIdleCallback paired with the captured requestIdleCallback');
        assert.deepEqual(cancelledSecond, []);

        // 2. Throwing cancel functions must not suppress a11y_idle delivery or break cancel/destroy.
        let dueFn = null;
        setRic(
            (fn) => { dueFn = fn; return 55; },
            () => { throw new Error('boom cancelIdleCallback'); },
        );
        let clearCalls = 0;
        globalThis.setTimeout = () => 66;
        globalThis.clearTimeout = (id) => {
            if (id === 66) { clearCalls += 1; throw new Error('boom clearTimeout'); }
        };
        Object.defineProperty(globalThis, 'requestAnimationFrame', { value: () => 77, configurable: true, writable: true });
        Object.defineProperty(globalThis, 'cancelAnimationFrame', {
            value: () => { throw new Error('boom cancelAnimationFrame'); },
            configurable: true,
            writable: true,
        });

        bridge.scheduleA11yIdle(h, 2, 100);
        assert.doesNotThrow(() => dueFn());
        assert.deepEqual(events.pop(), { kind: 'a11y_idle', attempt: 2 });

        bridge.scheduleA11yIdle(h, 3, 100);
        bridge.scheduleTouchHoldConfirm(h, 4);
        assert.doesNotThrow(() => bridge.destroy(h));
        assert.ok(clearCalls >= 2, 'throwing clearTimeout stub must be invoked for tested timer IDs');
    } finally {
        if (!h.disposed) bridge.destroy(h);
        globalThis.setTimeout = origSetTimeout;
        globalThis.clearTimeout = origClearTimeout;
        if (origRic) Object.defineProperty(globalThis, 'requestIdleCallback', origRic);
        else delete globalThis.requestIdleCallback;
        if (origCancelRic) Object.defineProperty(globalThis, 'cancelIdleCallback', origCancelRic);
        else delete globalThis.cancelIdleCallback;
        if (origRaf) Object.defineProperty(globalThis, 'requestAnimationFrame', origRaf);
        else delete globalThis.requestAnimationFrame;
        if (origCancelRaf) Object.defineProperty(globalThis, 'cancelAnimationFrame', origCancelRaf);
        else delete globalThis.cancelAnimationFrame;
        if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
        else delete globalThis.scheduler;
    }
});

test('IME preedit tracks caret and selection moves inside uncommitted text and cleans up selectionchange listener', async () => {
    const { doc, events, h } = setup();
    try {
        // (a) compositionupdate + input across pos = 3, 8, 1, 0 with zero duplicate on trailing selectionchange.
        bridge.sync(h, 'field', '开头中间末尾', 0, 2, 2, false);
        bridge.activate(h);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        assert.deepEqual(h.compRange, [2, 2]);
        for (const pos of [3, 8, 1, 0]) {
            events.length = 0;
            h.textarea.value = '开头zhongwen中间末尾';
            h.textarea.selectionStart = 2 + pos;
            h.textarea.selectionEnd = 2 + pos;
            h.textarea.selectionDirection = 'none';
            h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'zhongwen' });
            h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'zhongwen', isComposing: true });
            await Promise.resolve();
            h.textarea.dispatchEvent({ type: 'selectionchange' });
            doc.dispatchEvent({ type: 'selectionchange' });
            assert.deepEqual(events, [
                { kind: 'preedit', key: 'field', base: 0, expected: '开头中间末尾', start: 2, end: 2, text: 'zhongwen', anchor: 2 + pos, focus: 2 + pos },
            ]);
        }
        events.length = 0;
        h.textarea.value = '开头中文中间末尾';
        h.textarea.selectionStart = 4;
        h.textarea.selectionEnd = 4;
        h.textarea.dispatchEvent({ type: 'compositionend', data: '中文' });
        assert.equal(h.compRange, null);
        assert.equal(h.preeditDomValue, null);
        assert.equal(h.preeditSel, null);
        const commit = events.find(e => e.kind === 'edit');
        assert.deepEqual(commit, {
            kind: 'edit', key: 'field', base: 0, expected: '开头中间末尾', start: 3, end: 3, text: '文中', anchor: 4, focus: 4,
        });
        assert.equal(commit.expected.slice(0, commit.start) + commit.text + commit.expected.slice(commit.end), '开头中文中间末尾');

        // (b) compositionupdate microtask alone across pos = 3, 8, 1, 0.
        bridge.sync(h, 'field', '开头中间末尾', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        for (const pos of [3, 8, 1, 0]) {
            events.length = 0;
            h.textarea.value = '开头zhongwen中间末尾';
            h.textarea.selectionStart = 2 + pos;
            h.textarea.selectionEnd = 2 + pos;
            h.textarea.selectionDirection = 'forward';
            h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'zhongwen' });
            h.textarea.dispatchEvent({ type: 'selectionchange' });
            assert.equal(events.length, 0, 'selectionchange must wait while compositionupdate microtask is pending');
            await Promise.resolve();
            doc.dispatchEvent({ type: 'selectionchange' });
            assert.deepEqual(events, [
                { kind: 'preedit', key: 'field', base: 0, expected: '开头中间末尾', start: 2, end: 2, text: 'zhongwen', anchor: 2 + pos, focus: 2 + pos },
            ]);
        }
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
        assert.equal(h.compRange, null);
        assert.equal(h.preeditDomValue, null);
        assert.equal(h.preeditSel, null);

        // (c) selectionchange (element + document) and select alone across pos = 8, 1, 0, with deduplication.
        bridge.sync(h, 'field', '开头中间末尾', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = '开头zhongwen中间末尾';
        h.textarea.selectionStart = 5;
        h.textarea.selectionEnd = 5;
        h.textarea.selectionDirection = 'none';
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'zhongwen' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'zhongwen', isComposing: true });

        events.length = 0;
        h.textarea.selectionDirection = 'backward';
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0, 'direction-only change on collapsed caret must not re-emit');

        for (const [pos, target, type] of [[8, h.textarea, 'selectionchange'], [1, doc, 'selectionchange'], [0, h.textarea, 'select']]) {
            events.length = 0;
            h.textarea.selectionStart = 2 + pos;
            h.textarea.selectionEnd = 2 + pos;
            h.textarea.selectionDirection = 'forward';
            target.dispatchEvent({ type });
            doc.dispatchEvent({ type: 'selectionchange' });
            h.textarea.dispatchEvent({ type: 'selectionchange' });
            assert.deepEqual(events, [
                { kind: 'preedit', key: 'field', base: 0, expected: '开头中间末尾', start: 2, end: 2, text: 'zhongwen', anchor: 2 + pos, focus: 2 + pos },
            ]);
        }
        bridge.cancelIme(h);
        assert.equal(h.compRange, null);
        assert.equal(h.preeditDomValue, null);
        assert.equal(h.preeditSel, null);

        // (d) Matching prefix/suffix after soft reset (compRange cleared, input restores composition).
        bridge.sync(h, 'field', '开头zhong末尾', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(h);
        events.length = 0;
        h.textarea.value = '开头zhongwenzhong末尾';
        h.textarea.selectionStart = 5;
        h.textarea.selectionEnd = 5;
        h.textarea.selectionDirection = 'forward';
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'zhongwen', isComposing: true });
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: '开头zhong末尾', start: 2, end: 2, text: 'zhongwen', anchor: 5, focus: 5 },
            { kind: 'preedit', key: 'field', base: 0, expected: '开头zhong末尾', start: 2, end: 2, text: 'zhongwen', anchor: 2, focus: 2 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        bridge.sync(h, 'field', '开头wen末尾', 0, 5, 5, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(h);
        events.length = 0;
        h.textarea.value = '开头wenzhongwen末尾';
        h.textarea.selectionStart = 8;
        h.textarea.selectionEnd = 8;
        h.textarea.selectionDirection = 'forward';
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'zhongwen', isComposing: true });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: '开头wen末尾', start: 5, end: 5, text: 'zhongwen', anchor: 8, focus: 8 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        // (e) Same-text recomposition "abcdefghij" -> "abc" moving caret to 1 (collapsed-start and selected-start).
        bridge.sync(h, 'field', 'abcdefghij', 0, 3, 3, false);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'abc' });
        await Promise.resolve();
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'abcdefghij', start: 0, end: 3, text: 'abc', anchor: 3, focus: 3 },
        ]);
        assert.deepEqual(h.compRange, [0, 3]);
        events.length = 0;
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'abcdefghij', start: 0, end: 3, text: 'abc', anchor: 1, focus: 1 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        bridge.sync(h, 'field', 'abcdefghij', 0, 0, 3, false);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'abc' });
        await Promise.resolve();
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'abcdefghij', start: 0, end: 3, text: 'abc', anchor: 1, focus: 1 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        // (f) CRLF + supplementary emoji coordinate translation.
        const crlfEmoji = 'a\r\n🎉b';
        bridge.sync(h, 'field', crlfEmoji, 0, 5, 5, false);
        assert.equal(h.textarea.selectionStart, 4);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        events.length = 0;
        h.textarea.value = 'a\n🎉x😀yb';
        h.textarea.selectionStart = 7;
        h.textarea.selectionEnd = 7;
        h.textarea.selectionDirection = 'forward';
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'x😀y' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'x😀y', isComposing: true });
        h.textarea.selectionStart = 5;
        h.textarea.selectionEnd = 5;
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: crlfEmoji, start: 5, end: 5, text: 'x😀y', anchor: 8, focus: 8 },
            { kind: 'preedit', key: 'field', base: 0, expected: crlfEmoji, start: 5, end: 5, text: 'x😀y', anchor: 6, focus: 6 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        // (g) Non-collapsed forward and backward preedit selection, plus sync/blur reset of compRange.
        bridge.sync(h, 'field', 'ab', 0, 1, 1, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        events.length = 0;
        h.textarea.value = 'a日本語b';
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 3;
        h.textarea.selectionDirection = 'forward';
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: '日本語' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '日本語', isComposing: true });
        h.textarea.selectionDirection = 'backward';
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'ab', start: 1, end: 1, text: '日本語', anchor: 1, focus: 3 },
            { kind: 'preedit', key: 'field', base: 0, expected: 'ab', start: 1, end: 1, text: '日本語', anchor: 3, focus: 1 },
        ]);

        bridge.sync(h, 'other', 'hello', 0, 0, 0, false);
        assert.equal(h.compRange, null);
        assert.equal(h.preeditDomValue, null);
        assert.equal(h.preeditSel, null);

        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'ahello';
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'a' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'a', isComposing: true });
        assert.deepEqual(h.compRange, [0, 0]);
        h.textarea.dispatchEvent({ type: 'blur' });
        assert.equal(h.compRange, null);
        assert.equal(h.preeditDomValue, null);
        assert.equal(h.preeditSel, null);

        // (h) Input-only composing updates refresh h.composition and clear it on empty data / deleteCompositionText.
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
        bridge.sync(h, 'field', 'ab', 0, 1, 1, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'aab';
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'a', isComposing: true });
        assert.equal(h.composition, 'a');
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'ab', start: 1, end: 1, text: 'a', anchor: 2, focus: 2 },
        ]);
        events.length = 0;
        h.textarea.value = 'ab';
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: '', isComposing: true });
        assert.equal(h.composition, '');
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'ab', start: 1, end: 1, text: '', anchor: 1, focus: 1 },
        ]);
        h.textarea.value = 'aab';
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'a', isComposing: true });
        assert.equal(h.composition, 'a');
        events.length = 0;
        h.textarea.value = 'ab';
        h.textarea.selectionStart = 1;
        h.textarea.selectionEnd = 1;
        h.textarea.dispatchEvent({ type: 'input', inputType: 'deleteCompositionText', data: null, isComposing: true });
        assert.equal(h.composition, '');
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'ab', start: 1, end: 1, text: '', anchor: 1, focus: 1 },
        ]);

        // (i) document selectionchange listener is registered and removed cleanly on destroy.
        assert.equal(doc.listeners.get('selectionchange')?.length ?? 0, 1);
        events.length = 0;
        bridge.destroy(h);
        assert.equal(doc.listeners.get('selectionchange')?.length ?? 0, 0);
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);
    } finally {
        if (!h.disposed) bridge.destroy(h);
    }
});

test('Gboard mid-word setComposingRegion recomposition preserves span and tracks caret', async () => {
    const { doc, events, h } = setup();
    try {
        bridge.sync(h, 'field', 'hello world', 0, 2, 2, false);
        bridge.activate(h);
        events.length = 0;

        h.textarea.dispatchEvent({ type: 'compositionstart' });
        assert.deepEqual(h.compRange, [2, 2]);
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'hello' });
        await Promise.resolve();
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'hello world', start: 0, end: 5, text: 'hello', anchor: 2, focus: 2 },
        ]);
        assert.deepEqual(h.compRange, [0, 5]);
        assert.equal(h.composing, true);

        // Subsequent mid-word selectionchange stays inside [0, 5] without resetting IME.
        events.length = 0;
        h.textarea.selectionStart = 4;
        h.textarea.selectionEnd = 4;
        h.textarea.selectionDirection = 'none';
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'hello world', start: 0, end: 5, text: 'hello', anchor: 4, focus: 4 },
        ]);
        assert.deepEqual(h.compRange, [0, 5]);
        assert.equal(h.composing, true);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        // Duplicate word picks the occurrence spanning the caret.
        bridge.sync(h, 'field', 'hello hello', 0, 8, 8, false);
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'hello' });
        await Promise.resolve();
        assert.deepEqual(events, [
            { kind: 'preedit', key: 'field', base: 0, expected: 'hello hello', start: 6, end: 11, text: 'hello', anchor: 8, focus: 8 },
        ]);
        assert.deepEqual(h.compRange, [6, 11]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });
    } finally {
        bridge.destroy(h);
    }
});

test('collapsed selectionchange forwards space-bar cursor swipes and suppresses echoes and focusInput transitions', () => {
    const { doc, canvas, events, h } = setup();
    try {
        bridge.sync(h, 'field', 'hello world', 0, 5, 5, false);
        bridge.activate(h);
        events.length = 0;

        // Non-composing collapsed selectionchange (space-bar cursor swipe) emits selection.
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        h.textarea.selectionDirection = 'none';
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'selection', key: 'field', base: 0, expected: 'hello world', anchor: 2, focus: 2 },
        ]);

        // Async echo at the same collapsed caret (even with different direction) is suppressed.
        events.length = 0;
        h.textarea.selectionDirection = 'backward';
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);

        // Post-compositionend collapsed selectionchange also emits once.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionend', data: '' });
        bridge.sync(h, 'field', 'hello world', 0, 2, 2, false);
        events.length = 0;
        h.textarea.selectionStart = 9;
        h.textarea.selectionEnd = 9;
        h.textarea.selectionDirection = 'none';
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        h.textarea.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'selection', key: 'field', base: 0, expected: 'hello world', anchor: 9, focus: 9 },
        ]);

        // Pre-preedit selectionchange after compositionstart updates compRange and emits selection.
        events.length = 0;
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.selectionStart = 7;
        h.textarea.selectionEnd = 7;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(h.compRange, [7, 7]);
        assert.deepEqual(events, [
            { kind: 'selection', key: 'field', base: 0, expected: 'hello world', anchor: 7, focus: 7 },
        ]);
        h.textarea.dispatchEvent({ type: 'compositioncancel' });

        // Synchronous selectionchange during focusInput (before reselect) and trailing echo are suppressed.
        bridge.sync(h, 'field', 'hello world', 0, 9, 9, false);
        canvas.focus();
        events.length = 0;
        h.textarea.onFocus = () => {
            h.textarea.selectionStart = 0;
            h.textarea.selectionEnd = 0;
            h.textarea.selectionDirection = 'none';
            doc.dispatchEvent({ type: 'selectionchange' });
        };
        bridge.activate(h);
        h.textarea.onFocus = null;
        assert.equal(h.textarea.selectionStart, 9);
        assert.equal(h.textarea.selectionEnd, 9);
        assert.equal(events.length, 0);
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);

        // Mid-surrogate selectionchange snaps to UTF-16 boundary in both h.selection and emitted event.
        bridge.sync(h, 'field', 'a😀b', 0, 4, 4, false);
        events.length = 0;
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        doc.dispatchEvent({ type: 'selectionchange' });
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(h.selection, [1, 1, 'forward']);
        assert.deepEqual(events, [
            { kind: 'selection', key: 'field', base: 0, expected: 'a😀b', anchor: 1, focus: 1 },
        ]);
    } finally {
        bridge.destroy(h);
    }
});

test('hard cancelIme resets DOM value without blur and drops stale compositionend while soft reset stays silent', async () => {
    const { doc, events, h } = setup();
    try {
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        bridge.activate(h);

        const valueDesc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(h.textarea), 'value');
        const valueWrites = [];
        let fireSyncEndOnEmpty = false;
        Object.defineProperty(h.textarea, 'value', {
            configurable: true,
            get() { return valueDesc.get.call(this); },
            set(next) {
                const str = String(next);
                valueWrites.push(str);
                const res = valueDesc.set.call(this, next);
                if (fireSyncEndOnEmpty && str === '') {
                    h.textarea.dispatchEvent({ type: 'compositionend', data: 'hello' });
                }
                return res;
            },
        });
        let blurCalls = 0;
        const origBlur = h.textarea.blur.bind(h.textarea);
        h.textarea.blur = () => { blurCalls += 1; return origBlur(); };

        // Same-snapshot soft reset (SwiftKey invariant) performs zero DOM .value writes.
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        valueWrites.length = 0;
        bridge.cancelIme(h);
        bridge.sync(h, 'prompt', 'hello', 0, 5, 5, false);
        assert.equal(h.imeSoftReset, true);
        assert.deepEqual(valueWrites, []);
        assert.equal(blurCalls, 0);

        // Hard cancelIme + sync where text changed to match DOM value writes '' -> dom without blurring.
        bridge.sync(h, 'prompt', 'hello world', 0, 11, 11, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.value = 'hello worldx';
        h.textarea.selectionStart = 12;
        h.textarea.selectionEnd = 12;
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'worldx' });
        h.textarea.dispatchEvent({ type: 'input', inputType: 'insertCompositionText', data: 'worldx', isComposing: true });
        assert.equal(h.value, 'hello world');
        assert.equal(h.composing, true);

        events.length = 0;
        valueWrites.length = 0;
        bridge.cancelIme(h);
        bridge.sync(h, 'prompt', 'hello worldx', 0, 2, 2, false);
        assert.equal(h.imeSoftReset, false);
        assert.deepEqual(valueWrites, ['', 'hello worldx']);
        assert.equal(blurCalls, 0);
        assert.equal(doc.activeElement, h.textarea);
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 2);

        // Stale selectionchange before compositionend is suppressed and reselects 2.
        h.textarea.selectionStart = 12;
        h.textarea.selectionEnd = 12;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);
        assert.deepEqual(h.selection, [2, 2, 'forward']);
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 2);

        // First and duplicate stale compositionend events are both ignored and reselect 2.
        h.textarea.selectionStart = 12;
        h.textarea.selectionEnd = 12;
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'worldx' });
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'worldx' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 2);
        assert.equal(h.textarea.selectionEnd, 2);

        // A genuine subsequent space-bar selectionchange swipe after compositionend is emitted.
        h.textarea.selectionStart = 5;
        h.textarea.selectionEnd = 5;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(events, [
            { kind: 'selection', key: 'prompt', base: 0, expected: 'hello worldx', anchor: 5, focus: 5 },
        ]);

        // Caret-only tap while mid-word recomposing (text unchanged, 2 -> 8) still runs hard DOM reset.
        bridge.sync(h, 'prompt', 'hello world', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'hello' });
        await Promise.resolve();
        assert.equal(h.preeditDomValue, 'hello world');
        events.length = 0;
        valueWrites.length = 0;
        bridge.cancelIme(h);
        bridge.sync(h, 'prompt', 'hello world', 0, 8, 8, false);
        assert.equal(h.imeSoftReset, false);
        assert.deepEqual(valueWrites, ['', 'hello world']);
        assert.equal(blurCalls, 0);
        assert.equal(h.textarea.selectionStart, 8);
        h.textarea.selectionStart = 2;
        h.textarea.selectionEnd = 2;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 8);
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'hello' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 8);

        // Same-offset tap (2 -> 2) during active recomposition with synchronous compositionend inside
        // setValue('') still suppresses queued stale selectionchange and duplicate async compositionend.
        bridge.sync(h, 'prompt', 'hello world', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        h.textarea.dispatchEvent({ type: 'compositionupdate', data: 'hello' });
        await Promise.resolve();
        events.length = 0;
        valueWrites.length = 0;
        fireSyncEndOnEmpty = true;
        bridge.cancelIme(h);
        bridge.sync(h, 'prompt', 'hello world', 0, 2, 2, false);
        fireSyncEndOnEmpty = false;
        assert.deepEqual(valueWrites, ['', 'hello world']);
        assert.equal(events.length, 0);
        h.textarea.selectionStart = 11;
        h.textarea.selectionEnd = 11;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 2);
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'hello' });
        assert.equal(events.length, 0);

        // Timeout fallback releases pending suppression when Blink never fires compositionend.
        bridge.sync(h, 'prompt', 'hello world', 0, 2, 2, false);
        h.textarea.dispatchEvent({ type: 'compositionstart' });
        bridge.cancelIme(h);
        bridge.sync(h, 'prompt', 'hello world', 0, 8, 8, false);
        events.length = 0;
        h.textarea.selectionStart = 11;
        h.textarea.selectionEnd = 11;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 8);
        await new Promise(r => setTimeout(r, 0));
        h.textarea.selectionStart = 6;
        h.textarea.selectionEnd = 6;
        doc.dispatchEvent({ type: 'selectionchange' });
        assert.deepEqual(h.selection, [6, 6, 'forward']);
        assert.deepEqual(events, [
            { kind: 'selection', key: 'prompt', base: 0, expected: 'hello world', anchor: 6, focus: 6 },
        ]);

        // Rust's same-snapshot sync echo preserves imeHardResetGen; delayed stale compositionend
        // is still swallowed and keeps caret at 6.
        valueWrites.length = 0;
        bridge.sync(h, 'prompt', 'hello world', 0, 6, 6, false);
        assert.deepEqual(valueWrites, []);
        events.length = 0;
        h.textarea.selectionStart = 11;
        h.textarea.selectionEnd = 11;
        h.textarea.dispatchEvent({ type: 'compositionend', data: 'hello' });
        assert.equal(events.length, 0);
        assert.equal(h.textarea.selectionStart, 6);
        assert.equal(h.textarea.selectionEnd, 6);

        // A later sync with no cancelIme does not re-trigger the DOM reset; changing text clears imeHardResetGen.
        valueWrites.length = 0;
        bridge.sync(h, 'prompt', 'hello world', 0, 4, 4, false);
        assert.deepEqual(valueWrites, []);
        assert.notEqual(h.imeHardResetGen, 0);
        bridge.sync(h, 'prompt', 'hello world!', 0, 12, 12, false);
        assert.equal(h.imeHardResetGen, 0);
    } finally {
        bridge.destroy(h);
    }
});

test('pointerdown on touch handle closes showMenu without refocusing textarea', () => {
    const { doc, body, events, h } = setup({ coarse: true });
    try {
        const spec = JSON.stringify({ items: [{ id: 'copy', title: 'Copy' }] });
        bridge.sync(h, 'editor', 'hello', 0, 5, 5, false);
        bridge.activate(h);
        bridge.syncTouchHandles(h, true, 10, 20, 40, true, 50, 20, 40, true);
        const startHandle = h.touchHandles.start.el;
        assert.equal(startHandle.getAttribute('data-rune-touch-handle'), 'start');

        bridge.showMenu(h, spec, 20, 40, 160, false);
        const menu = body.children.find(el => el.getAttribute('data-rune-menu') !== null);
        assert.ok(menu);
        assert.equal(doc.activeElement, menu);

        let focusCalls = 0;
        const origFocus = h.textarea.focus.bind(h.textarea);
        h.textarea.focus = (...args) => { focusCalls += 1; return origFocus(...args); };
        events.length = 0;

        doc.dispatchEvent({ type: 'pointerdown', target: startHandle, pointerType: 'touch', pointerId: 1 });
        assert.equal(body.children.find(el => el.getAttribute('data-rune-menu') !== null), undefined);
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.equal(focusCalls, 0);
        assert.notEqual(doc.activeElement, h.textarea);

        // Child element inside the touch handle (stem/dot) also skips refocus.
        bridge.showMenu(h, spec, 20, 40, 160, false);
        events.length = 0;
        doc.dispatchEvent({ type: 'pointerdown', target: startHandle.children[0], pointerType: 'touch', pointerId: 2 });
        assert.equal(body.children.find(el => el.getAttribute('data-rune-menu') !== null), undefined);
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.equal(focusCalls, 0);
        assert.notEqual(doc.activeElement, h.textarea);

        // Pointerdown outside both menu and touch handles still refocuses the active field.
        bridge.showMenu(h, spec, 20, 40, 160, false);
        events.length = 0;
        doc.dispatchEvent({ type: 'pointerdown', target: body, pointerType: 'touch', pointerId: 3 });
        assert.equal(body.children.find(el => el.getAttribute('data-rune-menu') !== null), undefined);
        assert.deepEqual(events, [{ kind: 'menu', id: null }]);
        assert.equal(focusCalls, 1);
        assert.equal(doc.activeElement, h.textarea);
    } finally {
        bridge.destroy(h);
    }
});

test('automation mode hides native ::placeholder and browser input chrome inside [data-rune-a11y] across all mount modes (#10918)', () => {
    const parseRules = css => String(css)
        .split('}')
        .map(chunk => chunk.trim())
        .filter(Boolean)
        .map(chunk => {
            const idx = chunk.indexOf('{');
            return {
                selector: idx >= 0 ? chunk.slice(0, idx).trim() : chunk,
                body: idx >= 0 ? chunk.slice(idx + 1).trim() : '',
            };
        });

    const assertAutoTextboxRules = (css, label) => {
        const rules = parseRules(css);
        const baseRule = rules.find(r => r.selector === '[data-rune-a11y] input,[data-rune-a11y] textarea');
        assert.ok(baseRule, `${label}: includes base input/textarea rule`);
        assert.ok(baseRule.body.includes('color:transparent!important'), `${label}: base sets color:transparent!important`);
        assert.ok(baseRule.body.includes('-webkit-text-fill-color:transparent!important'), `${label}: base sets -webkit-text-fill-color:transparent!important`);
        assert.ok(baseRule.body.includes('caret-color:transparent!important'), `${label}: base sets caret-color:transparent!important`);

        const phRule = rules.find(r => r.selector === '[data-rune-a11y] input::placeholder,[data-rune-a11y] textarea::placeholder');
        assert.ok(phRule, `${label}: includes isolated standard ::placeholder rule`);
        assert.doesNotMatch(phRule.selector, /::-webkit-|::-ms-|::-moz-/, `${label}: ::placeholder stays standard-only`);
        assert.ok(phRule.body.includes('color:transparent!important'), `${label}: ::placeholder sets color:transparent!important`);
        assert.ok(phRule.body.includes('-webkit-text-fill-color:transparent!important'), `${label}: ::placeholder sets -webkit-text-fill-color:transparent!important`);
        assert.ok(phRule.body.includes('opacity:0!important'), `${label}: ::placeholder sets opacity:0!important`);

        const webkitPhRule = rules.find(r => r.selector === '[data-rune-a11y] input::-webkit-input-placeholder,[data-rune-a11y] textarea::-webkit-input-placeholder');
        assert.ok(webkitPhRule, `${label}: includes isolated ::-webkit-input-placeholder rule`);
        assert.notEqual(webkitPhRule, phRule, `${label}: ::-webkit-input-placeholder is separate from ::placeholder`);
        assert.ok(webkitPhRule.body.includes('color:transparent!important'), `${label}: ::-webkit-input-placeholder sets color:transparent!important`);
        assert.ok(webkitPhRule.body.includes('-webkit-text-fill-color:transparent!important'), `${label}: ::-webkit-input-placeholder sets -webkit-text-fill-color:transparent!important`);
        assert.ok(webkitPhRule.body.includes('opacity:0!important'), `${label}: ::-webkit-input-placeholder sets opacity:0!important`);

        assert.ok(rules.some(r => r.selector === '[data-rune-a11y] input::selection,[data-rune-a11y] textarea::selection' && r.body.includes('background:transparent')), `${label}: hides native input selection highlight`);

        const searchRule = rules.find(r => r.selector.includes('::-webkit-search-cancel-button'));
        assert.ok(searchRule, `${label}: includes separate ::-webkit-search-* rule`);
        assert.doesNotMatch(searchRule.selector, /::-ms-/, `${label}: ::-webkit-search-* does not share selector with ::-ms-*`);
        assert.ok(searchRule.body.includes('display:none!important'), `${label}: hides ::-webkit-search-* controls`);

        const msClearRule = rules.find(r => r.selector.includes('::-ms-clear'));
        const msRevealRule = rules.find(r => r.selector.includes('::-ms-reveal'));
        assert.ok(msClearRule, `${label}: includes separate ::-ms-clear rule`);
        assert.ok(msRevealRule, `${label}: includes separate ::-ms-reveal rule`);
        assert.notEqual(msClearRule, msRevealRule, `${label}: ::-ms-clear and ::-ms-reveal are in distinct rule blocks`);
        assert.equal(msClearRule.selector, '[data-rune-a11y] input::-ms-clear', `${label}: ::-ms-clear selector is standalone`);
        assert.equal(msRevealRule.selector, '[data-rune-a11y] input::-ms-reveal', `${label}: ::-ms-reveal selector is standalone`);
        assert.ok(msClearRule.body.includes('display:none!important'), `${label}: ::-ms-clear sets display:none!important`);
        assert.ok(msRevealRule.body.includes('display:none!important'), `${label}: ::-ms-reveal sets display:none!important`);

        assert.ok(rules.some(r => r.selector === '[data-rune-a11y] input::-webkit-credentials-auto-fill-button' && r.body.includes('display:none!important')), `${label}: separates WebKit autofill button rule`);
    };

    const makeShadow = host => {
        const sr = {
            nodeType: 11,
            host,
            children: [],
            append(...nodes) {
                for (const n of nodes) {
                    n.parentElement = null;
                    n.parentNode = sr;
                    n.getRootNode = () => sr;
                    n.remove = () => {
                        const i = sr.children.indexOf(n);
                        if (i >= 0) sr.children.splice(i, 1);
                        n.parentNode = null;
                        n.parentElement = null;
                    };
                    sr.children.push(n);
                }
            },
            insertBefore(node, ref) {
                node.parentElement = null;
                node.parentNode = sr;
                node.getRootNode = () => sr;
                node.remove = () => {
                    const i = sr.children.indexOf(node);
                    if (i >= 0) sr.children.splice(i, 1);
                    node.parentNode = null;
                    node.parentElement = null;
                };
                const idx = ref ? sr.children.indexOf(ref) : -1;
                if (idx >= 0) sr.children.splice(idx, 0, node);
                else sr.children.push(node);
                return node;
            },
        };
        return sr;
    };

    const snapshot = JSON.stringify([
        { k: 'textbox', g: 'input', p: '#0/title', r: [10, 10, 200, 32], o: 'textbox', t: 'Title', v: '', ph: 'Enter title' },
        { k: 'textbox', g: 'input', p: '#0/search', r: [10, 50, 200, 32], o: 'searchbox', t: 'Search', v: '', ph: 'Search inbox' },
        { k: 'textbox', g: 'input', p: '#0/pw', r: [10, 90, 200, 32], o: 'textbox', t: 'Password', sec: true, ph: 'Enter password' },
        { k: 'textbox', g: 'textarea', p: '#0/notes', r: [10, 130, 200, 80], o: 'textbox', t: 'Notes', v: '', ml: true, ph: 'Write notes' },
    ]);

    const prevAuto = globalThis.RUNE_AUTOMATION;
    delete globalThis.RUNE_AUTOMATION;
    try {
        // 1. Default non-automation full-window mode injects no mirror or head <style data-rune-a11y-style>.
        {
            const { doc, body } = installDom();
            const canvas = doc.createElement('canvas');
            body.append(canvas);
            const h = bridge.mount(canvas, () => {}, false, false, false);
            try {
                assert.equal(h.a11yStyle, null);
                assert.equal(h.a11y.children.filter(c => c.tagName === 'STYLE').length, 0);
                assert.equal(doc.head.children.filter(c => c.hasAttribute('data-rune-a11y-style')).length, 0);
            } finally {
                bridge.destroy(h);
            }
        }

        // 2. Document mode without automation keeps PAGE_CSS only (no automation input rules).
        {
            const { doc, body } = installDom();
            const canvas = doc.createElement('canvas');
            body.append(canvas);
            const h = bridge.mount(canvas, () => {}, false, false, true);
            try {
                const styles = h.a11y.children.filter(c => c.tagName === 'STYLE');
                assert.equal(styles.length, 1);
                assert.equal(h.a11yStyle, null);
                assert.match(styles[0].textContent, /\[data-rune-a11y\] :focus-visible/);
                assert.doesNotMatch(styles[0].textContent, /::placeholder/);
                assert.equal(doc.head.children.filter(c => c.hasAttribute('data-rune-a11y-style')).length, 0);
            } finally {
                bridge.destroy(h);
            }
        }

        // 3. Automation mode across full-window, embedded, ShadowRoot, and document modes.
        const cases = [
            { label: 'full-window', embedded: false, page: false, shadow: false, viaGlobal: false },
            { label: 'embedded', embedded: true, page: false, shadow: false, viaGlobal: false },
            { label: 'shadow', embedded: true, page: false, shadow: true, viaGlobal: false },
            { label: 'document', embedded: false, page: true, shadow: false, viaGlobal: true },
        ];
        for (const c of cases) {
            if (c.viaGlobal) globalThis.RUNE_AUTOMATION = true;
            else delete globalThis.RUNE_AUTOMATION;
            const { doc, body } = installDom();
            const canvas = doc.createElement('canvas');
            let shadowRoot = null;
            if (c.shadow) {
                const host = doc.createElement('div');
                body.append(host);
                shadowRoot = makeShadow(host);
                host.shadowRoot = shadowRoot;
                shadowRoot.append(canvas);
            } else if (c.embedded) {
                const host = doc.createElement('div');
                body.append(host);
                host.append(canvas);
            } else {
                body.append(canvas);
            }
            const h = bridge.mount(canvas, () => {}, c.embedded, false, c.page, 'data-testid', !c.viaGlobal);
            try {
                if (!c.page) {
                    // Non-textbox sync stays lazy and keeps h.a11y.children free of <style>.
                    bridge.syncA11y(h, JSON.stringify([{ k: 'text', p: '#0/lbl', r: [0, 0, 100, 20], t: 'Label' }]));
                    assert.equal(h.a11yStyle, null, `${c.label}: no style before auto textbox exists`);
                    assert.equal(h.a11y.children.filter(n => n.tagName === 'STYLE').length, 0);
                }

                // Full syncA11y installs the textbox style lazily in !page mode and keeps placeholders intact.
                bridge.syncA11y(h, snapshot);
                let styleEl;
                if (c.page) {
                    const styles = h.a11y.children.filter(n => n.tagName === 'STYLE');
                    assert.equal(styles.length, 1, `${c.label}: single PAGE_CSS <style> inside [data-rune-a11y]`);
                    assert.equal(h.a11yStyle, null, `${c.label}: page mode does not allocate h.a11yStyle`);
                    assert.equal(doc.head.children.filter(n => n.hasAttribute('data-rune-a11y-style')).length, 0, `${c.label}: no duplicate head style in page mode`);
                    assert.equal(h.a11y.children.filter(n => n.hasAttribute('data-rune-a11y-style')).length, 0, `${c.label}: no duplicate data-rune-a11y-style in page mode`);
                    assert.equal(h.a11y.children[0], styles[0], `${c.label}: <style> stays first child in page mode`);
                    styleEl = styles[0];
                    const pageSelIdx = styleEl.textContent.indexOf('[data-rune-a11y] ::selection');
                    const inputSelIdx = styleEl.textContent.indexOf('[data-rune-a11y] input::selection');
                    assert.ok(pageSelIdx >= 0 && inputSelIdx > pageSelIdx, `${c.label}: input::selection overrides page ::selection`);
                } else {
                    const expectedRoot = c.shadow ? shadowRoot : doc.head;
                    assert.ok(h.a11yStyle, `${c.label}: installs h.a11yStyle on first auto textbox`);
                    assert.equal(h.a11yStyle.tagName, 'STYLE');
                    assert.equal(h.a11yStyle.getAttribute('data-rune-a11y-style'), '');
                    assert.ok(expectedRoot.children.includes(h.a11yStyle), `${c.label}: attaches <style data-rune-a11y-style> to ${c.shadow ? 'ShadowRoot' : 'document.head'}`);
                    if (c.shadow) {
                        assert.equal(doc.head.children.includes(h.a11yStyle), false, `${c.label}: does not leak style into document.head`);
                    }
                    assert.equal(expectedRoot.children.filter(n => n.hasAttribute('data-rune-a11y-style')).length, 1, `${c.label}: installs only one style per handle`);
                    assert.equal(h.a11y.children.filter(n => n.tagName === 'STYLE').length, 0, `${c.label}: h.a11y.children does not contain <style>`);
                    assert.equal(h.a11y.children.length, 4, `${c.label}: h.a11y.children holds only mirror controls`);
                    styleEl = h.a11yStyle;
                }

                assertAutoTextboxRules(styleEl.textContent, c.label);

                const title = h.a11yNodes.get('input:#0/title');
                const search = h.a11yNodes.get('input:#0/search');
                const pw = h.a11yNodes.get('input:#0/pw');
                const notes = h.a11yNodes.get('textarea:#0/notes');
                assert.equal(title.getAttribute('placeholder'), 'Enter title');
                assert.equal(search.getAttribute('placeholder'), 'Search inbox');
                assert.equal(pw.type, 'password');
                assert.equal(pw.value, '');
                assert.equal(pw.getAttribute('placeholder'), 'Enter password');
                assert.equal(notes.getAttribute('placeholder'), 'Write notes');
                assert.ok(title.style.cssText.includes('-webkit-text-fill-color:transparent'), `${c.label}: input inline style includes -webkit-text-fill-color:transparent`);
                assert.ok(notes.style.cssText.includes('-webkit-text-fill-color:transparent'), `${c.label}: textarea inline style includes -webkit-text-fill-color:transparent`);

                bridge.syncA11y(h, JSON.stringify({
                    p: 1,
                    u: [{ k: 'textbox', g: 'input', p: '#0/title', r: [10, 10, 200, 32], o: 'textbox', t: 'Title', v: '', ph: 'Updated title' }],
                    o: { '': ['input:#0/title', 'input:#0/search', 'input:#0/pw', 'textarea:#0/notes'] },
                }));
                assert.equal(h.a11yNodes.get('input:#0/title').getAttribute('placeholder'), 'Updated title');
                if (c.page) {
                    assert.equal(h.a11y.children[0], styleEl, `${c.label}: <style> stays first child after incremental patch`);
                } else {
                    assert.equal(h.a11y.children.filter(n => n.tagName === 'STYLE').length, 0, `${c.label}: incremental patch does not inject <style> into h.a11y`);
                    assert.equal(h.a11y.children.length, 4);
                }
            } finally {
                const prevStyle = h.a11yStyle;
                bridge.destroy(h);
                assert.equal(h.a11yStyle, null, `${c.label}: destroy clears h.a11yStyle`);
                if (prevStyle) {
                    const expectedRoot = c.shadow ? shadowRoot : doc.head;
                    assert.equal(expectedRoot.children.includes(prevStyle), false, `${c.label}: destroy removes h.a11yStyle from root`);
                }
            }
        }

        // 4. Two handles sharing document.head keep independent <style data-rune-a11y-style> elements.
        delete globalThis.RUNE_AUTOMATION;
        {
            const { doc, body } = installDom();
            const c1 = doc.createElement('canvas');
            const c2 = doc.createElement('canvas');
            body.append(c1, c2);
            const h1 = bridge.mount(c1, () => {}, false, false, false, 'data-testid', true);
            const h2 = bridge.mount(c2, () => {}, false, false, false, 'data-testid', true);
            try {
                bridge.syncA11y(h1, snapshot);
                bridge.syncA11y(h2, snapshot);
                assert.ok(h1.a11yStyle && h2.a11yStyle && h1.a11yStyle !== h2.a11yStyle);
                assert.equal(doc.head.children.filter(n => n.hasAttribute('data-rune-a11y-style')).length, 2);

                const s1 = h1.a11yStyle;
                bridge.destroy(h1);
                assert.equal(h1.a11yStyle, null);
                assert.equal(doc.head.children.includes(s1), false, 'destroying first handle removes its style');
                assert.ok(doc.head.children.includes(h2.a11yStyle), 'destroying first handle keeps surviving handle style');

                const s2 = h2.a11yStyle;
                bridge.destroy(h2);
                assert.equal(h2.a11yStyle, null);
                assert.equal(doc.head.children.includes(s2), false, 'destroying second handle removes its style');
                assert.equal(doc.head.children.filter(n => n.hasAttribute('data-rune-a11y-style')).length, 0);
            } finally {
                if (!h1.disposed) bridge.destroy(h1);
                if (!h2.disposed) bridge.destroy(h2);
            }
        }

        // 5. Minimal DOM missing document.head does not throw when creating an automation textbox.
        {
            const { doc, body } = installDom();
            const canvas = doc.createElement('canvas');
            body.append(canvas);
            const h = bridge.mount(canvas, () => {}, true, false, false, 'data-testid', true);
            doc.head = null;
            try {
                bridge.syncA11y(h, snapshot);
                assert.equal(h.a11yStyle, null);
                assert.equal(h.a11y.children.length, 4);
            } finally {
                bridge.destroy(h);
            }
        }
    } finally {
        if (prevAuto === undefined) delete globalThis.RUNE_AUTOMATION;
        else globalThis.RUNE_AUTOMATION = prevAuto;
    }
});

test('syncA11y aligns button/combobox/switch text runs, label_only aria-label, and legacy button compatibility', () => {
    const { h } = setup();
    try {
        // Root [data-rune-a11y] isolates alignment, kerning, synthesis, and box-sizing.
        assert.match(h.a11y.style.cssText, /text-align:start;/);
        assert.match(h.a11y.style.cssText, /font-kerning:normal;/);
        assert.match(h.a11y.style.cssText, /font-synthesis:none;/);
        assert.match(h.a11y.style.cssText, /box-sizing:border-box;/);

        bridge.syncA11y(h, JSON.stringify([
            // 1. Tab button with positioned visible text span matching accessible name.
            {
                k: 'button', p: '#0/tab', o: 'tab', r: [0, 0, 140, 28], t: 'Projects',
                s: 13, f: ['sans', 500, 16, 0, false, 'center'],
                u: [{ t: 'Projects', r: [30, 6, 48, 16] }],
            },
            // 2. Combobox trigger with distinct label_only accessible name and positioned visual value.
            {
                k: 'button', p: '#0/select', o: 'combobox', r: [0, 32, 180, 28],
                t: 'New sessions start in', lo: true, v: 'Current project',
                s: 13, f: ['sans', 400, 16, 0, false, 'start'],
                u: [{ t: 'Current project', r: [8, 4, 92, 16] }],
            },
            // 3. Switch with label_only and no visible child text (no phantom Ctrl+F hit).
            {
                k: 'button', p: '#0/sw', o: 'switch', r: [0, 64, 36, 20],
                t: 'Auto-accept permissions', lo: true, c: 'true',
            },
            // 4. Icon-only link with label_only keeps href, sets aria-label, and empties textContent.
            {
                k: 'link', p: '#0/gh', r: [0, 88, 24, 24],
                h: 'https://github.com/anomalyco/rune', t: 'GitHub', lo: true,
            },
            // 5. Legacy button without lo or u preserves existing textContent and omits aria-label.
            {
                k: 'button', p: '#0/apply', r: [0, 116, 80, 28], t: 'Apply',
            },
        ]));

        const tab = h.a11yNodes.get('button:#0/tab');
        assert.equal(tab.getAttribute('role'), 'tab');
        assert.equal(tab.getAttribute('aria-label'), null);
        assert.match(tab.style.cssText, /text-align:start;/);
        assert.equal(tab.children.length, 1);
        assert.equal(tab.children[0].tagName, 'SPAN');
        assert.equal(tab.children[0].textContent, 'Projects');
        assert.match(tab.children[0].style.cssText, /position:absolute;left:30px;top:6px;width:48px;height:16px;/);
        assert.match(tab.children[0].style.cssText, /font-size:13px;line-height:16px;/);

        const sel = h.a11yNodes.get('button:#0/select');
        assert.equal(sel.getAttribute('role'), 'combobox');
        assert.equal(sel.getAttribute('aria-label'), 'New sessions start in');
        assert.equal(sel.children.length, 1);
        assert.equal(sel.children[0].textContent, 'Current project');
        assert.match(sel.children[0].style.cssText, /left:8px;top:4px;width:92px;height:16px;/);

        const sw = h.a11yNodes.get('button:#0/sw');
        assert.equal(sw.getAttribute('aria-label'), 'Auto-accept permissions');
        assert.equal(sw.textContent, '');
        assert.equal(sw.children.length, 0);

        const gh = h.a11yNodes.get('a:#0/gh');
        assert.equal(gh.getAttribute('aria-label'), 'GitHub');
        assert.equal(gh.href, 'https://github.com/anomalyco/rune');
        assert.equal(gh.textContent, '');

        const apply = h.a11yNodes.get('button:#0/apply');
        assert.equal(apply.getAttribute('aria-label'), null);
        assert.equal(apply.textContent, 'Apply');
        assert.match(apply.style.cssText, /text-align:start;/);
    } finally {
        bridge.destroy(h);
    }
});

test('syncFamilies preserves unquoted CSS generic keywords and quotes custom families', () => {
    const { h } = setup();
    try {
        const props = new Map();
        h.a11y.style.setProperty = (k, v) => props.set(k, v);
        bridge.syncFamilies(
            h,
            'IBM Plex Sans, system-ui, -apple-system, BlinkMacSystemFont, sans-serif, Inter',
            'ui-monospace, JetBrains Mono, monospace',
        );
        assert.equal(
            props.get('--rune-sans'),
            '"IBM Plex Sans",system-ui,-apple-system,BlinkMacSystemFont,sans-serif,"Inter"',
        );
        assert.equal(
            props.get('--rune-mono'),
            'ui-monospace,"JetBrains Mono",monospace',
        );
        assert.equal(h.sansCss, props.get('--rune-sans'));
        assert.equal(h.monoCss, props.get('--rune-mono'));
    } finally {
        bridge.destroy(h);
    }
});

test('calibrateLetterSpacing shrinks mismatch, skips sub-0.35px noise, clamps extremes, and recalibrates on font load', async () => {
    const prevOffscreenDesc = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    let charWidth = 10;
    let measureCalls = 0;
    const seenFonts = [];
    Object.defineProperty(globalThis, 'OffscreenCanvas', { configurable: true, writable: true, value: class MockOffscreenCanvas {
        getContext(kind) {
            if (kind !== '2d') return null;
            return {
                font: '',
                letterSpacing: '0px',
                measureText(text) {
                    measureCalls += 1;
                    seenFonts.push(this.font);
                    return { width: Array.from(text).length * charWidth };
                },
            };
        }
    } });
    const { doc, h } = setup();
    const fontListeners = new Set();
    doc.fonts = {
        status: 'loaded',
        addEventListener(type, fn) { if (type === 'loadingdone') fontListeners.add(fn); },
        removeEventListener(type, fn) { if (type === 'loadingdone') fontListeners.delete(fn); },
    };
    // Re-mount so doc.fonts listener attaches.
    bridge.destroy(h);
    const canvas = doc.createElement('canvas');
    doc.body.append(canvas);
    const h2 = bridge.mount(canvas, () => {}, false, false, false);
    const fontLoadHookKey = Symbol.for('rune.fontLoadHooks');
    try {
        bridge.syncFamilies(h2, 'Inter, system-ui', 'ui-monospace');
        // 11 chars ("hello world") => 10 gaps. rawW = 110. targetW = 90 => diff = -20 => -2px/gap.
        // 6 chars ("abcdef") => 5 gaps. rawW = 60. targetW = 60.2 => diff = +0.2 (<= 0.35) => 0px.
        // 3 chars ("abc") => 2 gaps. rawW = 30. targetW = 100 => diff = +70 => clamped to +4px/gap.
        bridge.syncA11y(h2, JSON.stringify([
            { k: 'text', p: '#0/shrink', r: [0, 0, 200, 20], s: 14, f: ['sans', 400, 18, 0, false, 'start'], t: 'hello world', tw: 90 },
            { k: 'text', p: '#0/noise', r: [0, 24, 200, 20], s: 14, f: ['sans', 400, 18, 0, false, 'start'], t: 'abcdef', tw: 60.2 },
            { k: 'text', p: '#0/clamp', r: [0, 48, 200, 20], s: 14, f: ['sans', 400, 18, 0, false, 'start'], t: 'abc', tw: 100 },
            {
                k: 'button', p: '#0/btn', r: [0, 72, 160, 28], t: 'Projects',
                s: 13, f: ['sans', 500, 16, 0, false, 'start'],
                u: [{ t: 'Projects', r: [20, 6, 73, 16] }],
            },
        ]));
        assert.ok(seenFonts.some(f => f.includes('"Inter",system-ui,sans-serif') && !f.includes('var(')), 'measureText receives resolved font stack without var()');
        assert.match(h2.a11yNodes.get('p:#0/shrink').style.cssText, /letter-spacing:-2px;/);
        assert.match(h2.a11yNodes.get('p:#0/noise').style.cssText, /letter-spacing:0px;/);
        assert.match(h2.a11yNodes.get('p:#0/clamp').style.cssText, /letter-spacing:4px;/);
        // "Projects" (8 chars, 7 gaps): rawW=80, targetW=73 => diff=-7 => -1px.
        const btnSpan = h2.a11yNodes.get('button:#0/btn').children[0];
        assert.match(btnSpan.style.cssText, /letter-spacing:-1px;/);

        // Cache avoids redundant measureText calls on identical font/text; syncFamilies invalidates cache.
        const callsAfterFirst = measureCalls;
        bridge.syncFamilies(h2, 'Inter, system-ui', 'ui-monospace');
        assert.equal(measureCalls, callsAfterFirst, 'unchanged syncFamilies keeps measureCache');

        charWidth = 8; // Loaded webfont now matches slightly narrower metrics.
        bridge.syncFamilies(h2, 'Geist, system-ui', 'ui-monospace');
        await Promise.resolve();
        assert.ok(measureCalls > callsAfterFirst, 'changed syncFamilies invalidates cache and recalibrates');
        // "hello world": rawW=88, targetW=90 => diff=+2 => +0.2px.
        assert.match(h2.a11yNodes.get('p:#0/shrink').style.cssText, /letter-spacing:0\.2px;/);
        // "Projects": rawW=64, targetW=73 => diff=+9 => 9/7 = 1.286px.
        assert.match(btnSpan.style.cssText, /letter-spacing:1\.286px;/);

        // document.fonts loadingdone invalidates cache and recalibrates live nodes.
        charWidth = 9;
        for (const fn of fontListeners) fn({ fontfaces: [] });
        await Promise.resolve();
        // "hello world": rawW=99, targetW=90 => diff=-9 => -0.9px.
        assert.match(h2.a11yNodes.get('p:#0/shrink').style.cssText, /letter-spacing:-0\.9px;/);
        assert.ok(globalThis[fontLoadHookKey]?.size >= 1, 'addFontFace hook is registered while mounted');
    } finally {
        bridge.destroy(h2);
        assert.equal(fontListeners.size, 0, 'destroy removes document.fonts loadingdone listener');
        if (prevOffscreenDesc) Object.defineProperty(globalThis, 'OffscreenCanvas', prevOffscreenDesc);
        else delete globalThis.OffscreenCanvas;
    }
});

test('syncA11y renders multi-line inline runs with tw and sw without absolute positioning and preserves full text', () => {
    const prevOffscreenDesc = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    Object.defineProperty(globalThis, 'OffscreenCanvas', { configurable: true, writable: true, value: class MockOffscreenCanvas {
        getContext(kind) {
            if (kind !== '2d') return null;
            return { font: '', measureText: text => ({ width: Array.from(text).length * 10 }) };
        }
    } });
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'text', p: '#0/para', r: [0, 0, 200, 36],
                s: 14, f: ['sans', 400, 18, 0, false, 'start'],
                u: [
                    // "Ask about " -> body "Ask about" (9 chars, 8 gaps, rawW=90, tw=82 => -1px), trail " " with sw=38.
                    { t: 'Ask about ', tw: 82, sw: 38 },
                    { t: 'projects', tw: 80 },
                ],
            },
        ]));
        const p = h.a11yNodes.get('p:#0/para');
        assert.equal(p.children.length, 3);
        assert.match(p.children[0].style.cssText, /display:inline;letter-spacing:-1px;/);
        assert.equal(p.children[0].textContent, 'Ask about');
        assert.match(p.children[1].style.cssText, /display:inline;padding-right:38px;/);
        assert.equal(p.children[1].textContent, ' ');
        assert.match(p.children[2].style.cssText, /display:inline;letter-spacing:0px;/);
        assert.equal(p.children[2].textContent, 'projects');
        for (const child of p.children) {
            assert.doesNotMatch(child.style.cssText, /position:absolute/);
            assert.equal(child.tagName, 'SPAN');
        }
        assert.equal(p.children.map(c => c.textContent).join(''), 'Ask about projects');
    } finally {
        bridge.destroy(h);
        if (prevOffscreenDesc) Object.defineProperty(globalThis, 'OffscreenCanvas', prevOffscreenDesc);
        else delete globalThis.OffscreenCanvas;
    }
});

test('syncA11y separates sibling positioned control runs with a space text node, wraps clipped textbox runs, drops replaced calibrated nodes, and sanitizes syncFamilies', () => {
    const prevOffscreenDesc = Object.getOwnPropertyDescriptor(globalThis, 'OffscreenCanvas');
    Object.defineProperty(globalThis, 'OffscreenCanvas', { configurable: true, writable: true, value: class MockOffscreenCanvas {
        getContext(kind) {
            if (kind !== '2d') return null;
            return { font: '', measureText: text => ({ width: Array.from(text).length * 10 }) };
        }
    } });
    const { h } = setup();
    try {
        // 1. Two sibling positioned labels inside a button insert a literal ' ' separator without shifting spans.
        // 2. Single-run button still emits zero extra text nodes.
        // 3. Unfocused textbox with clip_box wraps the scrolled run inside an overflow:hidden;overflow:clip inset container.
        // 4. Multi-line wrapped run with trailing space calibrates visible glyphs against tw (excluding hanging space).
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'button', p: '#0/save', r: [0, 0, 120, 28], t: 'Save Ctrl+S',
                s: 13, f: ['sans', 500, 16, 0, false, 'start'],
                u: [
                    { t: 'Save', r: [8, 4, 30, 16] },
                    { t: 'Ctrl+S', r: [56, 4, 48, 16], sb: 1 },
                ],
            },
            {
                k: 'button', p: '#0/wrap-latin', r: [0, 0, 40, 40], t: 'foobar',
                s: 13, f: ['sans', 400, 16, 0, false, 'start'],
                u: [
                    { t: 'foo', r: [4, 4, 24, 16] },
                    { t: 'bar', r: [4, 20, 24, 16] },
                ],
            },
            {
                k: 'button', p: '#0/wrap-cjk', r: [0, 0, 56, 40], t: '日本語テスト',
                s: 13, f: ['sans', 400, 16, 0, false, 'start'],
                u: [
                    { t: '日本語', r: [4, 4, 42, 16] },
                    { t: 'テスト', r: [4, 20, 42, 16] },
                ],
            },
            {
                k: 'button', p: '#0/solo', r: [0, 32, 80, 28], t: 'Close',
                s: 13, f: ['sans', 500, 16, 0, false, 'start'],
                u: [{ t: 'Close', r: [10, 4, 36, 16] }],
            },
            {
                k: 'textbox', p: '#0/field', o: 'textbox', r: [0, 64, 120, 28], t: 'Query', v: 'long-query-text',
                s: 14, f: ['sans', 400, 18, 0, false, 'start'],
                cb: [8, 0, 104, 28],
                u: [{ t: 'long-query-text', r: [-12, 5, 150, 18] }],
            },
            {
                k: 'text', p: '#0/wrap', r: [0, 96, 140, 36],
                s: 14, f: ['sans', 400, 18, 0, false, 'start'],
                // "Hello " has visible body "Hello" (5 chars * 10 = 50px). tw = 50 (visible advance, NOT 60 with trailing space).
                // With trailing space width 10, sw = 140 - 60 = 80. Visible body must stay at letter-spacing:0px.
                u: [
                    { t: 'Hello ', tw: 50, sw: 80 },
                    { t: 'world', tw: 50 },
                ],
            },
        ]));

        const save = h.a11yNodes.get('button:#0/save');
        assert.equal(save.children.length, 3);
        assert.equal(save.children[0].tagName, 'SPAN');
        assert.equal(save.children[1].tagName, '#TEXT');
        assert.equal(save.children[1].textContent, ' ');
        assert.equal(save.children[2].tagName, 'SPAN');
        assert.equal(save.children.map(c => c.textContent).join(''), 'Save Ctrl+S');
        assert.match(save.children[0].style.cssText, /left:8px;top:4px;/);
        assert.match(save.children[2].style.cssText, /left:56px;top:4px;/);

        const wrapLatin = h.a11yNodes.get('button:#0/wrap-latin');
        assert.equal(wrapLatin.children.length, 2);
        assert.equal(wrapLatin.children.map(c => c.textContent).join(''), 'foobar');

        const wrapCjk = h.a11yNodes.get('button:#0/wrap-cjk');
        assert.equal(wrapCjk.children.length, 2);
        assert.equal(wrapCjk.children.map(c => c.textContent).join(''), '日本語テスト');

        const solo = h.a11yNodes.get('button:#0/solo');
        assert.equal(solo.children.length, 1);

        const field = h.a11yNodes.get('div:#0/field');
        assert.equal(field.children.length, 1);
        const clip = field.children[0];
        assert.equal(clip.tagName, 'SPAN');
        assert.match(clip.style.cssText, /position:absolute;left:8px;top:0px;width:104px;height:28px;overflow:hidden;overflow:clip;/);
        assert.equal(clip.children.length, 1);
        assert.match(clip.children[0].style.cssText, /left:-20px;top:5px;width:150px;height:18px;/);
        assert.equal(clip.children[0].textContent, 'long-query-text');

        const wrap = h.a11yNodes.get('p:#0/wrap');
        assert.match(wrap.children[0].style.cssText, /display:inline;letter-spacing:0px;/, 'trailing space must not stretch visible word');
        assert.match(wrap.children[1].style.cssText, /display:inline;padding-right:80px;/);

        // 5. Same-path tag replacement (text <p> -> heading <h2>) immediately evicts old calibrated node.
        const oldWrap = wrap;
        assert.equal(h.a11yCalibrated.has(oldWrap), true);
        bridge.syncA11y(h, JSON.stringify([
            { k: 'heading', l: 2, p: '#0/wrap', r: [0, 96, 140, 24], s: 18, f: ['sans', 600, 22, 0, false, 'start'], t: 'Title', tw: 45 },
        ]));
        assert.equal(h.a11yCalibrated.has(oldWrap), false, 'replaced node evicted from a11yCalibrated');
        assert.equal(oldWrap._calItem, undefined);
        const newWrap = h.a11yNodes.get('h2:#0/wrap');
        assert.equal(h.a11yCalibrated.has(newWrap), true);
        assert.equal(h.a11yCalibrated.size, 1);

        // 6. syncFamilies strips control chars, newlines, semicolons, braces, angle brackets, quotes, and backslashes.
        const props = new Map();
        h.a11y.style.setProperty = (k, v) => props.set(k, v);
        bridge.syncFamilies(h, 'Inter;\n}body{color:red}<script>\x00"\\, system-ui', 'Jet\r\nBrains;Mono');
        const sansVal = props.get('--rune-sans');
        const monoVal = props.get('--rune-mono');
        for (const v of [sansVal, monoVal]) {
            assert.doesNotMatch(v, /[\u0000-\u001f\u007f-\u009f;{}<>\\]/);
        }
        assert.match(sansVal, /,system-ui,sans-serif$/);
        assert.match(monoVal, /,monospace$/);
    } finally {
        bridge.destroy(h);
        if (prevOffscreenDesc) Object.defineProperty(globalThis, 'OffscreenCanvas', prevOffscreenDesc);
        else delete globalThis.OffscreenCanvas;
    }
});

test('app-mode accessibility mirror clips containers with overflow:clip while preserving page, scroll_x, and automation inputs (#11436)', () => {
    const hasClip = css => css.includes('overflow:hidden;overflow:clip;');

    // 1. Fixed app-mode [data-rune-a11y], [data-rune-focus-container], scroll groups (including ul/ol),
    //    cb inset clip span, non-input leaf controls, and scroll_x.
    {
        const { h } = setup({ embedded: false, page: false });
        try {
            assert.ok(hasClip(h.a11y.style.cssText), `fixed a11y root: ${h.a11y.style.cssText}`);
            assert.ok(h.a11y.style.cssText.includes('position:fixed;inset:0;'));

            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Save', r: [10, 20, 80, 24] }));
            assert.ok(hasClip(h.focusContainer.style.cssText), `fixed focusContainer: ${h.focusContainer.style.cssText}`);

            bridge.syncA11y(h, JSON.stringify([
                { k: 'group', g: 'section', o: 'region', i: 'rows', p: '#0/rows', r: [10, 30, 300, 120], sc: [0, 0], t: 'Rows' },
                { k: 'group', g: 'div', p: '#0/plain', r: [10, 160, 300, 40] },
                { k: 'group', g: 'ul', i: 'ulist', p: '#0/ulist', r: [10, 210, 200, 100], sc: [0, 12] },
                { k: 'group', g: 'ol', i: 'olist', p: '#0/olist', r: [220, 210, 200, 100], sc: [0, 8] },
                { k: 'scroll_x', p: '#0/sx', r: [10, 320, 200, 40], sc: [0, 0] },
                { k: 'link', p: '#0/link', r: [10, 370, 100, 20], h: 'https://example.com', t: 'Docs' },
                { k: 'link', p: '#0/link-dis', r: [120, 370, 100, 20], h: 'https://example.com', t: 'Disabled', dis: true },
                { k: 'textbox', p: '#0/tb', o: 'textbox', r: [10, 400, 120, 28], t: 'Query', v: 'abc', cb: [4, 2, 112, 24], u: [{ t: 'abc', r: [6, 4, 30, 18] }] },
                { k: 'button', p: '#0/btn', r: [10, 440, 80, 28], t: 'Save' },
                { k: 'image', p: '#0/img', r: [100, 440, 40, 40], t: 'Logo' },
                { k: 'progressbar', p: '#0/pb', r: [150, 440, 100, 12], t: 'Loading' },
                { k: 'text', p: '#0/txt', r: [10, 490, 140, 20], t: 'Plain' },
            ]));

            const rows = h.a11yNodes.get('section:#0/rows');
            assert.ok(hasClip(rows.style.cssText), `scroll group: ${rows.style.cssText}`);
            assert.ok(rows._scrollContent.style.cssText.includes('overflow:visible;'));

            const plain = h.a11yNodes.get('div:#0/plain');
            assert.ok(plain.style.cssText.includes('overflow:visible;'));
            assert.ok(!plain.style.cssText.includes('overflow:clip'));

            const ulist = h.a11yNodes.get('ul:#0/ulist');
            assert.ok(hasClip(ulist.style.cssText), `ul scroll wrapper: ${ulist.style.cssText}`);
            assert.equal(ulist._scrollContent.tagName, 'UL');
            assert.ok(ulist._scrollContent.style.cssText.includes('overflow:visible;'));

            const olist = h.a11yNodes.get('ol:#0/olist');
            assert.ok(hasClip(olist.style.cssText), `ol scroll wrapper: ${olist.style.cssText}`);
            assert.equal(olist._scrollContent.tagName, 'OL');
            assert.ok(olist._scrollContent.style.cssText.includes('overflow:visible;'));

            const sx = h.a11yNodes.get('div:#0/sx');
            assert.ok(sx.style.cssText.includes('overflow-x:auto;overflow-y:hidden;'), `scroll_x: ${sx.style.cssText}`);
            assert.ok(!sx.style.cssText.includes('overflow:clip'));

            for (const key of ['a:#0/link', 'a:#0/link-dis', 'div:#0/tb', 'button:#0/btn', 'div:#0/img', 'div:#0/pb', 'p:#0/txt']) {
                const el = h.a11yNodes.get(key);
                assert.ok(el, `missing mirror node ${key}`);
                assert.ok(hasClip(el.style.cssText), `${key}: ${el.style.cssText}`);
            }
            const tbClip = h.a11yNodes.get('div:#0/tb').children[0];
            assert.equal(tbClip.tagName, 'SPAN');
            assert.ok(hasClip(tbClip.style.cssText), `cb clip span: ${tbClip.style.cssText}`);
        } finally {
            bridge.destroy(h);
        }
    }

    // 2. Embedded app-mode [data-rune-a11y] and [data-rune-focus-container].
    {
        const { doc, body } = installDom();
        const host = doc.createElement('div');
        const canvas = doc.createElement('canvas');
        host.append(canvas);
        body.append(host);
        const h = bridge.mount(canvas, () => {}, true, false, false);
        try {
            assert.ok(hasClip(h.a11y.style.cssText), `embedded a11y root: ${h.a11y.style.cssText}`);
            assert.ok(h.a11y.style.cssText.includes('position:absolute;inset:0;'));
            bridge.focusA11y(h, JSON.stringify({ o: 'button', t: 'Run', r: [4, 8, 60, 24] }));
            assert.ok(hasClip(h.focusContainer.style.cssText), `embedded focusContainer: ${h.focusContainer.style.cssText}`);
        } finally {
            bridge.destroy(h);
        }
    }

    // 3. Page-mode [data-rune-a11y] keeps overflow-x:clip; without vertical clip.
    {
        const { h } = setup({ page: true });
        try {
            assert.ok(h.a11y.style.cssText.includes('overflow-x:clip;'), `page a11y root: ${h.a11y.style.cssText}`);
            assert.ok(!h.a11y.style.cssText.includes('overflow-y:clip'));
            assert.ok(!h.a11y.style.cssText.includes('overflow:clip'));
            assert.ok(!h.a11y.style.cssText.includes('overflow:hidden'));
        } finally {
            bridge.destroy(h);
        }
    }

    // 4. Automation mode keeps overflow:hidden; (no overflow:clip) on native <input>/<textarea>
    //    so caret scrolling keeps working, while non-input controls still use overflow:clip.
    {
        const { doc, body } = installDom();
        const canvas = doc.createElement('canvas');
        body.append(canvas);
        const h = bridge.mount(canvas, () => {}, false, false, false, 'data-testid', true);
        try {
            bridge.syncA11y(h, JSON.stringify([
                { k: 'textbox', g: 'input', p: '#0/in', o: 'textbox', r: [10, 10, 200, 32], t: 'Name', v: '' },
                { k: 'textbox', g: 'textarea', p: '#0/ta', o: 'textbox', ml: true, r: [10, 50, 200, 80], t: 'Notes', v: '' },
                { k: 'button', p: '#0/ok', r: [10, 140, 80, 28], t: 'OK' },
            ]));
            const input = h.a11yNodes.get('input:#0/in');
            const textarea = h.a11yNodes.get('textarea:#0/ta');
            assert.ok(input.style.cssText.includes('overflow:hidden;'), `auto input: ${input.style.cssText}`);
            assert.ok(!input.style.cssText.includes('overflow:clip'), `auto input must keep overflow:hidden: ${input.style.cssText}`);
            assert.ok(textarea.style.cssText.includes('overflow:hidden;'), `auto textarea: ${textarea.style.cssText}`);
            assert.ok(!textarea.style.cssText.includes('overflow:clip'), `auto textarea must keep overflow:hidden: ${textarea.style.cssText}`);
            assert.ok(hasClip(h.a11yNodes.get('button:#0/ok').style.cssText));
        } finally {
            bridge.destroy(h);
        }
    }

    // 5. linkContains clips scrolled-out inline links under both overflow:'clip' and overflow:'hidden'.
    for (const overflow of ['clip', 'hidden']) {
        const { canvas, h } = setup();
        try {
            bridge.syncA11y(h, JSON.stringify([
                { k: 'group', g: 'div', p: '#0/sc', r: [0, 0, 320, 140], sc: [0, 0] },
                {
                    k: 'text', p: '#0/sc/t', a: 0, r: [12, 24, 160, 20], t: 'Open docs',
                    u: [{ t: 'Open ' }, { t: 'docs', h: 'https://example.com/docs', p: '#0/sc/t', i: 0 }],
                },
            ]));
            const sc = h.a11yNodes.get('div:#0/sc');
            sc.style.overflow = overflow;
            sc.getBoundingClientRect = () => ({ left: 0, top: 0, right: 320, bottom: 140, width: 320, height: 140 });
            const a = h.a11y.querySelectorAll('a[target="_blank"]')[0];
            assert.ok(a);

            // Pointer over the link's own client rect, but below the clipped scroller viewport.
            a.getClientRects = () => [{ left: 60, top: 170, right: 100, bottom: 190, width: 40, height: 20 }];
            canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 180 });
            assert.equal(h.hoverLink, null, `link outside ${overflow} scroller must not arm`);

            // Pointer over the same link once inside the scroller viewport.
            a.getClientRects = () => [{ left: 60, top: 40, right: 100, bottom: 60, width: 40, height: 20 }];
            canvas.dispatchEvent({ type: 'pointermove', pointerType: 'mouse', buttons: 0, clientX: 80, clientY: 50 });
            assert.equal(h.hoverLink, a, `link inside ${overflow} scroller must arm`);

            // Disarms on subsequent syncA11y if the link is still under the pointer rect-wise
            // but clipped by the ancestor scroller (e.g. ancestor viewport shrunk above pointer).
            sc.getBoundingClientRect = () => ({ left: 0, top: 0, right: 320, bottom: 30, width: 320, height: 30 });
            bridge.syncA11y(h, JSON.stringify({ p: 1, u: [{ k: 'group', g: 'div', p: '#0/sc', r: [0, 0, 320, 30], sc: [0, 0] }] }));
            assert.equal(h.hoverLink, null, `link clipped by ${overflow} scroller must disarm on sync`);
        } finally {
            bridge.destroy(h);
        }
    }
});

test('ownsFocusTarget covers owned companion DOM, isolates sibling islands, and preserves held modifiers across canvas-to-input handoffs', () => {
    const { doc, win, canvas, events, h } = setup({ automation: true });
    const canvasB = doc.createElement('canvas');
    doc.body.append(canvasB);
    const eventsB = [];
    const hB = bridge.mount(canvasB, raw => { eventsB.push(JSON.parse(raw)); return true; }, true, false, false);
    try {
        // Populate a11y mirror (with automation textbox), focus proxy, popup menu, and temp clipboard.
        bridge.syncA11y(h, JSON.stringify([
            { k: 'textbox', g: 'input', p: '#0/search', r: [0, 0, 120, 28], l: 'Search' },
            { k: 'button', p: '#0/submit', r: [0, 32, 80, 28], t: 'Submit' },
        ]));
        const mirrorField = h.a11yNodes.get('input:#0/search');
        const mirrorButton = h.a11yNodes.get('button:#0/submit');
        assert.ok(mirrorField);
        assert.ok(mirrorButton);
        bridge.focusA11y(h, JSON.stringify({ p: '#0/btn', k: 'button', l: 'Go', r: [0, 0, 60, 24] }));
        bridge.showMenu(h, JSON.stringify({ items: [{ id: 'copy', title: 'Copy' }] }), 10, 10, 120, false);
        const menuEl = h.menu.menus[0].menu;
        const menuRow = h.menu.menus[0].rows[0].row;
        const clipboardField = doc.createElement('textarea');
        clipboardField.setAttribute('data-rune-clipboard', '');
        const hostInput = doc.createElement('input');
        doc.body.append(hostInput);

        // Owned targets return true.
        for (const owned of [canvas, h.textarea, h.input, h.password, h.form, mirrorField, h.focusContainer, menuEl, menuRow, clipboardField]) {
            assert.equal(bridge.ownsFocusTarget(h, owned), true);
        }
        // Unowned targets and sibling island targets return false.
        for (const external of [null, undefined, hostInput, canvasB, hB.textarea, hB.input, hB.password, hB.a11y]) {
            assert.equal(bridge.ownsFocusTarget(h, external), false);
        }

        bridge.hideMenu(h);
        bridge.destroy(hB);
        assert.equal(bridge.ownsFocusTarget(hB, canvasB), false, 'destroyed handle owns nothing');

        // Hold Meta on canvas, then move focus from canvas -> hidden textarea and back.
        // Neither transition may clear h.modBits or emit a mods-clear event.
        canvas.focus();
        events.length = 0;
        win.dispatchEvent({ type: 'keydown', target: canvas, key: 'Meta', metaKey: true });
        assert.equal(h.modBits, 8);
        assert.equal(events.filter(e => e.kind === 'mods' && e.meta === true).length, 1);
        events.length = 0;

        h.textarea.inert = false;
        h.textarea.focus();
        assert.equal(h.modBits, 8, 'canvas -> textarea must keep held Meta');
        assert.deepEqual(events.filter(e => e.kind === 'mods'), []);

        // Temporary clipboard focus while on textarea must also keep held Meta.
        h.textarea.dispatchEvent({ type: 'blur', relatedTarget: clipboardField });
        assert.equal(h.modBits, 8, 'textarea -> data-rune-clipboard must keep held Meta');
        assert.deepEqual(events.filter(e => e.kind === 'mods'), []);

        // Returning textarea -> canvas keeps held Meta.
        canvas.focus();
        assert.equal(h.modBits, 8, 'textarea -> canvas must keep held Meta');
        assert.deepEqual(events.filter(e => e.kind === 'mods'), []);

        // Blurring canvas to an external host input clears held Meta and notifies Rust once.
        hostInput.focus();
        assert.equal(h.modBits, 0, 'canvas -> host input must clear held Meta');
        assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);

        // Holding Meta while focused in textarea and blurring to host input also clears held Meta.
        events.length = 0;
        h.textarea.focus();
        win.dispatchEvent({ type: 'keydown', target: h.textarea, key: 'Meta', metaKey: true });
        assert.equal(h.modBits, 8);
        events.length = 0;
        hostInput.focus();
        assert.equal(h.modBits, 0, 'textarea -> host input must clear held Meta');
        assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);

        // Real-browser window blur leaves document.activeElement on canvas with relatedTarget: null;
        // held Meta must still clear.
        canvas.focus();
        win.dispatchEvent({ type: 'keydown', target: canvas, key: 'Meta', metaKey: true });
        assert.equal(h.modBits, 8);
        events.length = 0;
        canvas.dispatchEvent({ type: 'blur', relatedTarget: null });
        assert.equal(h.modBits, 0, 'window blur with activeElement === canvas must clear held Meta');
        assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);

        // Keyup inside a ShadowRoot (retargeted event.target, real inner node in composedPath) clears Meta.
        events.length = 0;
        h.textarea.focus();
        win.dispatchEvent({ type: 'keydown', target: hostInput, composedPath: () => [h.textarea, hostInput], key: 'Meta', metaKey: true });
        assert.equal(h.modBits, 8);
        events.length = 0;
        win.dispatchEvent({ type: 'keyup', target: hostInput, composedPath: () => [h.textarea, hostInput], key: 'Meta', metaKey: false });
        assert.equal(h.modBits, 0, 'shadow DOM keyup must clear Meta via composedPath');
        assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);

        // Opening a popup menu while holding Meta on canvas or textarea preserves Meta across
        // the synchronous blur, and releasing Meta while the menu has focus syncs back to 0.
        for (const origin of [canvas, h.textarea]) {
            origin.focus();
            win.dispatchEvent({ type: 'keydown', target: origin, key: 'Meta', metaKey: true });
            assert.equal(h.modBits, 8);
            events.length = 0;
            bridge.showMenu(h, JSON.stringify({ items: [{ id: 'paste', title: 'Paste' }] }), 10, 10, 120, false);
            const openMenu = h.menu.menus[0].menu;
            assert.equal(h.modBits, 8, 'opening popup menu must keep held Meta during synchronous blur');
            assert.deepEqual(events.filter(e => e.kind === 'mods'), []);
            win.dispatchEvent({ type: 'keyup', target: openMenu, key: 'Meta', metaKey: false });
            assert.equal(h.modBits, 0, 'releasing Meta while popup menu is focused must clear h.modBits');
            assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);
            bridge.hideMenu(h);
        }

        // External focusout from non-field owned elements (popup menu, non-textbox a11y node,
        // focusContainer, native view) clears held modifiers, while owned-to-owned keeps them.
        const nvClip = doc.createElement('div');
        nvClip.setAttribute('data-rune-native-view-id', '1');
        const nvContainer = doc.createElement('div');
        nvContainer.setAttribute('data-rune-native-view-container', '');
        const nvInput = doc.createElement('input');
        nvContainer.append(nvInput);
        nvClip.append(nvContainer);
        bridge.attachNativeView(h, '1', nvClip, nvContainer, false);
        bridge.showMenu(h, JSON.stringify({ items: [{ id: 'cut', title: 'Cut' }] }), 10, 10, 120, false);
        const blurMenu = h.menu.menus[0].menu;

        for (const [label, ownedEl] of [
            ['non-textbox a11y node', mirrorButton],
            ['focusContainer', h.focusContainer],
            ['native view', nvInput],
            ['popup menu', blurMenu],
        ]) {
            win.dispatchEvent({ type: 'keydown', target: ownedEl, key: 'Meta', metaKey: true });
            assert.equal(h.modBits, 8, `${label} keydown must record held Meta`);
            events.length = 0;
            doc.dispatchEvent({ type: 'focusout', target: ownedEl, relatedTarget: canvas });
            assert.equal(h.modBits, 8, `${label} -> canvas must keep held Meta`);
            assert.deepEqual(events.filter(e => e.kind === 'mods'), []);
            doc.dispatchEvent({ type: 'focusout', target: ownedEl, relatedTarget: hostInput });
            assert.equal(h.modBits, 0, `${label} -> host input must clear held Meta`);
            assert.equal(events.filter(e => e.kind === 'mods' && e.meta === false).length, 1);
        }
        bridge.hideMenu(h);
    } finally {
        bridge.destroy(h);
        bridge.destroy(hB);
    }
});

test('named NativeView slots expose globalThis.rune.slot and emit bubbling runeslotmount/runeslotunmount (#12823)', () => {
    const savedCustomEvent = globalThis.CustomEvent;
    Object.defineProperty(globalThis, 'CustomEvent', {
        value: class CustomEvent {
            constructor(type, init = {}) {
                this.type = type;
                this.detail = init.detail;
                this.bubbles = !!init.bubbles;
                this.composed = !!init.composed;
            }
        },
        configurable: true,
        writable: true,
    });
    const hadSlotBefore = typeof globalThis.rune?.slot === 'function';
    const { doc, canvas, h } = setup({ embedded: true });
    const seen = [];
    canvas.addEventListener('runeslotmount', ev => {
        seen.push({ type: ev.type, name: ev.detail?.name, bubbles: ev.bubbles, composed: ev.composed, live: globalThis.rune?.slot?.(ev.detail?.name) ?? null });
    });
    canvas.addEventListener('runeslotunmount', ev => {
        seen.push({ type: ev.type, name: ev.detail?.name, bubbles: ev.bubbles, composed: ev.composed, live: globalThis.rune?.slot?.(ev.detail?.name) ?? null });
    });
    try {
        assert.equal(typeof globalThis.rune?.slot, 'function');
        assert.equal(globalThis.rune.slot('details-pane'), null);
        assert.equal(globalThis.rune.slot(''), null);

        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '42');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        containerEl.setAttribute('data-rune-slot', 'details-pane');
        clipEl.insertBefore(containerEl, null);

        bridge.attachNativeView(h, '42', clipEl, containerEl, false);
        assert.equal(globalThis.rune.slot('details-pane'), null, 'not exposed before first visible sync');
        assert.equal(seen.length, 0);

        syncNv(h, [{ id: 42, c: [10, 20, 300, 200], i: [0, 0, 300, 200] }]);
        assert.equal(globalThis.rune.slot('details-pane'), containerEl);
        assert.equal(seen.length, 1);
        assert.deepEqual(seen[0], { type: 'runeslotmount', name: 'details-pane', bubbles: true, composed: true, live: containerEl });

        // Moving/resizing a mounted slot does not re-emit runeslotmount.
        syncNv(h, [{ id: 42, c: [20, 30, 320, 220], i: [0, 0, 320, 220] }]);
        assert.equal(seen.length, 1);

        // Hiding (unmounting the El) unregisters and emits runeslotunmount with rune.slot() === null.
        syncNv(h, [{ id: 42, hide: true }]);
        assert.equal(globalThis.rune.slot('details-pane'), null);
        assert.equal(seen.length, 2);
        assert.deepEqual(seen[1], { type: 'runeslotunmount', name: 'details-pane', bubbles: true, composed: true, live: null });

        // Remounting emits runeslotmount again; synchronous island unmount fires runeslotunmount once.
        syncNv(h, [{ id: 42, c: [10, 20, 300, 200], i: [0, 0, 300, 200] }]);
        assert.equal(globalThis.rune.slot('details-pane'), containerEl);
        assert.equal(seen.length, 3);

        bridge.detachNativeViewsForCanvas(canvas);
        assert.equal(globalThis.rune.slot('details-pane'), null);
        assert.equal(seen.length, 4);
        assert.equal(seen[3].type, 'runeslotunmount');
        assert.equal(seen[3].live, null);

        // Subsequent destroy() does not double-emit runeslotunmount.
        bridge.destroy(h);
        assert.equal(seen.length, 4);
        assert.equal(globalThis.rune?.slot?.('details-pane') ?? null, null);
        if (!hadSlotBefore) assert.equal(globalThis.rune?.slot, undefined);
    } finally {
        bridge.destroy(h);
        Object.defineProperty(globalThis, 'CustomEvent', { value: savedCustomEvent, configurable: true, writable: true });
    }
});

test('NativeView data-rune-forwards-keys forwards unhandled non-composing keydown and calls preventDefault only when consumed (#12824)', () => {
    const { doc, body } = installDom({ platform: 'MacIntel' });
    const canvas = doc.createElement('canvas');
    body.append(canvas);
    const events = [];
    let consumeNext = false;
    let h;
    h = bridge.mount(canvas, raw => {
        const msg = JSON.parse(raw);
        events.push(msg);
        if (msg.kind === 'key' && msg.native_view) {
            bridge.syncKey(h, consumeNext);
        }
    }, false, false, false);
    try {
        const clipEl = doc.createElement('div');
        clipEl.setAttribute('data-rune-native-view-id', '9');
        const containerEl = doc.createElement('div');
        containerEl.setAttribute('data-rune-native-view-container', '');
        const editor = doc.createElement('div');
        editor.setAttribute('contenteditable', 'true');
        containerEl.append(editor);
        clipEl.append(containerEl);
        bridge.attachNativeView(h, '9', clipEl, containerEl, false);
        syncNv(h, [{ id: 9, c: [0, 0, 300, 200], i: [0, 0, 300, 200] }]);

        const makeKey = (overrides = {}) => ({
            type: 'keydown',
            target: editor,
            key: 'k',
            code: 'KeyK',
            metaKey: true,
            ctrlKey: false,
            altKey: false,
            shiftKey: false,
            repeat: false,
            isComposing: false,
            keyCode: 75,
            defaultPrevented: false,
            preventDefault() { this.defaultPrevented = true; },
            ...overrides,
        });

        // Opt-in is off by default.
        h.nativeViews.dispatchEvent(makeKey());
        assert.equal(events.filter(e => e.kind === 'key').length, 0);

        clipEl.setAttribute('data-rune-forwards-keys', '');

        // Editor-handled key (defaultPrevented) never reaches Rune.
        h.nativeViews.dispatchEvent(makeKey({ key: 'b', code: 'KeyB', defaultPrevented: true }));
        assert.equal(events.filter(e => e.kind === 'key').length, 0);

        // IME composition keys are never forwarded.
        h.nativeViews.dispatchEvent(makeKey({ key: 'a', code: 'KeyA', metaKey: false, isComposing: true }));
        h.nativeViews.dispatchEvent(makeKey({ key: 'a', code: 'KeyA', metaKey: false, keyCode: 229 }));
        assert.equal(events.filter(e => e.kind === 'key').length, 0);

        // Bound chord consumed by Rune calls preventDefault() and carries editable: true.
        consumeNext = true;
        const boundEv = makeKey();
        h.nativeViews.dispatchEvent(boundEv);
        const keyEvents = events.filter(e => e.kind === 'key');
        assert.equal(keyEvents.length, 1);
        assert.equal(keyEvents[0].native_view, true);
        assert.equal(keyEvents[0].editable, true);
        assert.equal(keyEvents[0].key, 'k');
        assert.equal(boundEv.defaultPrevented, true);

        // Unconsumed key (e.g. Escape with no open popover) does not call preventDefault().
        consumeNext = false;
        const escEv = makeKey({ key: 'Escape', code: 'Escape', metaKey: false, keyCode: 27 });
        h.nativeViews.dispatchEvent(escEv);
        assert.equal(events.filter(e => e.kind === 'key').length, 2);
        assert.equal(escEv.defaultPrevented, false);
    } finally {
        bridge.destroy(h);
    }
});

test('focusA11y targets the semantic element for scrollable containers instead of role=none wrappers (#13938)', () => {
    const { canvas, h } = setup();
    const findById = (root, id) => {
        if (!root || !id) return null;
        if (root.id === id) return root;
        for (const child of root.children || []) {
            const hit = findById(child, id);
            if (hit) return hit;
        }
        return null;
    };
    try {
        bridge.syncA11y(h, JSON.stringify([
            { k: 'group', g: 'div', o: 'dialog', p: '#0/dlg', r: [10, 10, 320, 200], sc: [0, 24], t: 'Settings', mo: true },
            { k: 'button', p: '#0/dlg/save', a: 0, r: [20, 40, 80, 28], t: 'Save' },
            { k: 'group', g: 'section', o: 'region', i: 'rows-region', p: '#0/rows', r: [10, 220, 320, 120], sc: [0, 8], t: 'Rows' },
            { k: 'group', g: 'ul', i: 'nav-list', p: '#0/list', r: [10, 350, 220, 100], sc: [0, 16], t: 'Sections' },
            { k: 'group', g: 'li', p: '#0/list/i0', a: 3, r: [10, 350, 220, 24] },
            { k: 'group', g: 'ol', p: '#0/steps', r: [240, 350, 220, 100], sc: [0, 12], st: 1, t: 'Steps' },
            { k: 'group', g: 'li', p: '#0/steps/i0', a: 5, r: [240, 350, 220, 24] },
        ]));

        // 1. Scrolling dialog (no explicit id): points at the outer dialog, not its role=none wrapper.
        const dlg = h.a11yNodes.get('div:#0/dlg');
        assert.equal(dlg.getAttribute('role'), 'dialog');
        assert.equal(dlg._scrollContent.getAttribute('role'), 'none');
        bridge.focusA11y(h, JSON.stringify({ p: '#0/dlg', o: 'dialog', t: 'Settings', r: [10, 10, 320, 200] }));
        const dlgActiveId = canvas.getAttribute('aria-activedescendant');
        assert.ok(dlgActiveId);
        const dlgTarget = findById(h.a11y, dlgActiveId);
        assert.equal(dlgTarget, dlg);
        assert.equal(dlgTarget.getAttribute('role'), 'dialog');
        assert.equal(dlgTarget.getAttribute('aria-label'), 'Settings');
        assert.equal(dlg._scrollContent.getAttribute('id'), null);

        // Scroll offset updates and toggling scroll off/on keep focus on the same outer dialog node.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'div', o: 'dialog', p: '#0/dlg', r: [10, 10, 320, 200], sc: [0, 64], t: 'Settings', mo: true }],
        }));
        assert.equal(canvas.getAttribute('aria-activedescendant'), dlgActiveId);
        assert.equal(dlg._scrollContent.style.transform, 'translate3d(0px,-64px,0)');

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'div', o: 'dialog', p: '#0/dlg', r: [10, 10, 320, 200], t: 'Settings', mo: true }],
        }));
        assert.equal(dlg._scrollContent, null);
        assert.equal(canvas.getAttribute('aria-activedescendant'), dlgActiveId);

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'div', o: 'dialog', p: '#0/dlg', r: [10, 10, 320, 200], sc: [0, 12], t: 'Settings', mo: true }],
        }));
        assert.equal(dlg._scrollContent.getAttribute('role'), 'none');
        assert.equal(canvas.getAttribute('aria-activedescendant'), dlgActiveId);
        assert.equal(dlg._scrollContent.getAttribute('id'), null);

        // 2. Nested focusable child inside the scrolling dialog still resolves directly to the child,
        //    and leaving the dialog clears its auto-generated id.
        const saveBtn = h.a11yNodes.get('button:#0/dlg/save');
        bridge.focusA11y(h, JSON.stringify({ p: '#0/dlg/save', o: 'button', t: 'Save', r: [20, 40, 80, 28] }));
        assert.equal(findById(h.a11y, canvas.getAttribute('aria-activedescendant')), saveBtn);
        assert.equal(dlg.getAttribute('id'), null);

        // 3. Scrolling region with an explicit id reuses that outer id.
        const rows = h.a11yNodes.get('section:#0/rows');
        bridge.focusA11y(h, JSON.stringify({ p: '#0/rows', o: 'region', t: 'Rows', r: [10, 220, 320, 120] }));
        assert.equal(canvas.getAttribute('aria-activedescendant'), 'rows-region');
        assert.equal(findById(h.a11y, 'rows-region'), rows);
        assert.equal(rows._scrollContent.getAttribute('id'), null);

        // 4. Scrolling ul and ol keep targeting the inner semantic UL/OL rather than the role=none viewport.
        const listOuter = h.a11yNodes.get('ul:#0/list');
        bridge.focusA11y(h, JSON.stringify({ p: '#0/list', o: 'list', t: 'Sections', r: [10, 350, 220, 100] }));
        assert.equal(canvas.getAttribute('aria-activedescendant'), 'nav-list');
        assert.equal(findById(h.a11y, 'nav-list'), listOuter._scrollContent);
        assert.equal(listOuter._scrollContent.tagName, 'UL');
        assert.equal(listOuter._scrollContent.getAttribute('aria-label'), 'Sections');
        assert.equal(listOuter.getAttribute('id'), null);

        // Toggling scroll off and back on resyncs focus onto the active UL element.
        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'ul', i: 'nav-list', p: '#0/list', r: [10, 350, 220, 100], t: 'Sections' }],
        }));
        const plainUl = h.a11yNodes.get('ul:#0/list');
        assert.equal(plainUl.tagName, 'UL');
        assert.equal(h.focusMirrorEl, plainUl);
        assert.equal(canvas.getAttribute('aria-activedescendant'), 'nav-list');

        bridge.syncA11y(h, JSON.stringify({
            p: 1,
            u: [{ k: 'group', g: 'ul', i: 'nav-list', p: '#0/list', r: [10, 350, 220, 100], sc: [0, 20], t: 'Sections' }],
        }));
        const backOuter = h.a11yNodes.get('ul:#0/list');
        assert.equal(h.focusMirrorEl, backOuter._scrollContent);
        assert.equal(backOuter._scrollContent.tagName, 'UL');
        assert.equal(canvas.getAttribute('aria-activedescendant'), 'nav-list');

        const stepsOuter = h.a11yNodes.get('ol:#0/steps');
        bridge.focusA11y(h, JSON.stringify({ p: '#0/steps', o: 'list', t: 'Steps', r: [240, 350, 220, 100] }));
        const stepsTarget = findById(h.a11y, canvas.getAttribute('aria-activedescendant'));
        assert.equal(stepsTarget, stepsOuter._scrollContent);
        assert.equal(stepsTarget.tagName, 'OL');
        assert.equal(stepsTarget.getAttribute('aria-label'), 'Steps');
        assert.equal(stepsOuter.getAttribute('id'), null);
    } finally {
        bridge.destroy(h);
    }
});

test('syncA11y pins aria-label and hides positioned spans on multi-run buttons and links without disturbing single-run controls or combobox values (#14023)', () => {
    const { h } = setup();
    try {
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'button', p: 'root/b', t: 'blue-kite-20270101', r: [0, 0, 90, 40], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-', r: [0, 0, 90, 20] }, { t: '20270101', r: [0, 20, 90, 20] }],
            },
            {
                k: 'link', p: 'root/l', h: 'https://example.com', t: 'blue-kite-20270101', r: [0, 44, 90, 40], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-', r: [0, 0, 90, 20] }, { t: '20270101', r: [0, 20, 90, 20] }],
            },
            {
                k: 'button', p: 'root/one', t: 'blue-kite-20270101', r: [0, 88, 180, 24], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-20270101', r: [0, 0, 180, 20] }],
            },
            {
                k: 'button', p: 'root/cb', o: 'combobox', t: 'Branch', lo: true, v: 'blue-kite-20270101',
                r: [0, 116, 90, 40], s: 14, f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-', r: [0, 0, 90, 20] }, { t: '20270101', r: [0, 20, 90, 20] }],
            },
            {
                k: 'button', p: 'root/unnamed', r: [0, 160, 90, 40], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-', r: [0, 0, 90, 20] }, { t: '20270101', r: [0, 20, 90, 20] }],
            },
            {
                k: 'button', p: 'root/lo-span', t: 'Delete item', lo: true, r: [0, 204, 24, 24], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: '×', r: [6, 2, 12, 20] }],
            },
        ]));

        const btn = h.a11yNodes.get('button:root/b');
        assert.equal(btn.getAttribute('aria-label'), 'blue-kite-20270101');
        assert.equal(btn.children.length, 2);
        assert.equal(btn.children.map(c => c.textContent).join(''), 'blue-kite-20270101');
        assert.equal(btn.children[0].getAttribute('aria-hidden'), 'true');
        assert.equal(btn.children[1].getAttribute('aria-hidden'), 'true');

        const link = h.a11yNodes.get('a:root/l');
        assert.equal(link.getAttribute('aria-label'), 'blue-kite-20270101');
        assert.equal(link.href, 'https://example.com');
        assert.equal(link.children.length, 2);
        assert.equal(link.children.map(c => c.textContent).join(''), 'blue-kite-20270101');
        assert.equal(link.children[0].getAttribute('aria-hidden'), 'true');
        assert.equal(link.children[1].getAttribute('aria-hidden'), 'true');

        const one = h.a11yNodes.get('button:root/one');
        assert.equal(one.getAttribute('aria-label'), null);
        assert.equal(one.children.length, 1);
        assert.equal(one.children[0].getAttribute('aria-hidden'), null);

        const cb = h.a11yNodes.get('button:root/cb');
        assert.equal(cb.getAttribute('aria-label'), 'Branch');
        assert.equal(cb.children.length, 2);
        assert.equal(cb.children[0].getAttribute('aria-hidden'), null);
        assert.equal(cb.children[1].getAttribute('aria-hidden'), null);

        const unnamed = h.a11yNodes.get('button:root/unnamed');
        assert.equal(unnamed.getAttribute('aria-label'), null);
        assert.equal(unnamed.children[0].getAttribute('aria-hidden'), null);
        assert.equal(unnamed.children[1].getAttribute('aria-hidden'), null);

        const loSpan = h.a11yNodes.get('button:root/lo-span');
        assert.equal(loSpan.getAttribute('aria-label'), 'Delete item');
        assert.equal(loSpan.children[0].getAttribute('aria-hidden'), 'true');

        // Unwrapping back to a single line clears aria-label and restores non-hidden spans;
        // clearing lo on the single-run button does the same even when runs are unchanged.
        bridge.syncA11y(h, JSON.stringify([
            {
                k: 'button', p: 'root/b', t: 'blue-kite-20270101', r: [0, 0, 180, 24], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-20270101', r: [0, 0, 180, 20] }],
            },
            {
                k: 'link', p: 'root/l', h: 'https://example.com', t: 'blue-kite-20270101', r: [0, 44, 180, 24], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: 'blue-kite-20270101', r: [0, 0, 180, 20] }],
            },
            {
                k: 'button', p: 'root/lo-span', t: '×', r: [0, 204, 24, 24], s: 14,
                f: ['sans', 400, 20, 0, false, 'start'],
                u: [{ t: '×', r: [6, 2, 12, 20] }],
            },
        ]));

        assert.equal(btn.getAttribute('aria-label'), null);
        assert.equal(btn.children.length, 1);
        assert.equal(btn.children[0].getAttribute('aria-hidden'), null);
        assert.equal(link.getAttribute('aria-label'), null);
        assert.equal(link.children.length, 1);
        assert.equal(link.children[0].getAttribute('aria-hidden'), null);
        assert.equal(loSpan.getAttribute('aria-label'), null);
        assert.equal(loSpan.children[0].getAttribute('aria-hidden'), null);
    } finally {
        bridge.destroy(h);
    }
});
